//! `config.toml` in the data directory.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::message::Protocol;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// The provider used when none is named.
    pub default: Option<String>,
    pub providers: BTreeMap<String, Provider>,
    pub limits: Limits,
    pub mcp_servers: BTreeMap<String, McpServer>,
}

/// A Model Context Protocol server: a program to start, or an address.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct McpServer {
    pub command: Option<String>,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub url: Option<String>,
    pub headers: BTreeMap<String, String>,
    #[serde(default = "yes")]
    pub enabled: bool,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Provider {
    pub protocol: Protocol,
    /// Full API prefix including any version segment (`/v1`, `/v1beta`, etc.).
    /// Request paths are appended directly without inserting a version segment.
    pub base_url: String,
    /// Legacy compatibility flag kept so older `config.toml` files still parse;
    /// request URLs are always constructed directly from `base_url`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub exact_url: bool,
    /// The model new conversations use; the first of `models` if unset.
    #[serde(default)]
    pub model: String,
    /// The models this service offers, each with its own limits.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<Model>,
    /// The environment variable that holds the key.
    pub api_key_env: Option<String>,
    pub api_key: Option<String>,
    #[serde(default = "default_max_output_tokens")]
    pub max_output_tokens: u64,
    #[serde(default = "default_context_window")]
    pub context_window: u64,
    /// Extra request headers. They replace the defaults of the same name.
    /// A value of `{session_uuid}` expands to a stable UUID for each conversation.
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// Merged into every request body, for thinking and similar settings.
    #[serde(default)]
    pub extra_body: serde_json::Map<String, serde_json::Value>,
    /// "codex" or "standard"; by default chosen from the model's name.
    pub toolset: Option<String>,
}

/// One model of a service. What is unset is as the service has it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Model {
    pub id: String,
    /// Omit to use the service's default API on the shared base URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<Protocol>,
    /// The name menus show.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
    /// Whether it takes images.
    #[serde(default = "yes", skip_serializing_if = "Clone::clone")]
    pub images: bool,
    /// The service sells faster processing of this model, to be chosen for a
    /// conversation.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fast: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ultrafast: bool,
    /// Effort level to the value the service takes. An empty value says the
    /// model does not have the level.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub thinking: BTreeMap<String, String>,
}

fn default_max_output_tokens() -> u64 {
    32_000
}

fn default_context_window() -> u64 {
    200_000
}

impl Provider {
    /// The listed model `id`, if the service lists it.
    pub fn listed(&self, id: &str) -> Option<&Model> {
        self.models.iter().find(|model| model.id == id)
    }

    /// Whether the active model accepts image inputs.
    pub fn supports_images(&self) -> bool {
        self.listed(&self.model).is_none_or(|model| model.images)
    }

    /// Apply once to a fresh copy of the service, before building a request.
    pub fn select(&mut self, id: &str) {
        id.clone_into(&mut self.model);
        if let Some(model) = self.listed(id) {
            let (window, output) = (model.context_window, model.max_output_tokens);
            self.protocol = model.protocol.unwrap_or(self.protocol);
            self.context_window = window.unwrap_or(self.context_window);
            self.max_output_tokens = output.unwrap_or(self.max_output_tokens);
        }
    }

