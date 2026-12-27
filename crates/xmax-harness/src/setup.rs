//! CLI detection and official install commands for the in-app setup screen.

use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::process::Command;

use xmax_core::resolve_binary;

pub const CLAUDE_CLI_ID: &str = "claude-code";
pub const OPENCODE_CLI_ID: &str = "opencode";
const VERSION_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliStatus {
    pub id: String,
    pub display_name: String,
    pub binary: String,
    pub installed: bool,
    pub version: Option<String>,
    pub path: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallSpec {
    pub program: String,
    pub args: Vec<String>,
    pub display: String,
}

pub fn cli_ids() -> [&'static str; 2] {
    [CLAUDE_CLI_ID, OPENCODE_CLI_ID]
}

pub fn display_name(id: &str) -> Option<&'static str> {
    match id {
        CLAUDE_CLI_ID => Some("Claude Code"),
        OPENCODE_CLI_ID => Some("OpenCode"),
        _ => None,
    }
}

pub fn binary_for(id: &str) -> Option<&'static str> {
    match id {
        CLAUDE_CLI_ID => Some("claude"),
        OPENCODE_CLI_ID => Some("opencode"),
        _ => None,
    }
}

/// Official install command per CLI: the npm packages published by the vendors.
pub fn install_spec(id: &str) -> Option<InstallSpec> {
    let package = match id {
        CLAUDE_CLI_ID => "@anthropic-ai/claude-code",
        OPENCODE_CLI_ID => "@opencode/cli",
        _ => return None,
    };
    Some(InstallSpec {
        program: "npm".to_string(),
        args: vec!["install".to_string(), "-g".to_string(), package.to_string()],
        display: format!("npm install -g {package}"),
    })
}

/// Fast PATH-only check used at startup (no subprocess).
pub fn is_installed(id: &str) -> bool {
    binary_for(id).and_then(resolve_binary).is_some()
}

/// Removes ANSI escape sequences (some CLIs colorize `--version` output).
pub fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\u{1b}' {
            out.push(ch);
            continue;
        }
        match chars.peek() {
            Some('[') => {
                chars.next();
                for next in chars.by_ref() {
                    if ('@'..='~').contains(&next) {
                        break;
                    }
                }
            }
            Some(']') => {
                chars.next();
                for next in chars.by_ref() {
                    if next == '\u{7}' {
                        break;
                    }
                }
            }
            Some(_) => {
                chars.next();
            }
            None => {}
        }
    }
    out
}

/// Detects a CLI by running `<binary> --version` with a short timeout.
pub async fn detect_cli(id: &str) -> CliStatus {
    let display = display_name(id).unwrap_or(id).to_string();
    let binary = binary_for(id).unwrap_or("").to_string();
    let Some(path) = resolve_binary(&binary) else {
        return CliStatus {
            id: id.to_string(),
            display_name: display,
            binary,
            installed: false,
            version: None,
            path: None,
            error: None,
        };
    };
    let path_str = path.to_string_lossy().to_string();
    let mut cmd = Command::new(&path);
    cmd.arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    match tokio::time::timeout(VERSION_TIMEOUT, cmd.output()).await {
        Ok(Ok(output)) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            let line = stdout
                .lines()
                .chain(stderr.lines())
                .map(strip_ansi)
                .map(|line| line.trim().to_string())
                .find(|line| !line.is_empty())
                .unwrap_or_default();
            if output.status.success() {
                CliStatus {
                    id: id.to_string(),
                    display_name: display,
                    binary,
                    installed: true,
                    version: if line.is_empty() { None } else { Some(line) },
                    path: Some(path_str),
                    error: None,
                }
            } else {
                let detail = if line.is_empty() {
                    format!("exit code {:?}", output.status.code())
                } else {
                    line
                };
                CliStatus {
                    id: id.to_string(),
                    display_name: display,
                    binary,
                    installed: true,
                    version: None,
                    path: Some(path_str),
                    error: Some(format!("version check failed: {detail}")),
                }
            }
        }
        Ok(Err(err)) => CliStatus {
            id: id.to_string(),
            display_name: display,
            binary: binary.clone(),
            installed: true,
            version: None,
            path: Some(path_str),
            error: Some(format!("failed to run {binary}: {err}")),
        },
        Err(_) => CliStatus {
            id: id.to_string(),
            display_name: display,
            binary: binary.clone(),
            installed: true,
            version: None,
            path: Some(path_str),
            error: Some(format!("{binary} --version timed out")),
        },
    }
}

pub async fn detect_all() -> Vec<CliStatus> {
    let (claude, opencode) = tokio::join!(detect_cli(CLAUDE_CLI_ID), detect_cli(OPENCODE_CLI_ID));
    vec![claude, opencode]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_commands_are_the_official_npm_packages() {
        let claude = install_spec(CLAUDE_CLI_ID).expect("claude spec");
        assert_eq!(claude.program, "npm");
        assert_eq!(claude.args, vec!["install", "-g", "@anthropic-ai/claude-code"]);
        assert_eq!(claude.display, "npm install -g @anthropic-ai/claude-code");

        let opencode = install_spec(OPENCODE_CLI_ID).expect("opencode spec");
        assert_eq!(opencode.args, vec!["install", "-g", "@opencode/cli"]);
        assert_eq!(opencode.display, "npm install -g @opencode/cli");

        assert!(install_spec("codex").is_none());
    }

    #[test]
    fn ids_map_to_binaries_and_display_names() {
        assert_eq!(binary_for(CLAUDE_CLI_ID), Some("claude"));
        assert_eq!(binary_for(OPENCODE_CLI_ID), Some("opencode"));
        assert_eq!(display_name(CLAUDE_CLI_ID), Some("Claude Code"));
        assert_eq!(display_name(OPENCODE_CLI_ID), Some("OpenCode"));
        assert_eq!(binary_for("other"), None);
        assert_eq!(cli_ids().len(), 2);
    }

    #[tokio::test]
    async fn unknown_cli_is_reported_as_not_installed() {
        let status = detect_cli("other").await;
        assert!(!status.installed);
        assert!(status.version.is_none());
        assert!(status.error.is_none());
    }

    #[test]
    fn strip_ansi_removes_color_codes_from_version_lines() {
        assert_eq!(
            strip_ansi("\u{1b}[1mopencode\u{1b}[0m \u{1b}[2mv\u{1b}[0m\u{1b}[1m2.6.4\u{1b}[0m"),
            "opencode v2.6.4"
        );
        assert_eq!(strip_ansi("2.1.345 (Claude Code)"), "2.1.345 (Claude Code)");
        assert_eq!(strip_ansi("\u{1b}]0;title\u{7}plain"), "plain");
    }
}
