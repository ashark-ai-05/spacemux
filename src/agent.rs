//! Detect coding agents and long-running jobs from pane text and process names.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgentState {
    Active,
    Waiting,
    Idle,
    Errored,
    Exited,
}

impl AgentState {
    pub fn badge(self) -> &'static str {
        match self {
            AgentState::Active => "active",
            AgentState::Waiting => "waiting",
            AgentState::Idle => "idle",
            AgentState::Errored => "error",
            AgentState::Exited => "exited",
        }
    }
}

const AGENTS: &[&str] = &[
    "claude",
    "codex",
    "aider",
    "gemini",
    "cursor-agent",
    "opencode",
    "goose",
];

const BUILDS: &[&str] = &["cargo", "npm", "pnpm", "yarn", "make", "pytest", "go"];

pub fn detect_agent(command_line: &str) -> Option<String> {
    let lower = command_line.to_lowercase();
    for name in AGENTS {
        if lower
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
            .any(|tok| tok == *name)
            || lower.contains(name)
        {
            return Some((*name).to_string());
        }
    }
    None
}

pub fn detect_build(command_line: &str) -> Option<String> {
    let lower = command_line.to_lowercase();
    for name in BUILDS {
        if lower
            .split_whitespace()
            .any(|tok| tok == *name || tok.ends_with(&format!("/{name}")))
        {
            return Some((*name).to_string());
        }
    }
    None
}

pub fn classify(text: &str, quiet_ms: u128, exited: bool, exit_code: Option<u32>) -> AgentState {
    if exited {
        return match exit_code {
            Some(0) | None => AgentState::Exited,
            Some(_) => AgentState::Errored,
        };
    }
    let tail = tail_lines(text, 8).to_lowercase();
    if looks_errored(&tail) {
        return AgentState::Errored;
    }
    if looks_waiting(&tail) {
        return AgentState::Waiting;
    }
    if quiet_ms < 2500 {
        AgentState::Active
    } else {
        AgentState::Idle
    }
}

fn tail_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let start = lines.len().saturating_sub(n);
    lines[start..].join("\n")
}

fn looks_errored(tail: &str) -> bool {
    const MARKS: &[&str] = &[
        "error:",
        "error[",
        "panicked",
        "traceback",
        "failed",
        "fatal:",
        "exception",
    ];
    MARKS.iter().any(|m| tail.contains(m))
}

fn looks_waiting(tail: &str) -> bool {
    let last = tail.lines().last().unwrap_or("").trim();
    if last.is_empty() {
        return false;
    }
    const MARKS: &[&str] = &[
        "[y/n]",
        "(y/n)",
        "password",
        "approve",
        "allow this",
        "waiting for input",
        "press enter",
        "continue?",
        "do you want",
    ];
    if MARKS.iter().any(|m| last.contains(m)) {
        return true;
    }
    last.ends_with('?')
        || last.ends_with(':')
        || last == ">"
        || last.ends_with(" >")
        || last.ends_with("❯")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_known_agents() {
        assert_eq!(detect_agent("codex --full-auto").as_deref(), Some("codex"));
        assert_eq!(detect_agent("/usr/bin/claude").as_deref(), Some("claude"));
        assert_eq!(detect_agent("bash"), None);
    }

    #[test]
    fn classifies_waiting_error_active_idle() {
        assert_eq!(
            classify("Allow this command? [y/n]", 10_000, false, None),
            AgentState::Waiting
        );
        assert_eq!(
            classify("error: could not compile", 10_000, false, None),
            AgentState::Errored
        );
        assert_eq!(
            classify("compiling foo", 200, false, None),
            AgentState::Active
        );
        assert_eq!(classify("done", 9_000, false, None), AgentState::Idle);
        assert_eq!(classify("", 0, true, Some(2)), AgentState::Errored);
        assert_eq!(classify("", 0, true, Some(0)), AgentState::Exited);
    }
}
