//! Authenticated, bounded TCP transport for the daemon.

use crate::daemon::{Daemon, dispatch_line};
use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use std::cell::Cell;
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const DEFAULT_LISTEN: &str = "127.0.0.1:7878";
pub const MIN_TOKEN_LEN: usize = 32;

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub auth_line: usize,
    pub request_line: usize,
    pub auth_timeout: Duration,
    pub idle_timeout: Duration,
    pub max_failures: u32,
    pub lockout: Duration,
    pub max_connections: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            auth_line: 4 * 1024,
            request_line: 1024 * 1024,
            auth_timeout: Duration::from_secs(10),
            idle_timeout: Duration::from_secs(60),
            max_failures: 5,
            lockout: Duration::from_secs(30),
            max_connections: 64,
        }
    }
}

pub fn validate_token(token: &str) -> Result<()> {
    if token.trim().is_empty() || token.trim().chars().count() < MIN_TOKEN_LEN {
        bail!("TCP token must contain at least {MIN_TOKEN_LEN} characters");
    }
    if token.trim() != token {
        bail!("TCP token must not have leading or trailing whitespace");
    }
    Ok(())
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff: usize = a.len() ^ b.len();
    let len = a.len().max(b.len());
    for i in 0..len {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        let p = &mut diff as *mut usize;
        // SAFETY: p points to a valid, aligned, initialized local variable.
        // Volatile access prevents the compiler from turning this into an early exit.
        unsafe {
            let current = std::ptr::read_volatile(p);
            std::ptr::write_volatile(p, current | usize::from(x ^ y));
        }
    }
    std::hint::black_box(diff) == 0
}

pub fn authenticate(candidate: &str, expected: &str) -> bool {
    validate_token(expected).is_ok()
        && validate_token(candidate).is_ok()
        && constant_time_eq(candidate.as_bytes(), expected.as_bytes())
}

pub fn resolve_listen(addr: Option<&str>, allow_non_loopback: bool) -> Result<Vec<SocketAddr>> {
    let addr = addr.unwrap_or(DEFAULT_LISTEN);
    let normalized = if !addr.is_empty() && addr.bytes().all(|b| b.is_ascii_digit()) {
        let port: u16 = addr
            .parse()
            .with_context(|| format!("invalid TCP port {addr}"))?;
        format!("127.0.0.1:{port}")
    } else if let Some(port) = addr.strip_prefix(':') {
        let port: u16 = port
            .parse()
            .with_context(|| format!("invalid TCP port {addr}"))?;
        format!("127.0.0.1:{port}")
    } else {
        addr.to_string()
    };
    let addrs: Vec<SocketAddr> = normalized
        .to_socket_addrs()
        .with_context(|| format!("invalid TCP listen address {addr}"))?
        .collect();
    if addrs.is_empty() {
        bail!("TCP listen address {addr} resolved to no addresses");
    }
    for a in &addrs {
        if !a.ip().is_loopback() && !allow_non_loopback {
            bail!(
                "refusing to listen on non-loopback address {a}; TCP traffic is not encrypted. Use an SSH tunnel, or pass --allow-non-loopback to expose this listener"
            );
        }
    }
    Ok(addrs)
}

pub struct TcpConfig {
    listener: TcpListener,
    token: String,
}

pub fn prepare(
    addr: Option<&str>,
    token_file: Option<&str>,
    allow_non_loopback: bool,
) -> Result<Option<TcpConfig>> {
    if addr.is_none() {
        if allow_non_loopback {
            bail!("--allow-non-loopback requires --listen");
        }
        return Ok(None);
    }
    let token_file = token_file.ok_or_else(|| anyhow!("--listen requires --token-file"))?;
    let token = std::fs::read_to_string(token_file)
        .with_context(|| format!("cannot read token file {token_file}"))?
        .trim()
        .to_string();
    validate_token(&token)?;
    let addrs = resolve_listen(addr, allow_non_loopback)?;
    let listener = TcpListener::bind(addrs.as_slice())?;
    if !listener.local_addr()?.ip().is_loopback() {
        eprintln!(
            "warning: listening on {}; TCP sends the token and all commands without encryption. Prefer an SSH tunnel.",
            listener.local_addr()?
        );
    }
    Ok(Some(TcpConfig { listener, token }))
}

