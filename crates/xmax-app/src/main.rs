#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::mpsc;
use uuid::Uuid;

use xmax_core::{
    compatible_harness_for_provider, env_name_for_provider, harness_supports_provider, harnesses,
    list_project_files as core_list_project_files, resolve_binary,
    resolve_mentions as core_resolve_mentions, resolved_attachment_paths, Config, CoreError,
    GitDiff, GitStatus, HarnessError, HarnessInfo, KeyStore, Mention, Message, MessagePage,
    ModelInfo, ProjectFile, RestoreReport, Router, RunExtras, RunRequest, Session, SessionStore,
    SessionSummary, SessionView, StreamEvent, KEYS_FILE_NAME,
};
use xmax_harness::claude_code::{self, ClaudeCodeHarness};
use xmax_harness::opencode::{self, OpenCodeHarness};
use xmax_harness::setup::{self, CliStatus, InstallSpec};
use xmax_harness::Harness;
use xmax_providers::{
    model_provider, ModelCache, ProviderCatalog, ProviderStatus, RefreshResult, CACHE_FILE_NAME,
};

const DEFAULT_MODEL_ID: &str = "claude-sonnet-4.5";
const PREFERRED_OPENCODE_MODEL: &str = "opencode/deepseek-v4.1-flash-free";
const EVENT_STREAM: &str = "stream_event";
const EVENT_SESSION_UPDATED: &str = "session_updated";
const EVENT_INSTALL: &str = "install_event";
const EVENT_RUN_STARTED: &str = "run_started";
const PREFERENCES_FILE: &str = "preferences.json";
const MAX_RECENT_FOLDERS: usize = 8;
const DEFAULT_TAIL_MESSAGES: usize = 40;
const CONTINUE_AFTER_APPROVAL_PROMPT: &str =
    "The user approved the previous action. Continue and complete it.";
const INSTALL_TAIL_LINES: usize = 6;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ModelSources {
    #[serde(default = "default_true")]
    claude: bool,
    #[serde(default)]
    opencode: bool,
    #[serde(default)]
    codex: bool,
    #[serde(default)]
    antigravity: bool,
}

fn default_true() -> bool {
    true
}

impl Default for ModelSources {
    fn default() -> Self {
        Self {
            claude: true,
            opencode: false,
            codex: false,
            antigravity: false,
        }
    }
}

impl ModelSources {
    fn set(&mut self, provider_id: &str, enabled: bool) -> bool {
        match provider_id {
            "claude" => self.claude = enabled,
            "opencode" => self.opencode = enabled,
            "codex" => self.codex = enabled,
            "antigravity" => self.antigravity = enabled,
            _ => return false,
        }
        true
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Preferences {
    #[serde(default = "default_harness_id")]
    harness_id: String,
    #[serde(default = "default_model_id")]
    model_id: String,
    #[serde(default)]
    model_sources: ModelSources,
    #[serde(default)]
    recent_folders: Vec<String>,
    #[serde(default)]
    plan_mode: bool,
    #[serde(default = "default_true")]
    confirm_commands: bool,
}

fn default_harness_id() -> String {
    xmax_core::MAIN_HARNESS_ID.to_string()
}

fn default_model_id() -> String {
    DEFAULT_MODEL_ID.to_string()
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            harness_id: default_harness_id(),
            model_id: default_model_id(),
            model_sources: ModelSources::default(),
            recent_folders: Vec::new(),
            plan_mode: false,
            confirm_commands: true,
        }
    }
}

struct Inner {
    config: Config,
    config_error: Option<String>,
    claude: Arc<ClaudeCodeHarness>,
    opencode: Arc<OpenCodeHarness>,
}

#[derive(Debug, Clone)]
struct RunRecord {
    harness_id: String,
}

#[derive(Debug, Clone)]
struct PendingPermission {
    run_id: String,
    harness_id: String,
    session_id: String,
    model_id: String,
    blocked: bool,
}

struct AppState {
    inner: Mutex<Inner>,
    store: SessionStore,
    router: Router,
    prefs_path: PathBuf,
    prefs: Mutex<Preferences>,
    keys: Mutex<KeyStore>,
    model_cache: Mutex<ModelCache>,
    refresh_lock: tokio::sync::Mutex<()>,
    runs: Arc<Mutex<HashMap<String, RunRecord>>>,
    active_sessions: Arc<Mutex<HashSet<String>>>,
    pending_permissions: Arc<Mutex<HashMap<String, PendingPermission>>>,
    cli_cache: Arc<Mutex<Vec<CliStatus>>>,
    installing: Arc<Mutex<HashSet<String>>>,
}

