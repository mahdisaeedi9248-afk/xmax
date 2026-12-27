use async_trait::async_trait;
use xmax_core::{Config, ModelInfo, ProviderError};

use crate::Provider;

pub struct AntigravityProvider {
    configured: bool,
}

impl AntigravityProvider {
    pub fn new(config: &Config) -> Self {
        Self {
            configured: config.gemini_api_key.is_some(),
        }
    }
}

#[async_trait]
impl Provider for AntigravityProvider {
    fn id(&self) -> &'static str {
        "antigravity"
    }

    fn display_name(&self) -> &'static str {
        "Antigravity"
    }

    async fn list_models(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        Ok(vec![ModelInfo {
            id: "gemini-3-pro".to_string(),
            display_name: "gemini-3-pro".to_string(),
            provider_id: "antigravity".to_string(),
            vendor: "google".to_string(),
        }])
    }

    async fn validate(&self) -> Result<bool, ProviderError> {
        Ok(self.configured)
    }
}
