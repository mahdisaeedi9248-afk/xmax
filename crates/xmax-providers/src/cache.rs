//! On-disk cache for slow provider queries (`opencode models`, `opencode auth list`).
//! The cache is read synchronously at startup (fast) and refreshed lazily on demand.

use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use xmax_core::{now_unix, ModelInfo};

pub const CACHE_FILE_NAME: &str = "models_cache.json";
pub const CACHE_TTL_SECS: i64 = 24 * 60 * 60;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OpenCodeCache {
    #[serde(default)]
    pub models: Vec<ModelInfo>,
    #[serde(default)]
    pub auth_checked_at: Option<i64>,
    #[serde(default)]
    pub auth_valid: Option<bool>,
    #[serde(default)]
    pub auth_detail: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CacheData {
    #[serde(default)]
    pub fetched_at: Option<i64>,
    #[serde(default)]
    pub opencode: OpenCodeCache,
}

#[derive(Debug, Clone)]
pub struct ModelCache {
    path: PathBuf,
    data: CacheData,
}

impl ModelCache {
    pub fn load(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let data = fs::read_to_string(&path)
            .ok()
            .and_then(|content| serde_json::from_str::<CacheData>(&content).ok())
            .unwrap_or_default();
        Self { path, data }
    }

    pub fn data(&self) -> &CacheData {
        &self.data
    }

    pub fn set_data(&mut self, data: CacheData) -> Result<(), String> {
        self.save(&data)?;
        self.data = data;
        Ok(())
    }

    pub fn is_stale(&self) -> bool {
        match self.data.fetched_at {
            Some(at) => now_unix() - at > CACHE_TTL_SECS,
            None => true,
        }
    }

    fn save(&self, data: &CacheData) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(|err| err.to_string())?;
        }
        let json = serde_json::to_string_pretty(data).map_err(|err| err.to_string())?;
        let tmp = self.path.with_extension("tmp");
        fs::write(&tmp, json).map_err(|err| err.to_string())?;
        fs::rename(&tmp, &self.path).map_err(|err| err.to_string())?;
        Ok(())
    }
}
