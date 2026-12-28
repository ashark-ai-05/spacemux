pub mod model;

use anyhow::{Result, anyhow, bail};
use model::{
    Bounds, label, layout_mode, name, navigation_allowed, snapshot_name, web_url, with_session,
};
use serde_json::{Value, json};
use spacemux::client;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use tauri::webview::{NewWindowResponse, PageLoadEvent, WebviewBuilder};
use tauri::{AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, Webview, WebviewUrl};

pub const DAEMON_ARG: &str = "--spacemux-daemon";

#[derive(Default)]
struct Inner {
    session: Option<String>,
    attached: bool,
    webs: HashMap<u32, WebState>,
}

#[derive(Clone, Copy)]
struct WebState {
    bounds: Bounds,
    visible: bool,
}

#[derive(Default, Clone)]
pub struct Desktop(Arc<Mutex<Inner>>);

impl Desktop {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn home_dir() -> Option<PathBuf> {
    let key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(key)
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
}

fn start_daemon() -> Result<()> {
    if client::daemon_alive() {
        return Ok(());
    }
    let (exe, arg) = match std::env::var_os("SPACEMUX_BIN").filter(|p| !p.is_empty()) {
        Some(p) => (PathBuf::from(p), "daemon".to_string()),
        None => (std::env::current_exe()?, DAEMON_ARG.to_string()),
    };
    client::ensure_daemon_launch(client::DaemonLaunch {
        exe,
        arg,
        cwd: home_dir(),
    })
}

pub fn run_daemon() -> Result<()> {
    let path = spacemux::daemon::socket_path();
    #[cfg(unix)]
    {
        let listener = spacemux::daemon::bind_socket(&path)?;
        spacemux::daemon::serve(listener, None)
    }
    #[cfg(windows)]
    {
        spacemux::ipc::serve_loopback(&path, None)
    }
}

impl Inner {
    fn session(&self) -> Result<String> {
        self.session
            .clone()
            .ok_or_else(|| anyhow!("no session is attached"))
    }

    fn rpc(&self, method: &str, params: Value) -> Result<Value> {
        let s = self.session()?;
        client::call(method, with_session(&s, params))
    }

    fn detach(&mut self, app: &AppHandle) {
        self.close_all_webs(app);
        if self.attached
            && let Some(s) = self.session.take()
        {
            let _ = client::call("client_detach", json!({"session": s}));
        }
        self.session = None;
        self.attached = false;
    }

    fn switch(&mut self, app: &AppHandle, session: &str) -> Result<Value> {
        let session = name(session, "session name")?;
        if self.attached && self.session.as_deref() == Some(session.as_str()) {
            return self.rpc("desktop_view", json!({}));
        }
        // Attach to the new session first so a failure leaves the old one usable.
        let view = client::call("desktop_attach", json!({"session": session}))?;
        self.detach(app);
        self.session = Some(session);
        self.attached = true;
        Ok(view)
    }

    fn close_all_webs(&mut self, app: &AppHandle) {
        for (id, _) in self.webs.drain() {
            if let Some(w) = app.get_webview(&label(id)) {
                let _ = w.close();
            }
        }
    }

    fn web_info(&self, pane: u32) -> Result<Value> {
        let view = self.rpc("desktop_view", json!({}))?;
        view["panes"]
            .as_array()
            .and_then(|ps| ps.iter().find(|p| p["id"].as_u64() == Some(pane as u64)))
            .filter(|p| p["kind"] == "web")
            .cloned()
            .ok_or_else(|| anyhow!("web pane {pane} is not in the active tab"))
    }
}

fn apply_bounds(app: &AppHandle, pane: u32, state: WebState) -> Result<()> {
    let Some(w) = app.get_webview(&label(pane)) else {
        return Ok(());
    };
    let window = app
        .get_window("main")
        .ok_or_else(|| anyhow!("main window is closed"))?;
    let scale = window.scale_factor()?;
    let size = window.inner_size()?.to_logical::<f64>(scale);
    match state.bounds.clip(size.width, size.height)? {
        Some(b) if state.visible && !window.is_minimized().unwrap_or(false) => {
            w.set_bounds(tauri::Rect {
                position: LogicalPosition::new(b.x, b.y).into(),
                size: LogicalSize::new(b.width, b.height).into(),
            })?;
            w.show()?;
        }
        _ => w.hide()?,
    }
    Ok(())
}

fn shortcut_script(token: &str) -> String {
    format!(
        r#"(() => {{
  window.addEventListener('keydown', (e) => {{
    let action = null;
    if (e.altKey && !e.ctrlKey && !e.metaKey && !e.shiftKey && e.code === 'KeyW') action = 'flip';
    if (e.key === 'F1') action = 'help';
    if (action) {{
      e.preventDefault();
      e.stopPropagation();
      window.location.href = 'spacemux-action://{token}/' + action;
    }}
  }}, true);
}})();"#
    )
}

