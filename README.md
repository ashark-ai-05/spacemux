# spacemux

A persistent terminal workspace: real shell panes, tiled layouts, detach and reattach, components, snapshots, and a newline-delimited JSON control protocol.

spacemux is an original clean-room implementation. It was designed from the public Ratspace documentation and the public First Look video, without cloning, installing, or running Ratspace.

It runs inside an existing terminal and does not need a Wayland compositor, and it also has a [desktop app](desktop/README.md). spacemux is Linux-tested. macOS and Windows are CI build and test targets, but neither has been tested on physical hardware.

## Why it goes further

| Capability | Ratspace | spacemux |
| --- | --- | --- |
| Host | Linux Wayland desktop, or a headless Linux session | Any terminal on Linux (tested), macOS or Windows (CI targets), plus the desktop app |
| Persistence | Detach keeps the session; closing the window stops it unless configured | A background daemon owns every PTY, so detaching the client never kills programs |
| Graphical apps | Native Wayland windows tiled beside shells | Desktop app: live native web panes with one-key flip to a shell. Terminal client: text preview of a URL, live URL and port detection, one command to open the system browser |
| Remotes | SSH and P2P import of remote panes | Named SSH or token-protected TCP remotes, listed together with local sessions |
| Components | Built-in Ratatui components with ports | Built-in components plus a JSON-lines protocol for external widgets |
| Agents | Status reports, resume prompts, cost component | Automatic pane badges: active, waiting, idle, error, exited, plus notify and broadcast |
| Layouts | Saved sessions and snapshots | Declarative TOML/JSON layouts, snapshots that include scrollback, restore into a new session |
| Control | CLI and socket protocol | Newline-delimited JSON protocol over a Unix socket or authenticated Windows loopback connection, plus a scriptable CLI |

## Architecture

~~~
  spacemux attach          spacemux split / snapshot / rpc
         |                              |
         v                              v
   ratatui TUI client  ---- Unix socket JSON  ----  daemon
                                                         |
                         +-------------------------------+------------------+
                         |                               |                  |
                    session/tab                     layout tree         snapshots
                         |                               |              (JSON + scrollback)
                    pane: PTY shell              component pane        web preview pane
                         |                               |
                    vt100 screen                   JSON-lines widget
~~~

The daemon keeps sessions after every client disconnects. Each shell is a real pseudo-terminal. The client polls frames and sends keys, so more than one client can watch the same session.

## Build

~~~sh
cargo build --release
./target/release/spacemux start
./target/release/spacemux attach work
~~~

Install locally with `cargo install --path .`.

## Desktop app

The desktop app runs on Linux, macOS and Windows. See [desktop/README.md](desktop/README.md) for system dependencies.

~~~sh
cd desktop/ui
npm ci
npm run build
cd ../src-tauri
cargo run --features tauri/custom-protocol
~~~

## Use

~~~sh
spacemux start
spacemux new-session work
spacemux -s work split --vertical
spacemux -s work split --horizontal
spacemux -s work send-keys --submit 'echo hello'
spacemux -s work capture --scrollback
spacemux -s work snapshot demo
spacemux -s work detach
spacemux attach work
spacemux restore demo --into work-copy
spacemux -s work component run explorer
spacemux -s work web http://127.0.0.1:8080
spacemux layout apply examples/layouts/dev.toml
spacemux status -s work
spacemux remote add lab --ssh user@server
spacemux remote sessions
spacemux rpc '{"method":"ping","params":{}}'
~~~

### Keys

Prefix is Ctrl-b.