impl AppState {
    fn new(store: SessionStore, prefs_path: PathBuf, model_cache: ModelCache, keys: KeyStore) -> Self {
        let (config, config_error) = load_config(&keys);
        let claude = Arc::new(ClaudeCodeHarness::from_config(&config));
        let opencode = Arc::new(OpenCodeHarness::from_config(&config));
        let prefs = load_preferences(&prefs_path);
        Self {
            inner: Mutex::new(Inner {
                config,
                config_error,
                claude,
                opencode,
            }),
            store,
            router: Router::new(),
            prefs_path,
            prefs: Mutex::new(prefs),
            keys: Mutex::new(keys),
            model_cache: Mutex::new(model_cache),
            refresh_lock: tokio::sync::Mutex::new(()),
            runs: Arc::new(Mutex::new(HashMap::new())),
            active_sessions: Arc::new(Mutex::new(HashSet::new())),
            pending_permissions: Arc::new(Mutex::new(HashMap::new())),
            cli_cache: Arc::new(Mutex::new(Vec::new())),
            installing: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    fn current_config(&self) -> Config {
        lock_inner(&self.inner).config.clone()
    }

    fn harnesses(&self) -> (Arc<ClaudeCodeHarness>, Arc<OpenCodeHarness>) {
        let inner = lock_inner(&self.inner);
        (Arc::clone(&inner.claude), Arc::clone(&inner.opencode))
    }

    /// Re-reads `.env` and the local key store, then updates the live harness
    /// key without replacing harness instances (active runs keep working).
    fn apply_config(&self) -> (Config, Option<String>) {
        let keys = lock_keys(&self.keys).clone();
        let (config, config_error) = load_config(&keys);
        {
            let mut inner = lock_inner(&self.inner);
            inner.config = config.clone();
            inner.config_error = config_error.clone();
            inner.claude.set_api_key(config.anthropic_api_key.clone());
        }
        (config, config_error)
    }
}

#[derive(Debug, Clone, Serialize)]
struct Bootstrap {
    version: String,
    has_api_key: bool,
    cli_available: bool,
    opencode_available: bool,
    missing_keys: Vec<String>,
    config_error: Option<String>,
    harnesses: Vec<HarnessInfo>,
    providers: Vec<ProviderCatalog>,
    provider_status: Vec<ProviderStatus>,
    models_fetched_at: Option<i64>,
    models_stale: bool,
    preferences: Preferences,
    sessions: Vec<SessionSummary>,
    cli_status: Vec<CliStatus>,
}

#[derive(Debug, Clone, Serialize)]
struct SendPromptResult {
    session: SessionSummary,
    user_message: Message,
    run_id: String,
}

#[derive(Debug, Clone, Serialize)]
struct InstallEvent {
    cli_id: String,
    kind: String,
    line: Option<String>,
    error: Option<String>,
    status: Option<CliStatus>,
}

#[derive(Debug, Clone, Serialize)]
struct RunStarted {
    run_id: String,
    session_id: String,
    harness_id: String,
    model_id: String,
}

#[tauri::command]
async fn get_bootstrap(state: State<'_, AppState>) -> Result<Bootstrap, String> {
    let (claude, opencode, config, config_error, prefs, cache) = {
        let inner = lock_inner(&state.inner);
        (
            Arc::clone(&inner.claude),
            Arc::clone(&inner.opencode),
            inner.config.clone(),
            inner.config_error.clone(),
            lock_prefs(&state.prefs).clone(),
            lock_cache(&state.model_cache).clone(),
        )
    };
    let providers = xmax_providers::catalog_cached(&config, &cache).await;
    let provider_status = xmax_providers::statuses(&config, &cache);
    let (cli_available, opencode_available) =
        tokio::join!(claude.is_available(), opencode.is_available());
    let sessions = state.store.list().unwrap_or_else(|err| {
        tracing::warn!(error = %err, "failed to list sessions");
        Vec::new()
    });
    let cli_status = {
        let cached = lock_clis(&state.cli_cache).clone();
        if cached.len() == setup::cli_ids().len() {
            cached
        } else {
            setup::cli_ids()
                .iter()
                .map(|id| CliStatus {
                    id: id.to_string(),
                    display_name: setup::display_name(id).unwrap_or(id).to_string(),
                    binary: setup::binary_for(id).unwrap_or("").to_string(),
                    installed: setup::is_installed(id),
                    version: None,
                    path: None,
                    error: None,
                })
                .collect()
        }
    };
    Ok(Bootstrap {
        version: env!("CARGO_PKG_VERSION").to_string(),
        has_api_key: claude.has_api_key(),
        cli_available,
        opencode_available,
        missing_keys: config
            .missing_keys()
            .into_iter()
            .map(str::to_string)
            .collect(),
        config_error,
        harnesses: harnesses().to_vec(),
        providers,
        provider_status,
        models_fetched_at: cache.data().fetched_at,
        models_stale: cache.is_stale(),
        preferences: prefs,
        sessions,
        cli_status,
    })
}

#[tauri::command]
async fn reload_config(state: State<'_, AppState>) -> Result<Bootstrap, String> {
    state.apply_config();
    get_bootstrap(state).await
}

/// Saves one provider API key locally and applies it to the next run without
/// restarting. The value is never logged or returned back to the UI.
#[tauri::command]
async fn set_api_key(
    state: State<'_, AppState>,
    provider_id: String,
    value: String,
) -> Result<Bootstrap, String> {
    let env_name = env_name_for_provider(&provider_id)
        .ok_or_else(|| format!("provider has no API key field: {provider_id}"))?;
    {
        let mut keys = lock_keys(&state.keys);
        keys.set(env_name, Some(&value))?;
    }
    tracing::info!(provider = %provider_id, "api key updated");
    state.apply_config();
    get_bootstrap(state).await
}

#[tauri::command]
async fn clear_api_key(state: State<'_, AppState>, provider_id: String) -> Result<Bootstrap, String> {
    let env_name = env_name_for_provider(&provider_id)
        .ok_or_else(|| format!("provider has no API key field: {provider_id}"))?;
    {
        let mut keys = lock_keys(&state.keys);
        keys.set(env_name, None)?;
    }
    tracing::info!(provider = %provider_id, "api key cleared");
    state.apply_config();
    get_bootstrap(state).await
}

#[tauri::command]
fn set_confirm_commands(state: State<'_, AppState>, enabled: bool) -> Result<Preferences, String> {
    let mut prefs = lock_prefs(&state.prefs).clone();
    prefs.confirm_commands = enabled;
    persist_preferences(&state, prefs)
}

/// Runs `--version` for both CLIs (lazy: only called when Settings opens).
#[tauri::command]
async fn detect_clis(state: State<'_, AppState>) -> Result<Vec<CliStatus>, String> {
    let statuses = setup::detect_all().await;
    *lock_clis(&state.cli_cache) = statuses.clone();
    Ok(statuses)
}

/// Starts the official install command for a CLI, streaming its output as
/// `install_event` events and re-detecting the CLI when it finishes.
#[tauri::command]
async fn install_cli(
    app: AppHandle,
    state: State<'_, AppState>,
    cli_id: String,
) -> Result<(), String> {
    let spec = setup::install_spec(&cli_id).ok_or_else(|| format!("unknown cli: {cli_id}"))?;
    {
        let mut installing = lock_installing(&state.installing);
        if !installing.insert(cli_id.clone()) {
            return Err(format!("{cli_id} is already installing"));
        }
    }
    let app_handle = app.clone();
    let installing = Arc::clone(&state.installing);
    let cli_cache = Arc::clone(&state.cli_cache);
    tauri::async_runtime::spawn(async move {
        let tail = Arc::new(Mutex::new(VecDeque::new()));
        let result = run_install(&app_handle, &cli_id, &spec, Arc::clone(&tail)).await;
        match result {
            Ok(()) => {
                let status = setup::detect_cli(&cli_id).await;
                {
                    let mut cache = lock_clis(&cli_cache);
                    if let Some(existing) = cache.iter_mut().find(|item| item.id == cli_id) {
                        *existing = status.clone();
                    } else {
                        cache.push(status.clone());
                    }
                }
                let _ = app_handle.emit(
                    EVENT_INSTALL,
                    InstallEvent {
                        cli_id: cli_id.clone(),
                        kind: "done".to_string(),
                        line: None,
                        error: None,
                        status: Some(status),
                    },
                );
            }
            Err(error) => {
                let _ = app_handle.emit(
                    EVENT_INSTALL,
                    InstallEvent {
                        cli_id: cli_id.clone(),
                        kind: "failed".to_string(),
                        line: None,
                        error: Some(error),
                        status: None,
                    },
                );
            }
        }
        lock_installing(&installing).remove(&cli_id);
    });
    Ok(())
}

async fn run_install(
    app: &AppHandle,
    cli_id: &str,
    spec: &InstallSpec,
    tail: Arc<Mutex<VecDeque<String>>>,
) -> Result<(), String> {
    let Some(program) = resolve_binary(&spec.program) else {
        return Err(format!(
            "{} not found on PATH. Install Node.js from https://nodejs.org and retry.",
            spec.program
        ));
    };
    let mut command = tokio::process::Command::new(program);
    command
        .args(&spec.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command
        .spawn()
        .map_err(|err| format!("failed to start {}: {err}", spec.display))?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let out_task = tokio::spawn(read_install_lines(
        stdout,
        app.clone(),
        cli_id.to_string(),
        Arc::clone(&tail),
    ));
    let err_task = tokio::spawn(read_install_lines(
        stderr,
        app.clone(),
        cli_id.to_string(),
        Arc::clone(&tail),
    ));
    let status = child
        .wait()
        .await
        .map_err(|err| format!("failed to wait for {}: {err}", spec.display))?;
    let _ = out_task.await;
    let _ = err_task.await;
    if status.success() {
        Ok(())
    } else {
        let code = status
            .code()
            .map(|code| code.to_string())
            .unwrap_or_else(|| "unknown".to_string());
        let detail = lock_tail(&tail)
            .iter()
            .map(|line| line.trim())
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join(" | ");
        if detail.is_empty() {
            Err(format!("{} exited with code {code}", spec.display))
        } else {
            Err(format!("{} exited with code {code}: {detail}", spec.display))
        }
    }
}

async fn read_install_lines<R: tokio::io::AsyncRead + Unpin>(
    reader: Option<R>,
    app: AppHandle,
    cli_id: String,
    tail: Arc<Mutex<VecDeque<String>>>,
) {
    let Some(reader) = reader else {
        return;
    };
    let mut lines = BufReader::new(reader).lines();
    loop {
        match lines.next_line().await {
            Ok(Some(line)) => {
                let line = line.trim_end().to_string();
                if line.trim().is_empty() {
                    continue;
                }
                {
                    let mut tail = lock_tail(&tail);
                    if tail.len() == INSTALL_TAIL_LINES {
                        tail.pop_front();
                    }
                    tail.push_back(line.clone());
                }
                let _ = app.emit(
                    EVENT_INSTALL,
                    InstallEvent {
                        cli_id: cli_id.clone(),
                        kind: "line".to_string(),
                        line: Some(line),
                        error: None,
                        status: None,
                    },
                );
            }
            Ok(None) => break,
            Err(_) => break,
        }
    }
}

/// Refreshes the slow real model list (`opencode models`) and auth status.
/// Never called at startup; the UI triggers it lazily when the model picker
/// or Models page is opened.
#[tauri::command]
async fn refresh_models(state: State<'_, AppState>) -> Result<RefreshResult, String> {
    let _guard = state.refresh_lock.lock().await;
    let config = state.current_config();
    let mut cache = lock_cache(&state.model_cache).clone();
    let result = xmax_providers::refresh_catalog(&config, &mut cache).await;
    *lock_cache(&state.model_cache) = cache;
    Ok(result)
}

#[tauri::command]
fn list_sessions(state: State<'_, AppState>) -> Result<Vec<SessionSummary>, String> {
    state.store.list().map_err(|err| err.to_string())
}

#[tauri::command]
fn load_session(
    state: State<'_, AppState>,
    session_id: String,
    tail: Option<usize>,
) -> Result<SessionView, String> {
    state
        .store
        .load_tail(&session_id, tail.unwrap_or(DEFAULT_TAIL_MESSAGES))
        .map_err(|err| err.to_string())
}

#[tauri::command]
fn load_session_messages(
    state: State<'_, AppState>,
    session_id: String,
    before: usize,
    limit: usize,
) -> Result<MessagePage, String> {
    state
        .store
        .load_messages(&session_id, before, limit)
        .map_err(|err| err.to_string())
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn send_prompt(
    app: AppHandle,
    state: State<'_, AppState>,
    session_id: Option<String>,
    text: String,
    harness_id: Option<String>,
    model_id: Option<String>,
    project_path: Option<String>,
    plan_mode: Option<bool>,
) -> Result<SendPromptResult, String> {
    let prompt = text.trim().to_string();
    if prompt.is_empty() {
        return Err("Prompt is empty".to_string());
    }
    let prefs = lock_prefs(&state.prefs).clone();
    let requested_harness = harness_id
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(prefs.harness_id);
    let requested_model = model_id
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(prefs.model_id);
    let selection = state
        .router
        .resolve(Some(&requested_harness), Some(&requested_model))
        .map_err(|err| err.to_string())?;
    let model_id = selection.model_id.clone().unwrap_or_default();
    let cache = lock_cache(&state.model_cache).clone();
    let catalog = xmax_providers::catalog_cached(&state.current_config(), &cache).await;
    let provider_id = model_provider(&catalog, &model_id)
        .ok_or_else(|| CoreError::UnknownModel(model_id.clone()).to_string())?;
    if !harness_supports_provider(&selection.harness_id, &provider_id) {
        return Err(CoreError::UnsupportedModel {
            model: model_id,
            provider: provider_id,
            harness: selection.harness_id,
        }
        .to_string());
    }

    let (claude, opencode) = state.harnesses();
    let harness: Arc<dyn Harness> = if selection.harness_id == opencode::HARNESS_ID {
        Arc::clone(&opencode) as Arc<dyn Harness>
    } else {
        Arc::clone(&claude) as Arc<dyn Harness>
    };
    if selection.harness_id == claude_code::HARNESS_ID {
        if !claude.has_api_key() {
            return Err(HarnessError::MissingApiKey {
                harness: claude_code::DISPLAY_NAME.to_string(),
            }
            .to_string());
        }
        if !claude.is_available().await {
            return Err(HarnessError::CliNotFound {
                harness: claude_code::DISPLAY_NAME.to_string(),
                binary: claude.binary().to_string(),
            }
            .to_string());
        }
    }
    if selection.harness_id == opencode::HARNESS_ID && !opencode.is_available().await {
        return Err(HarnessError::CliNotFound {
            harness: opencode::DISPLAY_NAME.to_string(),
            binary: opencode.binary().to_string(),
        }
        .to_string());
    }
    let timeout_secs = lock_inner(&state.inner).config.timeout_secs;

    let mut session = match session_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        Some(id) => state.store.load(id).map_err(|err| err.to_string())?,
        None => Session::from_prompt(&prompt, project_path.clone()),
    };
    {
        let mut active = lock_active(&state.active_sessions);
        if active.contains(&session.id) {
            return Err("This session already has a running prompt".to_string());
        }
        active.insert(session.id.clone());
    }

    let working_dir = session.project_path.clone();
    let plan = plan_mode.unwrap_or(prefs.plan_mode);
    let checkpoint = if plan {
        None
    } else {
        match working_dir.clone() {
            Some(dir) => {
                let label = prompt.clone();
                match tauri::async_runtime::spawn_blocking(move || {
                    let path = Path::new(&dir);
                    if xmax_core::git::is_repo(path) {
                        match xmax_core::git::create_checkpoint(path, &label) {
                            Ok(info) => Some(info),
                            Err(err) => {
                                tracing::warn!(error = %err, "failed to create checkpoint");
                                None
                            }
                        }
                    } else {
                        None
                    }
                })
                .await
                {
                    Ok(found) => found,
                    Err(err) => {
                        tracing::warn!(error = %err, "checkpoint task failed");
                        None
                    }
                }
            }
            None => None,
        }
    };

    let user_message = Message::user(&prompt).with_checkpoint(checkpoint);
    session.push_message(user_message.clone());
    if let Err(err) = state.store.save(&session) {
        lock_active(&state.active_sessions).remove(&session.id);
        return Err(err.to_string());
    }

    let attachments = match working_dir.as_deref() {
        Some(dir) => resolved_attachment_paths(Path::new(dir), &prompt),
        None => Vec::new(),
    };
    let resume_session_id = session.harness_sessions.get(&selection.harness_id).cloned();
    let run_id = Uuid::new_v4().to_string();
    let extras = RunExtras {
        resume_session_id,
        plan_mode: plan,
        attachments,
        auto_approve: !prefs.confirm_commands,
    };
    let request = match state.router.build_run_request_with(
        run_id.clone(),
        session.id.clone(),
        &prompt,
        &selection,
        working_dir,
        timeout_secs,
        extras,
    ) {
        Ok(request) => request,
        Err(err) => {
            lock_active(&state.active_sessions).remove(&session.id);
            return Err(err.to_string());
        }
    };

    let result = SendPromptResult {
        session: session.summary(),
        user_message,
        run_id: run_id.clone(),
    };
    lock_runs(&state.runs).insert(
        run_id.clone(),
        RunRecord {
            harness_id: selection.harness_id.clone(),
        },
    );
    let store = state.store.clone();
    let harness_id = selection.harness_id.clone();
    let model_id = selection.model_id.clone();
    let app_handle = app.clone();
    let runs = Arc::clone(&state.runs);
    let active_sessions = Arc::clone(&state.active_sessions);
    let pending = Arc::clone(&state.pending_permissions);
    tauri::async_runtime::spawn(async move {
        run_and_forward(
            app_handle,
            harness,
            store,
            request,
            harness_id,
            model_id,
            runs,
            active_sessions,
            pending,
        )
        .await;
    });
    Ok(result)
}

#[tauri::command]
async fn cancel_run(state: State<'_, AppState>, run_id: String) -> Result<(), String> {
    let record = lock_runs(&state.runs).get(&run_id).cloned();
    let Some(record) = record else {
        return Err(format!("run not found: {run_id}"));
    };
    let (claude, opencode) = state.harnesses();
    let result = if record.harness_id == opencode::HARNESS_ID {
        opencode.cancel(&run_id).await
    } else {
        claude.cancel(&run_id).await
    };
    result.map_err(|err| err.to_string())
}

/// Answers a pending tool permission request. Claude Code runs pause until
/// answered; OpenCode runs already rejected the action, so approving starts a
/// continuation run with `--auto` in the same session.
#[tauri::command]
async fn resolve_permission(
    app: AppHandle,
    state: State<'_, AppState>,
    request_id: String,
    approved: bool,
) -> Result<(), String> {
    let pending = lock_pending(&state.pending_permissions)
        .get(&request_id)
        .cloned()
        .ok_or_else(|| format!("permission request not found: {request_id}"))?;
    if pending.harness_id == opencode::HARNESS_ID && pending.blocked {
        lock_pending(&state.pending_permissions).remove(&request_id);
        let _ = app.emit(
            EVENT_STREAM,
            &StreamEvent::PermissionResolved {
                run_id: pending.run_id.clone(),
                request_id: request_id.clone(),
                approved,
                auto: false,
                expired: false,
            },
        );
        if approved {
            start_follow_up_run(&app, &state, &pending).await?;
        }
        return Ok(());
    }
    let (claude, opencode) = state.harnesses();
    let result = if pending.harness_id == opencode::HARNESS_ID {
        opencode
            .resolve_permission(&pending.run_id, &request_id, approved)
            .await
    } else {
        claude
            .resolve_permission(&pending.run_id, &request_id, approved)
            .await
    };
    result.map_err(|err| err.to_string())?;
    lock_pending(&state.pending_permissions).remove(&request_id);
    Ok(())
}

async fn start_follow_up_run(
    app: &AppHandle,
    state: &AppState,
    pending: &PendingPermission,
) -> Result<(), String> {
    let session = state
        .store
        .load(&pending.session_id)
        .map_err(|err| err.to_string())?;
    {
        let mut active = lock_active(&state.active_sessions);
        if active.contains(&session.id) {
            return Err("This session already has a running prompt".to_string());
        }
        active.insert(session.id.clone());
    }
    let selection = match state
        .router
        .resolve(Some(&pending.harness_id), Some(&pending.model_id))
    {
        Ok(selection) => selection,
        Err(err) => {
            lock_active(&state.active_sessions).remove(&session.id);
            return Err(err.to_string());
        }
    };
    let timeout_secs = lock_inner(&state.inner).config.timeout_secs;
    let run_id = Uuid::new_v4().to_string();
    let resume_session_id = session.harness_sessions.get(&pending.harness_id).cloned();
    let extras = RunExtras {
        resume_session_id,
        plan_mode: false,
        attachments: Vec::new(),
        auto_approve: true,
    };
    let request = match state.router.build_run_request_with(
        run_id.clone(),
        session.id.clone(),
        CONTINUE_AFTER_APPROVAL_PROMPT,
        &selection,
        session.project_path.clone(),
        timeout_secs,
        extras,
    ) {
        Ok(request) => request,
        Err(err) => {
            lock_active(&state.active_sessions).remove(&session.id);
            return Err(err.to_string());
        }
    };
    let (claude, opencode) = state.harnesses();
    let harness: Arc<dyn Harness> = if pending.harness_id == opencode::HARNESS_ID {
        Arc::clone(&opencode) as Arc<dyn Harness>
    } else {
        Arc::clone(&claude) as Arc<dyn Harness>
    };
    lock_runs(&state.runs).insert(
        run_id.clone(),
        RunRecord {
            harness_id: pending.harness_id.clone(),
        },
    );
    let _ = app.emit(
        EVENT_RUN_STARTED,
        RunStarted {
            run_id: run_id.clone(),
            session_id: session.id.clone(),
            harness_id: pending.harness_id.clone(),
            model_id: pending.model_id.clone(),
        },
    );
    let app_handle = app.clone();
    let store = state.store.clone();
    let harness_id = pending.harness_id.clone();
    let model_id = Some(pending.model_id.clone());
    let runs = Arc::clone(&state.runs);
    let active_sessions = Arc::clone(&state.active_sessions);
    let pending_map = Arc::clone(&state.pending_permissions);
    tauri::async_runtime::spawn(async move {
        run_and_forward(
            app_handle,
            harness,
            store,
            request,
            harness_id,
            model_id,
            runs,
            active_sessions,
            pending_map,
        )
        .await;
    });
    Ok(())
}

/// Restores the working tree of a project to a checkpoint snapshot.
#[tauri::command]
async fn undo_checkpoint(project_path: String, commit: String) -> Result<RestoreReport, String> {
    tauri::async_runtime::spawn_blocking(move || {
        xmax_core::git::restore_checkpoint(Path::new(&project_path), &commit)
    })
    .await
    .map_err(|err| err.to_string())?
}

#[tauri::command]
async fn set_harness(
    state: State<'_, AppState>,
    harness_id: String,
) -> Result<Preferences, String> {
    state
        .router
        .resolve(Some(&harness_id), None)
        .map_err(|err| err.to_string())?;
    let cache = lock_cache(&state.model_cache).clone();
    let catalog = xmax_providers::catalog_cached(&state.current_config(), &cache).await;
    let mut prefs = lock_prefs(&state.prefs).clone();
    let current_provider = model_provider(&catalog, &prefs.model_id);
    let keep_model = current_provider
        .as_deref()
        .is_some_and(|provider| harness_supports_provider(&harness_id, provider));
    if !keep_model {
        if let Some(model) = first_model_for_harness(&catalog, &harness_id) {
            prefs.model_id = model.id;
            prefs.model_sources.set(&model.provider_id, true);
        }
    }
    prefs.harness_id = harness_id;
    persist_preferences(&state, prefs)
}

#[tauri::command]
async fn set_model(state: State<'_, AppState>, model_id: String) -> Result<Preferences, String> {
    let cache = lock_cache(&state.model_cache).clone();
    let catalog = xmax_providers::catalog_cached(&state.current_config(), &cache).await;
    let provider_id = model_provider(&catalog, &model_id)
        .ok_or_else(|| CoreError::UnknownModel(model_id.clone()).to_string())?;
    let mut prefs = lock_prefs(&state.prefs).clone();
    if !harness_supports_provider(&prefs.harness_id, &provider_id) {
        if let Some(harness) = compatible_harness_for_provider(&provider_id) {
            prefs.harness_id = harness.to_string();
        }
    }
    prefs.model_id = model_id;
    prefs.model_sources.set(&provider_id, true);
    persist_preferences(&state, prefs)
}

#[tauri::command]
fn set_model_source(
    state: State<'_, AppState>,
    provider_id: String,
    enabled: bool,
) -> Result<Preferences, String> {
    let mut prefs = lock_prefs(&state.prefs).clone();
    if !prefs.model_sources.set(&provider_id, enabled) {
        return Err(format!("unknown model source: {provider_id}"));
    }
    persist_preferences(&state, prefs)
}

#[tauri::command]
fn set_plan_mode(state: State<'_, AppState>, enabled: bool) -> Result<Preferences, String> {
    let mut prefs = lock_prefs(&state.prefs).clone();
    prefs.plan_mode = enabled;
    persist_preferences(&state, prefs)
}

#[tauri::command]
fn add_recent_folder(state: State<'_, AppState>, path: String) -> Result<Preferences, String> {
    let trimmed = path.trim().to_string();
    if trimmed.is_empty() || !Path::new(&trimmed).is_dir() {
        return Err(format!("folder not found: {trimmed}"));
    }
    let mut prefs = lock_prefs(&state.prefs).clone();
    prefs
        .recent_folders
        .retain(|folder| !folder.eq_ignore_ascii_case(&trimmed));
    prefs.recent_folders.insert(0, trimmed);
    prefs.recent_folders.truncate(MAX_RECENT_FOLDERS);
    persist_preferences(&state, prefs)
}

#[tauri::command]
async fn list_project_files(
    project_path: String,
    query: Option<String>,
    limit: Option<usize>,
) -> Result<Vec<ProjectFile>, String> {
    let query = query.unwrap_or_default();
    let limit = limit.unwrap_or(xmax_core::files::DEFAULT_FILE_LIMIT);
    tauri::async_runtime::spawn_blocking(move || {
        let root = PathBuf::from(&project_path);
        if !root.is_dir() {
            return Err(format!("folder not found: {project_path}"));
        }
        Ok(core_list_project_files(&root, &query, limit))
    })
    .await
    .map_err(|err| err.to_string())?
}

#[tauri::command]
async fn resolve_mentions(project_path: String, text: String) -> Result<Vec<Mention>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let root = PathBuf::from(&project_path);
        if !root.is_dir() {
            return Vec::new();
        }
        core_resolve_mentions(&root, &text)
    })
    .await
    .map_err(|err| err.to_string())
}

