//! The two signals that reach into a running turn: steer and stop.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::ask::Gate;
use crate::config::Provider;
use crate::goal::{self, Goal};
use crate::message::Outgoing;

/// Maximum automatic background wake-ups permitted within `WAKE_WINDOW`
/// before the circuit breaker pauses further wakes until the user steps in.
pub const MAX_WAKES: u32 = 20;
/// Sliding window for the automatic wake-up circuit breaker. Long-running
/// autonomous sessions that wake every few minutes never exhaust it; only a
/// tight runaway loop inside one minute trips the breaker.
pub const WAKE_WINDOW: Duration = Duration::from_secs(60);

/// News of a background task, for the model.
#[derive(Debug, Clone, Default)]
pub struct TaskNotice {
    /// The task's id. A newer notice about it replaces an undelivered one.
    pub task: String,
    pub text: String,
    /// Whether it starts a turn when none is running. Otherwise it waits for
    /// the next one.
    pub wake: bool,
    /// Requesters attributed to this task/child event (merged into wake turn `for_users`).
    pub for_users: Vec<String>,
}

#[derive(Default)]
struct State {
    /// A model change waiting for the next request.
    target: Option<(Provider, Option<String>)>,
    steers: VecDeque<Outgoing>,
    followups: VecDeque<Outgoing>,
    notices: Vec<TaskNotice>,
    /// The user stopped a turn: nothing starts on its own until they send
    /// something.
    held: bool,
    /// Timestamps of turns started on their own within `WAKE_WINDOW`.
    wake_times: VecDeque<Instant>,
    /// True once too many automatic wakes happened inside `WAKE_WINDOW`.
    wakes_tripped: bool,
    /// True once the UI/user has already been told about the current trip.
    exhausted_reported: bool,
    goal: Option<Goal>,
    /// Present while a turn is running.
    turn: Option<CancellationToken>,
}

struct Shared {
    state: Mutex<State>,
    /// Bumped whenever the undelivered messages change.
    changed: watch::Sender<u64>,
    /// The number of steering messages waiting to be delivered.
    waiting: watch::Sender<usize>,
}

/// A handle an interface keeps while the agent runs.
#[derive(Clone)]
pub struct Control {
    shared: Arc<Shared>,
    gate: Gate,
}

impl Default for Control {
    fn default() -> Self {
        Control {
            gate: Gate::default(),
            shared: Arc::new(Shared {
                state: Mutex::new(State::default()),
                waiting: watch::Sender::new(0),
                changed: watch::Sender::new(0),
            }),
        }
    }
}

impl Control {
    fn state(&self) -> MutexGuard<'_, State> {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// A control with signals of its own that answers to the same permission
    /// settings and asks the same user. For a subagent.
    pub fn child(&self) -> Control {
        Control {
            gate: self.gate.clone(),
            ..Control::default()
        }
    }

    /// Questions for the user.
    pub fn gate(&self) -> &Gate {
        &self.gate
    }

    fn publish(&self, state: &State) {
        self.shared.waiting.send_replace(state.steers.len());
        self.shared.changed.send_modify(|version| *version += 1);
    }

    /// Messages the model has not received: steering ones, then queued ones.
    pub fn pending(&self) -> (Vec<String>, Vec<String>) {
        let state = self.state();
        (
            state.steers.iter().map(Outgoing::shown).collect(),
            state
                .followups
                .iter()
                .filter(|message| !message.goal)
                .map(Outgoing::shown)
                .collect(),
        )
    }

    /// Switches the model or its settings from the next request on, even in
    /// the middle of a turn.
    pub fn set_target(&self, provider: Provider, api_key: Option<String>) {
        self.state().target = Some((provider, api_key));
    }

    pub(crate) fn take_target(&self) -> Option<(Provider, Option<String>)> {
        self.state().target.take()
    }

    pub fn goal(&self) -> Option<Goal> {
        self.state().goal.clone()
    }

    /// Puts back a goal saved earlier, as it was.
    pub fn restore_goal(&self, goal: Option<Goal>) {
        let mut state = self.state();
        state.goal = goal;
        self.publish(&state);
    }

    /// Replaces any goal with a new one and sends its first message.
    pub fn set_goal(&self, text: &str) {
        let mut state = self.state();
        state.goal = Some(Goal::new(text));
        state.followups.retain(|message| !message.goal);
        state
            .followups
            .push_back(Outgoing::goal(goal::start_message(text)));
        self.publish(&state);
    }

