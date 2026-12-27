//! Project file listing for `@file` mentions.
//! Walks lazily on demand, respects `.gitignore`, and never indexes build folders.

use std::path::{Component, Path};

use ignore::gitignore::{Gitignore, GitignoreBuilder};
use ignore::WalkBuilder;
use serde::{Deserialize, Serialize};

pub const DEFAULT_FILE_LIMIT: usize = 50;
const MAX_WALK_ENTRIES: usize = 20_000;
const MAX_CANDIDATES: usize = 2_000;

/// Directory names that are build output or tool caches and must never be indexed.
pub const BUILD_DIRS: &[&str] = &[
    "target",
    "node_modules",
    "dist",
    "build",
    "out",
    ".next",
    ".nuxt",
    ".venv",
    "venv",
    "__pycache__",
    ".git",
    ".cache",
    ".turbo",
    ".parcel-cache",
    "coverage",
    "obj",
];

pub fn is_build_dir(name: &str) -> bool {
    BUILD_DIRS.iter().any(|dir| dir.eq_ignore_ascii_case(name))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectFile {
    /// Path relative to the project root, with forward slashes.
    pub relative: String,
    pub absolute: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mention {
    /// The token as typed, including the leading `@`.
    pub raw: String,
    /// Path relative to the project root, with forward slashes.
    pub relative: String,
    pub absolute: String,
    /// True only when the file exists inside the project and is not ignored.
    pub exists: bool,
}

/// Lists files under `root` matching `query` (case-insensitive substring).
/// Hidden files, `.gitignore`d paths and build folders are skipped.
pub fn list_project_files(root: &Path, query: &str, limit: usize) -> Vec<ProjectFile> {
    if !root.is_dir() {
        return Vec::new();
    }
    let needle = query.trim().to_lowercase();
    let limit = if limit == 0 { DEFAULT_FILE_LIMIT } else { limit };
    let mut builder = WalkBuilder::new(root);
    builder
        .hidden(true)
        .git_ignore(true)
        .git_global(false)
        .git_exclude(true)
        .parents(false)
        .require_git(false)
        .follow_links(false)
        .filter_entry(|entry| {
            if entry.depth() == 0 {
                return true;
            }
            let is_dir = entry.file_type().is_some_and(|kind| kind.is_dir());
            if is_dir {
                let name = entry.file_name().to_string_lossy();
                return !is_build_dir(&name);
            }
            true
        });

    let mut candidates: Vec<ProjectFile> = Vec::new();
    let mut visited = 0usize;
    for entry in builder.build().flatten() {
        visited += 1;
        if visited > MAX_WALK_ENTRIES {
            break;
        }
        if !entry.file_type().is_some_and(|kind| kind.is_file()) {
            continue;
        }
        let Ok(relative) = entry.path().strip_prefix(root) else {
            continue;
        };
        let relative = to_forward_slashes(relative);
        if !needle.is_empty() && !relative.to_lowercase().contains(&needle) {
            continue;
        }
        candidates.push(ProjectFile {
            relative,
            absolute: entry.path().to_string_lossy().to_string(),
        });
        if candidates.len() >= MAX_CANDIDATES {
            break;
        }
    }

    candidates.sort_by(|a, b| {
        let a_name = a.relative.rsplit('/').next().unwrap_or(&a.relative).to_lowercase();
        let b_name = b.relative.rsplit('/').next().unwrap_or(&b.relative).to_lowercase();
        let a_rank = if !needle.is_empty() && a_name.starts_with(&needle) { 0 } else { 1 };
        let b_rank = if !needle.is_empty() && b_name.starts_with(&needle) { 0 } else { 1 };
        a_rank
            .cmp(&b_rank)
            .then_with(|| a.relative.len().cmp(&b.relative.len()))
            .then_with(|| a.relative.to_lowercase().cmp(&b.relative.to_lowercase()))
    });
    candidates.truncate(limit);
    candidates
}

/// Extracts `@path` tokens from prompt text. An `@` only starts a mention at
/// the beginning of the text or after whitespace/`(`, so emails are ignored.
pub fn extract_mention_tokens(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let chars: Vec<char> = text.chars().collect();
    let mut index = 0usize;
    while index < chars.len() {
        if chars[index] != '@' {
            index += 1;
            continue;
        }
        let boundary = index == 0 || chars[index - 1].is_whitespace() || chars[index - 1] == '(';
        if !boundary {
            index += 1;
            continue;
        }
        let start = index;
        index += 1;
        while index < chars.len() {
            let ch = chars[index];
            if ch.is_whitespace() || matches!(ch, ',' | ';' | ':' | ')' | ']' | '}' | '"' | '\'' | '<' | '>') {
                break;
            }
            index += 1;
        }
        let mut token: String = chars[start..index].iter().collect();
        while token.len() > 1 && token.ends_with(['.', '!', '?']) {
            token.pop();
        }
        if token.len() > 1 && !tokens.contains(&token) {
            tokens.push(token);
        }
    }
    tokens
}

/// Resolves `@path` mentions against `root`. Paths must stay inside the
/// project, exist as files, not live in a build folder and not be gitignored.
pub fn resolve_mentions(root: &Path, text: &str) -> Vec<Mention> {
    let root = root.to_path_buf();
    extract_mention_tokens(text)
        .into_iter()
        .map(|raw| {
            let typed = raw.trim_start_matches('@').replace('\\', "/");
            let normalized = normalize_relative(&typed);
            match normalized {
                Some(relative) => {
                    let candidate = root.join(relative.replace('/', std::path::MAIN_SEPARATOR_STR));
                    let exists = candidate.is_file()
                        && !has_build_component(&relative)
                        && !is_gitignored(&root, &relative);
                    Mention {
                        raw,
                        relative,
                        absolute: candidate.to_string_lossy().to_string(),
                        exists,
                    }
                }
                None => Mention {
                    raw: raw.clone(),
                    relative: typed,
                    absolute: String::new(),
                    exists: false,
                },
            }
        })
        .collect()
}

/// Returns only the mentions that resolve to real, allowed files.
pub fn resolved_attachment_paths(root: &Path, text: &str) -> Vec<String> {
    resolve_mentions(root, text)
        .into_iter()
        .filter(|mention| mention.exists)
        .map(|mention| mention.absolute)
        .collect()
}

fn normalize_relative(typed: &str) -> Option<String> {
    let trimmed = typed.trim().trim_start_matches("./");
    if trimmed.is_empty() {
        return None;
    }
    let path = Path::new(trimmed);
    if path.is_absolute() {
        return None;
    }
    let mut parts: Vec<String> = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => parts.push(part.to_string_lossy().to_string()),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

fn has_build_component(relative: &str) -> bool {
    relative.split('/').any(is_build_dir)
}

fn to_forward_slashes(path: &Path) -> String {
    path.components()
        .filter_map(|component| match component {
            Component::Normal(part) => Some(part.to_string_lossy().to_string()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// Checks the root `.gitignore`, `.git/info/exclude` and nested `.gitignore`
/// files along the path. The deepest matching rule wins.
fn is_gitignored(root: &Path, relative: &str) -> bool {
    let parts: Vec<&str> = relative.split('/').collect();
    if parts.is_empty() {
        return false;
    }
    let mut ignored = false;
    if let Some(gi) = build_gitignore(root, &[".gitignore", ".git/info/exclude"]) {
        apply_match(&gi, relative, false, &mut ignored);
    }
    let mut base = root.to_path_buf();
    for (index, part) in parts.iter().enumerate() {
        if index + 1 >= parts.len() {
            break;
        }
        base = base.join(part);
        if let Some(gi) = build_gitignore(&base, &[".gitignore"]) {
            let sub_path = parts[index + 1..].join("/");
            apply_match(&gi, &sub_path, false, &mut ignored);
        }
    }
    ignored
}

fn build_gitignore(base: &Path, files: &[&str]) -> Option<Gitignore> {
    let mut builder = GitignoreBuilder::new(base);
    let mut added = false;
    for file in files {
        let path = base.join(file);
        if path.is_file() {
            let _ = builder.add(&path);
            added = true;
        }
    }
    if !added {
        return None;
    }
    builder.build().ok()
}

fn apply_match(gitignore: &Gitignore, path: &str, is_dir: bool, ignored: &mut bool) {
    let candidate = Path::new(path);
    let matched = gitignore.matched_path_or_any_parents(candidate, is_dir);
    if matched.is_ignore() {
        *ignored = true;
    } else if matched.is_whitelist() {
        *ignored = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use uuid::Uuid;

    fn temp_project(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "xmax-files-test-{}-{}-{name}",
            std::process::id(),
            Uuid::new_v4()
        ));
        fs::create_dir_all(dir.join("src")).expect("create src");
        fs::create_dir_all(dir.join("target/debug")).expect("create target");
        fs::create_dir_all(dir.join("node_modules/pkg")).expect("create node_modules");
        fs::create_dir_all(dir.join(".hidden")).expect("create hidden");
        fs::write(dir.join("src/main.rs"), "fn main() {}").expect("write main");
        fs::write(dir.join("src/lib.rs"), "pub fn lib() {}").expect("write lib");
        fs::write(dir.join("README.md"), "# readme").expect("write readme");
        fs::write(dir.join("secret.env"), "KEY=1").expect("write env");
        fs::write(dir.join("target/debug/out.bin"), "bin").expect("write target file");
        fs::write(dir.join("node_modules/pkg/index.js"), "js").expect("write node_modules file");
        fs::write(dir.join(".hidden/file.txt"), "hidden").expect("write hidden file");
        fs::write(dir.join(".gitignore"), "secret.env\n*.log\n").expect("write gitignore");
        fs::write(dir.join("debug.log"), "log").expect("write log");
        dir
    }

    #[test]
    fn list_respects_gitignore_and_skips_build_and_hidden_folders() {
        let root = temp_project("list");
        let files = list_project_files(&root, "", 100);
        let relative: Vec<&str> = files.iter().map(|file| file.relative.as_str()).collect();
        assert!(relative.contains(&"src/main.rs"));
        assert!(relative.contains(&"src/lib.rs"));
        assert!(relative.contains(&"README.md"));
        assert!(!relative.iter().any(|path| path.starts_with("target/")));
        assert!(!relative.iter().any(|path| path.starts_with("node_modules/")));
        assert!(!relative.iter().any(|path| path.starts_with(".hidden/")));
        assert!(!relative.contains(&"secret.env"), "gitignored file must be skipped");
        assert!(!relative.contains(&"debug.log"), "gitignored pattern must be skipped");
        assert!(!relative.contains(&".gitignore"), "hidden files are skipped");

        let filtered = list_project_files(&root, "main", 10);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].relative, "src/main.rs");
        assert!(filtered[0].absolute.ends_with("main.rs"));

        let limited = list_project_files(&root, "", 1);
        assert_eq!(limited.len(), 1);

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn extract_mentions_ignores_emails_and_trailing_punctuation() {
        let tokens = extract_mention_tokens(
            "check @src/main.rs and (@README.md), mail me at dev@example.com or @missing.txt.",
        );
        assert_eq!(tokens, vec!["@src/main.rs", "@README.md", "@missing.txt"]);
        assert!(extract_mention_tokens("no mentions here").is_empty());
    }

    #[test]
    fn resolve_mentions_checks_existence_gitignore_and_build_folders() {
        let root = temp_project("resolve");
        let mentions = resolve_mentions(
            &root,
            "look at @src/main.rs @secret.env @target/debug/out.bin @../escape.txt @nope.txt",
        );
        let by_raw = |raw: &str| mentions.iter().find(|mention| mention.raw == raw).expect(raw);
        assert!(by_raw("@src/main.rs").exists);
        assert_eq!(by_raw("@src/main.rs").relative, "src/main.rs");
        assert!(!by_raw("@secret.env").exists, "gitignored files are not attached");
        assert!(!by_raw("@target/debug/out.bin").exists, "build folders are never attached");
        assert!(!by_raw("@../escape.txt").exists, "paths outside the project are rejected");
        assert!(!by_raw("@nope.txt").exists);

        let attachments = resolved_attachment_paths(&root, "look at @src/main.rs and @secret.env");
        assert_eq!(attachments.len(), 1);
        assert!(attachments[0].ends_with("main.rs"));

        fs::remove_dir_all(&root).ok();
    }
}
