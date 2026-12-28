use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct D {
    dir: tempfile::TempDir,
    child: Child,
}

impl D {
    fn new() -> Self {
        let dir = tempfile::Builder::new().prefix("smx-d").tempdir().unwrap();
        let child = Command::new(env!("CARGO_BIN_EXE_spacemux"))
            .arg("daemon")
            .env(
                "SPACEMUX_SOCKET",
                dir.path().join("private").join("endpoint"),
            )
            .env("SPACEMUX_HOME", dir.path().join("home"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let d = Self { dir, child };
        let start = Instant::now();
        while d.try_rpc("ping", json!({})).is_err() {
            assert!(
                start.elapsed() < Duration::from_secs(15),
                "daemon did not start"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        d
    }

    fn endpoint(&self) -> spacemux::ipc::Endpoint {
        spacemux::ipc::Endpoint {
            path: self.dir.path().join("private").join("endpoint"),
            transport: spacemux::ipc::Transport::native(),
        }
    }

    fn try_rpc(&self, method: &str, mut params: Value) -> anyhow::Result<Value> {
        params["session"] = json!("main");
        self.endpoint().call(method, params)
    }

    fn rpc(&self, method: &str, params: Value) -> Value {
        self.try_rpc(method, params)
            .unwrap_or_else(|e| panic!("{method}: {e:#}"))
    }

    fn output(&self, pane: u64) -> String {
        let r = self.rpc("pty_poll", json!({"panes": [{"pane": pane}]}));
        let data = r["panes"][0]["data"].as_str().unwrap();
        String::from_utf8_lossy(&STANDARD.decode(data).unwrap()).to_string()
    }
}

impl Drop for D {
    fn drop(&mut self) {
        let _ = self.try_rpc("shutdown", json!({}));
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(3) {
            if self.child.try_wait().ok().flatten().is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn desktop_streams_raw_input_and_preserves_paired_web_panes() {
    let d = D::new();
    let v = d.rpc("desktop_attach", json!({}));
    let shell = v["panes"][0]["id"].as_u64().unwrap();

    for bad in [
        "file:///etc/passwd",
        "javascript:alert(1)",
        "data:text/html,x",
        "about:blank",
    ] {
        assert!(
            d.try_rpc("desktop_open_web", json!({"url": bad})).is_err(),
            "{bad}"
        );
    }
    assert_eq!(
        d.rpc("desktop_view", json!({}))["panes"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // Literal backslashes must reach the terminal unchanged.
    // The literal-backslash check runs on Unix; Windows uses the equivalent PowerShell marker command.
    let input = if cfg!(windows) {
        "Write-Output ('desk' + 'top-marker')\r"
    } else {
        "printf '%s\\n' desk''top-marker 'a\\b'\r"
    };
    d.rpc(
        "pty_input",
        json!({"pane": shell, "data": STANDARD.encode(input)}),
    );
    let start = Instant::now();
    loop {
        let out = d.output(shell);
        if out.contains("desktop-marker") && (cfg!(windows) || out.contains("a\\b")) {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "missing output: {out}"
        );
        std::thread::sleep(Duration::from_millis(80));
    }

    let first = d.rpc("pty_poll", json!({"panes": [{"pane": shell}]}));
    let cursor = first["panes"][0]["cursor"].as_u64().unwrap();
    let next = d.rpc(
        "pty_poll",
        json!({"panes": [{"pane": shell, "cursor": cursor}]}),
    );
    assert_eq!(next["panes"][0]["reset"], false);
    d.rpc("pty_resize", json!({"pane": shell, "cols": 90, "rows": 30}));
    assert!(
        d.try_rpc("pty_resize", json!({"pane": shell, "cols": 0, "rows": 30}))
            .is_err()
    );

    let web = d.rpc(
        "desktop_open_web",
        json!({"url": "http://127.0.0.1:3000/", "pair": shell}),
    );
    let id = web["pane"].as_u64().unwrap();
    assert_eq!(web["shell"].as_u64(), Some(shell));
    let flipped = d.rpc("desktop_flip_web", json!({"pane": id}));
    assert_eq!(flipped["show_shell"], true);

    assert!(
        d.try_rpc(
            "desktop_navigate_web",
            json!({"pane": id, "url": "file:///tmp/x"})
        )
        .is_err()
    );
    d.rpc(
        "desktop_navigate_web",
        json!({"pane": id, "url": "https://example.com/docs"}),
    );
    d.rpc("snapshot", json!({"name": "desktop"}));

    d.rpc("client_detach", json!({}));
    let again = d.rpc("desktop_attach", json!({}));
    assert_eq!(again["panes"][0]["url"], "https://example.com/docs");
    assert_eq!(again["panes"][0]["show_shell"], true);

    let restored = d
        .endpoint()
        .call("restore", json!({"name": "desktop", "session": "restored"}))
        .unwrap();
    assert_eq!(restored["session"], "restored");
    let rv = d
        .endpoint()
        .call("desktop_view", json!({"session": "restored"}))
        .unwrap();
    assert_eq!(rv["panes"][0]["url"], "https://example.com/docs");
    assert_eq!(rv["panes"][0]["show_shell"], true);
    let restored_shell = rv["panes"][0]["shell"].as_u64().unwrap();
    assert_ne!(restored_shell, shell);

    let ports = d.rpc("listening_ports", json!({}));
    assert!(ports["ports"].is_array());

    d.rpc("kill_pane", json!({"pane": id}));
    assert!(
        d.try_rpc("pty_poll", json!({"panes": [{"pane": shell}]}))
            .is_err(),
        "closing a web pane must close its paired shell"
    );
}

#[cfg(windows)]
#[test]
fn windows_local_endpoint_is_private_and_loopback_only() {
    let d = D::new();
    let path = d.endpoint().path;
    let descriptor = spacemux::ipc::read_descriptor(&path).unwrap();
    assert_eq!(descriptor.address.ip().to_string(), "127.0.0.1");
    assert!(descriptor.token.len() >= 32);
    spacemux::winsec::verify(path.parent().unwrap(), true).unwrap();
    spacemux::winsec::verify(&path, false).unwrap();
}