#[tauri::command]
async fn git_status(project_path: String) -> Result<GitStatus, String> {
    tauri::async_runtime::spawn_blocking(move || xmax_core::git::status(Path::new(&project_path)))
        .await
        .map_err(|err| err.to_string())
}

#[tauri::command]
async fn git_diff(
    project_path: String,
    file: Option<String>,
    staged: Option<bool>,
) -> Result<GitDiff, String> {
    tauri::async_runtime::spawn_blocking(move || {
        xmax_core::git::diff(Path::new(&project_path), file.as_deref(), staged.unwrap_or(false))
    })
    .await
    .map_err(|err| err.to_string())
}

fn first_model_for_harness(catalog: &[ProviderCatalog], harness_id: &str) -> Option<ModelInfo> {
    let provider_id = match harness_id {
        xmax_core::MAIN_HARNESS_ID => "claude",
        xmax_core::ALTERNATIVE_HARNESS_ID => "opencode",
        _ => return None,
    };
    let provider = catalog.iter().find(|provider| provider.id == provider_id)?;
    if provider_id == "opencode" {
        if let Some(preferred) = provider
            .models
            .iter()
            .find(|model| model.id == PREFERRED_OPENCODE_MODEL)
        {
            return Some(preferred.clone());
        }
        if let Some(hosted) = provider
            .models
            .iter()
            .find(|model| model.id.starts_with("opencode/"))
        {
            return Some(hosted.clone());
        }
    }
    provider.models.first().cloned()
}

