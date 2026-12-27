use async_trait::async_trait;
use xmax_core::{Config, ModelInfo, ProviderError};

use crate::Provider;

pub struct CodexProvider {
    configured: bool,
}

impl CodexProvider {
    pub fn new(config: &Config) -> Self {
        Self {
            configured: config.openai_api_key.is_some(),
        }
    }
}

#[async_trait]
impl Provider for CodexProvider {
    fn id(&self) -> &'static str {
        "codex"
    }

    fn display_name(&self) -> &'static str {
        "Codex"
    }

    async fn list_models(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        Ok(vec![ModelInfo {
            id: "gpt-5.1-codex".to_string(),
            display_name: "gpt-5.1-codex".to_string(),
            provider_id: "codex".to_string(),
            vendor: "openai".to_string(),
        }])
    }

    async fn validate(&self) -> Result<bool, ProviderError> {
        Ok(self.configured)
    }
}
