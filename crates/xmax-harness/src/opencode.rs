use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot};

use xmax_core::{
    edit_preview, kill_process_tree, resolve_binary, tool_target, Config, HarnessError, RunRequest,
    StreamEvent, DEFAULT_TIMEOUT_SECS,
};

use crate::Harness;

pub const HARNESS_ID: &str = "opencode";
pub const DISPLAY_NAME: &str = "OpenCode";
pub const DEFAULT_BINARY: &str = "opencode";
pub const MAX_TOOL_DETAIL_CHARS: usize = 160;
/// Inline OpenCode config used while confirmations are on: shell commands and
/// file edits resolve to `ask`, which `opencode run` rejects instead of
/// executing. The app asks the user and, on approval, continues with `--auto`.
pub const GUARDED_PERMISSIONS_CONFIG: &str = r#"{"agents":{"build":{"permissions":[{"action":"shell","resource":"*","effect":"ask"},{"action":"edit","resource":"*","effect":"ask"}]}}}"#;
const PERMISSION_REJECTED_MARKER: &str = "cannot ask the user for permission";

const STDERR_TAIL_LINES: usize = 20;
const STDERR_SUMMARY_CHARS: usize = 300;
const KILL_WAIT: Duration = Duration::from_secs(5);
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone)]
pub struct OpenCodeOptions {
    pub binary: String,
}

impl Default for OpenCodeOptions {
    fn default() -> Self {
        Self {
            binary: DEFAULT_BINARY.to_string(),
        }
    }
}

type RunMap = Arc<Mutex<HashMap<String, RunEntry>>>;

struct RunEntry {
    cancel: oneshot::Sender<()>,
    pid: Arc<AtomicU32>,
}

pub struct OpenCodeHarness {
    options: OpenCodeOptions,
    runs: RunMap,
}

impl Default for OpenCodeHarness {
    fn default() -> Self {
        Self::new()
    }
}

impl OpenCodeHarness {
    pub fn new() -> Self {
        Self::with_options(OpenCodeOptions::default())
    }

    pub fn from_config(_config: &Config) -> Self {
        Self::new()
    }

    pub fn with_options(options: OpenCodeOptions) -> Self {
        Self {
            options,
            runs: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn binary(&self) -> &str {
        &self.options.binary
    }

    fn build_command(&self, request: &RunRequest) -> Command {
        let program = resolve_binary(&self.options.binary)
            .unwrap_or_else(|| PathBuf::from(&self.options.binary));
        let mut cmd = Command::new(program);
        cmd.arg("run")
            .arg("--standalone")
            .arg("--format")
            .arg("json");
        if request.auto_approve {
            cmd.arg("--auto");
        }

        let model = request.model_id.trim();
        if !model.is_empty() {
            cmd.arg("-m").arg(model);
        }
        if request.plan_mode {
            cmd.arg("--agent").arg("plan");
        }
        if let Some(resume) = request
            .resume_session_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            cmd.arg("-s").arg(resume);
        }
        for attachment in &request.attachments {
            let trimmed = attachment.trim();
            if !trimmed.is_empty() {
                cmd.arg("--file").arg(trimmed);
            }
        }
        cmd.arg("--").arg(&request.prompt);

        if let Some(dir) = working_dir(request) {
            cmd.current_dir(dir);
        }
        if !request.auto_approve {
            cmd.env("OPENCODE_CONFIG_CONTENT", GUARDED_PERMISSIONS_CONFIG);
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd
    }
}

#[async_trait]
impl Harness for OpenCodeHarness {
    fn id(&self) -> &'static str {
        HARNESS_ID
    }

    fn display_name(&self) -> &'static str {
        DISPLAY_NAME
    }

    /// Checks that the CLI is installed without spawning it: `opencode --version`
    /// takes ~0.5s and startup must stay under one second.
    async fn is_available(&self) -> bool {
        resolve_binary(&self.options.binary).is_some()
    }

    async fn run(
        &self,
        request: RunRequest,
        events: mpsc::Sender<StreamEvent>,
    ) -> Result<(), HarnessError> {
        if request.run_id.trim().is_empty() {
            return Err(HarnessError::InvalidRequest("run_id is empty".to_string()));
        }
        if request.prompt.trim().is_empty() {
            return Err(HarnessError::InvalidRequest("prompt is empty".to_string()));
        }
        if let Some(dir) = working_dir(&request) {
            if !Path::new(dir).is_dir() {
                return Err(HarnessError::InvalidRequest(format!(
                    "working directory does not exist: {dir}"
                )));
            }
        }

        let (cancel_tx, mut cancel_rx) = oneshot::channel::<()>();
        let pid = Arc::new(AtomicU32::new(0));
        {
            let mut runs = lock_runs(&self.runs);
            if runs.contains_key(&request.run_id) {
                return Err(HarnessError::AlreadyRunning(request.run_id.clone()));
            }
            runs.insert(
                request.run_id.clone(),
                RunEntry {
                    cancel: cancel_tx,
                    pid: Arc::clone(&pid),
                },
            );
        }
        let _guard = RunGuard {
            runs: Arc::clone(&self.runs),
            run_id: request.run_id.clone(),
        };

        let run_id = request.run_id.clone();
        let timeout_secs = if request.timeout_secs == 0 {
            DEFAULT_TIMEOUT_SECS
        } else {
            request.timeout_secs
        };

        if resolve_binary(&self.options.binary).is_none() {
            return Err(HarnessError::CliNotFound {
                harness: DISPLAY_NAME.to_string(),
                binary: self.options.binary.clone(),
            });
        }

        let mut child = match self.build_command(&request).spawn() {
            Ok(child) => child,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(HarnessError::CliNotFound {
                    harness: DISPLAY_NAME.to_string(),
                    binary: self.options.binary.clone(),
                });
            }
            Err(err) => {
                return Err(HarnessError::Spawn {
                    harness: DISPLAY_NAME.to_string(),
                    message: err.to_string(),
                });
            }
        };
        if let Some(id) = child.id() {
            pid.store(id, Ordering::SeqCst);
        }

