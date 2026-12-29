//! Daemon API used by the desktop app. All methods are additive; the terminal
//! client continues to use its existing protocol.

use super::*;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebPair {
    pub shell: PaneId,
    pub show_shell: bool,
}

fn replace(node: &mut Node, target: PaneId, with: PaneId) -> bool {
    match node {
        Node::Leaf { pane } if *pane == target => {
            *pane = with;
            true
        }
        Node::Leaf { .. } => false,
        Node::Split { first, second, .. } => {
            replace(first, target, with) || replace(second, target, with)
        }
    }
}

impl Daemon {
    pub(super) fn desktop_handle(
        &mut self,
        method: &str,
        session: &str,
        params: &Value,
    ) -> Result<Value> {
        match method {
            "desktop_attach" => {
                self.ensure_session(session)?;
                let s = self.session_mut(session)?;
                s.detached = false;
                s.attached = s.attached.saturating_add(1);
                self.desktop_view(session)
            }
            "desktop_view" => self.desktop_view(session),
            "desktop_add_shell" => {
                let s = self
                    .sessions
                    .get(session)
                    .ok_or_else(|| anyhow!("unknown session {session}"))?;
                if s.tabs[s.active].root.is_some() {
                    bail!("active tab is not empty");
                }
                let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
                let id = self.spawn_shell(&cwd, None, None)?;
                let s = self.session_mut(session)?;
                let tab = &mut s.tabs[s.active];
                tab.root = Some(Node::leaf(id));
                tab.focus = id;
                Ok(json!({"pane": id}))
            }
            "desktop_open_web" => {
                let url = params
                    .get("url")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow!("url required"))?;
                crate::platform::validate_web_url(url)?;
                self.ensure_session(session)?;
                let source = params
                    .get("pair")
                    .and_then(|v| v.as_u64())
                    .map(|id| id as PaneId);
                let focus = self.tab_focus(session)?;
                let anchor = source.unwrap_or(focus);
                let cwd = self
                    .panes
                    .get(&anchor)
                    .map(|p| p.cwd_now())
                    .unwrap_or_else(|| {
                        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
                    });
                if let Some(src) = source {
                    let in_tab = self.sessions[session].tabs[self.sessions[session].active]
                        .root
                        .as_ref()
                        .is_some_and(|r| r.contains(src));
                    if !in_tab
                        || !matches!(
                            self.panes.get(&src).map(|p| &p.body),
                            Some(PaneBody::Shell(_))
                        )
                    {
                        bail!("pane {src} is not a shell in the active tab");
                    }
                }
                let shell = match source {
                    Some(src) => src,
                    None => self.spawn_shell(&cwd, None, None)?,
                };
                let id = self.alloc();
                self.panes.insert(
                    id,
                    Pane {
                        id,
                        title: url.to_string(),
                        cwd,
                        kind: PaneKind::Web,
                        body: PaneBody::Web(crate::pane::WebPane {
                            url: url.to_string(),
                            status: "desktop".into(),
                            lines: vec!["Open in spacemux desktop".into()],
                            fetched_ok: true,
                        }),
                        floating: false,
                        sticky: false,
                        scroll_offset: 0,
                        source: None,
                        restored_scrollback: None,
                    },
                );
                self.web_pairs.insert(
                    id,
                    WebPair {
                        shell,
                        show_shell: false,
                    },
                );
                if let Some(src) = source {
                    let s = self.session_mut(session)?;
                    let tab = &mut s.tabs[s.active];
                    if let Some(root) = tab.root.as_mut() {
                        replace(root, src, id);
                    }
                    tab.focus = id;
                } else if let Err(e) = self.place_beside_focus(session, id) {
                    self.drop_pane(id);
                    return Err(e);
                }
                Ok(json!({"pane": id, "shell": shell, "url": url}))
            }
            "desktop_flip_web" => {
                let id = self.web_in_session(session, params)?;
                let shell = self.ensure_web_shell(id)?;
                let pair = self.web_pairs.get_mut(&id).unwrap();
                pair.show_shell = match params.get("show_shell").and_then(|v| v.as_bool()) {
                    Some(v) => v,
                    None => !pair.show_shell,
                };
                Ok(json!({"pane": id, "shell": shell, "show_shell": pair.show_shell}))
            }
            "desktop_navigate_web" => {
                let id = self.web_in_session(session, params)?;
                let url = params
                    .get("url")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow!("url required"))?;
                crate::platform::validate_web_url(url)?;
                let p = self.panes.get_mut(&id).unwrap();
                if let PaneBody::Web(w) = &mut p.body {
                    w.url = url.to_string();
                    w.status = "desktop".into();
                    w.fetched_ok = true;
                }
                p.title = url.to_string();
                Ok(json!({"pane": id, "url": url}))
            }
            "pty_input" => {
                let id = self.session_pane(session, params)?;
                let data = params
                    .get("data")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow!("base64 data required"))?;
                let bytes = STANDARD.decode(data)?;
                match self.panes.get_mut(&id).map(|p| &mut p.body) {
                    Some(PaneBody::Shell(pty)) => {
                        pty.write_bytes(&bytes)?;
                        Ok(json!({"written": bytes.len()}))
                    }
                    _ => bail!("pane {id} is not a shell"),
                }
            }
            "pty_resize" => {
                let id = self.session_pane(session, params)?;
                let dim = |key: &str| -> Result<u16> {
                    let n = params
                        .get(key)
                        .and_then(|v| v.as_u64())
                        .ok_or_else(|| anyhow!("{key} required"))?;
                    if !(1..=1000).contains(&n) {
                        bail!("{key} must be between 1 and 1000");
                    }
                    Ok(n as u16)
                };
                let cols = dim("cols")?;
                let rows = dim("rows")?;
                match self.panes.get_mut(&id).map(|p| &mut p.body) {
                    Some(PaneBody::Shell(pty)) => {
                        pty.resize(rows, cols);
                        Ok(json!({"pane": id, "cols": cols, "rows": rows}))
                    }
                    _ => bail!("pane {id} is not a shell"),
                }
            }
            "pty_poll" => {
                let requests = params
                    .get("panes")
                    .and_then(|v| v.as_array())
                    .ok_or_else(|| anyhow!("panes required"))?;
                let mut out = Vec::new();
                for req in requests {
                    let id = self.session_pane(session, req)?;
                    let cursor = req.get("cursor").and_then(|v| v.as_u64());
                    let p = self
                        .panes
                        .get_mut(&id)
                        .ok_or_else(|| anyhow!("unknown pane {id}"))?;
                    let restored = p.restored_scrollback.clone();
                    let PaneBody::Shell(pty) = &mut p.body else {
                        bail!("pane {id} is not a shell");
                    };
                    pty.refresh_exit();
                    let s = pty.screen.lock().unwrap_or_else(|e| e.into_inner());
                    let start = s.total - s.raw.len() as u64;
                    let reset = cursor.is_none_or(|c| c < start || c > s.total);
                    let from = if reset { start } else { cursor.unwrap() };
                    let offset = (from - start) as usize;
                    // Bound each response so large bursts are delivered in chunks.
                    let end = (offset + 128 * 1024).min(s.raw.len());
                    let data = STANDARD.encode(&s.raw[offset..end]);
                    let mut item = json!({
                        "pane": id,
                        "data": data,
                        "cursor": start + end as u64,
                        "reset": reset,
                        "exited": s.exited,
                    });
                    if reset && let Some(prev) = restored {
                        item["restored"] = json!(prev);
                    }
                    out.push(item);
                }
                Ok(json!({"panes": out}))
            }
            "listening_ports" => {
                let ids = self.session_all_panes(session)?;
                let rows = crate::pane::process_rows();
                let ports = crate::platform::listening_ports();
                let mut out = Vec::new();
                for id in ids {
                    if let Some(PaneBody::Shell(pty)) = self.panes.get(&id).map(|p| &p.body)
                        && let Some(pid) = pty.pid
                    {
                        let tree = crate::pane::process_ids(pid, &rows);
                        for port in ports.iter().filter(|p| tree.contains(&p.pid)) {
                            out.push(json!({
                                "pane": id,
                                "pid": port.pid,
                                "port": port.port,
                                "address": port.address,
                                "url": format!("http://127.0.0.1:{}", port.port),
                            }));
                        }
                    }
                }
                Ok(json!({"ports": out}))
            }
            other => bail!("unknown method {other}"),
        }
    }

    fn session_all_panes(&self, session: &str) -> Result<Vec<PaneId>> {
        let s = self
            .sessions
            .get(session)
            .ok_or_else(|| anyhow!("unknown session {session}"))?;
        let mut ids: Vec<PaneId> = s
            .tabs
            .iter()
            .filter_map(|t| t.root.as_ref())
            .flat_map(|r| r.panes())
            .collect();
        let paired: Vec<PaneId> = ids
            .iter()
            .filter_map(|id| self.web_pairs.get(id).map(|p| p.shell))
            .collect();
        ids.extend(paired);
        Ok(ids)
    }

    fn session_pane(&self, session: &str, params: &Value) -> Result<PaneId> {
        let id = params
            .get("pane")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| anyhow!("pane required"))? as PaneId;
        if !self.session_all_panes(session)?.contains(&id) {
            bail!("pane {id} is not in session {session}");
        }
        Ok(id)
    }

    fn web_in_session(&self, session: &str, params: &Value) -> Result<PaneId> {
        let id = self.session_pane(session, params)?;
        if !matches!(self.panes.get(&id).map(|p| &p.body), Some(PaneBody::Web(_))) {
            bail!("pane {id} is not a web pane");
        }
        Ok(id)
    }

    fn ensure_web_shell(&mut self, id: PaneId) -> Result<PaneId> {
        if let Some(pair) = self.web_pairs.get(&id)
            && self.panes.contains_key(&pair.shell)
        {
            return Ok(pair.shell);
        }
        let cwd = self.panes[&id].cwd.clone();
        let shell = self.spawn_shell(&cwd, None, None)?;
        self.web_pairs.insert(
            id,
            WebPair {
                shell,
                show_shell: false,
            },
        );
        Ok(shell)
    }

    fn desktop_view(&mut self, session: &str) -> Result<Value> {
        if !self.sessions.contains_key(session) {
            bail!("unknown session {session}");
        }
        self.refresh_components(session);
        let s = &self.sessions[session];
        let tab = &s.tabs[s.active];
        let root = tab.root.clone();
        let ids = root.as_ref().map(|r| r.panes()).unwrap_or_default();
        let mut panes = Vec::new();
        for id in ids {
            let pair = self.web_pairs.get(&id).cloned();
            let Some(p) = self.panes.get_mut(&id) else {
                continue;
            };
            let (label, state) = p.agent_label();
            let mut v = json!({
                "id": id,
                "kind": p.kind,
                "title": p.title,
                "agent": label,
                "state": state.badge(),
                "urls": p.detected_urls(),
                "floating": p.floating,
            });
            match &p.body {
                PaneBody::Web(w) => {
                    v["url"] = json!(w.url);
                    v["shell"] = json!(pair.as_ref().map(|p| p.shell));
                    v["show_shell"] = json!(pair.as_ref().is_some_and(|p| p.show_shell));
                }
                PaneBody::Component(c) => v["lines"] = json!(c.lines),
                PaneBody::Shell(_) => {}
            }
            panes.push(v);
        }
        let s = &self.sessions[session];
        let tab = &s.tabs[s.active];
        Ok(json!({
            "session": session,
            "tabs": s.tabs.iter().map(|t| t.name.clone()).collect::<Vec<_>>(),
            "active_tab": s.active,
            "focus": tab.focus,
            "zoomed": tab.zoomed,
            "mode": tab.mode,
            "root": root,
            "panes": panes,
            "attached": s.attached,
            "detached": s.detached,
            "remotes": self.remotes.iter().map(|r| json!({
                "name": r.name, "kind": r.kind, "target": r.target
            })).collect::<Vec<_>>(),
            "notifications": self.notifications.iter().rev().take(5).cloned().collect::<Vec<_>>(),
        }))
    }
}
