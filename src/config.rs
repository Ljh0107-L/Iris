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
    /// Written by development builds before 1.0.0, which asked for permission. Read and ignored.
    #[serde(default, rename = "default_mode")]
    _default_mode: Option<toml::Value>,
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
    /// With or without the version segment, unless `exact_url` is set.
    pub base_url: String,
    /// Add paths to `base_url` as it is, for a service that has no version
    /// segment at all.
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
    /// Every model is taken to reason. Development builds before 1.0.0 had
    /// a setting for it, which is read and ignored.
    #[serde(default, rename = "reasoning", skip_serializing)]
    pub old_reasoning: Option<bool>,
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
    /// How long a request may go without receiving anything.
    pub idle_timeout_ms: u64,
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
            tool_output_chars: 30_000,
            check_in_ms: 600_000,
        }
    }
}

impl Limits {
    pub fn idle_timeout(&self) -> Duration {
        Duration::from_millis(self.idle_timeout_ms)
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
mod compat_tests {
    use super::*;

    #[test]
    fn a_file_from_a_version_that_asked_for_permission_still_loads() {
        let config = Config::parse("default_mode = \"full_access\"\n").unwrap();
        assert!(config.providers.is_empty());
    }
}