    pub fn key(&self) -> Result<Option<String>, String> {
        if let Some(name) = &self.api_key_env {
            return match std::env::var(name) {
                Ok(value) if !value.is_empty() => Ok(Some(value)),
                _ => Err(format!("environment variable {name} is not set")),
            };
        }
        Ok(self.api_key.clone())
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    pub max_retries: u32,
    pub retry_base_ms: u64,
    pub retry_max_ms: u64,
    /// Upper bound for how long a request may go without meaningful progress
    /// (also used for hidden-reasoning turns that emit no thinking deltas).
    pub idle_timeout_ms: u64,
    /// Optional override for waiting on HTTP headers + first meaningful token/delta
    /// (0 = automatic: 45 s standard, 75 s heavy streamed thinking, `idle_timeout_ms`
    /// for heavy hidden reasoning, doubling on retries up to `idle_timeout_ms`).
    pub first_token_timeout_ms: u64,
    /// Optional override for max silence between meaningful deltas once output has
    /// started (0 = automatic: 45 s standard, 90 s heavy streamed thinking,
    /// `idle_timeout_ms` for heavy hidden reasoning).
    pub stream_idle_timeout_ms: u64,
    /// How much of a tool's output the model sees.
    pub tool_output_chars: usize,
    /// How long the model may go without news of a background task it is
    /// waiting for before it is woken to look.
    pub check_in_ms: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_retries: 10,
            retry_base_ms: 500,
            retry_max_ms: 32_000,
            idle_timeout_ms: 300_000,
            first_token_timeout_ms: 0,
            stream_idle_timeout_ms: 0,
            tool_output_chars: 30_000,
            check_in_ms: 600_000,
        }
    }
}

impl Limits {
    pub fn idle_timeout(&self) -> Duration {
        Duration::from_millis(self.idle_timeout_ms)
    }

    /// How long to wait from sending the request until the first real content,
    /// thinking, or tool-call delta arrives (immune to SSE comments and pings).
    /// Scales up on consecutive retry attempts so a rare huge cold prefill never
    /// traps the session in a retry loop.
    pub fn first_token_timeout(
        &self,
        heavy_thinking: bool,
        streams_thinking: bool,
        attempt: u32,
    ) -> Duration {
        let idle = self.idle_timeout();
        if self.first_token_timeout_ms > 0 {
            return Duration::from_millis(self.first_token_timeout_ms).min(idle);
        }
        let secs = match (heavy_thinking, streams_thinking) {
            (false, _) => 45,
            (true, true) => 75,
            (true, false) => return idle,
        };
        Duration::from_secs(secs << attempt.min(2)).min(idle)
    }

    /// How long a stream may stall without meaningful deltas once output has begun.
    /// A model that thinks hard without showing it may pause between its words.
    pub fn stream_idle_timeout(&self, heavy_thinking: bool, streams_thinking: bool) -> Duration {
        let idle = self.idle_timeout();
        if self.stream_idle_timeout_ms > 0 {
            return Duration::from_millis(self.stream_idle_timeout_ms).min(idle);
        }
        let secs = match (heavy_thinking, streams_thinking) {
            (false, _) => 45,
            (true, true) => 90,
            (true, false) => return idle,
        };
        Duration::from_secs(secs).min(idle)
    }
}

impl Config {
    pub fn parse(text: &str) -> Result<Config, String> {
        let mut config: Config = toml::from_str(text).map_err(|error| error.to_string())?;
        for (name, provider) in &mut config.providers {
            if provider.model.is_empty() {
                provider.model = provider
                    .models
                    .first()
                    .map(|model| model.id.clone())
                    .ok_or_else(|| format!("provider `{name}` names no model"))?;
            }
        }
        Ok(config)
    }

