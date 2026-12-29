use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

const TOKEN: &str = "integration-test-token-0123456789abcdef";
const WRONG: &str = "incorrect-test-token-0123456789abcdef00";

struct D {
    dir: tempfile::TempDir,
    child: Option<Child>,
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn poll(what: &str, mut f: impl FnMut() -> (bool, Value)) -> Value {
    let start = Instant::now();
    loop {
        let (done, value) = f();
        if done {
            return value;
        }
        if start.elapsed() >= Duration::from_secs(12) {
            panic!("timed out waiting for {what}: {value}");
        }
        thread::sleep(Duration::from_millis(80));
    }
}

impl D {
    fn empty() -> Self {
        let mut builder = tempfile::Builder::new();
        builder.prefix("smx");
        #[cfg(unix)]
        let dir = builder.tempdir_in("/tmp").unwrap();
        #[cfg(windows)]
        let dir = builder.tempdir().unwrap();
        fs::write(dir.path().join("token"), format!("{TOKEN}\n")).unwrap();
        fs::write(dir.path().join("wrong"), WRONG).unwrap();
        fs::create_dir(dir.path().join("bin")).unwrap();
        Self { dir, child: None }
    }

    fn local() -> Self {
        let mut d = Self::empty();
        d.start(None);
        d
    }

    fn tcp() -> (Self, u16) {
        let mut d = Self::empty();
        let port = free_port();
        d.start(Some(&format!("127.0.0.1:{port}")));
        (d, port)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn command(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_spacemux"));
        let mut paths = vec![self.path("bin")];
        paths.extend(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        ));
        c.env("SPACEMUX_SOCKET", self.path("s.sock"))
            .env("SPACEMUX_HOME", self.path("home"))
            .env("PATH", std::env::join_paths(paths).unwrap())
            .env("NO_PROXY", "127.0.0.1,localhost")
            .env("no_proxy", "127.0.0.1,localhost")
            .stdin(Stdio::null());
        c
    }

    fn daemon_command(&self, listen: Option<&str>, extra: &[&str]) -> Command {
        let mut c = self.command();
        #[cfg(windows)]
        {
            let browser = self.path("bin").join("browser.exe");
            if browser.is_file() {
                c.env("SPACEMUX_BROWSER", browser);
            }
        }
        c.arg("daemon");
        if let Some(addr) = listen {
            c.arg("--listen");
            if !addr.is_empty() {
                c.arg(addr);
            }
            c.arg("--token-file").arg(self.path("token"));
        }
        c.args(extra);
        c
    }

    fn start(&mut self, listen: Option<&str>) {
        let child = self
            .daemon_command(listen, &[])
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        self.child = Some(child);
        let start = Instant::now();
        loop {
            if self.try_rpc("ping", json!({})).is_ok() {
                break;
            }
            if let Some(status) = self.child.as_mut().unwrap().try_wait().unwrap() {
                panic!("daemon exited during startup: {status}");
            }
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "daemon did not start"
            );
            thread::sleep(Duration::from_millis(40));
        }
    }

    fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = self.try_rpc("shutdown", json!({}));
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(2) {
                if child.try_wait().unwrap().is_some() {
                    return;
                }
                thread::sleep(Duration::from_millis(20));
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn try_rpc(&self, method: &str, params: Value) -> Result<Value, String> {
        #[cfg(unix)]
        let mut stream = {
            let stream = std::os::unix::net::UnixStream::connect(self.path("s.sock"))
                .map_err(|e| e.to_string())?;
            stream
                .set_read_timeout(Some(Duration::from_secs(15)))
                .unwrap();
            stream
        };
        #[cfg(windows)]
        let mut stream = {
            let text = fs::read_to_string(self.path("s.sock")).map_err(|e| e.to_string())?;
            let d: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
            let addr = d["address"].as_str().ok_or("missing address")?;
            let mut stream = TcpStream::connect(addr).map_err(|e| e.to_string())?;
            stream
                .set_read_timeout(Some(Duration::from_secs(15)))
                .unwrap();
            writeln!(stream, "{}", json!({"token": d["token"]})).map_err(|e| e.to_string())?;
            stream
        };
        writeln!(
            stream,
            "{}",
            json!({"id": 1, "method": method, "params": params})
        )
        .map_err(|e| e.to_string())?;
        let mut line = String::new();
        BufReader::new(stream)
            .read_line(&mut line)
            .map_err(|e| e.to_string())?;
        let v: Value = serde_json::from_str(&line).map_err(|e| e.to_string())?;
        if v["ok"] == true {
            Ok(v["result"].clone())
        } else {
            Err(v["error"].as_str().unwrap_or("unknown error").to_string())
        }
    }

    fn rpc(&self, method: &str, params: Value) -> Value {
        self.try_rpc(method, params.clone())
            .unwrap_or_else(|e| panic!("{method} {params} failed: {e}"))
    }

    fn cli(&self, args: &[&str]) -> Value {
        let out = self.command().args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn script(&self, name: &str, body: &str) {
        let path = self.path("bin").join(name);
        #[cfg(windows)]
        let shell = windows_sh();
        #[cfg(unix)]
        let shell = "/bin/sh".to_string();
        // Use a separate process to write the executable, avoiding text-file-busy
        // races with other tests that fork processes.
        let mut child = Command::new(&shell)
            .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
            .arg(&path)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(format!("#!/bin/sh\n{body}\n").as_bytes())
            .unwrap();
        assert!(child.wait().unwrap().success());
        #[cfg(windows)]
        {
            // Windows cannot execute extensionless scripts directly.
            let wrapper = format!("@echo off\r\n\"{}\" \"{}\" %*\r\n", shell, path.display());
            fs::write(self.path("bin").join(format!("{name}.cmd")), wrapper).unwrap();
        }
    }

    fn expect_start_failure(&self, mut cmd: Command, expected: &str) {
        let out = run_bounded(&mut cmd);
        assert!(!out.status.success(), "daemon unexpectedly succeeded");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains(expected), "expected {expected:?}, got {err:?}");
        assert!(
            !self.path("s.sock").exists(),
            "failed startup left a socket behind"
        );
    }
}

impl Drop for D {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(windows)]
fn windows_sh() -> String {
    for candidate in [
        r"C:\Program Files\Git\usr\bin\sh.exe",
        r"C:\Program Files\Git\bin\sh.exe",
        r"C:\Program Files\Git\bin\bash.exe",
    ] {
        if std::path::Path::new(candidate).is_file() {
            return candidate.to_string();
        }
    }
    "sh.exe".to_string()
}

#[cfg(windows)]
fn windows_helper(d: &D, name: &str) {
    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/windows_helper.rs");
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let out = Command::new(rustc)
        .args(["--edition=2024", "--crate-name", "windows_helper"])
        .arg(source)
        .arg("-o")
        .arg(d.path("bin").join(format!("{name}.exe")))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "cannot build Windows test helper: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn os_cmd<'a>(unix: &'a str, windows: &'a str) -> &'a str {
    if cfg!(windows) { windows } else { unix }
}

fn run_bounded(cmd: &mut Command) -> Output {
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let start = Instant::now();
    loop {
        if child.try_wait().unwrap().is_some() {
            return child.wait_with_output().unwrap();
        }
        if start.elapsed() > Duration::from_secs(8) {
            let _ = child.kill();
            let out = child.wait_with_output().unwrap();
            panic!(
                "command did not exit: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        thread::sleep(Duration::from_millis(30));
    }
}

struct Tcp {
    stream: TcpStream,
    reader: BufReader<TcpStream>,
}

impl Tcp {
    fn connect(port: u16) -> Self {
        let stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let reader = BufReader::new(stream.try_clone().unwrap());
        Self { stream, reader }
    }

    fn send(&mut self, v: Value) {
        writeln!(self.stream, "{v}").unwrap();
    }

    fn read(&mut self) -> Value {
        let mut line = String::new();
        self.reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("bad reply {line:?}: {e}"))
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        self.send(json!({"id": 7, "method": method, "params": params}));
        self.read()
    }

    fn auth(port: u16) -> Self {
        let mut c = Self::connect(port);
        c.send(json!({"token": TOKEN}));
        c
    }

    fn assert_closed(&mut self) {
        let mut line = String::new();
        match self.reader.read_line(&mut line) {
            Ok(0) => {}
            Ok(_) => panic!("unexpected additional reply: {line}"),
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {}
            Err(e) => panic!("connection was not closed: {e}"),
        }
    }
}

fn listener_addresses(d: &D, port: u16) -> Vec<String> {
    if cfg!(target_os = "linux") {
        let mut found = Vec::new();
        for (file, v6) in [("/proc/net/tcp", false), ("/proc/net/tcp6", true)] {
            let text = fs::read_to_string(file).unwrap_or_default();
            for line in text.lines().skip(1) {
                let cols: Vec<&str> = line.split_whitespace().collect();
                if cols.len() < 4 || cols[3] != "0A" {
                    continue;
                }
                let Some((addr, p)) = cols[1].split_once(':') else {
                    continue;
                };
                if u16::from_str_radix(p, 16).unwrap() == port {
                    found.push(format!("{}:{addr}", if v6 { "v6" } else { "v4" }));
                }
            }
        }
        found
    } else if cfg!(windows) {
        let pid = d.child.as_ref().unwrap().id();
        let out = Command::new("netstat").arg("-ano").output().unwrap();
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|line| {
                let c: Vec<&str> = line.split_whitespace().collect();
                if c.len() == 5
                    && c[0] == "TCP"
                    && c[1].ends_with(&format!(":{port}"))
                    && c[4] == pid.to_string()
                    && (c[2] == "0.0.0.0:0" || c[2] == "[::]:0")
                {
                    Some(c[1].to_string())
                } else {
                    None
                }
            })
            .collect()
    } else {
        let pid = d.child.as_ref().unwrap().id().to_string();
        let out = Command::new("lsof")
            .args([
                "-nP",
                "-a",
                "-p",
                &pid,
                &format!("-iTCP:{port}"),
                "-sTCP:LISTEN",
                "-Fn",
            ])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| l.strip_prefix('n').map(str::to_string))
            .collect()
    }
}