    /// Picks up a goal that is paused or blocked.
    pub fn resume_goal(&self) -> bool {
        let mut state = self.state();
        let Some(goal) = state.goal.as_mut() else {
            return false;
        };
        if goal.status == goal::Status::Active || goal.status == goal::Status::Complete {
            return false;
        }
        goal.status = goal::Status::Active;
        goal.note.clear();
        goal.rounds = 0;
        let message = goal::resume_message(&goal.text);
        state.followups.push_back(Outgoing::goal(message));
        self.publish(&state);
        true
    }

    /// Keeps the goal but stops working toward it on its own.
    pub fn pause_goal(&self, why: &str) {
        let mut state = self.state();
        if let Some(goal) = state.goal.as_mut()
            && goal.status == goal::Status::Active
        {
            goal.status = goal::Status::Paused;
            goal.note = why.to_string();
            state.followups.retain(|message| !message.goal);
            self.publish(&state);
        }
    }

    pub fn clear_goal(&self) {
        let mut state = self.state();
        state.goal = None;
        state.followups.retain(|message| !message.goal);
        self.publish(&state);
    }

    /// What `update_goal` does.
    pub(crate) fn report_goal(&self, status: &str, summary: &str) -> Result<String, String> {
        let status = match status {
            "complete" => goal::Status::Complete,
            "blocked" => goal::Status::Blocked,
            _ => return Err("`status` is complete or blocked".into()),
        };
        let mut state = self.state();
        match state.goal.as_mut() {
            Some(goal) if goal.status == goal::Status::Active => {
                goal.status = status;
                goal.note = summary.to_string();
                state.followups.retain(|message| !message.goal);
                self.publish(&state);
                Ok("Recorded. Tell the user the outcome.".into())
            }
            _ => Err("there is no goal being worked on".into()),
        }
    }

    /// After a round that ran to its end: whether to start another. While
    /// the model is `waiting` for background work, its news starts the next
    /// one instead.
    pub(crate) fn continue_goal(&self, continuation: bool, calls: usize, waiting: bool) {
        let mut state = self.state();
        // The user's own messages come first.
        if !state.followups.is_empty() || waiting || state.notices.iter().any(|n| n.wake) {
            return;
        }
        let Some(goal) = state.goal.as_mut() else {
            return;
        };
        if goal.status != goal::Status::Active {
            return;
        }
        if continuation && calls == 0 {
            goal.status = goal::Status::Paused;
            goal.note = "No progress: the last round only replied.".into();
        } else if goal.rounds >= goal::MAX_ROUNDS {
            goal.status = goal::Status::Paused;
            goal.note = format!("Reached {} rounds in a row.", goal::MAX_ROUNDS);
        } else {
            goal.rounds += 1;
            let message = goal::continue_message(&goal.text);
            state.followups.push_back(Outgoing::goal(message));
        }
        self.publish(&state);
    }

    pub fn watch_pending(&self) -> watch::Receiver<u64> {
        self.shared.changed.subscribe()
    }

    /// Leaves news for the model.
    pub fn notify(&self, notice: TaskNotice) {
        let mut state = self.state();
        if notice.task.starts_with("session:")
            && let Some(existing) = state.notices.iter_mut().find(|old| old.task == notice.task)
            && existing.wake
        {
            // Keep an unread waking report instead of overwriting it with a
            // follow-up notice from the same child session.
            existing.text.push_str("\n\n");
            existing.text.push_str(&notice.text);
            existing.wake |= notice.wake;
            for user in notice.for_users {
                if !existing.for_users.contains(&user) {
                    existing.for_users.push(user);
                }
            }
        } else {
            state.notices.retain(|old| old.task != notice.task);
            state.notices.push(notice);
        }
        self.publish(&state);
    }

    /// The model learned about `task` some other way.
    pub fn drop_notice(&self, task: &str) {
        let mut state = self.state();
        let before = state.notices.len();
        state.notices.retain(|notice| notice.task != task);
        if state.notices.len() != before {
            self.publish(&state);
        }
    }

    /// The tasks are gone: so is their undelivered news.
    pub fn forget_news(&self) {
        let mut state = self.state();
        state.notices.clear();
        self.publish(&state);
    }

    pub(crate) fn take_notices(&self) -> Vec<TaskNotice> {
        let mut state = self.state();
        if state.notices.is_empty() {
            return Vec::new();
        }
        let notices = std::mem::take(&mut state.notices);
        self.publish(&state);
        notices
    }

