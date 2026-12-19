//! Session delegation: child sessions with histories of their own, each a
//! first-class session of the daemon, and the messages sessions send one
//! another. Nothing is passed on by itself: a session decides when to send.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::Value;

use super::CallContext;

/// Maximum running child sessions at once for one session tree.
pub const MAX_RUNNING: usize = 32;
/// Maximum nesting depth for child sessions (root is depth 0; 5 levels total:
/// depth 0 root through depth 4 leaf).
pub const MAX_DEPTH: usize = 4;

/// Parameters for creating a child session.
#[derive(Debug, Clone)]
pub struct SpawnRequest {
    pub parent_id: String,
    pub title: String,
    pub prompt: String,
    pub fork: bool,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub speed: Option<String>,
    /// For a fork: the entry of the parent the copy ends before, which is the
    /// reply that asked for it.
    pub before: Option<u64>,
}

/// Summary returned to the caller immediately after spawning a child session.
#[derive(Debug, Clone)]
pub struct SpawnedSession {
    pub id: String,
    pub title: String,
    pub provider: String,
    pub model: String,
    /// Values in the model request, including any provider overrides.
    pub effort: String,
    pub speed: String,
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What the daemon lets a session do with the others. `caller` is always the
/// session making the call.
pub trait SessionTree: Send + Sync {
    fn spawn(&self, req: SpawnRequest) -> BoxFuture<'_, Result<SpawnedSession, String>>;
    /// Leaves `message` for the session `to` (an id, or `parent`), starting a
    /// turn there if it is at rest.
    fn send_message(
        &self,
        caller: &str,
        to: &str,
        message: &str,
    ) -> BoxFuture<'_, Result<String, String>>;
    /// The conversation of any session on this computer, read only.
    fn view(
        &self,
        id: &str,
        limit: Option<usize>,
        before: Option<u64>,
    ) -> BoxFuture<'_, Result<String, String>>;
    fn stop(&self, caller: &str, id: &str) -> BoxFuture<'_, Result<String, String>>;
    /// The caller's tree, or with `all` every session on this computer.
    fn list(&self, caller: &str, all: bool) -> String;
    /// Renames a session: the caller itself or one of its descendants.
    fn update_meta(
        &self,
        caller: &str,
        id: &str,
        title: String,
    ) -> BoxFuture<'_, Result<String, String>>;
    /// Stops and deletes a descendant session and its subtree.
    fn delete(&self, caller: &str, id: &str) -> BoxFuture<'_, Result<String, String>>;
    /// Moves a descendant session under another parent within the root's tree.
    fn reparent(
        &self,
        caller: &str,
        id: &str,
        new_parent_id: &str,
    ) -> BoxFuture<'_, Result<String, String>>;
    /// Returns the live configured `(provider, model_id, display_name)` catalog.
    fn configured_models(&self) -> Vec<(String, String, Option<String>)> {
        Vec::new()
    }
}

pub const CHILD_ROLE: &str = "\n# You are a child session\n\nWork on the assignment in the first message. When you finish or reach a blocker, call send_message with `to` set to `parent`. Include the outcome, absolute paths and verification. Your final reply stays here, where the user can also talk to you directly.\n";

/// Forks retain the parent's system prompt and take on a new assignment.
pub fn fork_task(prompt: &str) -> String {
    format!(
        "[You are now a forked child session. Use the earlier conversation as context for the assignment below. The parent continues separately in the same project. When you finish or reach a blocker, call send_message with `to` set to `parent`. Your final reply stays here.]\n\n<task>\n{prompt}\n</task>"
    )
}

fn session(context: &CallContext) -> Result<(Arc<dyn SessionTree>, &str), String> {
    let tree = context
        .toolbox
        .session_tree()
        .ok_or("sessions are managed by the Iris app: this conversation has none")?;
    Ok((tree, &context.toolbox.session_id))
}

fn text<'a>(arguments: &'a Value, key: &str) -> Option<&'a str> {
    arguments[key]
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

fn needed<'a>(arguments: &'a Value, key: &str) -> Result<&'a str, String> {
    text(arguments, key).ok_or_else(|| format!("missing required string argument `{key}`"))
}

fn optional_text<'a>(arguments: &'a Value, key: &str) -> Result<Option<&'a str>, String> {
    arguments
        .get(key)
        .map(|_| text(arguments, key).ok_or_else(|| format!("`{key}` must be a non-empty string")))
        .transpose()
}