fn assert_loopback(d: &D, port: u16) {
    let addrs = listener_addresses(d, port);
    let expected = if cfg!(target_os = "linux") {
        "v4:0100007F".to_string()
    } else {
        format!("127.0.0.1:{port}")
    };
    assert_eq!(addrs, vec![expected]);
}

#[test]
fn tcp_startup_rejects_weak_tokens_and_public_binds() {
    let d = D::empty();
    for token in ["", "   \n", "short", &"x".repeat(31)] {
        fs::write(d.path("token"), token).unwrap();
        d.expect_start_failure(
            d.daemon_command(Some("127.0.0.1:0"), &[]),
            "at least 32 characters",
        );
    }
    fs::write(d.path("token"), TOKEN).unwrap();

    let mut missing = d.command();
    missing.args(["daemon", "--listen", "127.0.0.1:0"]);
    d.expect_start_failure(missing, "--listen requires --token-file");

    for addr in ["0.0.0.0:0", "[::]:0"] {
        d.expect_start_failure(
            d.daemon_command(Some(addr), &[]),
            "refusing to listen on non-loopback",
        );
    }
}

#[test]
fn tcp_explicit_non_loopback_opt_in_still_requires_authentication() {
    let mut d = D::empty();
    let port = free_port();
    let child = d
        .daemon_command(Some(&format!("0.0.0.0:{port}")), &["--allow-non-loopback"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    d.child = Some(child);
    poll("opt-in daemon", || {
        let v = d.try_rpc("ping", json!({})).unwrap_or(Value::Null);
        (!v.is_null(), v)
    });
    let mut bad = Tcp::connect(port);
    bad.send(json!({"token": WRONG}));
    assert_eq!(bad.read()["error"], "unauthorized");
    let mut good = Tcp::auth(port);
    assert_eq!(good.call("ping", json!({}))["result"]["pong"], true);
}

#[test]
fn tcp_defaults_to_loopback() {
    let mut d = D::empty();
    let port = free_port();
    d.start(Some(&port.to_string()));
    assert_loopback(&d, port);
    let mut c = Tcp::auth(port);
    assert_eq!(c.call("ping", json!({}))["ok"], true);
    d.stop();

    // --listen without an address uses the documented default loopback port.
    let mut d = D::empty();
    d.start(Some(""));
    assert_loopback(&d, 7878);
    let mut c = Tcp::auth(7878);
    assert_eq!(c.call("ping", json!({}))["ok"], true);
}

#[test]
fn tcp_authenticated_requests_and_wrong_tokens() {
    let (d, port) = D::tcp();

    for auth in [
        json!({"token": WRONG}),
        json!({"token": ""}),
        json!({"token": "short"}),
        json!({"method": "new-session", "params": {"name": "intruder"}}),
    ] {
        let mut c = Tcp::connect(port);
        c.send(auth);
        // A request pipelined after failed authentication must never execute.
        let _ = writeln!(
            c.stream,
            "{}",
            json!({"method": "new-session", "params": {"name": "intruder"}})
        );
        let reply = c.read();
        assert_eq!(reply["ok"], false);
        assert_eq!(reply["error"], "unauthorized");
        c.assert_closed();
    }
    assert_eq!(d.rpc("list", json!({}))["sessions"], json!([]));

    let mut c = Tcp::auth(port);
    let created = c.call("new-session", json!({"name": "over-tcp"}));
    assert_eq!(created["id"], 7);
    assert_eq!(created["ok"], true);
    assert_eq!(created["result"]["session"], "over-tcp");
    let listed = c.call("list", json!({}));
    assert_eq!(listed["result"]["sessions"][0]["name"], "over-tcp");
}

#[test]
fn tcp_locks_out_after_repeated_authentication_failures() {
    let (_d, port) = D::tcp();
    for _ in 0..5 {
        let mut c = Tcp::connect(port);
        c.send(json!({"token": WRONG}));
        assert_eq!(c.read()["error"], "unauthorized");
    }
    let mut c = Tcp::connect(port);
    let _ = writeln!(c.stream, "{}", json!({"token": TOKEN}));
    let reply = c.read();
    assert_eq!(reply["ok"], false);
    assert!(
        reply["error"]
            .as_str()
            .unwrap()
            .contains("too many failed authentication attempts"),
        "{reply}"
    );
    c.assert_closed();
}

#[test]
fn tcp_rejects_oversized_lines() {
    let (d, port) = D::tcp();

    let mut c = Tcp::auth(port);
    let allowed = "a".repeat(32 * 1024);
    assert_eq!(c.call("notify", json!({"message": allowed}))["ok"], true);

    let oversized = vec![b'a'; 1024 * 1024 + 1];
    let mut stream = c.stream.try_clone().unwrap();
    let writer = thread::spawn(move || {
        let _ = stream.write_all(&oversized);
        let _ = stream.write_all(b"\n");
    });
    let reply = c.read();
    assert_eq!(reply["ok"], false);
    assert_eq!(reply["error"], "request line too long");
    drop(c);
    writer.join().unwrap();

    let mut c = Tcp::connect(port);
    let _ = c.stream.write_all(&vec![b'b'; 8 * 1024]);
    let _ = c.stream.write_all(b"\n");
    let reply = c.read();
    assert_eq!(reply["ok"], false);
    assert_eq!(reply["error"], "request line too long");

    let mut c = Tcp::auth(port);
    assert_eq!(c.call("ping", json!({}))["ok"], true);
    assert_eq!(d.rpc("ping", json!({}))["pong"], true);
}

#[cfg(unix)]
#[test]
fn daemon_creates_private_unix_socket_and_clients_refuse_unsafe_directory() {
    let mut d = D::empty();
    let nested = d.path("private");
    let socket = nested.join("s.sock");
    let mut cmd = d.command();
    cmd.arg("daemon")
        .env("SPACEMUX_SOCKET", &socket)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    d.child = Some(cmd.spawn().unwrap());
    poll("private socket", || {
        let exists = fs::symlink_metadata(&socket)
            .map(|m| m.mode() & 0o777 == 0o600)
            .unwrap_or(false);
        (exists, json!(exists))
    });
    let dm = fs::symlink_metadata(&nested).unwrap();
    let sm = fs::symlink_metadata(&socket).unwrap();
    let home = fs::metadata(d.dir.path()).unwrap();
    assert_eq!(dm.mode() & 0o7777, 0o700);
    assert_eq!(sm.mode() & 0o7777, 0o600);
    assert_eq!(dm.uid(), home.uid());
    assert_eq!(sm.uid(), home.uid());

    let run = |method: &str| {
        d.command()
            .env("SPACEMUX_SOCKET", &socket)
            .args(["rpc", &json!({"method": method}).to_string()])
            .output()
            .unwrap()
    };
    assert!(run("ping").status.success());
    fs::set_permissions(&nested, fs::Permissions::from_mode(0o755)).unwrap();
    let refused = run("ping");
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("expected 0700"));
    fs::set_permissions(&nested, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(run("shutdown").status.success());

    let link = d.path("link");
    std::os::unix::fs::symlink(&nested, &link).unwrap();
    let other = D::empty();
    let mut cmd = other.command();
    cmd.arg("daemon")
        .env("SPACEMUX_SOCKET", link.join("other.sock"));
    other.expect_start_failure(cmd, "symlink");
}

#[test]
fn remote_federation_queries_local_tcp_and_ssh_hosts() {
    let mut local = D::empty();
    let (remote, port) = D::tcp();
    let (ssh_remote, _) = D::tcp();

    local.script(
        "ssh",
        &format!(
            r#"printf '%s\n' "$@" > '{log}'
for last do :; done
case " $* " in
  *" broken-host "*) echo 'ssh connection refused' >&2; exit 255 ;;
esac
SPACEMUX_SOCKET='{socket}' SPACEMUX_HOME='{home}' exec '{bin}' rpc "$last""#,
            log = local.path("ssh-args").display(),
            socket = ssh_remote.path("s.sock").display(),
            home = ssh_remote.path("home").display(),
            bin = env!("CARGO_BIN_EXE_spacemux"),
        ),
    );
    #[cfg(windows)]
    {
        let bin = local.path("bin");
        for (file, value) in [
            ("ssh-log", local.path("ssh-args")),
            ("ssh-socket", ssh_remote.path("s.sock")),
            ("ssh-home", ssh_remote.path("home")),
            ("ssh-bin", PathBuf::from(env!("CARGO_BIN_EXE_spacemux"))),
        ] {
            fs::write(bin.join(file), value.to_str().unwrap()).unwrap();
        }
        windows_helper(&local, "ssh");
    }
    local.start(None);

    local.rpc("new-session", json!({"name": "local-work"}));
    remote.rpc("new-session", json!({"name": "tcp-work"}));
    ssh_remote.rpc("new-session", json!({"name": "ssh-work"}));

    let addr = format!("127.0.0.1:{port}");
    let token = local.path("token");
    let wrong = local.path("wrong");
    local.cli(&[
        "remote",
        "add",
        "tcp-lab",
        "--tcp",
        &addr,
        "--token-file",
        token.to_str().unwrap(),
    ]);
    local.cli(&["remote", "add", "ssh-lab", "--ssh", "user@test-host"]);
    local.cli(&["remote", "add", "ssh-broken", "--ssh", "broken-host"]);
    local.cli(&[
        "remote",
        "add",
        "tcp-wrong",
        "--tcp",
        &addr,
        "--token-file",
        wrong.to_str().unwrap(),
    ]);

    let registry = local.cli(&["remote", "list"]);
    assert_eq!(registry["remotes"].as_array().unwrap().len(), 4);
    let saved: Value =
        serde_json::from_slice(&fs::read(local.path("home/remotes.json")).unwrap()).unwrap();
    assert_eq!(saved, registry["remotes"]);
    assert!(
        !saved.to_string().contains(TOKEN),
        "registry stores token file paths only"
    );

    // The registry survives a daemon restart.
    local.stop();
    local.start(None);
    // Sessions live only as long as their daemon.
    local.rpc("new-session", json!({"name": "local-work"}));
    assert_eq!(local.cli(&["remote", "list"]), registry);

    let result = local.cli(&["remote", "sessions"]);
    let hosts = result["hosts"].as_array().unwrap();
    assert_eq!(hosts.len(), 5);
    let host = |name: &str| hosts.iter().find(|h| h["host"] == name).unwrap();
    for (name, session) in [
        ("local", "local-work"),
        ("tcp-lab", "tcp-work"),
        ("ssh-lab", "ssh-work"),
    ] {
        assert_eq!(host(name)["ok"], true, "{result}");
        assert_eq!(host(name)["sessions"][0]["name"], session, "{result}");
        assert_eq!(host(name)["sessions"].as_array().unwrap().len(), 1);
    }
    assert_eq!(host("tcp-wrong")["ok"], false);
    assert_eq!(host("tcp-wrong")["error"], "unauthorized");
    assert_eq!(host("ssh-broken")["ok"], false);
    assert_eq!(host("ssh-broken")["error"], "ssh connection refused");

    let args = fs::read_to_string(local.path("ssh-args")).unwrap();
    assert!(args.contains("BatchMode=yes"));
    assert!(args.contains("broken-host"));

    for name in ["tcp-lab", "ssh-lab", "ssh-broken", "tcp-wrong"] {
        local.cli(&["remote", "forget", name]);
    }
    assert_eq!(local.cli(&["remote", "list"])["remotes"], json!([]));
    let result = local.cli(&["remote", "sessions"]);
    assert_eq!(result["hosts"].as_array().unwrap().len(), 1);
    assert_eq!(result["hosts"][0]["host"], "local");
}

fn ids(frame: &Value) -> Vec<u64> {
    frame["panes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_u64().unwrap())
        .collect()
}

fn pane(frame: &Value, id: u64) -> &Value {
    frame["panes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == id)
        .unwrap_or_else(|| panic!("pane {id} missing from {frame}"))
}

#[test]
fn tabs_create_switch_list_and_close() {
    let d = D::local();
    d.rpc("new-session", json!({"name": "work"}));
    let first = d.rpc("frame", json!({"session": "work"}));
    let first_id = ids(&first)[0];

    let second = d.rpc("new-tab", json!({"session": "work", "name": "logs"}));
    let second_id = second["pane"].as_u64().unwrap();
    assert_ne!(first_id, second_id);
    d.cli(&["-s", "work", "new-tab"]);

    let status = d.rpc("status", json!({"session": "work"}));
    assert_eq!(status["tabs"], json!(["main", "logs", "tab3"]));
    assert_eq!(status["active_tab"], 2);
    assert_eq!(d.rpc("list", json!({}))["sessions"][0]["tabs"], 3);

    let selected = d.rpc("select-tab", json!({"session": "work", "index": 0}));
    assert_eq!(selected["name"], "main");
    assert_eq!(
        ids(&d.rpc("frame", json!({"session": "work"}))),
        vec![first_id]
    );

    let next = d.rpc("select-tab", json!({"session": "work", "step": 1}));
    assert_eq!(next["active"], 1);
    assert_eq!(
        ids(&d.rpc("frame", json!({"session": "work"}))),
        vec![second_id]
    );

    d.rpc("select-tab", json!({"session": "work", "index": 0}));
    let wrapped = d.rpc("select-tab", json!({"session": "work", "step": -1}));
    assert_eq!(wrapped["active"], 2);
    assert!(
        d.try_rpc("select-tab", json!({"session": "work", "index": 9}))
            .is_err()
    );

    let closed = d.rpc("close-tab", json!({"session": "work", "index": 1}));
    assert_eq!(closed["closed"], "logs");
    assert_eq!(closed["panes"], json!([second_id]));
    assert_eq!(closed["active"], 1);
    assert!(
        d.try_rpc("capture", json!({"session": "work", "pane": second_id}))
            .is_err()
    );

    let closed = d.cli(&["-s", "work", "close-tab"]);
    assert_eq!(closed["closed"], "tab3");
    let status = d.rpc("status", json!({"session": "work"}));
    assert_eq!(status["tabs"], json!(["main"]));
    assert_eq!(status["active_tab"], 0);
    assert_eq!(status["panes"].as_array().unwrap().len(), 1);
    assert!(d.try_rpc("close-tab", json!({"session": "work"})).is_err());
}

struct WebFixture {
    port: u16,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl WebFixture {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            while !flag.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_nonblocking(false).unwrap();
                        stream
                            .set_read_timeout(Some(Duration::from_secs(2)))
                            .unwrap();
                        let mut reader = BufReader::new(stream.try_clone().unwrap());
                        let mut request = String::new();
                        let _ = reader.read_line(&mut request);
                        loop {
                            let mut header = String::new();
                            match reader.read_line(&mut header) {
                                Ok(0) | Err(_) => break,
                                Ok(_) if header == "\r\n" || header == "\n" => break,
                                Ok(_) => {}
                            }
                        }
                        let response = if request.contains("GET /redirect ") {
                            "HTTP/1.1 302 Found\r\nLocation: /\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                        } else if request.contains("GET /file-redirect ") {
                            "HTTP/1.1 302 Found\r\nLocation: file:///etc/hosts\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                        } else if request.contains("GET /missing ") {
                            "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                        } else {
                            let body = "<html><head><style>hidden-style</style></head><body><h1>Local app preview</h1><p>Fixture content</p><script>hidden-script</script></body></html>";
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            )
                        };
                        let _ = stream.write_all(response.as_bytes());
                        let _ = stream.flush();
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(20));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            port,
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for WebFixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[test]
fn web_panes_preview_local_pages_and_detect_urls_and_ports() {
    let fixture = WebFixture::new();
    let mut d = D::empty();
    let opened = d.path("opened");
    let browser = format!("printf '%s\\n' \"$1\" > '{}'", opened.display());
    d.script("xdg-open", &browser);
    d.script("open", &browser);
    // The daemon launcher forwards this helper through SPACEMUX_BROWSER.
    #[cfg(windows)]
    windows_helper(&d, "browser");
    d.start(None);
    d.rpc("new-session", json!({"name": "web"}));
    let shell = ids(&d.rpc("frame", json!({"session": "web"})))[0];

    let url = format!("http://127.0.0.1:{}/", fixture.port);
    let web = d.cli(&["-s", "web", "web", &url]);
    assert_eq!(web["status"], "ok", "{web}");
    let web_id = web["pane"].as_u64().unwrap();
    let capture = d.rpc("capture", json!({"session": "web", "pane": web_id}));
    let text = capture["text"].as_str().unwrap();
    assert!(text.contains("Local app preview"), "{text}");
    assert!(text.contains("Fixture content"), "{text}");
    assert!(!text.contains("hidden-script"));
    assert!(!text.contains("hidden-style"));

    let frame = d.rpc("frame", json!({"session": "web"}));
    assert_eq!(pane(&frame, web_id)["kind"], "web");
    assert_eq!(frame["focus"], web_id);
    assert!(
        pane(&frame, web_id)["lines"]
            .to_string()
            .contains("Local app preview")
    );

    let redirect = d.rpc(
        "web",
        json!({"session": "web", "url": format!("http://127.0.0.1:{}/redirect", fixture.port)}),
    );
    assert_eq!(redirect["status"], "ok");

    let secret = d.path("local-file.html");
    fs::write(&secret, "local file must not be displayed").unwrap();
    for bad in [
        format!("http://127.0.0.1:{}/missing", fixture.port),
        format!("http://127.0.0.1:{}/file-redirect", fixture.port),
        format!("file://{}", secret.display()),
    ] {
        let result = d.rpc("web", json!({"session": "web", "url": bad}));
        assert_ne!(result["status"], "ok", "{bad}: {result}");
        let cap = d.rpc("capture", json!({"session": "web", "pane": result["pane"]}));
        assert!(
            !cap["text"]
                .as_str()
                .unwrap()
                .contains("local file must not be displayed")
        );
    }

    let split = d.rpc(
        "split",
        json!({
            "session": "web",
            "pane": shell,
            "command": os_cmd(
                "printf 'Visit https://example.test/app\\nListening on localhost:4317\\n'; sleep 60",
                "Write-Output 'Visit https://example.test/app'; Write-Output 'Listening on localhost:4317'; Start-Sleep -Seconds 60"
            )
        }),
    );
    let detected_id = split["pane"].as_u64().unwrap();
    let status = poll("detected URLs", || {
        let s = d.rpc("status", json!({"session": "web"}));
        let urls = pane(&s, detected_id)["urls"].as_array().unwrap();
        (urls.len() >= 2, s)
    });
    let urls = pane(&status, detected_id)["urls"].as_array().unwrap();
    assert!(urls.contains(&json!("https://example.test/app")));
    assert!(urls.contains(&json!("http://127.0.0.1:4317")));

    let result = d.rpc("open-url", json!({"session": "web", "pane": detected_id}));
    assert_eq!(result["url"], "https://example.test/app");
    poll("browser launch", || {
        let text = fs::read_to_string(&opened).unwrap_or_default();
        (text.trim() == "https://example.test/app", json!(text))
    });
}

#[test]
fn layout_modes_zoom_float_swap_and_resize() {
    let d = D::local();
    d.rpc("new-session", json!({"name": "layout"}));
    let a = ids(&d.rpc("frame", json!({"session": "layout"})))[0];
    let b = d.rpc("split", json!({"session": "layout", "dir": "vertical"}))["pane"]
        .as_u64()
        .unwrap();
    let c = d.rpc("split", json!({"session": "layout", "dir": "horizontal"}))["pane"]
        .as_u64()
        .unwrap();
    let frame = || {
        d.rpc(
            "frame",
            json!({"session": "layout", "cols": 120, "rows": 36}),
        )
    };
    let geometry = |f: &Value| -> Vec<Value> {
        f["panes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| json!([p["id"], p["x"], p["y"], p["w"], p["h"]]))
            .collect()
    };

    let tile = frame();
    assert_eq!(tile["mode"], "tile");
    assert_eq!(ids(&tile), vec![a, b, c]);
    assert_eq!(pane(&tile, a)["x"], 0);
    assert_eq!(pane(&tile, b)["x"], pane(&tile, c)["x"]);
    assert!(pane(&tile, c)["y"].as_u64() > pane(&tile, b)["y"].as_u64());

    d.rpc("focus", json!({"session": "layout", "pane": a}));
    assert_eq!(
        d.rpc(
            "layout-mode",
            json!({"session": "layout", "mode": "scroll"})
        )["mode"],
        "scroll"
    );
    let scroll = frame();
    assert_eq!(scroll["mode"], "scroll");
    for p in scroll["panes"].as_array().unwrap() {
        assert_eq!(p["w"], 60);
        assert_eq!(p["h"], 35);
        assert_eq!(p["y"], 0);
    }
    assert_eq!(pane(&scroll, b)["x"], 60);

    d.rpc(
        "layout-mode",
        json!({"session": "layout", "mode": "canvas"}),
    );
    let canvas = frame();
    assert_eq!(canvas["mode"], "canvas");
    assert_eq!(pane(&canvas, b)["x"], 6);
    assert_eq!(pane(&canvas, b)["y"], 3);
    assert_ne!(geometry(&canvas), geometry(&tile));

    d.rpc("layout-mode", json!({"session": "layout", "mode": "tile"}));
    assert_eq!(geometry(&frame()), geometry(&tile));

    d.rpc("focus", json!({"session": "layout", "pane": b}));
    assert_eq!(d.rpc("zoom", json!({"session": "layout"}))["zoomed"], true);
    let zoom = frame();
    assert_eq!(ids(&zoom), vec![b]);
    assert_eq!(pane(&zoom, b)["w"], 120);
    assert_eq!(pane(&zoom, b)["h"], 35);
    assert_eq!(d.rpc("zoom", json!({"session": "layout"}))["zoomed"], false);
    assert_eq!(geometry(&frame()), geometry(&tile));

    assert_eq!(
        d.rpc("float", json!({"session": "layout", "pane": c}))["floating"],
        true
    );
    assert_eq!(pane(&frame(), c)["floating"], true);
    assert_eq!(
        pane(&d.rpc("status", json!({"session": "layout"})), c)["floating"],
        true
    );
    assert_eq!(
        d.rpc("float", json!({"session": "layout", "pane": c}))["floating"],
        false
    );
    assert_eq!(pane(&frame(), c)["floating"], false);

    d.rpc("focus", json!({"session": "layout", "pane": a}));
    let swapped = d.rpc("swap", json!({"session": "layout"}));
    assert_eq!(swapped["swapped"], json!([a, b]));
    let after = frame();
    assert_eq!(ids(&after), vec![b, a, c]);
    assert_eq!(pane(&after, b)["x"], 0);

    let before_width = pane(&after, b)["w"].as_u64().unwrap();
    d.rpc(
        "resize",
        json!({"session": "layout", "pane": b, "delta": 0.2}),
    );
    let resized = frame();
    assert!(pane(&resized, b)["w"].as_u64().unwrap() > before_width);

    // Layout mode belongs to each tab.
    d.rpc(
        "layout-mode",
        json!({"session": "layout", "mode": "canvas"}),
    );
    d.rpc("new-tab", json!({"session": "layout"}));
    assert_eq!(frame()["mode"], "tile");
    d.rpc("select-tab", json!({"session": "layout", "index": 0}));
    assert_eq!(frame()["mode"], "canvas");
}

#[test]
fn attach_renders_frames_after_detach() {
    let d = D::local();
    d.rpc("new-session", json!({"name": "work"}));
    let attached = d.rpc(
        "attach",
        json!({"session": "work", "cols": 100, "rows": 30}),
    );
    assert_eq!(attached["attached"], 1);
    assert_eq!(attached["cols"], 100);
    let id = ids(&attached)[0];

    d.rpc(
        "send-keys",
        json!({"session": "work", "keys": os_cmd("printf 'before-%s\\n' detach", "Write-Output ('before-' + 'detach')"), "submit": true}),
    );
    let contains = |f: &Value, needle: &str| pane(f, id)["lines"].to_string().contains(needle);
    poll("initial frame output", || {
        let f = d.rpc("frame", json!({"session": "work"}));
        (contains(&f, "before-detach"), f)
    });

    d.rpc("detach", json!({"session": "work"}));
    let status = d.rpc("status", json!({"session": "work"}));
    assert_eq!(status["detached"], true);
    assert_eq!(status["attached"], 0);

    d.rpc(
        "send-keys",
        json!({"session": "work", "keys": os_cmd("printf 'while-%s\\n' detached", "Write-Output ('while-' + 'detached')"), "submit": true}),
    );
    poll("output while detached", || {
        let c = d.rpc("capture", json!({"session": "work"}));
        (c["text"].as_str().unwrap().contains("while-detached"), c)
    });

    let again = d.rpc("attach", json!({"session": "work", "cols": 90, "rows": 24}));
    assert_eq!(again["attached"], 1);
    assert_eq!(again["cols"], 90);
    assert_eq!(again["rows"], 24);
    assert_eq!(ids(&again), vec![id]);
    assert!(contains(&again, "before-detach"), "{again}");
    assert!(contains(&again, "while-detached"), "{again}");
    assert_eq!(
        d.rpc("status", json!({"session": "work"}))["detached"],
        false
    );

    let second = d.rpc("attach", json!({"session": "work"}));
    assert_eq!(second["attached"], 2);
    d.rpc("client-detach", json!({"session": "work"}));
    assert_eq!(d.rpc("frame", json!({"session": "work"}))["attached"], 1);
    d.rpc("client-detach", json!({"session": "work"}));
    let status = d.rpc("status", json!({"session": "work"}));
    assert_eq!(status["attached"], 0);
    assert_eq!(status["detached"], true);
}

#[test]
fn status_reports_all_agent_state_badges() {
    let d = D::local();
    d.rpc("new-session", json!({"name": "agents"}));
    let commands = if cfg!(windows) {
        [
            (
                "active",
                "while ($true) { Write-Output 'codex working now'; Start-Sleep -Milliseconds 100 } # codex",
            ),
            (
                "waiting",
                "Write-Output 'Allow this command? [y/n]'; Start-Sleep -Seconds 60 # codex",
            ),
            (
                "idle",
                "Write-Output 'finished work'; Start-Sleep -Seconds 60 # codex",
            ),
            (
                "error",
                "Write-Output 'error: could not compile'; Start-Sleep -Seconds 60 # codex",
            ),
            ("exited", "Write-Output 'finished work'; exit 0 # codex"),
        ]
    } else {
        [
            (
                "active",
                "while :; do echo codex working now; sleep 0.1; done # codex",
            ),
            (
                "waiting",
                "printf 'Allow this command? [y/n]\\n'; sleep 60 # codex",
            ),
            ("idle", "printf 'finished work\\n'; sleep 60 # codex"),
            (
                "error",
                "printf 'error: could not compile\\n'; sleep 60 # codex",
            ),
            ("exited", "printf 'finished work\\n'; exit 0 # codex"),
        ]
    };
    let mut expected = Vec::new();
    for (state, command) in commands {
        // Keep each agent in its own tab so rendering does not narrow the pane.
        let tab = d.rpc("new-tab", json!({"session": "agents", "name": state}));
        let p = d.rpc(
            "split",
            json!({"session": "agents", "pane": tab["pane"], "command": command}),
        )["pane"]
            .as_u64()
            .unwrap();
        d.rpc(
            "kill-pane",
            json!({"session": "agents", "pane": tab["pane"]}),
        );
        expected.push((p, state));
    }
    let status = poll("all agent badges", || {
        let s = d.rpc("status", json!({"session": "agents"}));
        let done = expected
            .iter()
            .all(|(id, state)| pane(&s, *id)["state"] == *state);
        (done, s)
    });
    for (id, state) in &expected {
        assert_eq!(pane(&status, *id)["state"], *state);
        assert_eq!(pane(&status, *id)["agent"], "codex");
    }
    let cli = d.cli(&["-s", "agents", "status"]);
    for (id, state) in &expected {
        if *state != "active" {
            assert_eq!(pane(&cli, *id)["state"], *state);
        }
    }
    for (index, (id, state)) in expected.into_iter().enumerate() {
        d.rpc(
            "select-tab",
            json!({"session": "agents", "index": index + 1}),
        );
        let frame = d.rpc("frame", json!({"session": "agents"}));
        if state != "active" {
            assert_eq!(pane(&frame, id)["state"], state);
        }
    }
}

#[test]
fn committed_smoke_script_runs() {
    #[cfg(unix)]
    let mut cmd = Command::new("/bin/sh");
    #[cfg(windows)]
    let mut cmd = Command::new(windows_sh());
    cmd.arg(concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/smoke.sh"))
        .env("SPACEMUX_BIN", env!("CARGO_BIN_EXE_spacemux"));
    // The smoke script has its own bounded waits; give it more time than a
    // single startup check.
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "smoke script failed:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