    /// Whether a turn should start by itself to deliver news.
    pub fn wake_due(&self) -> bool {
        let now = Instant::now();
        let mut state = self.state();
        prune_wakes(&mut state, now);
        due(&state)
    }

    /// News is waiting only because too many turns started on their own in a
    /// short window.
    pub fn wakes_exhausted(&self) -> bool {
        let now = Instant::now();
        let mut state = self.state();
        prune_wakes(&mut state, now);
        exhausted(&state)
    }

    /// Returns true once per circuit-breaker trip when waking news is blocked,
    /// so callers can surface a notice immediately instead of stalling silently.
    pub fn take_exhausted_alert(&self) -> bool {
        let now = Instant::now();
        let mut state = self.state();
        prune_wakes(&mut state, now);
        if exhausted(&state) && !state.exhausted_reported {
            state.wakes_tripped = true;
            state.exhausted_reported = true;
            true
        } else {
            false
        }
    }

    /// The user stopped Iris and has sent nothing since.
    pub fn is_held(&self) -> bool {
        self.state().held
    }

    /// Counts a turn that starts by itself, if one is due.
    pub(crate) fn begin_wake(&self) -> bool {
        self.begin_wake_at(Instant::now())
    }

    fn begin_wake_at(&self, now: Instant) -> bool {
        let mut state = self.state();
        prune_wakes(&mut state, now);
        let ready = due(&state);
        if ready {
            state.wake_times.push_back(now);
        } else if !state.held
            && state.turn.is_none()
            && state.followups.is_empty()
            && state.notices.iter().any(|n| n.wake)
            && state.wake_times.len() >= MAX_WAKES as usize
        {
            state.wakes_tripped = true;
        }
        ready
    }

    /// Enter: reaches the model as soon as possible. When nothing is running
    /// the message starts the next turn.
    pub fn steer(&self, message: impl Into<Outgoing>) {
        let message = message.into();
        let mut state = self.state();
        // A command of the user's own waits for the turn to end.
        if state.turn.is_some() && !message.shell {
            state.steers.push_back(message);
        } else {
            state.followups.push_back(message);
        }
        self.publish(&state);
    }

    /// Tab: held until the current turn ends.
    pub fn queue(&self, message: impl Into<Outgoing>) {
        let mut state = self.state();
        state.followups.push_back(message.into());
        self.publish(&state);
    }

    /// Esc: ends the running turn. Undelivered steering messages are sent as
    /// the next turn, ahead of queued ones.
    pub fn stop(&self) {
        let mut state = self.state();
        let Some(turn) = state.turn.clone() else {
            return;
        };
        while let Some(text) = state.steers.pop_back() {
            state.followups.push_front(text);
        }
        // Nothing may start on its own again until the user says something,
        // or the news of what was just set aside would restart the work.
        state.held = true;
        self.publish(&state);
        turn.cancel();
    }

    /// Leaving: drops every undelivered message, then ends the running turn,
    /// so nothing starts on the way out.
    pub fn quit(&self) {
        self.pause_goal("Iris was closed.");
        let mut state = self.state();
        state.steers.clear();
        state.followups.clear();
        state.notices.clear();
        state.held = true;
        self.publish(&state);
        if let Some(turn) = &state.turn {
            turn.cancel();
        }
    }

    /// Takes back the newest message the model has not received.
    pub fn take_back(&self) -> Option<Outgoing> {
        let mut state = self.state();
        let text = match state.followups.iter().rposition(|message| !message.goal) {
            Some(index) => state.followups.remove(index),
            None => state.steers.pop_back(),
        };
        self.publish(&state);
        text
    }

    pub fn is_running(&self) -> bool {
        self.state().turn.is_some()
    }

    pub fn has_steer(&self) -> bool {
        !self.state().steers.is_empty()
    }

    pub fn has_pending(&self) -> bool {
        let state = self.state();
        !state.steers.is_empty() || !state.followups.is_empty()
    }

    /// Resolves once a steering message is waiting.
    pub async fn steered(&self) {
        let mut receiver = self.shared.waiting.subscribe();
        // The sender lives as long as `self`, so this cannot fail.
        let _ = receiver.wait_for(|count| *count > 0).await;
    }

    pub(crate) fn take_steers(&self) -> Vec<Outgoing> {
        let mut state = self.state();
        let steers: Vec<Outgoing> = state.steers.drain(..).collect();
        if !steers.is_empty() {
            heard_from_user(&mut state);
        }
        self.publish(&state);
        steers
    }

