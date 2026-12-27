use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::CoreError;
use crate::git::CheckpointInfo;

pub const MAX_TITLE_CHARS: usize = 60;
const INDEX_FILE: &str = "index.json";

pub fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
    System,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    pub role: Role,
    pub text: String,
    #[serde(default)]
    pub harness_id: Option<String>,
    #[serde(default)]
    pub model_id: Option<String>,
    pub created_at: i64,
    /// Git snapshot taken right before this user prompt ran, when available.
    #[serde(default)]
    pub checkpoint: Option<CheckpointInfo>,
}

impl Message {
    pub fn user(text: impl Into<String>) -> Self {
        Self::new(Role::User, text, None, None)
    }

    pub fn assistant(
        text: impl Into<String>,
        harness_id: impl Into<String>,
        model_id: Option<String>,
    ) -> Self {
        Self::new(Role::Assistant, text, Some(harness_id.into()), model_id)
    }

    pub fn system(text: impl Into<String>) -> Self {
        Self::new(Role::System, text, None, None)
    }

    pub fn with_checkpoint(mut self, checkpoint: Option<CheckpointInfo>) -> Self {
        self.checkpoint = checkpoint;
        self
    }

    fn new(
        role: Role,
        text: impl Into<String>,
        harness_id: Option<String>,
        model_id: Option<String>,
    ) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            role,
            text: text.into(),
            harness_id,
            model_id,
            created_at: now_unix(),
            checkpoint: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub title: String,
    pub project_path: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub messages: Vec<Message>,
    /// Harness-native session ids (harness id -> session id) used to resume a
    /// conversation with the same harness on the next prompt.
    #[serde(default)]
    pub harness_sessions: HashMap<String, String>,
}

impl Session {
    pub fn new(title: impl Into<String>, project_path: Option<String>) -> Self {
        let now = now_unix();
        Self {
            id: Uuid::new_v4().to_string(),
            title: title.into(),
            project_path,
            created_at: now,
            updated_at: now,
            messages: Vec::new(),
            harness_sessions: HashMap::new(),
        }
    }

    /// Creates a session whose title comes from the first prompt.
    pub fn from_prompt(prompt: &str, project_path: Option<String>) -> Self {
        Self::new(title_from_prompt(prompt), project_path)
    }

    pub fn push_message(&mut self, message: Message) {
        self.updated_at = now_unix();
        self.messages.push(message);
    }