#[derive(Debug)]
struct Failure {
    count: u32,
    since: Instant,
    locked_until: Option<Instant>,
}

pub struct TcpState {
    token: String,
    limits: Limits,
    failures: Mutex<HashMap<IpAddr, Failure>>,
    connections: Mutex<usize>,
}

impl TcpState {
    fn new(token: String, limits: Limits) -> Self {
        Self {
            token,
            limits,
            failures: Mutex::new(HashMap::new()),
            connections: Mutex::new(0),
        }
    }

    fn locked(&self, ip: IpAddr) -> bool {
        let mut failures = self.failures.lock().unwrap_or_else(|e| e.into_inner());
        Self::prune(&mut failures, self.limits.lockout);
        failures
            .get(&ip)
            .and_then(|f| f.locked_until)
            .is_some_and(|until| until > Instant::now())
    }

    fn prune(failures: &mut HashMap<IpAddr, Failure>, window: Duration) {
        let now = Instant::now();
        failures.retain(|_, f| match f.locked_until {
            Some(until) => until > now,
            None => now.duration_since(f.since) < window,
        });
    }

    // Check lockout, verify, and record the result atomically so parallel
    // connections cannot exceed the failed-attempt limit.
    fn check_auth(&self, ip: IpAddr, candidate: Option<&str>) -> AuthResult {
        let mut failures = self.failures.lock().unwrap_or_else(|e| e.into_inner());
        Self::prune(&mut failures, self.limits.lockout);
        if failures
            .get(&ip)
            .and_then(|f| f.locked_until)
            .is_some_and(|until| until > Instant::now())
        {
            return AuthResult::Locked;
        }
        if candidate.is_some_and(|c| authenticate(c, &self.token)) {
            return AuthResult::Ok;
        }
        let now = Instant::now();
        let f = failures.entry(ip).or_insert(Failure {
            count: 0,
            since: now,
            locked_until: None,
        });
        f.count += 1;
        if f.count >= self.limits.max_failures {
            f.locked_until = Some(now + self.limits.lockout);
        }
        AuthResult::Denied
    }
}

#[derive(Debug, PartialEq, Eq)]
enum AuthResult {
    Ok,
    Denied,
    Locked,
}

struct ConnectionGuard(Arc<TcpState>);

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        let mut n = self.0.connections.lock().unwrap_or_else(|e| e.into_inner());
        *n = n.saturating_sub(1);
    }
}

/// Configuration for the local Windows IPC listener. Only 127.0.0.1 is accepted.
pub fn local_config(listener: TcpListener, token: String) -> Result<TcpConfig> {
    validate_token(&token)?;
    match listener.local_addr()? {
        SocketAddr::V4(a) if *a.ip() == std::net::Ipv4Addr::LOCALHOST => {}
        _ => bail!("local IPC must listen on 127.0.0.1"),
    }
    Ok(TcpConfig { listener, token })
}

pub fn start(config: TcpConfig, daemon: Arc<Mutex<Daemon>>) -> Result<()> {
    validate_token(&config.token)?;
    let state = Arc::new(TcpState::new(config.token, Limits::default()));
    std::thread::spawn(move || {
        for stream in config.listener.incoming().flatten() {
            {
                let mut n = state.connections.lock().unwrap_or_else(|e| e.into_inner());
                if *n >= state.limits.max_connections {
                    let _ = stream.shutdown(Shutdown::Both);
                    continue;
                }
                *n += 1;
            }
            let guard = ConnectionGuard(Arc::clone(&state));
            let daemon = Arc::clone(&daemon);
            let state = Arc::clone(&state);
            std::thread::spawn(move || {
                let _guard = guard;
                let _ = handle(stream, &daemon, &state);
            });
        }
    });
    Ok(())
}