fn persist_preferences(state: &AppState, prefs: Preferences) -> Result<Preferences, String> {
    save_preferences(&state.prefs_path, &prefs)?;
    *lock_prefs(&state.prefs) = prefs.clone();
    Ok(prefs)
}

#[allow(clippy::too_many_arguments)]
async fn run_and_forward(
    app: AppHandle,
    harness: Arc<dyn Harness>,
    store: SessionStore,
    request: RunRequest,
    harness_id: String,
    model_id: Option<String>,
    runs: Arc<Mutex<HashMap<String, RunRecord>>>,
    active_sessions: Arc<Mutex<HashSet<String>>>,
    pending_permissions: Arc<Mutex<HashMap<String, PendingPermission>>>,
) {
    let run_id = request.run_id.clone();
    let session_id = request.session_id.clone();
    let (tx, mut rx) = mpsc::channel::<StreamEvent>(64);

    let run_handle = {
        let harness = Arc::clone(&harness);
        tauri::async_runtime::spawn(async move { harness.run(request, tx).await })
    };

    let mut accumulated = String::new();
    let mut terminal: Option<StreamEvent> = None;
    let mut harness_session_id: Option<String> = None;
    while let Some(event) = rx.recv().await {
        match &event {
            StreamEvent::TextDelta { text, .. } => accumulated.push_str(text),
            StreamEvent::SessionStarted {
                harness_session_id: id,
                ..
            } => {
                if !id.trim().is_empty() {
                    harness_session_id = Some(id.clone());
                }
            }
            StreamEvent::PermissionRequest {
                request_id,
                blocked,
                auto_approved,
                ..
            } => {
                if !auto_approved {
                    lock_pending(&pending_permissions).insert(
                        request_id.clone(),
                        PendingPermission {
                            run_id: run_id.clone(),
                            harness_id: harness_id.clone(),
                            session_id: session_id.clone(),
                            model_id: model_id.clone().unwrap_or_default(),
                            blocked: *blocked,
                        },
                    );
                }
            }
            StreamEvent::PermissionResolved { request_id, .. } => {
                lock_pending(&pending_permissions).remove(request_id);
            }
            StreamEvent::Finished { .. } | StreamEvent::Failed { .. } => {
                terminal = Some(event.clone())
            }
            _ => {}
        }
        let _ = app.emit(EVENT_STREAM, &event);
    }

    match run_handle.await {
        Ok(Ok(())) => {}
        Ok(Err(err)) => {
            let event = StreamEvent::Failed {
                run_id: run_id.clone(),
                message: err.to_string(),
            };
            terminal = Some(event.clone());
            let _ = app.emit(EVENT_STREAM, &event);
        }
        Err(err) => {
            let event = StreamEvent::Failed {
                run_id: run_id.clone(),
                message: format!("Run task failed: {err}"),
            };
            terminal = Some(event.clone());
            let _ = app.emit(EVENT_STREAM, &event);
        }
    }

    // Requests that were never answered expire with the run. Blocked OpenCode
    // requests stay actionable after the run so the user can still approve them.
    let expired: Vec<String> = {
        let mut pending = lock_pending(&pending_permissions);
        let ids: Vec<String> = pending
            .iter()
            .filter(|(_, item)| item.run_id == run_id && !item.blocked)
            .map(|(id, _)| id.clone())
            .collect();
        for id in &ids {
            pending.remove(id);
        }
        ids
    };
    for request_id in expired {
        let _ = app.emit(
            EVENT_STREAM,
            &StreamEvent::PermissionResolved {
                run_id: run_id.clone(),
                request_id,
                approved: false,
                auto: false,
                expired: true,
            },
        );
    }

    match finalize_session(
        &store,
        &session_id,
        &harness_id,
        model_id.as_deref(),
        &accumulated,
        terminal.as_ref(),
        harness_session_id.as_deref(),
    ) {
        Ok(summary) => {
            let _ = app.emit(EVENT_SESSION_UPDATED, &summary);
        }
        Err(err) => {
            tracing::warn!(error = %err, session_id = %session_id, "failed to save session after run");
        }
    }
    lock_runs(&runs).remove(&run_id);
    lock_active(&active_sessions).remove(&session_id);
}

