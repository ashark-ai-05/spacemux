//! Pane contents: real PTYs, built-in/external components, and web previews.

use crate::agent::{self, AgentState};
use crate::layout::PaneId;
use anyhow::{Context, Result, anyhow};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PaneKind {
    Shell,
    Component,
    Web,
}

pub struct SharedScreen {
    pub parser: vt100::Parser,
    pub raw: Vec<u8>,
    /// Total number of bytes received, used as a cursor for incremental reads.
    pub total: u64,
    pub last_output: Instant,
    pub exited: bool,
    pub exit_code: Option<u32>,
    redraw: Option<(Instant, String)>,
}

impl SharedScreen {
    fn new(rows: u16, cols: u16) -> Self {
        Self {
            parser: vt100::Parser::new(
                NonZeroU16::new(rows.max(1)).unwrap(),
                NonZeroU16::new(cols.max(1)).unwrap(),
                2000,
            ),
            raw: Vec::new(),
            total: 0,
            last_output: Instant::now(),
            exited: false,
            exit_code: None,
            redraw: None,
        }
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    fn begin_redraw(&mut self) {
        const WINDOW: Duration = Duration::from_secs(1);
        let baseline = match self.redraw.take() {
            Some((at, baseline)) if at.elapsed() < WINDOW => baseline,
            _ => compact_text(&self.parser.screen().contents()),
        };
        self.redraw = Some((Instant::now(), baseline));
    }

    fn push(&mut self, bytes: &[u8]) {
        self.parser.process(bytes);
        self.raw.extend_from_slice(bytes);
        self.total += bytes.len() as u64;
        const CAP: usize = 256 * 1024;
        if self.raw.len() > CAP {
            let drop = self.raw.len() - CAP;
            self.raw.drain(..drop);
        }
        if let Some((at, baseline)) = self.redraw.as_ref() {
            if at.elapsed() < Duration::from_secs(1) {
                // ConPTY repaints the existing screen after a resize. A repaint,
                // including a partial one, is not new output from the process.
                let current = compact_text(&self.parser.screen().contents());
                if baseline.contains(&current) {
                    return;
                }
                self.redraw = None;
            } else {
                self.redraw = None;
            }
        }
        self.last_output = Instant::now();
    }
}

fn compact_text(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

const CONPTY_CURSOR_QUERY: &[u8] = b"\x1b[6n";

/// portable-pty creates Windows consoles with PSEUDOCONSOLE_INHERIT_CURSOR.
/// ConPTY starts by requesting the cursor position and waits for a reply before
/// processing input. The daemon answers once, even when no client is attached.
#[derive(Default)]
#[cfg_attr(not(windows), allow(dead_code))]
struct ConPtyStartup {
    done: bool,
    pending: Vec<u8>,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl ConPtyStartup {
    /// Remove only the initial query, so desktop terminals do not answer it a
    /// second time. Later queries remain available to interactive clients.
    fn feed(&mut self, bytes: &[u8]) -> (Vec<u8>, bool) {
        if bytes.is_empty() {
            return (Vec::new(), false);
        }
        if self.done {
            return (bytes.to_vec(), false);
        }
        self.pending.extend_from_slice(bytes);
        if self.pending.len() < CONPTY_CURSOR_QUERY.len()
            && CONPTY_CURSOR_QUERY.starts_with(&self.pending)
        {
            return (Vec::new(), false);
        }
        self.done = true;
        let mut data = std::mem::take(&mut self.pending);
        if data.starts_with(CONPTY_CURSOR_QUERY) {
            data.drain(..CONPTY_CURSOR_QUERY.len());
            (data, true)
        } else {
            (data, false)
        }
    }

    fn finish(&mut self) -> Vec<u8> {
        self.done = true;
        std::mem::take(&mut self.pending)
    }
}

#[cfg(windows)]
#[derive(Default)]
struct ConPtyReady {
    done: Mutex<bool>,
    changed: std::sync::Condvar,
}

#[cfg(windows)]
impl ConPtyReady {
    fn complete(&self) {
        *self.done.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.changed.notify_all();
    }

    fn wait(&self) {
        let guard = self.done.lock().unwrap_or_else(|e| e.into_inner());
        let (mut guard, _) = self
            .changed
            .wait_timeout_while(guard, Duration::from_secs(3), |done| !*done)
            .unwrap_or_else(|e| e.into_inner());
        *guard = true;
    }
}

pub struct PtyPane {
    master: Box<dyn MasterPty + Send>,
    #[cfg(not(windows))]
    writer: Box<dyn Write + Send>,
    #[cfg(windows)]
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    #[cfg(windows)]
    ready: Arc<ConPtyReady>,
    child: Box<dyn Child + Send + Sync>,
    pub screen: Arc<Mutex<SharedScreen>>,
    pub pid: Option<u32>,
    pub command: String,
}

impl PtyPane {
    pub fn spawn(cwd: &Path, command: Option<&str>, rows: u16, cols: u16) -> Result<Self> {
        let pty = native_pty_system();
        let pair = pty
            .openpty(PtySize {
                rows: rows.max(1),
                cols: cols.max(1),
                pixel_width: 0,
                pixel_height: 0,
            })
            .context("open pty")?;
        let mut cmd = if let Some(command) = command {
            let shell = crate::platform::command_shell(command);
            let mut c = CommandBuilder::new(shell.program);
            c.args(shell.args);
            c
        } else {
            #[cfg(windows)]
            {
                CommandBuilder::new(crate::platform::interactive_shell())
            }
            #[cfg(not(windows))]
            {
                // Preserve portable-pty's login-shell behavior on Unix.
                let mut c = CommandBuilder::new_default_prog();
                c.env("SHELL", crate::platform::interactive_shell());
                c
            }
        };
        cmd.cwd(cwd);
        cmd.env("TERM", "xterm-256color");
        let child = pair.slave.spawn_command(cmd).context("spawn shell")?;
        let pid = child.process_id();
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader().context("pty reader")?;
        let writer = pair.master.take_writer().context("pty writer")?;
        let screen = Arc::new(Mutex::new(SharedScreen::new(rows, cols)));
        let screen_thread = Arc::clone(&screen);
        #[cfg(windows)]
        let writer = Arc::new(Mutex::new(writer));
        #[cfg(windows)]
        let ready = Arc::new(ConPtyReady::default());
        #[cfg(windows)]
        let writer_thread = Arc::clone(&writer);
        #[cfg(windows)]
        let ready_thread = Arc::clone(&ready);
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            #[cfg(windows)]
            let mut startup = ConPtyStartup::default();
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        #[cfg(windows)]
                        let filtered = startup.feed(&buf[..n]);
                        #[cfg(windows)]
                        let bytes = {
                            if filtered.1 {
                                let mut w = writer_thread.lock().unwrap_or_else(|e| e.into_inner());
                                let (row, col) = screen_thread
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .parser
                                    .screen()
                                    .cursor_position();
                                let reply = format!("\x1b[{};{}R", row + 1, col + 1);
                                if let Err(e) =
                                    w.write_all(reply.as_bytes()).and_then(|_| w.flush())
                                {
                                    eprintln!("ConPTY cursor response failed: {e}");
                                }
                            }
                            if startup.done {
                                ready_thread.complete();
                            }
                            filtered.0.as_slice()
                        };
                        #[cfg(not(windows))]
                        let bytes = &buf[..n];
                        if !bytes.is_empty()
                            && let Ok(mut s) = screen_thread.lock()
                        {
                            s.push(bytes);
                        }
                    }
                    Err(_) => break,
                }
            }
            if let Ok(mut s) = screen_thread.lock() {
                #[cfg(windows)]
                {
                    let rest = startup.finish();
                    if !rest.is_empty() {
                        s.push(&rest);
                    }
                }
                s.exited = true;
            }
            #[cfg(windows)]
            ready_thread.complete();
        });
        Ok(Self {
            master: pair.master,
            writer,
            #[cfg(windows)]
            ready,
            child,
            screen,
            pid,
            command: command.unwrap_or("shell").to_string(),
        })
    }

    pub fn write_bytes(&mut self, bytes: &[u8]) -> Result<()> {
        #[cfg(not(windows))]
        {
            self.writer.write_all(bytes)?;
            self.writer.flush()?;
        }
        #[cfg(windows)]
        {
            // The cursor report must reach ConPTY before any user input.
            self.ready.wait();
            let mut w = self.writer.lock().unwrap_or_else(|e| e.into_inner());
            w.write_all(bytes)?;
            w.flush()?;
        }
        Ok(())
    }

    pub fn resize(&mut self, rows: u16, cols: u16) {
        let rows = rows.max(1);
        let cols = cols.max(1);
        #[cfg(windows)]
        {
            let size = self.master.get_size();
            if !matches!(size, Ok(s) if s.rows == rows && s.cols == cols)
                && let Ok(mut s) = self.screen.lock()
            {
                s.begin_redraw();
            }
        }
        let _ = self.master.resize(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        });
        if let Ok(mut s) = self.screen.lock() {
            s.parser.screen_mut().set_size(
                NonZeroU16::new(rows).unwrap(),
                NonZeroU16::new(cols).unwrap(),
            );
        }
    }

    pub fn kill(&mut self) {
        let _ = self.child.kill();
    }

    pub fn refresh_exit(&mut self) {
        if let Ok(Some(status)) = self.child.try_wait()
            && let Ok(mut s) = self.screen.lock()
        {
            s.exited = true;
            s.exit_code = Some(status.exit_code());
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComponentPane {
    pub name: String,
    pub arg: Option<String>,
    pub lines: Vec<String>,
    pub external: bool,
    pub selected: usize,
    pub ports: Vec<(String, String)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebPane {
    pub url: String,
    pub status: String,
    pub lines: Vec<String>,
    pub fetched_ok: bool,
}

pub enum PaneBody {
    Shell(PtyPane),
    Component(ComponentPane),
    Web(WebPane),
}

pub struct Pane {
    #[allow(dead_code)]
    pub id: PaneId,
    pub title: String,
    pub cwd: PathBuf,
    pub kind: PaneKind,
    pub body: PaneBody,
    pub floating: bool,
    #[allow(dead_code)]
    pub sticky: bool,
    pub scroll_offset: usize,
    pub source: Option<String>,
    pub restored_scrollback: Option<String>,
}

impl Pane {
    pub fn visible_text(&self) -> String {
        match &self.body {
            PaneBody::Shell(pty) => {
                let guard = pty.screen.lock().unwrap();
                guard.parser.screen().contents()
            }
            PaneBody::Component(c) => c.lines.join("\n"),
            PaneBody::Web(w) => w.lines.join("\n"),
        }
    }

    pub fn scrollback_text(&self) -> String {
        match &self.body {
            PaneBody::Shell(pty) => {
                let guard = pty.screen.lock().unwrap();
                let mut text = strip_ansi(&String::from_utf8_lossy(&guard.raw));
                if let Some(prev) = &self.restored_scrollback {
                    text = format!("{prev}\n{text}");
                }
                text
            }
            _ => self.visible_text(),
        }
    }

    pub fn lines_for_view(&self, height: u16, width: u16) -> Vec<String> {
        let mut lines: Vec<String> = match &self.body {
            PaneBody::Shell(pty) => {
                let mut guard = pty.screen.lock().unwrap();
                if self.scroll_offset > 0 {
                    guard.parser.screen_mut().set_scrollback(self.scroll_offset);
                } else {
                    guard.parser.screen_mut().set_scrollback(0);
                }
                let rows: Vec<String> = guard
                    .parser
                    .screen()
                    .rows(0, width.max(1))
                    .map(|r| r.trim_end().to_string())
                    .collect();
                guard.parser.screen_mut().set_scrollback(0);
                rows
            }
            PaneBody::Component(c) => c.lines.clone(),
            PaneBody::Web(w) => {
                let mut lines = vec![format!("{}  {}", w.status, w.url)];
                lines.extend(w.lines.clone());
                lines
            }
        };
        if let Some(prev) = &self.restored_scrollback
            && matches!(self.body, PaneBody::Shell(_))
            && self.scroll_offset == 0
        {
            let mut head: Vec<String> = prev
                .lines()
                .rev()
                .take(3)
                .map(|s| format!("~ {s}"))
                .collect();
            head.reverse();
            head.append(&mut lines);
            lines = head;
        }
        lines.truncate(height.max(1) as usize);
        while lines.len() < height as usize {
            lines.push(String::new());
        }
        lines
    }

    pub fn agent_label(&mut self) -> (Option<String>, AgentState) {
        match &mut self.body {
            PaneBody::Shell(pty) => {
                pty.refresh_exit();
                let procs = process_tree(pty.pid);
                let guard = pty.screen.lock().unwrap();
                let text = guard.parser.screen().contents();
                let quiet = guard.last_output.elapsed().as_millis();
                let state = agent::classify(&text, quiet, guard.exited, guard.exit_code);
                let mut label =
                    agent::detect_agent(&procs).or_else(|| agent::detect_agent(&pty.command));
                if label.is_none() {
                    label = agent::detect_build(&procs);
                }
                (label, state)
            }
            PaneBody::Component(_) => (None, AgentState::Idle),
            PaneBody::Web(w) => (
                Some("web".into()),
                if w.fetched_ok {
                    AgentState::Idle
                } else {
                    AgentState::Errored
                },
            ),
        }
    }

    pub fn detected_urls(&self) -> Vec<String> {
        find_urls(&self.scrollback_text())
    }

    pub fn cwd_now(&self) -> PathBuf {
        if let PaneBody::Shell(pty) = &self.body
            && let Some(pid) = pty.pid
            && let Some(cwd) = process_cwd(pid)
        {
            return cwd;
        }
        self.cwd.clone()
    }
}

pub fn strip_ansi(input: &str) -> String {
    let re = Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07]*\x07|\x1b.").unwrap();
    re.replace_all(input, "").replace('\r', "")
}

pub fn find_urls(text: &str) -> Vec<String> {
    let re = Regex::new(r#"https?://[^\s<>\"')\]]+"#).unwrap();
    let mut out = Vec::new();
    for m in re.find_iter(text) {
        let url = m.as_str().trim_end_matches(['.', ',', ';']).to_string();
        if !out.contains(&url) {
            out.push(url);
        }
    }
    let port = Regex::new(r"(?:localhost|127\.0\.0\.1|0\.0\.0\.0):(\d{2,5})").unwrap();
    for cap in port.captures_iter(text) {
        let url = format!("http://127.0.0.1:{}", &cap[1]);
        if !out.contains(&url) {
            out.push(url);
        }
    }
    out
}

pub fn fetch_web(url: &str) -> WebPane {
    let output = Command::new("curl")
        .args([
            "-fsSL",
            "--proto",
            "=http,https",
            "--proto-redir",
            "=http,https",
            "--max-time",
            "6",
            "--max-filesize",
            "2000000",
            "--url",
            url,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output();
    match output {
        Ok(out) if out.status.success() => {
            let html = String::from_utf8_lossy(&out.stdout);
            let lines = html_to_text(&html);
            WebPane {
                url: url.to_string(),
                status: "ok".into(),
                lines,
                fetched_ok: true,
            }
        }
        Ok(out) => WebPane {
            url: url.to_string(),
            status: format!("fetch failed ({})", out.status),
            lines: vec![String::from_utf8_lossy(&out.stderr).trim().to_string()],
            fetched_ok: false,
        },
        Err(err) => WebPane {
            url: url.to_string(),
            status: "curl unavailable".into(),
            lines: vec![err.to_string()],
            fetched_ok: false,
        },
    }
}

pub fn html_to_text(html: &str) -> Vec<String> {
    let script = Regex::new(r"(?is)<script[^>]*>.*?<\/script>|<style[^>]*>.*?</style>").unwrap();
    let cleaned = script.replace_all(html, " ");
    let tags = Regex::new(r"(?is)<br\s*/?>|</p>|</div>|</h[1-6]>|</li>|</tr>").unwrap();
    let with_breaks = tags.replace_all(&cleaned, "\n");
    let strip = Regex::new(r"(?is)<[^>]+>").unwrap();
    let text = strip.replace_all(&with_breaks, " ");
    let text = text
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"");
    text.lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|l| !l.is_empty())
        .take(200)
        .collect()
}

pub use crate::platform::open_url;

fn process_cwd(pid: u32) -> Option<PathBuf> {
    if cfg!(windows) {
        return None;
    }
    let linux = PathBuf::from(format!("/proc/{pid}/cwd"));
    if let Ok(path) = std::fs::read_link(linux) {
        return Some(path);
    }
    let out = Command::new("lsof")
        .args(["-a", "-p", &pid.to_string(), "-d", "cwd", "-Fn"])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines()
        .find_map(|l| l.strip_prefix('n').map(PathBuf::from))
}

pub fn process_tree(root: Option<u32>) -> String {
    let Some(root) = root else {
        return String::new();
    };
    let rows = process_rows();
    let mut want = vec![root];
    let mut found = Vec::new();
    let mut i = 0;
    while i < want.len() {
        let pid = want[i];
        i += 1;
        for (child, ppid, cmd) in &rows {
            if *child == pid || *ppid == pid {
                if !found.contains(cmd) {
                    found.push(cmd.clone());
                }
                if *ppid == pid && !want.contains(child) {
                    want.push(*child);
                }
            }
        }
    }
    found.join("\n")
}

pub fn process_rows() -> Vec<(u32, u32, String)> {
    #[cfg(windows)]
    {
        crate::platform::windows_processes()
    }
    #[cfg(not(windows))]
    {
        let out = Command::new("ps")
            .args(["-axo", "pid=,ppid=,command="])
            .output();
        let Ok(out) = out else {
            return Vec::new();
        };
        let text = String::from_utf8_lossy(&out.stdout);
        let mut rows = Vec::new();
        for line in text.lines() {
            let mut parts = line.split_whitespace();
            let Some(pid) = parts.next().and_then(|s| s.parse().ok()) else {
                continue;
            };
            let Some(ppid) = parts.next().and_then(|s| s.parse().ok()) else {
                continue;
            };
            rows.push((pid, ppid, parts.collect::<Vec<_>>().join(" ")));
        }
        rows
    }
}

pub fn process_ids(root: u32, rows: &[(u32, u32, String)]) -> Vec<u32> {
    let mut want = vec![root];
    let mut i = 0;
    while i < want.len() {
        let pid = want[i];
        i += 1;
        for (child, ppid, _) in rows {
            if *ppid == pid && !want.contains(child) {
                want.push(*child);
            }
        }
    }
    want
}

pub fn run_external_component(command: &str, cwd: &Path) -> Result<Vec<String>> {
    let mut child = crate::platform::shell_command(command)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("spawn component")?;
    if let Some(mut stdin) = child.stdin.take() {
        let hello = serde_json::json!({"type":"hello","cols":80,"rows":24});
        let _ = writeln!(stdin, "{hello}");
    }
    let started = Instant::now();
    loop {
        if let Some(_status) = child.try_wait()? {
            break;
        }
        if started.elapsed() > Duration::from_secs(3) {
            let _ = child.kill();
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let out = child.wait_with_output()?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut lines = Vec::new();
    for line in stdout.lines() {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(line) {
            if v.get("type").and_then(|t| t.as_str()) == Some("render")
                && let Some(arr) = v.get("lines").and_then(|l| l.as_array())
            {
                lines = arr
                    .iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .collect();
            }
        } else if !line.trim().is_empty() {
            lines.push(line.to_string());
        }
    }
    if lines.is_empty() {
        let err = String::from_utf8_lossy(&out.stderr);
        if !err.trim().is_empty() {
            lines.push(err.trim().to_string());
        }
    }
    if lines.is_empty() {
        return Err(anyhow!("component produced no render lines"));
    }
    Ok(lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conpty_startup_answers_only_initial_cursor_query_across_chunks() {
        let initial = b"\x1b[6n\x1b[?9001hPS> ";
        for split in 0..=initial.len() {
            let mut startup = ConPtyStartup::default();
            let (mut out, first) = startup.feed(&initial[..split]);
            let (rest, second) = startup.feed(&initial[split..]);
            out.extend(rest);
            assert!(first ^ second, "split at {split}");
            assert_eq!(out, b"\x1b[?9001hPS> ");
            let (later, answer) = startup.feed(b"\x1b[6n");
            assert_eq!(later, b"\x1b[6n");
            assert!(!answer);
        }

        let mut other = ConPtyStartup::default();
        assert_eq!(other.feed(b"hello"), (b"hello".to_vec(), false));
        let mut partial = ConPtyStartup::default();
        assert_eq!(partial.feed(b"\x1b["), (Vec::new(), false));
        assert_eq!(partial.finish(), b"\x1b[");
    }

    #[test]
    fn resize_redraw_does_not_mark_idle_screen_active() {
        let mut screen = SharedScreen::new(10, 80);
        screen.push(b"finished work\r\n");
        let old = Instant::now() - Duration::from_secs(5);
        screen.last_output = old;

        screen.begin_redraw();
        screen.push(b"\x1b[2J");
        screen.push(b"\x1b[Hfinished");
        screen.push(b" work");
        assert_eq!(screen.last_output, old);
        assert!(screen.parser.screen().contents().contains("finished work"));

        screen.push(b"\r\nnew output");
        assert!(screen.last_output > old);

        screen.last_output = old;
        screen.redraw = Some((old, compact_text(&screen.parser.screen().contents())));
        screen.push(b"\x1b[Hfinished work");
        assert!(screen.last_output > old);

        let mut normal = SharedScreen::new(10, 80);
        normal.last_output = old;
        normal.push(b"output");
        assert!(normal.last_output > old);
    }

    #[test]
    fn finds_urls_and_ports() {
        let urls = find_urls("see https://example.com/docs. listening on localhost:3000");
        assert!(urls.iter().any(|u| u == "https://example.com/docs"));
        assert!(urls.iter().any(|u| u == "http://127.0.0.1:3000"));
    }

    #[test]
    fn strips_html_to_text() {
        let lines =
            html_to_text("<html><style>p{}</style><h1>Hello</h1><p>World &amp; co</p></html>");
        assert!(lines.iter().any(|l| l.contains("Hello")));
        assert!(lines.iter().any(|l| l.contains("World & co")));
    }

    #[test]
    fn strips_ansi() {
        assert_eq!(strip_ansi("\x1b[31mred\x1b[0m"), "red");
    }
}
