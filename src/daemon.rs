//! Workspace daemon: sessions, panes, snapshots, components, remotes.

use crate::agent::AgentState;
use crate::config::{self, PaneSpec};
use crate::layout::{self, Dir, Node, PaneId, Rect};
use crate::pane::{
    ComponentPane, Pane, PaneBody, PaneKind, PtyPane, fetch_web, open_url, run_external_component,
};
use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

#[path = "desktop.rs"]
mod desktop;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LayoutMode {
    Tile,
    Scroll,
    Canvas,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Notification {
    pub level: String,
    pub message: String,
    pub at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CostReport {
    pub session_id: String,
    pub usd: f64,
    pub input_tokens: u64,
    pub output_tokens: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteHost {
    pub name: String,
    pub kind: String,
    pub target: String,
    #[serde(default)]
    pub token_file: Option<String>,
}

pub struct Tab {
    pub name: String,
    pub root: Option<Node>,
    pub focus: PaneId,
    pub zoomed: bool,
    pub mode: LayoutMode,
}

pub struct Session {
    pub name: String,
    pub tabs: Vec<Tab>,
    pub active: usize,
    pub attached: u32,
    pub detached: bool,
}

pub struct Daemon {
    pub sessions: HashMap<String, Session>,
    pub panes: HashMap<PaneId, Pane>,
    pub next_pane: PaneId,
    pub notifications: Vec<Notification>,
    pub costs: Vec<CostReport>,
    pub remotes: Vec<RemoteHost>,
    pub connections: Vec<(PaneId, PaneId)>,
    pub home: PathBuf,
    pub web_pairs: HashMap<PaneId, desktop::WebPair>,
    pub cols: u16,
    pub rows: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SnapPane {
    id: PaneId,
    kind: PaneKind,
    title: String,
    cwd: String,
    command: Option<String>,
    component: Option<String>,
    arg: Option<String>,
    url: Option<String>,
    scrollback: String,
    floating: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    paired_shell: Option<PaneId>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    show_shell: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SnapTab {
    name: String,
    focus: PaneId,
    mode: LayoutMode,
    root: Option<Node>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Snapshot {
    format: String,
    name: String,
    session: String,
    saved_at: u64,
    active: usize,
    tabs: Vec<SnapTab>,
    panes: Vec<SnapPane>,
}

pub fn socket_path() -> PathBuf {
    if let Ok(p) = std::env::var("SPACEMUX_SOCKET") {
        return PathBuf::from(p);
    }
    #[cfg(windows)]
    {
        crate::ipc::windows_default_dir().join("daemon.json")
    }
    #[cfg(unix)]
    {
        if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
            return PathBuf::from(dir).join("spacemux.sock");
        }
        let uid = current_uid();
        PathBuf::from(format!("/tmp/spacemux-{uid}/spacemux.sock"))
    }
}

pub fn data_home() -> PathBuf {
    if let Ok(p) = std::env::var("SPACEMUX_HOME") {
        return PathBuf::from(p);
    }
    #[cfg(windows)]
    {
        crate::ipc::windows_default_dir()
    }
    #[cfg(unix)]
    {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(".local/share/spacemux");
        }
        PathBuf::from("/tmp/spacemux-data")
    }
}

impl Default for Daemon {
    fn default() -> Self {
        Self::new()
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl Daemon {
    pub fn new() -> Self {
        let home = data_home();
        let _ = fs::create_dir_all(home.join("snapshots"));
        let remotes = load_remotes(&home);
        Self {
            sessions: HashMap::new(),
            panes: HashMap::new(),
            next_pane: 1,
            notifications: Vec::new(),
            costs: Vec::new(),
            remotes,
            connections: Vec::new(),
            home,
            web_pairs: HashMap::new(),
            cols: 120,
            rows: 36,
        }
    }

    fn alloc(&mut self) -> PaneId {
        let id = self.next_pane;
        self.next_pane += 1;
        id
    }

    fn spawn_shell(
        &mut self,
        cwd: &Path,
        command: Option<&str>,
        label: Option<&str>,
    ) -> Result<PaneId> {
        let id = self.alloc();
        let pty = PtyPane::spawn(
            cwd,
            command,
            self.rows.saturating_sub(2).max(4),
            self.cols.max(20),
        )?;
        let title = label
            .map(|s| s.to_string())
            .unwrap_or_else(|| command.unwrap_or("shell").to_string());
        self.panes.insert(
            id,
            Pane {
                id,
                title,
                cwd: cwd.to_path_buf(),
                kind: PaneKind::Shell,
                body: PaneBody::Shell(pty),
                floating: false,
                sticky: false,
                scroll_offset: 0,
                source: None,
                restored_scrollback: None,
            },
        );
        Ok(id)
    }

    fn ensure_session(&mut self, name: &str) -> Result<()> {
        if self.sessions.contains_key(name) {
            return Ok(());
        }
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
        let pane = self.spawn_shell(&cwd, None, None)?;
        self.sessions.insert(
            name.to_string(),
            Session {
                name: name.to_string(),
                tabs: vec![Tab {
                    name: "main".into(),
                    root: Some(Node::leaf(pane)),
                    focus: pane,
                    zoomed: false,
                    mode: LayoutMode::Tile,
                }],
                active: 0,
                attached: 0,
                detached: true,
            },
        );
        Ok(())
    }

    fn session_mut(&mut self, name: &str) -> Result<&mut Session> {
        self.sessions
            .get_mut(name)
            .ok_or_else(|| anyhow!("unknown session {name}"))
    }

    fn tab_focus(&self, session: &str) -> Result<PaneId> {
        let s = self
            .sessions
            .get(session)
            .ok_or_else(|| anyhow!("unknown session {session}"))?;
        Ok(s.tabs[s.active].focus)
    }

    fn pane_param(&self, session: &str, params: &Value) -> Result<PaneId> {
        if let Some(id) = params.get("pane").and_then(|v| v.as_u64()) {
            return Ok(id as PaneId);
        }
        self.tab_focus(session)
    }

    fn apply_size(&mut self, params: &Value) {
        if let Some(cols) = params.get("cols").and_then(|v| v.as_u64()) {
            self.cols = cols as u16;
        }
        if let Some(rows) = params.get("rows").and_then(|v| v.as_u64()) {
            self.rows = rows as u16;
        }
    }

    pub fn handle(&mut self, method: &str, params: &Value) -> Result<Value> {
        let session = params
            .get("session")
            .and_then(|v| v.as_str())
            .unwrap_or("main")
            .to_string();
        match method {
            "ping" => Ok(json!({"pong": true, "version": env!("CARGO_PKG_VERSION")})),
            "new_session" | "new-session" => {
                let name = params
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&session)
                    .to_string();
                if self.sessions.contains_key(&name) {
                    bail!("session {name} already exists");
                }
                self.ensure_session(&name)?;
                Ok(json!({"session": name}))
            }
            "list" => Ok(self.list_value()),
            "status" => self.status(&session),
            "split" => self.split(&session, params),
            "focus" => self.focus(&session, params),
            "resize" => self.resize(&session, params),
            "kill_pane" | "kill-pane" => self.kill_pane(&session, params),
            "send_keys" | "send-keys" => self.send_keys(&session, params, false),
            "broadcast" => self.send_keys(&session, params, true),
            "capture" => self.capture(&session, params),
            "snapshot" => self.snapshot(&session, params),
            "restore" => self.restore(params),
            "snapshot_list" | "snapshot-list" => self.snapshot_list(),
            "component" => self.component(&session, params),
            "remote" => self.remote(params),
            "layout_apply" | "layout-apply" => self.layout_apply(params),
            "detach" => {
                let s = self.session_mut(&session)?;
                s.detached = true;
                s.attached = 0;
                Ok(json!({"session": session, "detached": true}))
            }
            "attach" => {
                self.ensure_session(&session)?;
                self.apply_size(params);
                {
                    let s = self.session_mut(&session)?;
                    s.detached = false;
                    s.attached = s.attached.saturating_add(1);
                }
                self.frame(&session)
            }
            "frame" => {
                self.ensure_session(&session)?;
                self.apply_size(params);
                self.frame(&session)
            }
            "client_detach" | "client-detach" => {
                if let Ok(s) = self.session_mut(&session) {
                    s.attached = s.attached.saturating_sub(1);
                    if s.attached == 0 {
                        s.detached = true;
                    }
                }
                Ok(json!({"detached": true}))
            }
            "new_tab" | "new-tab" => self.new_tab(&session, params),
            "close_tab" | "close-tab" => self.close_tab(&session, params),
            "select_tab" | "select-tab" => self.select_tab(&session, params),
            "zoom" => {
                let s = self.session_mut(&session)?;
                let tab = &mut s.tabs[s.active];
                tab.zoomed = !tab.zoomed;
                Ok(json!({"zoomed": tab.zoomed}))
            }
            "layout_mode" | "layout-mode" => self.set_mode(&session, params),
            "notify" => {
                let message = params
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let level = params
                    .get("level")
                    .and_then(|v| v.as_str())
                    .unwrap_or("info")
                    .to_string();
                self.notifications.push(Notification {
                    level,
                    message: message.clone(),
                    at: now(),
                });
                Ok(json!({"notified": message}))
            }
            "web" => self.open_web(&session, params),
            "open_url" | "open-url" => self.open_detected(&session, params),
            "rename" => {
                let new = params
                    .get("name")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow!("name required"))?
                    .to_string();
                let mut s = self
                    .sessions
                    .remove(&session)
                    .ok_or_else(|| anyhow!("unknown session {session}"))?;
                s.name = new.clone();
                self.sessions.insert(new.clone(), s);
                Ok(json!({"session": new}))
            }
            "close_session" | "kill-session" => {
                let s = self
                    .sessions
                    .remove(&session)
                    .ok_or_else(|| anyhow!("unknown session {session}"))?;
                for tab in s.tabs {
                    if let Some(root) = tab.root {
                        for id in root.panes() {
                            self.drop_pane(id);
                        }
                    }
                }
                Ok(json!({"closed": session}))
            }
            "float" => {
                let pane = self.pane_param(&session, params)?;
                let p = self
                    .panes
                    .get_mut(&pane)
                    .ok_or_else(|| anyhow!("no pane"))?;
                p.floating = !p.floating;
                Ok(json!({"pane": pane, "floating": p.floating}))
            }
            "scroll" => {
                let pane = self.pane_param(&session, params)?;
                let delta = params.get("delta").and_then(|v| v.as_i64()).unwrap_or(1);
                let p = self
                    .panes
                    .get_mut(&pane)
                    .ok_or_else(|| anyhow!("no pane"))?;
                if delta >= 0 {
                    p.scroll_offset = p.scroll_offset.saturating_add(delta as usize);
                } else {
                    p.scroll_offset = p.scroll_offset.saturating_sub((-delta) as usize);
                }
                Ok(json!({"pane": pane, "scroll_offset": p.scroll_offset}))
            }
            "swap" => self.swap(&session),
            "cost_report" | "cost-report" => {
                let report = CostReport {
                    session_id: params
                        .get("session_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or(&session)
                        .to_string(),
                    usd: params.get("usd").and_then(|v| v.as_f64()).unwrap_or(0.0),
                    input_tokens: params
                        .get("input_tokens")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0),
                    output_tokens: params
                        .get("output_tokens")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0),
                };
                self.costs.retain(|c| c.session_id != report.session_id);
                self.costs.push(report);
                Ok(json!({"costs": self.costs}))
            }
            "shutdown" => Ok(json!({"shutdown": true})),
            "desktop_attach"
            | "desktop_add_shell"
            | "desktop_view"
            | "desktop_open_web"
            | "desktop_flip_web"
            | "desktop_navigate_web"
            | "pty_input"
            | "pty_resize"
            | "pty_poll"
            | "listening_ports" => self.desktop_handle(method, &session, params),
            other => bail!("unknown method {other}"),
        }
    }

    fn list_value(&self) -> Value {
        let mut sessions: Vec<Value> = self
            .sessions
            .values()
            .map(|s| {
                json!({
                    "name": s.name,
                    "tabs": s.tabs.len(),
                    "attached": s.attached,
                    "detached": s.detached,
                    "panes": s.tabs.iter().filter_map(|t| t.root.as_ref()).map(|r| r.panes().len()).sum::<usize>(),
                })
            })
            .collect();
        sessions.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
        json!({"sessions": sessions})
    }

    fn status(&mut self, session: &str) -> Result<Value> {
        self.ensure_session(session)?;
        let ids: Vec<PaneId> = {
            let s = &self.sessions[session];
            s.tabs
                .iter()
                .filter_map(|t| t.root.as_ref())
                .flat_map(|r| r.panes())
                .collect()
        };
        let mut panes = Vec::new();
        for id in ids {
            if let Some(p) = self.panes.get_mut(&id) {
                let (label, state) = p.agent_label();
                panes.push(json!({
                    "id": id,
                    "title": p.title,
                    "kind": p.kind,
                    "agent": label,
                    "state": state.badge(),
                    "urls": p.detected_urls(),
                    "cwd": p.cwd_now(),
                    "floating": p.floating,
                }));
            }
        }
        let s = &self.sessions[session];
        Ok(json!({
            "session": session,
            "attached": s.attached,
            "detached": s.detached,
            "tabs": s.tabs.iter().map(|t| t.name.clone()).collect::<Vec<_>>(),
            "active_tab": s.active,
            "panes": panes,
            "notifications": self.notifications,
        }))
    }

    fn split(&mut self, session: &str, params: &Value) -> Result<Value> {
        self.ensure_session(session)?;
        let dir = match params
            .get("dir")
            .and_then(|v| v.as_str())
            .unwrap_or("vertical")
        {
            "horizontal" | "h" => Dir::Horizontal,
            _ => Dir::Vertical,
        };
        let target = self.pane_param(session, params)?;
        let cwd = self
            .panes
            .get(&target)
            .map(|p| p.cwd_now())
            .unwrap_or_else(|| PathBuf::from("."));
        let command = params
            .get("command")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let new_id = self.spawn_shell(&cwd, command.as_deref(), None)?;
        let s = self.session_mut(session)?;
        let tab = &mut s.tabs[s.active];
        let root = tab.root.as_mut().ok_or_else(|| anyhow!("empty tab"))?;
        if !root.split(target, new_id, dir) {
            bail!("pane {target} is not in the active tab");
        }
        tab.focus = new_id;
        Ok(json!({"pane": new_id}))
    }

    fn focus(&mut self, session: &str, params: &Value) -> Result<Value> {
        self.ensure_session(session)?;
        let s = self.session_mut(session)?;
        let tab = &mut s.tabs[s.active];
        let panes = tab.root.as_ref().map(|r| r.panes()).unwrap_or_default();
        if let Some(id) = params.get("pane").and_then(|v| v.as_u64()) {
            let id = id as PaneId;
            if !panes.contains(&id) {
                bail!("pane {id} is not in the active tab");
            }
            tab.focus = id;
        } else {
            let step = match params.get("dir").and_then(|v| v.as_str()).unwrap_or("next") {
                "prev" | "previous" => -1,
                _ => 1,
            };
            tab.focus = layout::cycle(&panes, tab.focus, step);
        }
        Ok(json!({"focus": tab.focus}))
    }

    fn resize(&mut self, session: &str, params: &Value) -> Result<Value> {
        let delta = params.get("delta").and_then(|v| v.as_f64()).unwrap_or(0.05) as f32;
        let target = self.pane_param(session, params)?;
        let s = self.session_mut(session)?;
        let tab = &mut s.tabs[s.active];
        let root = tab.root.as_mut().ok_or_else(|| anyhow!("empty tab"))?;
        if !root.resize(target, delta) {
            bail!("pane {target} has no divider to resize");
        }
        Ok(json!({"pane": target, "delta": delta}))
    }

    fn kill_pane(&mut self, session: &str, params: &Value) -> Result<Value> {
        let target = self.pane_param(session, params)?;
        let s = self.session_mut(session)?;
        let tab = &mut s.tabs[s.active];
        let root = tab.root.take().ok_or_else(|| anyhow!("empty tab"))?;
        if !root.contains(target) {
            tab.root = Some(root);
            bail!("pane {target} is not in the active tab");
        }
        tab.root = root.remove(target);
        let remaining = tab.root.as_ref().map(|r| r.panes()).unwrap_or_default();
        if !remaining.contains(&tab.focus) {
            tab.focus = remaining.first().copied().unwrap_or(0);
        }
        self.drop_pane(target);
        Ok(json!({"killed": target, "remaining": remaining}))
    }

    fn drop_pane(&mut self, id: PaneId) {
        if let Some(pair) = self.web_pairs.remove(&id) {
            self.drop_pane(pair.shell);
        }
        if let Some(mut pane) = self.panes.remove(&id)
            && let PaneBody::Shell(pty) = &mut pane.body
        {
            pty.kill();
        }
        self.connections.retain(|(a, b)| *a != id && *b != id);
    }

    fn send_keys(&mut self, session: &str, params: &Value, all: bool) -> Result<Value> {
        self.ensure_session(session)?;
        let mut keys = params
            .get("keys")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if params
            .get("submit")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            keys.push('\r');
        }
        let bytes = decode_keys(&keys);
        let targets: Vec<PaneId> = if all {
            let s = &self.sessions[session];
            s.tabs
                .iter()
                .filter_map(|t| t.root.as_ref())
                .flat_map(|r| r.panes())
                .collect()
        } else {
            vec![self.pane_param(session, params)?]
        };
        let mut sent = 0;
        for id in &targets {
            if let Some(pane) = self.panes.get_mut(id)
                && let PaneBody::Shell(pty) = &mut pane.body
            {
                pty.write_bytes(&bytes)?;
                sent += 1;
            }
        }
        Ok(json!({"sent": sent, "panes": targets}))
    }

    fn capture(&mut self, session: &str, params: &Value) -> Result<Value> {
        self.ensure_session(session)?;
        let pane = self.pane_param(session, params)?;
        let scrollback = params
            .get("scrollback")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let p = self
            .panes
            .get(&pane)
            .ok_or_else(|| anyhow!("unknown pane {pane}"))?;
        let text = if scrollback {
            p.scrollback_text()
        } else {
            p.visible_text()
        };
        Ok(json!({"pane": pane, "text": text, "urls": p.detected_urls()}))
    }

    fn snapshot(&mut self, session: &str, params: &Value) -> Result<Value> {
        self.ensure_session(session)?;
        let name = params
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or(session)
            .to_string();
        let s = &self.sessions[session];
        let mut panes = Vec::new();
        let mut tabs = Vec::new();
        for tab in &s.tabs {
            tabs.push(SnapTab {
                name: tab.name.clone(),
                focus: tab.focus,
                mode: tab.mode,
                root: tab.root.clone(),
            });
            if let Some(root) = &tab.root {
                for id in root.panes() {
                    let pair = self.web_pairs.get(&id).cloned();
                    let saved_ids = std::iter::once(id).chain(pair.as_ref().map(|p| p.shell));
                    for saved_id in saved_ids {
                        if let Some(p) = self.panes.get(&saved_id) {
                            let id = saved_id;
                            let (command, component, arg, url) = match &p.body {
                                PaneBody::Shell(pty) => {
                                    (Some(pty.command.clone()), None, None, None)
                                }
                                PaneBody::Component(c) => {
                                    (None, Some(c.name.clone()), c.arg.clone(), None)
                                }
                                PaneBody::Web(w) => (None, None, None, Some(w.url.clone())),
                            };
                            panes.push(SnapPane {
                                id,
                                kind: p.kind,
                                title: p.title.clone(),
                                cwd: p.cwd_now().display().to_string(),
                                command,
                                component,
                                arg,
                                url,
                                scrollback: p.scrollback_text(),
                                floating: p.floating,
                                paired_shell: self.web_pairs.get(&id).map(|w| w.shell),
                                show_shell: self.web_pairs.get(&id).is_some_and(|w| w.show_shell),
                            });
                        }
                    }
                }
            }
        }
        let snap = Snapshot {
            format: "spacemux-snapshot-v1".into(),
            name: name.clone(),
            session: session.to_string(),
            saved_at: now(),
            active: s.active,
            tabs,
            panes,
        };
        let path = self.home.join("snapshots").join(format!("{name}.json"));
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(&path, serde_json::to_vec_pretty(&snap)?)?;
        if let Some(export) = params.get("export").and_then(|v| v.as_str()) {
            fs::write(export, serde_json::to_vec_pretty(&snap)?)?;
        }
        Ok(json!({"name": name, "path": path, "panes": snap.panes.len()}))
    }

    fn snapshot_list(&self) -> Result<Value> {
        let dir = self.home.join("snapshots");
        let mut names = Vec::new();
        if dir.exists() {
            for entry in fs::read_dir(dir)? {
                let path = entry?.path();
                if path.extension().and_then(|e| e.to_str()) == Some("json")
                    && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
                {
                    names.push(stem.to_string());
                }
            }
        }
        names.sort();
        Ok(json!({"snapshots": names}))
    }

    fn restore(&mut self, params: &Value) -> Result<Value> {
        let name = params
            .get("name")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow!("snapshot name required"))?;
        let path = params
            .get("path")
            .and_then(|v| v.as_str())
            .map(PathBuf::from)
            .unwrap_or_else(|| self.home.join("snapshots").join(format!("{name}.json")));
        let snap: Snapshot = serde_json::from_slice(&fs::read(&path)?)?;
        let session_name = params
            .get("session")
            .and_then(|v| v.as_str())
            .unwrap_or(&snap.session)
            .to_string();
        if self.sessions.contains_key(&session_name) {
            bail!("session {session_name} already exists; restore into a new name");
        }
        let mut id_map: HashMap<PaneId, PaneId> = HashMap::new();
        for sp in &snap.panes {
            let cwd = PathBuf::from(&sp.cwd);
            let new_id = match sp.kind {
                PaneKind::Shell => {
                    let cmd = sp.command.as_deref().filter(|c| *c != "shell");
                    self.spawn_shell(&cwd, cmd, Some(&sp.title))?
                }
                PaneKind::Component => self.add_component(
                    sp.component.as_deref().unwrap_or("clock"),
                    sp.arg.as_deref(),
                    &cwd,
                )?,
                PaneKind::Web => self.add_web(sp.url.as_deref().unwrap_or("about:blank"))?,
            };
            if let Some(p) = self.panes.get_mut(&new_id) {
                p.restored_scrollback = Some(sp.scrollback.clone());
                p.floating = sp.floating;
                p.title = sp.title.clone();
            }
            id_map.insert(sp.id, new_id);
        }
        for sp in &snap.panes {
            if let (Some(id), Some(shell)) = (
                id_map.get(&sp.id),
                sp.paired_shell.and_then(|s| id_map.get(&s)),
            ) && id != shell
                && matches!(self.panes.get(id).map(|p| &p.body), Some(PaneBody::Web(_)))
                && matches!(
                    self.panes.get(shell).map(|p| &p.body),
                    Some(PaneBody::Shell(_))
                )
            {
                self.web_pairs.insert(
                    *id,
                    desktop::WebPair {
                        shell: *shell,
                        show_shell: sp.show_shell,
                    },
                );
            }
        }
        let mut tabs = Vec::new();
        for tab in &snap.tabs {
            let root = tab.root.clone().map(|n| remap(n, &id_map));
            let focus = id_map.get(&tab.focus).copied().unwrap_or(0);
            tabs.push(Tab {
                name: tab.name.clone(),
                root,
                focus,
                zoomed: false,
                mode: tab.mode,
            });
        }
        if tabs.is_empty() {
            bail!("snapshot has no tabs");
        }
        let active = snap.active.min(tabs.len() - 1);
        self.sessions.insert(
            session_name.clone(),
            Session {
                name: session_name.clone(),
                tabs,
                active,
                attached: 0,
                detached: true,
            },
        );
        Ok(json!({"session": session_name, "restored": name, "panes": id_map.len()}))
    }

    fn add_component(&mut self, name: &str, arg: Option<&str>, cwd: &Path) -> Result<PaneId> {
        let id = self.alloc();
        let external = name == "external" || name == "exec";
        let mut comp = ComponentPane {
            name: name.to_string(),
            arg: arg.map(|s| s.to_string()),
            lines: Vec::new(),
            external,
            selected: 0,
            ports: Vec::new(),
        };
        if external {
            let cmd = arg.ok_or_else(|| anyhow!("external component needs a command"))?;
            comp.lines = run_external_component(cmd, cwd)?;
            comp.name = "external".into();
        }
        self.panes.insert(
            id,
            Pane {
                id,
                title: comp.name.clone(),
                cwd: cwd.to_path_buf(),
                kind: PaneKind::Component,
                body: PaneBody::Component(comp),
                floating: false,
                sticky: false,
                scroll_offset: 0,
                source: None,
                restored_scrollback: None,
            },
        );
        Ok(id)
    }

    fn add_web(&mut self, url: &str) -> Result<PaneId> {
        let id = self.alloc();
        let web = fetch_web(url);
        self.panes.insert(
            id,
            Pane {
                id,
                title: url.to_string(),
                cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")),
                kind: PaneKind::Web,
                body: PaneBody::Web(web),
                floating: false,
                sticky: false,
                scroll_offset: 0,
                source: None,
                restored_scrollback: None,
            },
        );
        Ok(id)
    }

    fn place_beside_focus(&mut self, session: &str, id: PaneId) -> Result<()> {
        let focus = self.tab_focus(session).unwrap_or(0);
        let s = self.session_mut(session)?;
        let tab = &mut s.tabs[s.active];
        if let Some(root) = tab.root.as_mut() {
            let panes = root.panes();
            let target = if root.contains(focus) {
                focus
            } else {
                panes[0]
            };
            root.split(target, id, Dir::Vertical);
        } else {
            tab.root = Some(Node::leaf(id));
        }
        tab.focus = id;
        Ok(())
    }

    fn component(&mut self, session: &str, params: &Value) -> Result<Value> {
        self.ensure_session(session)?;
        let action = params
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("run");
        match action {
            "list" => Ok(json!({"components": builtin_names()})),
            "connect" => {
                let from = params
                    .get("from")
                    .and_then(|v| v.as_u64())
                    .ok_or_else(|| anyhow!("from required"))? as PaneId;
                let to = params
                    .get("to")
                    .and_then(|v| v.as_u64())
                    .ok_or_else(|| anyhow!("to required"))? as PaneId;
                if !self.connections.contains(&(from, to)) {
                    self.connections.push((from, to));
                }
                Ok(json!({"connected": [from, to]}))
            }
            "disconnect" => {
                let from = params.get("from").and_then(|v| v.as_u64()).unwrap_or(0) as PaneId;
                let to = params.get("to").and_then(|v| v.as_u64()).unwrap_or(0) as PaneId;
                self.connections.retain(|(a, b)| !(*a == from && *b == to));
                Ok(json!({"disconnected": [from, to]}))
            }
            "run" => {
                let name = params
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("clock")
                    .to_string();
                let arg = params
                    .get("arg")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                let focus = self.tab_focus(session).unwrap_or(0);
                let cwd = self
                    .panes
                    .get(&focus)
                    .map(|p| p.cwd_now())
                    .unwrap_or_else(|| PathBuf::from("."));
                let id = if name == "external" || name == "exec" {
                    self.add_component("external", arg.as_deref(), &cwd)?
                } else {
                    if !builtin_names().contains(&name.as_str()) {
                        bail!("unknown component {name}");
                    }
                    self.add_component(&name, arg.as_deref(), &cwd)?
                };
                self.place_beside_focus(session, id)?;
                Ok(json!({"pane": id, "component": name}))
            }
            other => bail!("unknown component action {other}"),
        }
    }

    fn remote(&mut self, params: &Value) -> Result<Value> {
        let action = params
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("list");
        match action {
            "add" => {
                let name = params
                    .get("name")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow!("name required"))?
                    .to_string();
                let kind = params
                    .get("kind")
                    .and_then(|v| v.as_str())
                    .unwrap_or("ssh")
                    .to_string();
                let target = params
                    .get("target")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow!("target required"))?
                    .to_string();
                self.remotes.retain(|r| r.name != name);
                self.remotes.push(RemoteHost {
                    name: name.clone(),
                    kind,
                    target,
                    token_file: params
                        .get("token_file")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string()),
                });
                save_remotes(&self.home, &self.remotes)?;
                Ok(json!({"added": name}))
            }
            "forget" => {
                let name = params
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                self.remotes.retain(|r| r.name != name);
                save_remotes(&self.home, &self.remotes)?;
                Ok(json!({"forgot": name}))
            }
            "sessions" => {
                let mut out = Vec::new();
                out.push(
                    json!({"host": "local", "sessions": self.list_value()["sessions"], "ok": true}),
                );
                let hosts = self.remotes.clone();
                for host in hosts {
                    match query_remote(&host) {
                        Ok(v) => out.push(
                            json!({"host": host.name, "sessions": v["sessions"], "ok": true}),
                        ),
                        Err(e) => out
                            .push(json!({"host": host.name, "ok": false, "error": e.to_string()})),
                    }
                }
                Ok(json!({"hosts": out}))
            }
            _ => Ok(json!({"remotes": self.remotes})),
        }
    }

    fn layout_apply(&mut self, params: &Value) -> Result<Value> {
        let text = if let Some(inline) = params.get("text").and_then(|v| v.as_str()) {
            inline.to_string()
        } else {
            let path = params
                .get("path")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("layout path required"))?;
            fs::read_to_string(path)?
        };
        let layout = config::parse_layout(&text)?;
        let session_name = params
            .get("session")
            .and_then(|v| v.as_str())
            .unwrap_or(&layout.name)
            .to_string();
        if self.sessions.contains_key(&session_name) {
            bail!("session {session_name} already exists");
        }
        let mut tabs = Vec::new();
        for tab in &layout.tabs {
            let (node, _) =
                config::materialize(&tab.root, &mut |spec| self.create_from_spec(spec))?;
            let focus = node.panes().first().copied().unwrap_or(0);
            tabs.push(Tab {
                name: tab.name.clone(),
                root: Some(node),
                focus,
                zoomed: false,
                mode: LayoutMode::Tile,
            });
        }
        self.sessions.insert(
            session_name.clone(),
            Session {
                name: session_name.clone(),
                tabs,
                active: 0,
                attached: 0,
                detached: true,
            },
        );
        Ok(json!({"session": session_name}))
    }

    fn create_from_spec(&mut self, spec: &PaneSpec) -> Result<PaneId> {
        match spec {
            PaneSpec::Shell {
                cwd,
                command,
                label,
            } => {
                let cwd = cwd.as_deref().map(PathBuf::from).unwrap_or_else(|| {
                    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
                });
                self.spawn_shell(&cwd, command.as_deref(), label.as_deref())
            }
            PaneSpec::Component { component, arg } => {
                let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
                self.add_component(component, arg.as_deref(), &cwd)
            }
            PaneSpec::Web { url } => self.add_web(url),
            PaneSpec::Split { .. } => bail!("split is not a pane"),
        }
    }

    fn new_tab(&mut self, session: &str, params: &Value) -> Result<Value> {
        self.ensure_session(session)?;
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let pane = self.spawn_shell(&cwd, None, None)?;
        let name = params
            .get("name")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("tab{}", self.sessions[session].tabs.len() + 1));
        let s = self.session_mut(session)?;
        s.tabs.push(Tab {
            name: name.clone(),
            root: Some(Node::leaf(pane)),
            focus: pane,
            zoomed: false,
            mode: LayoutMode::Tile,
        });
        s.active = s.tabs.len() - 1;
        Ok(json!({"tab": name, "pane": pane}))
    }

    fn select_tab(&mut self, session: &str, params: &Value) -> Result<Value> {
        let s = self.session_mut(session)?;
        if let Some(index) = params.get("index").and_then(|v| v.as_u64()) {
            let index = index as usize;
            if index >= s.tabs.len() {
                bail!("no tab {index}");
            }
            s.active = index;
        } else {
            let step = params.get("step").and_then(|v| v.as_i64()).unwrap_or(1);
            let len = s.tabs.len() as i64;
            s.active = (s.active as i64 + step).rem_euclid(len) as usize;
        }
        Ok(json!({"active": s.active, "name": s.tabs[s.active].name}))
    }

    fn close_tab(&mut self, session: &str, params: &Value) -> Result<Value> {
        let s = self.session_mut(session)?;
        let index = match params.get("index").and_then(|v| v.as_u64()) {
            Some(i) => i as usize,
            None => s.active,
        };
        if index >= s.tabs.len() {
            bail!("no tab {index}");
        }
        if s.tabs.len() == 1 {
            bail!("cannot close the last tab; close the session instead");
        }
        let tab = s.tabs.remove(index);
        if s.active > index || s.active >= s.tabs.len() {
            s.active = s.active.saturating_sub(1);
        }
        let active = s.active;
        let panes = tab.root.map(|r| r.panes()).unwrap_or_default();
        for id in &panes {
            self.drop_pane(*id);
        }
        Ok(json!({"closed": tab.name, "panes": panes, "active": active}))
    }

    fn set_mode(&mut self, session: &str, params: &Value) -> Result<Value> {
        let mode = match params
            .get("mode")
            .and_then(|v| v.as_str())
            .unwrap_or("tile")
        {
            "scroll" => LayoutMode::Scroll,
            "canvas" => LayoutMode::Canvas,
            _ => LayoutMode::Tile,
        };
        let s = self.session_mut(session)?;
        s.tabs[s.active].mode = mode;
        Ok(json!({"mode": mode}))
    }

    fn open_web(&mut self, session: &str, params: &Value) -> Result<Value> {
        self.ensure_session(session)?;
        let url = params
            .get("url")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow!("url required"))?
            .to_string();
        let id = self.add_web(&url)?;
        self.place_beside_focus(session, id)?;
        let status = match &self.panes[&id].body {
            PaneBody::Web(w) => w.status.clone(),
            _ => String::new(),
        };
        Ok(json!({"pane": id, "url": url, "status": status}))
    }

    fn open_detected(&mut self, session: &str, params: &Value) -> Result<Value> {
        self.ensure_session(session)?;
        let pane = self.pane_param(session, params)?;
        let urls = self
            .panes
            .get(&pane)
            .map(|p| p.detected_urls())
            .unwrap_or_default();
        let url = params
            .get("url")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .or_else(|| urls.first().cloned())
            .ok_or_else(|| anyhow!("no URL detected in pane {pane}"))?;
        let ran = open_url(&url)?;
        Ok(json!({"url": url, "opened": ran, "detected": urls}))
    }

    fn swap(&mut self, session: &str) -> Result<Value> {
        let s = self.session_mut(session)?;
        let tab = &mut s.tabs[s.active];
        let panes = tab.root.as_ref().map(|r| r.panes()).unwrap_or_default();
        if panes.len() < 2 {
            bail!("need two panes to swap");
        }
        let next = layout::cycle(&panes, tab.focus, 1);
        if let Some(root) = tab.root.as_mut() {
            root.swap(tab.focus, next);
        }
        Ok(json!({"swapped": [tab.focus, next]}))
    }

    fn frame(&mut self, session: &str) -> Result<Value> {
        self.refresh_components(session);
        let cols = self.cols.max(20);
        let rows = self.rows.max(6);
        let area = Rect {
            x: 0,
            y: 0,
            w: cols,
            h: rows.saturating_sub(1),
        };
        let (tab_names, active, focus, zoomed, mode, root) = {
            let s = self
                .sessions
                .get(session)
                .ok_or_else(|| anyhow!("unknown session {session}"))?;
            let tab = &s.tabs[s.active];
            (
                s.tabs.iter().map(|t| t.name.clone()).collect::<Vec<_>>(),
                s.active,
                tab.focus,
                tab.zoomed,
                tab.mode,
                tab.root.clone(),
            )
        };
        let panes_ids = root.as_ref().map(|r| r.panes()).unwrap_or_default();
        let geo = if zoomed {
            vec![(focus, area)]
        } else if let Some(root) = &root {
            match mode {
                LayoutMode::Tile => root.geometry(area),
                LayoutMode::Scroll => layout::scroll_geometry(&panes_ids, area, focus),
                LayoutMode::Canvas => canvas_geometry(&panes_ids, area),
            }
        } else {
            Vec::new()
        };
        let mut panes = Vec::new();
        for (id, rect) in geo {
            let inner_h = rect.h.saturating_sub(2).max(1);
            let inner_w = rect.w.saturating_sub(2).max(1);
            if let Some(p) = self.panes.get_mut(&id) {
                if let PaneBody::Shell(pty) = &mut p.body {
                    pty.resize(inner_h, inner_w);
                }
                let (label, state) = p.agent_label();
                let lines = p.lines_for_view(inner_h, inner_w);
                panes.push(json!({
                    "id": id,
                    "kind": p.kind,
                    "title": p.title,
                    "x": rect.x,
                    "y": rect.y,
                    "w": rect.w,
                    "h": rect.h,
                    "focused": id == focus,
                    "floating": p.floating,
                    "agent": label,
                    "state": state.badge(),
                    "lines": lines,
                    "urls": p.detected_urls(),
                    "source": p.source,
                }));
            }
        }
        let attached = self.sessions.get(session).map(|s| s.attached).unwrap_or(0);
        let notes: Vec<Notification> = self.notifications.iter().rev().take(3).cloned().collect();
        Ok(json!({
            "session": session,
            "tabs": tab_names,
            "active_tab": active,
            "focus": focus,
            "zoomed": zoomed,
            "mode": mode,
            "cols": cols,
            "rows": rows,
            "attached": attached,
            "panes": panes,
            "notifications": notes,
        }))
    }

    fn refresh_components(&mut self, session: &str) {
        let ids: Vec<PaneId> = self
            .sessions
            .get(session)
            .map(|s| {
                s.tabs
                    .iter()
                    .filter_map(|t| t.root.as_ref())
                    .flat_map(|r| r.panes())
                    .collect()
            })
            .unwrap_or_default();
        let context = self.component_context(session);
        for id in &ids {
            let rendered = {
                let Some(pane) = self.panes.get(id) else {
                    continue;
                };
                let PaneBody::Component(c) = &pane.body else {
                    continue;
                };
                if c.external {
                    continue;
                }
                render_builtin(&c.name, c.arg.as_deref(), &context, c.selected)
            };
            if let Some(pane) = self.panes.get_mut(id)
                && let PaneBody::Component(c) = &mut pane.body
                && !c.external
            {
                c.lines = rendered;
            }
        }
        self.apply_connections();
    }

    fn component_context(&mut self, session: &str) -> ComponentContext {
        let ids: Vec<PaneId> = self
            .sessions
            .get(session)
            .map(|s| {
                s.tabs
                    .iter()
                    .filter_map(|t| t.root.as_ref())
                    .flat_map(|r| r.panes())
                    .collect()
            })
            .unwrap_or_default();
        let mut shells = Vec::new();
        for id in ids {
            if let Some(p) = self.panes.get_mut(&id)
                && p.kind == PaneKind::Shell
            {
                let (label, state) = p.agent_label();
                shells.push(ShellInfo {
                    id,
                    title: p.title.clone(),
                    cwd: p.cwd_now(),
                    text: p.scrollback_text(),
                    agent: label,
                    state,
                    urls: p.detected_urls(),
                });
            }
        }
        let sessions = self
            .sessions
            .values()
            .map(|s| format!("{}  tabs={}  attached={}", s.name, s.tabs.len(), s.attached))
            .collect();
        let snapshots = self
            .snapshot_list()
            .ok()
            .and_then(|v| v["snapshots"].as_array().cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(|v| v.as_str().map(|s| s.to_string()))
            .collect();
        ComponentContext {
            shells,
            notifications: self.notifications.clone(),
            costs: self.costs.clone(),
            sessions,
            snapshots,
            remotes: self.remotes.clone(),
            connections: self.connections.clone(),
        }
    }

    fn apply_connections(&mut self) {
        let links = self.connections.clone();
        for (from, to) in links {
            if !self.watcher_changed(from) {
                continue;
            }
            let cmd = match self.panes.get(&to).map(|p| &p.body) {
                Some(PaneBody::Component(c)) if c.name == "runner" => c.arg.clone(),
                _ => None,
            };
            if let Some(cmd) = cmd {
                let output = crate::platform::shell_command(&cmd).output();
                let lines = match output {
                    Ok(o) => {
                        let mut text = String::from_utf8_lossy(&o.stdout).to_string();
                        text.push_str(&String::from_utf8_lossy(&o.stderr));
                        text.lines().map(|l| l.to_string()).collect::<Vec<_>>()
                    }
                    Err(e) => vec![e.to_string()],
                };
                if let Some(p) = self.panes.get_mut(&to)
                    && let PaneBody::Component(c) = &mut p.body
                {
                    c.lines = lines;
                }
            }
        }
    }

    fn watcher_changed(&mut self, id: PaneId) -> bool {
        let Some(pane) = self.panes.get_mut(&id) else {
            return false;
        };
        let fallback = pane.cwd.display().to_string();
        let PaneBody::Component(c) = &mut pane.body else {
            return false;
        };
        if c.name != "watcher" {
            return false;
        }
        let root = c.arg.clone().unwrap_or(fallback);
        let stamp = newest_mtime(Path::new(&root));
        let prev = c
            .ports
            .iter()
            .find(|(k, _)| k == "mtime")
            .map(|(_, v)| v.clone());
        let changed = prev.as_deref().is_some_and(|p| p != stamp);
        c.ports.retain(|(k, _)| k != "mtime");
        c.ports.push(("mtime".into(), stamp));
        changed
    }
}

