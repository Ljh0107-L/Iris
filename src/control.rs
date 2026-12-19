//! The two signals that reach into a running turn: steer and stop.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::ask::Gate;
use crate::config::Provider;
use crate::message::Outgoing;

/// Maximum automatic background wake-ups permitted within `WAKE_WINDOW`
/// before the circuit breaker pauses further wakes until the user steps in.
pub const MAX_WAKES: u32 = 20;
/// Sliding window for the automatic wake-up circuit breaker. Long-running
/// autonomous sessions that wake every few minutes never exhaust it; only a
/// tight runaway loop inside one minute trips the breaker.
pub const WAKE_WINDOW: Duration = Duration::from_secs(60);

/// News of a background task, or a message from another session, for the model.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct TaskNotice {
    /// The task's id. A newer notice about it replaces an undelivered one.
    pub task: String,
    pub text: String,
    /// Whether it starts a turn when none is running. Otherwise it waits for
    /// the next one.
    pub wake: bool,
}

#[derive(Default)]
struct State {
    /// A model change waiting for the next request.
    target: Option<(Provider, Option<String>)>,
    steers: VecDeque<Outgoing>,
    followups: VecDeque<Outgoing>,
    notices: Vec<TaskNotice>,
    /// Esc holds news until the user speaks. A scheduled turn can still run.
    held: bool,
    /// The hold is another session's doing, not the user's: a message lifts it.
    held_by_session: bool,
    /// Timestamps of turns started on their own within `WAKE_WINDOW`.
    wake_times: VecDeque<Instant>,
    /// The last allowed wake must still be able to collect its own news.
    wake_reserved: bool,
    /// True once too many automatic wakes happened inside `WAKE_WINDOW`.
    wakes_tripped: bool,
    /// True once the UI/user has already been told about the current trip.
    exhausted_reported: bool,
    /// Present while a turn is running.
    turn: Option<CancellationToken>,
}

impl State {
    fn requeue_steers(&mut self) {
        while let Some(message) = self.steers.pop_back() {
            self.followups.push_front(message);
        }
    }

    fn has_waking_news(&self) -> bool {
        !self.held && self.notices.iter().any(|notice| notice.wake)
    }

    fn can_start_wake(&self) -> bool {
        !self.wake_reserved
            && self.turn.is_none()
            && self.followups.is_empty()
            && self.has_waking_news()
    }

    fn at_wake_limit(&self) -> bool {
        self.wakes_tripped || (!self.wake_reserved && self.wake_times.len() >= MAX_WAKES as usize)
    }

    fn news_paused(&self) -> bool {
        self.held || self.at_wake_limit()
    }
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    /// Bumped whenever the undelivered messages change.
    changed: watch::Sender<u64>,
    /// The number of steering messages waiting to be delivered.
    waiting: watch::Sender<usize>,
}

/// A handle an interface keeps while the agent runs.
#[derive(Clone, Default)]
pub struct Control {
    shared: Arc<Shared>,
    gate: Gate,
}

impl Control {
    fn state(&self) -> MutexGuard<'_, State> {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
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
                .filter(|message| message.is_user())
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

    pub fn watch_pending(&self) -> watch::Receiver<u64> {
        self.shared.changed.subscribe()
    }

    /// Leaves news for the model.
    pub fn notify(&self, notice: TaskNotice) {
        let mut state = self.state();
        state.notices.retain(|old| old.task != notice.task);
        state.notices.push(notice);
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
        let mut state = self.wake_state(Instant::now());
        // A queued schedule starts its own turn even after Esc or a trip. It
        // must not take paused news along on any of that turn's requests.
        if state.news_paused() {
            return Vec::new();
        }
        state.wake_reserved = false;
        if state.notices.is_empty() {
            return Vec::new();
        }
        let notices = std::mem::take(&mut state.notices);
        self.publish(&state);
        notices
    }

