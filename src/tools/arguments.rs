//! Validate Iris's own tool vocabulary before dispatch (including before any
//! process or write starts). MCP servers own their schemas and validation.
use std::sync::LazyLock;

use serde_json::{Value, json};

use super::{Toolset, specs_for};
use crate::provider::ToolSpec;

static BUILTINS: LazyLock<Vec<ToolSpec>> = LazyLock::new(|| {
    let mut all = specs_for(Toolset::Standard);
    for spec in specs_for(Toolset::Codex) {
        if !all.iter().any(|t| t.name == spec.name) {
            all.push(spec);
        }
    }
    all
});

pub(super) fn check(name: &str, args: &mut Value) -> Result<(), String> {
    let Some(tool) = BUILTINS.iter().find(|t| t.name == name) else {
        return Ok(());
    };
    // Normalize older transcripts and both command dialects into one shape.
    let fields = args
        .as_object_mut()
        .expect("ToolCall::parsed requires an object");
    let aliases: &[(&str, &str)] = match name {
        "exec_command" => &[("cmd", "command"), ("yield_time_ms", "wait_ms")],
        "stop_command" | "write_command" => &[("session_id", "id"), ("yield_time_ms", "wait_ms")],
        "write_stdin" => &[("id", "session_id"), ("wait_ms", "yield_time_ms")],
        "cron_create" => &[("title", "name")],
        _ => &[],
    };
    for &(old, new) in aliases {
        if let Some(value) = fields.remove(old)
            && fields.insert(new.into(), value).is_some()
        {
            return Err(format!("pass only one of `{old}` and `{new}`"));
        }
    }
    if name == "exec_command" {
        for key in ["background", "keeps_running"] {
            if let Some(value) = fields.remove(key) {
                let on = value
                    .as_bool()
                    .ok_or_else(|| format!("`{key}` must be boolean"))?;
                if key == "background" {
                    if on {
                        fields.entry("wait_ms").or_insert(json!(500));
                    }
                } else {
                    let kind = if on { "service" } else { "job" };
                    if fields.entry("kind").or_insert(json!(kind)) != kind {
                        return Err("conflicting `keeps_running` and `kind`".into());
                    }
                }
            }
        }
        if let Some(Value::String(text)) = fields.get("wake_on") {
            fields.insert(
                "wake_on".into(),
                json!(
                    text.split('|')
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                ),
            );
        }
    } else if name == "view_image"
        && let Some(path) = fields.remove("path")
    {
        fields
            .entry("paths")
            .or_insert(json!([]))
            .as_array_mut()
            .ok_or("`paths` must be an array")?
            .insert(0, path);
    }
    validate(name, args, &tool.parameters)?;
    if name == "exec_command" {
        if args["check_in_ms"]
            .as_u64()
            .is_some_and(|ms| ms != 0 && (args["kind"] == "service" || ms < 1000))
        {
            return Err(
                "check_in_ms must be 0 for a service; for a job use 0 or at least 1000 ms".into(),
            );
        }
        if args["wake_on"].as_array().is_some_and(|patterns| {
            patterns
                .iter()
                .filter_map(Value::as_str)
                .any(|s| s.contains(['\r', '\n']))
        }) {
            return Err("wake_on patterns must each fit on one line".into());
        }
    }
    Ok(())
}

// Only the subset emitted by specs.rs. All integer arguments are unsigned.
fn validate(path: &str, value: &Value, spec: &Value) -> Result<(), String> {
    let bounded = |n: u64, low: &str, high: &str| -> Result<(), String> {
        if let Some(min) = spec[low].as_u64()
            && n < min
        {
            return Err(format!("`{path}`: {low} is {min}"));
        }
        if let Some(max) = spec[high].as_u64()
            && n > max
        {
            return Err(format!("`{path}`: expected at most {max} ({high})"));
        }
        Ok(())
    };
    let ty = spec["type"].as_str().unwrap_or_default();
    match (ty, value) {
        ("object", Value::Object(fields)) => {
            for key in spec["required"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                if !fields.contains_key(key) {
                    return Err(format!("`{path}` missing required argument `{key}`"));
                }
            }
            for (key, v) in fields {
                let field = spec["properties"]
                    .get(key)
                    .ok_or_else(|| format!("unknown argument `{path}.{key}`"))?;
                validate(&format!("{path}.{key}"), v, field)?;
            }
        }
        ("array", Value::Array(items)) => {
            bounded(items.len() as u64, "minItems", "maxItems")?;
            for (i, item) in items.iter().enumerate() {
                validate(&format!("{path}[{i}]"), item, &spec["items"])?;
            }
        }
        ("string", Value::String(s)) => {
            if spec.get("minLength").is_some() || spec.get("maxLength").is_some() {
                bounded(s.chars().count() as u64, "minLength", "maxLength")?;
            }
        }
        ("boolean", Value::Bool(_)) => {}
        ("integer", _) if value.is_u64() => bounded(value.as_u64().unwrap(), "minimum", "maximum")?,
        _ => return Err(format!("`{path}` must be {ty}")),
    }
    if let Some(choices) = spec["enum"].as_array()
        && !choices.contains(value)
    {
        return Err(format!("`{path}` must be one of {}", spec["enum"]));
    }
    Ok(())
}
