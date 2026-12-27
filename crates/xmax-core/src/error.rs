use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("config file not found: {path} (copy .env.example to .env and fill in your keys)")]
    ConfigNotFound { path: PathBuf },

    #[error("failed to read config file {path}: {source}")]
    ConfigRead {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("invalid line {line} in {path}: expected KEY=VALUE")]
    ConfigParse { path: PathBuf, line: usize },

    #[error("invalid value for {key}: {reason}")]
    ConfigValue { key: String, reason: String },

    #[error("unknown harness: {0}")]
    UnknownHarness(String),

    #[error("unknown model: {0}")]
    UnknownModel(String),

    #[error("model {model} ({provider}) is not supported by the {harness} harness; switch harness or pick another model")]
    UnsupportedModel {
        model: String,
        provider: String,
        harness: String,
    },

    #[error("prompt is empty")]
    EmptyPrompt,

    #[error("invalid session id: {0}")]
    InvalidSessionId(String),

    #[error("session not found: {0}")]
    SessionNotFound(String),

    #[error("session storage error: {0}")]
    SessionIo(#[from] std::io::Error),

    #[error("session data is corrupt: {0}")]
    SessionJson(#[from] serde_json::Error),
}

#[derive(Debug, thiserror::Error)]
pub enum HarnessError {
    #[error("no API key configured for {harness}. Add your key in Settings.")]
    MissingApiKey { harness: String },

    #[error("{harness} CLI not found ({binary}). Install it and make sure it is on PATH.")]
    CliNotFound { harness: String, binary: String },

    #[error("failed to start {harness}: {message}")]
    Spawn { harness: String, message: String },

    #[error("invalid request: {0}")]
    InvalidRequest(String),

    #[error("run is already active: {0}")]
    AlreadyRunning(String),

    #[error("run not found: {0}")]
    RunNotFound(String),
}

#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    #[error("{provider} is not configured. Add your key in Settings.")]
    NotConfigured { provider: String },

    #[error("{provider} is not available: {message}")]
    Unavailable { provider: String, message: String },

    #[error("failed to list models for {provider}: {message}")]
    ListFailed { provider: String, message: String },
}