        let Some(stdout) = child.stdout.take() else {
            kill_and_wait(&mut child).await;
            return Err(HarnessError::Spawn {
                harness: DISPLAY_NAME.to_string(),
                message: "stdout pipe was not captured".to_string(),
            });
        };
        let stderr_tail = Arc::new(Mutex::new(VecDeque::new()));
        let stderr_task = child
            .stderr
            .take()
            .map(|stderr| spawn_stderr_reader(stderr, Arc::clone(&stderr_tail)));

        if events
            .send(StreamEvent::Started {
                run_id: run_id.clone(),
            })
            .await
            .is_err()
        {
            kill_and_wait(&mut child).await;
            finish_stderr(stderr_task).await;
            return Ok(());
        }

        let deadline = tokio::time::sleep(Duration::from_secs(timeout_secs));
        tokio::pin!(deadline);

        let mut parser = OpenCodeStreamParser::new(run_id.clone());
        let mut lines = BufReader::new(stdout).lines();

        let stop = loop {
            tokio::select! {
                biased;
                _ = &mut cancel_rx => break Stop::Cancelled,
                _ = &mut deadline => break Stop::TimedOut,
                line = lines.next_line() => {
                    match line {
                        Ok(Some(line)) => {
                            for event in parser.parse_line(&line) {
                                if events.send(event).await.is_err() {
                                    break;
                                }
                            }
                            if events.is_closed() {
                                break Stop::ReceiverClosed;
                            }
                        }
                        Ok(None) => break Stop::Eof,
                        Err(err) => break Stop::ReadError(err.to_string()),
                    }
                }
            }
        };

        let mut exit_status = None;
        match stop {
            Stop::Cancelled => {
                kill_and_wait(&mut child).await;
                if !parser.terminal_emitted() {
                    let _ = events
                        .send(StreamEvent::Failed {
                            run_id: run_id.clone(),
                            message: "Run cancelled by user".to_string(),
                        })
                        .await;
                }
            }
            Stop::TimedOut => {
                kill_and_wait(&mut child).await;
                if !parser.terminal_emitted() {
                    let _ = events
                        .send(StreamEvent::Failed {
                            run_id: run_id.clone(),
                            message: format!("Run timed out after {timeout_secs}s"),
                        })
                        .await;
                }
            }
            Stop::ReadError(message) => {
                kill_and_wait(&mut child).await;
                if !parser.terminal_emitted() {
                    let _ = events
                        .send(StreamEvent::Failed {
                            run_id: run_id.clone(),
                            message: format!("Failed to read OpenCode output: {message}"),
                        })
                        .await;
                }
            }
            Stop::ReceiverClosed => {
                kill_and_wait(&mut child).await;
            }
            Stop::Eof => {
                let waited = tokio::select! {
                    biased;
                    _ = &mut cancel_rx => WaitOutcome::Cancelled,
                    _ = &mut deadline => WaitOutcome::TimedOut,
                    status = child.wait() => WaitOutcome::Exited(status),
                };
                match waited {
                    WaitOutcome::Cancelled => {
                        kill_and_wait(&mut child).await;
                        if !parser.terminal_emitted() {
                            let _ = events
                                .send(StreamEvent::Failed {
                                    run_id: run_id.clone(),
                                    message: "Run cancelled by user".to_string(),
                                })
                                .await;
                        }
                    }
                    WaitOutcome::TimedOut => {
                        kill_and_wait(&mut child).await;
                        if !parser.terminal_emitted() {
                            let _ = events
                                .send(StreamEvent::Failed {
                                    run_id: run_id.clone(),
                                    message: format!("Run timed out after {timeout_secs}s"),
                                })
                                .await;
                        }
                    }
                    WaitOutcome::Exited(Ok(status)) => exit_status = Some(status),
                    WaitOutcome::Exited(Err(err)) => {
                        let _ = events
                            .send(StreamEvent::Failed {
                                run_id: run_id.clone(),
                                message: format!("Failed to wait for OpenCode: {err}"),
                            })
                            .await;
                    }
                }
            }
        }

        finish_stderr(stderr_task).await;

        if let Some(status) = exit_status {
            if !parser.terminal_emitted() {
                if status.success() {
                    let _ = events
                        .send(StreamEvent::Finished {
                            run_id: run_id.clone(),
                            full_text: parser.accumulated_text().to_string(),
                            cost_usd: parser.total_cost(),
                        })
                        .await;
                } else {
                    let code = status
                        .code()
                        .map(|code| code.to_string())
                        .unwrap_or_else(|| "unknown".to_string());
                    let tail = stderr_summary(&stderr_tail);
                    let message = if tail.is_empty() {
                        format!("OpenCode exited with code {code}")
                    } else {
                        format!("OpenCode exited with code {code}: {tail}")
                    };
                    let _ = events
                        .send(StreamEvent::Failed {
                            run_id: run_id.clone(),
                            message,
                        })
                        .await;
                }
            }
        }

        Ok(())
    }

    async fn cancel(&self, run_id: &str) -> Result<(), HarnessError> {
        let entry = {
            let mut runs = lock_runs(&self.runs);
            runs.remove(run_id)
        };
        match entry {
            Some(entry) => {
                let _ = entry.cancel.send(());
                Ok(())
            }
            None => Err(HarnessError::RunNotFound(run_id.to_string())),
        }
    }
}

