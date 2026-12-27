//! Git helpers: read-only status/diff for the sidebar, plus checkpoints
//! (dangling snapshot commits) and one-click restore.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use crate::session::now_unix;

pub const MAX_STATUS_FILES: usize = 200;
pub const MAX_DIFF_BYTES: usize = 200_000;
const MAX_UNTRACKED_BYTES: usize = 200_000;
const MAX_CHECKPOINT_LABEL_CHARS: usize = 80;

/// A snapshot of the working tree stored as a dangling git commit.
/// HEAD, the real index and the working tree are never touched when creating it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointInfo {
    pub commit: String,
    pub tree: String,
    pub created_at: i64,
    pub label: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreReport {
    pub restored: usize,
    pub removed: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitFile {
    pub path: String,
    /// Single-letter status: M, A, D, R, C, U, ? (untracked), ! (ignored).
    pub status: String,
    /// True when the index has changes for this path.
    pub staged: bool,
    /// True when the working tree has changes for this path.
    pub unstaged: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitStatus {
    pub is_repo: bool,
    pub branch: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub files: Vec<GitFile>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitDiff {
    pub path: Option<String>,
    pub diff: String,
    pub additions: u32,
    pub deletions: u32,
    pub truncated: bool,
    pub error: Option<String>,
}

pub fn status(dir: &Path) -> GitStatus {
    if !dir.is_dir() {
        return GitStatus {
            is_repo: false,
            branch: None,
            ahead: 0,
            behind: 0,
            files: Vec::new(),
            error: Some(format!("folder not found: {}", dir.display())),
        };
    }
    let output = match run_git(dir, &["status", "--porcelain=v1", "-b", "-uall"]) {
        Ok(output) => output,
        Err(err) => {
            return GitStatus {
                is_repo: false,
                branch: None,
                ahead: 0,
                behind: 0,
                files: Vec::new(),
                error: Some(err),
            };
        }
    };
    if !output.success {
        return GitStatus {
            is_repo: false,
            branch: None,
            ahead: 0,
            behind: 0,
            files: Vec::new(),
            error: Some(if output.stderr.trim().is_empty() {
                "not a git repository".to_string()
            } else {
                output.stderr.trim().to_string()
            }),
        };
    }
    let mut status = GitStatus {
        is_repo: true,
        branch: None,
        ahead: 0,
        behind: 0,
        files: Vec::new(),
        error: None,
    };
    for line in output.stdout.lines() {
        if let Some(header) = line.strip_prefix("## ") {
            parse_branch_header(header, &mut status);
            continue;
        }
        if line.len() < 4 {
            continue;
        }
        let bytes = line.as_bytes();
        let x = bytes[0] as char;
        let y = bytes[1] as char;
        let raw_path = &line[3..];
        let path = raw_path
            .split(" -> ")
            .last()
            .unwrap_or(raw_path)
            .trim_matches('"')
            .to_string();
        if path.is_empty() {
            continue;
        }
        let untracked = x == '?' && y == '?';
        let status_char = if untracked {
            '?'
        } else if y != ' ' {
            y
        } else {
            x
        };
        status.files.push(GitFile {
            path,
            status: status_char.to_string(),
            staged: !untracked && x != ' ' && x != '?',
            unstaged: untracked || (y != ' ' && y != '?'),
        });
        if status.files.len() >= MAX_STATUS_FILES {
            break;
        }
    }
    status
}

pub fn diff(dir: &Path, file: Option<&str>, staged: bool) -> GitDiff {
    let path = file.map(str::to_string);
    if !dir.is_dir() {
        return GitDiff {
            path,
            diff: String::new(),
            additions: 0,
            deletions: 0,
            truncated: false,
            error: Some(format!("folder not found: {}", dir.display())),
        };
    }
    let mut args: Vec<&str> = vec!["diff", "--no-color", "--no-ext-diff"];
    if staged {
        args.push("--cached");
    }
    if let Some(file) = file {
        args.push("--");
        args.push(file);
    }
    let output = match run_git(dir, &args) {
        Ok(output) => output,
        Err(err) => {
            return GitDiff {
                path,
                diff: String::new(),
                additions: 0,
                deletions: 0,
                truncated: false,
                error: Some(err),
            };
        }
    };
    if !output.success {
        return GitDiff {
            path,
            diff: String::new(),
            additions: 0,
            deletions: 0,
            truncated: false,
            error: Some(output.stderr.trim().to_string()),
        };
    }
    let mut diff_text = output.stdout;
    if diff_text.trim().is_empty() && !staged {
        if let Some(file) = file {
            if let Some(untracked) = untracked_diff(dir, file) {
                diff_text = untracked;
            }
        }
    }
    let (additions, deletions) = count_changes(&diff_text);
    let (diff_text, truncated) = truncate_diff(diff_text);
    GitDiff {
        path,
        diff: diff_text,
        additions,
        deletions,
        truncated,
        error: None,
    }
}

/// True when `dir` is inside a git working tree.
pub fn is_repo(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    run_git(dir, &["rev-parse", "--is-inside-work-tree"])
        .map(|output| output.success && output.stdout.trim() == "true")
        .unwrap_or(false)
}

/// Snapshots the whole working tree (tracked + untracked, respecting
/// `.gitignore`) into a dangling commit without touching HEAD or the index.
pub fn create_checkpoint(dir: &Path, label: &str) -> Result<CheckpointInfo, String> {
    if !dir.is_dir() {
        return Err(format!("folder not found: {}", dir.display()));
    }
    let head = run_git(dir, &["rev-parse", "--verify", "HEAD"])?;
    let parent = if head.success {
        Some(head.stdout.trim().to_string())
    } else {
        None
    };
    let index_path = temp_index_path();
    let index_str = index_path.to_string_lossy().to_string();
    let env = [("GIT_INDEX_FILE", index_str.as_str())];
    let result = (|| -> Result<CheckpointInfo, String> {
        let out = if parent.is_some() {
            run_git_env(dir, &["read-tree", "HEAD"], &env)?
        } else {
            run_git_env(dir, &["read-tree", "--empty"], &env)?
        };
        if !out.success {
            return Err(git_error("read-tree", &out));
        }
        let out = run_git_env(dir, &["add", "-A"], &env)?;
        if !out.success {
            return Err(git_error("add", &out));
        }
        let out = run_git_env(dir, &["write-tree"], &env)?;
        if !out.success {
            return Err(git_error("write-tree", &out));
        }
        let tree = out.stdout.trim().to_string();
        let message = format!("xmax checkpoint: {}", checkpoint_label(label));
        let mut args: Vec<&str> = vec![
            "-c",
            "user.name=xmax",
            "-c",
            "user.email=xmax@local",
            "commit-tree",
            &tree,
        ];
        if let Some(parent) = parent.as_deref() {
            args.push("-p");
            args.push(parent);
        }
        args.push("-m");
        args.push(&message);
        let out = run_git(dir, &args)?;
        if !out.success {
            return Err(git_error("commit-tree", &out));
        }
        Ok(CheckpointInfo {
            commit: out.stdout.trim().to_string(),
            tree,
            created_at: now_unix(),
            label: checkpoint_label(label),
        })
    })();
    let _ = std::fs::remove_file(&index_path);
    result
}

/// Restores the working tree to a checkpoint commit: every file in the
/// snapshot is written back (through git's normal checkout filters) and files
/// created after the snapshot are removed. HEAD and the real index are untouched.
pub fn restore_checkpoint(dir: &Path, commit: &str) -> Result<RestoreReport, String> {
    if !dir.is_dir() {
        return Err(format!("folder not found: {}", dir.display()));
    }
    let commit = commit.trim();
    if commit.is_empty() || !commit.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return Err("invalid checkpoint id".to_string());
    }
    let listed = run_git(dir, &["ls-tree", "-r", "-z", "--name-only", commit])?;
    if !listed.success {
        return Err(git_error("ls-tree", &listed));
    }
    let checkpoint_files: HashSet<String> = listed
        .stdout
        .split('\0')
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect();
    let index_path = temp_index_path();
    let index_str = index_path.to_string_lossy().to_string();
    let env = [("GIT_INDEX_FILE", index_str.as_str())];
    let result = (|| -> Result<RestoreReport, String> {
        let out = run_git_env(dir, &["read-tree", commit], &env)?;
        if !out.success {
            return Err(git_error("read-tree", &out));
        }
        let out = run_git_env(dir, &["checkout-index", "-a", "-f"], &env)?;
        if !out.success {
            return Err(git_error("checkout-index", &out));
        }
        let mut removed = 0usize;
        let walker = ignore::WalkBuilder::new(dir)
            .hidden(false)
            .git_ignore(true)
            .git_exclude(true)
            .git_global(false)
            .parents(false)
            .require_git(false)
            .filter_entry(|entry| entry.file_name() != ".git")
            .build();
        for entry in walker.flatten() {
            if !entry.file_type().map(|kind| kind.is_file()).unwrap_or(false) {
                continue;
            }
            let relative = entry
                .path()
                .strip_prefix(dir)
                .ok()
                .and_then(|path| path.to_str())
                .map(|path| path.replace('\\', "/"));
            if let Some(relative) = relative {
                if !checkpoint_files.contains(&relative) && std::fs::remove_file(entry.path()).is_ok() {
                    removed += 1;
                }
            }
        }
        Ok(RestoreReport {
            restored: checkpoint_files.len(),
            removed,
        })
    })();
    let _ = std::fs::remove_file(&index_path);
    result
}

fn checkpoint_label(label: &str) -> String {
    let flat = label.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= MAX_CHECKPOINT_LABEL_CHARS {
        return flat;
    }
    let mut out: String = flat.chars().take(MAX_CHECKPOINT_LABEL_CHARS - 1).collect();
    out.push('…');
    out
}

fn temp_index_path() -> PathBuf {
    std::env::temp_dir().join(format!(
        "xmax-git-index-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ))
}

fn git_error(step: &str, output: &GitOutput) -> String {
    let detail = output.stderr.trim();
    if detail.is_empty() {
        format!("git {step} failed")
    } else {
        format!("git {step} failed: {detail}")
    }
}

struct GitOutput {
    success: bool,
    stdout: String,
    stderr: String,
}

fn run_git(dir: &Path, args: &[&str]) -> Result<GitOutput, String> {
    run_git_env(dir, args, &[])
}

fn run_git_env(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Result<GitOutput, String> {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in env {
        command.env(key, value);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let output = command
        .output()
        .map_err(|err| format!("failed to run git: {err}"))?;
    Ok(GitOutput {
        success: output.status.success(),
        stdout: String::from_utf8_lossy(&output.stdout).to_string(),
        stderr: String::from_utf8_lossy(&output.stderr).to_string(),
    })
}

fn parse_branch_header(header: &str, status: &mut GitStatus) {
    let header = header.trim();
    let (name_part, rest) = match header.split_once(' ') {
        Some((name, rest)) => (name, rest),
        None => (header, ""),
    };
    let branch = if let Some(rest) = header.strip_prefix("No commits yet on ") {
        Some(rest.trim().to_string())
    } else if let Some(rest) = header.strip_prefix("Initial commit on ") {
        Some(rest.trim().to_string())
    } else if name_part == "HEAD" {
        None
    } else {
        Some(name_part.split("...").next().unwrap_or(name_part).to_string())
    };
    status.branch = branch.filter(|name| !name.is_empty());
    if let Some(start) = rest.find('[') {
        if let Some(end) = rest[start..].find(']') {
            let inside = &rest[start + 1..start + end];
            for part in inside.split(',') {
                let part = part.trim();
                if let Some(value) = part.strip_prefix("ahead ") {
                    status.ahead = value.trim().parse().unwrap_or(0);
                } else if let Some(value) = part.strip_prefix("behind ") {
                    status.behind = value.trim().parse().unwrap_or(0);
                }
            }
        }
    }
}

fn untracked_diff(dir: &Path, file: &str) -> Option<String> {
    let full = dir.join(file);
    let metadata = std::fs::metadata(&full).ok()?;
    if !metadata.is_file() {
        return None;
    }
    let bytes = std::fs::read(&full).ok()?;
    let slice = &bytes[..bytes.len().min(MAX_UNTRACKED_BYTES)];
    let content = String::from_utf8_lossy(slice);
    let lines: Vec<&str> = content.lines().collect();
    let mut out = format!("--- /dev/null\n+++ b/{file}\n@@ -0,0 +1,{} @@\n", lines.len());
    for line in &lines {
        out.push('+');
        out.push_str(line);
        out.push('\n');
    }
    Some(out)
}

fn count_changes(diff: &str) -> (u32, u32) {
    let mut additions = 0u32;
    let mut deletions = 0u32;
    for line in diff.lines() {
        if line.starts_with("+++") || line.starts_with("---") {
            continue;
        }
        if line.starts_with('+') {
            additions += 1;
        } else if line.starts_with('-') {
            deletions += 1;
        }
    }
    (additions, deletions)
}

fn truncate_diff(diff: String) -> (String, bool) {
    if diff.len() <= MAX_DIFF_BYTES {
        return (diff, false);
    }
    let mut cut = MAX_DIFF_BYTES;
    while cut > 0 && !diff.is_char_boundary(cut) {
        cut -= 1;
    }
    (diff[..cut].to_string(), true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use uuid::Uuid;

    fn temp_repo(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "xmax-git-test-{}-{}-{name}",
            std::process::id(),
            Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).expect("create repo dir");
        let ok = Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["init", "-q", "-b", "main"])
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
        assert!(ok, "git init must work for tests");
        let _ = Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["config", "user.email", "test@example.com"])
            .status();
        let _ = Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["config", "user.name", "Test"])
            .status();
        dir
    }

    #[test]
    fn status_reports_branch_and_changed_files() {
        let dir = temp_repo("status");
        fs::write(dir.join("a.txt"), "one\n").expect("write a");
        let _ = Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["add", "a.txt"])
            .status();
        let _ = Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["commit", "-q", "-m", "init"])
            .status();

        fs::write(dir.join("a.txt"), "one\ntwo\n").expect("modify a");
        fs::write(dir.join("b.txt"), "new file\n").expect("write b");

        let status = status(&dir);
        assert!(status.is_repo, "error: {:?}", status.error);
        assert_eq!(status.branch.as_deref(), Some("main"));
        let a = status.files.iter().find(|file| file.path == "a.txt").expect("a.txt changed");
        assert_eq!(a.status, "M");
        assert!(a.unstaged);
        let b = status.files.iter().find(|file| file.path == "b.txt").expect("b.txt untracked");
        assert_eq!(b.status, "?");
        assert!(b.unstaged);

        let diff_a = diff(&dir, Some("a.txt"), false);
        assert!(diff_a.error.is_none());
        assert!(diff_a.diff.contains("+two"));
        assert_eq!(diff_a.additions, 1);
        assert_eq!(diff_a.deletions, 0);

        let untracked = diff(&dir, Some("b.txt"), false);
        assert!(untracked.diff.contains("+new file"));
        assert_eq!(untracked.additions, 1);

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn non_repo_folder_reports_clear_error() {
        let dir = std::env::temp_dir().join(format!(
            "xmax-git-norepo-{}-{}",
            std::process::id(),
            Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).expect("create dir");
        let status = status(&dir);
        assert!(!status.is_repo);
        assert!(status.error.is_some());
        let diff = diff(&dir, None, false);
        assert!(diff.error.is_some());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn checkpoint_snapshots_and_restores_working_tree() {
        let dir = temp_repo("checkpoint");
        fs::write(dir.join("a.txt"), "one\n").expect("write a");
        fs::write(dir.join("keep.txt"), "keep\n").expect("write keep");
        fs::write(dir.join(".gitignore"), "ignored.txt\n").expect("write gitignore");
        let _ = Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["add", "-A"])
            .status();
        let _ = Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["commit", "-q", "-m", "init"])
            .status();

        // pre-run state: one modified tracked file, one untracked file, one ignored file
        fs::write(dir.join("a.txt"), "one\ntwo\n").expect("modify a");
        fs::write(dir.join("draft.txt"), "draft\n").expect("write draft");
        fs::write(dir.join("ignored.txt"), "ignored\n").expect("write ignored");
        assert!(is_repo(&dir));

        let checkpoint = create_checkpoint(&dir, "run tests").expect("create checkpoint");
        assert_eq!(checkpoint.commit.len(), 40);
        assert_eq!(checkpoint.label, "run tests");

        // HEAD and the index are untouched by the snapshot
        let head = Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["rev-parse", "HEAD"])
            .output()
            .expect("head");
        assert_ne!(String::from_utf8_lossy(&head.stdout).trim(), checkpoint.commit);
        let staged = Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["diff", "--cached", "--name-only"])
            .output()
            .expect("cached");
        assert!(String::from_utf8_lossy(&staged.stdout).trim().is_empty());

        // simulate an agent run that edits, deletes and creates files
        fs::write(dir.join("a.txt"), "one\ntwo\nthree\n").expect("edit a");
        fs::write(dir.join("draft.txt"), "changed draft\n").expect("edit draft");
        fs::write(dir.join("created.txt"), "created\n").expect("create file");
        fs::remove_file(dir.join("keep.txt")).expect("delete keep");

        let report = restore_checkpoint(&dir, &checkpoint.commit).expect("restore");
        assert_eq!(report.restored, 4, "a.txt, draft.txt, keep.txt, .gitignore");
        assert_eq!(report.removed, 1, "created.txt");
        assert_eq!(fs::read_to_string(dir.join("a.txt")).expect("a"), "one\ntwo\n");
        assert_eq!(fs::read_to_string(dir.join("draft.txt")).expect("draft"), "draft\n");
        assert_eq!(fs::read_to_string(dir.join("keep.txt")).expect("keep"), "keep\n");
        assert!(!dir.join("created.txt").exists(), "created file must be removed");
        assert_eq!(
            fs::read_to_string(dir.join("ignored.txt")).expect("ignored"),
            "ignored\n",
            "ignored files are not part of the snapshot and must stay"
        );

        let err = restore_checkpoint(&dir, "not-a-commit").expect_err("invalid id");
        assert!(err.contains("invalid checkpoint"), "error: {err}");

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn checkpoint_works_on_empty_repo_without_commits() {
        let dir = temp_repo("empty");
        fs::write(dir.join("first.txt"), "first\n").expect("write first");
        let checkpoint = create_checkpoint(&dir, "first run").expect("create checkpoint");
        fs::write(dir.join("first.txt"), "changed\n").expect("edit");
        fs::write(dir.join("second.txt"), "second\n").expect("create");
        let report = restore_checkpoint(&dir, &checkpoint.commit).expect("restore");
        assert_eq!(report.restored, 1);
        assert_eq!(report.removed, 1);
        assert_eq!(fs::read_to_string(dir.join("first.txt")).expect("first"), "first\n");
        assert!(!dir.join("second.txt").exists());
        fs::remove_dir_all(&dir).ok();
    }
}
