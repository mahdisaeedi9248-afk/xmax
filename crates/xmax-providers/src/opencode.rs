use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use xmax_core::{kill_process_tree, resolve_binary, Config, ModelInfo, ProviderError};

use crate::Provider;

pub const OPENCODE_BINARY: &str = "opencode";
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(30);
const KILL_WAIT: Duration = Duration::from_secs(5);
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub struct OpenCodeProvider {
    configured: bool,
}

impl OpenCodeProvider {
    pub fn new(config: &Config) -> Self {
        Self {
            configured: config.anthropic_api_key.is_some()
                || config.openai_api_key.is_some()
                || config.gemini_api_key.is_some(),
        }
    }
}

#[async_trait]
impl Provider for OpenCodeProvider {
    fn id(&self) -> &'static str {
        "opencode"
    }

    fn display_name(&self) -> &'static str {
        "OpenCode"
    }

    /// Static fallback catalog. Real models come from `opencode models`
    /// (lazy, cached) and replace this list once refreshed.
    async fn list_models(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        Ok(static_models())
    }

    async fn validate(&self) -> Result<bool, ProviderError> {
        Ok(self.configured)
    }
}

/// Fallback models used before the first real `opencode models` refresh.
pub fn static_models() -> Vec<ModelInfo> {
    [
        "opencode/deepseek-v4.1-flash-free",
        "opencode/big-pickle",
        "opencode/nemotron-3.5-lightning-free",
        "nvidia/z-ai/glm-5.3-flash",
        "xingchi/gpt-5.4",
    ]
    .into_iter()
    .map(model_from_id)
    .collect()
}

pub fn model_from_id(id: &str) -> ModelInfo {
    let trimmed = id.trim();
    let (vendor, display) = match trimmed.split_once('/') {
        Some((vendor, rest)) => (vendor, rest),
        None => (trimmed, trimmed),
    };
    ModelInfo {
        id: trimmed.to_string(),
        display_name: display.to_string(),
        provider_id: "opencode".to_string(),
        vendor: vendor.to_string(),
    }
}

/// Parses `opencode models` output: one `provider/model` per line.
pub fn parse_models(output: &str) -> Vec<ModelInfo> {
    let mut models: Vec<ModelInfo> = Vec::new();
    for line in output.lines() {
        let line = line.trim();
        if line.is_empty() || !line.contains('/') || line.chars().any(char::is_whitespace) {
            continue;
        }
        if models.iter().any(|model| model.id == line) {
            continue;
        }
        models.push(model_from_id(line));
    }
    models
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthInfo {
    pub valid: bool,
    pub detail: String,
}

/// Parses `opencode auth list` output: `<Provider>  <Account>  stored`.
pub fn parse_auth(output: &str) -> AuthInfo {
    let mut providers: Vec<String> = Vec::new();
    for line in output.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let lower = line.to_lowercase();
        if !lower.contains("stored") && !lower.contains("api key") && !lower.contains("oauth") {
            continue;
        }
        let provider = line.split_whitespace().next().unwrap_or("").to_string();
        if !provider.is_empty() && !providers.iter().any(|known| known.eq_ignore_ascii_case(&provider)) {
            providers.push(provider);
        }
    }
    if providers.is_empty() {
        AuthInfo {
            valid: false,
            detail: "no stored credentials".to_string(),
        }
    } else {
        AuthInfo {
            valid: true,
            detail: format!("stored: {}", providers.join(", ")),
        }
    }
}

/// Runs `opencode models --standalone` and returns the real model list.
pub async fn fetch_models(binary: &str) -> Result<Vec<ModelInfo>, ProviderError> {
    let output = run_opencode(binary, &["models", "--standalone"]).await?;
    let models = parse_models(&output);
    if models.is_empty() {
        return Err(ProviderError::ListFailed {
            provider: "opencode".to_string(),
            message: "opencode models returned no models".to_string(),
        });
    }
    Ok(models)
}

/// Runs `opencode auth list --standalone` to check stored credentials.
pub async fn fetch_auth(binary: &str) -> Result<AuthInfo, ProviderError> {
    let output = run_opencode(binary, &["auth", "list", "--standalone"]).await?;
    Ok(parse_auth(&output))
}