fn remap(node: Node, map: &HashMap<PaneId, PaneId>) -> Node {
    match node {
        Node::Leaf { pane } => Node::Leaf {
            pane: map.get(&pane).copied().unwrap_or(pane),
        },
        Node::Split {
            dir,
            ratio,
            first,
            second,
        } => Node::Split {
            dir,
            ratio,
            first: Box::new(remap(*first, map)),
            second: Box::new(remap(*second, map)),
        },
    }
}

fn canvas_geometry(panes: &[PaneId], area: Rect) -> Vec<(PaneId, Rect)> {
    panes
        .iter()
        .enumerate()
        .map(|(i, id)| {
            let w = (area.w / 3).max(8).min(area.w.max(1));
            let h = (area.h / 2).max(4).min(area.h.max(1));
            let span_x = area.w.saturating_sub(w).max(1);
            let span_y = area.h.saturating_sub(h).max(1);
            let x = area.x + ((i as u16).saturating_mul(6) % span_x);
            let y = area.y + ((i as u16).saturating_mul(3) % span_y);
            (*id, Rect { x, y, w, h })
        })
        .collect()
}

fn decode_keys(keys: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut chars = keys.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push(b'\n'),
                Some('r') => out.push(b'\r'),
                Some('t') => out.push(b'\t'),
                Some('e') => out.push(0x1b),
                Some('\\') => out.push(b'\\'),
                Some(other) => {
                    out.push(b'\\');
                    let mut buf = [0u8; 4];
                    out.extend_from_slice(other.encode_utf8(&mut buf).as_bytes());
                }
                None => out.push(b'\\'),
            }
        } else {
            let mut buf = [0u8; 4];
            out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
        }
    }
    out
}

