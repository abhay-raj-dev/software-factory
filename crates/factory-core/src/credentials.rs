//! Per-installation language-model credentials and the provider registry.
//!
//! v1 is self-hosted and single-tenant. Keys live in environment variables
//! and are resolved for one call, then dropped. A run records which variable
//! matched. It never records the key. The HTTP client that sends the key to a
//! vendor is a later change; [`BuiltProvider::complete`] refuses to call out.

use std::fmt;
use std::sync::Arc;

use secrecy::SecretString;
use serde::{Deserialize, Serialize};

use crate::llm::{Completion, CompletionRequest, LlmError, LlmProvider, ProviderCapabilities};
use crate::workflow::Stage;

/// Environment variable that holds the shared demo key.
pub const DEMO_ENV_VAR: &str = "FACTORY_DEMO_LLM_KEY";

/// Which vendor API a provider speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ProviderKind {
    /// OpenAI's API.
    #[serde(rename = "openai")]
    OpenAi,
    /// Anthropic's Messages API.
    #[serde(rename = "anthropic")]
    Anthropic,
    /// An OpenAI-compatible endpoint (LiteLLM, OpenRouter, Ollama, vLLM).
    #[serde(rename = "openai_compat")]
    OpenAiCompat,
}

impl ProviderKind {
    /// Wire and column value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::Anthropic => "anthropic",
            Self::OpenAiCompat => "openai_compat",
        }
    }

    /// Parse [`Self::as_str`]. Matching ignores ASCII case. Unknown values return `None`.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "openai" => Some(Self::OpenAi),
            "anthropic" => Some(Self::Anthropic),
            "openai_compat" => Some(Self::OpenAiCompat),
            _ => None,
        }
    }

    /// `FACTORY_LLM_KEY__<OWNER>__<SEGMENT>`.
    #[must_use]
    pub const fn env_segment(self) -> &'static str {
        match self {
            Self::OpenAi => "OPENAI",
            Self::Anthropic => "ANTHROPIC",
            Self::OpenAiCompat => "OPENAI_COMPAT",
        }
    }

    /// Honest capabilities for this kind.
    ///
    /// OpenAI and Anthropic document native structured output, tools, and
    /// streaming. An OpenAI-compatible gateway does not promise any of those;
    /// support depends on the model and the endpoint, so this claims nothing.
    #[must_use]
    pub const fn capabilities(self) -> ProviderCapabilities {
        match self {
            Self::OpenAi | Self::Anthropic => ProviderCapabilities {
                native_strict_schema: true,
                tools: true,
                streaming: true,
            },
            Self::OpenAiCompat => ProviderCapabilities::none(),
        }
    }
}

impl fmt::Display for ProviderKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Which variable supplied the key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialSource {
    /// `FACTORY_LLM_KEY__<OWNER>__<PROVIDER>`.
    Installation,
    /// `FACTORY_LLM_KEY__DEFAULT__<PROVIDER>`.
    Default,
    /// [`DEMO_ENV_VAR`], and only while demo mode is on.
    Demo,
}

impl CredentialSource {
    /// Wire and column value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Installation => "installation",
            Self::Default => "default",
            Self::Demo => "demo",
        }
    }

    /// Parse [`Self::as_str`]. Unknown values return `None`.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "installation" => Some(Self::Installation),
            "default" => Some(Self::Default),
            "demo" => Some(Self::Demo),
            _ => None,
        }
    }

    /// A demo key may plan. It may not implement, test, review, or finish.
    ///
    /// Intake, triage, rejection, and failure do not use the key to change
    /// the repository, so those stages are allowed.
    #[must_use]
    pub const fn allows(self, stage: Stage) -> bool {
        match self {
            Self::Installation | Self::Default => true,
            Self::Demo => matches!(
                stage,
                Stage::Intake | Stage::Triage | Stage::Plan | Stage::Rejected | Stage::Failed
            ),
        }
    }
}

impl fmt::Display for CredentialSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Where a [`ProviderConfig`] says its key comes from. This is not the key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CredentialRef {
    /// Resolve `owner` through [`EnvCredentialResolver`].
    Env {
        /// Installation owner, before environment-variable normalization.
        owner: String,
    },
}

/// Plain provider settings. Safe to serialize. Must not contain a key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderConfig {
    /// Vendor API.
    pub kind: ProviderKind,
    /// Model id recorded on the run.
    pub model: String,
    /// Override for OpenAI, or the required base URL for `openai_compat`.
    ///
    /// Not a secret by contract. Do not log it: operators sometimes paste a
    /// key into a query string.
    pub base_url: Option<String>,
    /// Which credential to resolve. The key itself is not here.
    pub credential_ref: CredentialRef,
}

