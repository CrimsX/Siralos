//! Guided line-by-line provider setup.
//!
//! The TUI owns the input loop and displays the returned prompts. This module
//! owns only the field sequence and validation; it never touches disk or the
//! provider session.

use siralos_core::composition::{
    MAX_PROFILE_CREDENTIAL_KEY_BYTES, MAX_PROFILE_MODEL_DISPLAY_NAME_BYTES,
    Protocol, is_model_id, is_printable, is_provider_id,
    is_valid_http_endpoint,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Provider,
    Endpoint,
    Credential,
    Protocol,
    Model,
    ModelDisplayName,
}

/// The validated route collected by a completed guided setup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ProviderRouteDraft {
    /// Provider id.
    pub provider: String,
    /// Model id.
    pub model: String,
    /// Credential reference or literal key.
    pub credential: Option<String>,
    /// Optional endpoint base URL.
    pub endpoint: Option<String>,
    /// Canonical protocol name.
    pub protocol: Option<String>,
    /// Optional model display name.
    pub model_display_name: Option<String>,
}

/// One advance through the guided setup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SetupOutcome {
    /// The answer was accepted; show this next prompt.
    Continue(String),
    /// The answer was refused; show this error and prompt again.
    Invalid(String),
    /// Every field is collected.
    Complete(ProviderRouteDraft),
}

/// In-progress guided provider setup.
#[derive(Debug, Clone)]
pub(super) struct ProviderSetup {
    step: Step,
    provider: String,
    endpoint: Option<String>,
    credential: Option<String>,
    protocol: Option<String>,
    model: String,
    model_display_name: Option<String>,
}

impl ProviderSetup {
    /// Start at the provider name.
    #[must_use]
    pub(super) fn new() -> Self {
        Self {
            step: Step::Provider,
            provider: String::new(),
            endpoint: None,
            credential: None,
            protocol: None,
            model: String::new(),
            model_display_name: None,
        }
    }

    /// The prompt for the current field.
    #[must_use]
    pub(super) fn prompt(&self) -> String {
        let line = match self.step {
            Step::Provider => {
                "Provider setup: provider name (lowercase letters, digits, hyphen or underscore)"
            }
            Step::Endpoint => {
                "Endpoint base URL (https:// or http://; blank for the provider default)"
            }
            Step::Credential => {
                "Credential (key:VALUE or env:NAME; blank for none)"
            }
            Step::Protocol => {
                "API protocol (openai-completions or anthropic-messages; blank for openai-completions)"
            }
            Step::Model => "Model id",
            Step::ModelDisplayName => {
                "Model display name (optional; blank to skip)"
            }
        };
        format!("{line}:\n")
    }

    fn invalid(&self, message: impl Into<String>) -> SetupOutcome {
        SetupOutcome::Invalid(format!("{}\n{}", message.into(), self.prompt()))
    }

