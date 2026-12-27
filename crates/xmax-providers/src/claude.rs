use async_trait::async_trait;
use xmax_core::{Config, ModelInfo, ProviderError};

use crate::Provider;

pub struct ClaudeProvider {
    configured: bool,
}

impl ClaudeProvider {
    pub fn new(config: &Config) -> Self {
        Self {
            configured: config.anthropic_api_key.is_some(),
        }
    }
}

#[async_trait]
impl Provider for ClaudeProvider {
    fn id(&self) -> &'static str {
        "claude"
    }

    fn display_name(&self) -> &'static str {
        "Claude"
    }

    async fn list_models(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        Ok(vec![
            ModelInfo {
                id: "claude-sonnet-4.5".to_string(),
                display_name: "claude-sonnet-4.5".to_string(),
                provider_id: "claude".to_string(),
                vendor: "anthropic".to_string(),
            },
            ModelInfo {
                id: "claude-opus-4.5".to_string(),
                display_name: "claude-opus-4.5".to_string(),
                provider_id: "claude".to_string(),
                vendor: "anthropic".to_string(),
            },
        ])
    }

    async fn validate(&self) -> Result<bool, ProviderError> {
        Ok(self.configured)
    }
}
