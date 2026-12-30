//! Bounded single-turn driving shared by the headless frontend.
//!
//! One prompt turn is drained through the same [`WorkerSession`] seam the
//! interactive frontends read. The response is bounded by event count,
//! aggregate answer bytes, and wall time; cancellation evidence is bounded
//! by a separate quiesce grace. Nothing here renders or stores the answer.

use std::fmt;
use std::time::{Duration, Instant};

use siralos_core::tool::ToolLoopEvent;

use crate::sanitize::sanitize_for_display;
use crate::session_worker::WorkerSession;

/// Wall-time budget for accepting events from one prompt turn; a separate
/// bounded quiesce grace may follow.
pub(crate) const DEFAULT_TURN_TIMEOUT: Duration = Duration::from_secs(120);
/// Event budget for ONE prompt turn.
const MAX_TURN_EVENTS: usize = 4096;
/// Aggregate UTF-8 byte budget for the answer collected from one turn.
pub(crate) const MAX_ANSWER_BYTES: usize = 64 * 1024;
/// Marker appended when the aggregate answer budget is exceeded. It is part
/// of the byte budget, so the resulting string is always within the cap.
const ANSWER_TRUNCATION_MARKER: &str = "...[truncated]";
/// How long an idle poll waits before checking the turn deadline again.
const IDLE_POLL_INTERVAL: Duration = Duration::from_millis(1);
/// Bounded cooperative drain budget after cancellation or a terminal event.
const QUIESCE_TIMEOUT: Duration = Duration::from_millis(250);
/// Upper bound on discarded events while quiescing a cancelled response.
const MAX_QUIESCE_EVENTS: usize = 256;
/// Maximum length of one recorded failure summary in bytes.
const MAX_FAILURE_BYTES: usize = 200;

/// Why a turn could not be completed.
#[derive(Debug)]
pub(crate) enum TurnRunError {
    /// A prompt turn could not be sent.
    Prompt(String),
    /// A cancelled turn did not reach a quiescent terminal state.
    Quiesce(String),
}

impl fmt::Display for TurnRunError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Prompt(message) => {
                write!(formatter, "prompt: {message}")
            }
            Self::Quiesce(message) => {
                write!(formatter, "turn quiesce: {message}")
            }
        }
    }
}

impl std::error::Error for TurnRunError {}

/// What one prompt turn produced.
///
/// The completion remains untrusted display data: it is never written into a
/// record, a digest, or host evidence.
#[derive(Debug, Default)]
pub(crate) struct TurnOutcome {
    /// Completion text, kept for display only and never stored.
    pub(crate) answer: String,
    /// Tool rounds observed in the turn.
    pub(crate) tool_rounds: usize,
    /// The turn was cancelled.
    pub(crate) cancelled: bool,
    /// The answer was explicitly shortened at [`MAX_ANSWER_BYTES`].
    pub(crate) answer_truncated: bool,
    /// A failure the turn reported, or one the runner detected.
    pub(crate) failure: Option<String>,
}

/// Truncate to a byte limit without splitting a UTF-8 scalar.
fn truncate_utf8_prefix(value: &mut String, limit: usize) {
    let mut end = limit.min(value.len());
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    value.truncate(end);
}

/// Append a provider text delta under the aggregate answer bound.
///
/// Returns `true` when the delta crossed the bound. The marker is included in
/// the bound and the function never accepts more bytes than
/// [`MAX_ANSWER_BYTES`], including when the incoming delta is a single huge
/// string.
fn append_bounded_answer(answer: &mut String, text: &str) -> bool {
    if text.len() <= MAX_ANSWER_BYTES.saturating_sub(answer.len()) {
        answer.push_str(text);
        return false;
    }

    let prefix_budget =
        MAX_ANSWER_BYTES.saturating_sub(ANSWER_TRUNCATION_MARKER.len());
    if answer.len() > prefix_budget {
        truncate_utf8_prefix(answer, prefix_budget);
    }
    let remaining = prefix_budget.saturating_sub(answer.len());
    let mut end = 0;
    for (offset, character) in text.char_indices() {
        let next = offset.saturating_add(character.len_utf8());
        if next > remaining {
            break;
        }
        end = next;
    }
    answer.push_str(&text[..end]);
    answer.push_str(ANSWER_TRUNCATION_MARKER);
    true
}

fn mark_deadline<S: WorkerSession>(
    session: &mut S,
    outcome: &mut TurnOutcome,
    timeout: Duration,
) {
    session.cancel();
    outcome.cancelled = true;
    if outcome.failure.is_none() {
        outcome.failure = Some(format!(
            "turn did not settle within {} ms and was cancelled",
            timeout.as_millis()
        ));
    }
}

