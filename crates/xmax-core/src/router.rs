use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::session::RunRequest;

pub const MAIN_HARNESS_ID: &str = "claude-code";
pub const ALTERNATIVE_HARNESS_ID: &str = "opencode";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct HarnessInfo {
    pub id: &'static str,
    pub display_name: &'static str,
    pub description: &'static str,
    pub is_default: bool,
}

pub const HARNESSES: &[HarnessInfo] = &[
    HarnessInfo {
        id: MAIN_HARNESS_ID,
        display_name: "Claude Code",
        description: "main harness",
        is_default: true,
    },
    HarnessInfo {
        id: ALTERNATIVE_HARNESS_ID,
        display_name: "OpenCode",
        description: "alternative harness",
        is_default: false,
    },
];

pub fn harnesses() -> &'static [HarnessInfo] {
    HARNESSES
}

pub fn harness_info(id: &str) -> Option<&'static HarnessInfo> {
    HARNESSES.iter().find(|harness| harness.id == id)
}

pub fn default_harness_id() -> &'static str {
    MAIN_HARNESS_ID
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelInfo {
    /// Value passed to the harness, e.g. "claude-sonnet-4.5" or "deepseek/deepseek-v4.1-flash".
    pub id: String,
    pub display_name: String,
    pub provider_id: String,
    /// Model vendor label shown on the right of the row, e.g. "anthropic".
    pub vendor: String,
}

/// Claude Code runs Claude models; OpenCode runs OpenCode-routed models.
pub fn harness_supports_provider(harness_id: &str, provider_id: &str) -> bool {
    match harness_id {
        MAIN_HARNESS_ID => provider_id == "claude",
        ALTERNATIVE_HARNESS_ID => provider_id == "opencode",
        _ => false,
    }
}

/// The harness that can run models of this provider, if any.
pub fn compatible_harness_for_provider(provider_id: &str) -> Option<&'static str> {
    match provider_id {
        "claude" => Some(MAIN_HARNESS_ID),
        "opencode" => Some(ALTERNATIVE_HARNESS_ID),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Selection {
    pub harness_id: String,
    pub model_id: Option<String>,
}

/// Per-run options beyond the prompt and selection.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunExtras {
    pub resume_session_id: Option<String>,
    pub plan_mode: bool,
    pub attachments: Vec<String>,
    pub auto_approve: bool,
}

#[derive(Debug, Clone)]
pub struct Router {
    default_harness: String,
}

impl Default for Router {
    fn default() -> Self {
        Self {
            default_harness: MAIN_HARNESS_ID.to_string(),
        }
    }
}

impl Router {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_default_harness(id: impl Into<String>) -> Result<Self, CoreError> {
        let id = id.into();
        if harness_info(&id).is_none() {
            return Err(CoreError::UnknownHarness(id));
        }
        Ok(Self {
            default_harness: id,
        })
    }

    pub fn default_harness(&self) -> &str {
        &self.default_harness
    }

    /// Picks the harness and model for the next run. A missing or empty
    /// harness falls back to the default (Claude Code); an empty model means
    /// the harness's own default model.
    pub fn resolve(
        &self,
        harness_id: Option<&str>,
        model_id: Option<&str>,
    ) -> Result<Selection, CoreError> {
        let harness_id = match harness_id.map(str::trim).filter(|id| !id.is_empty()) {
            Some(id) => id,
            None => self.default_harness.as_str(),
        };
        if harness_info(harness_id).is_none() {
            return Err(CoreError::UnknownHarness(harness_id.to_string()));
        }
        let model_id = model_id
            .map(str::trim)
            .filter(|model| !model.is_empty())
            .map(str::to_string);
        Ok(Selection {
            harness_id: harness_id.to_string(),
            model_id,
        })
    }

