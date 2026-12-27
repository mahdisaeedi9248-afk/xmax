use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{mpsc, oneshot};

use xmax_core::{
    edit_preview, kill_process_tree, resolve_binary, tool_target, Config, HarnessError, RunRequest,
    Secret, StreamEvent, DEFAULT_TIMEOUT_SECS,
};

use crate::Harness;

pub const HARNESS_ID: &str = "claude-code";
pub const DISPLAY_NAME: &str = "Claude Code";
pub const DEFAULT_BINARY: &str = "claude";
pub const DEFAULT_MAX_TURNS: u32 = 25;
pub const MAX_TOOL_DETAIL_CHARS: usize = 160;

const STDERR_TAIL_LINES: usize = 20;
const STDERR_SUMMARY_CHARS: usize = 300;
const KILL_WAIT: Duration = Duration::from_secs(5);
const EXIT_AFTER_RESULT_WAIT: Duration = Duration::from_secs(3);
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone)]
pub struct ClaudeCodeOptions {
    pub binary: String,
    pub api_key: Option<Secret>,
    pub allowed_tools: Vec<String>,
    pub max_turns: Option<u32>,
}

impl Default for ClaudeCodeOptions {
    fn default() -> Self {
        Self {
            binary: DEFAULT_BINARY.to_string(),
            api_key: None,
            allowed_tools: Vec::new(),
            max_turns: Some(DEFAULT_MAX_TURNS),
        }
    }
}

type RunMap = Arc<Mutex<HashMap<String, RunEntry>>>;

struct RunEntry {
    cancel: oneshot::Sender<()>,
    pid: Arc<AtomicU32>,
    decisions: mpsc::UnboundedSender<Decision>,
}

struct Decision {
    request_id: String,
    approved: bool,
}

pub struct ClaudeCodeHarness {
    options: ClaudeCodeOptions,
    api_key: Arc<Mutex<Option<Secret>>>,
    runs: RunMap,
}

impl ClaudeCodeHarness {
    pub fn new(api_key: Option<Secret>) -> Self {
        Self::with_options(ClaudeCodeOptions {
            api_key,
            ..ClaudeCodeOptions::default()
        })
    }

    pub fn from_config(config: &Config) -> Self {
        Self::new(config.anthropic_api_key.clone())
    }

    pub fn with_options(options: ClaudeCodeOptions) -> Self {
        let api_key = Arc::new(Mutex::new(options.api_key.clone()));
        Self {
            options,
            api_key,
            runs: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Replaces the API key used by the next run without restarting the app.
    pub fn set_api_key(&self, key: Option<Secret>) {
        let mut slot = self
            .api_key
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *slot = key;
    }

    fn current_api_key(&self) -> Option<Secret> {
        self.api_key
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn has_api_key(&self) -> bool {
        self.current_api_key()
            .as_ref()
            .is_some_and(|key| !key.is_empty())
    }

    pub fn binary(&self) -> &str {
        &self.options.binary
    }

    fn build_command(&self, request: &RunRequest, api_key: &Secret) -> Command {
        let program = resolve_binary(&self.options.binary)
            .unwrap_or_else(|| PathBuf::from(&self.options.binary));
        let mut cmd = Command::new(program);
        cmd.arg("-p")
            .arg("--input-format")
            .arg("stream-json")
            .arg("--output-format")
            .arg("stream-json")
            .arg("--verbose")
            .arg("--include-partial-messages")
            .arg("--strict-mcp-config")
            .arg("--permission-prompts")
            .arg("host");

        let model = request.model_id.trim();
        if !model.is_empty() {
            cmd.arg("--model").arg(model);
        }
        if let Some(max_turns) = self.options.max_turns {
            cmd.arg("--max-turns").arg(max_turns.to_string());
        }
        if !self.options.allowed_tools.is_empty() {
            cmd.arg("--allowedTools")
                .arg(self.options.allowed_tools.join(","));
        }
        if let Some(dir) = working_dir(request) {
            cmd.current_dir(dir);
        }
        if request.plan_mode {
            cmd.arg("--permission-mode").arg("plan");
        }
        if let Some(resume) = request
            .resume_session_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            cmd.arg("--resume").arg(resume);
        }

        cmd.env("ANTHROPIC_API_KEY", api_key.expose())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd
    }
}

#[async_trait]
impl Harness for ClaudeCodeHarness {
    fn id(&self) -> &'static str {
        HARNESS_ID
    }

    fn display_name(&self) -> &'static str {
        DISPLAY_NAME
    }