fn drain_until_settled<S: WorkerSession>(
    session: &mut S,
    timeout: Duration,
) -> bool {
    let Some(deadline) = Instant::now().checked_add(timeout) else {
        return false;
    };
    let mut drained = 0usize;
    while session.is_responding() {
        if drained >= MAX_QUIESCE_EVENTS || Instant::now() >= deadline {
            return false;
        }
        match session.poll_event() {
            Some(_) => drained += 1,
            None => {
                if !session.is_responding() {
                    return true;
                }
                std::thread::sleep(IDLE_POLL_INTERVAL);
            }
        }
    }
    true
}

/// Send one prompt and drain the turn to its end.
///
/// The response is bounded by event count, aggregate answer bytes, and wall
/// time. The wall deadline is checked before polling and again before accepting
/// the polled event, so an event that arrives just after the deadline cannot be
/// mistaken for a live answer. Once a bound is exceeded, the bounded
/// [`QUIESCE_TIMEOUT`] cleanup grace drains cancellation evidence but never
/// accepts new answer data. A blocking provider call itself remains cooperative
/// because the synchronous `poll_event` seam has no cancellation channel.
pub(crate) fn drive_turn<S: WorkerSession>(
    session: &mut S,
    prompt: &str,
    timeout: Duration,
) -> Result<TurnOutcome, TurnRunError> {
    drive_turn_inner(session, Some(prompt), timeout, None)
}

/// Send one prompt and observe each accepted event before it is consumed.
///
/// The observer runs only after the event-count and wall-time gates accept
/// the event. Returning `false` cancels the turn and stops observation; the
/// caller retains the cause of the stop (for example an output-write error).
/// Bounds and terminal precedence are identical to [`drive_turn`].
pub(crate) fn drive_turn_observed<S: WorkerSession, F>(
    session: &mut S,
    prompt: &str,
    timeout: Duration,
    observe: &mut F,
) -> Result<TurnOutcome, TurnRunError>
where
    F: FnMut(&ToolLoopEvent) -> bool,
{
    let observer: &mut dyn FnMut(&ToolLoopEvent) -> bool = observe;
    drive_turn_inner(session, Some(prompt), timeout, Some(observer))
}

