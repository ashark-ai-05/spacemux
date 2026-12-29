//! Operating-system differences for shells, browsers, processes and listening ports.

use anyhow::{Result, bail};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
#[cfg(windows)]
use std::sync::OnceLock;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellCommand {
    pub program: String,
    pub args: Vec<String>,
}

pub fn find_executable(name: &str) -> Option<PathBuf> {
    let p = Path::new(name);
    if p.is_absolute() {
        return p.is_file().then(|| p.to_path_buf());
    }
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths)
        .filter(|d| d.is_absolute())
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

pub fn windows_shell(exists: impl Fn(&str) -> bool, comspec: Option<&str>) -> String {
    for candidate in ["pwsh.exe", "powershell.exe"] {
        if exists(candidate) {
            return candidate.to_string();
        }
    }
    if let Some(c) = comspec.filter(|c| !c.trim().is_empty())
        && exists(c)
    {
        return c.to_string();
    }
    "cmd.exe".to_string()
}

fn is_powershell(program: &str) -> bool {
    let base = program
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(program)
        .to_ascii_lowercase();
    matches!(
        base.as_str(),
        "pwsh" | "pwsh.exe" | "powershell" | "powershell.exe"
    )
}

pub fn windows_command_shell(
    exists: impl Fn(&str) -> bool,
    comspec: Option<&str>,
    command: &str,
) -> ShellCommand {
    // Prefer Windows PowerShell, which is present on every supported Windows version.
    let program = if exists("powershell.exe") {
        "powershell.exe".to_string()
    } else if exists("pwsh.exe") {
        "pwsh.exe".to_string()
    } else {
        windows_shell(&exists, comspec)
    };
    let args = if is_powershell(&program) {
        vec![
            "-NoLogo".into(),
            "-NoProfile".into(),
            "-Command".into(),
            command.into(),
        ]
    } else {
        vec!["/D".into(), "/C".into(), command.into()]
    };
    ShellCommand { program, args }
}

pub fn interactive_shell() -> String {
    #[cfg(windows)]
    {
        static SHELL: OnceLock<String> = OnceLock::new();
        SHELL
            .get_or_init(|| {
                windows_shell(
                    |n| find_executable(n).is_some(),
                    std::env::var("COMSPEC").ok().as_deref(),
                )
            })
            .clone()
    }
    #[cfg(not(windows))]
    {
        unix_shell(std::env::var("SHELL").ok().as_deref())
    }
}

pub fn unix_shell(shell: Option<&str>) -> String {
    shell
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("/bin/sh")
        .to_string()
}

pub fn command_shell(command: &str) -> ShellCommand {
    #[cfg(windows)]
    {
        windows_command_shell(
            |n| find_executable(n).is_some(),
            std::env::var("COMSPEC").ok().as_deref(),
            command,
        )
    }
    #[cfg(not(windows))]
    {
        ShellCommand {
            program: "sh".into(),
            args: vec!["-lc".into(), command.into()],
        }
    }
}

pub fn shell_command(command: &str) -> Command {
    let c = command_shell(command);
    let mut cmd = Command::new(c.program);
    cmd.args(c.args);
    cmd
}

/// Validate a web URL. Only absolute http:// and https:// URLs with a host are allowed.
pub fn validate_web_url(url: &str) -> Result<()> {
    if url
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || c == '\\')
    {
        bail!("invalid URL: whitespace, control characters and backslashes are not allowed");
    }
    let Some((scheme, rest)) = url.split_once("://") else {
        bail!("only http:// and https:// URLs are allowed");
    };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        bail!("only http:// and https:// URLs are allowed");
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let hostport = authority.rsplit('@').next().unwrap_or("");
    if hostport.is_empty() {
        bail!("URL must contain a host");
    }
    let (host, port) = if let Some(v6) = hostport.strip_prefix('[') {
        let Some((host, tail)) = v6.split_once(']') else {
            bail!("invalid IPv6 URL");
        };
        if host.parse::<std::net::Ipv6Addr>().is_err() {
            bail!("invalid IPv6 URL");
        }
        if tail.is_empty() {
            (host, None)
        } else if let Some(p) = tail.strip_prefix(':') {
            (host, Some(p))
        } else {
            bail!("invalid IPv6 URL");
        }
    } else {
        match hostport.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (hostport, None),
        }
    };
    if host.is_empty() || host.contains(['[', ']', '<', '>', '"', '\'']) {
        bail!("URL must contain a valid host");
    }
    if let Some(p) = port
        && (p.is_empty()
            || !p.bytes().all(|b| b.is_ascii_digit())
            || p.parse::<u16>().map_or(true, |n| n == 0))
    {
        bail!("invalid URL port");
    }
    Ok(())
}

