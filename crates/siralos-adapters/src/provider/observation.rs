//! Display-only observation of live provider rounds (usage and wall time).

use std::cell::{Cell, RefCell};
use std::time::Instant;

use siralos_core::provider::{
    ProviderEvent, ProviderUsageObservation, parse_provider_usage_observation,
};

use crate::provider::completion::completion_events_from_body;
use crate::provider::redaction::redact_body_with_secret;

/// Per-provider display-only cells filled by each terminal provider outcome.
#[derive(Default)]
pub(crate) struct ObservationHooks {
    /// Display-only usage observation from the last terminal outcome.
    pub usage_observation: RefCell<Option<ProviderUsageObservation>>,
    /// Wall-clock start of the provider round currently in flight.
    pub round_started: Cell<Option<Instant>>,
    /// Display-only wall time of the last successful round, milliseconds.
    pub round_millis: Cell<Option<u64>>,
}

impl ObservationHooks {
    /// Take the last usage observation, clearing it so one call is attributed
    /// once.
    #[must_use]
    pub(crate) fn take_usage_observation(
        &self,
    ) -> Option<ProviderUsageObservation> {
        self.usage_observation.borrow_mut().take()
    }

    /// Start the display-only round timer, called immediately before a
    /// provider issues its HTTP request.
    pub(crate) fn begin_round(&self) {
        self.round_started.set(Some(Instant::now()));
    }

    /// Start the round timer only when the caller has not already marked the
    /// start of a multi-attempt round. Direct callers still get a timer.
    pub(crate) fn begin_round_if_idle(&self) {
        if self.round_started.get().is_none() {
            self.begin_round();
        }
    }

    /// Take the last round's wall time, clearing it so one round is
    /// attributed once.
    #[must_use]
    pub(crate) fn take_round_millis(&self) -> Option<u64> {
        self.round_millis.take()
    }
}

impl std::fmt::Debug for ObservationHooks {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        formatter.write_str("ObservationHooks")
    }
}

/// Clear the previous round's display-only facts on a failed or empty outcome.
pub(crate) fn observe_evidence_outcome(hooks: &ObservationHooks) {
    *hooks.usage_observation.borrow_mut() = None;
    hooks.round_started.set(None);
    hooks.round_millis.set(None);
}

/// Record display-only usage and round time from a completed response body.
pub(crate) fn observe_outcome(
    hooks: &ObservationHooks,
    status: Option<u16>,
    body_text: &str,
) {
    let successful = status.is_some_and(|status| (200..300).contains(&status))
        && !body_text.is_empty()
        && !completion_events_from_body(body_text)
            .iter()
            .any(|event| matches!(event, ProviderEvent::Failed(_)));
    let round_millis = hooks.round_started.take().map(|started| {
        u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
    });
    *hooks.usage_observation.borrow_mut() = if successful {
        parse_provider_usage_observation(body_text)
    } else {
        None
    };
    hooks.round_millis.set(if successful { round_millis } else { None });
}

/// Observe a completed response body after exact-credential redaction.
pub(crate) fn observe_outcome_with_secret(
    hooks: &ObservationHooks,
    status: Option<u16>,
    body_text: &str,
    secret: Option<&str>,
) {
    let safe_body = redact_body_with_secret(body_text, secret);
    observe_outcome(hooks, status, &safe_body);
}