impl OpenCodeHarness {
    /// Kills every active run and its process tree. Used when the app exits.
    pub fn kill_all(&self) {
        let entries: Vec<RunEntry> = {
            let mut runs = lock_runs(&self.runs);
            runs.drain().map(|(_, entry)| entry).collect()
        };
        for entry in entries {
            let pid = entry.pid.load(Ordering::SeqCst);
            if pid != 0 {
                kill_process_tree(pid);
            }
            let _ = entry.cancel.send(());
        }
    }
}

enum Stop {
    Eof,
    Cancelled,
    TimedOut,
    ReadError(String),
    ReceiverClosed,
}

enum WaitOutcome {
    Cancelled,
    TimedOut,
    Exited(std::io::Result<std::process::ExitStatus>),
}

struct RunGuard {
    runs: RunMap,
    run_id: String,
}

impl Drop for RunGuard {
    fn drop(&mut self) {
        let mut runs = lock_runs(&self.runs);
        runs.remove(&self.run_id);
    }
}

fn working_dir(request: &RunRequest) -> Option<&str> {
    request
        .working_dir
        .as_deref()
        .map(str::trim)
        .filter(|dir| !dir.is_empty())
}

fn lock_runs(runs: &Mutex<HashMap<String, RunEntry>>) -> MutexGuard<'_, HashMap<String, RunEntry>> {
    runs.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn lock_tail(tail: &Mutex<VecDeque<String>>) -> MutexGuard<'_, VecDeque<String>> {
    tail.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

async fn kill_and_wait(child: &mut Child) {
    if let Some(pid) = child.id() {
        kill_process_tree(pid);
    }
    let _ = child.start_kill();
    let _ = tokio::time::timeout(KILL_WAIT, child.wait()).await;
}

fn spawn_stderr_reader(
    stderr: tokio::process::ChildStderr,
    tail: Arc<Mutex<VecDeque<String>>>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        loop {
            match lines.next_line().await {
                Ok(Some(line)) => {
                    tracing::debug!(target: "xmax_harness::opencode", "stderr: {line}");
                    let mut tail = lock_tail(&tail);
                    if tail.len() == STDERR_TAIL_LINES {
                        tail.pop_front();
                    }
                    tail.push_back(line);
                }
                Ok(None) => break,
                Err(err) => {
                    tracing::debug!(target: "xmax_harness::opencode", error = %err, "stderr read failed");
                    break;
                }
            }
        }
    })
}

async fn finish_stderr(task: Option<tokio::task::JoinHandle<()>>) {
    if let Some(mut task) = task {
        if tokio::time::timeout(Duration::from_secs(1), &mut task)
            .await
            .is_err()
        {
            task.abort();
        }
    }
}

fn stderr_summary(tail: &Arc<Mutex<VecDeque<String>>>) -> String {
    let tail = lock_tail(tail);
    let joined = tail
        .iter()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" | ");
    truncate_chars(&joined, STDERR_SUMMARY_CHARS)
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Turns OpenCode `--format json` NDJSON lines into `StreamEvent`s.
/// Text parts arrive complete (not token deltas), so each new part is emitted
/// as a `TextDelta`; repeated updates of the same part emit only the suffix.
/// Non-JSON lines and unknown event types are logged and skipped.
pub struct OpenCodeStreamParser {
    run_id: String,
    accumulated: String,
    text_parts: HashMap<String, usize>,
    session_id: Option<String>,
    terminal: bool,
    invalid_lines: usize,
    unknown_events: usize,
    total_cost: Option<f64>,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,
}

impl OpenCodeStreamParser {
    pub fn new(run_id: impl Into<String>) -> Self {
        Self {
            run_id: run_id.into(),
            accumulated: String::new(),
            text_parts: HashMap::new(),
            session_id: None,
            terminal: false,
            invalid_lines: 0,
            unknown_events: 0,
            total_cost: None,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
        }
    }

    pub fn accumulated_text(&self) -> &str {
        &self.accumulated
    }

    pub fn terminal_emitted(&self) -> bool {
        self.terminal
    }

    pub fn invalid_lines(&self) -> usize {
        self.invalid_lines
    }

    pub fn unknown_events(&self) -> usize {
        self.unknown_events
    }

    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    pub fn total_cost(&self) -> Option<f64> {
        self.total_cost
    }