fn drive_turn_inner<S: WorkerSession>(
    session: &mut S,
    prompt: Option<&str>,
    timeout: Duration,
    mut observer: Option<&mut dyn FnMut(&ToolLoopEvent) -> bool>,
) -> Result<TurnOutcome, TurnRunError> {
    let mut outcome = TurnOutcome::default();
    // Start the clock before the fallible/blocking start operation. A transport
    // that returns after the budget is still handled as a deadline violation;
    // making the provider read itself abortable is a separate transport seam.
    // `checked_add` keeps an absurd caller-supplied duration from panicking.
    // A clock that cannot represent the requested deadline fails closed as
    // already expired; normal finite budgets get the exact wall bound.
    let deadline = Instant::now().checked_add(timeout);
    let deadline_reached = || match deadline {
        Some(limit) => Instant::now() >= limit,
        None => true,
    };
    if let Some(prompt) = prompt {
        if let Err(error) = session.send_prompt(prompt) {
            // A provider may have started partially before reporting the refusal;
            // request cancellation and restore the state before the caller's final
            // replay flush.
            if session.is_responding() {
                session.cancel();
                if !drain_until_settled(session, QUIESCE_TIMEOUT) {
                    session.cancel();
                    return Err(TurnRunError::Quiesce(bounded_failure(
                        &format!(
                            "{error}; cancelled turn did not quiesce within {} ms",
                            QUIESCE_TIMEOUT.as_millis()
                        ),
                    )));
                }
                session.turn_settled();
            }
            return Err(TurnRunError::Prompt(error));
        }
    }
    let mut events = 0usize;
    let mut quiesce_required = false;
    let mut terminal_seen = false;
    if deadline_reached() {
        mark_deadline(session, &mut outcome, timeout);
        quiesce_required = true;
    }
    while session.is_responding() {
        // Check before the blocking poll as well as after it. In particular, a
        // zero timeout must not accept a delta that was already queued.
        if deadline_reached() {
            mark_deadline(session, &mut outcome, timeout);
            quiesce_required = true;
            break;
        }
        let event = session.poll_event();
        // Do not process any event, or treat an empty poll as completion, after
        // the wall deadline. The check is deliberately after `poll_event` as
        // well as before it: a provider can return a queued event just late.
        if deadline_reached() {
            mark_deadline(session, &mut outcome, timeout);
            quiesce_required = true;
            break;
        }
        if let Some(event) = event {
            events += 1;
            if events > MAX_TURN_EVENTS {
                session.cancel();
                outcome.cancelled = true;
                if outcome.failure.is_none() {
                    outcome.failure = Some(format!(
                        "turn exceeded {MAX_TURN_EVENTS} events and was cancelled"
                    ));
                }
                quiesce_required = true;
                break;
            }
            let keep_going = match &mut observer {
                Some(observe) => (**observe)(&event),
                None => true,
            };
            if !keep_going {
                session.cancel();
                outcome.cancelled = true;
                quiesce_required = true;
                break;
            }
            match event {
                ToolLoopEvent::TextDelta { text } => {
                    if append_bounded_answer(&mut outcome.answer, &text) {
                        outcome.answer_truncated = true;
                        outcome.cancelled = true;
                        let truncation_failure = format!(
                            "turn answer exceeded the {MAX_ANSWER_BYTES}-byte aggregate cap; answer was truncated and the turn was cancelled"
                        );
                        outcome.failure = Some(match outcome.failure.take() {
                            Some(previous) => {
                                format!("{previous}; {truncation_failure}")
                            }
                            None => truncation_failure,
                        });
                        session.cancel();
                        quiesce_required = true;
                        break;
                    }
                }
                ToolLoopEvent::ToolStarted { .. } => {
                    // R7.2 pairs one call with one result per round, so one
                    // started call is one round.
                    outcome.tool_rounds += 1;
                }
                ToolLoopEvent::ResponseFailed { message } => {
                    outcome.failure = Some(message);
                    terminal_seen = true;
                    break;
                }
                ToolLoopEvent::ToolFailed { message, .. } => {
                    outcome.failure = Some(message);
                }
                ToolLoopEvent::ResponseCancelled => {
                    outcome.cancelled = true;
                    terminal_seen = true;
                    break;
                }
                ToolLoopEvent::ResponseCompleted => {
                    terminal_seen = true;
                    break;
                }
                ToolLoopEvent::ReasoningDelta { .. }
                | ToolLoopEvent::ResponseStarted
                | ToolLoopEvent::ToolCompleted { .. }
                | ToolLoopEvent::ToolCancelled { .. }
                | ToolLoopEvent::ProviderPending
                | ToolLoopEvent::ContextPressure { .. } => {}
            }
        } else {
            std::thread::sleep(IDLE_POLL_INTERVAL);
        }
    }
    if (quiesce_required || terminal_seen)
        && !drain_until_settled(session, QUIESCE_TIMEOUT)
    {
        // Make one final cancellation request before reporting the
        // cleanup failure; some providers expose cancellation only at
        // their next poll boundary.
        session.cancel();
        let detail = match outcome.failure.take() {
            Some(previous) => format!(
                "{previous}; cancelled turn did not quiesce within {} ms",
                QUIESCE_TIMEOUT.as_millis()
            ),
            None => format!(
                "cancelled turn did not quiesce within {} ms",
                QUIESCE_TIMEOUT.as_millis()
            ),
        };
        return Err(TurnRunError::Quiesce(bounded_failure(&detail)));
    }
    // The demand loop runs where the frontends run it: after the turn's events
    // and after the terminal sentinel has restored the application state.
    session.turn_settled();
    Ok(outcome)
}

/// Sanitize a failure summary and bound it to [`MAX_FAILURE_BYTES`].
pub(crate) fn bounded_failure(detail: &str) -> String {
    let safe = sanitize_for_display(detail);
    if safe.len() <= MAX_FAILURE_BYTES {
        return safe;
    }
    let budget = MAX_FAILURE_BYTES.saturating_sub(3);
    let mut bounded = String::new();
    for character in safe.chars() {
        if bounded.len() + character.len_utf8() > budget {
            break;
        }
        bounded.push(character);
    }
    bounded.push_str("...");
    bounded
}

/// Escape the minimum JSON requires.
pub(crate) fn json_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for character in value.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            control if control < ' ' => {
                out.push_str(&format!("\\u{:04x}", u32::from(control)));
            }
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

