//! Locally stored API keys entered in Settings.
//! Values live only in `<app_data_dir>/keys.json`, are never logged, and
//! override `.env` values for the matching provider.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::{Config, Secret, API_KEY_VARS};

pub const KEYS_FILE_NAME: &str = "keys.json";

/// Maps a model provider id to the environment variable that holds its key.
pub fn env_name_for_provider(provider_id: &str) -> Option<&'static str> {
    match provider_id {
        "claude" => Some("ANTHROPIC_API_KEY"),
        "codex" => Some("OPENAI_API_KEY"),
        "antigravity" => Some("GEMINI_API_KEY"),
        _ => None,
    }
}

/// Maps an environment variable back to its provider id.
pub fn provider_for_env_name(env_name: &str) -> Option<&'static str> {
    match env_name {
        "ANTHROPIC_API_KEY" => Some("claude"),
        "OPENAI_API_KEY" => Some("codex"),
        "GEMINI_API_KEY" => Some("antigravity"),
        _ => None,
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct KeyFile {
    #[serde(flatten)]
    keys: BTreeMap<String, String>,
}

/// Local key store. `Debug` only prints the names of stored keys.
#[derive(Clone)]
pub struct KeyStore {
    path: PathBuf,
    keys: BTreeMap<String, Secret>,
}

impl fmt::Debug for KeyStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<&str> = self.keys.keys().map(String::as_str).collect();
        f.debug_struct("KeyStore")
            .field("path", &self.path)
            .field("keys", &names)
            .finish()
    }
}

impl KeyStore {
    pub fn load(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let keys = match std::fs::read_to_string(&path) {
            Ok(content) => match serde_json::from_str::<KeyFile>(&content) {
                Ok(file) => file
                    .keys
                    .into_iter()
                    .filter_map(|(name, value)| {
                        let trimmed = value.trim();
                        if trimmed.is_empty() {
                            None
                        } else {
                            Some((name, Secret::new(trimmed)))
                        }
                    })
                    .collect(),
                Err(err) => {
                    tracing::warn!(error = %err, "keys file is corrupt, ignoring it");
                    BTreeMap::new()
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(err) => {
                tracing::warn!(error = %err, "failed to read keys file");
                BTreeMap::new()
            }
        };
        Self { path, keys }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn get(&self, env_name: &str) -> Option<&Secret> {
        self.keys.get(env_name)
    }

    pub fn has(&self, env_name: &str) -> bool {
        self.keys.contains_key(env_name)
    }

    /// Sets (or removes, when `value` is empty) one key and persists the file.
    pub fn set(&mut self, env_name: &str, value: Option<&str>) -> Result<(), String> {
        if !API_KEY_VARS.contains(&env_name) {
            return Err(format!("unknown key: {env_name}"));
        }
        let trimmed = value.map(str::trim).filter(|v| !v.is_empty());
        match trimmed {
            Some(secret) => {
                self.keys.insert(env_name.to_string(), Secret::new(secret));
            }
            None => {
                self.keys.remove(env_name);
            }
        }
        self.save()
    }

    /// Applies stored keys on top of a config loaded from `.env`.
    pub fn apply_to(&self, config: &mut Config) {
        for env_name in API_KEY_VARS {
            if let Some(secret) = self.keys.get(env_name) {
                config.set_key(env_name, Some(secret.expose()));
            }
        }
    }

    fn save(&self) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
        }
        let file = KeyFile {
            keys: self
                .keys
                .iter()
                .map(|(name, secret)| (name.clone(), secret.expose().to_string()))
                .collect(),
        };
        let json = serde_json::to_string_pretty(&file).map_err(|err| err.to_string())?;
        let tmp = self.path.with_extension("tmp");
        std::fs::write(&tmp, json).map_err(|err| err.to_string())?;
        std::fs::rename(&tmp, &self.path).map_err(|err| err.to_string())?;
        restrict_permissions(&self.path);
        Ok(())
    }
}

#[cfg(unix)]
fn restrict_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(metadata) = std::fs::metadata(path) {
        let mut perms = metadata.permissions();
        perms.set_mode(0o600);
        let _ = std::fs::set_permissions(path, perms);
    }
}

#[cfg(not(unix))]
fn restrict_permissions(_path: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_path(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "xmax-keys-test-{}-{}-{name}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir.join(KEYS_FILE_NAME)
    }

    #[test]
    fn saves_loads_and_overrides_config_keys() {
        let path = temp_path("roundtrip");
        let mut store = KeyStore::load(&path);
        assert!(!store.has("ANTHROPIC_API_KEY"));

        store
            .set("ANTHROPIC_API_KEY", Some("  test-saved-key  "))
            .expect("save key");
        assert!(path.is_file());
        let raw = fs::read_to_string(&path).expect("read keys file");
        assert!(raw.contains("test-saved-key"));

        let reloaded = KeyStore::load(&path);
        assert_eq!(
            reloaded.get("ANTHROPIC_API_KEY").map(Secret::expose),
            Some("test-saved-key")
        );

        let mut config = Config::default();
        config.set_key("ANTHROPIC_API_KEY", Some("from-dotenv"));
        reloaded.apply_to(&mut config);
        assert_eq!(
            config.anthropic_api_key.as_ref().map(Secret::expose),
            Some("test-saved-key")
        );

        let debug = format!("{reloaded:?}");
        assert!(!debug.contains("test-saved-key"), "debug leaked key: {debug}");
        assert!(debug.contains("ANTHROPIC_API_KEY"), "debug was: {debug}");

        fs::remove_dir_all(path.parent().expect("parent")).ok();
    }

    #[test]
    fn empty_value_removes_key_and_unknown_names_fail() {
        let path = temp_path("remove");
        let mut store = KeyStore::load(&path);
        store.set("OPENAI_API_KEY", Some("test-openai")).expect("save");
        store.set("OPENAI_API_KEY", Some("   ")).expect("clear");
        assert!(!store.has("OPENAI_API_KEY"));
        let reloaded = KeyStore::load(&path);
        assert!(!reloaded.has("OPENAI_API_KEY"));

        let err = store.set("SOMETHING_ELSE", Some("x")).expect_err("unknown key");
        assert!(err.contains("unknown key"), "error was: {err}");

        fs::remove_dir_all(path.parent().expect("parent")).ok();
    }

    #[test]
    fn provider_mapping_is_symmetric() {
        for provider in ["claude", "codex", "antigravity"] {
            let env = env_name_for_provider(provider).expect("env name");
            assert_eq!(provider_for_env_name(env), Some(provider));
        }
        assert_eq!(env_name_for_provider("opencode"), None);
        assert_eq!(provider_for_env_name("XMAX_TIMEOUT_SECS"), None);
    }
}
