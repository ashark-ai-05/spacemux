//! Unix-socket JSON request client.

use crate::daemon::socket_path;
use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};
use std::time::Duration;

pub fn call(method: &str, params: Value) -> Result<Value> {
    let path = socket_path();
    if let Err(e) = crate::daemon::verify_client_socket(&path) {
        if std::fs::symlink_metadata(&path).is_ok()
            || e.downcast_ref::<std::io::Error>()
                .is_none_or(|io| io.kind() != std::io::ErrorKind::NotFound)
        {
            return Err(e);
        }
        bail!("cannot connect to daemon at {}: {e}", path.display());
    }
    let mut stream = UnixStream::connect(&path)
        .map_err(|e| anyhow!("cannot connect to daemon at {}: {e}", path.display()))?;
    let req = json!({"id": 1, "method": method, "params": params});
    writeln!(stream, "{req}")?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let reply: Value = serde_json::from_str(&line)?;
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

pub fn daemon_alive() -> bool {
    let path = socket_path();
    crate::daemon::verify_client_socket(&path).is_ok() && UnixStream::connect(path).is_ok()
}

pub fn ensure_daemon() -> Result<()> {
    if daemon_alive() {
        return Ok(());
    }
    let path = socket_path();
    if std::fs::symlink_metadata(&path).is_ok() {
        // Do not silently change an existing socket's directory or start a
        // replacement when the existing endpoint fails security checks.
        crate::daemon::verify_client_socket(&path)?;
    }
    let exe = std::env::current_exe()?;
    Command::new(exe)
        .arg("daemon")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    for _ in 0..50 {
        if daemon_alive() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    bail!("daemon did not start")
}
