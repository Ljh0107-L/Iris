//! One effort setting and one speed setting, translated into each protocol's
//! own fields.

use serde_json::{Value, json};

use crate::config::{Model, Provider};
use crate::message::Protocol;

/// Every level of effort there is, in order. A model has all of them unless
/// its settings take some away.
pub const LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// The level used when none was chosen.
const USUAL: &str = "medium";

/// Faster processing a service may sell, in order.
pub const SPEEDS: [&str; 2] = ["fast", "ultrafast"];

/// What to send for `level`, if `model` has it.
fn value_of<'a>(model: Option<&'a Model>, level: &'a str) -> Option<&'a str> {
    match model.and_then(|model| model.thinking.get(level)) {
        Some(value) => (!value.is_empty()).then_some(value),
        None => Some(level),
    }
}

/// The levels to offer for a model, listed or not.
pub fn offered(model: Option<&Model>) -> Vec<&'static str> {
    LEVELS
        .into_iter()
        .filter(|level| value_of(model, level).is_some())
        .collect()
}

/// The level in force: the one chosen if the model has it, else the usual
/// one, else the nearest to that. `None` for a model with no levels.
pub fn effective(offered: &[&'static str], chosen: &str) -> Option<&'static str> {
    let place = |level: &str| LEVELS.iter().position(|known| *known == level);
    let usual = place(USUAL).unwrap_or_default();
    offered
        .iter()
        .find(|level| **level == chosen)
        .or_else(|| {
            offered
                .iter()
                .min_by_key(|level| place(level).unwrap_or_default().abs_diff(usual))
        })
        .copied()
}

/// The speeds to offer for a model. Gemini has no setting to ask for one.
pub fn speeds(protocol: Protocol, model: &Model) -> Vec<&'static str> {
    if protocol == Protocol::Gemini {
        return Vec::new();
    }
    SPEEDS
        .into_iter()
        .zip([model.fast, model.ultrafast])
        .filter_map(|(speed, sold)| sold.then_some(speed))
        .collect()
}

/// The request field that asks for a speed.
pub fn speed_field(protocol: Protocol) -> &'static str {
    match protocol {
        Protocol::Anthropic => "speed",
        _ => "service_tier",
    }
}

fn sells(provider: &Provider, speed: &str) -> bool {
    provider
        .listed(&provider.model)
        .is_some_and(|model| speeds(provider.protocol, model).contains(&speed))
}

/// Asks for `speed` if the selected model is set to offer it. Settings the
/// user wrote in `extra_body` win.
pub fn apply_speed(provider: &mut Provider, speed: &str) {
    if sells(provider, speed) {
        provider
            .extra_body
            .entry(speed_field(provider.protocol).to_string())
            .or_insert(json!(speed));
    }
}

/// Adds the fields for `level` to the request body of the selected model.
/// Settings the user wrote in `extra_body` win.
pub fn apply(provider: &mut Provider, level: &str) {
    let listed = provider.listed(&provider.model);
    // A model named in the file without being listed is left as the service
    // has it until a level is chosen.
    if listed.is_none() && !LEVELS.contains(&level) {
        return;
    }
    let Some(level) = effective(&offered(listed), level) else {
        return;
    };
    let Some(value) = value_of(listed, level) else {
        return;
    };
    let value = value.to_string();
    let additions: Vec<(&str, Value)> = match provider.protocol {
        Protocol::Anthropic => vec![
            ("thinking", json!({"type": "adaptive"})),
            ("output_config", json!({"effort": value})),
        ],
        Protocol::OpenaiResponses => {
            vec![("reasoning", json!({"effort": value, "summary": "auto"}))]
        }
        Protocol::OpenaiChat => vec![("reasoning_effort", json!(value))],
        Protocol::Gemini => vec![(
            "generationConfig",
            json!({"thinkingConfig": {"thinkingLevel": value, "includeThoughts": true}}),
        )],
    };
    for (key, value) in additions {
        provider.extra_body.entry(key.to_string()).or_insert(value);
    }
}

/// Read back the protocol fields after `apply` and `apply_speed`. An absent
/// field leaves the choice to the service, even if a level was selected.
pub(crate) fn request_effort(provider: &Provider) -> Option<&str> {
    let body = &provider.extra_body;
    match provider.protocol {
        Protocol::Anthropic => body.get("output_config")?.get("effort"),
        Protocol::OpenaiResponses => body.get("reasoning")?.get("effort"),
        Protocol::OpenaiChat => body.get("reasoning_effort"),
        Protocol::Gemini => body
            .get("generationConfig")?
            .pointer("/thinkingConfig/thinkingLevel"),
    }
    .and_then(Value::as_str)
}

pub(crate) fn request_speed(provider: &Provider) -> Option<&str> {
    if provider.protocol == Protocol::Gemini {
        return None;
    }
    provider
        .extra_body
        .get(speed_field(provider.protocol))?
        .as_str()
}

/// Unlike saved preferences, an explicit tool choice must not fall back to
/// another level or disappear behind an `extra_body` setting.
pub(crate) fn check_effort(provider: &Provider, effort: &str) -> Result<(), String> {
    let model = &provider.model;
    let expected = value_of(provider.listed(model), effort);
    if !LEVELS.contains(&effort) || expected.is_none() {
        return Err(format!(
            "model `{model}` does not support effort `{effort}`"
        ));
    }
    if request_effort(provider) != expected {
        return Err(format!("provider extra_body overrides effort `{effort}`"));
    }
    Ok(())
}

