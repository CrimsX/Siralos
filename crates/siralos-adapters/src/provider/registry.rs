//! Bounded provider-string to
//! [`ModelProvider`] construction.
//!
//! The deterministic fake is the only provider without a credential. Every
//! HTTP provider is one shared client over the OpenAI-compatible or Anthropic
//! Messages protocol. Named routes keep their fixed endpoint and auth route;
//! an arbitrary provider id may configure its endpoint, protocol, and
//! credential live.

use crate::provider::credential::HostCredential;
use siralos_core::composition::Protocol;
use siralos_core::provider::{
    ModelProvider, ProviderEvent, ProviderUsageObservation,
};

const OPENAI_BASE_ENDPOINT: &str = "https://api.openai.com/v1";
const ANTHROPIC_BASE_ENDPOINT: &str = "https://api.anthropic.com/v1";

/// A Host-constructed provider: the deterministic fake or one shared HTTP
/// client with its route mode.
pub enum HostProvider {
    /// Deterministic fake provider (no credential, echo).
    Fake(crate::provider::deterministic_fake::DeterministicFakeProvider),
    /// Shared OpenAI-compatible/Anthropic Messages client. `fixed_route`
    /// names the fixed-endpoint Named routes, whose endpoint/protocol/
    /// credential cannot be changed live.
    Client {
        /// Shared HTTP client instance.
        provider: crate::provider::generic::GenericProvider,
        /// Whether endpoint/protocol/credential are fixed by a named route.
        fixed_route: bool,
    },
    /// Module-backed provider route loaded from a plugin module.
    Plugin(crate::plugin::PluginProvider),
}

impl HostProvider {
    /// Wrap one loaded module provider as a Host provider route.
    #[must_use]
    pub fn plugin(provider: crate::plugin::PluginProvider) -> Self {
        Self::Plugin(provider)
    }

    /// Construct from a provider id with an explicit API protocol.
    ///
    /// `deterministic-fake` is the model-less echo. `openai` and `anthropic`
    /// use fixed endpoints and protocols and require a credential. Any other
    /// bounded provider id is a generic client with the supplied protocol and
    /// optional endpoint/credential.
    pub fn from_provider_str_with_protocol(
        provider: &str,
        model: Option<String>,
        credential: Option<HostCredential>,
        endpoint: Option<String>,
        protocol: Protocol,
    ) -> Result<Self, String> {
        if !siralos_core::composition::is_provider_id(provider) {
            return Err("provider id is invalid".to_owned());
        }
        if let Some(model) = model.as_deref() {
            Self::validate_model_id(model)?;
        }
        if let Some(endpoint) = endpoint.as_deref() {
            if !siralos_core::composition::is_valid_http_endpoint(endpoint) {
                return Err(
                    "provider endpoint is not a valid HTTP(S) URL".to_owned()
                );
            }
        }
        if provider == "deterministic-fake" {
            return Ok(Self::Fake(
                crate::provider::deterministic_fake::DeterministicFakeProvider::new(),
            ));
        }
        let named = match provider {
            "openai" => Some((
                Protocol::OpenAiCompletions,
                OPENAI_BASE_ENDPOINT,
                "gpt-4o",
            )),
            "anthropic" => Some((
                Protocol::AnthropicMessages,
                ANTHROPIC_BASE_ENDPOINT,
                "claude-3-5-sonnet",
            )),
            _ => None,
        };
        if let Some((expected_protocol, base_endpoint, default_model)) = named
        {
            if endpoint.is_some() || protocol != expected_protocol {
                return Err(
                    "named providers do not accept endpoint or protocol overrides"
                        .to_owned(),
                );
            }
            let Some(credential) = credential else {
                return Err(format!(
                    "{provider} provider requires a credential"
                ));
            };
            let model = model.unwrap_or_else(|| default_model.to_owned());
            return Ok(Self::Client {
                provider: crate::provider::generic::GenericProvider::new(
                    provider.to_owned(),
                    model,
                    Some(base_endpoint.to_owned()),
                    Some(credential),
                )
                .with_protocol(expected_protocol),
                fixed_route: true,
            });
        }
        let model = model.unwrap_or_else(|| {
            crate::provider::generic::GENERIC_PLACEHOLDER_MODEL.to_owned()
        });
        Ok(Self::Client {
            provider: crate::provider::generic::GenericProvider::new(
                provider.to_owned(),
                model,
                endpoint,
                credential,
            )
            .with_protocol(protocol),
            fixed_route: false,
        })
    }