    /// Checks that the CLI is installed without spawning it: startup must stay
    /// under one second, and the setup screen runs `--version` lazily.
    async fn is_available(&self) -> bool {
        let found = resolve_binary(&self.options.binary).is_some();
        if !found {
            tracing::debug!(binary = %self.options.binary, "claude cli not found on PATH");
        }
        found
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
        let Some(api_key) = self.current_api_key().filter(|key| !key.is_empty()) else {
            return Err(HarnessError::MissingApiKey {
                harness: DISPLAY_NAME.to_string(),
            });
        };
        if let Some(dir) = working_dir(&request) {
            if !Path::new(dir).is_dir() {
                return Err(HarnessError::InvalidRequest(format!(
                    "working directory does not exist: {dir}"
                )));
            }
        }

        let (cancel_tx, mut cancel_rx) = oneshot::channel::<()>();
        let (decisions_tx, mut decisions_rx) = mpsc::unbounded_channel::<Decision>();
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
                    decisions: decisions_tx,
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

        let mut child = match self.build_command(&request, &api_key).spawn() {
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

        let Some(mut stdin) = child.stdin.take() else {
            let _ = child.start_kill();
            return Err(HarnessError::Spawn {
                harness: DISPLAY_NAME.to_string(),
                message: "stdin pipe was not captured".to_string(),
            });
        };
        let Some(stdout) = child.stdout.take() else {
            let _ = child.start_kill();
            return Err(HarnessError::Spawn {
                harness: DISPLAY_NAME.to_string(),
                message: "stdout pipe was not captured".to_string(),
            });
        };
        let stderr_tail = Arc::new(Mutex::new(VecDeque::new()));
        let stderr_task = child.stderr.take().map(|stderr| {
            spawn_stderr_reader(stderr, Arc::clone(&stderr_tail), api_key.expose().to_string())
        });

        if let Err(err) = write_stdin_line(&mut stdin, &user_message_line(&request.prompt)).await {
            tracing::debug!(target: "xmax_harness::claude_code", error = %err, "failed to write prompt to claude stdin");
        }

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

        let mut parser = ClaudeStreamParser::new(run_id.clone());
        let mut lines = BufReader::new(stdout).lines();
        let mut decisions_open = true;

        let stop = loop {
            tokio::select! {
                biased;
                _ = &mut cancel_rx => break Stop::Cancelled,
                _ = &mut deadline => break Stop::TimedOut,
                decision = decisions_rx.recv(), if decisions_open => {
                    match decision {
                        Some(decision) => {
                            if let Some(input) = parser.take_pending_input(&decision.request_id) {
                                let response = control_response_line(&decision.request_id, decision.approved, &input);
                                if let Err(err) = write_stdin_line(&mut stdin, &response).await {
                                    tracing::debug!(target: "xmax_harness::claude_code", error = %err, "failed to write permission response");
                                }
                                let _ = events
                                    .send(StreamEvent::PermissionResolved {
                                        run_id: run_id.clone(),
                                        request_id: decision.request_id,
                                        approved: decision.approved,
                                        auto: false,
                                        expired: false,
                                    })
                                    .await;
                            }
                        }
                        None => decisions_open = false,
                    }
                }
                line = lines.next_line() => {
                    match line {
                        Ok(Some(line)) => {
                            let parsed = parser.parse_line(&line);
                            let mut receiver_closed = false;
                            for mut event in parsed {
                                if let StreamEvent::PermissionRequest { request_id, auto_approved, .. } = &mut event {
                                    if request.auto_approve {
                                        if let Some(input) = parser.take_pending_input(request_id.as_str()) {
                                            let response = control_response_line(request_id.as_str(), true, &input);
                                            if let Err(err) = write_stdin_line(&mut stdin, &response).await {
                                                tracing::debug!(target: "xmax_harness::claude_code", error = %err, "failed to auto-approve tool call");
                                            }
                                        }
                                        *auto_approved = true;
                                    }
                                }
                                if events.send(event).await.is_err() {
                                    receiver_closed = true;
                                    break;
                                }
                            }
                            for request_id in parser.take_unsupported() {
                                let response = control_error_line(&request_id);
                                let _ = write_stdin_line(&mut stdin, &response).await;
                            }
                            if receiver_closed || events.is_closed() {
                                break Stop::ReceiverClosed;
                            }
                            if parser.terminal_emitted() {
                                break Stop::Terminal;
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
            Stop::Terminal => {
                drop(stdin);
                match tokio::time::timeout(EXIT_AFTER_RESULT_WAIT, child.wait()).await {
                    Ok(Ok(status)) => exit_status = Some(status),
                    _ => kill_and_wait(&mut child).await,
                }
            }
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
                            message: format!("Failed to read Claude Code output: {message}"),
                        })
                        .await;
                }
            }
            Stop::ReceiverClosed => {
                kill_and_wait(&mut child).await;
            }
            Stop::Eof => {
                drop(stdin);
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
                                message: format!("Failed to wait for Claude Code: {err}"),
                            })
                            .await;
                    }
                }
            }
        }

        for request_id in parser.pending_request_ids() {
            let _ = events
                .send(StreamEvent::PermissionResolved {
                    run_id: run_id.clone(),
                    request_id,
                    approved: false,
                    auto: false,
                    expired: true,
                })
                .await;
        }

        finish_stderr(stderr_task).await;

        if let Some(status) = exit_status {
            if !parser.terminal_emitted() {
                if status.success() {
                    let _ = events
                        .send(StreamEvent::Finished {
                            run_id: run_id.clone(),
                            full_text: parser.accumulated_text().to_string(),
                            cost_usd: None,
                        })
                        .await;
                } else {
                    let code = status
                        .code()
                        .map(|code| code.to_string())
                        .unwrap_or_else(|| "unknown".to_string());
                    let tail = stderr_summary(&stderr_tail);
                    let message = if tail.is_empty() {
                        format!("Claude Code exited with code {code}")
                    } else {
                        format!("Claude Code exited with code {code}: {tail}")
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

    async fn resolve_permission(
        &self,
        run_id: &str,
        request_id: &str,
        approved: bool,
    ) -> Result<(), HarnessError> {
        let sender = {
            let runs = lock_runs(&self.runs);
            runs.get(run_id).map(|entry| entry.decisions.clone())
        };
        match sender {
            Some(sender) => sender
                .send(Decision {
                    request_id: request_id.to_string(),
                    approved,
                })
                .map_err(|_| HarnessError::RunNotFound(run_id.to_string())),
            None => Err(HarnessError::RunNotFound(run_id.to_string())),
        }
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

impl ClaudeCodeHarness {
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
    Terminal,
    Cancelled,
    TimedOut,
    ReadError(String),
    ReceiverClosed,
}

async fn write_stdin_line(stdin: &mut ChildStdin, line: &str) -> std::io::Result<()> {
    stdin.write_all(line.as_bytes()).await?;
    stdin.flush().await
}

fn user_message_line(prompt: &str) -> String {
    let message = json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": [{ "type": "text", "text": prompt }]
        }
    });
    format!("{message}\n")
}

fn control_response_line(request_id: &str, approved: bool, input: &Value) -> String {
    let response = if approved {
        json!({
            "type": "control_response",
            "response": {
                "subtype": "success",
                "request_id": request_id,
                "response": { "behavior": "allow", "updatedInput": input }
            }
        })
    } else {
        json!({
            "type": "control_response",
            "response": {
                "subtype": "success",
                "request_id": request_id,
                "response": { "behavior": "deny", "message": "Denied by user" }
            }
        })
    };
    format!("{response}\n")
}

fn control_error_line(request_id: &str) -> String {
    let response = json!({
        "type": "control_response",
        "response": {
            "subtype": "error",
            "request_id": request_id,
            "error": "unsupported control request"
        }
    });
    format!("{response}\n")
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
    api_key: String,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        loop {
            match lines.next_line().await {
                Ok(Some(line)) => {
                    let line = redact_secret(&line, &api_key);
                    tracing::debug!(target: "xmax_harness::claude_code", "stderr: {line}");
                    let mut tail = lock_tail(&tail);
                    if tail.len() == STDERR_TAIL_LINES {
                        tail.pop_front();
                    }
                    tail.push_back(line);
                }
                Ok(None) => break,
                Err(err) => {
                    tracing::debug!(target: "xmax_harness::claude_code", error = %err, "stderr read failed");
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

fn redact_secret(text: &str, secret: &str) -> String {
    if secret.is_empty() {
        return text.to_string();
    }
    text.replace(secret, "[redacted]")
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Turns Claude Code `stream-json` lines into `StreamEvent`s.
/// Non-JSON lines and unknown event types are logged and skipped.
pub struct ClaudeStreamParser {
    run_id: String,
    accumulated: String,
    turn_had_text_delta: bool,
    terminal: bool,
    denied_tool_ids: HashSet<String>,
    invalid_lines: usize,
    unknown_events: usize,
    session_id: Option<String>,
    usage: ClaudeUsage,
    pending_inputs: HashMap<String, Value>,
    unsupported_requests: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default)]
struct ClaudeUsage {
    completed_input: u64,
    completed_output: u64,
    completed_cache_read: u64,
    completed_cache_write: u64,
    current_input: u64,
    current_output: u64,
    current_cache_read: u64,
    current_cache_write: u64,
    cost_usd: Option<f64>,
}

impl ClaudeUsage {
    fn totals(&self) -> (u64, u64, u64, u64) {
        (
            self.completed_input + self.current_input,
            self.completed_output + self.current_output,
            self.completed_cache_read + self.current_cache_read,
            self.completed_cache_write + self.current_cache_write,
        )
    }

    fn commit_current(&mut self) {
        self.completed_input += self.current_input;
        self.completed_output += self.current_output;
        self.completed_cache_read += self.current_cache_read;
        self.completed_cache_write += self.current_cache_write;
        self.current_input = 0;
        self.current_output = 0;
        self.current_cache_read = 0;
        self.current_cache_write = 0;
    }
}

impl ClaudeStreamParser {
    pub fn new(run_id: impl Into<String>) -> Self {
        Self {
            run_id: run_id.into(),
            accumulated: String::new(),
            turn_had_text_delta: false,
            terminal: false,
            denied_tool_ids: HashSet::new(),
            invalid_lines: 0,
            unknown_events: 0,
            session_id: None,
            usage: ClaudeUsage::default(),
            pending_inputs: HashMap::new(),
            unsupported_requests: Vec::new(),
        }
    }

    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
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

    /// Removes and returns the tool input of a pending permission request.
    pub fn take_pending_input(&mut self, request_id: &str) -> Option<Value> {
        self.pending_inputs.remove(request_id)
    }

    /// Ids of permission requests that never received a decision.
    pub fn pending_request_ids(&self) -> Vec<String> {
        self.pending_inputs.keys().cloned().collect()
    }

    /// Control requests this host does not understand; the run loop answers
    /// them with an error so the CLI never waits forever.
    pub fn take_unsupported(&mut self) -> Vec<String> {
        std::mem::take(&mut self.unsupported_requests)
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
                tracing::warn!(target: "xmax_harness::claude_code", error = %err, "ignoring non-JSON line from claude");
                return Vec::new();
            }
        };
        let mut out = Vec::new();
        match value.get("type").and_then(Value::as_str) {
            Some("system") => self.handle_system(&value, &mut out),
            Some("stream_event") => self.handle_stream_event(&value, &mut out),
            Some("assistant") => self.handle_assistant(&value, &mut out),
            Some("user") => {}
            Some("result") => self.handle_result(&value, &mut out),
            Some("control_request") => self.handle_control_request(&value, &mut out),
            Some(other) => {
                self.unknown_events += 1;
                tracing::debug!(target: "xmax_harness::claude_code", event_type = other, "ignoring unknown claude event");
            }
            None => {
                self.unknown_events += 1;
                tracing::debug!(target: "xmax_harness::claude_code", "ignoring claude event without type");
            }
        }
        out
    }

    fn handle_control_request(&mut self, value: &Value, out: &mut Vec<StreamEvent>) {
        let request_id = value
            .get("request_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let request = value.get("request").cloned().unwrap_or(Value::Null);
        let subtype = request.get("subtype").and_then(Value::as_str).unwrap_or("");
        if subtype != "can_use_tool" {
            tracing::debug!(target: "xmax_harness::claude_code", subtype, "unsupported control request");
            if !request_id.is_empty() {
                self.unsupported_requests.push(request_id);
            }
            return;
        }
        if request_id.is_empty() {
            self.unknown_events += 1;
            return;
        }
        let tool = request
            .get("tool_name")
            .and_then(Value::as_str)
            .unwrap_or("tool")
            .to_string();
        let input = request.get("input").cloned().unwrap_or(Value::Null);
        let detail = tool_target(&tool, &input)
            .map(|target| truncate_chars(&target, MAX_TOOL_DETAIL_CHARS))
            .unwrap_or_else(|| tool.clone());
        let diff = edit_preview(&tool, &input);
        self.pending_inputs.insert(request_id.clone(), input.clone());
        out.push(StreamEvent::PermissionRequest {
            run_id: self.run_id.clone(),
            request_id,
            tool,
            detail,
            input,
            diff,
            blocked: false,
            auto_approved: false,
        });
    }

    fn handle_system(&mut self, value: &Value, out: &mut Vec<StreamEvent>) {
        match value.get("subtype").and_then(Value::as_str) {
            Some("init") => {
                let model = value.get("model").and_then(Value::as_str).unwrap_or("unknown");
                tracing::debug!(target: "xmax_harness::claude_code", model, "claude session initialized");
                if let Some(id) = value
                    .get("session_id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.trim().is_empty())
                {
                    self.session_id = Some(id.to_string());
                    out.push(StreamEvent::SessionStarted {
                        run_id: self.run_id.clone(),
                        harness_session_id: id.to_string(),
                    });
                }
            }
            Some("permission_denied") => {
                let name = value
                    .get("tool_name")
                    .and_then(Value::as_str)
                    .unwrap_or("tool")
                    .to_string();
                let reason = value
                    .get("message")
                    .and_then(Value::as_str)
                    .or_else(|| value.get("decision_reason").and_then(Value::as_str))
                    .unwrap_or("Permission denied")
                    .to_string();
                if let Some(id) = value.get("tool_use_id").and_then(Value::as_str) {
                    self.denied_tool_ids.insert(id.to_string());
                }
                out.push(StreamEvent::ToolDenied {
                    run_id: self.run_id.clone(),
                    name,
                    reason,
                });
            }
            Some("api_retry") => {
                tracing::debug!(target: "xmax_harness::claude_code", "claude api retry");
            }
            Some(other) => {
                self.unknown_events += 1;
                tracing::debug!(target: "xmax_harness::claude_code", subtype = other, "ignoring unknown system event");
            }
            None => {
                self.unknown_events += 1;
            }
        }
    }

    fn handle_stream_event(&mut self, value: &Value, out: &mut Vec<StreamEvent>) {
        let Some(event) = value.get("event") else {
            self.unknown_events += 1;
            return;
        };
        match event.get("type").and_then(Value::as_str) {
            Some("message_start") => {
                self.turn_had_text_delta = false;
                self.usage.commit_current();
                if let Some(usage) = event.pointer("/message/usage") {
                    let input = usage.get("input_tokens").and_then(Value::as_u64);
                    let output = usage.get("output_tokens").and_then(Value::as_u64);
                    let cache_read = usage.get("cache_read_input_tokens").and_then(Value::as_u64);
                    let cache_write = usage.get("cache_creation_input_tokens").and_then(Value::as_u64);
                    if input.is_some() || output.is_some() || cache_read.is_some() || cache_write.is_some() {
                        self.usage.current_input = input.unwrap_or(0);
                        self.usage.current_output = output.unwrap_or(0);
                        self.usage.current_cache_read = cache_read.unwrap_or(0);
                        self.usage.current_cache_write = cache_write.unwrap_or(0);
                        self.emit_usage(out);
                    }
                }
            }
            Some("content_block_delta") => {
                let delta = event.get("delta");
                if delta.and_then(|d| d.get("type")).and_then(Value::as_str) == Some("text_delta") {
                    if let Some(text) = delta.and_then(|d| d.get("text")).and_then(Value::as_str) {
                        if !text.is_empty() {
                            self.turn_had_text_delta = true;
                            self.accumulated.push_str(text);
                            out.push(StreamEvent::TextDelta {
                                run_id: self.run_id.clone(),
                                text: text.to_string(),
                            });
                        }
                    }
                }
            }
            Some("message_delta") => {
                if let Some(usage) = event.get("usage") {
                    let input = usage.get("input_tokens").and_then(Value::as_u64);
                    let output = usage.get("output_tokens").and_then(Value::as_u64);
                    let cache_read = usage.get("cache_read_input_tokens").and_then(Value::as_u64);
                    let cache_write = usage.get("cache_creation_input_tokens").and_then(Value::as_u64);
                    if input.is_some() || output.is_some() || cache_read.is_some() || cache_write.is_some() {
                        if let Some(value) = input {
                            self.usage.current_input = value;
                        }
                        if let Some(value) = output {
                            self.usage.current_output = value;
                        }
                        if let Some(value) = cache_read {
                            self.usage.current_cache_read = value;
                        }
                        if let Some(value) = cache_write {
                            self.usage.current_cache_write = value;
                        }
                        self.emit_usage(out);
                    }
                }
            }
            Some("content_block_start") | Some("content_block_stop") | Some("message_stop") => {}
            Some(other) => {
                tracing::debug!(target: "xmax_harness::claude_code", stream_event = other, "ignoring stream event");
            }
            None => {}
        }
    }

    fn emit_usage(&mut self, out: &mut Vec<StreamEvent>) {
        let (input_tokens, output_tokens, cache_read_tokens, cache_write_tokens) = self.usage.totals();
        out.push(StreamEvent::Usage {
            run_id: self.run_id.clone(),
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_write_tokens,
            cost_usd: self.usage.cost_usd,
        });
    }

    fn handle_assistant(&mut self, value: &Value, out: &mut Vec<StreamEvent>) {
        let Some(content) = value.pointer("/message/content").and_then(Value::as_array) else {
            self.unknown_events += 1;
            return;
        };
        for block in content {
            match block.get("type").and_then(Value::as_str) {
                Some("text") => {
                    if let Some(text) = block.get("text").and_then(Value::as_str) {
                        if !text.is_empty() && !self.turn_had_text_delta {
                            self.accumulated.push_str(text);
                            out.push(StreamEvent::TextDelta {
                                run_id: self.run_id.clone(),
                                text: text.to_string(),
                            });
                        }
                    }
                }
                Some("tool_use") => {
                    let name = block
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("tool")
                        .to_string();
                    let detail = summarize_tool_input(block.get("input"));
                    out.push(StreamEvent::ToolCall {
                        run_id: self.run_id.clone(),
                        name,
                        detail,
                    });
                }
                Some(_) => {}
                None => {}
            }
        }
        self.turn_had_text_delta = false;
    }

    fn handle_result(&mut self, value: &Value, out: &mut Vec<StreamEvent>) {
        if let Some(denials) = value.get("permission_denials").and_then(Value::as_array) {
            for denial in denials {
                let tool_use_id = denial.get("tool_use_id").and_then(Value::as_str);
                if let Some(id) = tool_use_id {
                    if self.denied_tool_ids.contains(id) {
                        continue;
                    }
                    self.denied_tool_ids.insert(id.to_string());
                }
                let name = denial
                    .get("tool_name")
                    .and_then(Value::as_str)
                    .unwrap_or("tool")
                    .to_string();
                let reason = denial
                    .get("decision_reason")
                    .and_then(Value::as_str)
                    .or_else(|| denial.get("message").and_then(Value::as_str))
                    .unwrap_or("Permission denied")
                    .to_string();
                out.push(StreamEvent::ToolDenied {
                    run_id: self.run_id.clone(),
                    name,
                    reason,
                });
            }
        }

        let subtype = value
            .get("subtype")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let is_error = value
            .get("is_error")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let result_text = value.get("result").and_then(Value::as_str).unwrap_or("");
        let cost_usd = value.get("total_cost_usd").and_then(Value::as_f64);
        self.usage.cost_usd = cost_usd;

        if let Some(usage) = value.get("usage") {
            let input = usage.get("input_tokens").and_then(Value::as_u64);
            let output = usage.get("output_tokens").and_then(Value::as_u64);
            let cache_read = usage.get("cache_read_input_tokens").and_then(Value::as_u64);
            let cache_write = usage.get("cache_creation_input_tokens").and_then(Value::as_u64);
            if input.is_some() || output.is_some() || cache_read.is_some() || cache_write.is_some() {
                self.usage.completed_input = input.unwrap_or(0);
                self.usage.completed_output = output.unwrap_or(0);
                self.usage.completed_cache_read = cache_read.unwrap_or(0);
                self.usage.completed_cache_write = cache_write.unwrap_or(0);
                self.usage.current_input = 0;
                self.usage.current_output = 0;
                self.usage.current_cache_read = 0;
                self.usage.current_cache_write = 0;
            }
        }
        if value.get("usage").is_some() || cost_usd.is_some() {
            self.emit_usage(out);
        }

        if is_error && !(subtype == "success" && !result_text.is_empty()) {
            self.terminal = true;
            out.push(StreamEvent::Failed {
                run_id: self.run_id.clone(),
                message: error_message(value, subtype),
            });
            return;
        }

        let full_text = if result_text.is_empty() {
            self.accumulated.clone()
        } else {
            result_text.to_string()
        };
        self.terminal = true;
        out.push(StreamEvent::Finished {
            run_id: self.run_id.clone(),
            full_text,
            cost_usd,
        });
    }
}

fn error_message(value: &Value, subtype: &str) -> String {
    if let Some(errors) = value.get("errors").and_then(Value::as_array) {
        let joined = errors
            .iter()
            .filter_map(Value::as_str)
            .filter(|text| !text.trim().is_empty())
            .collect::<Vec<_>>()
            .join("; ");
        if !joined.is_empty() {
            return joined;
        }
    }
    if let Some(result) = value
        .get("result")
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
    {
        return result.to_string();
    }
    if let Some(error) = value
        .get("error")
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
    {
        return error.to_string();
    }
    match subtype {
        "error_max_turns" => "Claude Code stopped: maximum number of turns reached".to_string(),
        "error_max_budget_usd" => "Claude Code stopped: budget limit reached".to_string(),
        "error_during_execution" => "Claude Code stopped: error during execution".to_string(),
        other => format!("Claude Code reported an error ({other})"),
    }
}

fn summarize_tool_input(input: Option<&Value>) -> String {
    let Some(input) = input else {
        return String::new();
    };
    let candidate = ["command", "file_path", "path", "pattern", "url", "query"]
        .iter()
        .find_map(|key| {
            input
                .get(*key)
                .and_then(Value::as_str)
                .filter(|text| !text.trim().is_empty())
        });
    let raw = match candidate {
        Some(text) => text.to_string(),
        None => match input {
            Value::Null => String::new(),
            other => serde_json::to_string(other).unwrap_or_default(),
        },
    };
    truncate_chars(&raw, MAX_TOOL_DETAIL_CHARS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Instant;

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    const STREAM_PART_1: &str = r#"{"type":"system","subtype":"init","cwd":"C:\\work","session_id":"sess-1","tools":["Bash","Read"],"model":"claude-sonnet-4.5","permissionMode":"default"}
{"type":"stream_event","event":{"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","content":[],"model":"claude-sonnet-4.5"}},"session_id":"sess-1"}
{"type":"stream_event","event":{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}},"session_id":"sess-1"}
{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hello"}},"session_id":"sess-1"}
"#;

    const STREAM_PART_2: &str = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":", world"}},"session_id":"sess-1"}
{"type":"stream_event","event":{"type":"content_block_stop","index":0},"session_id":"sess-1"}
{"type":"stream_event","event":{"type":"message_stop"},"session_id":"sess-1"}
{"type":"assistant","message":{"id":"msg_1","type":"message","role":"assistant","model":"claude-sonnet-4.5","content":[{"type":"text","text":"Hello, world"}]},"session_id":"sess-1"}
{"type":"result","subtype":"success","is_error":false,"duration_ms":1200,"duration_api_ms":900,"num_turns":1,"result":"Hello, world","session_id":"sess-1","total_cost_usd":0.0123,"usage":{"input_tokens":10,"output_tokens":5},"permission_denials":[]}
"#;

    const ASSISTANT_ONLY_STREAM: &str = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Hello, world"}]},"session_id":"sess-1"}
{"type":"result","subtype":"success","is_error":false,"result":"Hello, world","session_id":"sess-1","total_cost_usd":0.0123,"permission_denials":[]}
"#;

    const DENIAL_STREAM: &str = r#"{"type":"system","subtype":"init","session_id":"sess-2","model":"claude-sonnet-4.5"}
{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"I'll clean the build folder."},{"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command":"rm -rf build","description":"Remove build output"}}]},"session_id":"sess-2"}
{"type":"system","subtype":"permission_denied","tool_name":"Bash","tool_use_id":"toolu_1","decision_reason_type":"other","decision_reason":"This command requires approval","message":"This command requires approval","session_id":"sess-2"}
{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","is_error":true,"content":"This command requires approval"}]},"session_id":"sess-2"}
{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"I could not run the command because it requires approval."}]},"session_id":"sess-2"}
{"type":"result","subtype":"success","is_error":false,"result":"I could not run the command because it requires approval.","session_id":"sess-2","total_cost_usd":0.002,"permission_denials":[{"tool_name":"Bash","tool_use_id":"toolu_1","tool_input":{"command":"rm -rf build"}}]}
"#;

    const RESULT_ONLY_DENIAL: &str = r#"{"type":"result","subtype":"success","is_error":false,"result":"done","session_id":"sess-3","total_cost_usd":0.001,"permission_denials":[{"tool_name":"Bash","tool_use_id":"toolu_9","tool_input":{"command":"git fetch origin main"}}]}"#;

    const NOBODY_TO_ASK_RESULT: &str = r#"{"type":"result","subtype":"success","is_error":true,"errors":["Some actions did not run because nobody could approve them."],"duration_ms":1200,"duration_api_ms":900,"num_turns":1,"result":"done","stop_reason":"end_turn","terminal_reason":"five_hour_line_reached","session_id":"s1","uuid":"u1","total_cost_usd":0.01,"usage":{"input_tokens":10,"output_tokens":38},"modelUsage":{},"permission_denials":[{"tool_name":"Bash","tool_use_id":"toolu_1","tool_input":{"command":"rm -rf build"},"auto_mode_unchecked":"nobody_to_ask"}]}"#;

    const ERROR_RESULT: &str = r#"{"type":"result","subtype":"error_max_turns","is_error":true,"errors":["Reached maximum number of turns"],"session_id":"sess-4","total_cost_usd":0.004,"permission_denials":[]}"#;

    const NOISY_STREAM: &str = r#"not json at all
{"type":"mystery","payload":{"x":1}}
{"type":"system","subtype":"hook_started","hook_name":"SessionStart:startup"}
{"type":"system","subtype":"hook_response","hook_name":"SessionStart:startup","output":"..."}
{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"ok"}}}
{"type":"result","subtype":"success","is_error":false,"result":"ok","total_cost_usd":0.0001}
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
            "xmax-harness-test-{}-{}-{name}",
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
            body.push_str("echo %ANTHROPIC_API_KEY% > \"%~dp0key.txt\"\r\n");
            body.push_str("echo %CD% > \"%~dp0cwd.txt\"\r\n");
        }
        #[cfg(not(windows))]
        {
            body.push_str("#!/bin/sh\n");
            body.push_str("DIR=\"$(dirname \"$0\")\"\n");
            body.push_str("printf '%s\\n' \"$*\" > \"$DIR/args.txt\"\n");
            body.push_str("printf '%s\\n' \"$ANTHROPIC_API_KEY\" > \"$DIR/key.txt\"\n");
            body.push_str("pwd > \"$DIR/cwd.txt\"\n");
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
        let path = dir.join("fake-claude.cmd");
        #[cfg(not(windows))]
        let path = dir.join("fake-claude.sh");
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

    fn harness_for(dir: &Path, steps: &[Step]) -> ClaudeCodeHarness {
        let binary = write_fake_cli(dir, steps);
        ClaudeCodeHarness::with_options(ClaudeCodeOptions {
            binary: binary.to_string_lossy().to_string(),
            api_key: Some(Secret::new("test-fake-key")),
            allowed_tools: Vec::new(),
            max_turns: Some(DEFAULT_MAX_TURNS),
        })
    }

    async fn run_and_collect(
        harness: &ClaudeCodeHarness,
        request: RunRequest,
    ) -> (Result<(), HarnessError>, Vec<StreamEvent>) {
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
        (result, events)
    }

    #[tokio::test]
    async fn streams_text_deltas_live_and_finishes_with_full_text() {
        let dir = temp_dir("stream");
        let harness = harness_for(
            &dir,
            &[
                Step::Emit(STREAM_PART_1),
                Step::SleepSecs(2),
                Step::Emit(STREAM_PART_2),
            ],
        );
        let (tx, mut rx) = mpsc::channel(64);
        let started_at = Instant::now();
        let run = harness.run(request("run-stream", "hello there", "claude-sonnet-4.5", 30), tx);
        let collect = async {
            let mut events = Vec::new();
            let mut first_delta_at = None;
            let mut finished_at = None;
            while let Some(event) = rx.recv().await {
                eprintln!("[+{:>4}ms] {event:?}", started_at.elapsed().as_millis());
                match &event {
                    StreamEvent::TextDelta { text, .. }
                        if first_delta_at.is_none() && text == "Hello" =>
                    {
                        first_delta_at = Some(Instant::now());
                    }
                    StreamEvent::Finished { .. } => finished_at = Some(Instant::now()),
                    _ => {}
                }
                events.push(event);
            }
            (events, first_delta_at, finished_at)
        };
        let (result, (events, first_delta_at, finished_at)) = tokio::join!(run, collect);
        result.expect("run ok");

        assert!(matches!(
            events.first(),
            Some(StreamEvent::Started { run_id }) if run_id == "run-stream"
        ));
        let deltas: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                StreamEvent::TextDelta { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(deltas, vec!["Hello", ", world"]);
        match events.last() {
            Some(StreamEvent::Finished {
                run_id,
                full_text,
                cost_usd,
            }) => {
                assert_eq!(run_id, "run-stream");
                assert_eq!(full_text, "Hello, world");
                assert_eq!(*cost_usd, Some(0.0123));
            }
            other => panic!("expected Finished, got {other:?}"),
        }
        let first_delta_at = first_delta_at.expect("first delta seen");
        let finished_at = finished_at.expect("finished seen");
        assert!(
            finished_at.duration_since(first_delta_at) >= Duration::from_millis(1200),
            "first delta must arrive while the process is still running"
        );

        let args = fs::read_to_string(dir.join("args.txt")).expect("args file");
        assert!(args.contains("-p"), "args: {args}");
        assert!(args.contains("--input-format stream-json"), "args: {args}");
        assert!(!args.contains("hello there"), "prompt goes over stdin, not argv: {args}");
        assert!(args.contains("--output-format stream-json"), "args: {args}");
        assert!(args.contains("--verbose"), "args: {args}");
        assert!(args.contains("--include-partial-messages"), "args: {args}");
        assert!(args.contains("--strict-mcp-config"), "args: {args}");
        assert!(args.contains("--permission-prompts host"), "args: {args}");
        assert!(args.contains("--model claude-sonnet-4.5"), "args: {args}");
        assert!(
            args.contains(&format!("--max-turns {DEFAULT_MAX_TURNS}")),
            "args: {args}"
        );
        assert!(!args.contains("--allowedTools"), "args: {args}");
        assert!(
            !args.contains("test-fake-key"),
            "key must never be a CLI argument: {args}"
        );

        let key = fs::read_to_string(dir.join("key.txt")).expect("key file");
        assert_eq!(key.trim(), "test-fake-key");

        fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn omits_model_flag_when_empty_and_passes_working_dir() {
        let dir = temp_dir("nomodel");
        let work = temp_dir("workdir");
        let harness = harness_for(&dir, &[Step::Emit(ASSISTANT_ONLY_STREAM)]);
        let mut req = request("run-nomodel", "hello", "", 30);
        req.working_dir = Some(work.to_string_lossy().to_string());
        let (result, events) = run_and_collect(&harness, req).await;
        result.expect("run ok");
        assert!(matches!(events.last(), Some(StreamEvent::Finished { .. })));

        let args = fs::read_to_string(dir.join("args.txt")).expect("args file");
        assert!(!args.contains("--model"), "args: {args}");
        let cwd = fs::read_to_string(dir.join("cwd.txt")).expect("cwd file");
        assert_eq!(
            cwd.trim().to_lowercase(),
            work.to_string_lossy().to_lowercase()
        );

        fs::remove_dir_all(&dir).ok();
        fs::remove_dir_all(&work).ok();
    }

    #[tokio::test]
    async fn surfaces_tool_call_and_tool_denied_once() {
        let dir = temp_dir("denial");
        let harness = harness_for(&dir, &[Step::Emit(DENIAL_STREAM)]);
        let (result, events) = run_and_collect(&harness, request("run-denial", "clean build", "", 30)).await;
        result.expect("run ok");

        let tool_calls: Vec<(&str, &str)> = events
            .iter()
            .filter_map(|event| match event {
                StreamEvent::ToolCall { name, detail, .. } => Some((name.as_str(), detail.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(tool_calls, vec![("Bash", "rm -rf build")]);

        let denials: Vec<(&str, &str)> = events
            .iter()
            .filter_map(|event| match event {
                StreamEvent::ToolDenied { name, reason, .. } => Some((name.as_str(), reason.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(denials, vec![("Bash", "This command requires approval")]);

        match events.last() {
            Some(StreamEvent::Finished { full_text, .. }) => {
                assert_eq!(full_text, "I could not run the command because it requires approval.");
            }
            other => panic!("expected Finished, got {other:?}"),
        }

        fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn ignores_unknown_events_and_non_json_lines() {
        let dir = temp_dir("noisy");
        let harness = harness_for(&dir, &[Step::Emit(NOISY_STREAM)]);
        let (result, events) = run_and_collect(&harness, request("run-noisy", "hello", "", 30)).await;
        result.expect("run ok");
        let deltas: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                StreamEvent::TextDelta { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(deltas, vec!["ok"]);
        assert!(matches!(events.last(), Some(StreamEvent::Finished { full_text, .. }) if full_text == "ok"));
        fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn times_out_and_kills_process() {
        let dir = temp_dir("timeout");
        let harness = harness_for(
            &dir,
            &[
                Step::Emit(STREAM_PART_1),
                Step::SleepSecs(6),
                Step::Marker("finished.txt"),
            ],
        );
        let started = Instant::now();
        let (result, events) = run_and_collect(&harness, request("run-timeout", "hello", "", 1)).await;
        result.expect("run returns ok after timeout");
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(5),
            "timeout should fire near 1s, took {elapsed:?}"
        );
        match events.last() {
            Some(StreamEvent::Failed { run_id, message }) => {
                assert_eq!(run_id, "run-timeout");
                assert!(message.contains("timed out after 1s"), "message: {message}");
            }
            other => panic!("expected Failed timeout, got {other:?}"),
        }
        assert!(events
            .iter()
            .any(|event| matches!(event, StreamEvent::TextDelta { text, .. } if text == "Hello")));

        tokio::time::sleep(Duration::from_millis(5500)).await;
        assert!(
            !dir.join("finished.txt").exists(),
            "process must be killed on timeout"
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn cancel_kills_running_process() {
        let dir = temp_dir("cancel");
        let harness = Arc::new(harness_for(
            &dir,
            &[
                Step::Emit(STREAM_PART_1),
                Step::SleepSecs(4),
                Step::Marker("finished.txt"),
            ],
        ));
        let (tx, mut rx) = mpsc::channel(64);
        let run_handle = {
            let harness = Arc::clone(&harness);
            tokio::spawn(async move { harness.run(request("run-cancel", "hello", "", 30), tx).await })
        };
        let first = rx.recv().await.expect("started event");
        assert!(matches!(first, StreamEvent::Started { .. }));

        let (dup_tx, _dup_rx) = mpsc::channel(8);
        let dup = harness
            .run(request("run-cancel", "hello", "", 30), dup_tx)
            .await
            .expect_err("duplicate run id must be rejected");
        assert!(matches!(dup, HarnessError::AlreadyRunning(_)));

        tokio::time::sleep(Duration::from_millis(400)).await;
        harness.cancel("run-cancel").await.expect("cancel accepted");

        let mut rest = Vec::new();
        while let Some(event) = rx.recv().await {
            rest.push(event);
        }
        run_handle.await.expect("task join").expect("run ok");
        match rest.last() {
            Some(StreamEvent::Failed { message, .. }) => {
                assert!(message.contains("cancelled"), "message: {message}");
            }
            other => panic!("expected Failed cancelled, got {other:?}"),
        }
        assert!(matches!(
            harness.cancel("run-cancel").await,
            Err(HarnessError::RunNotFound(_))
        ));

        tokio::time::sleep(Duration::from_millis(3800)).await;
        assert!(
            !dir.join("finished.txt").exists(),
            "process must be killed on cancel"
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn missing_api_key_fails_fast_with_settings_message() {
        let dir = temp_dir("nokey");
        let binary = write_fake_cli(&dir, &[Step::Marker("spawned.txt")]);
        let harness = ClaudeCodeHarness::with_options(ClaudeCodeOptions {
            binary: binary.to_string_lossy().to_string(),
            api_key: None,
            ..ClaudeCodeOptions::default()
        });
        assert!(!harness.has_api_key());
        let (tx, mut rx) = mpsc::channel(8);
        let err = harness
            .run(request("run-nokey", "hello", "", 30), tx)
            .await
            .expect_err("missing key must fail");
        assert!(matches!(err, HarnessError::MissingApiKey { .. }));
        let message = err.to_string();
        assert!(message.contains("Add your key in Settings"), "message: {message}");
        assert!(rx.try_recv().is_err(), "no events should be sent when the key is missing");
        assert!(!dir.join("spawned.txt").exists(), "CLI must not be spawned without a key");
        assert!(!dir.join("args.txt").exists(), "CLI must not be spawned without a key");
        fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn cli_not_found_returns_clear_error() {
        let harness = ClaudeCodeHarness::with_options(ClaudeCodeOptions {
            binary: "xmax-definitely-missing-claude-binary".to_string(),
            api_key: Some(Secret::new("test-fake-key")),
            ..ClaudeCodeOptions::default()
        });
        assert!(!harness.is_available().await);
        let (tx, _rx) = mpsc::channel(8);
        let err = harness
            .run(request("run-missing", "hello", "", 30), tx)
            .await
            .expect_err("missing cli must fail");
        assert!(matches!(err, HarnessError::CliNotFound { .. }));
        let message = err.to_string();
        assert!(message.contains("Claude Code"), "message: {message}");
        assert!(message.contains("not found"), "message: {message}");
    }

    #[tokio::test]
    async fn non_zero_exit_reports_stderr_tail() {
        let dir = temp_dir("exitfail");
        let harness = harness_for(&dir, &[Step::Stderr("boom happened"), Step::Exit(3)]);
        let (result, events) = run_and_collect(&harness, request("run-exit", "hello", "", 30)).await;
        result.expect("run ok");
        match events.last() {
            Some(StreamEvent::Failed { message, .. }) => {
                assert!(message.contains("exited with code 3"), "message: {message}");
                assert!(message.contains("boom happened"), "message: {message}");
            }
            other => panic!("expected Failed, got {other:?}"),
        }
        fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn error_result_reports_failed() {
        let dir = temp_dir("errorresult");
        let harness = harness_for(&dir, &[Step::Emit(ERROR_RESULT)]);
        let (result, events) = run_and_collect(&harness, request("run-error", "hello", "", 30)).await;
        result.expect("run ok");
        match events.last() {
            Some(StreamEvent::Failed { message, .. }) => {
                assert_eq!(message, "Reached maximum number of turns");
            }
            other => panic!("expected Failed, got {other:?}"),
        }
        fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn is_available_true_for_fake_cli() {
        let dir = temp_dir("available");
        let harness = harness_for(&dir, &[Step::Exit(0)]);
        assert!(harness.is_available().await);
        fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn rejects_empty_prompt_and_missing_working_dir() {
        let dir = temp_dir("invalid");
        let harness = harness_for(&dir, &[Step::Exit(0)]);
        let (tx, _rx) = mpsc::channel(8);
        let err = harness
            .run(request("run-empty", "   ", "", 30), tx)
            .await
            .expect_err("empty prompt must fail");
        assert!(matches!(err, HarnessError::InvalidRequest(_)));

        let (tx, _rx) = mpsc::channel(8);
        let mut req = request("run-baddir", "hello", "", 30);
        req.working_dir = Some(dir.join("does-not-exist").to_string_lossy().to_string());
        let err = harness
            .run(req, tx)
            .await
            .expect_err("missing working dir must fail");
        assert!(matches!(err, HarnessError::InvalidRequest(_)));
        assert!(!dir.join("args.txt").exists());
        fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn allowed_tools_and_max_turns_are_passed_only_when_configured() {
        let dir = temp_dir("allowed");
        let binary = write_fake_cli(&dir, &[Step::Emit(ASSISTANT_ONLY_STREAM)]);
        let harness = ClaudeCodeHarness::with_options(ClaudeCodeOptions {
            binary: binary.to_string_lossy().to_string(),
            api_key: Some(Secret::new("test-fake-key")),
            allowed_tools: vec!["Read".to_string(), "Grep".to_string()],
            max_turns: Some(5),
        });
        let (result, _events) = run_and_collect(&harness, request("run-allowed", "hello", "", 30)).await;
        result.expect("run ok");
        let args = fs::read_to_string(dir.join("args.txt")).expect("args file");
        assert!(args.contains("--allowedTools"), "args: {args}");
        assert!(args.contains("Read,Grep"), "args: {args}");
        assert!(args.contains("--max-turns 5"), "args: {args}");
        fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn plan_mode_and_resume_are_passed_as_documented_flags() {
        let dir = temp_dir("plan-resume");
        let binary = write_fake_cli(&dir, &[Step::Emit(ASSISTANT_ONLY_STREAM)]);
        let harness = ClaudeCodeHarness::with_options(ClaudeCodeOptions {
            binary: binary.to_string_lossy().to_string(),
            api_key: Some(Secret::new("test-fake-key")),
            allowed_tools: Vec::new(),
            max_turns: None,
        });
        let (result, _events) = run_and_collect(&harness, request("run-plain", "hello", "", 30)).await;
        result.expect("plain run ok");
        let plain_args = fs::read_to_string(dir.join("args.txt")).expect("args file");
        assert!(!plain_args.contains("--permission-mode"), "args: {plain_args}");
        assert!(!plain_args.contains("--resume"), "args: {plain_args}");

        let mut plan_request = request("run-plan", "plan the work", "", 30);
        plan_request.plan_mode = true;
        plan_request.resume_session_id = Some("sess-1".to_string());
        let (result, _events) = run_and_collect(&harness, plan_request).await;
        result.expect("plan run ok");
        let args = fs::read_to_string(dir.join("args.txt")).expect("args file");
        assert!(args.contains("--permission-mode plan"), "args: {args}");
        assert!(args.contains("--resume sess-1"), "args: {args}");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn parser_emits_session_started_and_usage_from_result() {
        let mut parser = ClaudeStreamParser::new("run-1");
        let mut events = Vec::new();
        for line in STREAM_PART_1.lines().chain(STREAM_PART_2.lines()) {
            events.extend(parser.parse_line(line));
        }
        assert_eq!(parser.session_id(), Some("sess-1"));
        assert!(events.iter().any(|event| matches!(
            event,
            StreamEvent::SessionStarted { harness_session_id, .. } if harness_session_id == "sess-1"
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
        assert_eq!(usage, (10, 5, 0, 0, Some(0.0123)));
        let usage_index = events
            .iter()
            .position(|event| matches!(event, StreamEvent::Usage { .. }))
            .expect("usage index");
        let finished_index = events
            .iter()
            .position(|event| matches!(event, StreamEvent::Finished { .. }))
            .expect("finished index");
        assert!(usage_index < finished_index, "usage must arrive before finished");
    }

    #[test]
    fn parser_emits_live_usage_from_stream_events() {
        let stream = r#"{"type":"stream_event","event":{"type":"message_start","message":{"id":"msg_1","usage":{"input_tokens":100,"output_tokens":1,"cache_read_input_tokens":20,"cache_creation_input_tokens":5}}},"session_id":"s1"}
{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hi"}},"session_id":"s1"}
{"type":"stream_event","event":{"type":"message_delta","usage":{"output_tokens":12}},"session_id":"s1"}
{"type":"result","subtype":"success","is_error":false,"result":"hi","session_id":"s1","total_cost_usd":0.001,"usage":{"input_tokens":100,"output_tokens":12,"cache_read_input_tokens":20,"cache_creation_input_tokens":5}}
"#;
        let mut parser = ClaudeStreamParser::new("run-live");
        let mut events = Vec::new();
        for line in stream.lines() {
            events.extend(parser.parse_line(line));
        }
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
        assert_eq!(usages.len(), 3, "message_start, message_delta and result");
        assert_eq!(usages[0], (100, 1, 20, 5, None));
        assert_eq!(usages[1], (100, 12, 20, 5, None));
        assert_eq!(usages[2], (100, 12, 20, 5, Some(0.001)));
    }

    #[test]
    fn parser_streams_deltas_and_ignores_duplicate_assistant_text() {
        let mut parser = ClaudeStreamParser::new("run-1");
        let mut events = Vec::new();
        for line in STREAM_PART_1.lines().chain(STREAM_PART_2.lines()) {
            events.extend(parser.parse_line(line));
        }
        let deltas: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                StreamEvent::TextDelta { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(deltas, vec!["Hello", ", world"]);
        assert!(matches!(
            events.last(),
            Some(StreamEvent::Finished { full_text, cost_usd: Some(cost), .. })
                if full_text == "Hello, world" && (*cost - 0.0123).abs() < f64::EPSILON
        ));
        assert!(parser.terminal_emitted());
        assert_eq!(parser.accumulated_text(), "Hello, world");
        assert_eq!(parser.invalid_lines(), 0);
        assert_eq!(parser.unknown_events(), 0);
    }

    #[test]
    fn parser_falls_back_to_assistant_text_without_deltas() {
        let mut parser = ClaudeStreamParser::new("run-1");
        let mut events = Vec::new();
        for line in ASSISTANT_ONLY_STREAM.lines() {
            events.extend(parser.parse_line(line));
        }
        let deltas: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                StreamEvent::TextDelta { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(deltas, vec!["Hello, world"]);
    }

    #[test]
    fn parser_surfaces_tool_call_and_denial() {
        let mut parser = ClaudeStreamParser::new("run-2");
        let mut events = Vec::new();
        for line in DENIAL_STREAM.lines() {
            events.extend(parser.parse_line(line));
        }
        assert!(events.iter().any(|event| matches!(
            event,
            StreamEvent::ToolCall { name, detail, .. } if name == "Bash" && detail == "rm -rf build"
        )));
        let denials = events
            .iter()
            .filter(|event| matches!(event, StreamEvent::ToolDenied { .. }))
            .count();
        assert_eq!(denials, 1, "denial must be reported once, not duplicated by the result");
        assert!(events.iter().any(|event| matches!(
            event,
            StreamEvent::ToolDenied { name, reason, .. }
                if name == "Bash" && reason == "This command requires approval"
        )));
        assert!(matches!(events.last(), Some(StreamEvent::Finished { .. })));
    }

    #[test]
    fn parser_surfaces_result_only_denials() {
        let mut parser = ClaudeStreamParser::new("run-3");
        let events = parser.parse_line(RESULT_ONLY_DENIAL);
        assert!(matches!(
            events.first(),
            Some(StreamEvent::ToolDenied { name, reason, .. })
                if name == "Bash" && reason == "Permission denied"
        ));
        assert!(matches!(
            events.last(),
            Some(StreamEvent::Finished { full_text, .. }) if full_text == "done"
        ));
    }

    #[test]
    fn parser_handles_nobody_to_ask_result_as_finished() {
        let mut parser = ClaudeStreamParser::new("run-4");
        let events = parser.parse_line(NOBODY_TO_ASK_RESULT);
        assert!(matches!(
            events.first(),
            Some(StreamEvent::ToolDenied { name, .. }) if name == "Bash"
        ));
        assert!(matches!(
            events.last(),
            Some(StreamEvent::Finished { full_text, cost_usd: Some(cost), .. })
                if full_text == "done" && (*cost - 0.01).abs() < f64::EPSILON
        ));
    }

    #[test]
    fn parser_reports_error_result() {
        let mut parser = ClaudeStreamParser::new("run-5");
        let events = parser.parse_line(ERROR_RESULT);
        assert!(matches!(
            events.last(),
            Some(StreamEvent::Failed { message, .. }) if message == "Reached maximum number of turns"
        ));
        assert!(parser.terminal_emitted());
    }

    #[test]
    fn parser_ignores_unknown_events_and_non_json_lines() {
        let mut parser = ClaudeStreamParser::new("run-6");
        let mut events = Vec::new();
        for line in NOISY_STREAM.lines() {
            events.extend(parser.parse_line(line));
        }
        assert_eq!(parser.invalid_lines(), 1);
        assert_eq!(parser.unknown_events(), 3);
        assert!(matches!(
            events.first(),
            Some(StreamEvent::TextDelta { text, .. }) if text == "ok"
        ));
        assert!(matches!(
            events.last(),
            Some(StreamEvent::Finished { full_text, .. }) if full_text == "ok"
        ));
    }

    #[test]
    fn parser_ignores_blank_lines() {
        let mut parser = ClaudeStreamParser::new("run-7");
        assert!(parser.parse_line("   ").is_empty());
        assert!(parser.parse_line("").is_empty());
        assert_eq!(parser.invalid_lines(), 0);
        assert_eq!(parser.unknown_events(), 0);
    }

    #[test]
    fn summarize_tool_input_prefers_command_and_truncates() {
        let input = serde_json::json!({"command": "ls -la", "description": "List files"});
        assert_eq!(summarize_tool_input(Some(&input)), "ls -la");
        let input = serde_json::json!({"file_path": "C:\\code\\xmax\\README.md"});
        assert_eq!(summarize_tool_input(Some(&input)), "C:\\code\\xmax\\README.md");
        let input = serde_json::json!({"command": "x".repeat(300)});
        let summary = summarize_tool_input(Some(&input));
        assert_eq!(summary.chars().count(), MAX_TOOL_DETAIL_CHARS);
        assert!(summary.ends_with('…'));
        assert_eq!(summarize_tool_input(None), "");
    }

    #[test]
    fn redacts_api_key_from_stderr() {
        assert_eq!(
            redact_secret("error with test-fake-key inside", "test-fake-key"),
            "error with [redacted] inside"
        );
        assert_eq!(redact_secret("plain", ""), "plain");
    }

    #[tokio::test]
    #[ignore = "live: needs claude on PATH"]
    async fn live_claude_cli_is_detected() {
        let harness = ClaudeCodeHarness::new(None);
        assert!(harness.is_available().await, "claude CLI should be detected on PATH");
    }

    #[cfg(windows)]
    fn write_fake_cli_ps(
        dir: &Path,
        control_request: &str,
        allow_text: &str,
        deny_text: &str,
    ) -> PathBuf {
        let script = format!(
            r#"param([Parameter(ValueFromRemainingArguments=$true)]$Rest)
$dir = Split-Path -Parent $MyInvocation.MyCommand.Path
[System.IO.File]::WriteAllText((Join-Path $dir 'args.txt'), ($Rest -join ' '))
[System.IO.File]::WriteAllText((Join-Path $dir 'key.txt'), [string]$env:ANTHROPIC_API_KEY)
$reader = New-Object System.IO.StreamReader([Console]::OpenStandardInput())
$userLine = $reader.ReadLine()
[System.IO.File]::WriteAllText((Join-Path $dir 'stdin.txt'), [string]$userLine)
$out = New-Object System.IO.StreamWriter([Console]::OpenStandardOutput())
$out.AutoFlush = $true
$out.WriteLine('{{"type":"system","subtype":"init","session_id":"sess-ps","model":"claude-sonnet-4.5"}}')
$out.WriteLine('{control_request}')
$response = $reader.ReadLine()
[System.IO.File]::WriteAllText((Join-Path $dir 'response.txt'), [string]$response)
if ([string]$response -match '"behavior":"allow"') {{
  [System.IO.File]::WriteAllText((Join-Path $dir 'marker.txt'), 'approved')
  $out.WriteLine('{{"type":"result","subtype":"success","is_error":false,"result":"{allow_text}","session_id":"sess-ps","total_cost_usd":0.001,"permission_denials":[]}}')
}} else {{
  $out.WriteLine('{{"type":"result","subtype":"success","is_error":false,"result":"{deny_text}","session_id":"sess-ps","total_cost_usd":0.001,"permission_denials":[]}}')
}}
$out.Flush()
"#
        );
        fs::write(dir.join("fake.ps1"), script).expect("write ps1");
        let cmd = "@echo off\r\npowershell -NoProfile -ExecutionPolicy Bypass -File \"%~dp0fake.ps1\" %*\r\n";
        let path = dir.join("fake-claude.cmd");
        fs::write(&path, cmd).expect("write cmd");
        path
    }

    #[cfg(windows)]
    fn harness_for_ps(dir: &Path, control_request: &str, allow_text: &str, deny_text: &str) -> ClaudeCodeHarness {
        let binary = write_fake_cli_ps(dir, control_request, allow_text, deny_text);
        ClaudeCodeHarness::with_options(ClaudeCodeOptions {
            binary: binary.to_string_lossy().to_string(),
            api_key: Some(Secret::new("test-fake-key")),
            allowed_tools: Vec::new(),
            max_turns: Some(DEFAULT_MAX_TURNS),
        })
    }

    #[cfg(windows)]
    const BASH_PERMISSION_REQUEST: &str = r#"{"type":"control_request","request_id":"req_1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"echo approved > marker.txt"},"permission_suggestions":[]}}"#;

    #[cfg(windows)]
    const EDIT_PERMISSION_REQUEST: &str = r#"{"type":"control_request","request_id":"req_2","request":{"subtype":"can_use_tool","tool_name":"Edit","input":{"file_path":"src/app.js","old_string":"return 1;","new_string":"return 2;"}}}"#;

    #[cfg(windows)]
    #[tokio::test]
    async fn permission_request_blocks_until_approved() {
        let dir = temp_dir("perm-approve");
        let harness = Arc::new(harness_for_ps(
            &dir,
            BASH_PERMISSION_REQUEST,
            "Command approved and ran.",
            "Command denied by user.",
        ));
        let (tx, mut rx) = mpsc::channel(64);
        let run_handle = {
            let harness = Arc::clone(&harness);
            tokio::spawn(async move { harness.run(request("run-perm", "run the command", "", 30), tx).await })
        };
        let mut events = Vec::new();
        while let Some(event) = rx.recv().await {
            if let StreamEvent::PermissionRequest {
                request_id,
                tool,
                detail,
                diff,
                blocked,
                auto_approved,
                ..
            } = &event
            {
                assert_eq!(tool, "Bash");
                assert_eq!(detail, "echo approved > marker.txt");
                assert!(diff.is_none());
                assert!(!blocked);
                assert!(!auto_approved);
                assert!(
                    !dir.join("marker.txt").exists(),
                    "command must stay blocked until the user approves"
                );
                harness
                    .resolve_permission("run-perm", request_id, true)
                    .await
                    .expect("resolve permission");
            }
            events.push(event);
        }
        run_handle.await.expect("join").expect("run ok");

        assert!(dir.join("marker.txt").exists(), "approved command must run");
        let response = fs::read_to_string(dir.join("response.txt")).expect("response");
        assert!(response.contains("\"behavior\":\"allow\""), "response: {response}");
        assert!(
            response.contains("\"updatedInput\":{\"command\":\"echo approved > marker.txt\"}"),
            "response: {response}"
        );
        let stdin = fs::read_to_string(dir.join("stdin.txt")).expect("stdin");
        assert!(stdin.contains("run the command"), "stdin: {stdin}");
        assert!(events.iter().any(|event| matches!(
            event,
            StreamEvent::PermissionResolved { approved: true, auto: false, expired: false, .. }
        )));
        match events.last() {
            Some(StreamEvent::Finished { full_text, .. }) => {
                assert!(full_text.contains("approved"), "full_text: {full_text}");
            }
            other => panic!("expected Finished, got {other:?}"),
        }
        fs::remove_dir_all(&dir).ok();
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn permission_request_denied_blocks_the_action() {
        let dir = temp_dir("perm-deny");
        let harness = Arc::new(harness_for_ps(
            &dir,
            BASH_PERMISSION_REQUEST,
            "Command approved and ran.",
            "Command denied by user.",
        ));
        let (tx, mut rx) = mpsc::channel(64);
        let run_handle = {
            let harness = Arc::clone(&harness);
            tokio::spawn(async move { harness.run(request("run-deny", "run the command", "", 30), tx).await })
        };
        let mut events = Vec::new();
        while let Some(event) = rx.recv().await {
            if let StreamEvent::PermissionRequest { request_id, .. } = &event {
                harness
                    .resolve_permission("run-deny", request_id, false)
                    .await
                    .expect("resolve permission");
            }
            events.push(event);
        }
        run_handle.await.expect("join").expect("run ok");

        assert!(!dir.join("marker.txt").exists(), "denied command must not run");
        let response = fs::read_to_string(dir.join("response.txt")).expect("response");
        assert!(response.contains("\"behavior\":\"deny\""), "response: {response}");
        assert!(events.iter().any(|event| matches!(
            event,
            StreamEvent::PermissionResolved { approved: false, auto: false, expired: false, .. }
        )));
        match events.last() {
            Some(StreamEvent::Finished { full_text, .. }) => {
                assert!(full_text.contains("denied"), "full_text: {full_text}");
            }
            other => panic!("expected Finished, got {other:?}"),
        }
        fs::remove_dir_all(&dir).ok();
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn auto_approve_answers_permission_requests_without_waiting() {
        let dir = temp_dir("perm-auto");
        let harness = harness_for_ps(
            &dir,
            BASH_PERMISSION_REQUEST,
            "Command approved and ran.",
            "Command denied by user.",
        );
        let mut req = request("run-auto", "run the command", "", 30);
        req.auto_approve = true;
        let (result, events) = run_and_collect(&harness, req).await;
        result.expect("run ok");
        assert!(dir.join("marker.txt").exists(), "auto-approved command must run");
        assert!(events.iter().any(|event| matches!(
            event,
            StreamEvent::PermissionRequest { auto_approved: true, .. }
        )));
        let response = fs::read_to_string(dir.join("response.txt")).expect("response");
        assert!(response.contains("\"behavior\":\"allow\""), "response: {response}");
        fs::remove_dir_all(&dir).ok();
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn edit_permission_request_carries_a_diff_preview() {
        let dir = temp_dir("perm-edit");
        let harness = Arc::new(harness_for_ps(
            &dir,
            EDIT_PERMISSION_REQUEST,
            "Edit approved.",
            "Edit denied.",
        ));
        let (tx, mut rx) = mpsc::channel(64);
        let run_handle = {
            let harness = Arc::clone(&harness);
            tokio::spawn(async move { harness.run(request("run-edit", "edit the file", "", 30), tx).await })
        };
        let mut events = Vec::new();
        while let Some(event) = rx.recv().await {
            if let StreamEvent::PermissionRequest { request_id, tool, detail, diff, .. } = &event {
                assert_eq!(tool, "Edit");
                assert_eq!(detail, "src/app.js");
                assert_eq!(diff.as_deref(), Some("- return 1;\n+ return 2;"));
                harness
                    .resolve_permission("run-edit", request_id, false)
                    .await
                    .expect("resolve permission");
            }
            events.push(event);
        }
        run_handle.await.expect("join").expect("run ok");
        assert!(!dir.join("marker.txt").exists());
        fs::remove_dir_all(&dir).ok();
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn set_api_key_takes_effect_on_the_next_run() {
        let dir = temp_dir("set-key");
        let harness = harness_for_ps(
            &dir,
            BASH_PERMISSION_REQUEST,
            "Command approved and ran.",
            "Command denied by user.",
        );
        let mut req = request("run-key-1", "hello", "", 30);
        req.auto_approve = true;
        let (result, _events) = run_and_collect(&harness, req).await;
        result.expect("run ok");
        assert_eq!(
            fs::read_to_string(dir.join("key.txt")).expect("key file").trim(),
            "test-fake-key"
        );

        harness.set_api_key(Some(Secret::new("test-new-key")));
        assert!(harness.has_api_key());
        let mut req = request("run-key-2", "hello again", "", 30);
        req.auto_approve = true;
        let (result, _events) = run_and_collect(&harness, req).await;
        result.expect("run ok");
        assert_eq!(
            fs::read_to_string(dir.join("key.txt")).expect("key file").trim(),
            "test-new-key"
        );

        harness.set_api_key(None);
        assert!(!harness.has_api_key());
        let (tx, _rx) = mpsc::channel(8);
        let err = harness
            .run(request("run-key-3", "hello", "", 30), tx)
            .await
            .expect_err("missing key must fail");
        assert!(matches!(err, HarnessError::MissingApiKey { .. }));
        fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    #[ignore = "live: needs a user API key in ANTHROPIC_API_KEY"]
    async fn live_prompt_streams_with_user_key() {
        let api_key = std::env::var("ANTHROPIC_API_KEY")
            .ok()
            .filter(|key| !key.trim().is_empty());
        let Some(api_key) = api_key else {
            let harness = ClaudeCodeHarness::new(None);
            let (tx, _rx) = mpsc::channel(8);
            let err = harness
                .run(request("run-live", "Reply with exactly: pong", "", 60), tx)
                .await
                .expect_err("no key must fail fast");
            assert!(matches!(err, HarnessError::MissingApiKey { .. }));
            eprintln!(
                "LIVE TEST PENDING: no ANTHROPIC_API_KEY set; verified the clear 'Add your key in Settings' error instead."
            );
            return;
        };
        let harness = ClaudeCodeHarness::new(Some(Secret::new(api_key)));
        let (result, events) = run_and_collect(
            &harness,
            request("run-live", "Reply with exactly: pong", "", 120),
        )
        .await;
        result.expect("live run ok");
        assert!(matches!(events.first(), Some(StreamEvent::Started { .. })));
        assert!(events
            .iter()
            .any(|event| matches!(event, StreamEvent::TextDelta { .. })));
        match events.last() {
            Some(StreamEvent::Finished { full_text, .. }) => {
                assert!(full_text.to_lowercase().contains("pong"), "full_text: {full_text}");
            }
            other => panic!("expected Finished, got {other:?}"),
        }
    }
}
