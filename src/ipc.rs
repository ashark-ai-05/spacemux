//! Cross-platform local IPC. Unix uses private domain sockets; Windows uses
//! authenticated loopback TCP. The loopback implementation is compiled on every
//! platform so its security properties can be tested everywhere.

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

#[derive(Serialize, Deserialize, Clone)]
pub struct Descriptor {
    pub version: u32,
    pub address: SocketAddr,
    pub token: String,
    pub pid: u32,
}

impl std::fmt::Debug for Descriptor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Descriptor")
            .field("version", &self.version)
            .field("address", &self.address)
            .field("pid", &self.pid)
            .finish_non_exhaustive()
    }
}

fn parent(path: &Path) -> &Path {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    }
}

#[cfg(unix)]
fn secure_dir(dir: &Path) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    match fs::symlink_metadata(dir) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)?;
        }
        Err(e) => return Err(e.into()),
    }
    crate::daemon::verify_socket_dir(dir)
}

#[cfg(unix)]
fn verify_dir(dir: &Path) -> Result<()> {
    crate::daemon::verify_socket_dir(dir)
}

#[cfg(unix)]
fn verify_file(path: &Path) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let m = fs::symlink_metadata(path)?;
    if !m.file_type().is_file() {
        bail!("unsafe IPC file {}: not a regular file", path.display());
    }
    if m.uid() != crate::daemon::current_uid() {
        bail!("unsafe IPC file {}: owned by another user", path.display());
    }
    if m.mode() & 0o7777 != 0o600 {
        bail!("unsafe IPC file {}: expected mode 0600", path.display());
    }
    Ok(())
}

#[cfg(windows)]
fn secure_dir(dir: &Path) -> Result<()> {
    crate::winsec::secure_dir(dir)
}
#[cfg(windows)]
fn verify_dir(dir: &Path) -> Result<()> {
    crate::winsec::verify(dir, true)
}
#[cfg(windows)]
fn verify_file(path: &Path) -> Result<()> {
    crate::winsec::verify(path, false)
}

fn private_options() -> OpenOptions {
    let mut o = OpenOptions::new();
    o.read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o
}

fn random_token() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| anyhow!("cannot generate IPC token: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn check_address(address: SocketAddr) -> Result<()> {
    match address {
        SocketAddr::V4(a) if *a.ip() == Ipv4Addr::LOCALHOST && a.port() != 0 => Ok(()),
        _ => bail!("local IPC address must be 127.0.0.1 with a nonzero port"),
    }
}

pub fn read_descriptor(path: &Path) -> Result<Descriptor> {
    verify_dir(parent(path))?;
    verify_file(path)?;
    let file = File::open(path)?;
    let mut data = Vec::new();
    file.take(16 * 1024 + 1).read_to_end(&mut data)?;
    if data.len() > 16 * 1024 {
        bail!("IPC descriptor is too large");
    }
    // Do not include parser details: they could quote part of the token.
    let d: Descriptor = serde_json::from_slice(&data)
        .map_err(|_| anyhow!("invalid IPC descriptor {}", path.display()))?;
    if d.version != 1 {
        bail!("unsupported IPC descriptor version");
    }
    check_address(d.address)?;
    crate::tcp::validate_token(&d.token)?;
    Ok(d)
}

pub struct LoopbackServer {
    path: PathBuf,
    listener: TcpListener,
    descriptor: Descriptor,
    _lock: File,
}