    fn wake_state(&self, now: Instant) -> MutexGuard<'_, State> {
        let mut state = self.state();
        while state
            .wake_times
            .front()
            .is_some_and(|oldest| now.saturating_duration_since(*oldest) >= WAKE_WINDOW)
        {
            state.wake_times.pop_front();
        }
        state
    }

    /// Whether a turn should start by itself to deliver news.
    pub fn wake_due(&self) -> bool {
        let state = self.wake_state(Instant::now());
        state.can_start_wake() && !state.at_wake_limit()
    }

    /// News is waiting only because too many turns started on their own in a
    /// short window.
    pub fn wakes_exhausted(&self) -> bool {
        let state = self.wake_state(Instant::now());
        state.at_wake_limit() && state.has_waking_news()
    }

    /// Returns true once per circuit-breaker trip when waking news is blocked,
    /// so callers can surface a notice immediately instead of stalling silently.
    pub fn take_exhausted_alert(&self) -> bool {
        let mut state = self.wake_state(Instant::now());
        if state.at_wake_limit() && state.has_waking_news() && !state.exhausted_reported {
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
        let mut state = self.wake_state(now);
        if !state.can_start_wake() {
            return false;
        }
        if state.at_wake_limit() {
            state.wakes_tripped = true;
            return false;
        }
        state.wake_times.push_back(now);
        state.wake_reserved = true;
        true
    }

    /// Enter: reaches the model as soon as possible. When nothing is running
    /// the message starts the next turn.
    pub fn steer(&self, message: impl Into<Outgoing>) {
        let message = message.into();
        let mut state = self.state();
        // Only a person can steer. Scheduled and delegated work gets its own turn.
        if state.turn.is_some() && message.is_user() && !message.shell {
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
        self.stop_turn(false);
    }

    fn stop_turn(&self, by_session: bool) {
        let mut state = self.state();
        let Some(turn) = state.turn.clone() else {
            return;
        };
        state.requeue_steers();
        // Stopping a scheduled turn from another session cannot downgrade Esc.
        state.held_by_session = by_session && (!state.held || state.held_by_session);
        state.held = true;
        self.publish(&state);
        turn.cancel();
    }

    /// Another session stops this one. Its news starts nothing either, but
    /// a message from a session does: the one that stopped it can give it
    /// other work.
    pub fn stop_by_session(&self) {
        self.stop_turn(true);
    }

    /// Leaves a message from another session, which starts a turn unless
    /// the user stopped the last one.
    pub fn message(&self, message: TaskNotice) {
        {
            let mut state = self.state();
            if state.held_by_session {
                state.held = false;
                state.held_by_session = false;
            }
        }
        self.notify(message);
    }

    /// Leaving: drops every undelivered message, then ends the running turn,
    /// so nothing starts on the way out.
    pub fn quit(&self) {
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

    /// Takes back the user's newest message, never an automatic turn.
    pub fn take_back(&self) -> Option<Outgoing> {
        let mut state = self.state();
        let text = state
            .followups
            .iter()
            .rposition(Outgoing::is_user)
            .and_then(|index| state.followups.remove(index))
            .or_else(|| state.steers.pop_back());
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
            if message.is_user() && !message.shell {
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
        let mut state = self.wake_state(Instant::now());
        if !state.steers.is_empty() || (state.has_waking_news() && !state.news_paused()) {
            return false;
        }
        state.turn = None;
        true
    }

    pub(crate) fn end_turn(&self) {
        let mut state = self.state();
        state.wake_reserved = false;
        state.requeue_steers();
        self.publish(&state);
        state.turn = None;
    }
}

fn heard_from_user(state: &mut State) {
    state.held = false;
    state.held_by_session = false;
    state.wake_times.clear();
    state.wake_reserved = false;
    state.wakes_tripped = false;
    state.exhausted_reported = false;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::UserKind;

    fn news() -> TaskNotice {
        TaskNotice {
            task: "1".into(),
            text: "ended".into(),
            wake: true,
        }
    }

    #[test]
    fn only_so_many_turns_start_without_the_user() {
        let control = Control::default();
        for _ in 0..MAX_WAKES {
            control.notify(news());
            assert!(control.begin_wake());
            assert!(!control.take_exhausted_alert());
            assert_eq!(control.take_notices().len(), 1);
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
    fn automatic_turns_leave_esc_and_held_news_alone() {
        let control = Control::default();
        control.begin_turn();
        control.queue(Outgoing::cron("tick".into()));
        control.steer(Outgoing::delegated("child task".into()));
        assert!(!control.has_steer());
        assert!(control.take_back().is_none());
        control.stop();
        control.end_turn();
        control.notify(news());

        for kind in [UserKind::Cron, UserKind::Delegated] {
            let message = control.next_followup().unwrap();
            assert_eq!(message.kind(UserKind::Input), kind);
            control.begin_turn();
            assert!(control.is_held());
            assert!(control.take_notices().is_empty());
            assert!(control.try_end_turn());
            control.end_turn();
            assert!(!control.wake_due());
        }

        // A person quoting a scheduler payload is still a person.
        control.steer("<cron_event>tick</cron_event>");
        assert!(control.next_followup().unwrap().is_user());
        assert!(!control.is_held());
        assert_eq!(control.take_notices().len(), 1);
    }

    #[test]
    fn a_scheduled_turn_does_not_reset_or_bypass_the_wake_limit() {
        let control = Control::default();
        for _ in 0..MAX_WAKES {
            control.notify(news());
            assert!(control.begin_wake());
            assert_eq!(control.take_notices().len(), 1);
        }
        control.notify(news());
        // Check both the full window and the latched circuit breaker.
        for first in [true, false] {
            control.queue(Outgoing::cron("tick".into()));
            assert!(control.next_followup().is_some());
            control.begin_turn();
            assert!(control.take_notices().is_empty());
            assert!(control.try_end_turn());
            control.end_turn();
            assert!(control.wakes_exhausted());
            assert_eq!(control.take_exhausted_alert(), first);
        }
        control.begin_turn();
        control.steer("resume");
        assert_eq!(control.take_steers().len(), 1);
        assert_eq!(control.take_notices().len(), 1);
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
    fn stopping_preserves_steer_order_and_only_a_session_hold_can_be_lifted_by_news() {
        for by_session in [false, true] {
            let control = Control::default();
            let stop = control.begin_turn();
            control.queue("last");
            control.steer("first");
            control.steer("second");
            if by_session {
                control.stop_by_session();
            } else {
                control.stop();
            }
            control.end_turn();
            assert!(stop.is_cancelled());
            assert_eq!(control.pending().1, ["first", "second", "last"]);
            control.message(news());
            assert_eq!(control.is_held(), !by_session);
        }
    }

    #[test]
    fn a_newer_notice_about_a_task_replaces_the_older_one() {
        let control = Control::default();
        control.notify(news());
        control.notify(news());
        assert_eq!(control.take_notices().len(), 1);
    }
}
