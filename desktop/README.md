# spacemux desktop

A Tauri 2 desktop client for the spacemux daemon. It shows real terminal panes with xterm.js and live web pages in native child webviews (WKWebView on macOS, WebView2 on Windows, WebKitGTK on Linux).

The desktop app starts the daemon automatically if it is not running. Closing the window or choosing **Detach** leaves the daemon, shells and agents running. Reopen the app, or run `spacemux attach`, to return to the same session.

## Requirements

- Rust stable (edition 2024)
- Node.js 22.18 or newer (Node 24 recommended) and npm

### Linux (Debian/Ubuntu)

~~~sh
sudo apt-get install libwebkit2gtk-4.1-dev build-essential libxdo-dev libssl-dev libayatana-appindicator3-dev librsvg2-dev pkg-config
~~~

### macOS

Install the Xcode Command Line Tools with `xcode-select --install`. WKWebView is included with macOS.

### Windows

Install the Visual Studio C++ Build Tools with the Windows SDK. Windows 10 and 11 normally include Microsoft Edge WebView2; install the WebView2 Runtime if it is missing.

## Run

From the repository root, on any of the three systems:

~~~sh
cd desktop/ui
npm ci
npm run build
cd ../src-tauri
cargo run --features tauri/custom-protocol
~~~

For development with live frontend reloading, run this from `desktop/ui`:

~~~sh
npm run tauri -- --help
npm run tauri dev
~~~

The Tauri CLI looks for `src-tauri` in the current directory by default. If it does not find it, use the `cargo run` command above, or start Vite and run:

~~~sh
# terminal 1, in desktop/ui
npm run dev

# terminal 2, in desktop/src-tauri
cargo run
~~~

Without `tauri/custom-protocol`, a debug build loads the Vite development server at `http://localhost:1420`.

The desktop executable can host the daemon itself. Set `SPACEMUX_BIN` to the path of a `spacemux` executable to start that executable instead. The desktop app always connects to an already running daemon first.

## Use

- **Tile** divides the workspace according to the daemon's split tree. **Scroll** places panes in a horizontally scrolling strip.
- **+ Shell** and **+ Web Pane** add panes. Only `http://` and `https://` pages are allowed.
- When a terminal prints a URL or starts listening on a port, a button appears below it. Clicking it opens that page over the same shell.
- Press **Alt+W** or **Show shell** to flip between a web page and the shell underneath it.
- **Snapshot** saves the layout, terminal scrollback and web URLs, and restores a snapshot into a new session.
- Press **F1** for all keyboard shortcuts.

## Tests

~~~sh
cd desktop/ui
npm ci
npm test
npm run build

cd ../src-tauri
cargo test
~~~

The root crate is independent of the desktop crate, so `cargo test --all` at the repository root does not require GTK or WebKit.

## Limits

- Native webviews cannot embed arbitrary third-party desktop applications.
- The infinite canvas, component panels and webview hibernation are later phases.
- Windows and macOS builds need to be verified on those operating systems.