impl LoopbackServer {
    /// Bind a loopback listener and publish a private descriptor.
    /// Port 0 selects an ephemeral port.
    pub fn bind(path: &Path, port: u16) -> Result<Self> {
        secure_dir(parent(path))?;
        let name = path
            .file_name()
            .ok_or_else(|| anyhow!("invalid IPC path {}", path.display()))?
            .to_string_lossy()
            .to_string();
        let lock_path = parent(path).join(format!("{name}.lock"));
        match fs::symlink_metadata(&lock_path) {
            Ok(_) => verify_file(&lock_path)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        let lock = private_options()
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .with_context(|| format!("cannot open IPC lock {}", lock_path.display()))?;
        #[cfg(windows)]
        crate::winsec::secure_file(&lock_path)?;
        verify_file(&lock_path)?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => {
                bail!("daemon already running at {}", path.display());
            }
            Err(fs::TryLockError::Error(e)) => return Err(e.into()),
        }
        match fs::symlink_metadata(path) {
            Ok(_) => {
                verify_file(path)?;
                if let Ok(old) = read_descriptor(path)
                    && TcpStream::connect_timeout(&old.address, Duration::from_millis(300)).is_ok()
                    && loopback_call(path, "ping", json!({})).is_ok()
                {
                    bail!("daemon already running at {}", path.display());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))?;
        let descriptor = Descriptor {
            version: 1,
            address: listener.local_addr()?,
            token: random_token()?,
            pid: std::process::id(),
        };
        check_address(descriptor.address)?;
        let suffix = random_token()?;
        let tmp = parent(path).join(format!(".{name}.{}.tmp", &suffix[..16]));
        let write = (|| -> Result<()> {
            let mut f = private_options().create_new(true).open(&tmp)?;
            #[cfg(windows)]
            crate::winsec::secure_file(&tmp)?;
            verify_file(&tmp)?;
            f.write_all(&serde_json::to_vec(&descriptor)?)?;
            f.sync_all()?;
            drop(f);
            fs::rename(&tmp, path)?;
            Ok(())
        })();
        if let Err(e) = write {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
        Ok(Self {
            path: path.to_path_buf(),
            listener,
            descriptor,
            _lock: lock,
        })
    }

    pub fn start(&self, daemon: Arc<Mutex<crate::daemon::Daemon>>) -> Result<()> {
        let config =
            crate::tcp::local_config(self.listener.try_clone()?, self.descriptor.token.clone())?;
        crate::tcp::start(config, daemon)
    }
}

impl Drop for LoopbackServer {
    fn drop(&mut self) {
        remove_own_descriptor(&self.path, &self.descriptor.token);
    }
}

fn remove_own_descriptor(path: &Path, token: &str) {
    if let Ok(d) = read_descriptor(path)
        && crate::tcp::constant_time_eq(d.token.as_bytes(), token.as_bytes())
    {
        let _ = fs::remove_file(path);
    }
}

static CLEANUP: OnceLock<(PathBuf, String)> = OnceLock::new();

pub fn cleanup_on_shutdown() {
    if let Some((path, token)) = CLEANUP.get() {
        remove_own_descriptor(path, token);
    }
}

pub fn decode_reply(line: &str) -> Result<Value> {
    let reply: Value = serde_json::from_str(line)?;
    if reply.get("ok").and_then(|v| v.as_bool()) == Some(true) {
        Ok(reply.get("result").cloned().unwrap_or(Value::Null))
    } else {
        bail!(
            "{}",
            reply
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("request failed")
        )
    }
}

pub fn loopback_call(path: &Path, method: &str, params: Value) -> Result<Value> {
    let d = read_descriptor(path)?;
    let mut stream = TcpStream::connect_timeout(&d.address, Duration::from_secs(2))
        .map_err(|e| anyhow!("cannot connect to daemon at {}: {e}", path.display()))?;
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(Duration::from_secs(120)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    let req = json!({"id": 1, "method": method, "params": params});
    let message = format!("{}\n{}\n", json!({"token": d.token}), req);
    stream.write_all(message.as_bytes())?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    decode_reply(&line)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    #[cfg(unix)]
    Unix,
    Loopback,
}

impl Transport {
    pub fn native() -> Self {
        #[cfg(unix)]
        {
            Self::Unix
        }
        #[cfg(not(unix))]
        {
            Self::Loopback
        }
    }
}

#[derive(Debug, Clone)]
pub struct Endpoint {
    pub path: PathBuf,
    pub transport: Transport,
}

impl Endpoint {
    pub fn native() -> Self {
        Self {
            path: crate::daemon::socket_path(),
            transport: Transport::native(),
        }
    }

    pub fn verify(&self) -> Result<()> {
        match self.transport {
            #[cfg(unix)]
            Transport::Unix => crate::daemon::verify_client_socket(&self.path),
            Transport::Loopback => read_descriptor(&self.path).map(|_| ()),
        }
    }

    pub fn call(&self, method: &str, params: Value) -> Result<Value> {
        match self.transport {
            #[cfg(unix)]
            Transport::Unix => {
                let path = &self.path;
                if let Err(e) = crate::daemon::verify_client_socket(path) {
                    if fs::symlink_metadata(path).is_ok()
                        || e.downcast_ref::<std::io::Error>()
                            .is_none_or(|io| io.kind() != std::io::ErrorKind::NotFound)
                    {
                        return Err(e);
                    }
                    bail!("cannot connect to daemon at {}: {e}", path.display());
                }
                let mut stream = std::os::unix::net::UnixStream::connect(path)
                    .map_err(|e| anyhow!("cannot connect to daemon at {}: {e}", path.display()))?;
                let req = json!({"id": 1, "method": method, "params": params});
                writeln!(stream, "{req}")?;
                let mut line = String::new();
                BufReader::new(stream).read_line(&mut line)?;
                decode_reply(&line)
            }
            Transport::Loopback => loopback_call(&self.path, method, params),
        }
    }

    pub fn alive(&self) -> bool {
        match self.transport {
            #[cfg(unix)]
            Transport::Unix => {
                crate::daemon::verify_client_socket(&self.path).is_ok()
                    && std::os::unix::net::UnixStream::connect(&self.path).is_ok()
            }
            Transport::Loopback => {
                // Authenticate: an empty connection would count as a failed login.
                let Ok(d) = read_descriptor(&self.path) else {
                    return false;
                };
                let Ok(mut stream) =
                    TcpStream::connect_timeout(&d.address, Duration::from_millis(500))
                else {
                    return false;
                };
                let timeout = Some(Duration::from_secs(2));
                if stream.set_read_timeout(timeout).is_err()
                    || stream.set_write_timeout(timeout).is_err()
                {
                    return false;
                }
                let msg = format!(
                    "{}\n{}\n",
                    json!({"token": d.token}),
                    json!({"id": 1, "method": "ping", "params": {}})
                );
                if stream.write_all(msg.as_bytes()).is_err() {
                    return false;
                }
                let mut line = String::new();
                BufReader::new(stream).read_line(&mut line).is_ok() && decode_reply(&line).is_ok()
            }
        }
    }
}

#[cfg(windows)]
pub fn windows_default_dir() -> PathBuf {
    if let Some(p) = std::env::var_os("SPACEMUX_HOME").filter(|p| !p.is_empty()) {
        return PathBuf::from(p);
    }
    if let Some(p) = std::env::var_os("LOCALAPPDATA").filter(|p| !p.is_empty()) {
        return PathBuf::from(p).join("spacemux");
    }
    if let Some(p) = std::env::var_os("USERPROFILE").filter(|p| !p.is_empty()) {
        return PathBuf::from(p)
            .join("AppData")
            .join("Local")
            .join("spacemux");
    }
    // Never fall back to a shared temporary directory on Windows.
    PathBuf::from("spacemux-unavailable")
}

#[cfg(windows)]
pub fn serve_loopback(path: &Path, tcp: Option<crate::tcp::TcpConfig>) -> Result<()> {
    let port = match std::env::var("SPACEMUX_LOCAL_PORT") {
        Ok(p) if !p.is_empty() => p
            .parse::<u16>()
            .context("SPACEMUX_LOCAL_PORT must be a port number")?,
        _ => 0,
    };
    let server = LoopbackServer::bind(path, port)?;
    let _ = CLEANUP.set((path.to_path_buf(), server.descriptor.token.clone()));
    let daemon = Arc::new(Mutex::new(crate::daemon::Daemon::new()));
    if let Some(tcp) = tcp {
        crate::tcp::start(tcp, Arc::clone(&daemon))?;
    }
    server.start(daemon)?;
    loop {
        std::thread::park();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix("smx-ipc")
            .tempdir()
            .unwrap()
    }

    fn daemon(dir: &Path) -> Arc<Mutex<crate::daemon::Daemon>> {
        let mut d = crate::daemon::Daemon::new();
        d.home = dir.join("data");
        Arc::new(Mutex::new(d))
    }

    fn raw(d: &Descriptor, first: &str) -> Value {
        let mut s = TcpStream::connect(d.address).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let _ = s.write_all(first.as_bytes());
        let mut line = String::new();
        let _ = BufReader::new(s).read_line(&mut line);
        serde_json::from_str(&line).unwrap_or(Value::Null)
    }

    #[test]
    fn loopback_transport_authenticates_and_cleans_up() {
        let t = temp();
        let path = t.path().join("private").join("daemon.json");
        let server = LoopbackServer::bind(&path, 0).unwrap();
        let d = read_descriptor(&path).unwrap();
        assert_eq!(d.address.ip(), Ipv4Addr::LOCALHOST);
        assert_eq!(d.token.len(), 64);
        assert!(!format!("{d:?}").contains(&d.token));
        server.start(daemon(t.path())).unwrap();
        let ep = Endpoint {
            path: path.clone(),
            transport: Transport::Loopback,
        };
        assert!(ep.alive());
        ep.call("new-session", json!({"name": "loop"})).unwrap();
        let list = ep.call("list", json!({})).unwrap();
        assert_eq!(list["sessions"][0]["name"], "loop");
        assert!(LoopbackServer::bind(&path, 0).is_err());

        let denied = raw(
            &d,
            &format!(
                "{}\n{}\n",
                json!({"token": "wrong-token-0123456789abcdef0123456789"}),
                json!({"method": "new-session", "params": {"name": "intruder"}})
            ),
        );
        assert_eq!(denied["error"], "unauthorized");
        assert_eq!(
            ep.call("list", json!({})).unwrap()["sessions"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        drop(server);
        assert!(!path.exists());
        let next = LoopbackServer::bind(&path, 0).unwrap();
        assert_ne!(read_descriptor(&path).unwrap().token, d.token);
        drop(next);
    }

    #[test]
    fn loopback_transport_enforces_limits_and_lockout() {
        let t = temp();
        let path = t.path().join("private").join("daemon.json");
        let server = LoopbackServer::bind(&path, 0).unwrap();
        server.start(daemon(t.path())).unwrap();
        let d = read_descriptor(&path).unwrap();
        let long = format!("{}\n", "x".repeat(8192));
        assert_eq!(raw(&d, &long)["error"], "request line too long");
        for _ in 0..4 {
            assert_eq!(raw(&d, "{}\n")["error"], "unauthorized");
        }
        let locked = raw(&d, &format!("{}\n", json!({"token": d.token})));
        assert!(
            locked["error"]
                .as_str()
                .unwrap_or("")
                .contains("too many failed authentication attempts"),
            "{locked}"
        );
    }

    #[test]
    fn loopback_rejects_unsafe_descriptors_and_recovers_stale_ones() {
        let t = temp();
        let path = t.path().join("private").join("daemon.json");
        let server = LoopbackServer::bind(&path, 0).unwrap();
        let good = read_descriptor(&path).unwrap();

        let mut bad = good.clone();
        bad.address = "0.0.0.0:1234".parse().unwrap();
        fs::write(&path, serde_json::to_vec(&bad).unwrap()).unwrap();
        assert!(read_descriptor(&path).is_err());

        bad = good.clone();
        bad.token = "short".into();
        fs::write(&path, serde_json::to_vec(&bad).unwrap()).unwrap();
        assert!(read_descriptor(&path).is_err());

        // A crashed daemon leaves a descriptor whose port is closed.
        let closed = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut stale = good.clone();
        stale.address = closed.local_addr().unwrap();
        drop(closed);
        // An unreadable descriptor is left untouched on shutdown.
        drop(server);
        assert!(path.exists());
        fs::remove_file(&path).unwrap();
        let mut f = private_options().create_new(true).open(&path).unwrap();
        f.write_all(&serde_json::to_vec(&stale).unwrap()).unwrap();
        drop(f);
        let recovered = LoopbackServer::bind(&path, 0).unwrap();
        assert_ne!(read_descriptor(&path).unwrap().token, stale.token);
        drop(recovered);
    }

    #[cfg(unix)]
    #[test]
    fn unix_and_loopback_transports_share_the_same_protocol() {
        let t = temp();
        let unix = t.path().join("u").join("s.sock");
        let listener = crate::daemon::bind_socket(&unix).unwrap();
        let d = daemon(t.path());
        let server_daemon = Arc::clone(&d);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let _ = crate::daemon::handle_unix(stream, Arc::clone(&server_daemon));
            }
        });
        let loop_path = t.path().join("l").join("daemon.json");
        let server = LoopbackServer::bind(&loop_path, 0).unwrap();
        server.start(d).unwrap();
        for ep in [
            Endpoint {
                path: unix,
                transport: Transport::Unix,
            },
            Endpoint {
                path: loop_path.clone(),
                transport: Transport::Loopback,
            },
        ] {
            assert!(ep.alive());
            assert_eq!(ep.call("ping", json!({})).unwrap()["pong"], true);
        }

        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&loop_path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read_descriptor(&loop_path).is_err());
        fs::set_permissions(&loop_path, fs::Permissions::from_mode(0o600)).unwrap();
        let link = loop_path.with_file_name("link.json");
        std::os::unix::fs::symlink(&loop_path, &link).unwrap();
        assert!(read_descriptor(&link).is_err());
        assert!(LoopbackServer::bind(&link, 0).is_err());
    }
}
