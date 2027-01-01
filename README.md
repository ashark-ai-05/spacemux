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

## Install

### One command (CLI)

macOS and Linux:

~~~sh
curl -fsSL https://raw.githubusercontent.com/ashark-ai-05/spacemux/main/scripts/install.sh | sh
~~~

Windows (PowerShell):

~~~powershell
irm https://raw.githubusercontent.com/ashark-ai-05/spacemux/main/scripts/install.ps1 | iex
~~~

Both scripts download the CLI archive for your OS and CPU from the latest
GitHub Release, check its SHA256 against the release's `SHA256SUMS` file, and
stop without installing anything if the check fails. They never use `sudo` or
admin rights.

- macOS and Linux install to `~/.local/bin`. Pick another directory with
  `--dir DIR` or `SPACEMUX_INSTALL_DIR`.
- Windows installs to `%LOCALAPPDATA%\Programs\spacemux\bin` and adds that
  folder to your user PATH. Pick another directory with `-InstallDir DIR`.
- Pin a release with `--version v0.1.0` (PowerShell: `-Version v0.1.0`).
- Add `--desktop` (`-Desktop` on Windows) to also install the desktop app for
  your user: the `.dmg` is copied to `~/Applications` on macOS, the
  `.AppImage` goes next to the CLI on Linux, and the NSIS installer runs
  silently per user on Windows.

To pass options to the shell script, download it first:

~~~sh
curl -fsSL https://raw.githubusercontent.com/ashark-ai-05/spacemux/main/scripts/install.sh -o install.sh
sh install.sh --desktop --dir "$HOME/bin"
~~~

Prebuilt CLI archives: Linux x86_64, macOS Apple Silicon (aarch64), macOS Intel
(x86_64), Windows x86_64. On other platforms, build from source.

These commands need a published GitHub Release. Until the first release is
published, use `cargo install` below or build from source.

### With cargo

~~~sh
cargo install --git https://github.com/ashark-ai-05/spacemux spacemux
~~~

To install a specific release tag, add `--tag v0.1.0` (or another tag). From a
local checkout, `cargo install --path .` does the same.

### Desktop app downloads

Each release has desktop installers:

| OS | Files |
| --- | --- |
| macOS (Apple Silicon and Intel) | `.dmg` |
| Windows | `.msi`, NSIS setup `.exe` |
| Linux | `.AppImage`, `.deb` |

Check a download against `SHA256SUMS` from the same release:

~~~sh
sha256sum -c --ignore-missing SHA256SUMS      # Linux
shasum -a 256 -c --ignore-missing SHA256SUMS  # macOS
~~~

~~~powershell
Get-FileHash .\spacemux-desktop-0.1.0-windows-x86_64.msi   # compare with SHA256SUMS
~~~

### Unsigned builds

Release builds are not code signed or notarized yet, so the operating system
warns the first time you open a downloaded desktop app.

- **macOS (Gatekeeper):** opening the app shows "cannot be opened because the
  developer cannot be verified" or "Apple could not verify...". Open
  **System Settings > Privacy & Security**, scroll down, and click
  **Open Anyway** next to the spacemux message, then confirm. Or remove the
  download quarantine flag:
  `xattr -dr com.apple.quarantine /Applications/spacemux.app`.
  If macOS says the app "is damaged", the same `xattr` command fixes it.
- **Windows (SmartScreen):** "Windows protected your PC" appears. Click
  **More info**, then **Run anyway**.
- **Linux:** mark the AppImage executable with `chmod +x` before running it.
  It needs FUSE 2 (`libfuse2` on Debian/Ubuntu); or run it with
  `--appimage-extract-and-run`. The `.deb` installs with
  `sudo apt install ./spacemux-desktop-<version>-linux-x86_64.deb`.

The CLI binaries are plain executables and do not trigger these prompts, except
that macOS may quarantine files downloaded by a browser. The install scripts use
`curl`/`Invoke-WebRequest`, which do not set the quarantine flag.

### Code signing (optional, not configured)

The release workflow signs only when signing secrets exist in the repository;
without them it builds unsigned and still succeeds.

- macOS: `APPLE_CERTIFICATE` (base64 .p12), `APPLE_CERTIFICATE_PASSWORD`,
  `APPLE_SIGNING_IDENTITY`, and for notarization `APPLE_ID`,
  `APPLE_PASSWORD`, `APPLE_TEAM_ID`.
- Windows: `WINDOWS_CERTIFICATE` (base64 .pfx) and
  `WINDOWS_CERTIFICATE_PASSWORD`.

### Release process

`.github/workflows/release.yml` builds all installers and CLI archives when a
`v*` tag is pushed, and creates a **draft** GitHub Release with the files
attached. It never publishes the draft; publishing is a manual step for the
repository owner. Running the workflow manually (`workflow_dispatch`) builds
the same files and uploads them as workflow artifacts only. The tag must match
the version in `Cargo.toml` (for example `v0.1.0`).

Homebrew, Scoop and Winget manifests are prepared under [`packaging/`](packaging/README.md)
but are not submitted to any package manager.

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