| Key | Action |
| --- | --- |
| % or v | Split side by side |
| " or s | Split stacked |
| o / arrows | Focus next or previous pane |
| x | Close pane |
| z | Zoom focused pane |
| c | New tab |
| n / p | Next or previous tab |
| d | Detach |
| Space | Canvas layout |
| t | Tile layout |
| w | Scrolling columns |
| f | Toggle floating |
| m | Swap with next pane |
| = / - | Resize split |
| [ | Scrollback mode (j/k, q to leave) |
| e / g / a | Explorer, git, agents components |
| u | Open a detected URL |
| : | Command palette |
| ? | Help |

### Component protocol

An external component reads one JSON line on stdin and writes render lines on stdout:

~~~json
{"type":"hello","cols":80,"rows":24}
{"type":"render","lines":["hello from a widget"]}
~~~

~~~sh
spacemux component run external --arg 'python3 examples/components/clock.py'
~~~

### Snapshots

A snapshot is JSON with the layout tree, pane kinds, working directories, and scrollback. Restore starts fresh shells in the saved directories and keeps the saved scrollback visible. Running programs are not resurrected after the daemon itself exits; while the daemon is alive, detach and reattach keep them running.

## Control protocol

The daemon accepts one JSON object per line over its Unix socket:

~~~json
{"id":1,"method":"ping","params":{}}
~~~

Replies are `{"id":1,"ok":true,"result":...}` or `{"id":1,"ok":false,"error":"..."}`. This is a custom newline-delimited JSON protocol, not JSON-RPC 2.0.

## Remote access and security

On Linux and macOS, local clients connect through a private Unix socket. On Windows, the daemon listens only on `127.0.0.1` and writes its port and a random 256-bit token to `%LOCALAPPDATA%\spacemux\daemon.json`. That directory and file are restricted to the current user. Set `SPACEMUX_LOCAL_PORT` to choose a fixed Windows local port; the default is an ephemeral port. `SPACEMUX_SOCKET` overrides the local endpoint path on every system.

On Windows, interactive shells use PowerShell 7 (`pwsh.exe`), then Windows PowerShell, then `%COMSPEC%`, then `cmd.exe`.

TCP control is disabled unless the daemon is started with `--listen`. Prefer SSH remotes (`spacemux remote add lab --ssh user@server`) or SSH port forwarding, because TCP sends the token and all commands without encryption.

~~~sh
# On the remote machine: create a private token and listen only on loopback.
umask 077
mkdir -p ~/.config/spacemux
openssl rand -hex 32 > ~/.config/spacemux/token
spacemux daemon --listen --token-file ~/.config/spacemux/token

# On the local machine: forward a local port through SSH.
ssh -N -L 7878:127.0.0.1:7878 user@server

# In another local terminal, register the forwarded endpoint.
# Copy the token file to the local machine securely first.
spacemux remote add lab --tcp 127.0.0.1:7878 --token-file ~/.config/spacemux/token
~~~

- `--listen` without an address listens on `127.0.0.1:7878`. A bare port, such as `--listen 9000`, also binds to `127.0.0.1`.
- Binding to any non-loopback address requires `--allow-non-loopback`.
- Tokens must be at least 32 characters. The daemon refuses to start with an empty or shorter token.
- TCP authentication lines are limited to 4 KiB and request lines to 1 MiB. Clients must authenticate within 10 seconds, and authenticated connections close after 60 seconds without a complete request. Five failed authentication attempts from one IP address block that address for 30 seconds. The daemon accepts at most 64 concurrent TCP connections.
- The Unix socket has mode 0600. Its directory, including `/tmp/spacemux-<uid>`, is set to 0700. The daemon and clients refuse a socket directory that is a symlink or belongs to another user. Use a dedicated directory for `SPACEMUX_SOCKET`, because the daemon changes that directory's permissions to 0700.

**Warning:** only apply layout files, restore snapshots, and run `runner` or `external` components that you trust. Layouts and these components can execute arbitrary shell commands with `sh -lc`. Anyone who can access the daemon's Unix socket or authenticate to its TCP listener has the same control.

## Limits

- The terminal client represents web apps as text previews, detected URLs and ports, and can open the system browser. The desktop app displays live web pages in native webviews. Neither embeds arbitrary native GUI applications.
- Remote federation queries saved hosts. It does not implement Ratspace peer-to-peer pairing.
- TCP remotes require a token file. On Linux and macOS, the daemon does not listen on TCP unless started with `--listen` and `--token-file`. On Windows, only the authenticated loopback listener for local clients is enabled by default.

## Tests

~~~sh
cargo test --all
cargo clippy --all-targets -- -D warnings

# Reproducible headless smoke test (requires Python 3)
cargo build
sh scripts/smoke.sh
~~~