#[allow(clippy::too_many_arguments)]
fn finalize_session(
    store: &SessionStore,
    session_id: &str,
    harness_id: &str,
    model_id: Option<&str>,
    accumulated: &str,
    terminal: Option<&StreamEvent>,
    harness_session_id: Option<&str>,
) -> Result<SessionSummary, CoreError> {
    let mut session = store.load(session_id)?;
    if let Some(id) = harness_session_id.filter(|id| !id.trim().is_empty()) {
        session
            .harness_sessions
            .insert(harness_id.to_string(), id.to_string());
    }
    match terminal {
        Some(StreamEvent::Finished { full_text, .. }) => {
            let text = if full_text.trim().is_empty() {
                accumulated.to_string()
            } else {
                full_text.clone()
            };
            session.push_message(Message::assistant(
                text,
                harness_id,
                model_id.map(str::to_string),
            ));
        }
        Some(StreamEvent::Failed { message, .. }) => {
            if !accumulated.trim().is_empty() {
                session.push_message(Message::assistant(
                    accumulated.to_string(),
                    harness_id,
                    model_id.map(str::to_string),
                ));
            }
            session.push_message(Message::system(message.clone()));
        }
        _ => {
            if !accumulated.trim().is_empty() {
                session.push_message(Message::assistant(
                    accumulated.to_string(),
                    harness_id,
                    model_id.map(str::to_string),
                ));
            }
        }
    }
    store.save(&session)?;
    Ok(session.summary())
}