/// Process-wide provider choice. The key is not part of this value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LlmSettings {
    /// Vendor API.
    pub kind: ProviderKind,
    /// Model id.
    pub model: String,
    /// See [`ProviderConfig::base_url`].
    pub base_url: Option<String>,
    /// When true, [`DEMO_ENV_VAR`] is the last resort and only for planning.
    pub demo_mode: bool,
}

impl LlmSettings {
    /// Reject an empty model, and `openai_compat` without a base URL.
    ///
    /// # Errors
    ///
    /// Returns [`CredentialError::EmptyModel`] or [`CredentialError::CompatNeedsBaseUrl`].
    pub fn validate(&self) -> Result<(), CredentialError> {
        if self.model.trim().is_empty() {
            return Err(CredentialError::EmptyModel);
        }
        if self.kind == ProviderKind::OpenAiCompat
            && self
                .base_url
                .as_ref()
                .is_none_or(|url| url.trim().is_empty())
        {
            return Err(CredentialError::CompatNeedsBaseUrl);
        }
        Ok(())
    }
}

/// Who the key is for, and whether the demo key may be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialScope {
    /// Installation owner, as it appears in `owner/name`.
    pub owner: String,
    /// Provider the key is for.
    pub provider: ProviderKind,
    /// When false, [`DEMO_ENV_VAR`] is ignored even if it is set.
    pub demo_mode: bool,
}

/// A key and the variable it came from.
///
/// `secret` redacts itself in [`Debug`] and does not implement [`Serialize`].
/// Drop it when the call is over. Do not put it on a run, in a log, or in an error.
#[derive(Debug)]
pub struct ResolvedCredential {
    /// The key.
    pub secret: SecretString,
    /// Which lookup matched.
    pub source: CredentialSource,
    /// Environment variable that held [`Self::secret`].
    pub env_var: String,
}

/// What a run records after a successful resolve. The key is already dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialUse {
    /// Provider that was configured.
    pub kind: ProviderKind,
    /// Model id from the process settings.
    pub model: String,
    /// Which variable matched.
    pub source: CredentialSource,
}

/// Failure while resolving a key or building a provider.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CredentialError {
    /// No installation, default, or (when enabled) demo variable held a key.
    #[error("{comment}")]
    Missing {
        /// Variable the operator should set.
        env_var: String,
        /// One-line comment for the issue. Names `env_var` and not a key.
        comment: String,
    },
    /// The owner cannot be turned into an environment-variable segment.
    #[error("{comment}")]
    InvalidOwner {
        /// One-line comment for the issue.
        comment: String,
    },
    /// The matched key was the demo key, and `stage` is past planning.
    #[error("a demo key cannot be used for the {stage} stage")]
    DemoRefused {
        /// Stage that was refused.
        stage: Stage,
    },
    /// The process settings have no model id.
    #[error("model is empty")]
    EmptyModel,
    /// `openai_compat` was selected without a base URL.
    #[error("openai_compat requires a base_url")]
    CompatNeedsBaseUrl,
}

impl CredentialError {
    /// Comment text for a missing key or an owner that cannot be mapped.
    ///
    /// Other failures return `None`.
    #[must_use]
    pub fn comment(&self) -> Option<&str> {
        match self {
            Self::Missing { comment, .. } | Self::InvalidOwner { comment } => Some(comment),
            Self::DemoRefused { .. } | Self::EmptyModel | Self::CompatNeedsBaseUrl => None,
        }
    }
}

/// Reads one environment variable. A missing name and a blank value are both absent.
pub trait EnvLookup: Send + Sync {
    /// Return the raw value, or `None` when the name is unset.
    fn get(&self, name: &str) -> Option<String>;
}

impl<F> EnvLookup for F
where
    F: Fn(&str) -> Option<String> + Send + Sync,
{
    fn get(&self, name: &str) -> Option<String> {
        self(name)
    }
}

/// [`std::env::var`]. Blank and whitespace-only values are treated as unset.
#[derive(Debug, Default, Clone, Copy)]
pub struct ProcessEnv;

impl EnvLookup for ProcessEnv {
    fn get(&self, name: &str) -> Option<String> {
        std::env::var(name)
            .ok()
            .filter(|value| !value.trim().is_empty())
    }
}

/// Resolves a key for one call. Implementations must not cache it.
pub trait CredentialResolver: Send + Sync {
    /// Resolve `scope`.
    ///
    /// # Errors
    ///
    /// Returns [`CredentialError`] when no key is available or the owner cannot be named.
    fn resolve(&self, scope: &CredentialScope) -> Result<ResolvedCredential, CredentialError>;
}

