//! Session right-pane Side Chat:
//! 1. `Ask`: read-only, per-user & per-session isolated side query reusing the main session's
//!    system/tools/history prefix (KV-cache friendly, never mutates or blocks main).
//! 2. `Team`: host-wide persisted human-only chat room (`~/.iris/team-chat.json`),
//!    0 tokens, broadcast in real time over WebSocket and SSH.

use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::home::{self, Home};
use crate::message::{Assistant, Block, Entry, Protocol, StopReason, UserKind};
use crate::provider::{self, RequestContext, Update};
use crate::store;
use crate::transport;
use crate::util;

use super::host::lock;
use super::hub::Hub;

const TEAM_CHAT_FILE: &str = "team-chat.json";
const MAX_TEAM_MESSAGES: usize = 500;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TeamMessage {
    pub id: String,
    pub sender: String,
    pub text: String,
    pub at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_title: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SideTurn {
    pub role: String,
    pub text: String,
}

#[derive(Default)]
pub struct SideChatStore {
    team_lock: Mutex<()>,
}

fn team_path(home: &Home) -> PathBuf {
    home.root().join(TEAM_CHAT_FILE)
}

impl SideChatStore {
    pub fn team_list(&self, home: &Home) -> Vec<TeamMessage> {
        let _guard = lock(&self.team_lock);
        std::fs::read(team_path(home))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Vec<TeamMessage>>(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn team_send(
        &self,
        hub: &Arc<Hub>,
        sender: String,
        raw_text: &str,
        session_id: Option<&str>,
    ) -> Result<TeamMessage, String> {
        let text = raw_text.trim();
        if text.is_empty() {
            return Err("the message is empty".into());
        }
        let text: String = text.chars().take(4000).collect();
        let (sid, session_title) = match session_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(id) => {
                let title = hub
                    .host(id)
                    .ok()
                    .map(|h| h.info().title)
                    .filter(|t| !t.trim().is_empty());
                (Some(id.to_string()), title)
            }
            None => (None, None),
        };
        let msg = TeamMessage {
            id: format!("tm-{}", &util::new_id()[..10]),
            sender,
            text,
            at: util::unix_millis(),
            session_id: sid,
            session_title,
        };
        {
            let _guard = lock(&self.team_lock);
            home::create_private_dir(hub.home.root()).map_err(|e| e.to_string())?;
            let target = team_path(&hub.home);
            let mut list: Vec<TeamMessage> = std::fs::read(&target)
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or_default();
            list.push(msg.clone());
            if list.len() > MAX_TEAM_MESSAGES {
                let drop_n = list.len() - MAX_TEAM_MESSAGES;
                list.drain(..drop_n);
            }
            let draft = target.with_extension("json.tmp");
            let bytes = serde_json::to_vec_pretty(&list).map_err(|e| e.to_string())?;
            let mut file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&draft)
                .map_err(|e| e.to_string())?;
            file.write_all(&bytes).map_err(|e| e.to_string())?;
            std::fs::rename(&draft, &target).map_err(|e| e.to_string())?;
        }
        hub.broadcast(&json!({
            "event": "team_chat",
            "message": msg,
        }));
        Ok(msg)
    }
}

/// Drops any trailing assistant tool-use turn whose tool results have not yet
/// landed, so a read-only side query sent mid-turn always has a valid prefix.
fn clean_prefix(entries: Vec<Entry>) -> Vec<Entry> {
    let mut pending: Vec<(usize, String)> = Vec::new();
    for (idx, entry) in entries.iter().enumerate() {
        match entry {
            Entry::Assistant(reply) => {
                for call in reply.tool_calls() {
                    pending.push((idx, call.id.clone()));
                }
            }
            Entry::ToolResult { call_id, .. } => {
                pending.retain(|(_, id)| id != call_id);
            }
            Entry::User { .. } => {}
        }
    }
    if let Some((first_unclosed, _)) = pending.first() {
        entries[..*first_unclosed].to_vec()
    } else {
        entries
    }
}

/// Starts a read-only streaming `Ask` side query for `client`.
/// Never writes to the main session record and never locks or interrupts `Host::agent`.
pub fn start_ask(
    hub: &Arc<Hub>,
    client: u64,
    session_id: &str,
    ask_id: String,
    question: String,
    quote: Option<String>,
    side_history: Vec<SideTurn>,
) -> Result<Value, String> {
    let question = question.trim().to_string();
    if question.is_empty() {
        return Err("the question is empty".into());
    }
    let host = hub.host(session_id)?;
    let info = host.info();
    let target = hub.target(&info.provider, &info.model, &info.thinking, &info.speed)?;
    let (meta, stamped, ..) = store::read_history(&hub.home, session_id)
        .map_err(|e| format!("cannot read session history: {e}"))?;

    let mut history = clean_prefix(stamped.into_iter().map(|s| s.entry).collect());
    let mut next_batch = history
        .iter()
        .filter_map(Entry::batch)
        .max()
        .map_or(1, |b| b + 1);

    for turn in side_history {
        let t = turn.text.trim();
        if t.is_empty() {
            continue;
        }
        if turn.role == "assistant" || turn.role == "agent" {
            history.push(Entry::Assistant(Assistant {
                protocol: target.provider.protocol,
                model: target.provider.model.clone(),
                blocks: vec![Block::text(t, None)],
                stop: StopReason::EndTurn,
                interrupted: false,
                metrics: None,
                for_users: Vec::new(),
            }));
        } else {
            history.push(Entry::User {
                text: format!(
                    "[Read-only side question — do not call any tools; answer concisely from the conversation context above.]\n\n{t}"
                ),
                kind: UserKind::Input,
                batch: next_batch,
                images: Vec::new(),
                sender: None,
                for_users: Vec::new(),
            });
            next_batch += 1;
        }
    }

    let prompt = match quote.as_deref().map(str::trim).filter(|q| !q.is_empty()) {
        Some(q) => format!(
            "[Read-only side question — do not call any tools; answer concisely from the conversation context above.]\n\nQuoted message:\n> {}\n\nQuestion:\n{}",
            q.replace('\n', "\n> "),
            question
        ),
        None => format!(
            "[Read-only side question — do not call any tools; answer concisely from the conversation context above.]\n\n{question}"
        ),
    };
    history.push(Entry::User {
        text: prompt,
        kind: UserKind::Input,
        batch: next_batch,
        images: Vec::new(),
        sender: None,
        for_users: Vec::new(),
    });

    let max_output = target.provider.max_output_tokens.min(4096);
    let request = provider::build_request(
        &target.provider,
        target.api_key.as_deref(),
        &RequestContext {
            system: &meta.system,
            tools: &meta.tools,
            history: &history,
            session_id: &meta.id,
            max_output_tokens: max_output,
        },
    );

    let hub_clone = hub.clone();
    let sid = session_id.to_string();
    let aid = ask_id.clone();
    let provider_cfg = target.provider;
    let limits = target.limits;

    tokio::spawn(async move {
        let result = run_side_stream(
            &hub_clone,
            client,
            &sid,
            &aid,
            &provider_cfg,
            &limits,
            &request,
        )
        .await;
        match result {
            Ok((full_text, usage)) => {
                if let Some(u) = usage {
                    let _ = crate::usage::record(
                        &hub_clone.home,
                        util::unix_millis(),
                        provider_cfg.protocol.name(),
                        &provider_cfg.model,
                        (u.input, u.cached, u.output),
                    );
                }
                hub_clone.send_to(
                    client,
                    &json!({
                        "event": "side_ask_done",
                        "session": sid,
                        "ask_id": aid,
                        "text": full_text,
                    }),
                );
            }
            Err(error) => {
                hub_clone.send_to(
                    client,
                    &json!({
                        "event": "side_ask_done",
                        "session": sid,
                        "ask_id": aid,
                        "error": error,
                    }),
                );
            }
        }
    });

    Ok(json!({"ask_id": ask_id}))
}

async fn run_side_stream(
    hub: &Hub,
    client: u64,
    session_id: &str,
    ask_id: &str,
    provider_cfg: &crate::config::Provider,
    limits: &crate::config::Limits,
    request: &provider::HttpRequest,
) -> Result<(String, Option<provider::Usage>), String> {
    let http = transport::client(&provider_cfg.base_url)?;
    let mut stream = transport::open(&http, request, limits.idle_timeout())
        .await
        .map_err(|e| e.message)?;
    let mut parser = provider::parser(provider_cfg.protocol);
    let mut updates = Vec::new();
    let mut full_text = String::new();
    loop {
        match stream.next().await {
            Ok(Some(event)) => {
                parser.feed(&event, &mut updates).map_err(|e| e.message)?;
                for update in updates.drain(..) {
                    if let Update::Text(delta) = update {
                        full_text.push_str(&delta);
                        hub.send_to(
                            client,
                            &json!({
                                "event": "side_ask",
                                "session": session_id,
                                "ask_id": ask_id,
                                "delta": delta,
                            }),
                        );
                    }
                }
                if (event.data == "[DONE]" && parser.is_complete())
                    || (parser.is_complete() && provider_cfg.protocol != Protocol::OpenaiChat)
                {
                    break;
                }
            }
            Ok(None) => break,
            Err(e) => return Err(e.message),
        }
    }
    Ok((full_text, parser.usage()))
}