fn load_config(keys: &KeyStore) -> (Config, Option<String>) {
    let (mut config, error) = match find_env_file() {
        Some(path) => match Config::from_dotenv(&path) {
            Ok(config) => {
                tracing::info!(path = %path.display(), "loaded .env");
                (config, None)
            }
            Err(err) => {
                tracing::warn!(error = %err, "failed to load .env");
                (Config::default(), Some(err.to_string()))
            }
        },
        None => {
            tracing::info!("no .env found; using keys saved in Settings");
            (Config::default(), None)
        }
    };
    keys.apply_to(&mut config);
    (config, error)
}

fn find_env_file() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join(".env"));
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        let mut dir: Option<&Path> = Some(cwd.as_path());
        for _ in 0..3 {
            if let Some(current) = dir {
                candidates.push(current.join(".env"));
                dir = current.parent();
            }
        }
    }
    candidates.into_iter().find(|path| path.is_file())
}

fn load_preferences(path: &Path) -> Preferences {
    match std::fs::read_to_string(path) {
        Ok(content) => match serde_json::from_str(&content) {
            Ok(prefs) => prefs,
            Err(err) => {
                tracing::warn!(error = %err, "preferences file is corrupt, using defaults");
                Preferences::default()
            }
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Preferences::default(),
        Err(err) => {
            tracing::warn!(error = %err, "failed to read preferences");
            Preferences::default()
        }
    }
}

fn save_preferences(path: &Path, prefs: &Preferences) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    let json = serde_json::to_string_pretty(prefs).map_err(|err| err.to_string())?;
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, json).map_err(|err| err.to_string())?;
    std::fs::rename(&tmp, path).map_err(|err| err.to_string())?;
    Ok(())
}