    pub(crate) fn next_followup(&self) -> Option<Outgoing> {
        let mut state = self.state();
        let next = state.followups.pop_front();
        if let Some(message) = &next {
            // A command of the user's own asks nothing of the model.
            if !message.goal && !message.shell {
                heard_from_user(&mut state);
            }
            self.publish(&state);
        }
        next
    }

    pub(crate) fn begin_turn(&self) -> CancellationToken {
        let token = CancellationToken::new();
        self.state().turn = Some(token.clone());
        token
    }

    /// Ends the turn unless a steering message arrived in the meantime.
    pub(crate) fn try_end_turn(&self) -> bool {
        let mut state = self.state();
        let news = !state.held && state.notices.iter().any(|notice| notice.wake);
        if !state.steers.is_empty() || news {
            return false;
        }
        state.turn = None;
        true
    }

    pub(crate) fn end_turn(&self) {
        let mut state = self.state();
        while let Some(text) = state.steers.pop_back() {
            state.followups.push_front(text);
        }
        self.publish(&state);
        state.turn = None;
    }
}

fn prune_wakes(state: &mut State, now: Instant) {
    while let Some(oldest) = state.wake_times.front() {
        if now.saturating_duration_since(*oldest) >= WAKE_WINDOW {
            state.wake_times.pop_front();
        } else {
            break;
        }
    }
}

fn due(state: &State) -> bool {
    state.turn.is_none()
        && state.followups.is_empty()
        && !state.held
        && !state.wakes_tripped
        && state.wake_times.len() < MAX_WAKES as usize
        && state.notices.iter().any(|notice| notice.wake)
}

fn exhausted(state: &State) -> bool {
    !state.held
        && (state.wakes_tripped || state.wake_times.len() >= MAX_WAKES as usize)
        && state.notices.iter().any(|n| n.wake)
}

fn heard_from_user(state: &mut State) {
    state.held = false;
    state.wake_times.clear();
    state.wakes_tripped = false;
    state.exhausted_reported = false;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn news() -> TaskNotice {
        TaskNotice {
            task: "1".into(),
            text: "ended".into(),
            wake: true,
            ..TaskNotice::default()
        }
    }

    #[test]
    fn only_so_many_turns_start_without_the_user() {
        let control = Control::default();
        for _ in 0..MAX_WAKES {
            control.notify(news());
            assert!(control.begin_wake());
            control.take_notices();
        }
        control.notify(news());
        assert!(!control.begin_wake());
        assert!(control.wakes_exhausted());
        assert!(control.take_exhausted_alert());
        // Reported once until the user steps in.
        assert!(!control.take_exhausted_alert());
        // Something from the user starts the count again.
        control.steer("go on");
        control.next_followup();
        assert!(control.begin_wake());
    }

    #[test]
    fn slow_autonomous_wakes_outside_window_never_exhaust() {
        let control = Control::default();
        let start = Instant::now();
        // Simulate 50 child-session wakes spread 5 seconds apart (> 4 minutes total):
        // never more than 12 inside any 60-second window, so it must never stall.
        for i in 0..50u64 {
            control.notify(TaskNotice {
                task: format!("session:child-{i}"),
                text: format!("report {i}"),
                wake: true,
                ..TaskNotice::default()
            });
            assert!(
                control.begin_wake_at(start + Duration::from_secs(i * 5)),
                "wake {i} should not have tripped circuit breaker"
            );
            control.take_notices();
        }
        assert!(!control.wakes_exhausted());
    }

    #[test]
    fn a_newer_notice_about_a_task_replaces_the_older_one() {
        let control = Control::default();
        control.notify(news());
        control.notify(news());
        assert_eq!(control.take_notices().len(), 1);
    }

    #[test]
    fn unread_session_report_is_preserved_when_followup_arrives() {
        let control = Control::default();
        control.notify(TaskNotice {
            task: "session:child-1".into(),
            text: "first report".into(),
            wake: true,
            ..TaskNotice::default()
        });
        control.notify(TaskNotice {
            task: "session:child-1".into(),
            text: "user intervened".into(),
            wake: false,
            ..TaskNotice::default()
        });
        let notices = control.take_notices();
        assert_eq!(notices.len(), 1);
        assert!(notices[0].wake);
        assert!(notices[0].text.contains("first report"));
        assert!(notices[0].text.contains("user intervened"));
    }
}