pub fn builtin_names() -> Vec<&'static str> {
    vec![
        "clock",
        "sysmon",
        "git",
        "explorer",
        "ports",
        "agents",
        "notifications",
        "costs",
        "snapshots",
        "sessions",
        "remotes",
        "watcher",
        "runner",
        "prompt",
        "worktrees",
        "diff",
        "capture",
    ]
}

struct ShellInfo {
    id: PaneId,
    title: String,
    cwd: PathBuf,
    text: String,
    agent: Option<String>,
    state: AgentState,
    urls: Vec<String>,
}

struct ComponentContext {
    shells: Vec<ShellInfo>,
    notifications: Vec<Notification>,
    costs: Vec<CostReport>,
    sessions: Vec<String>,
    snapshots: Vec<String>,
    remotes: Vec<RemoteHost>,
    connections: Vec<(PaneId, PaneId)>,
}

fn render_builtin(
    name: &str,
    arg: Option<&str>,
    ctx: &ComponentContext,
    selected: usize,
) -> Vec<String> {
    match name {
        "clock" => {
            #[cfg(not(windows))]
            let stamp = Command::new("date").arg("+%Y-%m-%d %H:%M:%S %Z").output();
            #[cfg(windows)]
            let stamp = {
                let mut c =
                    crate::platform::shell_command("Get-Date -Format 'yyyy-MM-dd HH:mm:ss zzz'");
                crate::platform::hide_console(&mut c);
                c.output()
            };
            let stamp = stamp
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .unwrap_or_else(|| "clock unavailable".into());
            vec!["Clock".into(), stamp]
        }
        "sysmon" => sysmon_lines(),
        "git" => git_lines(ctx, false),
        "diff" => git_lines(ctx, true),
        "explorer" => explorer_lines(ctx, selected),
        "ports" => {
            let mut lines = vec!["Detected URLs and ports".into()];
            for s in &ctx.shells {
                for url in &s.urls {
                    lines.push(format!("pane {}  {}", s.id, url));
                }
            }
            if lines.len() == 1 {
                lines.push("(none yet)".into());
            }
            lines
        }
        "agents" => {
            let mut lines = vec!["Agent and job awareness".into()];
            for s in &ctx.shells {
                lines.push(format!(
                    "pane {}  {}  {}  {}",
                    s.id,
                    s.title,
                    s.agent.clone().unwrap_or_else(|| "-".into()),
                    s.state.badge()
                ));
            }
            lines
        }
        "notifications" => {
            let mut lines = vec!["Notifications".into()];
            for n in ctx.notifications.iter().rev().take(20) {
                lines.push(format!("[{}] {}", n.level, n.message));
            }
            if lines.len() == 1 {
                lines.push("(empty)".into());
            }
            lines
        }
        "costs" => {
            let mut lines = vec!["Reported costs".into()];
            for c in &ctx.costs {
                lines.push(format!(
                    "{}  USD {:.3}  in {}  out {}",
                    c.session_id, c.usd, c.input_tokens, c.output_tokens
                ));
            }
            if lines.len() == 1 {
                lines.push("(no reports)".into());
            }
            lines
        }
        "snapshots" => {
            let mut lines = vec!["Snapshots".into()];
            lines.extend(ctx.snapshots.clone());
            lines
        }
        "sessions" => {
            let mut lines = vec!["Sessions".into()];
            lines.extend(ctx.sessions.clone());
            lines
        }
        "remotes" => {
            let mut lines = vec!["Remotes".into(), "local".into()];
            for r in &ctx.remotes {
                lines.push(format!("{}  {}  {}", r.name, r.kind, r.target));
            }
            lines
        }
        "watcher" => {
            let root = arg.unwrap_or(".");
            vec![
                "Watcher".into(),
                format!("root {root}"),
                format!("newest mtime {}", newest_mtime(Path::new(root))),
            ]
        }
        "runner" => vec![
            "Runner".into(),
            format!("command {}", arg.unwrap_or("(none)")),
            format!("connections {}", ctx.connections.len()),
        ],
        "prompt" => {
            let mut lines = vec!["Prompt builder".into()];
            if let Some(arg) = arg {
                lines.push(arg.to_string());
            }
            for s in &ctx.shells {
                lines.push(format!("source pane {}: {}", s.id, s.title));
            }
            lines
        }
        "worktrees" => worktree_lines(ctx),
        "capture" => {
            let mut lines = vec!["Pane capture".into()];
            if let Some(s) = ctx.shells.first() {
                let tail: Vec<String> = s
                    .text
                    .lines()
                    .rev()
                    .take(12)
                    .map(|l| l.to_string())
                    .collect();
                lines.extend(tail.into_iter().rev());
            }
            lines
        }
        other => vec![format!("unknown component {other}")],
    }
}