pub fn browser_command(os: &str, url: &str) -> Result<Command> {
    validate_web_url(url)?;
    match os {
        "macos" => {
            let mut c = Command::new("open");
            c.arg(url);
            Ok(c)
        }
        "windows" => {
            if url.contains('"') {
                bail!("URL contains a double quote that cannot be passed safely to cmd.exe");
            }
            // Pass the URL through the environment so cmd.exe does not interpret
            // characters such as &, % or ^ in the URL itself.
            let mut c = Command::new("cmd.exe");
            c.env("SPACEMUX_BROWSER_URL", url);
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                c.raw_arg("/D /V:OFF /C start \"\" \"%SPACEMUX_BROWSER_URL%\"");
            }
            #[cfg(not(windows))]
            {
                c.args(["/D", "/V:OFF", "/C", "start", "", "%SPACEMUX_BROWSER_URL%"]);
            }
            Ok(c)
        }
        _ => {
            let mut c = Command::new("xdg-open");
            c.arg(url);
            Ok(c)
        }
    }
}

fn browser_command_with_override(os: &str, url: &str, custom: Option<&str>) -> Result<Command> {
    validate_web_url(url)?;
    if let Some(program) = custom.map(str::trim).filter(|p| !p.is_empty()) {
        // Pass the validated URL directly as one argument, without a shell.
        let mut c = Command::new(program);
        c.arg(url);
        return Ok(c);
    }
    browser_command(os, url)
}

pub fn open_url(url: &str) -> Result<String> {
    let custom = std::env::var("SPACEMUX_BROWSER").ok();
    let mut cmd = browser_command_with_override(std::env::consts::OS, url, custom.as_deref())?;
    let program = cmd.get_program().to_string_lossy().to_string();
    let spawned = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    match spawned {
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            Ok(format!("{program} {url}"))
        }
        Err(_) => Ok(format!("would run: {program} {url}")),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
pub struct ListeningPort {
    pub pid: u32,
    pub address: String,
    pub port: u16,
}

fn split_endpoint(endpoint: &str) -> Option<(String, u16)> {
    let (addr, port) = endpoint.rsplit_once(':')?;
    let port: u16 = port.parse().ok()?;
    if port == 0 || addr.is_empty() {
        return None;
    }
    Some((addr.trim_matches(['[', ']']).to_string(), port))
}

/// Parse `netstat -ano` output, keeping listening TCP sockets.
pub fn parse_netstat(text: &str) -> Vec<ListeningPort> {
    let mut out = Vec::new();
    for line in text.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() != 5 || !cols[0].eq_ignore_ascii_case("TCP") {
            continue;
        }
        // Windows localizes the state column. A listening socket has an
        // unspecified foreign endpoint, which is independent of language.
        let foreign = cols[2];
        let listening = cols[3].eq_ignore_ascii_case("LISTENING")
            || foreign == "0.0.0.0:0"
            || foreign == "[::]:0";
        if !listening {
            continue;
        }
        let (Some((address, port)), Ok(pid)) = (split_endpoint(cols[1]), cols[4].parse::<u32>())
        else {
            continue;
        };
        out.push(ListeningPort { pid, address, port });
    }
    out.sort();
    out.dedup();
    out
}

/// Parse `lsof -nP -iTCP -sTCP:LISTEN -Fpn` field output.
pub fn parse_lsof(text: &str) -> Vec<ListeningPort> {
    let mut out = Vec::new();
    let mut pid = None;
    for line in text.lines() {
        if let Some(p) = line.strip_prefix('p') {
            pid = p.parse().ok();
        } else if let Some(n) = line.strip_prefix('n')
            && let (Some(pid), Some((address, port))) = (pid, split_endpoint(n))
        {
            out.push(ListeningPort { pid, address, port });
        }
    }
    out.sort();
    out.dedup();
    out
}

pub fn listening_ports() -> Vec<ListeningPort> {
    if cfg!(windows) {
        let mut c = Command::new("netstat");
        c.arg("-ano");
        hide_console(&mut c);
        c.output()
            .map(|o| parse_netstat(&String::from_utf8_lossy(&o.stdout)))
            .unwrap_or_default()
    } else {
        Command::new("lsof")
            .args(["-nP", "-iTCP", "-sTCP:LISTEN", "-Fpn"])
            .stderr(Stdio::null())
            .output()
            .map(|o| parse_lsof(&String::from_utf8_lossy(&o.stdout)))
            .unwrap_or_default()
    }
}

pub fn hide_console(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}