    pub fn summary(&self) -> SessionSummary {
        SessionSummary {
            id: self.id.clone(),
            title: self.title.clone(),
            project_path: self.project_path.clone(),
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSummary {
    pub id: String,
    pub title: String,
    pub project_path: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// The tail of a session, loaded on demand so the UI never holds all history in memory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionView {
    pub id: String,
    pub title: String,
    pub project_path: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub total_messages: usize,
    pub first_index: usize,
    pub messages: Vec<Message>,
}

/// A page of older messages loaded when the user scrolls up.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessagePage {
    pub messages: Vec<Message>,
    pub first_index: usize,
    pub total_messages: usize,
}

pub fn title_from_prompt(prompt: &str) -> String {
    let flat = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.is_empty() {
        return "New session".to_string();
    }
    let mut title: String = flat.chars().take(MAX_TITLE_CHARS).collect();
    if flat.chars().count() > MAX_TITLE_CHARS {
        title.push('…');
    }
    title
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRequest {
    pub run_id: String,
    pub session_id: String,
    pub prompt: String,
    pub model_id: String,
    pub working_dir: Option<String>,
    pub timeout_secs: u64,
    /// Harness-native session id to continue, when the session was started by
    /// the same harness before.
    #[serde(default)]
    pub resume_session_id: Option<String>,
    /// Read-only planning mode for the harness.
    #[serde(default)]
    pub plan_mode: bool,
    /// Absolute paths of files attached through `@file` mentions.
    #[serde(default)]
    pub attachments: Vec<String>,
    /// When true, tool permission prompts are approved automatically
    /// (the user turned off "Confirm before running commands" in Settings).
    #[serde(default)]
    pub auto_approve: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamEvent {
    Started {
        run_id: String,
    },
    /// The harness reported its native session id (used for resume).
    SessionStarted {
        run_id: String,
        harness_session_id: String,
    },
    TextDelta {
        run_id: String,
        text: String,
    },
    ToolCall {
        run_id: String,
        name: String,
        detail: String,
    },
    ToolDenied {
        run_id: String,
        name: String,
        reason: String,
    },
    /// Token counts and cost reported by the harness itself (never estimated).
    Usage {
        run_id: String,
        input_tokens: u64,
        output_tokens: u64,
        cache_read_tokens: u64,
        cache_write_tokens: u64,
        cost_usd: Option<f64>,
    },
    /// A tool call needs the user's decision before it may run.
    /// `blocked` is true when the harness already rejected the call and the
    /// action can only run by approving and continuing the session.
    PermissionRequest {
        run_id: String,
        request_id: String,
        tool: String,
        detail: String,
        input: serde_json::Value,
        diff: Option<String>,
        blocked: bool,
        auto_approved: bool,
    },
    /// The decision for a permission request was sent (or the request expired).
    PermissionResolved {
        run_id: String,
        request_id: String,
        approved: bool,
        auto: bool,
        expired: bool,
    },
    Finished {
        run_id: String,
        full_text: String,
        cost_usd: Option<f64>,
    },
    Failed {
        run_id: String,
        message: String,
    },
}

/// Stores one JSON file per session (`<dir>/<id>.json`) plus a small
/// `index.json` with summaries, so startup never reads every session file.
#[derive(Debug, Clone)]
pub struct SessionStore {
    dir: PathBuf,
}

impl SessionStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Writes the session atomically (temp file + rename) and updates the index.
    pub fn save(&self, session: &Session) -> Result<(), CoreError> {
        let path = self.session_path(&session.id)?;
        fs::create_dir_all(&self.dir)?;
        let json = serde_json::to_string_pretty(session)?;
        write_atomic(&path, &json)?;
        self.update_index(|summaries| upsert_summary(summaries, session.summary()))?;
        tracing::debug!(session_id = %session.id, "saved session");
        Ok(())
    }

    pub fn load(&self, id: &str) -> Result<Session, CoreError> {
        let path = self.session_path(id)?;
        let content = match fs::read_to_string(&path) {
            Ok(content) => content,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(CoreError::SessionNotFound(id.to_string()));
            }
            Err(err) => return Err(CoreError::SessionIo(err)),
        };
        Ok(serde_json::from_str(&content)?)
    }

    /// Loads only the last `tail` messages of a session.
    pub fn load_tail(&self, id: &str, tail: usize) -> Result<SessionView, CoreError> {
        let session = self.load(id)?;
        let total = session.messages.len();
        let take = tail.max(1).min(total);
        let first_index = total - take;
        Ok(SessionView {
            id: session.id,
            title: session.title,
            project_path: session.project_path,
            created_at: session.created_at,
            updated_at: session.updated_at,
            total_messages: total,
            first_index,
            messages: session.messages[first_index..].to_vec(),
        })
    }

    /// Loads up to `limit` messages that come right before index `before`.
    pub fn load_messages(
        &self,
        id: &str,
        before: usize,
        limit: usize,
    ) -> Result<MessagePage, CoreError> {
        let session = self.load(id)?;
        let total = session.messages.len();
        let end = before.min(total);
        let start = end.saturating_sub(limit.max(1));
        Ok(MessagePage {
            messages: session.messages[start..end].to_vec(),
            first_index: start,
            total_messages: total,
        })
    }

    /// Lists sessions newest first from the small index file.
    pub fn list(&self) -> Result<Vec<SessionSummary>, CoreError> {
        match self.read_index()? {
            Some(summaries) => Ok(summaries),
            None => self.rebuild_index(),
        }
    }

    pub fn delete(&self, id: &str) -> Result<(), CoreError> {
        let path = self.session_path(id)?;
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(CoreError::SessionNotFound(id.to_string()));
            }
            Err(err) => return Err(CoreError::SessionIo(err)),
        }
        self.update_index(|summaries| summaries.retain(|summary| summary.id != id))?;
        Ok(())
    }