fn sysmon_lines() -> Vec<String> {
    let mut lines = vec!["System".into()];
    if let Ok(load) = fs::read_to_string("/proc/loadavg") {
        lines.push(format!("load {}", load.trim()));
    }
    if let Ok(mem) = fs::read_to_string("/proc/meminfo") {
        for line in mem.lines().take(3) {
            lines.push(line.to_string());
        }
    }
    lines
}

fn focused_cwd(ctx: &ComponentContext) -> PathBuf {
    ctx.shells
        .first()
        .map(|s| s.cwd.clone())
        .unwrap_or_else(|| PathBuf::from("."))
}

fn git_lines(ctx: &ComponentContext, diff: bool) -> Vec<String> {
    let cwd = focused_cwd(ctx);
    let args: &[&str] = if diff {
        &["diff", "--stat"]
    } else {
        &["status", "--short", "--branch"]
    };
    let mut lines = vec![
        if diff { "Diff".into() } else { "Git".into() },
        cwd.display().to_string(),
    ];
    match Command::new("git").args(args).current_dir(&cwd).output() {
        Ok(o) => {
            let text = String::from_utf8_lossy(&o.stdout);
            if text.trim().is_empty() {
                lines.push("(clean)".into());
            } else {
                lines.extend(text.lines().take(40).map(|l| l.to_string()));
            }
        }
        Err(e) => lines.push(e.to_string()),
    }
    lines
}