    pub fn parse_line(&mut self, line: &str) -> Vec<StreamEvent> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        let value: Value = match serde_json::from_str(trimmed) {
            Ok(value) => value,
            Err(err) => {
                self.invalid_lines += 1;
                tracing::warn!(target: "xmax_harness::opencode", error = %err, "ignoring non-JSON line from opencode");
                return Vec::new();
            }
        };
        let mut out = Vec::new();
        self.capture_session(&value, &mut out);
        match value.get("type").and_then(Value::as_str) {
            Some("step_start") => {}
            Some("text") => self.handle_text(&value, &mut out),
            Some("tool_use") => self.handle_tool_use(&value, &mut out),
            Some("step_finish") => self.handle_step_finish(&value, &mut out),
            Some("error") => self.handle_error(&value, &mut out),
            Some("reasoning") | Some("thinking") => {}
            Some(other) => {
                self.unknown_events += 1;
                tracing::debug!(target: "xmax_harness::opencode", event_type = other, "ignoring unknown opencode event");
            }
            None => {
                self.unknown_events += 1;
                tracing::debug!(target: "xmax_harness::opencode", "ignoring opencode event without type");
            }
        }
        out
    }

    fn capture_session(&mut self, value: &Value, out: &mut Vec<StreamEvent>) {
        let Some(id) = value
            .get("sessionID")
            .and_then(Value::as_str)
            .filter(|id| !id.trim().is_empty())
        else {
            return;
        };
        if self.session_id.as_deref() == Some(id) {
            return;
        }
        self.session_id = Some(id.to_string());
        out.push(StreamEvent::SessionStarted {
            run_id: self.run_id.clone(),
            harness_session_id: id.to_string(),
        });
    }

    fn handle_text(&mut self, value: &Value, out: &mut Vec<StreamEvent>) {
        let Some(part) = value.get("part") else {
            return;
        };
        let Some(text) = part.get("text").and_then(Value::as_str) else {
            return;
        };
        if text.is_empty() {
            return;
        }
        let part_id = part
            .get("id")
            .or_else(|| part.get("partID"))
            .and_then(Value::as_str)
            .unwrap_or("text")
            .to_string();
        match self.text_parts.get(&part_id).copied() {
            Some(previous_len) => {
                if text.len() > previous_len && text.is_char_boundary(previous_len) {
                    let suffix = &text[previous_len..];
                    self.text_parts.insert(part_id, text.len());
                    self.accumulated.push_str(suffix);
                    out.push(StreamEvent::TextDelta {
                        run_id: self.run_id.clone(),
                        text: suffix.to_string(),
                    });
                }
            }
            None => {
                let prefix = if self.accumulated.is_empty() { "" } else { "\n\n" };
                self.text_parts.insert(part_id, text.len());
                self.accumulated.push_str(prefix);
                self.accumulated.push_str(text);
                out.push(StreamEvent::TextDelta {
                    run_id: self.run_id.clone(),
                    text: format!("{prefix}{text}"),
                });
            }
        }
    }

    fn handle_tool_use(&mut self, value: &Value, out: &mut Vec<StreamEvent>) {
        let Some(part) = value.get("part") else {
            return;
        };
        let name = part
            .get("tool")
            .and_then(Value::as_str)
            .unwrap_or("tool")
            .to_string();
        let state = part.get("state");
        let status = state
            .and_then(|state| state.get("status"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let detail = summarize_tool_state(state);
        if status == "error" || status == "denied" {
            let reason = state
                .and_then(|state| state.get("error").or_else(|| state.get("output")))
                .and_then(value_text)
                .filter(|text| !text.trim().is_empty())
                .unwrap_or_else(|| "Tool failed".to_string());
            if reason.contains(PERMISSION_REJECTED_MARKER) {
                let input = state
                    .and_then(|state| state.get("input"))
                    .cloned()
                    .unwrap_or(Value::Null);
                let detail = tool_target(&name, &input)
                    .map(|target| truncate_chars(&target, MAX_TOOL_DETAIL_CHARS))
                    .unwrap_or_else(|| name.clone());
                let diff = edit_preview(&name, &input);
                let request_id = part
                    .get("id")
                    .or_else(|| part.get("partID"))
                    .and_then(Value::as_str)
                    .unwrap_or("permission")
                    .to_string();
                out.push(StreamEvent::PermissionRequest {
                    run_id: self.run_id.clone(),
                    request_id,
                    tool: name,
                    detail,
                    input,
                    diff,
                    blocked: true,
                    auto_approved: false,
                });
                return;
            }
            out.push(StreamEvent::ToolDenied {
                run_id: self.run_id.clone(),
                name,
                reason: truncate_chars(&reason, MAX_TOOL_DETAIL_CHARS),
            });
            return;
        }
        out.push(StreamEvent::ToolCall {
            run_id: self.run_id.clone(),
            name,
            detail,
        });
    }

    fn handle_step_finish(&mut self, value: &Value, out: &mut Vec<StreamEvent>) {
        let Some(part) = value.get("part") else {
            return;
        };
        let mut has_usage = false;
        if let Some(cost) = part.get("cost").and_then(Value::as_f64) {
            self.total_cost = Some(self.total_cost.unwrap_or(0.0) + cost);
            has_usage = true;
        }
        if let Some(tokens) = part.get("tokens") {
            let input = tokens.get("input").and_then(Value::as_u64);
            let output = tokens.get("output").and_then(Value::as_u64);
            let reasoning = tokens.get("reasoning").and_then(Value::as_u64);
            let cache_read = tokens.pointer("/cache/read").and_then(Value::as_u64);
            let cache_write = tokens.pointer("/cache/write").and_then(Value::as_u64);
            if input.is_some() || output.is_some() || reasoning.is_some() || cache_read.is_some() || cache_write.is_some() {
                self.input_tokens += input.unwrap_or(0);
                self.output_tokens += output.unwrap_or(0) + reasoning.unwrap_or(0);
                self.cache_read_tokens += cache_read.unwrap_or(0);
                self.cache_write_tokens += cache_write.unwrap_or(0);
                has_usage = true;
            }
        }
        if has_usage {
            out.push(StreamEvent::Usage {
                run_id: self.run_id.clone(),
                input_tokens: self.input_tokens,
                output_tokens: self.output_tokens,
                cache_read_tokens: self.cache_read_tokens,
                cache_write_tokens: self.cache_write_tokens,
                cost_usd: self.total_cost,
            });
        }
    }

    fn handle_error(&mut self, value: &Value, out: &mut Vec<StreamEvent>) {
        let message = value
            .get("error")
            .and_then(|error| {
                error
                    .get("message")
                    .and_then(Value::as_str)
                    .or_else(|| error.as_str())
            })
            .or_else(|| value.get("message").and_then(Value::as_str))
            .unwrap_or("OpenCode reported an error")
            .to_string();
        self.terminal = true;
        out.push(StreamEvent::Failed {
            run_id: self.run_id.clone(),
            message,
        });
    }
}

fn value_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Object(map) => map
            .get("message")
            .or_else(|| map.get("text"))
            .and_then(Value::as_str)
            .map(str::to_string),
        _ => None,
    }
}