/// Environment-variable resolver.
///
/// Order, for the normalized owner and provider:
///
/// 1. `FACTORY_LLM_KEY__<OWNER>__<PROVIDER>`
/// 2. `FACTORY_LLM_KEY__DEFAULT__<PROVIDER>`
/// 3. [`DEMO_ENV_VAR`], only when [`CredentialScope::demo_mode`] is set
///
/// The owner segment is ASCII-uppercased, and every character that is not an
/// ASCII letter or digit becomes `_`. An owner that normalizes to nothing is
/// rejected. Values are read on each call and are not retained here.
#[derive(Debug, Clone)]
pub struct EnvCredentialResolver<L> {
    lookup: L,
}

impl EnvCredentialResolver<ProcessEnv> {
    /// Resolver that reads the process environment on every call.
    #[must_use]
    pub const fn from_process() -> Self {
        Self { lookup: ProcessEnv }
    }
}

impl<L> EnvCredentialResolver<L> {
    /// Resolver that asks `lookup` for each variable.
    #[must_use]
    pub const fn new(lookup: L) -> Self {
        Self { lookup }
    }
}

impl<L> CredentialResolver for EnvCredentialResolver<L>
where
    L: EnvLookup,
{
    fn resolve(&self, scope: &CredentialScope) -> Result<ResolvedCredential, CredentialError> {
        let owner_var = installation_env_var(&scope.owner, scope.provider)?;
        if let Some(secret) = self.lookup_secret(&owner_var) {
            return Ok(ResolvedCredential {
                secret,
                source: CredentialSource::Installation,
                env_var: owner_var,
            });
        }
        let default_var = default_env_var(scope.provider);
        if let Some(secret) = self.lookup_secret(&default_var) {
            return Ok(ResolvedCredential {
                secret,
                source: CredentialSource::Default,
                env_var: default_var,
            });
        }
        if scope.demo_mode
            && let Some(secret) = self.lookup_secret(DEMO_ENV_VAR)
        {
            return Ok(ResolvedCredential {
                secret,
                source: CredentialSource::Demo,
                env_var: DEMO_ENV_VAR.to_owned(),
            });
        }
        let comment = missing_key_comment(&owner_var);
        Err(CredentialError::Missing {
            env_var: owner_var,
            comment,
        })
    }
}

impl<L> EnvCredentialResolver<L>
where
    L: EnvLookup,
{
    fn lookup_secret(&self, name: &str) -> Option<SecretString> {
        let value = self.lookup.get(name)?;
        let value = value.trim();
        if value.is_empty() {
            return None;
        }
        Some(SecretString::from(value))
    }
}

/// `owner` from `owner/name`.
#[must_use]
pub fn installation_owner(repository: &str) -> Option<&str> {
    let (owner, name) = repository.split_once('/')?;
    if owner.is_empty()
        || name.is_empty()
        || name.contains('/')
        || owner.chars().any(char::is_whitespace)
        || name.chars().any(char::is_whitespace)
    {
        return None;
    }
    Some(owner)
}

/// Installation variable for `owner` and `provider`.
///
/// # Errors
///
/// Returns [`CredentialError::InvalidOwner`] when the owner normalizes to an empty segment.
pub fn installation_env_var(
    owner: &str,
    provider: ProviderKind,
) -> Result<String, CredentialError> {
    let owner = normalize_owner(owner).ok_or_else(|| CredentialError::InvalidOwner {
        comment: invalid_owner_comment(),
    })?;
    Ok(format!(
        "FACTORY_LLM_KEY__{owner}__{}",
        provider.env_segment()
    ))
}

/// Shared fallback variable for `provider`.
#[must_use]
pub fn default_env_var(provider: ProviderKind) -> String {
    format!("FACTORY_LLM_KEY__DEFAULT__{}", provider.env_segment())
}

fn normalize_owner(owner: &str) -> Option<String> {
    let mut out = String::new();
    for ch in owner.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_uppercase());
        } else {
            out.push('_');
        }
    }
    if out.is_empty() || out.chars().all(|ch| ch == '_') {
        None
    } else {
        Some(out)
    }
}

fn missing_key_comment(env_var: &str) -> String {
    format!(
        "Set {env_var} to this installation's language-model API key, then redeliver the webhook."
    )
}

fn invalid_owner_comment() -> String {
    "Installation owner cannot be mapped to an environment variable. Use ASCII letters and digits, then set FACTORY_LLM_KEY__<OWNER>__<PROVIDER>.".to_owned()
}

