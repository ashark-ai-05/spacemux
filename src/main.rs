use spacemux::{client, daemon, tcp, tui};

use anyhow::{Result, anyhow};
use clap::{Parser, Subcommand};
use client::{call, ensure_daemon};
use serde_json::{Value, json};
use std::io::{self, Read};

#[derive(Parser)]
#[command(
    name = "spacemux",
    version,
    about = "Persistent terminal workspace multiplexer"
)]
struct Cli {
    /// Session name
    #[arg(short, long, global = true, default_value = "main")]
    session: String,
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Run the daemon in the foreground
    Daemon {
        /// Enable TCP control (requires --token-file).
        /// Defaults to 127.0.0.1:7878; a bare port also binds to 127.0.0.1.
        #[arg(
            long,
            num_args = 0..=1,
            default_missing_value = "127.0.0.1:7878",
            value_name = "ADDR"
        )]
        listen: Option<String>,
        /// File containing a TCP token of at least 32 characters
        #[arg(long)]
        token_file: Option<String>,
        /// Allow TCP to bind to a non-loopback address (unencrypted)
        #[arg(long, requires = "listen")]
        allow_non_loopback: bool,
    },
    /// Start the daemon in the background
    Start,
    /// Attach the interactive client
    Attach {
        name: Option<String>,
    },
    /// Detach bookkeeping for a session; processes keep running
    Detach,
    /// List sessions
    List,
    /// Create a session
    NewSession {
        name: String,
    },
    /// Split the focused pane
    Split {
        #[arg(long)]
        horizontal: bool,
        #[arg(long)]
        vertical: bool,
        #[arg(long)]
        command: Option<String>,
    },
    /// Focus a pane
    Focus {
        #[arg(long)]
        pane: Option<u32>,
        #[arg(long, default_value = "next")]
        dir: String,
    },
    /// Resize the focused pane split
    Resize {
        #[arg(long, default_value_t = 0.05)]
        delta: f32,
    },
    /// Close a pane
    KillPane {
        #[arg(long)]
        pane: Option<u32>,
    },
    /// Send keys to a pane
    SendKeys {
        keys: String,
        #[arg(long)]
        pane: Option<u32>,
        #[arg(long)]
        submit: bool,
    },
    /// Capture pane text
    Capture {
        #[arg(long)]
        pane: Option<u32>,
        #[arg(long)]
        scrollback: bool,
    },
    /// Save a workspace snapshot, including scrollback
    Snapshot {
        name: Option<String>,
        #[arg(long)]
        export: Option<String>,
    },
    /// Restore a snapshot into a new session
    Restore {
        name: String,
        #[arg(long)]
        into: Option<String>,
    },
    /// Component commands
    Component {
        #[command(subcommand)]
        action: ComponentCmd,
    },
    /// Remote host federation
    Remote {
        #[command(subcommand)]
        action: RemoteCmd,
    },
    /// Apply a declarative layout
    Layout {
        #[command(subcommand)]
        action: LayoutCmd,
    },
    /// Show session status and agent badges
    Status,
    /// Post a notification
    Notify {
        message: String,
        #[arg(long, default_value = "info")]
        level: String,
    },
    /// Send keys to every pane in the session
    Broadcast {
        keys: String,
        #[arg(long)]
        submit: bool,
    },
    /// Open a web preview pane
    Web {
        url: String,
    },
    /// Open a detected URL in the system browser
    OpenUrl {
        #[arg(long)]
        pane: Option<u32>,
    },
    /// Record an agent cost report
    Cost {
        #[arg(long)]
        session_id: String,
        #[arg(long, default_value_t = 0.0)]
        usd: f64,
        #[arg(long, default_value_t = 0)]
        input_tokens: u64,
        #[arg(long, default_value_t = 0)]
        output_tokens: u64,
    },
    /// Send one JSON control request and print the reply
    Rpc {
        request: Option<String>,
    },
    /// Stop the daemon
    Shutdown,
    NewTab,
    /// Close the active tab and its panes
    CloseTab,
}

#[derive(Subcommand)]
enum ComponentCmd {
    List,
    Run {
        name: String,
        #[arg(long)]
        arg: Option<String>,
    },
    Connect {
        from: u32,
        to: u32,
    },
    Disconnect {
        from: u32,
        to: u32,
    },
}

#[derive(Subcommand)]
enum RemoteCmd {
    Add {
        name: String,
        #[arg(long)]
        ssh: Option<String>,
        #[arg(long)]
        tcp: Option<String>,
        #[arg(long)]
        token_file: Option<String>,
    },
    List,
    Sessions,
    Forget {
        name: String,
    },
}