fn explorer_lines(ctx: &ComponentContext, selected: usize) -> Vec<String> {
    let cwd = focused_cwd(ctx);
    let mut lines = vec![format!("Explorer  {}", cwd.display())];
    let mut entries: Vec<String> = fs::read_dir(&cwd)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| {
                    let name = e.file_name().to_string_lossy().to_string();
                    if e.path().is_dir() {
                        format!("{name}/")
                    } else {
                        name
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    entries.sort();
    for (i, name) in entries.iter().take(80).enumerate() {
        let mark = if i == selected { ">" } else { " " };
        lines.push(format!("{mark} {name}"));
    }
    lines
}

fn worktree_lines(ctx: &ComponentContext) -> Vec<String> {
    let cwd = focused_cwd(ctx);
    let mut lines = vec!["Worktrees".into()];
    if let Ok(o) = Command::new("git")
        .args(["worktree", "list"])
        .current_dir(&cwd)
        .output()
    {
        lines.extend(
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .map(|l| l.to_string()),
        );
    }
    lines
}

fn newest_mtime(root: &Path) -> String {
    let mut newest = 0u64;
    fn walk(path: &Path, newest: &mut u64, depth: u8) {
        if depth > 4 {
            return;
        }
        let Ok(rd) = fs::read_dir(path) else { return };
        for entry in rd.flatten() {
            let p = entry.path();
            if p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n == ".git" || n == "target")
            {
                continue;
            }
            if let Ok(meta) = entry.metadata() {
                if let Ok(modified) = meta.modified()
                    && let Ok(d) = modified.duration_since(UNIX_EPOCH)
                {
                    *newest = (*newest).max(d.as_secs());
                }
                if meta.is_dir() {
                    walk(&p, newest, depth + 1);
                }
            }
        }
    }
    walk(root, &mut newest, 0);
    newest.to_string()
}

fn load_remotes(home: &Path) -> Vec<RemoteHost> {
    fs::read(home.join("remotes.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save_remotes(home: &Path, remotes: &[RemoteHost]) -> Result<()> {
    fs::create_dir_all(home)?;
    fs::write(
        home.join("remotes.json"),
        serde_json::to_vec_pretty(remotes)?,
    )?;
    Ok(())
}

pub fn query_remote(host: &RemoteHost) -> Result<Value> {
    let req = json!({"id": 1, "method": "list", "params": {}});
    if host.kind == "ssh" {
        let out = Command::new("ssh")
            .args([
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=5",
                &host.target,
                "spacemux",
                "rpc",
            ])
            .arg(req.to_string())
            .output()?;
        if !out.status.success() {
            bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
        }
        let v: Value = serde_json::from_slice(&out.stdout)?;
        return Ok(v.get("result").cloned().unwrap_or(v));
    }
    if host.kind == "tcp" {
        let mut stream = std::net::TcpStream::connect(&host.target)?;
        stream.set_read_timeout(Some(std::time::Duration::from_secs(10)))?;
        stream.set_write_timeout(Some(std::time::Duration::from_secs(10)))?;
        let token = if let Some(token_file) = &host.token_file {
            fs::read_to_string(token_file)?.trim().to_string()
        } else {
            String::new()
        };
        crate::tcp::validate_token(&token)?;
        writeln!(stream, "{}", json!({"token": token}))?;
        writeln!(stream, "{req}")?;
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let v: Value = serde_json::from_str(&line)?;
        if v.get("ok").and_then(|v| v.as_bool()) == Some(false) {
            bail!(
                "{}",
                v.get("error")
                    .and_then(|e| e.as_str())
                    .unwrap_or("remote request failed")
            );
        }
        return Ok(v.get("result").cloned().unwrap_or(v));
    }
    bail!("unknown remote kind {}", host.kind)
}

#[cfg(unix)]
pub fn serve(listener: UnixListener, tcp: Option<crate::tcp::TcpConfig>) -> Result<()> {
    let daemon = Arc::new(Mutex::new(Daemon::new()));
    if let Some(tcp) = tcp {
        crate::tcp::start(tcp, Arc::clone(&daemon))?;
    }
    for stream in listener.incoming() {
        let stream = stream?;
        let daemon = Arc::clone(&daemon);
        std::thread::spawn(move || {
            let _ = handle_unix(stream, daemon);
        });
    }
    Ok(())
}

#[cfg(unix)]
pub(crate) fn handle_unix(stream: UnixStream, daemon: Arc<Mutex<Daemon>>) -> Result<()> {
    let mut writer = stream.try_clone()?;
    let reader = BufReader::new(stream);
    for line in reader.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let (reply, shutdown) = dispatch_line(&line, &daemon);
        writeln!(writer, "{reply}")?;
        if shutdown {
            std::process::exit(0);
        }
    }
    Ok(())
}

pub(crate) fn dispatch_line(line: &str, daemon: &Arc<Mutex<Daemon>>) -> (String, bool) {
    let Ok(req) = serde_json::from_str::<Value>(line) else {
        return (
            json!({"ok": false, "error": "invalid json"}).to_string(),
            false,
        );
    };
    let id = req.get("id").cloned().unwrap_or(Value::Null);
    let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");
    let params = req.get("params").cloned().unwrap_or(json!({}));
    let mut guard = daemon.lock().unwrap_or_else(|poisoned| {
        daemon.clear_poison();
        poisoned.into_inner()
    });
    let handled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        guard.handle(method, &params)
    }))
    .unwrap_or_else(|_| Err(anyhow!("internal error while handling {method}")));
    match handled {
        Ok(result) => (
            json!({"id": id, "ok": true, "result": result}).to_string(),
            method == "shutdown",
        ),
        Err(err) => (
            json!({"id": id, "ok": false, "error": err.to_string()}).to_string(),
            false,
        ),
    }
}