fn lock_inner(inner: &Mutex<Inner>) -> MutexGuard<'_, Inner> {
    inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn lock_prefs(prefs: &Mutex<Preferences>) -> MutexGuard<'_, Preferences> {
    prefs
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn lock_cache(cache: &Mutex<ModelCache>) -> MutexGuard<'_, ModelCache> {
    cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn lock_runs(runs: &Mutex<HashMap<String, RunRecord>>) -> MutexGuard<'_, HashMap<String, RunRecord>> {
    runs.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn lock_active(active: &Mutex<HashSet<String>>) -> MutexGuard<'_, HashSet<String>> {
    active.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn lock_keys(keys: &Mutex<KeyStore>) -> MutexGuard<'_, KeyStore> {
    keys.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn lock_pending(
    pending: &Mutex<HashMap<String, PendingPermission>>,
) -> MutexGuard<'_, HashMap<String, PendingPermission>> {
    pending
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn lock_clis(clis: &Mutex<Vec<CliStatus>>) -> MutexGuard<'_, Vec<CliStatus>> {
    clis.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn lock_installing(installing: &Mutex<HashSet<String>>) -> MutexGuard<'_, HashSet<String>> {
    installing
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn lock_tail(tail: &Mutex<VecDeque<String>>) -> MutexGuard<'_, VecDeque<String>> {
    tail.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn init_tracing() {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,xmax_app=debug,xmax_harness=debug"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(true)
        .try_init();
}