pub(crate) fn check_speed(provider: &Provider, speed: &str) -> Result<(), String> {
    if !sells(provider, speed) {
        return Err(format!(
            "model `{}` does not support speed `{speed}`",
            provider.model
        ));
    }
    if request_speed(provider) != Some(speed) {
        return Err(format!("provider extra_body overrides speed `{speed}`"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    const CONFIG: &str = r#"
[providers.a]
protocol = "openai-chat"
base_url = "http://x.test"
[[providers.a.models]]
id = "plain"
[[providers.a.models]]
id = "mapped"
context_window = 1000000
thinking = { low = "", medium = "", high = "deep", max = "" }
fast = true
[[providers.a.models]]
id = "none"
thinking = { low = "", medium = "", high = "", xhigh = "", max = "" }
ultrafast = true
"#;

    #[test]
    fn each_model_has_its_own_levels() {
        let config = Config::parse(CONFIG).unwrap();
        let provider = &config.providers["a"];
        let levels = |id: &str| offered(provider.listed(id));
        assert_eq!(levels("plain"), LEVELS);
        assert_eq!(levels("mapped"), ["high", "xhigh"]);
        assert!(levels("none").is_empty());

        let sent = |id: &str, level: &str| {
            let mut chosen = provider.clone();
            chosen.select(id);
            apply(&mut chosen, level);
            (
                chosen.context_window,
                chosen.extra_body.get("reasoning_effort").cloned(),
            )
        };
        assert_eq!(sent("mapped", "high"), (1_000_000, Some(json!("deep"))));
        // Nothing chosen, or a level the model lacks: the nearest to medium.
        assert_eq!(sent("plain", "").1, Some(json!("medium")));
        assert_eq!(sent("plain", "off").1, Some(json!("medium")));
        assert_eq!(sent("mapped", "low").1, Some(json!("deep")));
        assert_eq!(sent("none", "high").1, None);
        // A model nobody listed is left alone until a level is chosen.
        assert_eq!(sent("other", "").1, None);
        assert_eq!(sent("other", "max").1, Some(json!("max")));
    }

    #[test]
    fn child_choices_are_checked_against_protocol_fields_and_model_mappings() {
        let config = Config::parse(CONFIG).unwrap();
        for protocol in [
            Protocol::Anthropic,
            Protocol::OpenaiResponses,
            Protocol::OpenaiChat,
            Protocol::Gemini,
        ] {
            let mut provider = config.providers["a"].clone();
            provider.select("mapped");
            provider.protocol = protocol;
            apply(&mut provider, "high");
            apply_speed(&mut provider, "fast");
            assert_eq!(request_effort(&provider), Some("deep"));
            check_effort(&provider, "high").unwrap();
            // A disabled level must fail even when it would fall back to high.
            assert!(check_effort(&provider, "low").is_err());
            assert!(check_effort(&provider, "deep").is_err());
            assert!(check_speed(&provider, "ultrafast").is_err());
            if protocol == Protocol::Gemini {
                assert_eq!(request_speed(&provider), None);
                assert!(check_speed(&provider, "fast").is_err());
            } else {
                assert_eq!(request_speed(&provider), Some("fast"));
                check_speed(&provider, "fast").unwrap();
            }
        }
    }

    #[test]
    fn extra_body_can_suppress_a_request_field_without_replacing_it() {
        let mut provider = Config::parse(CONFIG).unwrap().providers["a"].clone();
        provider.select("mapped");
        provider.protocol = Protocol::OpenaiResponses;
        provider
            .extra_body
            .insert("reasoning".into(), json!({"summary":"auto"}));
        provider
            .extra_body
            .insert("service_tier".into(), json!("priority"));
        apply(&mut provider, "high");
        apply_speed(&mut provider, "fast");
        assert_eq!(request_effort(&provider), None);
        assert_eq!(request_speed(&provider), Some("priority"));
        assert!(
            check_effort(&provider, "high")
                .unwrap_err()
                .contains("extra_body")
        );
        assert!(
            check_speed(&provider, "fast")
                .unwrap_err()
                .contains("extra_body")
        );
    }

    #[test]
    fn a_speed_is_asked_for_only_where_the_model_is_set_to_have_it() {
        let config = Config::parse(CONFIG).unwrap();
        let provider = &config.providers["a"];
        let sent = |id: &str, speed: &str| {
            let mut chosen = provider.clone();
            chosen.select(id);
            apply_speed(&mut chosen, speed);
            chosen.extra_body.get("service_tier").cloned()
        };
        assert_eq!(sent("mapped", "fast"), Some(json!("fast")));
        assert_eq!(sent("mapped", "ultrafast"), None);
        assert_eq!(sent("none", "ultrafast"), Some(json!("ultrafast")));
        assert_eq!(sent("plain", "fast"), None);
        assert_eq!(sent("mapped", ""), None);
        assert_eq!(speed_field(Protocol::Anthropic), "speed");
    }
}
