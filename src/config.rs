//! Declarative workspace layouts in TOML or JSON.

use crate::layout::{Dir, Node, PaneId};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LayoutFile {
    pub name: String,
    #[serde(default)]
    pub tabs: Vec<TabSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TabSpec {
    #[serde(default = "default_tab")]
    pub name: String,
    pub root: PaneSpec,
}

fn default_tab() -> String {
    "main".into()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum PaneSpec {
    Shell {
        #[serde(default)]
        cwd: Option<String>,
        #[serde(default)]
        command: Option<String>,
        #[serde(default)]
        label: Option<String>,
    },
    Component {
        component: String,
        #[serde(default)]
        arg: Option<String>,
    },
    Web {
        url: String,
    },
    Split {
        dir: Dir,
        #[serde(default = "half")]
        ratio: f32,
        first: Box<PaneSpec>,
        second: Box<PaneSpec>,
    },
}

fn half() -> f32 {
    0.5
}

pub fn parse_layout(text: &str) -> Result<LayoutFile> {
    let trimmed = text.trim_start();
    let layout: LayoutFile = if trimmed.starts_with('{') {
        serde_json::from_str(trimmed).context("invalid JSON layout")?
    } else {
        toml::from_str(trimmed).context("invalid TOML layout")?
    };
    if layout.tabs.is_empty() {
        bail!("layout must contain at least one tab");
    }
    Ok(layout)
}

/// Assign pane ids depth-first. The callback creates the pane and returns its id.
pub fn materialize<F>(spec: &PaneSpec, next: &mut F) -> Result<(Node, Vec<PaneId>)>
where
    F: FnMut(&PaneSpec) -> Result<PaneId>,
{
    let mut ids = Vec::new();
    let node = build(spec, next, &mut ids)?;
    Ok((node, ids))
}

fn build<F>(spec: &PaneSpec, next: &mut F, ids: &mut Vec<PaneId>) -> Result<Node>
where
    F: FnMut(&PaneSpec) -> Result<PaneId>,
{
    match spec {
        PaneSpec::Split {
            dir,
            ratio,
            first,
            second,
        } => Ok(Node::Split {
            dir: *dir,
            ratio: ratio.clamp(0.1, 0.9),
            first: Box::new(build(first, next, ids)?),
            second: Box::new(build(second, next, ids)?),
        }),
        other => {
            let id = next(other)?;
            ids.push(id);
            Ok(Node::leaf(id))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
name = "dev"

[[tabs]]
name = "code"

[tabs.root]
kind = "split"
dir = "vertical"
ratio = 0.6

[tabs.root.first]
kind = "shell"
cwd = "."
label = "editor"

[tabs.root.second]
kind = "component"
component = "git"
"#;

    #[test]
    fn parses_toml_layout() {
        let layout = parse_layout(SAMPLE).unwrap();
        assert_eq!(layout.name, "dev");
        assert_eq!(layout.tabs.len(), 1);
        assert_eq!(layout.tabs[0].name, "code");
        match &layout.tabs[0].root {
            PaneSpec::Split { dir, first, .. } => {
                assert_eq!(*dir, Dir::Vertical);
                assert!(matches!(first.as_ref(), PaneSpec::Shell { .. }));
            }
            _ => panic!("expected split"),
        }
    }

    #[test]
    fn parses_json_layout() {
        let json = r#"{
          "name": "web",
          "tabs": [{
            "name": "app",
            "root": { "kind": "web", "url": "http://127.0.0.1:8080" }
          }]
        }"#;
        let layout = parse_layout(json).unwrap();
        assert_eq!(layout.name, "web");
        assert!(matches!(layout.tabs[0].root, PaneSpec::Web { .. }));
    }

    #[test]
    fn rejects_empty_tabs() {
        assert!(parse_layout("name = \"x\"\n").is_err());
    }

    #[test]
    fn materialize_assigns_ids_in_order() {
        let layout = parse_layout(SAMPLE).unwrap();
        let mut n = 0u32;
        let (node, ids) = materialize(&layout.tabs[0].root, &mut |_| {
            n += 1;
            Ok(n)
        })
        .unwrap();
        assert_eq!(ids, vec![1, 2]);
        assert_eq!(node.panes(), vec![1, 2]);
    }
}