#[cfg(unix)]
pub(crate) fn current_uid() -> u32 {
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    // SAFETY: geteuid takes no arguments, has no preconditions, and cannot fail.
    unsafe { geteuid() }
}

#[cfg(unix)]
fn socket_dir(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

#[cfg(unix)]
fn check_owner(path: &Path, owner: u32, expected: u32) -> Result<()> {
    if owner != expected {
        bail!(
            "unsafe socket path {}: owned by uid {}, expected uid {}",
            path.display(),
            owner,
            expected
        );
    }
    Ok(())
}

#[cfg(unix)]
fn owned_socket_dir(dir: &Path) -> Result<fs::Metadata> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::symlink_metadata(dir)?;
    if meta.file_type().is_symlink() {
        bail!(
            "unsafe socket directory {}: refusing to use a symlink",
            dir.display()
        );
    }
    if !meta.is_dir() {
        bail!("unsafe socket directory {}: not a directory", dir.display());
    }
    check_owner(dir, meta.uid(), current_uid())?;
    Ok(meta)
}

#[cfg(unix)]
pub fn verify_socket_dir(dir: &Path) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let meta = owned_socket_dir(dir)?;
    let mode = meta.mode() & 0o7777;
    if mode != 0o700 {
        bail!(
            "unsafe socket directory {}: mode {:o}, expected 0700; use a private directory owned by you",
            dir.display(),
            mode
        );
    }
    Ok(())
}

