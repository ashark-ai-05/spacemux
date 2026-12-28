use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Bounds {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Bounds {
    /// Clip logical CSS pixels to the parent window. None means nothing is visible.
    pub fn clip(self, window_width: f64, window_height: f64) -> Result<Option<Self>> {
        if [
            self.x,
            self.y,
            self.width,
            self.height,
            window_width,
            window_height,
        ]
        .iter()
        .any(|v| !v.is_finite())
            || self.width < 0.0
            || self.height < 0.0
        {
            bail!("invalid web pane bounds");
        }
        let left = self.x.max(0.0);
        let top = self.y.max(0.0);
        let right = (self.x + self.width).min(window_width);
        let bottom = (self.y + self.height).min(window_height);
        if right - left < 1.0 || bottom - top < 1.0 {
            return Ok(None);
        }
        Ok(Some(Self {
            x: left,
            y: top,
            width: right - left,
            height: bottom - top,
        }))
    }
}

fn internal_app_host(url: &url::Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    ["tauri.localhost", "ipc.localhost"]
        .iter()
        .any(|internal| host == *internal || host.ends_with(&format!(".{internal}")))
}

pub fn web_url(input: &str) -> Result<url::Url> {
    spacemux::platform::validate_web_url(input)?;
    let url = url::Url::parse(input)?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        bail!("only http:// and https:// URLs are allowed");
    }
    if internal_app_host(&url) {
        bail!("web panes cannot load the desktop app's internal origin");
    }
    Ok(url)
}

pub fn navigation_allowed(url: &url::Url) -> bool {
    matches!(url.scheme(), "http" | "https") && url.host_str().is_some() && !internal_app_host(url)
}

pub fn name(input: &str, what: &str) -> Result<String> {
    let s = input.trim();
    if s.is_empty() || s.chars().count() > 100 || s.chars().any(char::is_control) {
        bail!("{what} must contain 1 to 100 characters");
    }
    Ok(s.to_string())
}

pub fn snapshot_name(input: &str) -> Result<String> {
    let s = name(input, "snapshot name")?;
    if s.starts_with('.')
        || !s
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | ' '))
    {
        bail!("snapshot names may contain letters, numbers, spaces, dots, dashes and underscores");
    }
    Ok(s)
}

pub fn layout_mode(mode: &str) -> Result<&str> {
    match mode {
        "tile" | "scroll" => Ok(mode),
        _ => bail!("desktop layout must be tile or scroll"),
    }
}

pub fn with_session(session: &str, mut params: Value) -> Value {
    if let Some(obj) = params.as_object_mut() {
        obj.insert("session".into(), json!(session));
    }
    params
}

pub fn label(pane: u32) -> String {
    format!("web-{pane}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_http_and_https_are_allowed() {
        for good in [
            "http://localhost:3000",
            "https://github.com",
            "http://[::1]:8080/x",
        ] {
            assert!(web_url(good).is_ok(), "{good}");
        }
        for bad in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,<h1>x</h1>",
            "tauri://localhost/index.html",
            "about:blank",
            "blob:https://example.com/id",
            "http:example.com",
            "https://",
        ] {
            assert!(web_url(bad).is_err(), "{bad}");
        }
        assert!(!navigation_allowed(
            &url::Url::parse("file:///tmp/a").unwrap()
        ));
    }

    #[test]
    fn internal_desktop_hosts_are_blocked_in_web_panes() {
        for bad in [
            "http://tauri.localhost",
            "https://tauri.localhost/index.html",
            "http://ipc.localhost/send_pty_input",
            "https://ipc.localhost:443/",
            "http://TAURI.LOCALHOST:8080/",
            "https://ipc.localhost./",
            "http://user@tauri.localhost/",
            "http://sub.tauri.localhost/",
        ] {
            assert!(web_url(bad).is_err(), "{bad}");
            assert!(!navigation_allowed(&url::Url::parse(bad).unwrap()), "{bad}");
        }
        for good in [
            "http://localhost:3000/",
            "http://127.0.0.1:3000/",
            "https://example.com/tauri.localhost",
            "https://tauri.localhost.example.com/",
            "https://notipc.localhost/",
        ] {
            assert!(web_url(good).is_ok(), "{good}");
            assert!(
                navigation_allowed(&url::Url::parse(good).unwrap()),
                "{good}"
            );
        }
    }

    #[test]
    fn clips_bounds_to_window() {
        let b = Bounds {
            x: -20.0,
            y: 10.0,
            width: 200.0,
            height: 100.0,
        };
        assert_eq!(
            b.clip(100.0, 80.0).unwrap(),
            Some(Bounds {
                x: 0.0,
                y: 10.0,
                width: 100.0,
                height: 70.0
            })
        );
        let off = Bounds { x: 200.0, ..b };
        assert_eq!(off.clip(100.0, 80.0).unwrap(), None);
        assert!(Bounds { x: f64::NAN, ..b }.clip(100.0, 80.0).is_err());
        assert!(Bounds { width: -1.0, ..b }.clip(100.0, 80.0).is_err());
    }

    #[test]
    fn validates_names_and_layouts() {
        assert!(snapshot_name("../escape").is_err());
        assert!(snapshot_name("C:\\escape").is_err());
        assert!(snapshot_name("").is_err());
        assert_eq!(snapshot_name(" morning-1 ").unwrap(), "morning-1");
        assert!(layout_mode("tile").is_ok());
        assert!(layout_mode("scroll").is_ok());
        assert!(layout_mode("canvas").is_err());
    }
}
