//! Small process helpers shared by harnesses and providers.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Kills a process and all of its children. On Windows `Child::kill` only
/// terminates the direct child, which would leave grandchildren (for example
/// OpenCode's private stdio server) running.
pub fn kill_process_tree(pid: u32) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut command = Command::new("taskkill");
        command
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);
        let _ = command.status();
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
    }
}

/// Resolves a CLI name on PATH. On Windows this also finds `.cmd`/`.bat`
/// wrappers (npm installs), which `Command::new("name")` alone would miss.
pub fn resolve_binary(binary: &str) -> Option<PathBuf> {
    let trimmed = binary.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = Path::new(trimmed);
    if path.is_absolute() || path.components().count() > 1 {
        return Some(path.to_path_buf());
    }
    #[cfg(windows)]
    {
        let path_var = std::env::var_os("PATH")?;
        for dir in std::env::split_paths(&path_var) {
            if dir.as_os_str().is_empty() {
                continue;
            }
            for ext in ["exe", "cmd", "bat", "com"] {
                let candidate = dir.join(format!("{trimmed}.{ext}"));
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
            let exact = dir.join(trimmed);
            if exact.is_file() {
                return Some(exact);
            }
        }
        None
    }
    #[cfg(not(windows))]
    {
        Some(path.to_path_buf())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_binary_handles_paths_and_missing_names() {
        assert!(resolve_binary("   ").is_none());
        let explicit = resolve_binary("./tools/claude");
        assert_eq!(explicit, Some(PathBuf::from("./tools/claude")));
        assert!(resolve_binary("definitely-not-a-real-binary-xmax-xyz").is_none());
    }
}