fn main() {
    init_tracing();
    let result = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let data_dir = app.path().app_data_dir().unwrap_or_else(|err| {
                tracing::warn!(error = %err, "app data dir unavailable, using temp dir");
                std::env::temp_dir().join("xmax")
            });
            let store = SessionStore::new(data_dir.join("sessions"));
            let prefs_path = data_dir.join(PREFERENCES_FILE);
            let model_cache = ModelCache::load(data_dir.join(CACHE_FILE_NAME));
            let keys = KeyStore::load(data_dir.join(KEYS_FILE_NAME));
            tracing::info!(sessions_dir = %store.dir().display(), "xmax starting");
            app.manage(AppState::new(store, prefs_path, model_cache, keys));
            if let Some(window) = app.get_webview_window("main") {
                let handle = app.handle().clone();
                window.on_window_event(move |event| {
                    if let tauri::WindowEvent::CloseRequested { .. } = event {
                        if let Some(state) = handle.try_state::<AppState>() {
                            let (claude, opencode) = state.harnesses();
                            claude.kill_all();
                            opencode.kill_all();
                        }
                    }
                });
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_bootstrap,
            reload_config,
            refresh_models,
            list_sessions,
            load_session,
            load_session_messages,
            send_prompt,
            cancel_run,
            resolve_permission,
            undo_checkpoint,
            set_harness,
            set_model,
            set_model_source,
            set_plan_mode,
            set_confirm_commands,
            set_api_key,
            clear_api_key,
            detect_clis,
            install_cli,
            add_recent_folder,
            list_project_files,
            resolve_mentions,
            git_status,
            git_diff
        ])
        .run(tauri::generate_context!());
    if let Err(err) = result {
        eprintln!("xmax failed to start: {err}");
        std::process::exit(1);
    }
}