    /// Construct from a provider id with the default protocol selection.
    pub fn from_provider_str(
        provider: &str,
        model: Option<String>,
        credential: Option<HostCredential>,
        endpoint: Option<String>,
    ) -> Result<Self, String> {
        let protocol = if provider == "anthropic" {
            Protocol::AnthropicMessages
        } else {
            Protocol::default()
        };
        Self::from_provider_str_with_protocol(
            provider, model, credential, endpoint, protocol,
        )
    }

    fn validate_model_id(model: &str) -> Result<(), String> {
        if !siralos_core::composition::is_model_id(model) {
            return Err("provider model id is invalid".to_owned());
        }
        Ok(())
    }

    /// Whether this provider is a fixed named route (OpenAI/Anthropic) rather
    /// than the configurable generic client.
    #[must_use]
    pub fn is_fixed_route(&self) -> bool {
        matches!(self, Self::Client { fixed_route: true, .. })
    }

    /// Replace the live model id for the NEXT provider request.
    pub fn set_live_model(&self, model: &str) -> bool {
        if Self::validate_model_id(model).is_err() {
            return false;
        }
        match self {
            Self::Fake(_) => false,
            Self::Client { provider, .. } => {
                provider.set_model(model.to_owned());
                true
            }
            Self::Plugin(provider) => provider.set_model(model),
        }
    }

    /// The model id the NEXT provider request will use, or `None` for Fake.
    #[must_use]
    pub fn live_model(&self) -> Option<String> {
        match self {
            Self::Fake(_) => None,
            Self::Client { provider, .. } => Some(provider.live_model()),
            Self::Plugin(provider) => provider.current_model(),
        }
    }

    /// Whether this provider accepts a live model swap.
    #[must_use]
    pub fn supports_live_model(&self) -> bool {
        matches!(self, Self::Client { .. } | Self::Plugin(_))
    }

    /// Whether this provider accepts a live endpoint swap.
    #[must_use]
    pub fn supports_live_endpoint(&self) -> bool {
        matches!(self, Self::Client { fixed_route: false, .. })
    }

    /// Whether this provider accepts a live protocol swap.
    #[must_use]
    pub fn supports_live_protocol(&self) -> bool {
        matches!(self, Self::Client { fixed_route: false, .. })
    }

    /// Whether this provider accepts a live credential swap.
    #[must_use]
    pub fn supports_live_credential(&self) -> bool {
        matches!(self, Self::Client { fixed_route: false, .. })
    }

    /// Replace the live endpoint base for the NEXT provider request.
    pub fn set_live_endpoint(&self, endpoint: Option<String>) -> bool {
        match self {
            Self::Client { provider, fixed_route: false } => {
                provider.try_set_endpoint(endpoint).is_ok()
            }
            _ => false,
        }
    }

    /// The endpoint base the NEXT provider request will use, or `None`.
    #[must_use]
    pub fn live_endpoint(&self) -> Option<String> {
        self.effective_endpoint()
    }

    /// Effective endpoint used by the next request, including fixed routes.
    #[must_use]
    pub fn effective_endpoint(&self) -> Option<String> {
        match self {
            Self::Fake(_) => None,
            Self::Client { provider, .. } => provider.live_endpoint(),
            Self::Plugin(_) => None,
        }
    }

    /// Replace the live protocol for the NEXT provider request.
    pub fn set_live_protocol(&self, protocol: Protocol) -> bool {
        match self {
            Self::Client { provider, fixed_route: false } => {
                provider.set_protocol(protocol);
                true
            }
            _ => false,
        }
    }

    /// The configurable live protocol, or `None` for Fake and fixed routes.
    #[must_use]
    pub fn live_protocol(&self) -> Option<Protocol> {
        match self {
            Self::Client { provider, fixed_route: false } => {
                Some(provider.live_protocol())
            }
            _ => None,
        }
    }

    /// Effective protocol used by the next request, including fixed routes.
    #[must_use]
    pub fn effective_protocol(&self) -> Protocol {
        match self {
            Self::Fake(_) => Protocol::default(),
            Self::Client { provider, .. } => provider.live_protocol(),
            Self::Plugin(_) => Protocol::default(),
        }
    }

