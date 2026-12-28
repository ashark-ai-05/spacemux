//! Interactive ratatui client. Talks to the daemon over the Unix socket.

use crate::client::call;
use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyModifiers};
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use serde_json::{Value, json};
use std::io::stdout;
use std::time::Duration;

pub fn attach(session: &str) -> Result<()> {
    enable_raw_mode()?;
    let mut stdout = stdout();
    crossterm::execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;
    let result = run(&mut terminal, session);
    disable_raw_mode()?;
    crossterm::execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;
    let _ = call("client-detach", json!({"session": session}));
    result
}

fn run(terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>, session: &str) -> Result<()> {
    let size = terminal.size()?;
    let _ = call(
        "attach",
        json!({"session": session, "cols": size.width, "rows": size.height}),
    )?;
    let mut prefix = false;
    let mut help = false;
    let mut palette = false;
    let mut palette_buf = String::new();
    let mut scroll_mode = false;
    let mut message = String::new();

    loop {
        let size = terminal.size()?;
        let frame = call(
            "frame",
            json!({"session": session, "cols": size.width, "rows": size.height}),
        )?;
        terminal.draw(|f| {
            draw(
                f,
                &frame,
                prefix,
                help,
                palette,
                &palette_buf,
                scroll_mode,
                &message,
            );
        })?;

        if !event::poll(Duration::from_millis(80))? {
            continue;
        }
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind == crossterm::event::KeyEventKind::Release {
            continue;
        }
        if help {
            help = false;
            continue;
        }
        if palette {
            match key.code {
                KeyCode::Esc => {
                    palette = false;
                    palette_buf.clear();
                }
                KeyCode::Enter => {
                    message = run_palette(session, &palette_buf);
                    palette = false;
                    palette_buf.clear();
                }
                KeyCode::Backspace => {
                    palette_buf.pop();
                }
                KeyCode::Char(c) => palette_buf.push(c),
                _ => {}
            }
            continue;
        }
        if prefix {
            prefix = false;
            if handle_prefix(
                session,
                key,
                &mut help,
                &mut palette,
                &mut scroll_mode,
                &mut message,
            )? {
                return Ok(());
            }
            continue;
        }
        if is_prefix(key) {
            prefix = true;
            continue;
        }
        if scroll_mode {
            match key.code {
                KeyCode::Char('q') | KeyCode::Esc => scroll_mode = false,
                KeyCode::Char('k') | KeyCode::Up => {
                    let _ = call("scroll", json!({"session": session, "delta": 1}));
                }
                KeyCode::Char('j') | KeyCode::Down => {
                    let _ = call("scroll", json!({"session": session, "delta": -1}));
                }
                _ => {}
            }
            continue;
        }
        if let Some(bytes) = key_bytes(key) {
            let text = String::from_utf8_lossy(&bytes).to_string();
            let _ = call("send-keys", json!({"session": session, "keys": text}));
        }
    }
}

fn is_prefix(key: KeyEvent) -> bool {
    key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('b'))
}