    pub fn build_run_request(
        &self,
        run_id: impl Into<String>,
        session_id: impl Into<String>,
        prompt: &str,
        selection: &Selection,
        working_dir: Option<String>,
        timeout_secs: u64,
    ) -> Result<RunRequest, CoreError> {
        self.build_run_request_with(
            run_id,
            session_id,
            prompt,
            selection,
            working_dir,
            timeout_secs,
            RunExtras::default(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn build_run_request_with(
        &self,
        run_id: impl Into<String>,
        session_id: impl Into<String>,
        prompt: &str,
        selection: &Selection,
        working_dir: Option<String>,
        timeout_secs: u64,
        extras: RunExtras,
    ) -> Result<RunRequest, CoreError> {
        if prompt.trim().is_empty() {
            return Err(CoreError::EmptyPrompt);
        }
        if harness_info(&selection.harness_id).is_none() {
            return Err(CoreError::UnknownHarness(selection.harness_id.clone()));
        }
        Ok(RunRequest {
            run_id: run_id.into(),
            session_id: session_id.into(),
            prompt: prompt.to_string(),
            model_id: selection.model_id.clone().unwrap_or_default(),
            working_dir,
            timeout_secs,
            resume_session_id: extras
                .resume_session_id
                .map(|id| id.trim().to_string())
                .filter(|id| !id.is_empty()),
            plan_mode: extras.plan_mode,
            attachments: extras.attachments,
            auto_approve: extras.auto_approve,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn main_harness_is_claude_code_and_default() {
        let router = Router::new();
        assert_eq!(router.default_harness(), "claude-code");
        let main = harness_info(MAIN_HARNESS_ID).expect("main harness registered");
        assert_eq!(main.display_name, "Claude Code");
        assert!(main.is_default);
        let alternative = harness_info(ALTERNATIVE_HARNESS_ID).expect("alternative registered");
        assert_eq!(alternative.display_name, "OpenCode");
        assert!(!alternative.is_default);
        assert_eq!(harnesses().len(), 2);
    }

    #[test]
    fn resolve_falls_back_to_main_harness() {
        let router = Router::new();
        let selection = router.resolve(None, None).expect("default selection");
        assert_eq!(selection.harness_id, "claude-code");
        assert_eq!(selection.model_id, None);

        let selection = router.resolve(Some("  "), Some("  ")).expect("blank selection");
        assert_eq!(selection.harness_id, "claude-code");
        assert_eq!(selection.model_id, None);
    }

    #[test]
    fn resolve_accepts_opencode_and_model() {
        let router = Router::new();
        let selection = router
            .resolve(Some("opencode"), Some(" deepseek/deepseek-v4.1-flash "))
            .expect("opencode selection");
        assert_eq!(selection.harness_id, "opencode");
        assert_eq!(selection.model_id.as_deref(), Some("deepseek/deepseek-v4.1-flash"));
    }

    #[test]
    fn resolve_rejects_unknown_harness() {
        let router = Router::new();
        let err = router.resolve(Some("codex"), None).expect_err("codex is not a harness");
        assert!(matches!(err, CoreError::UnknownHarness(_)));
        assert!(err.to_string().contains("codex"));
    }

    #[test]
    fn with_default_harness_validates_id() {
        assert!(Router::with_default_harness("opencode").is_ok());
        assert!(matches!(
            Router::with_default_harness("antigravity"),
            Err(CoreError::UnknownHarness(_))
        ));
    }

    #[test]
    fn build_run_request_uses_selection() {
        let router = Router::new();
        let selection = router
            .resolve(Some("claude-code"), Some("claude-sonnet-4.5"))
            .expect("selection");
        let request = router
            .build_run_request(
                "run-1",
                "session-1",
                "run tests",
                &selection,
                Some("C:\\code\\xmax".to_string()),
                600,
            )
            .expect("run request");
        assert_eq!(request.run_id, "run-1");
        assert_eq!(request.session_id, "session-1");
        assert_eq!(request.prompt, "run tests");
        assert_eq!(request.model_id, "claude-sonnet-4.5");
        assert_eq!(request.working_dir.as_deref(), Some("C:\\code\\xmax"));
        assert_eq!(request.timeout_secs, 600);
    }

    #[test]
    fn harness_provider_compatibility() {
        assert!(harness_supports_provider("claude-code", "claude"));
        assert!(!harness_supports_provider("claude-code", "opencode"));
        assert!(harness_supports_provider("opencode", "opencode"));
        assert!(!harness_supports_provider("opencode", "claude"));
        assert!(!harness_supports_provider("claude-code", "codex"));
        assert_eq!(compatible_harness_for_provider("claude"), Some("claude-code"));
        assert_eq!(compatible_harness_for_provider("opencode"), Some("opencode"));
        assert_eq!(compatible_harness_for_provider("antigravity"), None);
    }

    #[test]
    fn build_run_request_defaults_model_to_empty_and_rejects_empty_prompt() {
        let router = Router::new();
        let selection = router.resolve(None, None).expect("selection");
        let request = router
            .build_run_request("run-1", "session-1", "hello", &selection, None, 600)
            .expect("run request");
        assert_eq!(request.model_id, "");

        let err = router
            .build_run_request("run-1", "session-1", "   ", &selection, None, 600)
            .expect_err("empty prompt must fail");
        assert!(matches!(err, CoreError::EmptyPrompt));
    }

    #[test]
    fn build_run_request_carries_resume_plan_and_attachments() {
        let router = Router::new();
        let selection = router
            .resolve(Some("opencode"), Some("opencode/big-pickle"))
            .expect("selection");
        let request = router
            .build_run_request_with(
                "run-2",
                "session-2",
                "check @note.txt",
                &selection,
                Some("C:\\work\\proj".to_string()),
                600,
                RunExtras {
                    resume_session_id: Some(" ses_123 ".to_string()),
                    plan_mode: true,
                    attachments: vec!["C:\\work\\proj\\note.txt".to_string()],
                    auto_approve: true,
                },
            )
            .expect("run request");
        assert_eq!(request.resume_session_id.as_deref(), Some("ses_123"));
        assert!(request.plan_mode);
        assert_eq!(request.attachments, vec!["C:\\work\\proj\\note.txt".to_string()]);
        assert!(request.auto_approve);

        let plain = router
            .build_run_request("run-3", "session-3", "hi", &selection, None, 600)
            .expect("plain request");
        assert_eq!(plain.resume_session_id, None);
        assert!(!plain.plan_mode);
        assert!(plain.attachments.is_empty());
        assert!(!plain.auto_approve);
    }
}