    /// Display label for the provider protocol row.
    #[must_use]
    pub fn protocol_label(&self) -> &'static str {
        match self {
            Self::Plugin(_) => "module",
            Self::Fake(_) | Self::Client { .. } => {
                self.effective_protocol().as_str()
            }
        }
    }

    /// Replace the live credential for the NEXT provider request.
    pub fn set_live_credential(
        &self,
        credential: Option<HostCredential>,
    ) -> bool {
        match self {
            Self::Client { provider, fixed_route: false } => {
                provider.set_credential(credential);
                true
            }
            _ => false,
        }
    }

    /// The configurable live credential, redacted by construction.
    #[must_use]
    pub fn live_credential(&self) -> Option<HostCredential> {
        match self {
            Self::Client { provider, fixed_route: false } => {
                provider.live_credential()
            }
            _ => None,
        }
    }

    /// Fetch models through the effective provider instance.
    pub fn fetch_models(&self) -> Result<Vec<String>, String> {
        match self {
            Self::Fake(_) => {
                Err("deterministic-fake has no remote model listing"
                    .to_owned())
            }
            Self::Client { provider, .. } => provider.fetch_models(),
            Self::Plugin(provider) => Ok(provider.models()),
        }
    }

    /// Fetch models while polling a caller-owned cancellation flag.
    pub fn fetch_models_cancellable(
        &self,
        cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<String>, String> {
        match self {
            Self::Fake(_) => {
                Err("deterministic-fake has no remote model listing"
                    .to_owned())
            }
            Self::Client { provider, .. } => {
                provider.fetch_models_cancellable(cancelled)
            }
            Self::Plugin(provider) => {
                if cancelled.load(std::sync::atomic::Ordering::Relaxed) {
                    Err("cancelled".to_owned())
                } else {
                    Ok(provider.models())
                }
            }
        }
    }

    /// Construct only for a model-list probe through the same effective
    /// provider mapping used for chat requests.
    pub fn fetch_models_for_provider(
        provider: Option<&str>,
        endpoint: Option<&str>,
        credential: Option<HostCredential>,
        protocol: Protocol,
    ) -> Result<Vec<String>, String> {
        let provider = provider.unwrap_or("generic");
        let provider = Self::from_provider_str_with_protocol(
            provider,
            None,
            credential,
            endpoint.map(str::to_owned),
            protocol,
        )?;
        provider.fetch_models()
    }

    /// Take the display-only usage observation from the inner provider.
    #[must_use]
    pub fn take_usage_observation(&self) -> Option<ProviderUsageObservation> {
        match self {
            Self::Fake(_) => None,
            Self::Client { provider, .. } => provider.take_usage_observation(),
            Self::Plugin(_) => None,
        }
    }

    /// Take the display-only wall time of the last provider round, ms.
    #[must_use]
    pub fn take_round_millis(&self) -> Option<u64> {
        match self {
            Self::Fake(_) => None,
            Self::Client { provider, .. } => provider.take_round_millis(),
            Self::Plugin(provider) => provider.take_round_millis(),
        }
    }
}

impl ModelProvider for HostProvider {
    type Stream<'a>
        = Box<dyn Iterator<Item = ProviderEvent> + 'a>
    where
        Self: 'a;

    fn id(&self) -> &str {
        match self {
            Self::Fake(provider) => provider.id(),
            Self::Client { provider, .. } => provider.id(),
            Self::Plugin(provider) => provider.id(),
        }
    }