fn summarize_tool_state(state: Option<&Value>) -> String {
    let Some(state) = state else {
        return String::new();
    };
    let input = state.get("input");
    let candidate = input.and_then(|input| {
        ["command", "path", "filePath", "file_path", "pattern", "url", "query", "description"]
            .iter()
            .find_map(|key| {
                input
                    .get(*key)
                    .and_then(Value::as_str)
                    .filter(|text| !text.trim().is_empty())
            })
    });
    let raw = match candidate {
        Some(text) => text.to_string(),
        None => match input {
            Some(Value::Null) | None => state
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            Some(other) => serde_json::to_string(other).unwrap_or_default(),
        },
    };
    truncate_chars(&raw, MAX_TOOL_DETAIL_CHARS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Instant;

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    const REAL_TEXT_STREAM: &str = r#"{"type":"step_start","timestamp":1798379190975,"sessionID":"ses_abc","part":{"id":"prt_1","sessionID":"ses_abc","messageID":"msg_1","type":"step-start"}}
{"type":"text","timestamp":1798379191077,"sessionID":"ses_abc","part":{"id":"prt_2","sessionID":"ses_abc","messageID":"msg_1","type":"text","text":"pong","time":{"start":1798379191036,"end":1798379191077}}}
{"type":"step_finish","timestamp":1798379191080,"sessionID":"ses_abc","part":{"id":"prt_3","sessionID":"ses_abc","messageID":"msg_1","type":"step-finish","reason":"stop","cost":0,"tokens":{"input":32129,"output":3,"reasoning":20,"cache":{"read":1792,"write":0}}}}
"#;

    const REAL_TOOL_STREAM: &str = r#"{"type":"step_start","timestamp":1798379204000,"sessionID":"ses_tool","part":{"id":"prt_a","type":"step-start"}}
{"type":"tool_use","timestamp":1798379204851,"sessionID":"ses_tool","part":{"partID":"prt_b","sessionID":"ses_tool","messageID":"msg_2","type":"tool","id":"call_1","tool":"read","state":{"status":"completed","input":{"path":"note.txt"},"output":"Read file note.txt","title":"read"}}}
{"type":"step_finish","timestamp":1798379204900,"sessionID":"ses_tool","part":{"id":"prt_c","type":"step-finish","reason":"tool-calls","cost":0.0012,"tokens":{"input":100,"output":10,"reasoning":0,"cache":{"read":50,"write":5}}}}
{"type":"step_start","timestamp":1798379205000,"sessionID":"ses_tool","part":{"id":"prt_d","type":"step-start"}}
{"type":"text","timestamp":1798379205100,"sessionID":"ses_tool","part":{"id":"prt_e","type":"text","text":"hello"}}
{"type":"step_finish","timestamp":1798379205200,"sessionID":"ses_tool","part":{"id":"prt_f","type":"step-finish","reason":"stop","cost":0.0008,"tokens":{"input":20,"output":3,"reasoning":2,"cache":{"read":10,"write":0}}}}
"#;

    const ERROR_STREAM: &str = r#"{"type":"error","timestamp":1798379261403,"sessionID":"ses_err","error":{"type":"provider.no-route","message":"Model unavailable: nope/nope"}}"#;

    const NOISY_STREAM: &str = r#"not json at all
{"type":"mystery","payload":{"x":1}}
{"type":"reasoning","sessionID":"ses_noisy","part":{"id":"prt_r","type":"reasoning","text":"thinking"}}
{"type":"text","sessionID":"ses_noisy","part":{"id":"prt_t","type":"text","text":"ok"}}
"#;

    enum Step {
        Emit(&'static str),
        SleepSecs(u32),
        Marker(&'static str),
        Stderr(&'static str),
        Exit(u32),
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "xmax-opencode-test-{}-{}-{name}",
            std::process::id(),
            TEST_COUNTER.fetch_add(1, Ordering::SeqCst)
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn write_fake_cli(dir: &Path, steps: &[Step]) -> PathBuf {
        let mut body = String::new();
        #[cfg(windows)]
        {
            body.push_str("@echo off\r\n");
            body.push_str("echo %* > \"%~dp0args.txt\"\r\n");
            body.push_str("echo %CD% > \"%~dp0cwd.txt\"\r\n");
            body.push_str("echo %OPENCODE_CONFIG_CONTENT% > \"%~dp0env.txt\"\r\n");
        }
        #[cfg(not(windows))]
        {
            body.push_str("#!/bin/sh\n");
            body.push_str("DIR=\"$(dirname \"$0\")\"\n");
            body.push_str("printf '%s\\n' \"$*\" > \"$DIR/args.txt\"\n");
            body.push_str("pwd > \"$DIR/cwd.txt\"\n");
            body.push_str("printf '%s\\n' \"$OPENCODE_CONFIG_CONTENT\" > \"$DIR/env.txt\"\n");
        }
        for (index, step) in steps.iter().enumerate() {
            match step {
                Step::Emit(content) => {
                    let file_name = format!("part{index}.ndjson");
                    fs::write(dir.join(&file_name), content).expect("write ndjson part");
                    #[cfg(windows)]
                    body.push_str(&format!("type \"%~dp0{file_name}\"\r\n"));
                    #[cfg(not(windows))]
                    body.push_str(&format!("cat \"$DIR/{file_name}\"\n"));
                }
                Step::SleepSecs(secs) => {
                    #[cfg(windows)]
                    body.push_str(&format!("ping -n {} 127.0.0.1 >nul\r\n", secs + 1));
                    #[cfg(not(windows))]
                    body.push_str(&format!("sleep {secs}\n"));
                }
                Step::Marker(name) => {
                    #[cfg(windows)]
                    body.push_str(&format!("echo done > \"%~dp0{name}\"\r\n"));
                    #[cfg(not(windows))]
                    body.push_str(&format!("echo done > \"$DIR/{name}\"\n"));
                }
                Step::Stderr(text) => {
                    #[cfg(windows)]
                    body.push_str(&format!("echo {text} 1>&2\r\n"));
                    #[cfg(not(windows))]
                    body.push_str(&format!("echo {text} 1>&2\n"));
                }
                Step::Exit(code) => {
                    #[cfg(windows)]
                    body.push_str(&format!("exit /b {code}\r\n"));
                    #[cfg(not(windows))]
                    body.push_str(&format!("exit {code}\n"));
                }
            }
        }
        #[cfg(windows)]
        let path = dir.join("fake-opencode.cmd");
        #[cfg(not(windows))]
        let path = dir.join("fake-opencode.sh");
        fs::write(&path, body).expect("write fake cli");
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&path).expect("meta").permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&path, perms).expect("chmod");
        }
        path
    }

    fn harness_for(dir: &Path, steps: &[Step]) -> OpenCodeHarness {
        let path = write_fake_cli(dir, steps);
        OpenCodeHarness::with_options(OpenCodeOptions {
            binary: path.to_string_lossy().to_string(),
        })
    }

    fn request(run_id: &str, prompt: &str, model: &str, timeout_secs: u64) -> RunRequest {
        RunRequest {
            run_id: run_id.to_string(),
            session_id: "session-1".to_string(),
            prompt: prompt.to_string(),
            model_id: model.to_string(),
            working_dir: None,
            timeout_secs,
            resume_session_id: None,
            plan_mode: false,
            attachments: Vec::new(),
            auto_approve: false,
        }
    }

    async fn collect(harness: &OpenCodeHarness, request: RunRequest) -> Vec<StreamEvent> {
        let (tx, mut rx) = mpsc::channel(64);
        let run = harness.run(request, tx);
        let collect = async {
            let mut events = Vec::new();
            while let Some(event) = rx.recv().await {
                events.push(event);
            }
            events
        };
        let (result, events) = tokio::join!(run, collect);
        result.expect("run should not fail");
        events
    }

    #[test]
    fn parser_emits_session_text_usage_and_finished_cost() {
        let mut parser = OpenCodeStreamParser::new("run-1");
        let mut events = Vec::new();
        for line in REAL_TEXT_STREAM.lines() {
            events.extend(parser.parse_line(line));
        }
        assert!(!parser.terminal_emitted());
        assert_eq!(parser.session_id(), Some("ses_abc"));
        assert_eq!(parser.accumulated_text(), "pong");
        assert_eq!(parser.total_cost(), Some(0.0));
        assert!(events.iter().any(|event| matches!(
            event,
            StreamEvent::SessionStarted { harness_session_id, .. } if harness_session_id == "ses_abc"
        )));
        assert!(events.iter().any(|event| matches!(
            event,
            StreamEvent::TextDelta { text, .. } if text == "pong"
        )));
        let usage = events
            .iter()
            .find_map(|event| match event {
                StreamEvent::Usage {
                    input_tokens,
                    output_tokens,
                    cache_read_tokens,
                    cache_write_tokens,
                    cost_usd,
                    ..
                } => Some((*input_tokens, *output_tokens, *cache_read_tokens, *cache_write_tokens, *cost_usd)),
                _ => None,
            })
            .expect("usage event");
        assert_eq!(usage, (32129, 23, 1792, 0, Some(0.0)));
    }

    #[test]
    fn parser_handles_tool_use_and_accumulates_multi_step_usage() {
        let mut parser = OpenCodeStreamParser::new("run-2");
        let mut events = Vec::new();
        for line in REAL_TOOL_STREAM.lines() {
            events.extend(parser.parse_line(line));
        }
        assert_eq!(parser.accumulated_text(), "hello");
        assert_eq!(parser.total_cost(), Some(0.002));
        let tool = events
            .iter()
            .find_map(|event| match event {
                StreamEvent::ToolCall { name, detail, .. } => Some((name.clone(), detail.clone())),
                _ => None,
            })
            .expect("tool call event");
        assert_eq!(tool, ("read".to_string(), "note.txt".to_string()));
        let usages: Vec<(u64, u64, u64, u64, Option<f64>)> = events
            .iter()
            .filter_map(|event| match event {
                StreamEvent::Usage {
                    input_tokens,
                    output_tokens,
                    cache_read_tokens,
                    cache_write_tokens,
                    cost_usd,
                    ..
                } => Some((*input_tokens, *output_tokens, *cache_read_tokens, *cache_write_tokens, *cost_usd)),
                _ => None,
            })
            .collect();
        assert_eq!(usages.len(), 2);
        assert_eq!(usages[0], (100, 10, 50, 5, Some(0.0012)));
        assert_eq!(usages[1], (120, 15, 60, 5, Some(0.002)));
    }

    #[test]
    fn parser_reports_error_event_and_ignores_unknown_and_invalid_lines() {
        let mut parser = OpenCodeStreamParser::new("run-3");
        let events: Vec<StreamEvent> = ERROR_STREAM
            .lines()
            .flat_map(|line| parser.parse_line(line))
            .collect();
        assert!(parser.terminal_emitted());
        assert!(events.iter().any(|event| matches!(
            event,
            StreamEvent::Failed { message, .. } if message.contains("Model unavailable")
        )));

        let mut noisy = OpenCodeStreamParser::new("run-4");
        let events: Vec<StreamEvent> = NOISY_STREAM
            .lines()
            .flat_map(|line| noisy.parse_line(line))
            .collect();
        assert_eq!(noisy.invalid_lines(), 1);
        assert_eq!(noisy.unknown_events(), 1);
        assert_eq!(noisy.accumulated_text(), "ok");
        assert!(events.iter().any(|event| matches!(event, StreamEvent::TextDelta { text, .. } if text == "ok")));
    }

    #[test]
    fn parser_emits_only_suffix_when_same_part_grows() {
        let mut parser = OpenCodeStreamParser::new("run-5");
        let first = r#"{"type":"text","sessionID":"s","part":{"id":"p1","type":"text","text":"Hel"}}"#;
        let second = r#"{"type":"text","sessionID":"s","part":{"id":"p1","type":"text","text":"Hello"}}"#;
        let third = r#"{"type":"text","sessionID":"s","part":{"id":"p2","type":"text","text":"world"}}"#;
        let mut events = parser.parse_line(first);
        events.extend(parser.parse_line(second));
        events.extend(parser.parse_line(third));
        let deltas: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                StreamEvent::TextDelta { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(deltas, vec!["Hel", "lo", "\n\nworld"]);
        assert_eq!(parser.accumulated_text(), "Hello\n\nworld");
    }

    #[tokio::test]
    async fn run_streams_text_usage_and_finishes_with_cost() {
        let dir = temp_dir("run");
        let harness = harness_for(
            &dir,
            &[
                Step::Emit(REAL_TOOL_STREAM),
                Step::Exit(0),
            ],
        );
        let events = collect(&harness, request("run-1", "read note.txt", "opencode/big-pickle", 30)).await;
        assert!(matches!(events.first(), Some(StreamEvent::Started { .. })));
        assert!(events.iter().any(|event| matches!(event, StreamEvent::SessionStarted { harness_session_id, .. } if harness_session_id == "ses_tool")));
        assert!(events.iter().any(|event| matches!(event, StreamEvent::ToolCall { name, .. } if name == "read")));
        assert!(events.iter().any(|event| matches!(event, StreamEvent::Usage { .. })));
        let finished = events
            .iter()
            .find_map(|event| match event {
                StreamEvent::Finished { full_text, cost_usd, .. } => Some((full_text.clone(), *cost_usd)),
                _ => None,
            })
            .expect("finished event");
        assert_eq!(finished.0, "hello");
        assert_eq!(finished.1, Some(0.002));

        let args = fs::read_to_string(dir.join("args.txt")).expect("args file");
        assert!(args.contains("run --standalone --format json -m opencode/big-pickle -- \"read note.txt\""), "args: {args}");
        fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn run_passes_plan_resume_and_attachments() {
        let dir = temp_dir("extras");
        let harness = harness_for(&dir, &[Step::Emit(REAL_TEXT_STREAM), Step::Exit(0)]);
        let mut req = request("run-2", "- dash prompt", "opencode/big-pickle", 30);
        req.plan_mode = true;
        req.resume_session_id = Some("ses_abc".to_string());
        req.attachments = vec!["C:\\work\\proj\\note.txt".to_string(), "C:\\work\\proj\\b.txt".to_string()];
        let events = collect(&harness, req).await;
        assert!(events.iter().any(|event| matches!(event, StreamEvent::Finished { .. })));
        let args = fs::read_to_string(dir.join("args.txt")).expect("args file");
        assert!(args.contains("--agent plan"), "args: {args}");
        assert!(args.contains("-s ses_abc"), "args: {args}");
        assert!(args.contains("--file C:\\work\\proj\\note.txt"), "args: {args}");
        assert!(args.contains("--file C:\\work\\proj\\b.txt"), "args: {args}");
        assert!(args.contains("-- \"- dash prompt\""), "args: {args}");
        fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn run_reports_error_event_as_failed() {
        let dir = temp_dir("error");
        let harness = harness_for(&dir, &[Step::Emit(ERROR_STREAM), Step::Exit(1)]);
        let events = collect(&harness, request("run-3", "hi", "nope/nope", 30)).await;
        let failed: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                StreamEvent::Failed { message, .. } => Some(message.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(failed.len(), 1, "error event must not be duplicated by exit code");
        assert!(failed[0].contains("Model unavailable"));
        fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn run_fails_cleanly_on_nonzero_exit_without_terminal_event() {
        let dir = temp_dir("exit");
        let harness = harness_for(&dir, &[Step::Stderr("boom happened"), Step::Exit(3)]);
        let events = collect(&harness, request("run-4", "hi", "m", 30)).await;
        assert!(events.iter().any(|event| matches!(
            event,
            StreamEvent::Failed { message, .. } if message.contains("code 3") && message.contains("boom happened")
        )));
        fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn cancel_kills_the_process_and_reports_cancelled() {
        let dir = temp_dir("cancel");
        let harness = harness_for(
            &dir,
            &[
                Step::Emit(REAL_TEXT_STREAM),
                Step::SleepSecs(10),
                Step::Marker("finished.txt"),
                Step::Exit(0),
            ],
        );
        let (tx, mut rx) = mpsc::channel(64);
        let harness = Arc::new(harness);
        let runner = {
            let harness = Arc::clone(&harness);
            tokio::spawn(async move { harness.run(request("run-5", "slow", "m", 30), tx).await })
        };
        let started = Instant::now();
        let mut saw_started = false;
        while let Some(event) = rx.recv().await {
            if matches!(event, StreamEvent::Started { .. }) {
                saw_started = true;
                break;
            }
        }
        assert!(saw_started);
        tokio::time::sleep(Duration::from_millis(300)).await;
        harness.cancel("run-5").await.expect("cancel");
        let mut failed = None;
        while let Some(event) = rx.recv().await {
            if let StreamEvent::Failed { message, .. } = event {
                failed = Some(message);
            }
        }
        runner.await.expect("runner join").expect("run result");
        assert!(failed.unwrap_or_default().contains("cancelled"));
        assert!(started.elapsed() < Duration::from_secs(8), "cancel must not wait for the sleep");
        assert!(!dir.join("finished.txt").exists(), "process must be killed");
        fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn timeout_kills_the_process_and_reports_timeout() {
        let dir = temp_dir("timeout");
        let harness = harness_for(
            &dir,
            &[
                Step::Emit(REAL_TEXT_STREAM),
                Step::SleepSecs(10),
                Step::Marker("finished.txt"),
                Step::Exit(0),
            ],
        );
        let started = Instant::now();
        let events = collect(&harness, request("run-6", "slow", "m", 1)).await;
        assert!(started.elapsed() < Duration::from_secs(8));
        assert!(events.iter().any(|event| matches!(
            event,
            StreamEvent::Failed { message, .. } if message.contains("timed out")
        )));
        assert!(!dir.join("finished.txt").exists());
        fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn missing_binary_reports_cli_not_found() {
        let harness = OpenCodeHarness::with_options(OpenCodeOptions {
            binary: "definitely-not-opencode-xmax".to_string(),
        });
        let (tx, _rx) = mpsc::channel(8);
        let err = harness
            .run(request("run-7", "hi", "m", 30), tx)
            .await
            .expect_err("missing cli must fail");
        assert!(matches!(err, HarnessError::CliNotFound { .. }));
        assert!(!harness.is_available().await);
    }

    const AUTO_REJECTED_WRITE: &str = r#"{"type":"tool_use","timestamp":1798382998792,"sessionID":"ses_perm","part":{"partID":"prt_1","sessionID":"ses_perm","messageID":"msg_1","type":"tool","id":"call_write_1","tool":"write","state":{"status":"error","input":{"path":"C:\\work\\hello.txt","content":"hi from opencode"},"error":"This non-interactive run cannot ask the user for permission, so the request was rejected. Continue without this action."}}}"#;

    const AUTO_REJECTED_EDIT: &str = r#"{"type":"tool_use","timestamp":1798382998792,"sessionID":"ses_perm","part":{"partID":"prt_2","sessionID":"ses_perm","messageID":"msg_1","type":"tool","id":"call_edit_1","tool":"edit","state":{"status":"error","input":{"path":"note.txt","oldString":"line two","newString":"line TWO"},"error":"This non-interactive run cannot ask the user for permission, so the request was rejected. Continue without this action."}}}"#;

    const AUTO_REJECTED_SHELL: &str = r#"{"type":"tool_use","timestamp":1798382998792,"sessionID":"ses_perm","part":{"partID":"prt_3","sessionID":"ses_perm","messageID":"msg_1","type":"tool","id":"call_shell_1","tool":"shell","state":{"status":"error","input":{"command":"echo hello-from-shell"},"error":"This non-interactive run cannot ask the user for permission, so the request was rejected. Continue without this action."}}}"#;

    #[test]
    fn parser_turns_auto_rejected_tools_into_blocked_permission_requests() {
        let mut parser = OpenCodeStreamParser::new("run-perm");
        let write_events = parser.parse_line(AUTO_REJECTED_WRITE);
        let request = write_events
            .iter()
            .find_map(|event| match event {
                StreamEvent::PermissionRequest { request_id, tool, detail, diff, blocked, auto_approved, .. } => {
                    Some((request_id, tool, detail, diff, blocked, auto_approved))
                }
                _ => None,
            })
            .expect("write permission request");
        assert_eq!(request.0, "call_write_1");
        assert_eq!(request.1, "write");
        assert_eq!(request.2, "C:\\work\\hello.txt");
        assert_eq!(request.3.as_deref(), Some("+ hi from opencode"));
        assert!(*request.4);
        assert!(!*request.5);

        let edit_events = parser.parse_line(AUTO_REJECTED_EDIT);
        let edit = edit_events
            .iter()
            .find_map(|event| match event {
                StreamEvent::PermissionRequest { tool, detail, diff, blocked, .. } => {
                    Some((tool, detail, diff, blocked))
                }
                _ => None,
            })
            .expect("edit permission request");
        assert_eq!(edit.0, "edit");
        assert_eq!(edit.1, "note.txt");
        assert_eq!(edit.2.as_deref(), Some("- line two\n+ line TWO"));
        assert!(*edit.3);

        let shell_events = parser.parse_line(AUTO_REJECTED_SHELL);
        let shell = shell_events
            .iter()
            .find_map(|event| match event {
                StreamEvent::PermissionRequest { tool, detail, diff, blocked, .. } => {
                    Some((tool, detail, diff, blocked))
                }
                _ => None,
            })
            .expect("shell permission request");
        assert_eq!(shell.0, "shell");
        assert_eq!(shell.1, "echo hello-from-shell");
        assert!(shell.2.is_none());
        assert!(*shell.3);
    }

    #[tokio::test]
    async fn guarded_runs_pass_ask_config_and_auto_runs_pass_auto_flag() {
        let dir = temp_dir("guard");
        let harness = harness_for(&dir, &[Step::Emit(REAL_TEXT_STREAM)]);
        let events = collect(&harness, request("run-guard", "hello", "m", 30)).await;
        assert!(events.iter().any(|event| matches!(event, StreamEvent::Finished { .. })));
        let args = fs::read_to_string(dir.join("args.txt")).expect("args file");
        assert!(!args.contains("--auto"), "guarded run must not auto-approve: {args}");
        let env = fs::read_to_string(dir.join("env.txt")).expect("env file");
        assert!(env.contains("\"effect\":\"ask\""), "env: {env}");
        assert!(env.contains("\"action\":\"shell\""), "env: {env}");
        assert!(env.contains("\"action\":\"edit\""), "env: {env}");

        let dir2 = temp_dir("auto");
        let harness2 = harness_for(&dir2, &[Step::Emit(REAL_TEXT_STREAM)]);
        let mut req = request("run-auto", "hello", "m", 30);
        req.auto_approve = true;
        let events = collect(&harness2, req).await;
        assert!(events.iter().any(|event| matches!(event, StreamEvent::Finished { .. })));
        let args = fs::read_to_string(dir2.join("args.txt")).expect("args file");
        assert!(args.contains("--auto"), "approved continuation must pass --auto: {args}");
        let env = fs::read_to_string(dir2.join("env.txt")).expect("env file");
        assert!(!env.contains("effect"), "auto run must not force ask rules: {env}");

        fs::remove_dir_all(&dir).ok();
        fs::remove_dir_all(&dir2).ok();
    }
}