    /// A missing file is an empty configuration.
    pub fn load(path: &Path) -> Result<Config, String> {
        match std::fs::read_to_string(path) {
            Ok(text) => Config::parse(&text).map_err(|e| format!("{}: {e}", path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
            Err(error) => Err(format!("{}: {error}", path.display())),
        }
    }

    pub fn provider(&self, name: Option<&str>) -> Result<(String, Provider), String> {
        self.provider_for(name, None)
    }

    /// Resolve the requested model directly. Resolving the default model first
    /// would leak its protocol and limits into other models on the same service.
    pub fn provider_for(
        &self,
        name: Option<&str>,
        model: Option<&str>,
    ) -> Result<(String, Provider), String> {
        let (name, source) = match name.or(self.default.as_deref()) {
            Some(name) => self
                .providers
                .get_key_value(name)
                .ok_or_else(|| format!("provider `{name}` is not in config.toml"))?,
            None => self
                .providers
                .first_key_value()
                .filter(|_| self.providers.len() == 1)
                .ok_or("no provider is selected: set `default` in config.toml")?,
        };
        let mut provider = source.clone();
        provider.select(model.filter(|id| !id.is_empty()).unwrap_or(&source.model));
        Ok((name.clone(), provider))
    }

    /// Environment variables that must not reach the commands Iris runs.
    pub fn secret_env_names(&self) -> Vec<String> {
        self.providers
            .values()
            .filter_map(|provider| provider.api_key_env.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_overrides_never_become_service_defaults() {
        let config = Config::parse(
            r#"
            [providers.relay]
            protocol = "openai-chat"
            base_url = "https://example.org/v1"
            models = [
                {id = "first", protocol = "anthropic", context_window = 50000},
                {id = "second"},
                {id = "third", protocol = "openai-responses"},
            ]
            "#,
        )
        .unwrap();
        assert_eq!(
            config.provider(None).unwrap().1.protocol,
            Protocol::Anthropic
        );
        for id in ["second", "unlisted"] {
            let (_, model) = config.provider_for(None, Some(id)).unwrap();
            assert_eq!(model.protocol, Protocol::OpenaiChat);
            assert_eq!(model.context_window, default_context_window());
        }
        let (_, third) = config.provider_for(None, Some("third")).unwrap();
        assert_eq!(third.protocol, Protocol::OpenaiResponses);
    }

    #[test]
    fn phased_timeouts_adapt_to_thinking_mode_and_retries() {
        let limits = Limits::default();
        // Standard turns: 45s -> 90s -> 180s -> capped at 180s (<= 300s idle).
        assert_eq!(
            limits.first_token_timeout(false, false, 0),
            Duration::from_secs(45)
        );
        assert_eq!(
            limits.first_token_timeout(false, false, 1),
            Duration::from_secs(90)
        );
        assert_eq!(
            limits.first_token_timeout(false, false, 2),
            Duration::from_secs(180)
        );
        assert_eq!(
            limits.first_token_timeout(false, false, 5),
            Duration::from_secs(180)
        );
        // Heavy streamed thinking: 75s -> 150s -> 300s.
        assert_eq!(
            limits.first_token_timeout(true, true, 0),
            Duration::from_secs(75)
        );
        assert_eq!(
            limits.first_token_timeout(true, true, 1),
            Duration::from_secs(150)
        );
        assert_eq!(
            limits.first_token_timeout(true, true, 2),
            Duration::from_secs(300)
        );
        // Heavy hidden reasoning (no thinking deltas): keeps full idle ceiling.
        assert_eq!(
            limits.first_token_timeout(true, false, 0),
            Duration::from_secs(300)
        );
        // Stream idle timeouts: 45s standard, 90s heavy streamed thinking, and
        // the full ceiling where heavy thinking is hidden.
        assert_eq!(
            limits.stream_idle_timeout(false, false),
            Duration::from_secs(45)
        );
        assert_eq!(
            limits.stream_idle_timeout(true, true),
            Duration::from_secs(90)
        );
        assert_eq!(
            limits.stream_idle_timeout(true, false),
            Duration::from_secs(300)
        );

        // Lower idle_timeout_ms caps both phased timeouts cleanly.
        let tight = Limits {
            idle_timeout_ms: 400,
            ..Limits::default()
        };
        assert_eq!(
            tight.first_token_timeout(false, false, 0),
            Duration::from_millis(400)
        );
        assert_eq!(
            tight.stream_idle_timeout(true, true),
            Duration::from_millis(400)
        );

        // Explicit overrides take precedence (still capped by idle_timeout_ms).
        let custom = Limits {
            first_token_timeout_ms: 20_000,
            stream_idle_timeout_ms: 15_000,
            ..Limits::default()
        };
        assert_eq!(
            custom.first_token_timeout(true, false, 0),
            Duration::from_secs(20)
        );
        assert_eq!(
            custom.stream_idle_timeout(true, false),
            Duration::from_secs(15)
        );
    }
}