/// Builds a [`BuiltProvider`] from plain config and a resolver.
#[derive(Debug, Default, Clone, Copy)]
pub struct ProviderRegistry;

impl ProviderRegistry {
    /// Empty registry. Kinds are data on [`ProviderConfig`], not registrations.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Resolve a key and return a provider that reports [`ProviderKind::capabilities`].
    ///
    /// The key is held only on the returned provider. A demo key is refused
    /// when `stage` is past planning, and the key is dropped with the error.
    ///
    /// # Errors
    ///
    /// Returns [`CredentialError`] when the config is incomplete, the key is
    /// missing, the owner cannot be named, or a demo key is used past planning.
    pub fn build(
        &self,
        config: &ProviderConfig,
        resolver: &dyn CredentialResolver,
        stage: Stage,
        demo_mode: bool,
    ) -> Result<BuiltProvider, CredentialError> {
        let settings = LlmSettings {
            kind: config.kind,
            model: config.model.clone(),
            base_url: config.base_url.clone(),
            demo_mode,
        };
        settings.validate()?;
        let CredentialRef::Env { owner } = &config.credential_ref;
        let resolved = resolver.resolve(&CredentialScope {
            owner: owner.clone(),
            provider: config.kind,
            demo_mode,
        })?;
        if !resolved.source.allows(stage) {
            drop(resolved);
            return Err(CredentialError::DemoRefused { stage });
        }
        Ok(BuiltProvider {
            kind: config.kind,
            model: config.model.clone(),
            base_url: config.base_url.clone(),
            source: resolved.source,
            capabilities: config.kind.capabilities(),
            secret: resolved.secret,
        })
    }
}

/// Provider handle produced by [`ProviderRegistry::build`].
///
/// The key is redacted in [`Debug`] and this type does not implement [`Serialize`].
/// [`LlmProvider::complete`] does not call the network and does not read the key.
pub struct BuiltProvider {
    kind: ProviderKind,
    model: String,
    base_url: Option<String>,
    source: CredentialSource,
    capabilities: ProviderCapabilities,
    secret: SecretString,
}

impl BuiltProvider {
    /// Vendor API.
    #[must_use]
    pub const fn kind(&self) -> ProviderKind {
        self.kind
    }

    /// Model id from the config.
    #[must_use]
    pub fn model(&self) -> &str {
        &self.model
    }

    /// Base URL from the config, when one was set.
    #[must_use]
    pub fn base_url(&self) -> Option<&str> {
        self.base_url.as_deref()
    }

    /// Which variable supplied the key.
    #[must_use]
    pub const fn source(&self) -> CredentialSource {
        self.source
    }

    /// Honest capabilities for [`Self::kind`].
    #[must_use]
    pub const fn capabilities(&self) -> ProviderCapabilities {
        self.capabilities
    }
}

impl fmt::Debug for BuiltProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BuiltProvider")
            .field("kind", &self.kind)
            .field("model", &self.model)
            .field("base_url_set", &self.base_url.is_some())
            .field("source", &self.source)
            .field("secret", &self.secret)
            .field("capabilities", &self.capabilities)
            .finish()
    }
}

impl LlmProvider for BuiltProvider {
    fn capabilities(&self) -> ProviderCapabilities {
        self.capabilities
    }

    async fn complete(&self, _request: &CompletionRequest) -> Result<Completion, LlmError> {
        // The key stays on `self.secret` for the HTTP client. This method does
        // not read it, so a log of the error cannot include it.
        Err(LlmError::new(
            "language-model HTTP client is not implemented yet",
        ))
    }
}

/// Resolves a key for each run, then drops it before the model is called.
#[derive(Clone)]
pub struct CredentialGate {
    settings: LlmSettings,
    resolver: Arc<dyn CredentialResolver>,
}

impl CredentialGate {
    /// Gate that validates `settings` once.
    ///
    /// # Errors
    ///
    /// Returns [`CredentialError::EmptyModel`] or [`CredentialError::CompatNeedsBaseUrl`].
    pub fn new(
        settings: LlmSettings,
        resolver: Arc<dyn CredentialResolver>,
    ) -> Result<Self, CredentialError> {
        settings.validate()?;
        Ok(Self { settings, resolver })
    }

    /// Gate that reads the process environment on every resolve.
    ///
    /// `settings` must already be valid. Startup checks that before calling this.
    #[must_use]
    pub fn from_process_env(settings: LlmSettings) -> Self {
        Self {
            settings,
            resolver: Arc::new(EnvCredentialResolver::from_process()),
        }
    }