struct TimedReader {
    stream: TcpStream,
    deadline: Rc<Cell<Instant>>,
}

impl Read for TimedReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let now = Instant::now();
            let deadline = self.deadline.get();
            if now >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "TCP request timed out",
                ));
            }
            if let Err(e) = self.stream.set_read_timeout(Some(deadline - now)) {
                // macOS may reject socket options after the peer disconnects.
                // Try a nonblocking read only if the platform reports that case.
                if e.raw_os_error() != Some(22) {
                    return Err(e);
                }
                self.stream.set_nonblocking(true)?;
                let result = self.stream.read(buf);
                let _ = self.stream.set_nonblocking(false);
                return result;
            }
            match self.stream.read(buf) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                other => return other,
            }
        }
    }
}

#[derive(Debug)]
enum LineError {
    TooLong,
    InvalidUtf8,
    Io(io::Error),
}

fn read_bounded<R: BufRead>(
    reader: &mut R,
    limit: usize,
) -> std::result::Result<Option<String>, LineError> {
    let mut out = Vec::new();
    loop {
        let buf = reader.fill_buf().map_err(LineError::Io)?;
        if buf.is_empty() {
            if out.is_empty() {
                return Ok(None);
            }
            break;
        }
        if let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            if out.len() + pos > limit {
                return Err(LineError::TooLong);
            }
            out.extend_from_slice(&buf[..pos]);
            reader.consume(pos + 1);
            break;
        }
        let n = buf.len();
        if out.len() + n > limit {
            return Err(LineError::TooLong);
        }
        out.extend_from_slice(buf);
        reader.consume(n);
    }
    String::from_utf8(out)
        .map(Some)
        .map_err(|_| LineError::InvalidUtf8)
}

fn reject(writer: &mut TcpStream, error: &str) -> Result<()> {
    let _ = writeln!(writer, "{}", json!({"ok": false, "error": error}));
    let _ = writer.shutdown(Shutdown::Write);
    // Drain a bounded amount of unread input so closing does not reset the
    // connection before the client reads the error.
    let deadline = Instant::now() + Duration::from_millis(100);
    let mut buf = [0u8; 8192];
    let mut drained = 0;
    while drained < 64 * 1024 {
        let now = Instant::now();
        if now >= deadline || writer.set_read_timeout(Some(deadline - now)).is_err() {
            break;
        }
        match writer.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => drained += n,
        }
    }
    let _ = writer.shutdown(Shutdown::Both);
    Ok(())
}

