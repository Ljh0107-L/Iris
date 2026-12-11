//! `config.toml` in the data directory.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::message::Protocol;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// The provider used when none is named.
    pub default: Option<String>,
    #[serde(default)]
    pub providers: BTreeMap<String, Provider>,
    #[serde(default)]
    pub limits: Limits,
    #[serde(default)]
    pub mcp_servers: BTreeMap<String, McpServer>,
}

/// A Model Context Protocol server: a program to start, or an address.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpServer {
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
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
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// Merged into every request body, for thinking and similar settings.
    #[serde(default)]
    pub extra_body: serde_json::Map<String, serde_json::Value>,
    /// "codex" or "standard"; by default chosen from the model's name.
    pub toolset: Option<String>,
    /// What requests are signed with.
    #[serde(default, skip_serializing_if = "Auth::is_key")]
    pub auth: Auth,
}

/// What a service's requests are signed with.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Auth {
    /// An API key, or nothing.
    #[default]
    Key,
    /// The ChatGPT sign-in, which pays with the user's plan. It stays on this
    /// computer, and so do the models reached with it.
    Chatgpt,
}

impl Auth {
    fn is_key(&self) -> bool {
        *self == Auth::Key
    }
}

/// One model of a service. What is unset is as the service has it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Model {
    pub id: String,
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
    /// Kept for this computer: hosts reached over SSH neither get nor use it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub local_only: bool,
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

    /// Makes `id` the model to talk to, with its own limits. A model that is
    /// not listed keeps the service's.
    pub fn select(&mut self, id: &str) {
        self.model = id.to_string();
        if let Some(model) = self.listed(id) {
            let (window, output) = (model.context_window, model.max_output_tokens);
            self.context_window = window.unwrap_or(self.context_window);
            self.max_output_tokens = output.unwrap_or(self.max_output_tokens);
        }
    }

    /// Keeps every model for this computer, at the speed the plan gives.
    fn keep_here(&mut self) {
        if self.models.is_empty() {
            self.models.push(Model {
                id: self.model.clone(),
                images: true,
                ..Model::default()
            });
        }
        for model in &mut self.models {
            model.local_only = true;
            model.fast = false;
            model.ultrafast = false;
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
        let base_secs: u64 = if !heavy_thinking {
            45
        } else if streams_thinking {
            75
        } else {
            return idle;
        };
        let scale = 1u64 << attempt.min(2);
        Duration::from_secs(base_secs.saturating_mul(scale)).min(idle)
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
            if provider.auth == Auth::Chatgpt {
                provider.keep_here();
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
        let name = match name.or(self.default.as_deref()) {
            Some(name) => name.to_string(),
            None if self.providers.len() == 1 => {
                self.providers.keys().next().cloned().unwrap_or_default()
            }
            None => return Err("no provider is selected: set `default` in config.toml".into()),
        };
        match self.providers.get(&name) {
            Some(provider) => {
                let mut provider = provider.clone();
                provider.select(&provider.model.clone());
                Ok((name, provider))
            }
            None => Err(format!("provider `{name}` is not in config.toml")),
        }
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
    fn models_of_the_chatgpt_plan_stay_on_this_computer() {
        let config = Config::parse(
            r#"
[providers.ChatGPT]
protocol = "openai-responses"
base_url = "https://api.openai.com/v1"
auth = "chatgpt"
[[providers.ChatGPT.models]]
id = "one"
fast = true
[[providers.ChatGPT.models]]
id = "two"
local_only = false

[providers.other]
protocol = "openai-responses"
base_url = "https://example.com/v1"
model = "three"
"#,
        )
        .unwrap();
        let plan = &config.providers["ChatGPT"];
        assert_eq!(plan.auth, Auth::Chatgpt);
        assert!(
            plan.models
                .iter()
                .all(|model| model.local_only && !model.fast)
        );
        let other = &config.providers["other"];
        assert_eq!(other.auth, Auth::Key);
        // A service signed with a key is sent to hosts as before.
        assert!(!serde_json::to_string(other).unwrap().contains("auth"));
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