pub(crate) fn json_optional_string(value: Option<&str>) -> String {
    match value {
        Some(value) => json_string(value),
        None => "null".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    struct StubbornSession {
        responding: bool,
        flood: bool,
        cancelled: bool,
        stays_responding_after_cancel: bool,
        settled: bool,
        terminal_sentinel_delay: Option<Duration>,
        saw_terminal: bool,
        events: std::collections::VecDeque<ToolLoopEvent>,
        poll_delay: Duration,
    }

    impl WorkerSession for StubbornSession {
        fn send_prompt(&mut self, _prompt: &str) -> Result<(), String> {
            self.responding = true;
            Ok(())
        }
        fn poll_event(&mut self) -> Option<ToolLoopEvent> {
            if self.saw_terminal {
                if let Some(delay) = self.terminal_sentinel_delay.take() {
                    std::thread::sleep(delay);
                }
            }
            if !self.poll_delay.is_zero() {
                std::thread::sleep(self.poll_delay);
            }
            let next = self.events.pop_front();
            if matches!(
                &next,
                Some(
                    ToolLoopEvent::ResponseCompleted
                        | ToolLoopEvent::ResponseCancelled
                        | ToolLoopEvent::ResponseFailed { .. }
                )
            ) {
                self.saw_terminal = true;
            }
            if next.is_none()
                && self.saw_terminal
                && !self.stays_responding_after_cancel
            {
                self.responding = false;
            }
            if let Some(event) = next {
                return Some(event);
            }
            if self.flood {
                Some(ToolLoopEvent::TextDelta { text: "x".to_owned() })
            } else {
                None
            }
        }
        fn is_responding(&self) -> bool {
            self.responding
        }
        fn pane(&self) -> Option<crate::tui::ContextPaneData> {
            None
        }
        fn context_report(&self) -> String {
            String::new()
        }
        fn tools_report(&self) -> String {
            String::new()
        }
        fn set_model(&mut self, _model: &str) -> Result<(), String> {
            Ok(())
        }
        fn reload(&mut self) -> Result<String, String> {
            Ok(String::new())
        }
        fn turn_settled(&mut self) {
            self.settled = true;
        }
        fn fetch_models(
            &mut self,
            _cancellation: &crate::session_worker::CancelFlag,
        ) -> Result<Vec<String>, String> {
            Ok(Vec::new())
        }
        fn rebuild(&mut self) -> Result<String, String> {
            Ok(String::new())
        }
        fn status(&self) -> crate::session_worker::SessionStatus {
            crate::session_worker::SessionStatus {
                status: String::new(),
                provider: None,
                model: None,
                endpoint: None,
                protocol: String::new(),
                credential_display: None,
                credential_resolved: false,
                live_model_switchable: true,
                metrics: crate::tui::SessionMetrics::default(),
                startup_notices: Vec::new(),
                skills: Vec::new(),
                approval_mode: siralos_core::tool::ApprovalMode::Manual,
            }
        }
        fn cancel(&mut self) {
            self.cancelled = true;
            if !self.stays_responding_after_cancel {
                self.responding = false;
            }
        }
        fn enable_progress_ticks(&mut self) {}
    }

    fn stubborn(flood: bool) -> StubbornSession {
        StubbornSession {
            responding: false,
            flood,
            cancelled: false,
            stays_responding_after_cancel: false,
            settled: false,
            terminal_sentinel_delay: None,
            saw_terminal: false,
            events: std::collections::VecDeque::new(),
            poll_delay: Duration::ZERO,
        }
    }

    #[test]
    fn a_turn_that_never_settles_is_cancelled_at_its_bound() {
        // The wall-time bound: a silent session cannot hold the run open.
        let mut stalled = stubborn(false);
        let started = Instant::now();
        let turn =
            drive_turn(&mut stalled, "prompt", Duration::from_millis(20))
                .expect("the turn is driven");
        assert!(turn.cancelled, "the stall is a cancellation");
        assert!(stalled.cancelled, "the runner asked the session to cancel");
        let failure = turn.failure.expect("a failure is recorded");
        assert!(failure.contains("did not settle"), "{failure}");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the bound is the deadline, not a spin"
        );

        // The event bound: a flooding session cannot grow the record without
        // limit. The event that trips the bound is counted and dropped.
        let mut flooding = stubborn(true);
        let turn = drive_turn(&mut flooding, "prompt", DEFAULT_TURN_TIMEOUT)
            .expect("the turn is driven");
        assert!(flooding.cancelled);
        assert_eq!(turn.answer.len(), MAX_TURN_EVENTS);
        let failure = turn.failure.expect("a failure is recorded");
        assert!(failure.contains("exceeded 4096 events"), "{failure}");
    }

    #[test]
    fn a_terminal_event_survives_a_late_sentinel_without_a_false_timeout() {
        let mut terminal = stubborn(false);
        terminal.events.push_back(ToolLoopEvent::ResponseCompleted);
        terminal.terminal_sentinel_delay = Some(Duration::from_millis(20));
        let turn =
            drive_turn(&mut terminal, "prompt", Duration::from_millis(5))
                .expect("the accepted terminal is settled");
        assert!(turn.failure.is_none(), "{:?}", turn.failure);
        assert!(!turn.cancelled);
        assert!(terminal.settled);
    }

    #[test]
    fn a_late_text_delta_is_rejected_before_it_can_become_the_answer() {
        let mut late = stubborn(false);
        late.poll_delay = Duration::from_millis(15);
        late.events
            .push_back(ToolLoopEvent::TextDelta { text: "late".to_owned() });
        let turn = drive_turn(&mut late, "prompt", Duration::from_millis(1))
            .expect("the turn is driven");
        assert!(late.cancelled, "the late event is a timeout");
        assert!(turn.cancelled);
        assert!(turn.answer.is_empty(), "late bytes are not accepted");
        let failure = turn.failure.expect("the late event is reported");
        assert!(failure.contains("did not settle"), "{failure}");
    }

    #[test]
    fn a_stuck_cancelled_turn_reports_quiesce_failure_without_claiming_settlement()
     {
        let mut stuck = stubborn(false);
        stuck.stays_responding_after_cancel = true;
        let error = drive_turn(&mut stuck, "prompt", Duration::from_millis(1))
            .expect_err("the cleanup cannot claim quiescence");
        assert!(matches!(error, TurnRunError::Quiesce(_)), "{error}");
        assert!(stuck.cancelled, "the response was cancelled");
        assert!(!stuck.settled, "settlement is withheld after failed quiesce");
    }

    #[test]
    fn answer_deltas_are_capped_in_aggregate_and_report_truncation() {
        let mut overlong = stubborn(false);
        overlong.events.push_back(ToolLoopEvent::TextDelta {
            text: "é".repeat(MAX_ANSWER_BYTES / 2),
        });
        overlong.events.push_back(ToolLoopEvent::TextDelta {
            text: "é".repeat(MAX_ANSWER_BYTES / 2 + 1),
        });
        let turn = drive_turn(&mut overlong, "prompt", Duration::from_secs(1))
            .expect("the turn is driven");
        assert!(overlong.cancelled, "an overlong answer is cancelled");
        assert!(turn.answer_truncated);
        assert!(turn.answer.len() <= MAX_ANSWER_BYTES);
        assert!(turn.answer.ends_with(ANSWER_TRUNCATION_MARKER));
        assert!(turn.answer.is_char_boundary(turn.answer.len()));
        let failure = turn.failure.expect("truncation is an explicit error");
        assert!(failure.contains("aggregate cap"), "{failure}");
        assert!(failure.contains("truncated"), "{failure}");
    }

    #[test]
    fn observer_sees_accepted_events_and_can_stop_before_consumption() {
        let mut session = stubborn(false);
        session.events.push_back(ToolLoopEvent::ResponseStarted);
        session
            .events
            .push_back(ToolLoopEvent::TextDelta { text: "a".to_owned() });
        session.events.push_back(ToolLoopEvent::ResponseCompleted);
        let mut seen: Vec<ToolLoopEvent> = Vec::new();
        let turn = drive_turn_observed(
            &mut session,
            "prompt",
            Duration::from_secs(1),
            &mut |event| {
                seen.push(event.clone());
                true
            },
        )
        .expect("the turn is driven");
        assert_eq!(
            seen,
            vec![
                ToolLoopEvent::ResponseStarted,
                ToolLoopEvent::TextDelta { text: "a".to_owned() },
                ToolLoopEvent::ResponseCompleted,
            ]
        );
        assert_eq!(turn.answer, "a");
        assert!(session.settled);

        let mut stopping = stubborn(false);
        stopping.events.push_back(ToolLoopEvent::ResponseStarted);
        stopping
            .events
            .push_back(ToolLoopEvent::TextDelta { text: "a".to_owned() });
        stopping.events.push_back(ToolLoopEvent::ResponseCompleted);
        let mut stopped_seen: Vec<ToolLoopEvent> = Vec::new();
        let turn = drive_turn_observed(
            &mut stopping,
            "prompt",
            Duration::from_secs(1),
            &mut |event| {
                stopped_seen.push(event.clone());
                stopped_seen.len() < 2
            },
        )
        .expect("the stopped turn quiesces");
        assert_eq!(stopped_seen.len(), 2);
        assert!(turn.cancelled, "the observer stop cancels the turn");
        assert!(turn.answer.is_empty(), "the rejected event was not consumed");
        assert!(stopping.cancelled);
        assert!(stopping.settled);
    }
}