fn random_token() -> String {
    // Unique per webview; the action channel can only flip a pane or open help.
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!(
        "{:x}{:x}{:x}",
        t,
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    )
}

fn create_web(
    app: &AppHandle,
    session: &str,
    pane: u32,
    url: url::Url,
    bounds: Bounds,
) -> Result<()> {
    let window = app
        .get_window("main")
        .ok_or_else(|| anyhow!("main window is closed"))?;
    let token = random_token();
    let action_app = app.clone();
    let load_app = app.clone();
    let nav_session = session.to_string();
    let load_session = session.to_string();
    let builder = WebviewBuilder::new(label(pane), WebviewUrl::External(url))
        .focused(false)
        .initialization_script(shortcut_script(&token))
        .on_navigation(move |url| {
            if url.scheme() == "spacemux-action" {
                if url.host_str() == Some(token.as_str()) {
                    let action = url.path().trim_start_matches('/').to_string();
                    let app = action_app.clone();
                    let session = nav_session.clone();
                    std::thread::spawn(move || {
                        let state = app.state::<Desktop>().inner().clone();
                        let mut inner = state.lock();
                        if inner.session.as_deref() != Some(session.as_str()) {
                            return;
                        }
                        if action == "flip" {
                            let _ = flip(&app, &mut inner, pane);
                        } else if action == "help" {
                            for (id, w) in inner.webs.iter_mut() {
                                w.visible = false;
                                if let Some(view) = app.get_webview(&label(*id)) {
                                    let _ = view.hide();
                                }
                            }
                            let _ = app.emit_to("main", "spacemux-help", ());
                        }
                        let _ = app.emit_to("main", "spacemux-changed", ());
                    });
                }
                return false;
            }
            navigation_allowed(url)
        })
        .on_new_window({
            let app = app.clone();
            move |url, _features| {
                // Open ordinary links that request a new window in the same pane.
                if navigation_allowed(&url) {
                    let app = app.clone();
                    std::thread::spawn(move || {
                        if let Some(w) = app.get_webview(&label(pane)) {
                            let _ = w.navigate(url);
                        }
                    });
                }
                NewWindowResponse::Deny
            }
        })
        .on_page_load(move |_webview, payload| {
            if payload.event() == PageLoadEvent::Finished {
                let url = payload.url().to_string();
                if web_url(&url).is_ok() {
                    let app = load_app.clone();
                    let session = load_session.clone();
                    std::thread::spawn(move || {
                        let state = app.state::<Desktop>().inner().clone();
                        let inner = state.lock();
                        if inner.session.as_deref() == Some(session.as_str())
                            && inner.webs.contains_key(&pane)
                        {
                            let _ = inner
                                .rpc("desktop_navigate_web", json!({"pane": pane, "url": url}));
                            let _ = app.emit_to("main", "spacemux-changed", ());
                        }
                    });
                }
            }
        });
    let scale = window.scale_factor()?;
    let size = window.inner_size()?.to_logical::<f64>(scale);
    let b = bounds.clip(size.width, size.height)?.unwrap_or(Bounds {
        x: 0.0,
        y: 0.0,
        width: 1.0,
        height: 1.0,
    });
    let webview = window.add_child(
        builder,
        LogicalPosition::new(b.x, b.y),
        LogicalSize::new(b.width, b.height),
    )?;
    webview.hide()?;
    Ok(())
}