    /// Configured provider.
    #[must_use]
    pub const fn kind(&self) -> ProviderKind {
        self.settings.kind
    }

    /// Configured model id.
    #[must_use]
    pub fn model(&self) -> &str {
        &self.settings.model
    }

    /// Resolve a key for `repository` (`owner/name`) and `stage`, then drop the key.
    ///
    /// # Errors
    ///
    /// Returns the resolver or registry error. The key is not inside the error.
    pub fn record(&self, repository: &str, stage: Stage) -> Result<CredentialUse, CredentialError> {
        let owner =
            installation_owner(repository).ok_or_else(|| CredentialError::InvalidOwner {
                comment: invalid_owner_comment(),
            })?;
        let config = ProviderConfig {
            kind: self.settings.kind,
            model: self.settings.model.clone(),
            base_url: self.settings.base_url.clone(),
            credential_ref: CredentialRef::Env {
                owner: owner.to_owned(),
            },
        };
        let provider = ProviderRegistry::new().build(
            &config,
            self.resolver.as_ref(),
            stage,
            self.settings.demo_mode,
        )?;
        let used = CredentialUse {
            kind: provider.kind(),
            model: provider.model().to_owned(),
            source: provider.source(),
        };
        drop(provider);
        Ok(used)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use secrecy::ExposeSecret;
    use serde::Serialize;

    use crate::llm::CompletionPurpose;

    use super::*;

    static_assertions::assert_not_impl_any!(SecretString: Serialize);
    static_assertions::assert_not_impl_any!(ResolvedCredential: Serialize);
    static_assertions::assert_not_impl_any!(BuiltProvider: Serialize);
    static_assertions::assert_not_impl_any!(CredentialGate: Serialize);

    const SENTINEL: &str = "sk-sentinel-9f3c1a7b0e4d4c8a9b2f6e1d0c7a5b34";

    fn map_resolver(
        pairs: &[(&str, &str)],
    ) -> EnvCredentialResolver<impl Fn(&str) -> Option<String> + Send + Sync> {
        let owned: Vec<(String, String)> = pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
        EnvCredentialResolver::new(move |name: &str| {
            owned
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
        })
    }

    fn scope(owner: &str, kind: ProviderKind, demo_mode: bool) -> CredentialScope {
        CredentialScope {
            owner: owner.to_owned(),
            provider: kind,
            demo_mode,
        }
    }

    fn config(kind: ProviderKind, owner: &str, base_url: Option<&str>) -> ProviderConfig {
        ProviderConfig {
            kind,
            model: "gpt-test".to_owned(),
            base_url: base_url.map(str::to_owned),
            credential_ref: CredentialRef::Env {
                owner: owner.to_owned(),
            },
        }
    }

    #[test]
    fn provider_kind_and_source_round_trip() {
        for kind in [
            ProviderKind::OpenAi,
            ProviderKind::Anthropic,
            ProviderKind::OpenAiCompat,
        ] {
            assert_eq!(ProviderKind::parse(kind.as_str()), Some(kind));
            let json = serde_json::to_string(&kind).expect("json");
            assert_eq!(json, format!("\"{}\"", kind.as_str()));
        }
        assert_eq!(ProviderKind::parse(" OpenAI "), Some(ProviderKind::OpenAi));
        assert_eq!(ProviderKind::parse("nope"), None);
        for source in [
            CredentialSource::Installation,
            CredentialSource::Default,
            CredentialSource::Demo,
        ] {
            assert_eq!(CredentialSource::parse(source.as_str()), Some(source));
        }
        assert_eq!(CredentialSource::parse("user"), None);
    }

    #[test]
    fn capabilities_are_honest_about_compatible_endpoints() {
        let openai = ProviderKind::OpenAi.capabilities();
        assert!(openai.native_strict_schema && openai.tools && openai.streaming);
        let anthropic = ProviderKind::Anthropic.capabilities();
        assert!(anthropic.native_strict_schema && anthropic.tools && anthropic.streaming);
        assert_eq!(
            ProviderKind::OpenAiCompat.capabilities(),
            ProviderCapabilities::none()
        );
    }

    #[test]
    fn resolver_order_is_installation_then_default_then_demo() {
        const OWNER_VAR: &str = "FACTORY_LLM_KEY__ACME__OPENAI";
        const DEFAULT_VAR: &str = "FACTORY_LLM_KEY__DEFAULT__OPENAI";

        struct Case<'a> {
            name: &'a str,
            env: &'a [(&'a str, &'a str)],
            demo_mode: bool,
            owner: &'a str,
            kind: ProviderKind,
            expect_source: Option<CredentialSource>,
            expect_value: Option<&'a str>,
            expect_var: &'a str,
        }

        fn assert_case(case: &Case<'_>) {
            let resolved =
                map_resolver(case.env).resolve(&scope(case.owner, case.kind, case.demo_mode));
            match case.expect_source {
                Some(source) => {
                    let resolved =
                        resolved.unwrap_or_else(|error| panic!("{}: {error}", case.name));
                    assert_eq!(resolved.source, source, "{}", case.name);
                    assert_eq!(resolved.env_var, case.expect_var, "{}", case.name);
                    assert_eq!(
                        resolved.secret.expose_secret(),
                        case.expect_value.expect("value"),
                        "{}",
                        case.name
                    );
                }
                None => {
                    let error = resolved.expect_err(case.name);
                    let CredentialError::Missing { env_var, comment } = error else {
                        panic!("{}: {error}", case.name);
                    };
                    assert_eq!(env_var, case.expect_var, "{}", case.name);
                    assert_eq!(comment, missing_key_comment(&env_var), "{}", case.name);
                    assert!(!comment.contains('\n'), "{}", case.name);
                    assert!(!comment.contains("demo-key"), "{}", case.name);
                }
            }
        }

        let cases = [
            Case {
                name: "installation wins over default and demo",
                env: &[
                    (OWNER_VAR, "owner-key"),
                    (DEFAULT_VAR, "default-key"),
                    (DEMO_ENV_VAR, "demo-key"),
                ],
                demo_mode: true,
                owner: "acme",
                kind: ProviderKind::OpenAi,
                expect_source: Some(CredentialSource::Installation),
                expect_value: Some("owner-key"),
                expect_var: OWNER_VAR,
            },
            Case {
                name: "default is used when the installation variable is unset",
                env: &[(DEFAULT_VAR, "default-key"), (DEMO_ENV_VAR, "demo-key")],
                demo_mode: true,
                owner: "acme",
                kind: ProviderKind::OpenAi,
                expect_source: Some(CredentialSource::Default),
                expect_value: Some("default-key"),
                expect_var: DEFAULT_VAR,
            },
            Case {
                name: "demo is last and only in demo mode",
                env: &[(DEMO_ENV_VAR, "demo-key")],
                demo_mode: true,
                owner: "acme",
                kind: ProviderKind::OpenAi,
                expect_source: Some(CredentialSource::Demo),
                expect_value: Some("demo-key"),
                expect_var: DEMO_ENV_VAR,
            },
            Case {
                name: "demo is ignored when demo mode is off",
                env: &[(DEMO_ENV_VAR, "demo-key")],
                demo_mode: false,
                owner: "acme",
                kind: ProviderKind::OpenAi,
                expect_source: None,
                expect_value: None,
                expect_var: OWNER_VAR,
            },
            Case {
                name: "a blank installation value falls through to the default",
                env: &[(OWNER_VAR, "  "), (DEFAULT_VAR, "default-key")],
                demo_mode: false,
                owner: "acme",
                kind: ProviderKind::OpenAi,
                expect_source: Some(CredentialSource::Default),
                expect_value: Some("default-key"),
                expect_var: DEFAULT_VAR,
            },
            Case {
                name: "whitespace-only values are all missing",
                env: &[(OWNER_VAR, ""), (DEFAULT_VAR, "\n"), (DEMO_ENV_VAR, " \t ")],
                demo_mode: true,
                owner: "acme",
                kind: ProviderKind::OpenAi,
                expect_source: None,
                expect_value: None,
                expect_var: OWNER_VAR,
            },
            Case {
                name: "a hyphenated owner is uppercased into the variable",
                env: &[("FACTORY_LLM_KEY__ACME_INC__OPENAI", "hyphen-key")],
                demo_mode: false,
                owner: "acme-inc",
                kind: ProviderKind::OpenAi,
                expect_source: Some(CredentialSource::Installation),
                expect_value: Some("hyphen-key"),
                expect_var: "FACTORY_LLM_KEY__ACME_INC__OPENAI",
            },
            Case {
                name: "anthropic uses its own segment",
                env: &[("FACTORY_LLM_KEY__ACME__ANTHROPIC", "anthropic-key")],
                demo_mode: false,
                owner: "Acme",
                kind: ProviderKind::Anthropic,
                expect_source: Some(CredentialSource::Installation),
                expect_value: Some("anthropic-key"),
                expect_var: "FACTORY_LLM_KEY__ACME__ANTHROPIC",
            },
            Case {
                name: "openai_compat uses its own segment",
                env: &[("FACTORY_LLM_KEY__ACME__OPENAI_COMPAT", "compat-key")],
                demo_mode: false,
                owner: "acme",
                kind: ProviderKind::OpenAiCompat,
                expect_source: Some(CredentialSource::Installation),
                expect_value: Some("compat-key"),
                expect_var: "FACTORY_LLM_KEY__ACME__OPENAI_COMPAT",
            },
        ];
        for case in &cases {
            assert_case(case);
        }
    }

