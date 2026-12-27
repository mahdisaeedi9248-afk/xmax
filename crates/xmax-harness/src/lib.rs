//! XMAX harnesses: Claude Code (main) and OpenCode (alternative).

pub mod claude_code;
pub mod opencode;
pub mod setup;

use async_trait::async_trait;
use tokio::sync::mpsc;
use xmax_core::{RunRequest, StreamEvent};

pub use xmax_core::HarnessError;

#[async_trait]
pub trait Harness: Send + Sync {
    /// Stable id: "claude-code" or "opencode".
    fn id(&self) -> &'static str;

    /// Display name shown in the UI.
    fn display_name(&self) -> &'static str;

    /// Whether the CLI is installed and reachable on this machine.
    async fn is_available(&self) -> bool;

    /// Runs one prompt and sends events to the channel until the process ends.
    /// Returning Ok means the process finished; execution errors are also
    /// reported as a `Failed` event.
    async fn run(
        &self,
        request: RunRequest,
        events: mpsc::Sender<StreamEvent>,
    ) -> Result<(), HarnessError>;

    /// Cancels an in-flight run by its run id.
    async fn cancel(&self, run_id: &str) -> Result<(), HarnessError>;

    /// Answers a pending tool permission request for a running prompt.
    /// Harnesses that cannot pause a run return an error.
    async fn resolve_permission(
        &self,
        _run_id: &str,
        _request_id: &str,
        _approved: bool,
    ) -> Result<(), HarnessError> {
        Err(HarnessError::InvalidRequest(
            "permission prompts are not supported by this harness".to_string(),
        ))
    }
}