fn flag(arguments: &Value, key: &str) -> Result<Option<bool>, String> {
    arguments
        .get(key)
        .map(|v| {
            v.as_bool()
                .ok_or_else(|| format!("`{key}` must be a boolean"))
        })
        .transpose()
}

/// `spawn_session`: creates and starts a child session.
pub async fn spawn(arguments: &Value, context: &CallContext) -> Result<String, String> {
    let title = needed(arguments, "title")?;
    let prompt = needed(arguments, "prompt")?;
    let fork = flag(arguments, "fork")?.unwrap_or(false);
    let (tree, caller) = session(context)?;
    let spawned = tree
        .spawn(SpawnRequest {
            parent_id: caller.to_owned(),
            title: title.to_string(),
            prompt: prompt.to_string(),
            fork,
            provider: optional_text(arguments, "provider")?.map(str::to_string),
            model: optional_text(arguments, "model")?.map(str::to_string),
            effort: optional_text(arguments, "effort")?.map(str::to_string),
            speed: optional_text(arguments, "speed")?.map(str::to_string),
            before: fork.then(|| context.toolbox.request_entry()),
        })
        .await?;
    Ok(format!(
        "Started child session {} ({}, {}/{}). fork={fork}, effort={}, speed={}. The child reports via send_message. Continue independent work or end this turn. Its message can wake you unless paused or rate-limited.",
        spawned.id, spawned.title, spawned.provider, spawned.model, spawned.effort, spawned.speed
    ))
}

/// `send_message`: leaves a message for another session.
pub async fn send_message(arguments: &Value, context: &CallContext) -> Result<String, String> {
    let to = needed(arguments, "to")?;
    let message = needed(arguments, "message")?;
    let (tree, caller) = session(context)?;
    tree.send_message(caller, to, message).await
}

/// `view_chat`: reads the conversation of any session on this computer.
pub async fn view(arguments: &Value, context: &CallContext) -> Result<String, String> {
    let id = needed(arguments, "id")?;
    let limit = arguments["limit"].as_u64().map(|limit| limit as usize);
    let before = arguments["before"].as_u64();
    let (tree, _) = session(context)?;
    tree.view(id, limit, before).await
}

/// `stop_session`: interrupt a child's current turn, leaving commands alone.
pub async fn stop(arguments: &Value, context: &CallContext) -> Result<String, String> {
    let id = needed(arguments, "id")?;
    let (tree, caller) = session(context)?;
    tree.stop(caller, id).await
}

/// `list_sessions`: describe the current session tree, or every session.
pub fn list(arguments: &Value, context: &CallContext) -> Result<String, String> {
    let legacy = flag(arguments, "all")?;
    let all = match optional_text(arguments, "scope")? {
        None => legacy.unwrap_or(false),
        Some("tree") => false,
        Some("all") => true,
        Some(_) => return Err("`scope` must be `tree` or `all`".into()),
    };
    if legacy.is_some_and(|value| value != all) {
        return Err("`scope` conflicts with `all`; pass only `scope` or make them agree".into());
    }
    let (tree, caller) = session(context)?;
    Ok(tree.list(caller, all))
}

/// `update_session_meta`: rename the current session or a descendant.
pub async fn update_meta(arguments: &Value, context: &CallContext) -> Result<String, String> {
    let title: String = text(arguments, "title")
        .map(|title| title.chars().take(120).collect())
        .ok_or("provide a non-empty `title` to update")?;
    let (tree, caller) = session(context)?;
    let target = match optional_text(arguments, "id")? {
        None | Some("self") => caller,
        Some(id) => id,
    };
    tree.update_meta(caller, target, title).await
}

/// `delete_session`: stop and delete a descendant session and its subtree.
pub async fn delete(arguments: &Value, context: &CallContext) -> Result<String, String> {
    let id = needed(arguments, "id")?;
    let (tree, caller) = session(context)?;
    tree.delete(caller, id).await
}

/// `reparent_session`: root-only tree reorganization without interrupting running sessions.
pub async fn reparent(arguments: &Value, context: &CallContext) -> Result<String, String> {
    let id = needed(arguments, "id")?;
    let new_parent_id = needed(arguments, "new_parent_id")?;
    let (tree, caller) = session(context)?;
    tree.reparent(caller, id, new_parent_id).await
}