fn flip(app: &AppHandle, inner: &mut Inner, pane: u32) -> Result<Value> {
    inner.web_info(pane)?;
    let result = inner.rpc("desktop_flip_web", json!({"pane": pane}))?;
    let show_shell = result["show_shell"].as_bool().unwrap_or(false);
    if let Some(w) = app.get_webview(&label(pane)) {
        if show_shell {
            w.hide()?;
            if let Some(main) = app.get_webview("main") {
                let _ = main.set_focus();
            }
        } else if let Some(state) = inner.webs.get(&pane).copied() {
            apply_bounds(app, pane, state)?;
        }
    }
    Ok(result)
}

async fn run<F>(webview: Webview, app: AppHandle, f: F) -> std::result::Result<Value, String>
where
    F: FnOnce(&AppHandle, &mut Inner) -> Result<Value> + Send + 'static,
{
    if webview.label() != "main" {
        return Err("this webview is not allowed to control spacemux".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<Desktop>().inner().clone();
        let mut inner = state.lock();
        f(&app, &mut inner).map_err(|e| format!("{e:#}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn connect(app: AppHandle, webview: Webview) -> std::result::Result<Value, String> {
    run(webview, app, move |app, inner| {
        let _ = (&app, &inner);

        start_daemon()?;
        if inner.attached
            && let Ok(v) = inner.rpc("desktop_view", json!({}))
        {
            return Ok(v);
        }
        inner.attached = false;
        inner.session = None;
        inner.close_all_webs(app);
        let list = client::call("list", json!({}))?;
        let sessions = list["sessions"].as_array().cloned().unwrap_or_default();
        let first = sessions
            .iter()
            .find(|s| s["name"] == "main")
            .or_else(|| sessions.first())
            .and_then(|s| s["name"].as_str())
            .unwrap_or("main")
            .to_string();
        inner.switch(app, &first)
    })
    .await
}

#[tauri::command]
async fn list_sessions(app: AppHandle, webview: Webview) -> std::result::Result<Value, String> {
    run(webview, app, move |app, inner| {
        let _ = (&app, &inner);
        client::call("list", json!({}))
    })
    .await
}

#[tauri::command]
async fn new_session(
    app: AppHandle,
    webview: Webview,
    session_name: String,
) -> std::result::Result<Value, String> {
    run(webview, app, move |app, inner| {
        let _ = (&app, &inner);

        let n = name(&session_name, "session name")?;
        client::call("new_session", json!({"name": n}))?;
        inner.switch(app, &n)
    })
    .await
}

#[tauri::command]
async fn switch_session(
    app: AppHandle,
    webview: Webview,
    session_name: String,
) -> std::result::Result<Value, String> {
    run(webview, app, move |app, inner| {
        let _ = (&app, &inner);

        let list = client::call("list", json!({}))?;
        let exists = list["sessions"]
            .as_array()
            .is_some_and(|ss| ss.iter().any(|s| s["name"] == session_name.as_str()));
        if !exists {
            bail!("unknown session {session_name}");
        }
        inner.switch(app, &session_name)
    })
    .await
}

#[tauri::command]
async fn snapshot_session(
    app: AppHandle,
    webview: Webview,
    snapshot: String,
) -> std::result::Result<Value, String> {
    run(webview, app, move |app, inner| {
        let _ = (&app, &inner);

        let n = snapshot_name(&snapshot)?;
        inner.rpc("snapshot", json!({"name": n}))
    })
    .await
}

#[tauri::command]
async fn list_snapshots(app: AppHandle, webview: Webview) -> std::result::Result<Value, String> {
    run(webview, app, move |app, inner| {
        let _ = (&app, &inner);
        client::call("snapshot_list", json!({}))
    })
    .await
}

#[tauri::command]
async fn restore_snapshot(
    app: AppHandle,
    webview: Webview,
    snapshot: String,
    into: String,
) -> std::result::Result<Value, String> {
    run(webview, app, move |app, inner| {
        let _ = (&app, &inner);

        let n = snapshot_name(&snapshot)?;
        let into = name(&into, "session name")?;
        client::call("restore", json!({"name": n, "session": into}))?;
        inner.switch(app, &into)
    })
    .await
}

#[tauri::command]
async fn detach(app: AppHandle, webview: Webview) -> std::result::Result<Value, String> {
    run(webview, app, move |app, inner| {
        let _ = (&app, &inner);

        inner.detach(app);
        Ok(json!({"detached": true}))
    })
    .await
}

#[tauri::command]
async fn get_status(app: AppHandle, webview: Webview) -> std::result::Result<Value, String> {
    run(webview, app, move |app, inner| {
        let _ = (&app, &inner);

        let view = inner.rpc("desktop_view", json!({}))?;
        let live: Vec<u32> = view["panes"]
            .as_array()
            .map(|ps| {
                ps.iter()
                    .filter(|p| p["kind"] == "web")
                    .filter_map(|p| p["id"].as_u64().map(|n| n as u32))
                    .collect()
            })
            .unwrap_or_default();
        // Remove native views for panes closed elsewhere or in another tab.
        let stale: Vec<u32> = inner
            .webs
            .keys()
            .copied()
            .filter(|id| !live.contains(id))
            .collect();
        for id in stale {
            inner.webs.remove(&id);
            if let Some(w) = app.get_webview(&label(id)) {
                let _ = w.close();
            }
        }
        Ok(view)
    })
    .await
}

#[tauri::command]
async fn get_ports(app: AppHandle, webview: Webview) -> std::result::Result<Value, String> {
    run(webview, app, move |app, inner| {
        let _ = (&app, &inner);
        inner.rpc("listening_ports", json!({}))
    })
    .await
}

#[tauri::command]
async fn split_pane(
    app: AppHandle,
    webview: Webview,
    pane: Option<u32>,
    dir: Option<String>,
) -> std::result::Result<Value, String> {
    run(webview, app, move |app, inner| {
        let _ = (&app, &inner);

        let dir = match dir.as_deref() {
            Some("horizontal") => "horizontal",
            None | Some("vertical") => "vertical",
            _ => bail!("invalid split direction"),
        };
        let view = inner.rpc("desktop_view", json!({}))?;
        if view["root"].is_null() {
            return inner.rpc("desktop_add_shell", json!({}));
        }
        let mut params = json!({"dir": dir});
        if let Some(p) = pane {
            params["pane"] = json!(p);
        }
        inner.rpc("split", params)
    })
    .await
}

#[tauri::command]
async fn close_pane(
    app: AppHandle,
    webview: Webview,
    pane: u32,
) -> std::result::Result<Value, String> {
    run(webview, app, move |app, inner| {
        let _ = (&app, &inner);

        let view = inner.rpc("desktop_view", json!({}))?;
        if !view["panes"]
            .as_array()
            .is_some_and(|ps| ps.iter().any(|p| p["id"].as_u64() == Some(pane as u64)))
        {
            bail!("pane {pane} is not in the active tab");
        }
        let result = inner.rpc("kill_pane", json!({"pane": pane}))?;
        inner.webs.remove(&pane);
        if let Some(w) = app.get_webview(&label(pane)) {
            w.close()?;
        }
        Ok(result)
    })
    .await
}

#[tauri::command]
async fn focus_pane(
    app: AppHandle,
    webview: Webview,
    pane: u32,
) -> std::result::Result<Value, String> {
    run(webview, app, move |app, inner| {
        let _ = (&app, &inner);
        inner.rpc("focus", json!({"pane": pane}))
    })
    .await
}

#[tauri::command]
async fn set_layout_mode(
    app: AppHandle,
    webview: Webview,
    mode: String,
) -> std::result::Result<Value, String> {
    run(webview, app, move |app, inner| {
        let _ = (&app, &inner);

        let mode = layout_mode(&mode)?;
        inner.rpc("layout_mode", json!({"mode": mode}))
    })
    .await
}

#[tauri::command]
async fn zoom_pane(
    app: AppHandle,
    webview: Webview,
    pane: u32,
) -> std::result::Result<Value, String> {
    run(webview, app, move |app, inner| {
        let _ = (&app, &inner);

        inner.rpc("focus", json!({"pane": pane}))?;
        inner.rpc("zoom", json!({}))
    })
    .await
}

#[tauri::command]
async fn tab_action(
    app: AppHandle,
    webview: Webview,
    action: String,
    index: Option<u32>,
) -> std::result::Result<Value, String> {
    run(webview, app, move |app, inner| {
        let _ = (&app, &inner);

        match action.as_str() {
            "new" => inner.rpc("new_tab", json!({})),
            "close" => inner.rpc("close_tab", json!({})),
            "select" => inner.rpc(
                "select_tab",
                json!({"index": index.ok_or_else(|| anyhow!("tab index required"))?}),
            ),
            _ => bail!("unknown tab action"),
        }
    })
    .await
}

#[tauri::command]
async fn send_pty_input(
    app: AppHandle,
    webview: Webview,
    pane: u32,
    data: String,
) -> std::result::Result<Value, String> {
    run(webview, app, move |app, inner| {
        let _ = (&app, &inner);

        inner.rpc("pty_input", json!({"pane": pane, "data": data}))
    })
    .await
}

#[tauri::command]
async fn resize_pty(
    app: AppHandle,
    webview: Webview,
    pane: u32,
    cols: u16,
    rows: u16,
) -> std::result::Result<Value, String> {
    run(webview, app, move |app, inner| {
        let _ = (&app, &inner);

        inner.rpc(
            "pty_resize",
            json!({"pane": pane, "cols": cols, "rows": rows}),
        )
    })
    .await
}

#[tauri::command]
async fn poll_pane_output(
    app: AppHandle,
    webview: Webview,
    panes: Value,
) -> std::result::Result<Value, String> {
    run(webview, app, move |app, inner| {
        let _ = (&app, &inner);

        let result = inner.rpc("pty_poll", json!({"panes": panes}))?;
        Ok(result)
    })
    .await
}

#[tauri::command]
async fn open_web_pane(
    app: AppHandle,
    webview: Webview,
    url: String,
    pair: Option<u32>,
) -> std::result::Result<Value, String> {
    run(webview, app, move |app, inner| {
        let _ = (&app, &inner);

        let parsed = web_url(&url)?;
        let mut params = json!({"url": parsed.as_str()});
        if let Some(p) = pair {
            params["pair"] = json!(p);
        }
        let view = inner.rpc("desktop_view", json!({}))?;
        if view["root"].is_null() {
            inner.rpc("desktop_add_shell", json!({}))?;
        }
        inner.rpc("desktop_open_web", params)
    })
    .await
}

#[derive(serde::Deserialize)]
struct WebSync {
    pane: u32,
    bounds: Bounds,
    visible: bool,
}

#[tauri::command]
async fn sync_web_pane_bounds(
    app: AppHandle,
    webview: Webview,
    panes: Vec<WebSync>,
) -> std::result::Result<Value, String> {
    run(webview, app, move |app, inner| {
        let _ = (&app, &inner);

        let view = inner.rpc("desktop_view", json!({}))?;
        let session = inner.session()?;
        let mut errors = Vec::new();
        for item in panes {
            let result = (|| -> Result<()> {
                let info = view["panes"]
                    .as_array()
                    .and_then(|ps| {
                        ps.iter()
                            .find(|p| p["id"].as_u64() == Some(item.pane as u64))
                    })
                    .filter(|p| p["kind"] == "web")
                    .ok_or_else(|| anyhow!("web pane {} is not in the active tab", item.pane))?;
                let show_shell = info["show_shell"].as_bool().unwrap_or(false);
                let state = WebState {
                    bounds: item.bounds,
                    visible: item.visible && !show_shell,
                };
                // Validate bounds even when hidden.
                item.bounds.clip(1.0, 1.0)?;
                if app.get_webview(&label(item.pane)).is_none() {
                    if !state.visible {
                        return Ok(());
                    }
                    let url = web_url(info["url"].as_str().unwrap_or(""))?;
                    create_web(app, &session, item.pane, url, item.bounds)?;
                }
                inner.webs.insert(item.pane, state);
                apply_bounds(app, item.pane, state)
            })();
            if let Err(e) = result {
                errors.push(format!("{e:#}"));
            }
        }
        if errors.is_empty() {
            Ok(json!({"synced": true}))
        } else {
            bail!("{}", errors.join("; "))
        }
    })
    .await
}

#[tauri::command]
async fn flip_web_pane(
    app: AppHandle,
    webview: Webview,
    pane: u32,
) -> std::result::Result<Value, String> {
    run(webview, app, move |app, inner| {
        let _ = (&app, &inner);
        flip(app, inner, pane)
    })
    .await
}

#[tauri::command]
async fn close_web_pane(
    app: AppHandle,
    webview: Webview,
    pane: u32,
) -> std::result::Result<Value, String> {
    run(webview, app, move |app, inner| {
        let _ = (&app, &inner);

        inner.web_info(pane)?;
        let result = inner.rpc("kill_pane", json!({"pane": pane}))?;
        inner.webs.remove(&pane);
        if let Some(w) = app.get_webview(&label(pane)) {
            w.close()?;
        }
        Ok(result)
    })
    .await
}

#[tauri::command]
async fn navigate_web_pane(
    app: AppHandle,
    webview: Webview,
    pane: u32,
    url: String,
) -> std::result::Result<Value, String> {
    run(webview, app, move |app, inner| {
        let _ = (&app, &inner);

        let parsed = web_url(&url)?;
        inner.web_info(pane)?;
        let result = inner.rpc(
            "desktop_navigate_web",
            json!({"pane": pane, "url": parsed.as_str()}),
        )?;
        if let Some(w) = app.get_webview(&label(pane)) {
            w.navigate(parsed)?;
        }
        Ok(result)
    })
    .await
}

#[tauri::command]
async fn open_external(
    app: AppHandle,
    webview: Webview,
    url: String,
) -> std::result::Result<Value, String> {
    run(webview, app, move |app, inner| {
        let _ = (&app, &inner);

        web_url(&url)?;
        Ok(json!({"opened": spacemux::platform::open_url(&url)?}))
    })
    .await
}

fn detach_on_exit(app: &AppHandle) {
    let state = app.state::<Desktop>().inner().clone();
    let mut inner = state.lock();
    inner.detach(app);
}

pub fn run_app() {
    let app = tauri::Builder::default()
        .manage(Desktop::default())
        .invoke_handler(tauri::generate_handler![
            connect,
            list_sessions,
            new_session,
            switch_session,
            snapshot_session,
            list_snapshots,
            restore_snapshot,
            detach,
            get_status,
            get_ports,
            split_pane,
            close_pane,
            focus_pane,
            set_layout_mode,
            zoom_pane,
            tab_action,
            send_pty_input,
            resize_pty,
            poll_pane_output,
            open_web_pane,
            sync_web_pane_bounds,
            flip_web_pane,
            close_web_pane,
            navigate_web_pane,
            open_external
        ])
        .setup(|app| {
            let window = tauri::window::WindowBuilder::new(app, "main")
                .title("spacemux")
                .inner_size(1440.0, 900.0)
                .min_inner_size(720.0, 480.0)
                .center()
                .build()?;
            let size = window.inner_size()?;
            window.add_child(
                WebviewBuilder::new("main", WebviewUrl::App("index.html".into()))
                    .auto_resize()
                    .on_navigation(|url| {
                        url.scheme() == "tauri"
                            || url.host_str() == Some("tauri.localhost")
                            || (cfg!(debug_assertions)
                                && url.host_str() == Some("localhost")
                                && url.port() == Some(1420))
                    }),
                LogicalPosition::new(0.0, 0.0),
                size,
            )?;
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() != "main" {
                return;
            }
            match event {
                tauri::WindowEvent::Resized(_)
                | tauri::WindowEvent::ScaleFactorChanged { .. }
                | tauri::WindowEvent::Focused(true) => {
                    let app = window.app_handle().clone();
                    std::thread::spawn(move || {
                        let state = app.state::<Desktop>().inner().clone();
                        let inner = state.lock();
                        if let Some(main) = app.get_webview("main")
                            && let Some(w) = app.get_window("main")
                            && let Ok(size) = w.inner_size()
                        {
                            let _ = main.set_size(size);
                        }
                        for (id, web) in &inner.webs {
                            let _ = apply_bounds(&app, *id, *web);
                        }
                        let _ = app.emit_to("main", "spacemux-resize", ());
                    });
                }
                _ => {}
            }
        })
        .build(tauri::generate_context!())
        .expect("failed to build spacemux desktop");

    app.run(|app, event| {
        if matches!(event, tauri::RunEvent::Exit) {
            // Only detach this client. The daemon and its processes keep running.
            detach_on_exit(app);
        }
    });
}