fn handle(stream: TcpStream, daemon: &Arc<Mutex<Daemon>>, state: &TcpState) -> Result<()> {
    let limits = state.limits;
    let peer = stream.peer_addr()?.ip();
    let ip = match peer {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(peer),
        v4 => v4,
    };
    let mut writer = stream.try_clone()?;
    writer.set_write_timeout(Some(limits.idle_timeout))?;
    if state.locked(ip) {
        return reject(
            &mut writer,
            "too many failed authentication attempts; try again later",
        );
    }
    let deadline = Rc::new(Cell::new(Instant::now() + limits.auth_timeout));
    let mut reader = BufReader::new(TimedReader {
        stream,
        deadline: Rc::clone(&deadline),
    });
    let first = read_bounded(&mut reader, limits.auth_line);
    let candidate = match &first {
        Ok(Some(line)) => serde_json::from_str::<Value>(line)
            .ok()
            .and_then(|v| v.get("token").and_then(|t| t.as_str()).map(str::to_string)),
        Ok(None) => return Ok(()),
        Err(LineError::Io(_)) => return Ok(()),
        Err(_) => None,
    };
    match state.check_auth(ip, candidate.as_deref()) {
        AuthResult::Ok => {}
        AuthResult::Locked => {
            return reject(
                &mut writer,
                "too many failed authentication attempts; try again later",
            );
        }
        AuthResult::Denied => {
            let error = if matches!(first, Err(LineError::TooLong)) {
                "request line too long"
            } else {
                "unauthorized"
            };
            return reject(&mut writer, error);
        }
    }
    loop {
        deadline.set(Instant::now() + limits.idle_timeout);
        match read_bounded(&mut reader, limits.request_line) {
            Ok(Some(line)) => {
                if line.trim().is_empty() {
                    continue;
                }
                let (reply, shutdown) = dispatch_line(&line, daemon);
                writeln!(writer, "{reply}")?;
                if shutdown {
                    crate::ipc::cleanup_on_shutdown();
                    std::process::exit(0);
                }
            }
            Ok(None) => return Ok(()),
            Err(LineError::TooLong) => return reject(&mut writer, "request line too long"),
            Err(LineError::InvalidUtf8) => return reject(&mut writer, "invalid utf-8"),
            Err(LineError::Io(e)) => {
                if matches!(
                    e.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                ) {
                    let _ = writeln!(
                        writer,
                        "{}",
                        json!({"ok": false, "error": "connection timed out"})
                    );
                }
                return Ok(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "unit-test-token-0123456789abcdef0123456789";

    #[test]
    fn rejects_empty_and_short_tokens() {
        for token in ["", " ", "short", &"a".repeat(MIN_TOKEN_LEN - 1)] {
            assert!(validate_token(token).is_err(), "{token:?}");
            assert!(!authenticate(token, token));
            assert!(!authenticate(token, TOKEN));
        }
        assert!(validate_token(&"a".repeat(MIN_TOKEN_LEN)).is_ok());
        assert!(validate_token(TOKEN).is_ok());
    }

    #[test]
    fn compares_tokens_in_constant_time() {
        assert!(constant_time_eq(TOKEN.as_bytes(), TOKEN.as_bytes()));
        assert!(!constant_time_eq(b"", TOKEN.as_bytes()));
        assert!(!constant_time_eq(TOKEN.as_bytes(), b""));
        assert!(!constant_time_eq(b"abcd", b"abc"));
        assert!(!constant_time_eq(b"abcd", b"abce"));
        assert!(!constant_time_eq(b"xbcd", b"abcd"));
        assert!(authenticate(TOKEN, TOKEN));
        assert!(!authenticate(
            "wrong-test-token-0123456789abcdef0123456789",
            TOKEN
        ));
    }

    #[test]
    fn defaults_to_loopback_and_requires_opt_in_elsewhere() {
        assert_eq!(
            resolve_listen(None, false).unwrap(),
            vec!["127.0.0.1:7878".parse::<SocketAddr>().unwrap()]
        );
        for addr in ["9000", ":9000", "127.0.0.1:9000"] {
            assert_eq!(
                resolve_listen(Some(addr), false).unwrap(),
                vec!["127.0.0.1:9000".parse::<SocketAddr>().unwrap()]
            );
        }
        assert!(
            resolve_listen(Some("[::1]:9000"), false).unwrap()[0]
                .ip()
                .is_loopback()
        );
        for addr in ["0.0.0.0:9000", "[::]:9000", "192.0.2.1:9000"] {
            assert!(resolve_listen(Some(addr), false).is_err(), "{addr}");
            assert!(resolve_listen(Some(addr), true).is_ok(), "{addr}");
        }
        assert!(resolve_listen(Some("99999"), false).is_err());
        assert!(resolve_listen(Some(""), false).is_err());
    }

    #[test]
    fn bounds_line_lengths() {
        let mut r = BufReader::with_capacity(3, &b"12345\n123456\n"[..]);
        assert_eq!(read_bounded(&mut r, 5).unwrap().as_deref(), Some("12345"));
        assert!(matches!(read_bounded(&mut r, 5), Err(LineError::TooLong)));

        let mut r = BufReader::new(&b"abcdef"[..]);
        assert!(matches!(read_bounded(&mut r, 5), Err(LineError::TooLong)));
        let mut r = BufReader::new(&b""[..]);
        assert!(read_bounded(&mut r, 5).unwrap().is_none());
        let mut r = BufReader::new(&b"\xff\n"[..]);
        assert!(matches!(
            read_bounded(&mut r, 5),
            Err(LineError::InvalidUtf8)
        ));
    }

    #[test]
    fn locks_out_repeated_failures_and_expires() {
        let limits = Limits {
            max_failures: 3,
            lockout: Duration::from_millis(150),
            ..Limits::default()
        };
        let state = TcpState::new(TOKEN.into(), limits);
        let ip: IpAddr = "127.0.0.1".parse().unwrap();
        let other: IpAddr = "127.0.0.2".parse().unwrap();
        assert_eq!(state.check_auth(ip, Some(TOKEN)), AuthResult::Ok);
        for _ in 0..3 {
            assert_eq!(state.check_auth(ip, Some("bad")), AuthResult::Denied);
        }
        assert!(state.locked(ip));
        assert_eq!(state.check_auth(ip, Some(TOKEN)), AuthResult::Locked);
        assert_eq!(state.check_auth(other, Some(TOKEN)), AuthResult::Ok);
        std::thread::sleep(Duration::from_millis(200));
        assert!(!state.locked(ip));
        assert_eq!(state.check_auth(ip, Some(TOKEN)), AuthResult::Ok);
    }

    fn test_daemon(dir: &std::path::Path) -> Arc<Mutex<Daemon>> {
        Arc::new(Mutex::new(Daemon {
            sessions: HashMap::new(),
            panes: HashMap::new(),
            next_pane: 1,
            notifications: Vec::new(),
            costs: Vec::new(),
            remotes: Vec::new(),
            connections: Vec::new(),
            home: dir.to_path_buf(),
            web_pairs: HashMap::new(),
            cols: 120,
            rows: 36,
        }))
    }

    fn spawn_connection(
        daemon: Arc<Mutex<Daemon>>,
        state: Arc<TcpState>,
    ) -> (TcpStream, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server, _) = listener.accept().unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let handle = std::thread::spawn(move || {
            let _ = handle(server, &daemon, &state);
        });
        (client, handle)
    }

    #[test]
    fn closes_idle_and_slow_tcp_connections() {
        let dir = tempfile::tempdir().unwrap();
        let daemon = test_daemon(dir.path());
        let state = Arc::new(TcpState::new(
            TOKEN.into(),
            Limits {
                auth_timeout: Duration::from_millis(200),
                idle_timeout: Duration::from_millis(250),
                ..Limits::default()
            },
        ));

        // No authentication message.
        let (client, h) = spawn_connection(Arc::clone(&daemon), Arc::clone(&state));
        let mut line = String::new();
        BufReader::new(client).read_line(&mut line).unwrap();
        h.join().unwrap();

        // Authenticated, then idle.
        let (mut client, h) = spawn_connection(Arc::clone(&daemon), Arc::clone(&state));
        writeln!(client, "{}", json!({"token": TOKEN})).unwrap();
        writeln!(client, "{}", json!({"id": 1, "method": "ping"})).unwrap();
        let mut reader = BufReader::new(client.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["ok"], true);
        line.clear();
        reader.read_line(&mut line).unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["error"], "connection timed out");
        h.join().unwrap();

        // Sending one byte at a time must not extend the overall deadline.
        let (mut client, h) = spawn_connection(daemon, state);
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(3) && !h.is_finished() {
            if client.write_all(b" ").is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        assert!(h.is_finished() || start.elapsed() < Duration::from_secs(3));
        let _ = client.shutdown(Shutdown::Both);
        h.join().unwrap();
        assert!(start.elapsed() < Duration::from_secs(3));
    }
}
