//! Multi-user asynchronous Requests state machine (`~/.iris/requests.json`).
//!
//! Tracks long-running async work across sessions with kernel fallback
//! auto-tracking, true state derivation (no fake `Running`), compaction
//! preservation, and real-time sync over WebSocket and SSH.

use std::collections::{HashMap, HashSet};
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::home::Home;
use crate::message::Outgoing;
use crate::tools::requests::{
    OpenRequestSummary, RequestService, ResolveRequestArgs, ResolvedRequestInfo, TrackRequestArgs,
};
use crate::util;

use super::host::lock;
use super::hub::Hub;
use super::info::Info;

const REQUESTS_FILE: &str = "requests.json";
const MAX_STORED: usize = 200;
const DONE_TTL_MS: u64 = 24 * 60 * 60 * 1000;
const MAX_DONE_PER_USER: usize = 10;

/// Produces a crisp Map-card-style plain-text title with markdown stripped.
fn clean_title(raw: &str, max_chars: usize) -> String {
    let first_line = raw.lines().find(|l| !l.trim().is_empty()).unwrap_or(raw);
    let cleaned: String = first_line
        .chars()
        .filter(|c| !matches!(c, '*' | '`' | '#' | '~' | '\r'))
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed =
        collapsed.trim_matches(|c: char| c.is_whitespace() || matches!(c, '-' | '>' | ':' | '：'));
    let count = trimmed.chars().count();
    if count <= max_chars {
        trimmed.to_string()
    } else {
        let head: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{}…", head.trim_end())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestStatus {
    #[default]
    Running,
    Paused,
    Done,
    Cancelled,
}

impl RequestStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            RequestStatus::Running => "running",
            RequestStatus::Paused => "paused",
            RequestStatus::Done => "done",
            RequestStatus::Cancelled => "cancelled",
        }
    }

    pub fn is_open(self) -> bool {
        matches!(self, RequestStatus::Running | RequestStatus::Paused)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RequestItem {
    pub id: String,
    pub session_id: String,
    pub requester: String,
    pub title: String,
    pub prompt_entry_id: u64,
    pub prompt_excerpt: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub linked_session_id: Option<String>,
    #[serde(default)]
    pub linked_task_ids: Vec<String>,
    pub status: RequestStatus,
    #[serde(default)]
    pub pause_reason: String,
    #[serde(default)]
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answer_entry_id: Option<u64>,
    #[serde(default)]
    pub unread: bool,
    pub created_at: u64,
    pub updated_at: u64,
}

/// Snapshot captured on `Host` across a user turn to support kernel auto-tracking.
#[derive(Debug, Clone)]
pub struct TurnSnapshot {
    pub session_id: String,
    pub requester: String,
    pub prompt_entry_id: u64,
    pub prompt_excerpt: String,
    pub turn_started_at: u64,
    pub tasks_before: HashSet<String>,
    pub children_before: HashSet<String>,
    pub explicitly_tracked: bool,
    pub latest_reply_excerpt: String,
}

pub struct RequestStore {
    home: Home,
    items: Mutex<Vec<RequestItem>>,
}

impl RequestStore {
    pub fn load(home: &Home) -> Arc<RequestStore> {
        let path = home.root().join(REQUESTS_FILE);
        let items: Vec<RequestItem> = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Arc::new(RequestStore {
            home: home.clone(),
            items: Mutex::new(items),
        })
    }

    fn save_locked(&self, items: &[RequestItem]) -> Result<(), String> {
        self.home.ensure().map_err(|e| e.to_string())?;
        let target = self.home.root().join(REQUESTS_FILE);
        let draft = target.with_extension("json.tmp");
        let bytes = serde_json::to_vec_pretty(items).map_err(|e| e.to_string())?;
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&draft)
            .map_err(|e| e.to_string())?;
        file.write_all(&bytes).map_err(|e| e.to_string())?;
        std::fs::rename(&draft, &target).map_err(|e| e.to_string())
    }

    fn trim_locked(items: &mut Vec<RequestItem>) {
        if items.len() <= MAX_STORED {
            return;
        }
        // Keep all open items; drop oldest finished ones first.
        while items.len() > MAX_STORED {
            if let Some(pos) = items.iter().position(|r| !r.status.is_open()) {
                items.remove(pos);
            } else {
                items.remove(0);
            }
        }
    }

    /// Formats a breadcrumb session label like `"Main › Worker 2"`.
    fn session_label(infos: &HashMap<String, Info>, item: &RequestItem) -> String {
        let target = item
            .linked_session_id
            .as_deref()
            .filter(|id| infos.contains_key(*id))
            .unwrap_or(item.session_id.as_str());
        let mut chain = Vec::new();
        let mut cur = target;
        let mut seen = HashSet::new();
        while let Some(info) = infos.get(cur) {
            if !seen.insert(cur.to_string()) {
                break;
            }
            let name = if info.title.is_empty() {
                "Session"
            } else {
                info.title.as_str()
            };
            chain.push(name.to_string());
            match info.parent_id.as_deref() {
                Some(p) if infos.contains_key(p) => cur = p,
                _ => break,
            }
        }
        chain.reverse();
        if chain.is_empty() {
            "Session".into()
        } else {
            chain.join(" › ")
        }
    }

    fn enrich(infos: &HashMap<String, Info>, item: &RequestItem) -> Value {
        let mut v = json!(item);
        v["session_label"] = json!(Self::session_label(infos, item));
        v
    }

    /// Derives truthful runtime status for every open Request so a stalled,
    /// preempted, stopped, failed, or deleted worker never falsely shows `Running`.
    pub fn reconcile(&self, hub: &Arc<Hub>) -> bool {
        let infos = hub.all_infos();
        let now = util::unix_millis();
        let mut changed = false;
        {
            let mut items = lock(&self.items);
            // Garbage-collect cancelled requests, requests for deleted/archived sessions,
            // and stale read completed items so the board stays clean automatically.
            let before = items.len();
            items.retain(|req| {
                if req.status == RequestStatus::Cancelled {
                    return false;
                }
                if !infos.is_empty() {
                    match infos.get(&req.session_id) {
                        None => return false,
                        Some(info) if info.archived => return false,
                        _ => {}
                    }
                }
                !(req.status == RequestStatus::Done
                    && !req.unread
                    && now.saturating_sub(req.updated_at) > DONE_TTL_MS)
            });
            // Cap completed history per requester so finished entries never pile up.
            let mut done_seen: HashMap<String, usize> = HashMap::new();
            let mut keep = vec![true; items.len()];
            for idx in (0..items.len()).rev() {
                if items[idx].status == RequestStatus::Done {
                    let count = done_seen.entry(items[idx].requester.clone()).or_insert(0);
                    *count += 1;
                    if *count > MAX_DONE_PER_USER && !items[idx].unread {
                        keep[idx] = false;
                    }
                }
            }
            let mut i = 0;
            items.retain(|_| {
                let k = keep[i];
                i += 1;
                k
            });
            if items.len() != before {
                changed = true;
            }

            for req in items.iter_mut() {
                if !req.status.is_open() {
                    continue;
                }
                if req.status == RequestStatus::Paused {
                    // Auto-recover to Running if the linked child session is actively running again.
                    if let Some(child_id) = req.linked_session_id.as_deref()
                        && let Some(child_host) = hub.loaded(child_id)
                        && (child_host.is_running() || child_host.is_waiting())
                    {
                        req.status = RequestStatus::Running;
                        req.pause_reason.clear();
                        req.updated_at = now;
                        changed = true;
                    }
                    continue;
                }

                // status == Running: prove real work is active right now.
                let pause_reason: Option<String> = if let Some(child_id) =
                    req.linked_session_id.as_deref()
                {
                    if !infos.contains_key(child_id) {
                        Some("Paused · linked child session was deleted".into())
                    } else {
                        let child_active = hub.loaded(child_id).is_some_and(|h| {
                            h.is_running()
                                || h.is_waiting()
                                || h.running_commands() > 0
                                || hub.has_running_children(child_id)
                        });
                        let child_failed = hub.loaded(child_id).is_some_and(|h| h.is_failed());
                        let parent_active = hub
                            .loaded(&req.session_id)
                            .is_some_and(|h| h.is_running() || h.control.wake_due());
                        if child_active || parent_active {
                            None
                        } else if child_failed {
                            Some("Paused · linked child session encountered an error".into())
                        } else {
                            let child_title = infos
                                .get(child_id)
                                .map(|i| i.title.as_str())
                                .filter(|t| !t.is_empty())
                                .unwrap_or("child session");
                            Some(format!(
                                "Paused · {child_title} stopped without resolving request"
                            ))
                        }
                    }
                } else if !req.linked_task_ids.is_empty() {
                    let main_host = hub.loaded(&req.session_id);
                    let any_task_running = main_host.as_ref().is_some_and(|h| {
                        let running = h.running_command_ids();
                        req.linked_task_ids.iter().any(|tid| running.contains(tid))
                    });
                    let main_active = main_host
                        .as_ref()
                        .is_some_and(|h| h.is_running() || h.control.wake_due());
                    if any_task_running || main_active {
                        None
                    } else {
                        Some("Paused · background command ended without resolving request".into())
                    }
                } else {
                    match hub.loaded(&req.session_id) {
                        Some(host) if host.is_running() => {
                            // Detect preemption by another requester's message in the same session.
                            match host.active_turn_requester() {
                                Some(active_user)
                                    if !active_user.is_empty() && active_user != req.requester =>
                                {
                                    Some(format!("Paused · preempted by {active_user}'s message"))
                                }
                                _ => None,
                            }
                        }
                        Some(host) if host.was_stopped_by_user() => {
                            Some("Paused · stopped by user".into())
                        }
                        Some(host) if host.is_failed() => {
                            Some("Paused · turn ended with an error".into())
                        }
                        Some(host) if host.control.wake_due() => None,
                        _ => Some("Paused · session is idle (not yet resolved)".into()),
                    }
                };

                if let Some(reason) = pause_reason {
                    req.status = RequestStatus::Paused;
                    req.pause_reason = reason;
                    req.updated_at = now;
                    changed = true;
                }
            }
            if changed {
                let _ = self.save_locked(&items);
            }
        }
        changed
    }

    pub fn list_local_json(&self, hub: &Arc<Hub>) -> Vec<Value> {
        self.reconcile(hub);
        let infos = hub.all_infos();
        let items = lock(&self.items);
        let mut out: Vec<&RequestItem> = items.iter().collect();
        out.sort_by_key(|a| std::cmp::Reverse(a.updated_at));
        out.into_iter()
            .map(|item| Self::enrich(&infos, item))
            .collect()
    }

    pub fn list_json(&self, hub: &Arc<Hub>, include_remotes: bool) -> Value {
        let mut list = self.list_local_json(hub);
        if include_remotes {
            list.extend(hub.remotes.requests());
            list.sort_by_key(|item| std::cmp::Reverse(item["updated_at"].as_u64()));
        }
        Value::Array(list)
    }

    /// Updates `answer_entry_id` on recently resolved requests whose final assistant
    /// text landed right after `resolve_request`.
    pub fn bind_answer_entry(&self, hub: &Arc<Hub>, session_id: &str, entry_id: u64) {
        let mut changed = false;
        {
            let mut items = lock(&self.items);
            for req in items.iter_mut().rev() {
                if (req.session_id == session_id
                    || req.linked_session_id.as_deref() == Some(session_id))
                    && req.status == RequestStatus::Done
                    && req.answer_entry_id.is_none()
                {
                    req.answer_entry_id = Some(entry_id);
                    changed = true;
                    break;
                }
            }
            if changed {
                let _ = self.save_locked(&items);
            }
        }
        if changed {
            hub.requests_changed();
        }
    }

    /// Kernel fallback auto-tracking at the end of a genuine human-initiated turn
    /// on a root/orchestrator session: if new background work remains alive and the
    /// orchestrator did not explicitly call `track_request`, create one clean Request.
    /// Child sessions and internal agent messages never auto-create Requests.
    pub fn on_turn_end(&self, hub: &Arc<Hub>, snap: TurnSnapshot) {
        if snap.explicitly_tracked || snap.prompt_excerpt.trim().is_empty() {
            return;
        }
        let infos = hub.all_infos();
        if infos
            .get(&snap.session_id)
            .is_some_and(|info| info.parent_id.is_some())
        {
            return;
        }
        let mut new_children: Vec<String> = infos
            .values()
            .filter(|info| {
                info.parent_id.as_deref() == Some(snap.session_id.as_str())
                    && !snap.children_before.contains(&info.id)
                    && info.created >= snap.turn_started_at.saturating_sub(2_000)
                    && hub
                        .loaded(&info.id)
                        .is_some_and(|h| h.is_running() || h.is_waiting())
            })
            .map(|info| info.id.clone())
            .collect();
        new_children.sort();

        let running_now: Vec<String> = hub
            .loaded(&snap.session_id)
            .map(|h| h.running_command_ids())
            .unwrap_or_default();
        let new_tasks: Vec<String> = running_now
            .into_iter()
            .filter(|tid| !snap.tasks_before.contains(tid))
            .collect();

        if new_children.is_empty() && new_tasks.is_empty() {
            return;
        }

        let now = util::unix_millis();
        let id = format!("req-{}", &util::new_id()[..8]);
        let linked_child = new_children.into_iter().next();
        let child_title = linked_child
            .as_deref()
            .and_then(|cid| infos.get(cid))
            .map(|info| clean_title(&info.title, 48))
            .filter(|t| !t.is_empty());
        // Prefer the delegated child session's concise Map title; otherwise clean the prompt.
        let title = child_title.clone().unwrap_or_else(|| {
            let t = clean_title(&snap.prompt_excerpt, 36);
            if t.is_empty() { "Async task".into() } else { t }
        });
        let summary = match child_title {
            Some(name) => format!("Delegated to {name}."),
            None => "Running in background.".into(),
        };
        let item = RequestItem {
            id,
            session_id: snap.session_id,
            requester: snap.requester,
            title,
            prompt_entry_id: snap.prompt_entry_id,
            prompt_excerpt: snap.prompt_excerpt,
            linked_session_id: linked_child,
            linked_task_ids: new_tasks,
            status: RequestStatus::Running,
            pause_reason: String::new(),
            summary,
            answer_entry_id: None,
            unread: false,
            created_at: now,
            updated_at: now,
        };
        {
            let mut items = lock(&self.items);
            items.push(item);
            Self::trim_locked(&mut items);
            let _ = self.save_locked(&items);
        }
        hub.requests_changed();
    }

    pub fn track_from_tool(
        &self,
        hub: &Arc<Hub>,
        caller_id: &str,
        requester: Option<String>,
        args: TrackRequestArgs,
    ) -> Result<String, String> {
        let now = util::unix_millis();
        let host = hub.loaded(caller_id);
        let caller_turn_meta = host.as_ref().map(|h| h.active_turn_info());

        let result_msg = {
            let mut items = lock(&self.items);
            // 1. Update by explicit id, or child session auto-matching its own linked request.
            let existing_pos = if let Some(id) = args.id.as_deref() {
                let pos = items
                    .iter()
                    .position(|r| r.id == id)
                    .ok_or_else(|| format!("there is no request with id `{id}`"))?;
                Some(pos)
            } else {
                items.iter().rposition(|r| {
                    r.status.is_open() && r.linked_session_id.as_deref() == Some(caller_id)
                })
            };

            if let Some(pos) = existing_pos {
                let req = &mut items[pos];
                if let Some(t) = args.title {
                    let cleaned = clean_title(&t, 48);
                    if !cleaned.is_empty() {
                        req.title = cleaned;
                    }
                }
                if let Some(p) = args.progress {
                    req.summary = p.chars().take(800).collect();
                }
                if let Some(linked) = args.linked_session_id {
                    req.linked_session_id = (!linked.is_empty()).then_some(linked);
                }
                if let Some(tasks) = args.linked_task_ids {
                    req.linked_task_ids = tasks;
                }
                if let Some(st) = args.status.as_deref() {
                    match st {
                        "running" => {
                            req.status = RequestStatus::Running;
                            req.pause_reason.clear();
                        }
                        "paused" => {
                            req.status = RequestStatus::Paused;
                            if let Some(reason) = args.pause_reason.clone() {
                                req.pause_reason = reason;
                            }
                        }
                        _ => {}
                    }
                } else if let Some(reason) = args.pause_reason {
                    req.pause_reason = reason;
                }
                req.updated_at = now;
                let id = req.id.clone();
                let title = req.title.clone();
                self.save_locked(&items)?;
                if let Some(h) = &host {
                    h.mark_turn_tracked_request();
                }
                format!("Updated request `{id}` (\"{title}\").")
            } else {
                // Only root/orchestrator sessions create brand-new Requests; child sessions
                // update the open Request already linked to them.
                if let Some(h) = &host
                    && h.info().parent_id.is_some()
                {
                    return Err(
                        "only the root/orchestrator session should create a new Request; child sessions update their linked Request"
                            .into(),
                    );
                }
                let (turn_req, entry_id, excerpt) = caller_turn_meta.unwrap_or_default();
                let resolved_requester = if !turn_req.is_empty() {
                    turn_req
                } else {
                    requester.unwrap_or_else(|| "Owner".into())
                };
                let title: String = args
                    .title
                    .map(|s| clean_title(&s, 48))
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| {
                        if excerpt.is_empty() {
                            "Async task".into()
                        } else {
                            clean_title(&excerpt, 36)
                        }
                    });
                let id = format!("req-{}", &util::new_id()[..8]);
                let status = match args.status.as_deref() {
                    Some("paused") => RequestStatus::Paused,
                    _ => RequestStatus::Running,
                };
                let item = RequestItem {
                    id: id.clone(),
                    session_id: caller_id.to_string(),
                    requester: resolved_requester.clone(),
                    title: title.clone(),
                    prompt_entry_id: entry_id,
                    prompt_excerpt: excerpt,
                    linked_session_id: args.linked_session_id.filter(|s| !s.is_empty()),
                    linked_task_ids: args.linked_task_ids.unwrap_or_default(),
                    status,
                    pause_reason: args.pause_reason.unwrap_or_default(),
                    summary: args
                        .progress
                        .unwrap_or_else(|| "Working on it…".into())
                        .chars()
                        .take(800)
                        .collect(),
                    answer_entry_id: None,
                    unread: false,
                    created_at: now,
                    updated_at: now,
                };
                items.push(item);
                Self::trim_locked(&mut items);
                self.save_locked(&items)?;
                if let Some(h) = &host {
                    h.mark_turn_tracked_request();
                }
                format!("Tracking request `{id}` for {resolved_requester}: \"{title}\".")
            }
        };
        hub.requests_changed();
        Ok(result_msg)
    }

    pub fn resolve_from_tool(
        &self,
        hub: &Arc<Hub>,
        caller_id: &str,
        args: ResolveRequestArgs,
    ) -> Result<ResolvedRequestInfo, String> {
        let now = util::unix_millis();
        let status = match args.status.as_str() {
            "cancelled" => RequestStatus::Cancelled,
            _ => RequestStatus::Done,
        };
        let (resolved, done_item) = {
            let mut items = lock(&self.items);
            let pos = if let Some(id) = args.id.as_deref() {
                items
                    .iter()
                    .position(|r| r.id == id)
                    .ok_or_else(|| format!("there is no request with id `{id}`"))?
            } else {
                items
                    .iter()
                    .rposition(|r| {
                        r.status.is_open()
                            && (r.linked_session_id.as_deref() == Some(caller_id)
                                || r.session_id == caller_id)
                    })
                    .ok_or_else(|| "there is no open request for this session".to_string())?
            };
            let info = ResolvedRequestInfo {
                id: items[pos].id.clone(),
                requester: items[pos].requester.clone(),
                status: status.as_str().to_string(),
                summary: args.summary.chars().take(1200).collect(),
            };
            let done_clone = if status == RequestStatus::Cancelled {
                items.remove(pos);
                None
            } else {
                let req = &mut items[pos];
                req.status = status;
                req.pause_reason.clear();
                req.summary = info.summary.clone();
                req.unread = true;
                req.answer_entry_id = None; // Filled when assistant's final text lands.
                req.updated_at = now;
                Some(req.clone())
            };
            self.save_locked(&items)?;
            (info, done_clone)
        };
        hub.requests_changed();
        if let Some(item) = done_item {
            let infos = hub.all_infos();
            hub.broadcast(&json!({
                "event": "request-done",
                "data": Self::enrich(&infos, &item),
            }));
        }
        Ok(resolved)
    }

    /// Resumes a paused request by waking its linked child session (if still present)
    /// or its main session.
    pub async fn resume(&self, hub: &Arc<Hub>, id: &str) -> Result<Value, String> {
        let now = util::unix_millis();
        let (target_session, item_clone) = {
            let mut items = lock(&self.items);
            let req = items
                .iter_mut()
                .find(|r| r.id == id)
                .ok_or_else(|| format!("there is no request with id `{id}`"))?;
            req.status = RequestStatus::Running;
            req.pause_reason.clear();
            req.updated_at = now;
            let infos = hub.all_infos();
            let target = req
                .linked_session_id
                .as_deref()
                .filter(|cid| infos.contains_key(*cid))
                .unwrap_or(req.session_id.as_str())
                .to_string();
            let item = req.clone();
            self.save_locked(&items)?;
            (target, item)
        };

        let host = hub.host(&target_session)?;
        let prompt = format!(
            "[Resume request `{}` for {}: \"{}\"]\nOriginal prompt: {}\nContinue working on this request and call `resolve_request` with the final summary when finished.",
            item_clone.id, item_clone.requester, item_clone.title, item_clone.prompt_excerpt
        );
        let mut msg = Outgoing::from(prompt);
        if item_clone.requester != "Owner" && !item_clone.requester.is_empty() {
            msg.sender = Some(item_clone.requester.clone());
        }
        host.send_internal(msg, false).await?;
        hub.requests_changed();
        let infos = hub.all_infos();
        Ok(Self::enrich(&infos, &item_clone))
    }

    pub fn mark_done(
        &self,
        hub: &Arc<Hub>,
        id: &str,
        summary: Option<String>,
    ) -> Result<Value, String> {
        let now = util::unix_millis();
        let item = {
            let mut items = lock(&self.items);
            let req = items
                .iter_mut()
                .find(|r| r.id == id)
                .ok_or_else(|| format!("there is no request with id `{id}`"))?;
            req.status = RequestStatus::Done;
            req.pause_reason.clear();
            req.unread = false;
            if let Some(s) = summary.filter(|s| !s.trim().is_empty()) {
                req.summary = s.trim().chars().take(1200).collect();
            }
            req.updated_at = now;
            let cloned = req.clone();
            self.save_locked(&items)?;
            cloned
        };
        hub.requests_changed();
        let infos = hub.all_infos();
        Ok(Self::enrich(&infos, &item))
    }

    pub fn mark_read(&self, hub: &Arc<Hub>, id: &str) -> Result<Value, String> {
        let item = {
            let mut items = lock(&self.items);
            let req = items
                .iter_mut()
                .find(|r| r.id == id)
                .ok_or_else(|| format!("there is no request with id `{id}`"))?;
            req.unread = false;
            let cloned = req.clone();
            self.save_locked(&items)?;
            cloned
        };
        hub.requests_changed();
        let infos = hub.all_infos();
        Ok(Self::enrich(&infos, &item))
    }

    pub fn dismiss(&self, hub: &Arc<Hub>, id: &str) -> Result<(), String> {
        {
            let mut items = lock(&self.items);
            let before = items.len();
            items.retain(|r| r.id != id);
            if items.len() == before {
                return Err(format!("there is no request with id `{id}`"));
            }
            self.save_locked(&items)?;
        }
        hub.requests_changed();
        Ok(())
    }

    pub fn open_for_session(&self, session_id: &str) -> Vec<OpenRequestSummary> {
        let items = lock(&self.items);
        items
            .iter()
            .filter(|r| {
                r.status.is_open()
                    && (r.session_id == session_id
                        || r.linked_session_id.as_deref() == Some(session_id))
            })
            .map(|r| OpenRequestSummary {
                id: r.id.clone(),
                requester: r.requester.clone(),
                status: r.status.as_str().to_string(),
                title: r.title.clone(),
                pause_reason: r.pause_reason.clone(),
            })
            .collect()
    }
}

pub struct HubRequests(pub Arc<Hub>);

impl RequestService for HubRequests {
    fn track(
        &self,
        caller_id: &str,
        requester: Option<String>,
        args: TrackRequestArgs,
    ) -> Result<String, String> {
        self.0
            .requests
            .track_from_tool(&self.0, caller_id, requester, args)
    }

    fn resolve(
        &self,
        caller_id: &str,
        args: ResolveRequestArgs,
    ) -> Result<ResolvedRequestInfo, String> {
        self.0.requests.resolve_from_tool(&self.0, caller_id, args)
    }

    fn open_for_session(&self, session_id: &str) -> Vec<OpenRequestSummary> {
        self.0.requests.open_for_session(session_id)
    }
}
