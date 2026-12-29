use serde_json::Value;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

struct Env {
    dir: tempfile::TempDir,
    bin: PathBuf,
}

impl Env {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let bin = PathBuf::from(env!("CARGO_BIN_EXE_spacemux"));
        let env = Self { dir, bin };
        let out = env.run(&["start"]);
        assert!(
            out.status.success(),
            "start failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        env
    }

    fn run(&self, args: &[&str]) -> std::process::Output {
        Command::new(&self.bin)
            .args(args)
            .env("SPACEMUX_SOCKET", self.dir.path().join("spacemux.sock"))
            .env("SPACEMUX_HOME", self.dir.path().join("home"))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "command {:?} failed: {}\n{}",
            args,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "bad json from {:?}: {e}\n{}",
                args,
                String::from_utf8_lossy(&out.stdout)
            )
        })
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = self.run(&["shutdown"]);
    }
}

fn wait_capture(env: &Env, session: &str, needle: &str) -> String {
    let start = Instant::now();
    let mut last = String::new();
    while start.elapsed() < Duration::from_secs(8) {
        let v = env.json(&["-s", session, "capture", "--scrollback"]);
        last = v["text"].as_str().unwrap_or("").to_string();
        if last.contains(needle) {
            return last;
        }
        thread::sleep(Duration::from_millis(100));
    }
    panic!("did not see {needle:?} in capture:\n{last}");
}

#[test]
fn daemon_split_pty_snapshot_detach_reattach() {
    let env = Env::new();
    env.json(&["new-session", "work"]);
    let split = env.json(&["-s", "work", "split", "--vertical"]);
    assert!(split["pane"].as_u64().unwrap() > 0);

    env.json(&[
        "-s",
        "work",
        "send-keys",
        "--submit",
        "echo spacemux-pty-marker",
    ]);
    let captured = wait_capture(&env, "work", "spacemux-pty-marker");
    assert!(captured.contains("spacemux-pty-marker"));

    let snap = env.json(&["-s", "work", "snapshot", "demo"]);
    assert_eq!(snap["panes"].as_u64().unwrap(), 2);
    let path = snap["path"].as_str().unwrap();
    let saved: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(saved["format"], "spacemux-snapshot-v1");
    let scroll = saved["panes"].as_array().unwrap().iter().any(|p| {
        p["scrollback"]
            .as_str()
            .unwrap_or("")
            .contains("spacemux-pty-marker")
    });
    assert!(scroll, "snapshot should keep scrollback");

    let detached = env.json(&["-s", "work", "detach"]);
    assert_eq!(detached["detached"], true);

    let listed = env.json(&["list"]);
    let work = listed["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "work")
        .expect("work session survived detach");
    assert_eq!(work["panes"].as_u64().unwrap(), 2);

    let again = wait_capture(&env, "work", "spacemux-pty-marker");
    assert!(again.contains("spacemux-pty-marker"));

    let restored = env.json(&["restore", "demo", "--into", "work-restored"]);
    assert_eq!(restored["session"], "work-restored");
    assert_eq!(restored["panes"].as_u64().unwrap(), 2);
    let status = env.json(&["-s", "work-restored", "status"]);
    assert_eq!(status["panes"].as_array().unwrap().len(), 2);
}

#[test]
fn component_protocol_and_layout_and_agent_status() {
    let env = Env::new();
    env.json(&["new-session", "tools"]);
    let clock = env.json(&["-s", "tools", "component", "run", "clock"]);
    assert_eq!(clock["component"], "clock");

    let script = env.dir.path().join("widget.sh");
    std::fs::write(
        &script,
        "#!/bin/sh\nread -r _hello\nprintf '%s\\n' '{\"type\":\"render\",\"lines\":[\"external-widget-ok\"]}'\n",
    )
    .unwrap();
    let cmd = format!("sh {}", script.display());
    #[cfg(windows)]
    let cmd = {
        let _ = cmd;
        String::from(
            r#"$null = [Console]::In.ReadLine(); Write-Output '{"type":"render","lines":["external-widget-ok"]}'"#,
        )
    };
    let ext = env.json(&["-s", "tools", "component", "run", "external", "--arg", &cmd]);
    let pane = ext["pane"].as_u64().unwrap().to_string();
    let cap = env.json(&["-s", "tools", "capture", "--pane", &pane]);
    assert!(
        cap["text"]
            .as_str()
            .unwrap_or("")
            .contains("external-widget-ok"),
        "external component render missing: {cap}"
    );

    let layout = env.dir.path().join("dev.toml");
    std::fs::write(
        &layout,
        r#"
name = "from-layout"

[[tabs]]
name = "code"

[tabs.root]
kind = "split"
dir = "vertical"

[tabs.root.first]
kind = "shell"
label = "left"

[tabs.root.second]
kind = "component"
component = "git"
"#,
    )
    .unwrap();
    let applied = env.json(&["layout", "apply", layout.to_str().unwrap()]);
    assert_eq!(applied["session"], "from-layout");
    let status = env.json(&["-s", "from-layout", "status"]);
    assert_eq!(status["panes"].as_array().unwrap().len(), 2);

    env.json(&["-s", "tools", "notify", "build finished"]);
    let status = env.json(&["-s", "tools", "status"]);
    assert!(
        status["notifications"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["message"] == "build finished")
    );
}

#[test]
fn rpc_ping_and_remote_registry() {
    let env = Env::new();
    let pong = env.json(&["rpc", r#"{"method":"ping","params":{}}"#]);
    assert_eq!(pong["pong"], true);
    env.json(&["remote", "add", "lab", "--ssh", "user@example.invalid"]);
    let remotes = env.json(&["remote", "list"]);
    assert_eq!(remotes["remotes"][0]["name"], "lab");
}
