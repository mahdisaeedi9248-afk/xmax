use std::collections::HashMap;
use std::fmt;
use std::path::Path;

use crate::error::CoreError;

pub const DEFAULT_TIMEOUT_SECS: u64 = 600;
pub const ENV_FILE_NAME: &str = ".env";
pub const TIMEOUT_ENV_KEY: &str = "XMAX_TIMEOUT_SECS";
pub const API_KEY_VARS: [&str; 3] = ["ANTHROPIC_API_KEY", "OPENAI_API_KEY", "GEMINI_API_KEY"];

/// Wraps an API key so it can never leak through `Debug` output or logs.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub anthropic_api_key: Option<Secret>,
    pub openai_api_key: Option<Secret>,
    pub gemini_api_key: Option<Secret>,
    pub timeout_secs: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            anthropic_api_key: None,
            openai_api_key: None,
            gemini_api_key: None,
            timeout_secs: DEFAULT_TIMEOUT_SECS,
        }
    }
}

impl Config {
    /// Reads configuration from the process environment.
    pub fn from_env() -> Self {
        let timeout_secs = match std::env::var(TIMEOUT_ENV_KEY) {
            Ok(raw) => match parse_timeout(&raw) {
                Ok(value) => value,
                Err(reason) => {
                    tracing::warn!(key = TIMEOUT_ENV_KEY, %reason, "ignoring invalid timeout, using default");
                    DEFAULT_TIMEOUT_SECS
                }
            },
            Err(_) => DEFAULT_TIMEOUT_SECS,
        };
        Self {
            anthropic_api_key: secret_from(std::env::var("ANTHROPIC_API_KEY").ok()),
            openai_api_key: secret_from(std::env::var("OPENAI_API_KEY").ok()),
            gemini_api_key: secret_from(std::env::var("GEMINI_API_KEY").ok()),
            timeout_secs,
        }
    }

    /// Loads `<dir>/.env`. A missing file is a clear error, never a panic.
    pub fn load(dir: impl AsRef<Path>) -> Result<Self, CoreError> {
        Self::from_dotenv(dir.as_ref().join(ENV_FILE_NAME))
    }

    pub fn from_dotenv(path: impl AsRef<Path>) -> Result<Self, CoreError> {
        let path = path.as_ref();
        let content = std::fs::read_to_string(path).map_err(|source| {
            if source.kind() == std::io::ErrorKind::NotFound {
                CoreError::ConfigNotFound {
                    path: path.to_path_buf(),
                }
            } else {
                CoreError::ConfigRead {
                    path: path.to_path_buf(),
                    source,
                }
            }
        })?;
        let vars = parse_dotenv(&content, path)?;
        let timeout_secs = match vars.get(TIMEOUT_ENV_KEY) {
            Some(raw) if !raw.trim().is_empty() => {
                parse_timeout(raw).map_err(|reason| CoreError::ConfigValue {
                    key: TIMEOUT_ENV_KEY.to_string(),
                    reason,
                })?
            }
            _ => DEFAULT_TIMEOUT_SECS,
        };
        tracing::debug!(path = %path.display(), "loaded config");
        Ok(Self {
            anthropic_api_key: secret_from(vars.get("ANTHROPIC_API_KEY").cloned()),
            openai_api_key: secret_from(vars.get("OPENAI_API_KEY").cloned()),
            gemini_api_key: secret_from(vars.get("GEMINI_API_KEY").cloned()),
            timeout_secs,
        })
    }

    /// True when the main harness (Claude Code) has a key configured.
    pub fn is_ready(&self) -> bool {
        self.anthropic_api_key.is_some()
    }

    /// Names of key variables that are missing or empty. Never returns values.
    pub fn missing_keys(&self) -> Vec<&'static str> {
        let mut missing = Vec::new();
        if self.anthropic_api_key.is_none() {
            missing.push("ANTHROPIC_API_KEY");
        }
        if self.openai_api_key.is_none() {
            missing.push("OPENAI_API_KEY");
        }
        if self.gemini_api_key.is_none() {
            missing.push("GEMINI_API_KEY");
        }
        missing
    }

    /// Sets or clears one key by its environment variable name.
    /// Returns false for names that are not API key variables.
    pub fn set_key(&mut self, env_name: &str, value: Option<&str>) -> bool {
        let secret = secret_from(value.map(str::to_string));
        match env_name {
            "ANTHROPIC_API_KEY" => {
                self.anthropic_api_key = secret;
                true
            }
            "OPENAI_API_KEY" => {
                self.openai_api_key = secret;
                true
            }
            "GEMINI_API_KEY" => {
                self.gemini_api_key = secret;
                true
            }
            _ => false,
        }
    }

    /// The key that belongs to a model provider, if any.
    pub fn key_for_provider(&self, provider_id: &str) -> Option<&Secret> {
        match provider_id {
            "claude" => self.anthropic_api_key.as_ref(),
            "codex" => self.openai_api_key.as_ref(),
            "antigravity" => self.gemini_api_key.as_ref(),
            _ => None,
        }
    }
}

fn secret_from(value: Option<String>) -> Option<Secret> {
    value
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .map(Secret::new)
}

fn parse_timeout(raw: &str) -> Result<u64, String> {
    let trimmed = raw.trim();
    let value: u64 = trimmed
        .parse()
        .map_err(|_| format!("expected a whole number of seconds, got {trimmed:?}"))?;
    if value == 0 {
        return Err("timeout must be greater than zero".to_string());
    }
    Ok(value)
}