    fn session_path(&self, id: &str) -> Result<PathBuf, CoreError> {
        if !is_valid_session_id(id) {
            return Err(CoreError::InvalidSessionId(id.to_string()));
        }
        Ok(self.dir.join(format!("{id}.json")))
    }

    fn index_path(&self) -> PathBuf {
        self.dir.join(INDEX_FILE)
    }

    fn read_index(&self) -> Result<Option<Vec<SessionSummary>>, CoreError> {
        match fs::read_to_string(self.index_path()) {
            Ok(content) => match serde_json::from_str(&content) {
                Ok(summaries) => Ok(Some(summaries)),
                Err(err) => {
                    tracing::warn!(error = %err, "session index is corrupt, rebuilding");
                    Ok(None)
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(CoreError::SessionIo(err)),
        }
    }

    fn rebuild_index(&self) -> Result<Vec<SessionSummary>, CoreError> {
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                self.write_index(&[])?;
                return Ok(Vec::new());
            }
            Err(err) => return Err(CoreError::SessionIo(err)),
        };
        let mut summaries = Vec::new();
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            if path.file_name().and_then(|name| name.to_str()) == Some(INDEX_FILE) {
                continue;
            }
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let parsed = fs::read_to_string(&path)
                .map_err(CoreError::from)
                .and_then(|content| {
                    serde_json::from_str::<Session>(&content).map_err(CoreError::from)
                });
            match parsed {
                Ok(session) => summaries.push(session.summary()),
                Err(err) => {
                    tracing::warn!(path = %path.display(), error = %err, "skipping unreadable session file");
                }
            }
        }
        sort_summaries(&mut summaries);
        self.write_index(&summaries)?;
        Ok(summaries)
    }

    fn write_index(&self, summaries: &[SessionSummary]) -> Result<(), CoreError> {
        fs::create_dir_all(&self.dir)?;
        let json = serde_json::to_string(summaries)?;
        write_atomic(&self.index_path(), &json)
    }

    fn update_index(
        &self,
        mutate: impl FnOnce(&mut Vec<SessionSummary>),
    ) -> Result<(), CoreError> {
        let mut summaries = match self.read_index()? {
            Some(summaries) => summaries,
            None => self.rebuild_index()?,
        };
        mutate(&mut summaries);
        sort_summaries(&mut summaries);
        self.write_index(&summaries)
    }
}

fn upsert_summary(summaries: &mut Vec<SessionSummary>, summary: SessionSummary) {
    summaries.retain(|existing| existing.id != summary.id);
    summaries.push(summary);
}

fn sort_summaries(summaries: &mut [SessionSummary]) {
    summaries.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| a.id.cmp(&b.id)));
}

fn write_atomic(path: &Path, content: &str) -> Result<(), CoreError> {
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, content)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