async fn run_opencode(binary: &str, args: &[&str]) -> Result<String, ProviderError> {
    let program = resolve_binary(binary).ok_or_else(|| ProviderError::Unavailable {
        provider: "opencode".to_string(),
        message: format!("{binary} CLI not found on PATH"),
    })?;
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn().map_err(|err| ProviderError::Unavailable {
        provider: "opencode".to_string(),
        message: format!("failed to start {binary}: {err}"),
    })?;
    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();
    let stdout_task = tokio::spawn(async move {
        let mut buffer = String::new();
        if let Some(pipe) = stdout_pipe.as_mut() {
            let mut bytes = Vec::new();
            let _ = pipe.read_to_end(&mut bytes).await;
            buffer = String::from_utf8_lossy(&bytes).to_string();
        }
        buffer
    });
    let stderr_task = tokio::spawn(async move {
        let mut buffer = String::new();
        if let Some(pipe) = stderr_pipe.as_mut() {
            let mut bytes = Vec::new();
            let _ = pipe.read_to_end(&mut bytes).await;
            buffer = String::from_utf8_lossy(&bytes).to_string();
        }
        buffer
    });

    let status = match tokio::time::timeout(FETCH_TIMEOUT, child.wait()).await {
        Ok(Ok(status)) => status,
        Ok(Err(err)) => {
            return Err(ProviderError::ListFailed {
                provider: "opencode".to_string(),
                message: format!("failed to wait for {binary}: {err}"),
            });
        }
        Err(_) => {
            if let Some(pid) = child.id() {
                kill_process_tree(pid);
            }
            let _ = child.start_kill();
            let _ = tokio::time::timeout(KILL_WAIT, child.wait()).await;
            return Err(ProviderError::ListFailed {
                provider: "opencode".to_string(),
                message: format!("{binary} {} timed out after {}s", args.join(" "), FETCH_TIMEOUT.as_secs()),
            });
        }
    };
    let stdout = stdout_task.await.unwrap_or_default();
    let stderr = stderr_task.await.unwrap_or_default();
    if !status.success() {
        let tail = stderr.trim().chars().take(300).collect::<String>();
        return Err(ProviderError::ListFailed {
            provider: "opencode".to_string(),
            message: if tail.is_empty() {
                format!("{binary} exited with code {:?}", status.code())
            } else {
                format!("{binary} exited with code {:?}: {tail}", status.code())
            },
        });
    }
    Ok(stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_models_reads_provider_slash_model_lines() {
        let output = "nvidia/z-ai/glm-5.3-flash\nopencode/big-pickle\n\nnot a model line\nopencode/big-pickle\nollama/qwen3:1.7b\n";
        let models = parse_models(output);
        let ids: Vec<&str> = models.iter().map(|model| model.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "nvidia/z-ai/glm-5.3-flash",
                "opencode/big-pickle",
                "ollama/qwen3:1.7b"
            ]
        );
        assert_eq!(models[0].vendor, "nvidia");
        assert_eq!(models[0].display_name, "z-ai/glm-5.3-flash");
        assert_eq!(models[1].vendor, "opencode");
        assert_eq!(models[1].display_name, "big-pickle");
        assert!(models.iter().all(|model| model.provider_id == "opencode"));
    }

    #[test]
    fn parse_auth_reports_stored_providers() {
        let output = "Nvidia    Nvidia                      stored\nOpenCode  Default                     stored\nOpenCode  API key                     stored\n";
        let auth = parse_auth(output);
        assert!(auth.valid);
        assert!(auth.detail.contains("Nvidia"));
        assert!(auth.detail.contains("OpenCode"));

        let empty = parse_auth("No credentials found\n");
        assert!(!empty.valid);
    }

    #[test]
    fn static_fallback_models_are_real_opencode_ids() {
        let models = static_models();
        assert!(!models.is_empty());
        assert!(models.iter().all(|model| model.id.contains('/')));
        assert!(models.iter().any(|model| model.id == "opencode/deepseek-v4.1-flash-free"));
    }
}