#[derive(Subcommand)]
enum LayoutCmd {
    Apply { path: String },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let session = cli.session;
    match cli.command {
        None => {
            ensure_daemon()?;
            let _ = call("new-session", json!({"name": session, "session": session}));
            tui::attach(&session)
        }
        Some(Commands::Daemon {
            listen,
            token_file,
            allow_non_loopback,
        }) => {
            let tcp = tcp::prepare(listen.as_deref(), token_file.as_deref(), allow_non_loopback)?;
            let path = daemon::socket_path();
            #[cfg(unix)]
            {
                let listener = daemon::bind_socket(&path)?;
                daemon::serve(listener, tcp)
            }
            #[cfg(windows)]
            {
                spacemux::ipc::serve_loopback(&path, tcp)
            }
        }
        Some(Commands::Start) => {
            ensure_daemon()?;
            println!("daemon ready at {}", daemon::socket_path().display());
            Ok(())
        }
        Some(Commands::Attach { name }) => {
            ensure_daemon()?;
            let name = name.unwrap_or(session);
            tui::attach(&name)
        }
        Some(other) => {
            ensure_daemon()?;
            let result = dispatch(&session, other)?;
            println!("{}", serde_json::to_string_pretty(&result)?);
            Ok(())
        }
    }
}

fn dispatch(session: &str, command: Commands) -> Result<Value> {
    match command {
        Commands::Detach => call("detach", json!({"session": session})),
        Commands::List => call("list", json!({})),
        Commands::NewSession { name } => call("new-session", json!({"name": name})),
        Commands::Split {
            horizontal,
            vertical: _,
            command,
        } => {
            let dir = if horizontal { "horizontal" } else { "vertical" };
            call(
                "split",
                json!({"session": session, "dir": dir, "command": command}),
            )
        }
        Commands::Focus { pane, dir } => call(
            "focus",
            json!({"session": session, "pane": pane, "dir": dir}),
        ),
        Commands::Resize { delta } => call("resize", json!({"session": session, "delta": delta})),
        Commands::KillPane { pane } => call("kill-pane", json!({"session": session, "pane": pane})),
        Commands::SendKeys { keys, pane, submit } => call(
            "send-keys",
            json!({"session": session, "pane": pane, "keys": keys, "submit": submit}),
        ),
        Commands::Capture { pane, scrollback } => call(
            "capture",
            json!({"session": session, "pane": pane, "scrollback": scrollback}),
        ),
        Commands::Snapshot { name, export } => call(
            "snapshot",
            json!({"session": session, "name": name.unwrap_or_else(|| session.to_string()), "export": export}),
        ),
        Commands::Restore { name, into } => call("restore", json!({"name": name, "session": into})),
        Commands::Component { action } => match action {
            ComponentCmd::List => call("component", json!({"action": "list"})),
            ComponentCmd::Run { name, arg } => call(
                "component",
                json!({"session": session, "action": "run", "name": name, "arg": arg}),
            ),
            ComponentCmd::Connect { from, to } => call(
                "component",
                json!({"action": "connect", "from": from, "to": to}),
            ),
            ComponentCmd::Disconnect { from, to } => call(
                "component",
                json!({"action": "disconnect", "from": from, "to": to}),
            ),
        },
        Commands::Remote { action } => match action {
            RemoteCmd::Add {
                name,
                ssh,
                tcp,
                token_file,
            } => {
                let (kind, target) = if let Some(ssh) = ssh {
                    ("ssh", ssh)
                } else if let Some(tcp) = tcp {
                    ("tcp", tcp)
                } else {
                    return Err(anyhow!("pass --ssh user@host or --tcp host:port"));
                };
                call(
                    "remote",
                    json!({"action": "add", "name": name, "kind": kind, "target": target, "token_file": token_file}),
                )
            }
            RemoteCmd::List => call("remote", json!({"action": "list"})),
            RemoteCmd::Sessions => call("remote", json!({"action": "sessions"})),
            RemoteCmd::Forget { name } => call("remote", json!({"action": "forget", "name": name})),
        },
        Commands::Layout { action } => match action {
            LayoutCmd::Apply { path } => {
                if session == "main" {
                    call("layout-apply", json!({"path": path}))
                } else {
                    call("layout-apply", json!({"path": path, "session": session}))
                }
            }
        },
        Commands::Status => call("status", json!({"session": session})),
        Commands::Notify { message, level } => call(
            "notify",
            json!({"session": session, "message": message, "level": level}),
        ),
        Commands::Broadcast { keys, submit } => call(
            "broadcast",
            json!({"session": session, "keys": keys, "submit": submit}),
        ),
        Commands::Web { url } => call("web", json!({"session": session, "url": url})),
        Commands::OpenUrl { pane } => call("open-url", json!({"session": session, "pane": pane})),
        Commands::Cost {
            session_id,
            usd,
            input_tokens,
            output_tokens,
        } => call(
            "cost-report",
            json!({"session": session, "session_id": session_id, "usd": usd, "input_tokens": input_tokens, "output_tokens": output_tokens}),
        ),
        Commands::Rpc { request } => {
            let text = if let Some(request) = request {
                request
            } else {
                let mut buf = String::new();
                io::stdin().read_to_string(&mut buf)?;
                buf
            };
            let req: Value = serde_json::from_str(text.trim())?;
            let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");
            let params = req.get("params").cloned().unwrap_or(json!({}));
            call(method, params)
        }
        Commands::Shutdown => call("shutdown", json!({})),
        Commands::NewTab => call("new-tab", json!({"session": session})),
        Commands::CloseTab => call("close-tab", json!({"session": session})),
        Commands::Daemon { .. } | Commands::Start | Commands::Attach { .. } => unreachable!(),
    }
}