#[cfg(unix)]
fn verify_existing_socket(path: &Path, require_private: bool) -> Result<bool> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if !meta.file_type().is_socket() {
                bail!("unsafe socket path {}: not a Unix socket", path.display());
            }
            check_owner(path, meta.uid(), current_uid())?;
            if require_private && meta.mode() & 0o7777 != 0o600 {
                bail!(
                    "unsafe socket {}: mode {:o}, expected 0600",
                    path.display(),
                    meta.mode() & 0o7777
                );
            }
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

#[cfg(unix)]
pub fn verify_client_socket(path: &Path) -> Result<()> {
    verify_socket_dir(socket_dir(path))?;
    verify_existing_socket(path, true)?;
    Ok(())
}

#[cfg(unix)]
fn secure_socket_dir(dir: &Path) -> Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let before = owned_socket_dir(dir)?;
    if before.mode() & 0o7777 != 0o700 {
        let file = fs::File::open(dir)?;
        let opened = file.metadata()?;
        if !opened.is_dir() || opened.dev() != before.dev() || opened.ino() != before.ino() {
            bail!(
                "socket directory {} changed while checking it",
                dir.display()
            );
        }
        check_owner(dir, opened.uid(), current_uid())?;
        file.set_permissions(fs::Permissions::from_mode(0o700))?;
    }
    verify_socket_dir(dir)
}