fn handle_prefix(
    session: &str,
    key: KeyEvent,
    help: &mut bool,
    palette: &mut bool,
    scroll_mode: &mut bool,
    message: &mut String,
) -> Result<bool> {
    match key.code {
        KeyCode::Char('d') => return Ok(true),
        KeyCode::Char('%') | KeyCode::Char('v') => {
            let _ = call("split", json!({"session": session, "dir": "vertical"}));
        }
        KeyCode::Char('"') | KeyCode::Char('s') => {
            let _ = call("split", json!({"session": session, "dir": "horizontal"}));
        }
        KeyCode::Char('o') | KeyCode::Right | KeyCode::Char('l') => {
            let _ = call("focus", json!({"session": session, "dir": "next"}));
        }
        KeyCode::Left | KeyCode::Char('h') => {
            let _ = call("focus", json!({"session": session, "dir": "prev"}));
        }
        KeyCode::Char('x') => {
            let _ = call("kill-pane", json!({"session": session}));
        }
        KeyCode::Char('z') => {
            let _ = call("zoom", json!({"session": session}));
        }
        KeyCode::Char('c') => {
            let _ = call("new-tab", json!({"session": session}));
        }
        KeyCode::Char('n') => {
            let _ = call("select-tab", json!({"session": session, "step": 1}));
        }
        KeyCode::Char('p') => {
            let _ = call("select-tab", json!({"session": session, "step": -1}));
        }
        KeyCode::Char('?') => *help = true,
        KeyCode::Char(':') => *palette = true,
        KeyCode::Char('[') => *scroll_mode = true,
        KeyCode::Char(' ') => {
            let _ = call("layout-mode", json!({"session": session, "mode": "canvas"}));
        }
        KeyCode::Char('t') => {
            let _ = call("layout-mode", json!({"session": session, "mode": "tile"}));
        }
        KeyCode::Char('w') => {
            let _ = call("layout-mode", json!({"session": session, "mode": "scroll"}));
        }
        KeyCode::Char('f') => {
            let _ = call("float", json!({"session": session}));
        }
        KeyCode::Char('m') => {
            let _ = call("swap", json!({"session": session}));
        }
        KeyCode::Char('=') => {
            let _ = call("resize", json!({"session": session, "delta": 0.05}));
        }
        KeyCode::Char('-') => {
            let _ = call("resize", json!({"session": session, "delta": -0.05}));
        }
        KeyCode::Char('u') => match call("open-url", json!({"session": session})) {
            Ok(v) => *message = format!("open {}", v["url"].as_str().unwrap_or("")),
            Err(e) => *message = e.to_string(),
        },
        KeyCode::Char('g') => {
            let _ = call(
                "component",
                json!({"session": session, "action": "run", "name": "git"}),
            );
        }
        KeyCode::Char('e') => {
            let _ = call(
                "component",
                json!({"session": session, "action": "run", "name": "explorer"}),
            );
        }
        KeyCode::Char('a') => {
            let _ = call(
                "component",
                json!({"session": session, "action": "run", "name": "agents"}),
            );
        }
        _ => {}
    }
    Ok(false)
}

fn run_palette(session: &str, input: &str) -> String {
    let mut parts = input.split_whitespace();
    let Some(cmd) = parts.next() else {
        return String::new();
    };
    let rest: Vec<&str> = parts.collect();
    let result = match cmd {
        "split" => call(
            "split",
            json!({"session": session, "dir": rest.first().copied().unwrap_or("vertical")}),
        ),
        "component" => call(
            "component",
            json!({"session": session, "action": "run", "name": rest.first().copied().unwrap_or("clock")}),
        ),
        "web" => call(
            "web",
            json!({"session": session, "url": rest.first().copied().unwrap_or("")}),
        ),
        "snapshot" => call(
            "snapshot",
            json!({"session": session, "name": rest.first().copied().unwrap_or(session)}),
        ),
        "notify" => call(
            "notify",
            json!({"session": session, "message": rest.join(" ")}),
        ),
        "mode" => call(
            "layout-mode",
            json!({"session": session, "mode": rest.first().copied().unwrap_or("tile")}),
        ),
        "tab" => call("new-tab", json!({"session": session})),
        other => Err(anyhow::anyhow!("unknown command {other}")),
    };
    match result {
        Ok(_) => format!("ok: {input}"),
        Err(e) => e.to_string(),
    }
}

