//! XMAX model providers: Claude, OpenCode, Codex, Antigravity.
//! Providers supply models only; harnesses decide how a prompt runs.

pub mod antigravity;
pub mod cache;
pub mod claude;
pub mod codex;
pub mod opencode;

use async_trait::async_trait;
use serde::Serialize;
use xmax_core::{now_unix, resolve_binary, Config, ModelInfo};

pub use cache::{CacheData, ModelCache, OpenCodeCache, CACHE_FILE_NAME, CACHE_TTL_SECS};
pub use xmax_core::ProviderError;

#[async_trait]
pub trait Provider: Send + Sync {
    /// Stable id: "claude" | "opencode" | "codex" | "antigravity".
    fn id(&self) -> &'static str;

    /// Display name of the group in the model picker.
    fn display_name(&self) -> &'static str;

    /// Selectable models for this provider. Must be fast (no subprocesses);
    /// slow real lists are fetched lazily through `refresh_catalog`.
    async fn list_models(&self) -> Result<Vec<ModelInfo>, ProviderError>;

    /// Whether the key or connection for this provider is valid.
    async fn validate(&self) -> Result<bool, ProviderError>;
}

#[derive(Debug, Clone, Serialize)]
pub struct ProviderCatalog {
    pub id: String,
    pub display_name: String,
    pub models: Vec<ModelInfo>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProviderStatus {
    pub id: String,
    pub display_name: String,
    pub configured: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RefreshResult {
    pub providers: Vec<ProviderCatalog>,
    pub statuses: Vec<ProviderStatus>,
    pub fetched_at: Option<i64>,
    pub errors: Vec<String>,
}

/// All providers in picker order: Claude, OpenCode, Codex, Antigravity.
pub fn all(config: &Config) -> Vec<Box<dyn Provider>> {
    vec![
        Box::new(claude::ClaudeProvider::new(config)),
        Box::new(opencode::OpenCodeProvider::new(config)),
        Box::new(codex::CodexProvider::new(config)),
        Box::new(antigravity::AntigravityProvider::new(config)),
    ]
}

/// Builds the grouped model catalog from the providers' static lists.
pub async fn catalog(config: &Config) -> Vec<ProviderCatalog> {
    let mut out = Vec::new();
    for provider in all(config) {
        let models = match provider.list_models().await {
            Ok(models) => models,
            Err(err) => {
                tracing::warn!(provider = provider.id(), error = %err, "failed to list models");
                Vec::new()
            }
        };
        out.push(ProviderCatalog {
            id: provider.id().to_string(),
            display_name: provider.display_name().to_string(),
            models,
        });
    }
    out
}

/// Fast catalog for startup and prompt validation: cached real models when
/// present, static fallback otherwise. Never spawns a subprocess.
pub async fn catalog_cached(config: &Config, cache: &ModelCache) -> Vec<ProviderCatalog> {
    let mut out = Vec::new();
    for provider in all(config) {
        let mut models = match provider.list_models().await {
            Ok(models) => models,
            Err(err) => {
                tracing::warn!(provider = provider.id(), error = %err, "failed to list models");
                Vec::new()
            }
        };
        if provider.id() == "opencode" && !cache.data().opencode.models.is_empty() {
            models = cache.data().opencode.models.clone();
        }
        out.push(ProviderCatalog {
            id: provider.id().to_string(),
            display_name: provider.display_name().to_string(),
            models,
        });
    }
    out
}

/// Refreshes slow provider data (`opencode models`, `opencode auth list`),
/// persists it to the cache and returns the updated catalog and statuses.
pub async fn refresh_catalog(config: &Config, cache: &mut ModelCache) -> RefreshResult {
    let mut errors = Vec::new();
    let mut data = cache.data().clone();
    let now = now_unix();
    match opencode::fetch_models(opencode::OPENCODE_BINARY).await {
        Ok(models) => {
            data.opencode.models = models;
            data.fetched_at = Some(now);
        }
        Err(err) => errors.push(err.to_string()),
    }
    match opencode::fetch_auth(opencode::OPENCODE_BINARY).await {
        Ok(auth) => {
            data.opencode.auth_checked_at = Some(now);
            data.opencode.auth_valid = Some(auth.valid);
            data.opencode.auth_detail = Some(auth.detail);
        }
        Err(err) => errors.push(err.to_string()),
    }
    if let Err(err) = cache.set_data(data) {
        errors.push(format!("failed to save model cache: {err}"));
    }
    let providers = catalog_cached(config, cache).await;
    let statuses = statuses(config, cache);
    RefreshResult {
        providers,
        statuses,
        fetched_at: cache.data().fetched_at,
        errors,
    }
}

/// Per-provider configuration status. Uses only fast checks and cached data.
pub fn statuses(config: &Config, cache: &ModelCache) -> Vec<ProviderStatus> {
    let cli_found = resolve_binary(opencode::OPENCODE_BINARY).is_some();
    let data = cache.data();
    let has_any_key = config.anthropic_api_key.is_some()
        || config.openai_api_key.is_some()
        || config.gemini_api_key.is_some();
    let opencode_configured = cli_found && (data.opencode.auth_valid == Some(true) || has_any_key);
    let opencode_detail = if !cli_found {
        "opencode CLI not found on PATH".to_string()
    } else {
        match (data.opencode.auth_valid, data.opencode.auth_detail.as_deref()) {
            (Some(true), Some(detail)) => format!("CLI found, {detail}"),
            (Some(true), None) => "CLI found, credentials stored".to_string(),
            (Some(false), _) => "CLI found, no stored credentials (run opencode auth login)".to_string(),
            (None, _) => "CLI found, credentials not checked yet".to_string(),
        }
    };
    vec![
        ProviderStatus {
            id: "claude".to_string(),
            display_name: "Claude".to_string(),
            configured: config.anthropic_api_key.is_some(),
            detail: key_detail(config.anthropic_api_key.is_some(), "ANTHROPIC_API_KEY"),
        },
        ProviderStatus {
            id: "opencode".to_string(),
            display_name: "OpenCode".to_string(),
            configured: opencode_configured,
            detail: opencode_detail,
        },
        ProviderStatus {
            id: "codex".to_string(),
            display_name: "Codex".to_string(),
            configured: config.openai_api_key.is_some(),
            detail: key_detail(config.openai_api_key.is_some(), "OPENAI_API_KEY"),
        },
        ProviderStatus {
            id: "antigravity".to_string(),
            display_name: "Antigravity".to_string(),
            configured: config.gemini_api_key.is_some(),
            detail: key_detail(config.gemini_api_key.is_some(), "GEMINI_API_KEY"),
        },
    ]
}

fn key_detail(present: bool, env_name: &str) -> String {
    if present {
        "key set".to_string()
    } else {
        format!("{env_name} not set")
    }
}

pub fn model_provider(catalog: &[ProviderCatalog], model_id: &str) -> Option<String> {
    catalog
        .iter()
        .find(|provider| provider.models.iter().any(|model| model.id == model_id))
        .map(|provider| provider.id.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn catalog_groups_models_by_provider_in_order() {
        let catalog = catalog(&Config::default()).await;
        let ids: Vec<&str> = catalog.iter().map(|provider| provider.id.as_str()).collect();
        assert_eq!(ids, vec!["claude", "opencode", "codex", "antigravity"]);
        assert!(catalog
            .iter()
            .all(|provider| !provider.models.is_empty()));
        assert!(catalog
            .iter()
            .all(|provider| provider.models.iter().all(|model| model.provider_id == provider.id)));
        assert_eq!(
            model_provider(&catalog, "claude-sonnet-4.5").as_deref(),
            Some("claude")
        );
        assert_eq!(
            model_provider(&catalog, "opencode/deepseek-v4.1-flash-free").as_deref(),
            Some("opencode")
        );
        assert_eq!(model_provider(&catalog, "missing-model"), None);
    }

    #[tokio::test]
    async fn validate_reflects_configured_keys() {
        let empty = Config::default();
        for provider in all(&empty) {
            assert!(!provider.validate().await.unwrap_or(true), "{} should be unconfigured", provider.id());
        }
        let configured = Config {
            anthropic_api_key: Some(xmax_core::Secret::new("test-fake-key")),
            ..Config::default()
        };
        let providers = all(&configured);
        let claude = providers.iter().find(|provider| provider.id() == "claude").expect("claude provider");
        assert!(claude.validate().await.unwrap_or(false));
    }

    #[tokio::test]
    async fn cached_catalog_prefers_cached_opencode_models() {
        let dir = std::env::temp_dir().join(format!(
            "xmax-providers-test-{}-{}",
            std::process::id(),
            uuid_like()
        ));
        let path = dir.join(CACHE_FILE_NAME);
        let mut cache = ModelCache::load(&path);
        assert!(cache.is_stale());
        let fallback = catalog_cached(&Config::default(), &cache).await;
        let opencode_fallback = fallback
            .iter()
            .find(|provider| provider.id == "opencode")
            .expect("opencode group");
        assert!(opencode_fallback
            .models
            .iter()
            .any(|model| model.id == "opencode/deepseek-v4.1-flash-free"));

        let data = CacheData {
            fetched_at: Some(now_unix()),
            opencode: OpenCodeCache {
                models: vec![opencode::model_from_id("nvidia/z-ai/glm-5.3-flash")],
                auth_checked_at: Some(now_unix()),
                auth_valid: Some(true),
                auth_detail: Some("stored: Nvidia".to_string()),
            },
        };
        cache.set_data(data).expect("save cache");
        let reloaded = ModelCache::load(&path);
        assert!(!reloaded.is_stale());
        let cached = catalog_cached(&Config::default(), &reloaded).await;
        let opencode_cached = cached
            .iter()
            .find(|provider| provider.id == "opencode")
            .expect("opencode group");
        assert_eq!(opencode_cached.models.len(), 1);
        assert_eq!(opencode_cached.models[0].id, "nvidia/z-ai/glm-5.3-flash");

        let statuses = statuses(&Config::default(), &reloaded);
        let opencode_status = statuses
            .iter()
            .find(|status| status.id == "opencode")
            .expect("opencode status");
        assert!(opencode_status.detail.contains("stored: Nvidia"));

        std::fs::remove_dir_all(&dir).ok();
    }

    fn uuid_like() -> u128 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    }
}