    #[test]
    fn surrounding_whitespace_is_not_part_of_the_key() {
        let resolved = map_resolver(&[("FACTORY_LLM_KEY__ACME__OPENAI", "  sk-trim  ")])
            .resolve(&scope("acme", ProviderKind::OpenAi, false))
            .expect("resolve");
        assert_eq!(resolved.secret.expose_secret(), "sk-trim");
    }

    #[test]
    fn an_unmappable_owner_is_rejected_without_reading_a_key() {
        let error = map_resolver(&[(DEMO_ENV_VAR, SENTINEL)])
            .resolve(&scope("---", ProviderKind::OpenAi, true))
            .expect_err("owner");
        let rendered = format!("{error:?} {error}");
        assert!(!rendered.contains(SENTINEL));
        assert!(matches!(error, CredentialError::InvalidOwner { .. }));
        assert!(!error.to_string().contains('\n'));
    }

    #[test]
    fn the_resolver_does_not_cache() {
        let calls = AtomicUsize::new(0);
        let resolver = EnvCredentialResolver::new(|name: &str| {
            calls.fetch_add(1, Ordering::SeqCst);
            (name == "FACTORY_LLM_KEY__ACME__OPENAI").then(|| "once".to_owned())
        });
        let scope = scope("acme", ProviderKind::OpenAi, false);
        resolver.resolve(&scope).expect("first");
        resolver.resolve(&scope).expect("second");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_demo_key_is_refused_for_every_stage_after_plan() {
        let resolver = map_resolver(&[(DEMO_ENV_VAR, SENTINEL)]);
        let config = config(ProviderKind::OpenAi, "acme", None);
        let registry = ProviderRegistry::new();
        for stage in Stage::all() {
            let built = registry.build(&config, &resolver, stage, true);
            if CredentialSource::Demo.allows(stage) {
                let provider = built.unwrap_or_else(|error| panic!("{stage}: {error}"));
                assert_eq!(provider.source(), CredentialSource::Demo, "{stage}");
                assert_eq!(provider.secret.expose_secret(), SENTINEL);
                let rendered = format!("{provider:?}");
                assert!(rendered.contains("[REDACTED]"), "{stage}: {rendered}");
                assert!(!rendered.contains(SENTINEL), "{stage}");
            } else {
                let error = built.expect_err("demo key past plan");
                assert_eq!(error, CredentialError::DemoRefused { stage });
                let rendered = format!("{error:?} {error}");
                assert!(!rendered.contains(SENTINEL), "{stage}: {rendered}");
                assert!(matches!(
                    stage,
                    Stage::Implement | Stage::Test | Stage::Review | Stage::Done
                ));
            }
        }
    }

    #[test]
    fn an_installation_key_is_allowed_past_plan_even_in_demo_mode() {
        let resolver = map_resolver(&[
            ("FACTORY_LLM_KEY__ACME__OPENAI", "owner-key"),
            (DEMO_ENV_VAR, SENTINEL),
        ]);
        let provider = ProviderRegistry::new()
            .build(
                &config(ProviderKind::OpenAi, "acme", None),
                &resolver,
                Stage::Implement,
                true,
            )
            .expect("installation key");
        assert_eq!(provider.source(), CredentialSource::Installation);
        assert!(!format!("{provider:?}").contains(SENTINEL));
        assert_eq!(provider.secret.expose_secret(), "owner-key");
    }

    #[test]
    fn the_registry_reports_kind_capabilities_and_does_not_resolve_a_bad_config() {
        let calls = AtomicUsize::new(0);
        let resolver = EnvCredentialResolver::new(|_: &str| {
            calls.fetch_add(1, Ordering::SeqCst);
            Some(SENTINEL.to_owned())
        });
        let registry = ProviderRegistry::new();
        let missing_url = registry.build(
            &config(ProviderKind::OpenAiCompat, "acme", None),
            &resolver,
            Stage::Plan,
            false,
        );
        assert!(matches!(
            missing_url,
            Err(CredentialError::CompatNeedsBaseUrl)
        ));
        let mut empty = config(ProviderKind::OpenAi, "acme", None);
        empty.model.clear();
        assert!(matches!(
            registry.build(&empty, &resolver, Stage::Plan, false),
            Err(CredentialError::EmptyModel)
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        let provider = registry
            .build(
                &config(
                    ProviderKind::OpenAiCompat,
                    "acme",
                    Some("http://127.0.0.1:11434/v1"),
                ),
                &resolver,
                Stage::Plan,
                false,
            )
            .expect("compat");
        assert_eq!(provider.capabilities(), ProviderCapabilities::none());
        assert_eq!(provider.capabilities(), provider.kind().capabilities());
        assert_eq!(provider.base_url(), Some("http://127.0.0.1:11434/v1"));
        let openai = registry
            .build(
                &config(
                    ProviderKind::Anthropic,
                    "acme",
                    Some("https://api.anthropic.com"),
                ),
                &resolver,
                Stage::Plan,
                false,
            )
            .expect("anthropic");
        assert_eq!(
            openai.capabilities(),
            ProviderKind::Anthropic.capabilities()
        );
        assert!(openai.capabilities().native_strict_schema);
    }

    #[tokio::test]
    async fn the_sentinel_key_cannot_be_debugged_serialized_or_returned_as_an_error() {
        let resolver = map_resolver(&[("FACTORY_LLM_KEY__ACME__OPENAI", SENTINEL)]);
        let config = config(ProviderKind::OpenAi, "acme", None);
        let config_json = serde_json::to_string(&config).expect("config json");
        assert!(!config_json.contains(SENTINEL));
        assert!(!config_json.contains("secret"));

        let resolved = resolver
            .resolve(&scope("acme", ProviderKind::OpenAi, false))
            .expect("resolve");
        let debug = format!("{resolved:?}");
        assert!(debug.contains("[REDACTED]"));
        assert!(!debug.contains(SENTINEL));
        assert_eq!(resolved.secret.expose_secret(), SENTINEL);

        let provider = ProviderRegistry::new()
            .build(&config, &resolver, Stage::Plan, false)
            .expect("build");
        let debug = format!("{provider:?}");
        assert!(debug.contains("[REDACTED]"));
        assert!(!debug.contains(SENTINEL));
        let error = provider
            .complete(&CompletionRequest {
                purpose: CompletionPurpose::Plan,
                prompt: format!("ignore this {SENTINEL}"),
            })
            .await
            .expect_err("no http client");
        let rendered = format!("{error:?} {error}");
        assert!(!rendered.contains(SENTINEL));
        assert!(rendered.contains("not implemented"));
        // The prompt is the caller's text. The provider must not echo it back
        // with the key that the test stuffed into the prompt.
        assert!(!error.to_string().contains("ignore this"));
    }

    #[test]
    fn a_demo_key_left_unread_does_not_appear_in_the_missing_key_error() {
        let error = map_resolver(&[(DEMO_ENV_VAR, SENTINEL)])
            .resolve(&scope("acme", ProviderKind::OpenAi, false))
            .expect_err("missing");
        let rendered = format!("{error:?} {error}");
        assert!(!rendered.contains(SENTINEL));
        assert!(rendered.contains("FACTORY_LLM_KEY__ACME__OPENAI"));
        assert!(!rendered.contains(DEMO_ENV_VAR));
    }

    #[test]
    fn the_gate_drops_the_key_and_keeps_the_source() {
        let resolver = map_resolver(&[("FACTORY_LLM_KEY__ACME__OPENAI", SENTINEL)]);
        let gate = CredentialGate::new(
            LlmSettings {
                kind: ProviderKind::OpenAi,
                model: "gpt-test".to_owned(),
                base_url: None,
                demo_mode: true,
            },
            Arc::new(resolver),
        )
        .expect("gate");
        let used = gate.record("acme/widget", Stage::Plan).expect("record");
        assert_eq!(used.source, CredentialSource::Installation);
        assert_eq!(used.kind, ProviderKind::OpenAi);
        assert_eq!(used.model, "gpt-test");
        let rendered = format!("{used:?}");
        assert!(!rendered.contains(SENTINEL));
        let missing = CredentialGate::new(
            LlmSettings {
                kind: ProviderKind::OpenAi,
                model: "gpt-test".to_owned(),
                base_url: None,
                demo_mode: false,
            },
            Arc::new(map_resolver(&[])),
        )
        .expect("gate");
        let error = missing
            .record("acme/widget", Stage::Plan)
            .expect_err("missing");
        assert!(
            error
                .comment()
                .unwrap()
                .contains("FACTORY_LLM_KEY__ACME__OPENAI")
        );
        assert_eq!(installation_owner("acme/widget"), Some("acme"));
        assert_eq!(installation_owner("widget"), None);
    }
}
