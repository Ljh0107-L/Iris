//! Agent-facing Web Share controls (`share_status`, `share_start`, `share_manage`).
//!
//! Only turns initiated by the host owner may call these tools; calls from a turn
//! started by a shared web visitor are rejected at the tool dispatcher.

use std::future::Future;
use std::pin::Pin;

use serde_json::{Value, json};

use super::CallContext;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait ShareService: Send + Sync {
    fn status(&self) -> Value;
    fn start(&self, patch: Option<Value>) -> BoxFuture<'_, Result<Value, String>>;
    fn stop(&self) -> BoxFuture<'_, Result<Value, String>>;
    fn lock(&self, locked: bool) -> Result<Value, String>;
    fn rotate(&self) -> Result<Value, String>;
    fn revoke(&self, visitor_id: &str) -> Result<Value, String>;
}

fn require_owner_service(
    context: &CallContext,
) -> Result<std::sync::Arc<dyn ShareService>, String> {
    if context.from_web {
        return Err("web visitors cannot manage host sharing".into());
    }
    context
        .toolbox
        .share_service()
        .ok_or_else(|| "host sharing is available in the running Iris daemon".into())
}

fn format_status(v: &Value) -> String {
    let active = v["active"].as_bool().unwrap_or(false);
    let locked = v["locked"].as_bool().unwrap_or(false);
    let url = v["url"].as_str().unwrap_or("");
    let visitors = v["visitors"].as_array().cloned().unwrap_or_default();
    let online = v["online_visitors"].as_u64().unwrap_or(0);
    let mut out = if active {
        format!(
            "Web sharing is LIVE{}.\nShare link: {url}\nOnline visitors: {online} ({} authorized)",
            if locked {
                " (locked to new visitors)"
            } else {
                ""
            },
            visitors.len()
        )
    } else {
        "Web sharing is OFF.".to_string()
    };
    if !visitors.is_empty() {
        out.push_str("\nVisitors:");
        for item in &visitors {
            let id = item["id"].as_str().unwrap_or("");
            let name = item["name"].as_str().unwrap_or("Guest");
            let state = if item["online"] == true {
                "online"
            } else {
                "offline"
            };
            out.push_str(&format!("\n- {id} ({name}) [{state}]"));
        }
    }
    out
}

pub fn status(context: &CallContext) -> Result<String, String> {
    let svc = require_owner_service(context)?;
    Ok(format_status(&svc.status()))
}

pub async fn start(arguments: &Value, context: &CallContext) -> Result<String, String> {
    let svc = require_owner_service(context)?;
    let has_patch = arguments.as_object().is_some_and(|obj| !obj.is_empty());
    let patch = has_patch.then(|| arguments.clone());
    let res = svc.start(patch).await?;
    Ok(format_status(&res))
}

pub async fn manage(arguments: &Value, context: &CallContext) -> Result<String, String> {
    let svc = require_owner_service(context)?;
    let action = arguments["action"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("missing required string argument `action` (stop, lock, unlock, rotate, revoke)")?;
    let res = match action {
        "stop" => svc.stop().await?,
        "lock" => svc.lock(true)?,
        "unlock" => svc.lock(false)?,
        "rotate" => svc.rotate()?,
        "revoke" => {
            let id = arguments["visitor_id"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or("`revoke` requires `visitor_id` (from share_status)")?;
            svc.revoke(id)?
        }
        other => {
            return Err(format!(
                "unknown share action `{other}`; expected stop, lock, unlock, rotate, or revoke"
            ));
        }
    };
    Ok(format!(
        "Action `{action}` completed.\n{}",
        format_status(&res)
    ))
}

pub fn specs() -> Vec<crate::provider::ToolSpec> {
    vec![
        crate::provider::ToolSpec {
            name: "share_status".into(),
            description: "Show this host's web sharing status, active share link (with token), and authorized/online visitors. Host owner only.".into(),
            parameters: json!({"type": "object", "properties": {}, "required": []}),
        },
        crate::provider::ToolSpec {
            name: "share_start".into(),
            description: "Start (or reconfigure and restart) web sharing for all sessions on this host and return the token-protected share URL. Optional arguments override saved endpoint settings (`mode`: \"addr\" or \"url\"; `port`: e.g. \"9009\", \"9001-9010\", \"$PORT0\"; `https`: bool; `url_kind`: \"command\" or \"static\"; `publish_command`: command with `{port}`; `static_url`: https:// origin). Host owner only.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "mode": {"type": "string", "enum": ["addr", "url"]},
                    "port": {"type": "string"},
                    "https": {"type": "boolean"},
                    "url_kind": {"type": "string", "enum": ["command", "static"]},
                    "publish_command": {"type": "string"},
                    "unpublish_command": {"type": "string"},
                    "static_url": {"type": "string"},
                },
                "required": [],
            }),
        },
        crate::provider::ToolSpec {
            name: "share_manage".into(),
            description: "Manage active web sharing on this host: `stop` sharing (disconnects all visitors), `lock` / `unlock` the invite link, `rotate` the invite token (keeps active visitors connected), or `revoke` one visitor by `visitor_id`. Host owner only.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["stop", "lock", "unlock", "rotate", "revoke"]},
                    "visitor_id": {"type": "string", "description": "Required when action is `revoke`."},
                },
                "required": ["action"],
            }),
        },
    ]
}
