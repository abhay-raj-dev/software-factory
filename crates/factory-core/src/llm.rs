//! Language-model port.
//!
//! The orchestrator asks a provider for prose. It does not know whether the
//! provider is a stub, a local model, or a hosted API. The scaffold ships
//! [`StubLlm`], which returns a deterministic placeholder so the plan path
//! can be tested with no network and no credentials.

use serde::{Deserialize, Serialize};

/// What the caller wants the model to write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompletionPurpose {
    /// A short implementation-plan summary for one issue.
    Plan,
}

/// One completion request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionRequest {
    /// Which product path is asking.
    pub purpose: CompletionPurpose,
    /// Full prompt. Callers own the template.
    pub prompt: String,
}

/// Model output the orchestrator stores.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completion {
    /// Provider model id.
    pub model: String,
    /// Completion text.
    pub text: String,
}

/// What a provider can honestly claim about its endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderCapabilities {
    /// The endpoint enforces a JSON schema itself.
    pub native_strict_schema: bool,
    /// The endpoint accepts tool calls.
    pub tools: bool,
    /// The endpoint can stream tokens.
    pub streaming: bool,
}

impl ProviderCapabilities {
    /// Nothing is claimed.
    ///
    /// This is the answer for the stub, and for an OpenAI-compatible endpoint
    /// whose model has not been probed.
    #[must_use]
    pub const fn none() -> Self {
        Self {
            native_strict_schema: false,
            tools: false,
            streaming: false,
        }
    }
}

/// The provider failed before producing text.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct LlmError {
    /// Human-readable cause. Safe to log. Do not put credentials here.
    pub message: String,
}

impl LlmError {
    /// Build an error from a message.
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

/// Something that can complete a prompt.
///
/// The returned future is [`Send`] so an HTTP worker can await it.
pub trait LlmProvider: Send + Sync {
    /// Complete `request`.
    ///
    /// # Errors
    ///
    /// Returns [`LlmError`] when the provider cannot produce text.
    fn complete(
        &self,
        request: &CompletionRequest,
    ) -> impl std::future::Future<Output = Result<Completion, LlmError>> + Send;

    /// Capabilities this provider will claim.
    ///
    /// The default is [`ProviderCapabilities::none`]. A hosted provider overrides it.
    #[must_use]
    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities::none()
    }
}

/// Model id recorded on plans from [`StubLlm`].
pub const STUB_MODEL: &str = "stub-planner-v0";

/// Deterministic planner used until a real provider is configured.
///
/// The summary quotes the first line of the prompt, which the orchestrator
/// sets to the issue identity, and names this stub model.
#[derive(Debug, Clone)]
pub struct StubLlm {
    model: String,
}

impl StubLlm {
    /// Stub that reports [`STUB_MODEL`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            model: STUB_MODEL.to_owned(),
        }
    }
}

impl Default for StubLlm {
    fn default() -> Self {
        Self::new()
    }
}

impl LlmProvider for StubLlm {
    async fn complete(&self, request: &CompletionRequest) -> Result<Completion, LlmError> {
        let headline = request
            .prompt
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("Plan the issue.");
        let text = match request.purpose {
            CompletionPurpose::Plan => format!(
                "{headline}\n\nThis is a placeholder produced by `{model}` because no language-model provider is configured yet.",
                model = self.model
            ),
        };
        Ok(Completion {
            model: self.model.clone(),
            text,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stub_quotes_the_prompt_headline_and_names_its_model() {
        let llm = StubLlm::new();
        let completion = llm
            .complete(&CompletionRequest {
                purpose: CompletionPurpose::Plan,
                prompt: "Plan GitHub issue #7 in acme/widget: Fix the build\n\nBody.".to_owned(),
            })
            .await
            .expect("stub completes");
        assert_eq!(completion.model, STUB_MODEL);
        assert!(
            completion
                .text
                .contains("Plan GitHub issue #7 in acme/widget: Fix the build")
        );
        assert!(completion.text.contains(STUB_MODEL));
        assert!(completion.text.contains("placeholder"));
        assert_eq!(llm.capabilities(), ProviderCapabilities::none());
    }
}
