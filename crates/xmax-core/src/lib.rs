//! XMAX core: configuration, sessions, routing, files, git, and errors.
//! This crate has no dependency on the UI or on any specific CLI.

pub mod config;
pub mod error;
pub mod exec;
pub mod files;
pub mod git;
pub mod keys;
pub mod preview;
pub mod router;
pub mod session;

pub use config::{Config, Secret, DEFAULT_TIMEOUT_SECS};
pub use error::{CoreError, HarnessError, ProviderError};
pub use exec::{kill_process_tree, resolve_binary};
pub use files::{
    extract_mention_tokens, list_project_files, resolve_mentions, resolved_attachment_paths,
    Mention, ProjectFile,
};
pub use git::{CheckpointInfo, GitDiff, GitFile, GitStatus, RestoreReport};
pub use keys::{env_name_for_provider, provider_for_env_name, KeyStore, KEYS_FILE_NAME};
pub use preview::{edit_preview, tool_target};
pub use router::{
    compatible_harness_for_provider, default_harness_id, harness_info, harness_supports_provider,
    harnesses, HarnessInfo, ModelInfo, Router, RunExtras, Selection, ALTERNATIVE_HARNESS_ID,
    MAIN_HARNESS_ID,
};
pub use session::{
    now_unix, title_from_prompt, Message, MessagePage, Role, RunRequest, Session, SessionStore,
    SessionSummary, SessionView, StreamEvent,
};