#[cfg(windows)]
pub fn windows_processes() -> Vec<(u32, u32, String)> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    let mut rows = Vec::new();
    // SAFETY: the snapshot handle is checked and closed; the entry is initialized
    // with its correct size before being passed to the ToolHelp functions.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return rows;
        }
        let mut e = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut ok = Process32FirstW(snap, &mut e);
        while ok != 0 {
            let len = e
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(e.szExeFile.len());
            rows.push((
                e.th32ProcessID,
                e.th32ParentProcessID,
                String::from_utf16_lossy(&e.szExeFile[..len]),
            ));
            ok = Process32NextW(snap, &mut e);
        }
        CloseHandle(snap);
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_windows_netstat_listeners() {
        let sample = "\r\nActive Connections\r\n\r\n  Proto  Local Address          Foreign Address        State           PID\r\n  TCP    0.0.0.0:135            0.0.0.0:0              LISTENING       1024\r\n  TCP    127.0.0.1:3000         0.0.0.0:0              LISTENING       4242\r\n  TCP    127.0.0.1:3000         127.0.0.1:50122        ESTABLISHED     4242\r\n  TCP    [::]:5173              [::]:0                 LISTENING       5151\r\n  TCP    [::1]:8080             [::]:0                 ABHÖREN         6000\r\n  TCP    192.168.1.2:50000      93.184.216.34:443      TIME_WAIT       0\r\n  UDP    0.0.0.0:5353           *:*                                    2222\r\n  TCP    broken                 0.0.0.0:0              LISTENING       x\r\n";
        assert_eq!(
            parse_netstat(sample),
            vec![
                ListeningPort {
                    pid: 1024,
                    address: "0.0.0.0".into(),
                    port: 135
                },
                ListeningPort {
                    pid: 4242,
                    address: "127.0.0.1".into(),
                    port: 3000
                },
                ListeningPort {
                    pid: 5151,
                    address: "::".into(),
                    port: 5173
                },
                ListeningPort {
                    pid: 6000,
                    address: "::1".into(),
                    port: 8080
                },
            ]
        );
    }

    #[test]
    fn parses_lsof_listeners() {
        let p = parse_lsof("p10\nf3\nn*:3000\nf4\nn[::1]:5173\np11\nf5\nn127.0.0.1:8000\n");
        assert_eq!(p.len(), 3);
        assert_eq!(p[1].address, "::1");
        assert_eq!(p[2].pid, 11);
    }

    #[test]
    fn selects_shells_in_order() {
        assert_eq!(unix_shell(Some("/bin/zsh")), "/bin/zsh");
        assert_eq!(unix_shell(None), "/bin/sh");
        assert_eq!(unix_shell(Some("")), "/bin/sh");
        assert_eq!(windows_shell(|_| true, Some("custom.exe")), "pwsh.exe");
        assert_eq!(
            windows_shell(|n| n == "powershell.exe", Some("custom.exe")),
            "powershell.exe"
        );
        assert_eq!(
            windows_shell(|n| n == "custom.exe", Some("custom.exe")),
            "custom.exe"
        );
        assert_eq!(windows_shell(|_| false, None), "cmd.exe");
        let ps = windows_command_shell(|_| true, None, "Write-Output hi");
        assert_eq!(ps.program, "powershell.exe");
        assert_eq!(
            ps.args,
            ["-NoLogo", "-NoProfile", "-Command", "Write-Output hi"]
        );
        let cmd = windows_command_shell(|_| false, None, "echo hi");
        assert_eq!(cmd.program, "cmd.exe");
        assert_eq!(cmd.args, ["/D", "/C", "echo hi"]);
    }

    #[test]
    fn custom_browser_receives_validated_url_as_one_argument() {
        let url = "https://example.com/a?x=1&y=2";
        for os in ["linux", "macos", "windows"] {
            let c = browser_command_with_override(os, url, Some("  custom browser  ")).unwrap();
            assert_eq!(c.get_program(), "custom browser");
            assert_eq!(
                c.get_args().collect::<Vec<_>>(),
                vec![std::ffi::OsStr::new(url)]
            );
            for empty in [None, Some(""), Some("   ")] {
                let fallback = browser_command_with_override(os, url, empty).unwrap();
                assert_eq!(
                    fallback.get_program(),
                    browser_command(os, url).unwrap().get_program()
                );
            }
            for bad in ["file:///etc/passwd", "javascript:alert(1)", "--help"] {
                assert!(browser_command_with_override(os, bad, Some("custom")).is_err());
            }
        }
    }

    #[test]
    fn builds_browser_commands_and_rejects_unsafe_urls() {
        let url = "https://example.com/a?x=1&y=2";
        assert_eq!(browser_command("macos", url).unwrap().get_program(), "open");
        assert_eq!(
            browser_command("linux", url).unwrap().get_program(),
            "xdg-open"
        );
        assert_eq!(
            browser_command("windows", url).unwrap().get_program(),
            "cmd.exe"
        );
        for good in [
            url,
            "http://localhost:3000",
            "http://[::1]:8080/",
            "HTTP://example.com",
        ] {
            assert!(validate_web_url(good).is_ok(), "{good}");
        }
        for bad in [
            "",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,hello",
            "about:blank",
            "tauri://localhost",
            "http://",
            "http:///path",
            "https://example.com:99999",
            " https://example.com",
            "https://example.com/\n",
            "http://example.com\\@evil.test",
        ] {
            assert!(validate_web_url(bad).is_err(), "{bad:?}");
            assert!(browser_command("linux", bad).is_err(), "{bad:?}");
        }
        assert!(browser_command("windows", "https://example.com/\"&calc").is_err());
    }
}