    /// Apply one submitted line and return the next prompt or completion.
    pub(super) fn advance(&mut self, line: &str) -> SetupOutcome {
        let answer = line.trim();
        match self.step {
            Step::Provider => {
                if !is_provider_id(answer) {
                    return self.invalid(
                        "provider name must be lowercase letters, digits, hyphens, or underscores",
                    );
                }
                self.provider = answer.to_owned();
                self.step = Step::Endpoint;
            }
            Step::Endpoint => {
                if answer.is_empty() {
                    self.endpoint = None;
                } else if !is_valid_http_endpoint(answer) {
                    return self.invalid(
                        "endpoint must be a valid http:// or https:// URL",
                    );
                } else {
                    self.endpoint = Some(answer.to_owned());
                }
                self.step = Step::Credential;
            }
            Step::Credential => {
                if answer.is_empty() {
                    self.credential = None;
                } else if answer.len() > MAX_PROFILE_CREDENTIAL_KEY_BYTES
                    || !is_printable(answer)
                    || answer.contains(char::is_whitespace)
                {
                    return self.invalid("credential must be one printable value without spaces");
                } else {
                    self.credential = Some(answer.to_owned());
                }
                self.step = Step::Protocol;
            }
            Step::Protocol => {
                self.protocol = if answer.is_empty() {
                    Some(Protocol::OpenAiCompletions.as_str().to_owned())
                } else if let Some(protocol) = Protocol::parse(answer) {
                    Some(protocol.as_str().to_owned())
                } else {
                    return self.invalid(
                        "protocol must be openai-completions or anthropic-messages",
                    );
                };
                self.step = Step::Model;
            }
            Step::Model => {
                if !is_model_id(answer) {
                    return self.invalid(
                        "model id must be one printable identifier (letters, digits, . _ - / : @)",
                    );
                }
                self.model = answer.to_owned();
                self.step = Step::ModelDisplayName;
            }
            Step::ModelDisplayName => {
                if answer.is_empty() {
                    self.model_display_name = None;
                } else if !is_printable(answer)
                    || answer.len() > MAX_PROFILE_MODEL_DISPLAY_NAME_BYTES
                {
                    return self.invalid(
                        "model display name must be printable and bounded",
                    );
                } else {
                    self.model_display_name = Some(answer.to_owned());
                }
                return SetupOutcome::Complete(ProviderRouteDraft {
                    provider: self.provider.clone(),
                    model: self.model.clone(),
                    credential: self.credential.clone(),
                    endpoint: self.endpoint.clone(),
                    protocol: self.protocol.clone(),
                    model_display_name: self.model_display_name.clone(),
                });
            }
        }
        SetupOutcome::Continue(self.prompt())
    }
}

#[cfg(test)]
mod tests {
    use super::{ProviderSetup, SetupOutcome};

    fn answer(setup: &mut ProviderSetup, value: &str) -> SetupOutcome {
        setup.advance(value)
    }

    #[test]
    fn guided_setup_collects_a_complete_route_with_defaults() {
        let mut setup = ProviderSetup::new();
        assert!(setup.prompt().contains("provider name"));
        for (value, expected) in [
            ("example-vendor", "Endpoint base URL"),
            ("https://api.example.com/v1", "Credential"),
            ("env:EXAMPLE_API_KEY", "API protocol"),
            ("", "Model id"),
            ("example/model-a", "Model display name"),
        ] {
            match answer(&mut setup, value) {
                SetupOutcome::Continue(prompt) => {
                    assert!(prompt.contains(expected), "{prompt}");
                }
                other => panic!("expected next prompt, got {other:?}"),
            }
        }
        let SetupOutcome::Complete(draft) = answer(&mut setup, "") else {
            panic!("setup must complete");
        };
        assert_eq!(draft.provider, "example-vendor");
        assert_eq!(draft.model, "example/model-a");
        assert_eq!(
            draft.endpoint.as_deref(),
            Some("https://api.example.com/v1")
        );
        assert_eq!(draft.credential.as_deref(), Some("env:EXAMPLE_API_KEY"));
        assert_eq!(draft.protocol.as_deref(), Some("openai-completions"));
        assert!(draft.model_display_name.is_none());
    }

    #[test]
    fn guided_setup_reprompts_after_invalid_answers() {
        let mut setup = ProviderSetup::new();
        assert!(matches!(
            answer(&mut setup, "Bad Name"),
            SetupOutcome::Invalid(message) if message.contains("provider name")
        ));
        assert!(matches!(
            answer(&mut setup, "example-vendor"),
            SetupOutcome::Continue(_)
        ));
        assert!(matches!(
            answer(&mut setup, "not-a-url"),
            SetupOutcome::Invalid(message) if message.contains("endpoint")
        ));
        assert!(matches!(answer(&mut setup, ""), SetupOutcome::Continue(_)));
        assert!(matches!(answer(&mut setup, ""), SetupOutcome::Continue(_)));
        assert!(matches!(
            answer(&mut setup, "gopher"),
            SetupOutcome::Invalid(message) if message.contains("protocol")
        ));
        assert!(matches!(
            answer(&mut setup, "anthropic-messages"),
            SetupOutcome::Continue(_)
        ));
        assert!(matches!(
            answer(&mut setup, ""),
            SetupOutcome::Invalid(message) if message.contains("model id")
        ));
    }
}
