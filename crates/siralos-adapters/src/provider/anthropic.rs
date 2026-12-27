//! Anthropic provider wrapper over the shared Host-observed HTTP client.
//!
//! The named provider keeps its fixed base URL and Messages protocol while
//! transport, parsing, redaction, and observation behavior lives in
//! [`crate::provider::generic::GenericProvider`].

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use siralos_core::composition::Protocol;
use siralos_core::provider::{
    CancellationSignal, ModelProvider, ModelRequest, OwnedCancellationSignal,
    ProviderEvent, ProviderUsageObservation,
};

use crate::provider::credential::HostCredential;
use crate::provider::generic::GenericProvider;

const MESSAGES_BASE_URL: &str = "https://api.anthropic.com/v1";

/// Anthropic provider — Host-constructed, credential redacted, bounded
/// real-HTTP adapter.
pub struct AnthropicProvider {
    inner: GenericProvider,
}

impl std::fmt::Debug for AnthropicProvider {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        formatter
            .debug_struct("AnthropicProvider")
            .field("model", &"[CONFIGURED]")
            .field("credential", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

impl AnthropicProvider {
    /// Create a new `AnthropicProvider` over the shared HTTP client.
    pub fn new(credential: HostCredential, model: String) -> Self {
        let model = if siralos_core::composition::is_model_id(&model) {
            model
        } else {
            "invalid-model".to_owned()
        };
        Self {
            inner: GenericProvider::new(
                "anthropic".to_owned(),
                model,
                Some(MESSAGES_BASE_URL.to_owned()),
                Some(credential),
            )
            .with_protocol(Protocol::AnthropicMessages),
        }
    }

    /// Take the display-only usage observation from the last terminal call.
    #[must_use]
    pub fn take_usage_observation(&self) -> Option<ProviderUsageObservation> {
        self.inner.take_usage_observation()
    }

    /// Take the display-only wall time of the last round, in milliseconds.
    #[must_use]
    pub fn take_round_millis(&self) -> Option<u64> {
        self.inner.take_round_millis()
    }

    /// Replace the live model id in place for the next request.
    pub fn set_model(&self, model: String) {
        if siralos_core::composition::is_model_id(&model) {
            self.inner.set_model(model);
        }
    }

    /// The model id the next request will send.
    #[must_use]
    pub fn live_model(&self) -> String {
        self.inner.live_model()
    }

    /// Fetch models from the fixed Anthropic route using its auth scheme.
    pub fn fetch_models(&self) -> Result<Vec<String>, String> {
        self.inner.fetch_models()
    }

    /// Fetch models while allowing a caller-owned interrupt to release the
    /// blocking probe.
    pub fn fetch_models_cancellable(
        &self,
        cancelled: Arc<AtomicBool>,
    ) -> Result<Vec<String>, String> {
        self.inner.fetch_models_cancellable(cancelled)
    }
}

impl ModelProvider for AnthropicProvider {
    type Stream<'a>
        = Box<dyn Iterator<Item = ProviderEvent> + 'a>
    where
        Self: 'a;

    fn id(&self) -> &str {
        self.inner.id()
    }

    fn stream<'a>(
        &'a self,
        request: &'a ModelRequest,
        cancellation: CancellationSignal<'a>,
    ) -> Self::Stream<'a> {
        self.inner.stream(request, cancellation)
    }

    fn open_stream<'a>(
        &'a self,
        request: ModelRequest,
    ) -> Box<dyn Iterator<Item = ProviderEvent> + 'a> {
        self.inner.open_stream(request)
    }

    fn open_stream_with_cancel_flag<'a>(
        &'a self,
        request: ModelRequest,
        cancel_flag: Option<OwnedCancellationSignal>,
    ) -> Box<dyn Iterator<Item = ProviderEvent> + 'a> {
        self.inner.open_stream_with_cancel_flag(request, cancel_flag)
    }
}

impl std::fmt::Display for AnthropicProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AnthropicProvider([REDACTED])")
    }
}