fn parse_dotenv(content: &str, path: &Path) -> Result<HashMap<String, String>, CoreError> {
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    let mut vars = HashMap::new();
    for (index, raw_line) in content.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line
            .strip_prefix("export ")
            .map(str::trim_start)
            .unwrap_or(line);
        let Some((key, value)) = line.split_once('=') else {
            return Err(CoreError::ConfigParse {
                path: path.to_path_buf(),
                line: index + 1,
            });
        };
        let key = key.trim();
        if key.is_empty() || key.contains(char::is_whitespace) {
            return Err(CoreError::ConfigParse {
                path: path.to_path_buf(),
                line: index + 1,
            });
        }
        vars.insert(key.to_string(), unquote(value.trim()).to_string());
    }
    Ok(vars)
}

fn unquote(value: &str) -> &str {
    for quote in ['"', '\''] {
        if value.len() >= 2 && value.starts_with(quote) && value.ends_with(quote) {
            return &value[1..value.len() - 1];
        }
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "xmax-config-test-{}-{}-{name}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn loads_keys_from_dotenv() {
        let dir = temp_dir("loads");
        let path = dir.join(".env");
        fs::write(
            &path,
            "ANTHROPIC_API_KEY=test-anthropic-fake\nOPENAI_API_KEY=test-openai-fake\nGEMINI_API_KEY=test-gemini-fake\n",
        )
        .expect("write .env");

        let config = Config::from_dotenv(&path).expect("config loads");
        assert_eq!(
            config.anthropic_api_key.as_ref().map(Secret::expose),
            Some("test-anthropic-fake")
        );
        assert_eq!(
            config.openai_api_key.as_ref().map(Secret::expose),
            Some("test-openai-fake")
        );
        assert_eq!(
            config.gemini_api_key.as_ref().map(Secret::expose),
            Some("test-gemini-fake")
        );
        assert!(config.is_ready());
        assert!(config.missing_keys().is_empty());
        assert_eq!(config.timeout_secs, DEFAULT_TIMEOUT_SECS);

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn load_reads_env_file_from_directory() {
        let dir = temp_dir("load-dir");
        fs::write(dir.join(".env"), "ANTHROPIC_API_KEY=test-fake\n").expect("write .env");

        let config = Config::load(&dir).expect("config loads from dir");
        assert!(config.is_ready());

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn missing_dotenv_returns_clear_error() {
        let dir = temp_dir("missing");
        let err = Config::load(&dir).expect_err("missing .env must be an error");
        assert!(matches!(err, CoreError::ConfigNotFound { .. }));
        let message = err.to_string();
        assert!(message.contains(".env"), "message was: {message}");
        assert!(message.contains("not found"), "message was: {message}");

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn empty_values_are_treated_as_missing() {
        let dir = temp_dir("empty");
        let path = dir.join(".env");
        fs::write(&path, "ANTHROPIC_API_KEY=\nOPENAI_API_KEY=   \n").expect("write .env");

        let config = Config::from_dotenv(&path).expect("config loads");
        assert!(config.anthropic_api_key.is_none());
        assert!(config.openai_api_key.is_none());
        assert!(!config.is_ready());
        assert_eq!(
            config.missing_keys(),
            vec!["ANTHROPIC_API_KEY", "OPENAI_API_KEY", "GEMINI_API_KEY"]
        );

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn debug_output_redacts_secrets() {
        let dir = temp_dir("redact");
        let path = dir.join(".env");
        fs::write(&path, "ANTHROPIC_API_KEY=test-super-secret-value\n").expect("write .env");

        let config = Config::from_dotenv(&path).expect("config loads");
        let debug = format!("{config:?}");
        assert!(!debug.contains("test-super-secret-value"), "debug leaked key: {debug}");
        assert!(debug.contains("<redacted>"), "debug was: {debug}");

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn parses_quotes_export_comments_and_bom() {
        let dir = temp_dir("syntax");
        let path = dir.join(".env");
        fs::write(
            &path,
            "\u{feff}# comment\n\nexport ANTHROPIC_API_KEY=\"test-double\"\nOPENAI_API_KEY='test-single'\nXMAX_TIMEOUT_SECS=120\n",
        )
        .expect("write .env");

        let config = Config::from_dotenv(&path).expect("config loads");
        assert_eq!(
            config.anthropic_api_key.as_ref().map(Secret::expose),
            Some("test-double")
        );
        assert_eq!(
            config.openai_api_key.as_ref().map(Secret::expose),
            Some("test-single")
        );
        assert_eq!(config.timeout_secs, 120);

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn invalid_line_reports_line_number() {
        let dir = temp_dir("badline");
        let path = dir.join(".env");
        fs::write(&path, "# ok\nANTHROPIC_API_KEY=test-fake\nnot a pair\n").expect("write .env");

        let err = Config::from_dotenv(&path).expect_err("malformed line must fail");
        match err {
            CoreError::ConfigParse { line, .. } => assert_eq!(line, 3),
            other => panic!("unexpected error: {other}"),
        }

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn invalid_timeout_reports_clear_error() {
        let dir = temp_dir("badtimeout");
        let path = dir.join(".env");
        fs::write(&path, "XMAX_TIMEOUT_SECS=soon\n").expect("write .env");

        let err = Config::from_dotenv(&path).expect_err("invalid timeout must fail");
        assert!(matches!(err, CoreError::ConfigValue { .. }));
        assert!(err.to_string().contains("XMAX_TIMEOUT_SECS"));

        fs::remove_dir_all(&dir).ok();
    }
}