fn key_bytes(key: KeyEvent) -> Option<Vec<u8>> {
    if key.modifiers.contains(KeyModifiers::CONTROL)
        && let KeyCode::Char(c) = key.code
    {
        let b = (c.to_ascii_lowercase() as u8)
            .wrapping_sub(b'a')
            .wrapping_add(1);
        return Some(vec![b]);
    }
    match key.code {
        KeyCode::Char(c) => Some(c.to_string().into_bytes()),
        KeyCode::Enter => Some(vec![b'\r']),
        KeyCode::Backspace => Some(vec![0x7f]),
        KeyCode::Tab => Some(vec![b'\t']),
        KeyCode::Esc => Some(vec![0x1b]),
        KeyCode::Up => Some(b"\x1b[A".to_vec()),
        KeyCode::Down => Some(b"\x1b[B".to_vec()),
        KeyCode::Right => Some(b"\x1b[C".to_vec()),
        KeyCode::Left => Some(b"\x1b[D".to_vec()),
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn draw(
    f: &mut ratatui::Frame,
    frame: &Value,
    prefix: bool,
    help: bool,
    palette: bool,
    palette_buf: &str,
    scroll_mode: bool,
    message: &str,
) {
    let area = f.area();
    let panes = frame["panes"].as_array().cloned().unwrap_or_default();
    for pane in panes {
        let x = pane["x"].as_u64().unwrap_or(0) as u16;
        let y = pane["y"].as_u64().unwrap_or(0) as u16;
        let w = pane["w"].as_u64().unwrap_or(1) as u16;
        let h = pane["h"].as_u64().unwrap_or(1) as u16;
        if w == 0 || h == 0 || x >= area.width || y >= area.height {
            continue;
        }
        let rect = Rect {
            x,
            y,
            width: w.min(area.width.saturating_sub(x)),
            height: h.min(area.height.saturating_sub(y).saturating_sub(1)),
        };
        if rect.width < 2 || rect.height < 2 {
            continue;
        }
        let focused = pane["focused"].as_bool().unwrap_or(false);
        let agent = pane["agent"].as_str().unwrap_or("");
        let state = pane["state"].as_str().unwrap_or("");
        let title = format!(
            " {} {} {}{} ",
            pane["id"],
            pane["title"].as_str().unwrap_or(""),
            agent,
            if state.is_empty() {
                String::new()
            } else {
                format!(" [{state}]")
            }
        );
        let border = if focused {
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::DarkGray)
        };
        let lines: Vec<Line> = pane["lines"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|l| Line::from(l.as_str().unwrap_or("").to_string()))
            .collect();
        let block = Block::default()
            .borders(Borders::ALL)
            .title(title)
            .border_style(border);
        f.render_widget(Paragraph::new(lines).block(block), rect);
    }

    let tabs = frame["tabs"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let name = t.as_str().unwrap_or("");
            if i as u64 == frame["active_tab"].as_u64().unwrap_or(0) {
                format!("[{name}]")
            } else {
                name.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    let mode = frame["mode"].as_str().unwrap_or("tile");
    let session = frame["session"].as_str().unwrap_or("");
    let attached = frame["attached"].as_u64().unwrap_or(0);
    let mut status =
        format!(" spacemux  {session}  {tabs}  {mode}  clients {attached}  Ctrl-b ? help ");
    if prefix {
        status.push_str(" PREFIX ");
    }
    if scroll_mode {
        status.push_str(" SCROLL ");
    }
    if !message.is_empty() {
        status.push_str(message);
    }
    let status_area = Rect {
        x: 0,
        y: area.height.saturating_sub(1),
        width: area.width,
        height: 1,
    };
    f.render_widget(
        Paragraph::new(status).style(Style::default().fg(Color::Black).bg(Color::Cyan)),
        status_area,
    );

    if help {
        let text = vec![
            "Ctrl-b then:",
            "  % / v   split side by side     \" / s   split stacked",
            "  o / arrows  focus next/prev    x  close pane    z  zoom",
            "  c  new tab    n/p  next/prev tab",
            "  d  detach (programs keep running)",
            "  space  canvas    t  tiles    w  scrolling columns",
            "  f  float    m  swap    =/-  resize",
            "  [  scrollback (j/k, q exit)",
            "  e  explorer   g  git   a  agents",
            "  u  open detected URL",
            "  :  command palette (split, component, web, snapshot, notify, mode)",
            "  ?  this help",
        ];
        popup(f, area, "Help", &text);
    }
    if palette {
        popup(f, area, "Command", &[":", palette_buf]);
    }
}

fn popup(f: &mut ratatui::Frame, area: Rect, title: &str, lines: &[&str]) {
    let width = area.width.min(78);
    let height = (lines.len() as u16 + 2).min(area.height);
    let rect = Rect {
        x: area.width.saturating_sub(width) / 2,
        y: area.height.saturating_sub(height) / 2,
        width,
        height,
    };
    f.render_widget(Clear, rect);
    let body: Vec<Line> = lines
        .iter()
        .map(|l| Line::from(Span::raw((*l).to_string())))
        .collect();
    f.render_widget(
        Paragraph::new(body).block(Block::default().borders(Borders::ALL).title(title)),
        rect,
    );
}