fn is_valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store(name: &str) -> (PathBuf, SessionStore) {
        let dir = std::env::temp_dir().join(format!(
            "xmax-session-test-{}-{}-{name}",
            std::process::id(),
            Uuid::new_v4()
        ));
        let store = SessionStore::new(dir.join("sessions"));
        (dir, store)
    }

    #[test]
    fn session_json_round_trip() {
        let mut session = Session::from_prompt(
            "run tests for the agent orchestrator",
            Some("C:\\code\\xmax".to_string()),
        );
        session.push_message(Message::user("run tests for the agent orchestrator"));
        session.push_message(Message::assistant(
            "all checks pass.",
            "claude-code",
            Some("claude-sonnet-4.5".to_string()),
        ));

        let json = serde_json::to_string(&session).expect("serialize session");
        let restored: Session = serde_json::from_str(&json).expect("deserialize session");
        assert_eq!(restored, session);

        let value: serde_json::Value = serde_json::from_str(&json).expect("json value");
        assert_eq!(value["title"], "run tests for the agent orchestrator");
        assert_eq!(value["messages"][0]["role"], "user");
        assert_eq!(value["messages"][1]["role"], "assistant");
        assert_eq!(value["messages"][1]["harness_id"], "claude-code");
        assert_eq!(value["messages"][1]["model_id"], "claude-sonnet-4.5");
        assert!(value["messages"][0]["harness_id"].is_null());
        assert!(value["project_path"].is_string());
    }

    #[test]
    fn role_serializes_lowercase() {
        assert_eq!(serde_json::to_string(&Role::User).expect("role"), "\"user\"");
        assert_eq!(
            serde_json::to_string(&Role::Assistant).expect("role"),
            "\"assistant\""
        );
        assert_eq!(
            serde_json::to_string(&Role::System).expect("role"),
            "\"system\""
        );
    }

    #[test]
    fn title_from_prompt_flattens_and_truncates() {
        assert_eq!(
            title_from_prompt("  fix   auth\nredirect "),
            "fix auth redirect"
        );
        assert_eq!(title_from_prompt("   "), "New session");
        let long = "a".repeat(MAX_TITLE_CHARS + 10);
        let title = title_from_prompt(&long);
        assert_eq!(title.chars().count(), MAX_TITLE_CHARS + 1);
        assert!(title.ends_with('…'));
    }

    #[test]
    fn stream_event_serializes_with_type_tag() {
        let event = StreamEvent::TextDelta {
            run_id: "run-1".to_string(),
            text: "hello".to_string(),
        };
        let value = serde_json::to_value(&event).expect("event to json");
        assert_eq!(value["type"], "text_delta");
        assert_eq!(value["run_id"], "run-1");
        assert_eq!(value["text"], "hello");

        let finished = StreamEvent::Finished {
            run_id: "run-1".to_string(),
            full_text: "hello".to_string(),
            cost_usd: Some(0.01),
        };
        let value = serde_json::to_value(&finished).expect("event to json");
        assert_eq!(value["type"], "finished");
        assert_eq!(value["cost_usd"], 0.01);

        let usage = StreamEvent::Usage {
            run_id: "run-1".to_string(),
            input_tokens: 120,
            output_tokens: 30,
            cache_read_tokens: 10,
            cache_write_tokens: 5,
            cost_usd: Some(0.002),
        };
        let value = serde_json::to_value(&usage).expect("usage to json");
        assert_eq!(value["type"], "usage");
        assert_eq!(value["input_tokens"], 120);
        assert_eq!(value["cost_usd"], 0.002);

        let started = StreamEvent::SessionStarted {
            run_id: "run-1".to_string(),
            harness_session_id: "ses_123".to_string(),
        };
        let value = serde_json::to_value(&started).expect("session started to json");
        assert_eq!(value["type"], "session_started");
        assert_eq!(value["harness_session_id"], "ses_123");
    }

    #[test]
    fn session_harness_sessions_round_trip_and_legacy_files_load() {
        let mut session = Session::new("resume me", None);
        session
            .harness_sessions
            .insert("opencode".to_string(), "ses_abc".to_string());
        let json = serde_json::to_string(&session).expect("serialize");
        let restored: Session = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(
            restored.harness_sessions.get("opencode").map(String::as_str),
            Some("ses_abc")
        );

        let legacy = r#"{"id":"s1","title":"old","project_path":null,"created_at":1,"updated_at":2,"messages":[]}"#;
        let parsed: Session = serde_json::from_str(legacy).expect("legacy session loads");
        assert!(parsed.harness_sessions.is_empty());
    }

    #[test]
    fn session_store_save_load_list_delete() {
        let (dir, store) = temp_store("crud");
        assert!(store.list().expect("empty list").is_empty());

        let mut older = Session::new("older session", None);
        older.created_at = 100;
        older.updated_at = 100;
        let mut newer = Session::new("newer session", Some("C:\\code\\xmax".to_string()));
        newer.created_at = 200;
        newer.updated_at = 300;

        store.save(&older).expect("save older");
        store.save(&newer).expect("save newer");

        let loaded = store.load(&newer.id).expect("load newer");
        assert_eq!(loaded, newer);

        let listed = store.list().expect("list sessions");
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].id, newer.id);
        assert_eq!(listed[1].id, older.id);

        store.delete(&older.id).expect("delete older");
        assert!(matches!(
            store.load(&older.id),
            Err(CoreError::SessionNotFound(_))
        ));
        assert_eq!(store.list().expect("list after delete").len(), 1);

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn session_index_serves_list_without_reading_session_files() {
        let (dir, store) = temp_store("index");
        let first = Session::new("first session", None);
        let second = Session::new("second session", None);
        store.save(&first).expect("save first");
        store.save(&second).expect("save second");

        fs::write(store.dir().join(format!("{}.json", first.id)), "{ broken")
            .expect("corrupt session file");

        let listed = store.list().expect("list from index");
        assert_eq!(listed.len(), 2, "list must come from index.json, not session files");
        assert!(listed.iter().any(|summary| summary.id == first.id));
        assert!(matches!(
            store.load(&first.id),
            Err(CoreError::SessionJson(_))
        ));

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn session_index_is_rebuilt_when_missing() {
        let (dir, store) = temp_store("rebuild");
        let session = Session::new("rebuild me", None);
        store.save(&session).expect("save");
        fs::remove_file(store.dir().join(INDEX_FILE)).expect("remove index");

        let listed = store.list().expect("list rebuilds index");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, session.id);
        assert!(store.dir().join(INDEX_FILE).is_file());

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn load_tail_and_load_messages_page() {
        let (dir, store) = temp_store("paging");
        let mut session = Session::new("long session", None);
        for index in 0..10 {
            session.push_message(Message::user(format!("message {index}")));
        }
        store.save(&session).expect("save");

        let tail = store.load_tail(&session.id, 4).expect("tail");
        assert_eq!(tail.total_messages, 10);
        assert_eq!(tail.first_index, 6);
        assert_eq!(tail.messages.len(), 4);
        assert_eq!(tail.messages[0].text, "message 6");

        let page = store.load_messages(&session.id, 6, 3).expect("page");
        assert_eq!(page.first_index, 3);
        assert_eq!(page.total_messages, 10);
        assert_eq!(page.messages.len(), 3);
        assert_eq!(page.messages[0].text, "message 3");

        let clamped = store.load_messages(&session.id, 100, 5).expect("clamped page");
        assert_eq!(clamped.first_index, 5);
        assert_eq!(clamped.messages.len(), 5);

        let first_page = store.load_messages(&session.id, 2, 30).expect("first page");
        assert_eq!(first_page.first_index, 0);
        assert_eq!(first_page.messages.len(), 2);

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn session_store_rejects_path_traversal() {
        let (dir, store) = temp_store("traversal");
        let err = store.load("../evil").expect_err("traversal must fail");
        assert!(matches!(err, CoreError::InvalidSessionId(_)));
        assert!(matches!(
            store.delete("..\\evil"),
            Err(CoreError::InvalidSessionId(_))
        ));
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn session_store_skips_corrupt_files_when_rebuilding() {
        let (dir, store) = temp_store("corrupt");
        let session = Session::new("good session", None);
        store.save(&session).expect("save good");
        fs::write(store.dir().join("broken.json"), "{ not json").expect("write corrupt file");
        fs::remove_file(store.dir().join(INDEX_FILE)).expect("remove index");

        let listed = store.list().expect("list skips corrupt");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, session.id);

        fs::remove_dir_all(&dir).ok();
    }
}