#[cfg(unix)]
pub fn bind_socket(path: &Path) -> Result<UnixListener> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let parent = socket_dir(path);
    match fs::symlink_metadata(parent) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(parent)?;
        }
        Err(e) => return Err(e.into()),
    }
    secure_socket_dir(parent)?;
    if verify_existing_socket(path, false)? {
        if UnixStream::connect(path).is_ok() {
            bail!("daemon already running at {}", path.display());
        }
        fs::remove_file(path)?;
    }
    let listener = UnixListener::bind(path)?;
    // The parent directory is private, so other users cannot reach the socket
    // between binding and setting its permissions.
    if let Err(e) = fs::set_permissions(path, fs::Permissions::from_mode(0o600)) {
        let _ = fs::remove_file(path);
        return Err(e.into());
    }
    Ok(listener)
}

#[cfg(all(test, unix))]
mod security_tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

    #[test]
    fn socket_and_directory_are_private_and_owned() {
        let dir = tempfile::Builder::new()
            .prefix("smx")
            .tempdir_in("/tmp")
            .unwrap();
        let private = dir.path().join("nested").join("private");
        let path = private.join("s.sock");
        let listener = bind_socket(&path).unwrap();
        let dm = fs::symlink_metadata(&private).unwrap();
        let sm = fs::symlink_metadata(&path).unwrap();
        assert_eq!(dm.mode() & 0o7777, 0o700);
        assert_eq!(sm.mode() & 0o7777, 0o600);
        assert_eq!(dm.uid(), current_uid());
        assert_eq!(sm.uid(), current_uid());
        verify_client_socket(&path).unwrap();
        assert!(
            bind_socket(&path).is_err(),
            "must not replace a live daemon"
        );

        let other = current_uid().wrapping_add(1);
        assert!(check_owner(&private, dm.uid(), other).is_err());
        if current_uid() != 0 {
            let err = verify_socket_dir(Path::new("/")).unwrap_err().to_string();
            assert!(err.contains("owned by uid"), "{err}");
        }

        drop(listener);
        let rebound = bind_socket(&path).unwrap();
        drop(rebound);
    }

    #[test]
    fn refuses_insecure_or_symlinked_socket_paths() {
        let dir = tempfile::Builder::new()
            .prefix("smx")
            .tempdir_in("/tmp")
            .unwrap();
        let open = dir.path().join("open");
        fs::create_dir(&open).unwrap();
        fs::set_permissions(&open, fs::Permissions::from_mode(0o755)).unwrap();
        let err = verify_client_socket(&open.join("s.sock"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("expected 0700"), "{err}");
        let tightened = bind_socket(&open.join("s.sock")).unwrap();
        assert_eq!(fs::metadata(&open).unwrap().mode() & 0o7777, 0o700);
        assert_eq!(
            fs::symlink_metadata(open.join("s.sock")).unwrap().mode() & 0o7777,
            0o600
        );
        drop(tightened);

        if current_uid() != 0 {
            let err = bind_socket(Path::new("/spacemux-unowned-test.sock"))
                .unwrap_err()
                .to_string();
            assert!(err.contains("owned by uid"), "{err}");
            assert!(!Path::new("/spacemux-unowned-test.sock").exists());
        }

        let private = dir.path().join("private");
        fs::create_dir(&private).unwrap();
        fs::set_permissions(&private, fs::Permissions::from_mode(0o700)).unwrap();
        let link = dir.path().join("link");
        symlink(&private, &link).unwrap();
        let err = bind_socket(&link.join("s.sock")).unwrap_err().to_string();
        assert!(err.contains("symlink"), "{err}");
        assert!(verify_client_socket(&link.join("s.sock")).is_err());

        let file = private.join("file");
        fs::write(&file, "keep").unwrap();
        assert!(bind_socket(&file).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), "keep");

        let sock_link = private.join("linked.sock");
        symlink(private.join("missing"), &sock_link).unwrap();
        assert!(bind_socket(&sock_link).is_err());
        assert!(
            fs::symlink_metadata(&sock_link)
                .unwrap()
                .file_type()
                .is_symlink()
        );

        let path = private.join("s.sock");
        let _listener = bind_socket(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).unwrap();
        assert!(verify_client_socket(&path).is_err());
    }
}