    fn stream<'a>(
        &'a self,
        request: &'a siralos_core::provider::ModelRequest,
        cancellation: siralos_core::provider::CancellationSignal<'a>,
    ) -> Self::Stream<'a> {
        match self {
            Self::Fake(provider) => {
                Box::new(provider.stream(request, cancellation))
            }
            Self::Client { provider, .. } => {
                Box::new(provider.stream(request, cancellation))
            }
            Self::Plugin(provider) => {
                Box::new(provider.stream(request, cancellation))
            }
        }
    }

    fn open_stream<'a>(
        &'a self,
        request: siralos_core::provider::ModelRequest,
    ) -> Box<dyn Iterator<Item = ProviderEvent> + 'a> {
        match self {
            Self::Fake(provider) => provider.open_stream(request),
            Self::Client { provider, .. } => provider.open_stream(request),
            Self::Plugin(provider) => provider.open_stream(request),
        }
    }

    fn open_stream_with_cancel_flag<'a>(
        &'a self,
        request: siralos_core::provider::ModelRequest,
        cancel_flag: Option<siralos_core::provider::OwnedCancellationSignal>,
    ) -> Box<dyn Iterator<Item = ProviderEvent> + 'a> {
        match self {
            Self::Fake(provider) => {
                provider.open_stream_with_cancel_flag(request, cancel_flag)
            }
            Self::Client { provider, .. } => {
                provider.open_stream_with_cancel_flag(request, cancel_flag)
            }
            Self::Plugin(provider) => {
                provider.open_stream_with_cancel_flag(request, cancel_flag)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::HostProvider;
    use crate::provider::HostCredential;
    use siralos_core::composition::Protocol;

    #[test]
    fn live_model_switch_reaches_the_next_request() {
        let provider = HostProvider::from_provider_str_with_protocol(
            "example-vendor",
            Some("example/model-a".to_owned()),
            None,
            Some("https://api.example.com/v1".to_owned()),
            Protocol::OpenAiCompletions,
        )
        .expect("provider");
        assert_eq!(provider.live_model().as_deref(), Some("example/model-a"));
        provider.set_live_model("example/model-b");
        assert_eq!(provider.live_model().as_deref(), Some("example/model-b"));
        let fake = HostProvider::from_provider_str_with_protocol(
            "deterministic-fake",
            None,
            None,
            None,
            Protocol::OpenAiCompletions,
        )
        .expect("fake");
        assert_eq!(fake.live_model(), None);
        fake.set_live_model("example/model-b");
        assert_eq!(fake.live_model(), None);
    }

    #[test]
    fn live_endpoint_and_protocol_switches_reach_the_next_request() {
        let provider = HostProvider::from_provider_str_with_protocol(
            "example-vendor",
            Some("example/model-a".to_owned()),
            None,
            Some("https://api.example.com/v1".to_owned()),
            Protocol::OpenAiCompletions,
        )
        .expect("provider");
        assert!(!provider.is_fixed_route());
        assert_eq!(
            provider.live_endpoint().as_deref(),
            Some("https://api.example.com/v1")
        );
        assert_eq!(
            provider.live_protocol(),
            Some(Protocol::OpenAiCompletions)
        );
        assert!(provider.set_live_endpoint(Some(
            "https://other.example.com/v2".to_owned(),
        )));
        assert!(provider.set_live_protocol(Protocol::AnthropicMessages));
        assert_eq!(
            provider.live_endpoint().as_deref(),
            Some("https://other.example.com/v2")
        );
        assert_eq!(
            provider.live_protocol(),
            Some(Protocol::AnthropicMessages)
        );
        let url = crate::provider::generic::chat_url(
            &provider.live_endpoint().expect("endpoint is configured"),
            provider.live_protocol().expect("generic resolves a protocol"),
        );
        assert_eq!(url, "https://other.example.com/v2/messages");
        let fake = HostProvider::from_provider_str_with_protocol(
            "deterministic-fake",
            None,
            None,
            None,
            Protocol::OpenAiCompletions,
        )
        .expect("fake");
        assert_eq!(fake.live_endpoint(), None);
        assert_eq!(fake.live_protocol(), None);
        assert!(!fake.set_live_endpoint(Some(
            "https://other.example.com/v2".to_owned(),
        )));
        assert!(!fake.set_live_protocol(Protocol::AnthropicMessages));
        assert_eq!(fake.live_endpoint(), None);
        assert_eq!(fake.live_protocol(), None);
    }

    #[test]
    fn fake_provider_never_reports_usage() {
        let fake = HostProvider::from_provider_str_with_protocol(
            "deterministic-fake",
            None,
            None,
            None,
            Protocol::OpenAiCompletions,
        )
        .expect("fake");
        assert_eq!(fake.take_usage_observation(), None);
    }

    #[test]
    fn named_provider_routes_are_fixed_and_require_a_credential() {
        assert!(
            HostProvider::from_provider_str("openai", None, None, None)
                .is_err()
        );
        assert!(
            HostProvider::from_provider_str_with_protocol(
                "openai",
                None,
                None,
                Some("https://other.example.com/v1".to_owned()),
                Protocol::OpenAiCompletions,
            )
            .is_err()
        );
        assert!(
            HostProvider::from_provider_str_with_protocol(
                "openai",
                None,
                None,
                None,
                Protocol::AnthropicMessages,
            )
            .is_err()
        );
        let credential = HostCredential::from_credential_str("key:test-token")
            .expect("credential");
        let provider = HostProvider::from_provider_str_with_protocol(
            "openai",
            None,
            Some(credential),
            None,
            Protocol::OpenAiCompletions,
        )
        .expect("named provider");
        assert!(provider.is_fixed_route());
        assert!(!provider.set_live_endpoint(Some(
            "https://other.example.com/v2".to_owned()
        )));
        assert!(!provider.set_live_protocol(Protocol::AnthropicMessages));
        assert_eq!(
            provider.effective_endpoint().as_deref(),
            Some("https://api.openai.com/v1")
        );
        assert_eq!(provider.effective_protocol(), Protocol::OpenAiCompletions);
        assert_eq!(provider.live_protocol(), None);
    }
}
