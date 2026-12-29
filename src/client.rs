//! Local JSON request client for the daemon.

use crate::ipc::Endpoint;
use anyhow::{Result, anyhow, bail};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

pub fn call(method: &str, params: Value) -> Result<Value> {
    Endpoint::native().call(method, params)
}

pub fn daemon_alive() -> bool {
    Endpoint::native().alive()
}

pub fn ensure_daemon() -> Result<()> {
    ensure_daemon_with(|| std::env::current_exe().map_err(Into::into))
}

/// Start the daemon from an explicit executable, detached from this process.
pub fn ensure_daemon_from(exe: &Path) -> Result<()> {
    ensure_daemon_with(|| Ok(exe.to_path_buf()))
}

/// Launch configuration used by the desktop app, which can host the daemon itself.
pub struct DaemonLaunch {
    pub exe: PathBuf,
    pub arg: String,
    pub cwd: Option<PathBuf>,
}

pub fn ensure_daemon_launch(launch: DaemonLaunch) -> Result<()> {
    ensure_with(|| Ok(launch))
}

fn ensure_daemon_with(exe: impl FnOnce() -> Result<PathBuf>) -> Result<()> {
    ensure_with(|| {
        Ok(DaemonLaunch {
            exe: exe()?,
            arg: "daemon".into(),
            cwd: None,
        })
    })
}

fn ensure_with(exe: impl FnOnce() -> Result<DaemonLaunch>) -> Result<()> {
    let ep = Endpoint::native();
    if ep.alive() {
        return Ok(());
    }
    let path = &ep.path;
    if std::fs::symlink_metadata(path).is_ok() {
        // Do not silently change an existing socket's directory or start a
        // replacement when the existing endpoint fails security checks.
        ep.verify()?;
    }
    let launch = exe()?;
    let exe = launch.exe;
    let mut cmd = Command::new(&exe);
    if let Some(cwd) = launch.cwd {
        cmd.current_dir(cwd);
    }
    cmd.arg(launch.arg)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Keep the daemon alive if the launching terminal or app closes.
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
        // Windows inherits every inheritable handle, regardless of the
        // redirected daemon stdio. If the daemon kept the CLI's output pipe,
        // a caller capturing CLI output would wait until the daemon exited.
        {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Foundation::{
                HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation,
            };
            let handles = [
                std::io::stdin().as_raw_handle(),
                std::io::stdout().as_raw_handle(),
                std::io::stderr().as_raw_handle(),
            ];
            for handle in handles {
                if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
                    // SAFETY: these are the process's standard handles; Rust
                    // duplicates standard handles when a child needs to inherit them.
                    unsafe {
                        SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0);
                    }
                }
            }
        }
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| anyhow!("cannot start daemon {}: {e}", exe.display()))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    for _ in 0..125 {
        if ep.alive() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    bail!("daemon did not start")
}
