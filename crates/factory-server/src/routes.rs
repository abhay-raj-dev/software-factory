//! Route handlers.
//!
//! Validation lives here so the core can stay free of HTTP limits. The
//! orchestrator still decides accept versus reject.

use axum::extract::{FromRequest, FromRequestParts, Path, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use factory_core::{
    ConfigFault, CredentialSource, FactoryConfig, FailureReason, IssueIntake, LlmSettings, Plan,
    ProviderKind, RejectionReason, RepoConfig, RepoSnapshot, RunMode, Stage, Transition,
    WorkflowRun,
};
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
use uuid::Uuid;

use crate::AppState;
use crate::error::ApiError;

/// Where the binary stores runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreMode {
    /// Process memory. A restart drops every run.
    Memory,
    /// Postgres at [`ServerConfig::database_url`].
    Postgres,
}

/// Why [`ServerConfig::from_env`] refused to start.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfigError {
    /// Neither `DATABASE_URL` nor `FACTORY_STORE=memory` was set.
    #[error("set DATABASE_URL, or set FACTORY_STORE=memory to keep runs in memory")]
    DatabaseRequired,
    /// `FACTORY_STORE=postgres` without `DATABASE_URL`.
    #[error("DATABASE_URL is required when FACTORY_STORE=postgres")]
    DatabaseUrlRequired,
    /// `FACTORY_STORE` was not `memory` or `postgres`.
    #[error("FACTORY_STORE must be memory or postgres")]
    UnknownStore,
    /// `FACTORY_LLM_PROVIDER` was not a known kind.
    #[error("FACTORY_LLM_PROVIDER must be openai, anthropic, or openai_compat")]
    UnknownLlmProvider,
    /// A provider was selected without `FACTORY_LLM_MODEL`.
    #[error("FACTORY_LLM_MODEL is required when FACTORY_LLM_PROVIDER is set")]
    LlmModelRequired,
    /// `openai_compat` was selected without `FACTORY_LLM_BASE_URL`.
    #[error("FACTORY_LLM_BASE_URL is required when FACTORY_LLM_PROVIDER=openai_compat")]
    LlmBaseUrlRequired,
}

/// Configuration shared by the binary and [`crate::build_app`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerConfig {
    /// Socket address, for example `127.0.0.1:8080`. The router ignores this.
    pub bind: String,
    /// Label that selects an issue. Blank becomes `factory`.
    pub trigger_label: String,
    /// Bearer token for `/v1/*`. `None` or empty leaves those routes open.
    pub api_token: Option<String>,
    /// Chosen by `FACTORY_STORE` and `DATABASE_URL`. [`crate::build_app`] ignores it.
    pub store: StoreMode,
    /// Postgres URL when [`Self::store`] is [`StoreMode::Postgres`].
    pub database_url: Option<String>,
    /// Apply sqlx migrations during startup. Ignored for the memory store.
    pub migrate_on_start: bool,
    /// When set, planning resolves a key before calling the model.
    ///
    /// The key is not in this value. Unset keeps the stub planner.
    pub llm: Option<LlmSettings>,
}

impl ServerConfig {
    /// Read the factory environment.
    ///
    /// Missing bind defaults to `127.0.0.1:8080`. An empty token means the
    /// API is open, which is the local-development default. The process
    /// refuses to start without `DATABASE_URL` unless `FACTORY_STORE=memory`.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] when the store configuration is incomplete.
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    fn from_lookup(mut lookup: impl FnMut(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let bind = lookup("FACTORY_BIND").unwrap_or_default();
        let bind = bind.trim();
        let bind = if bind.is_empty() {
            "127.0.0.1:8080".to_owned()
        } else {
            bind.to_owned()
        };
        let trigger_label =
            FactoryConfig::new(lookup("FACTORY_TRIGGER_LABEL").unwrap_or_default()).trigger_label;
        let api_token = lookup("FACTORY_API_TOKEN").filter(|token| !token.is_empty());
        let database_url = lookup("DATABASE_URL")
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        let migrate_on_start = matches!(
            lookup("FACTORY_MIGRATE_ON_START")
                .as_deref()
                .map(str::trim)
                .map(str::to_ascii_lowercase)
                .as_deref(),
            Some("1" | "true" | "yes")
        );
        let mode = lookup("FACTORY_STORE").unwrap_or_default();
        let mode = mode.trim().to_ascii_lowercase();
        let store = match mode.as_str() {
            "memory" => StoreMode::Memory,
            "postgres" if database_url.is_none() => return Err(ConfigError::DatabaseUrlRequired),
            "postgres" => StoreMode::Postgres,
            "" if database_url.is_none() => return Err(ConfigError::DatabaseRequired),
            "" => StoreMode::Postgres,
            _ => return Err(ConfigError::UnknownStore),
        };
        let llm = llm_settings(&mut lookup)?;
        Ok(Self {
            bind,
            trigger_label,
            api_token,
            store,
            database_url,
            migrate_on_start,
            llm,
        })
    }
}

fn llm_settings(
    lookup: &mut impl FnMut(&str) -> Option<String>,
) -> Result<Option<LlmSettings>, ConfigError> {
    let raw = lookup("FACTORY_LLM_PROVIDER").unwrap_or_default();
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    let kind = ProviderKind::parse(raw).ok_or(ConfigError::UnknownLlmProvider)?;
    let model = lookup("FACTORY_LLM_MODEL").unwrap_or_default();
    let model = model.trim().to_owned();
    if model.is_empty() {
        return Err(ConfigError::LlmModelRequired);
    }
    let base_url = lookup("FACTORY_LLM_BASE_URL")
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    if kind == ProviderKind::OpenAiCompat && base_url.is_none() {
        return Err(ConfigError::LlmBaseUrlRequired);
    }
    let demo_mode = matches!(
        lookup("FACTORY_DEMO_MODE")
            .as_deref()
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("1" | "true" | "yes")
    );
    Ok(Some(LlmSettings {
        kind,
        model,
        base_url,
        demo_mode,
    }))
}

const MAX_REPOSITORY_LEN: usize = 200;
const MAX_TITLE_LEN: usize = 300;
const MAX_BODY_LEN: usize = 100_000;
const MAX_URL_LEN: usize = 2_000;
const MAX_LABEL_LEN: usize = 100;
const MAX_LABELS: usize = 50;
const MAX_DELIVERY_ID_LEN: usize = 200;

#[derive(Debug, Deserialize)]
pub struct CreateRunRequest {
    pub repository: String,
    #[serde(default)]
    pub delivery_id: Option<String>,
    pub issue: IssueRequest,
    /// Default-branch files. Absent means the caller did not read a repo,
    /// which the core treats as plan-only.
    #[serde(default)]
    pub repo: Option<RepoFilesRequest>,
}

#[derive(Debug, Deserialize)]
pub struct RepoFilesRequest {
    pub default_branch: String,
    #[serde(default)]
    pub factory_yml: Option<String>,
    #[serde(default)]
    pub factory_read_error: Option<String>,
    #[serde(default)]
    pub agents_md: Option<String>,
    #[serde(default)]
    pub markers: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct IssueRequest {
    pub number: u64,
    pub title: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub html_url: String,
}

#[derive(Debug, Serialize)]
pub struct RunResponse {
    pub id: Uuid,
    pub stage: Stage,
    pub repository: String,
    pub issue_number: u64,
    pub delivery_id: Option<String>,
    pub plan: Option<Plan>,
    pub rejection_reason: Option<RejectionReason>,
    pub provider_kind: Option<ProviderKind>,
    pub model: Option<String>,
    pub credential_source: Option<CredentialSource>,
    pub failure_reason: Option<FailureReason>,
    pub failure_comment: Option<String>,
    pub transitions: Vec<Transition>,
    pub created_at: DateTime<Utc>,
    /// `plan_only` when `.github/factory.yml` is missing or invalid.
    pub mode: RunMode,
    /// Default branch the files were read from.
    pub default_branch: Option<String>,
    /// Resolved config. Null in plan-only mode.
    pub repo_config: Option<RepoConfig>,
    /// Truncated `AGENTS.md` from the default branch.
    pub agents_md: Option<String>,
    /// Comment for a missing or invalid config. Null when the file is valid.
    pub intake_comment: Option<String>,
    /// Set when the file was rejected. `key` is the offending key.
    pub config_error: Option<ConfigFault>,
}

impl From<WorkflowRun> for RunResponse {
    fn from(run: WorkflowRun) -> Self {
        Self {
            id: run.id,
            stage: run.stage,
            repository: run.issue.repository,
            issue_number: run.issue.number,
            delivery_id: run.issue.delivery_id,
            plan: run.plan,
            rejection_reason: run.rejection_reason,
            provider_kind: run.provider_kind,
            model: run.model,
            credential_source: run.credential_source,
            failure_reason: run.failure_reason,
            failure_comment: run.failure_comment,
            transitions: run.history,
            created_at: run.created_at,
            mode: run.repo.mode,
            default_branch: run.repo.default_branch,
            repo_config: run.repo.config,
            agents_md: run.repo.agents_md,
            intake_comment: run.repo.intake_comment,
            config_error: run.repo.config_error,
        }
    }
}

#[derive(Debug, Serialize)]
struct HealthBody {
    status: &'static str,
    service: &'static str,
    version: &'static str,
}

struct ValidJson<T>(T);

impl<S, T> FromRequest<S> for ValidJson<T>
where
    T: serde::de::DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        match Json::<T>::from_request(req, state).await {
            Ok(Json(value)) => Ok(Self(value)),
            Err(rejection) => Err(ApiError::bad_request(rejection.to_string())),
        }
    }
}

struct RunId(Uuid);

impl<S> FromRequestParts<S> for RunId
where
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        match Path::<Uuid>::from_request_parts(parts, state).await {
            Ok(Path(id)) => Ok(Self(id)),
            Err(rejection) => Err(ApiError::bad_request(rejection.to_string())),
        }
    }
}

pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route("/health", get(health))
        .route("/v1/runs", post(create_run))
        .route("/v1/runs/{id}", get(get_run))
}

async fn health() -> Json<HealthBody> {
    Json(HealthBody {
        status: "ok",
        service: "factory-server",
        version: env!("CARGO_PKG_VERSION"),
    })
}

async fn create_run(
    State(state): State<AppState>,
    headers: HeaderMap,
    ValidJson(request): ValidJson<CreateRunRequest>,
) -> Response {
    if let Err(error) = authorize(&headers, state.api_token.as_deref()) {
        return error.into_response();
    }
    let (intake, repo) = match validate_intake(request) {
        Ok(parsed) => parsed,
        Err(error) => return error.into_response(),
    };
    match state.orchestrator.open_issue(intake, repo).await {
        Ok(opened) => {
            let status = if opened.created {
                StatusCode::CREATED
            } else {
                StatusCode::OK
            };
            let id = opened.run.id;
            let body = RunResponse::from(opened.run);
            (status, location_header(id), Json(body)).into_response()
        }
        Err(error) => {
            tracing::error!(error = %error, "failed to open run");
            ApiError::Internal.into_response()
        }
    }
}

async fn get_run(State(state): State<AppState>, headers: HeaderMap, RunId(id): RunId) -> Response {
    if let Err(error) = authorize(&headers, state.api_token.as_deref()) {
        return error.into_response();
    }
    match state.orchestrator.get(id).await {
        Ok(Some(run)) => (StatusCode::OK, Json(RunResponse::from(run))).into_response(),
        Ok(None) => ApiError::NotFound.into_response(),
        Err(error) => {
            tracing::error!(%error, %id, "failed to read run");
            ApiError::Internal.into_response()
        }
    }
}

fn location_header(id: Uuid) -> [(header::HeaderName, String); 1] {
    [(header::LOCATION, format!("/v1/runs/{id}"))]
}

fn authorize(headers: &HeaderMap, expected: Option<&str>) -> Result<(), ApiError> {
    let Some(expected) = expected else {
        return Ok(());
    };
    let presented = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .unwrap_or("");
    if bool::from(presented.as_bytes().ct_eq(expected.as_bytes())) {
        Ok(())
    } else {
        Err(ApiError::Unauthorized)
    }
}

fn validate_intake(request: CreateRunRequest) -> Result<(IssueIntake, RepoSnapshot), ApiError> {
    let repository = request.repository.trim();
    if repository.len() > MAX_REPOSITORY_LEN || !valid_repository(repository) {
        return Err(ApiError::bad_request(
            "repository must be owner/name with no spaces",
        ));
    }
    if request.issue.number == 0 {
        return Err(ApiError::bad_request(
            "issue number must be greater than zero",
        ));
    }
    let title = request.issue.title.trim();
    if title.is_empty() || title.len() > MAX_TITLE_LEN {
        return Err(ApiError::bad_request(
            "issue title must be 1 to 300 characters",
        ));
    }
    if request.issue.body.len() > MAX_BODY_LEN {
        return Err(ApiError::bad_request("issue body is too long"));
    }
    let html_url = request.issue.html_url.trim();
    if html_url.len() > MAX_URL_LEN {
        return Err(ApiError::bad_request("issue html_url is too long"));
    }
    if request.issue.labels.len() > MAX_LABELS {
        return Err(ApiError::bad_request("too many labels"));
    }
    let mut labels = Vec::with_capacity(request.issue.labels.len());
    for label in &request.issue.labels {
        let label = label.trim();
        if label.is_empty() || label.len() > MAX_LABEL_LEN {
            return Err(ApiError::bad_request(
                "each label must be 1 to 100 characters",
            ));
        }
        labels.push(label.to_owned());
    }
    let delivery_id = match request.delivery_id {
        Some(value) => {
            let value = value.trim();
            if value.is_empty() {
                None
            } else if value.len() > MAX_DELIVERY_ID_LEN || value.chars().any(char::is_control) {
                return Err(ApiError::bad_request(
                    "delivery_id must be at most 200 characters and contain no control characters",
                ));
            } else {
                Some(value.to_owned())
            }
        }
        None => None,
    };

    let repo = match request.repo {
        None => RepoSnapshot::default(),
        Some(repo) => validate_repo(repo)?,
    };

    Ok((
        IssueIntake {
            repository: repository.to_owned(),
            number: request.issue.number,
            title: title.to_owned(),
            body: request.issue.body,
            labels,
            html_url: html_url.to_owned(),
            delivery_id,
        },
        repo,
    ))
}

const MAX_BRANCH_LEN: usize = 255;
const MAX_FACTORY_YML_LEN: usize = 256 * 1024;
const MAX_AGENTS_MD_LEN: usize = 512 * 1024;
const MAX_READ_ERROR_LEN: usize = 500;
const MAX_MARKERS: usize = 500;
const MAX_MARKER_LEN: usize = 255;

fn validate_repo(repo: RepoFilesRequest) -> Result<RepoSnapshot, ApiError> {
    let default_branch = repo.default_branch.trim();
    if !valid_default_branch(default_branch) {
        return Err(ApiError::bad_request(
            "default_branch must be a branch name, not a refs/pull head",
        ));
    }
    if let Some(factory_yml) = &repo.factory_yml
        && factory_yml.len() > MAX_FACTORY_YML_LEN
    {
        return Err(ApiError::bad_request("factory_yml is too long"));
    }
    if let Some(agents_md) = &repo.agents_md
        && agents_md.len() > MAX_AGENTS_MD_LEN
    {
        return Err(ApiError::bad_request("agents_md is too long"));
    }
    let factory_read_error = match repo.factory_read_error {
        Some(value) => {
            let value = value.trim();
            if value.is_empty() {
                None
            } else if value.len() > MAX_READ_ERROR_LEN || value.chars().any(char::is_control) {
                return Err(ApiError::bad_request(
                    "factory_read_error must be at most 500 characters and contain no control characters",
                ));
            } else {
                Some(value.to_owned())
            }
        }
        None => None,
    };
    if repo.factory_yml.is_some() && factory_read_error.is_some() {
        return Err(ApiError::bad_request(
            "factory_yml and factory_read_error cannot both be set",
        ));
    }
    if repo.markers.len() > MAX_MARKERS {
        return Err(ApiError::bad_request("too many repo markers"));
    }
    let mut markers = Vec::with_capacity(repo.markers.len());
    for marker in &repo.markers {
        let marker = marker.trim();
        if marker.is_empty()
            || marker.len() > MAX_MARKER_LEN
            || marker.contains('/')
            || marker.contains('\\')
            || marker.contains("..")
            || marker.chars().any(char::is_control)
        {
            return Err(ApiError::bad_request(
                "each repo marker must be a root file name",
            ));
        }
        markers.push(marker.to_owned());
    }
    Ok(RepoSnapshot {
        default_branch: Some(default_branch.to_owned()),
        factory_yml: repo.factory_yml,
        factory_read_error,
        agents_md: repo.agents_md,
        markers,
    })
}

fn valid_default_branch(branch: &str) -> bool {
    (1..=MAX_BRANCH_LEN).contains(&branch.len())
        && !branch.starts_with('-')
        && !branch.starts_with("refs/")
        && !branch.contains("..")
        && !branch.contains("//")
        && !branch.ends_with('/')
        && !branch.ends_with('.')
        && branch.chars().all(|c| {
            !c.is_whitespace()
                && !c.is_control()
                && !matches!(c, '\\' | '@' | ':' | '~' | '^' | '*' | '?' | '[')
        })
}

fn valid_repository(repository: &str) -> bool {
    let mut parts = repository.split('/');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(owner), Some(name), None) => {
            !owner.is_empty()
                && !name.is_empty()
                && !owner.contains(char::is_whitespace)
                && !name.contains(char::is_whitespace)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup(pairs: &[(&str, &str)]) -> ServerConfig {
        ServerConfig::from_lookup(|key| {
            pairs
                .iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| (*value).to_owned())
        })
        .expect("config")
    }

    #[test]
    fn lookup_trims_the_label_and_ignores_an_empty_token() {
        let config = lookup(&[
            ("FACTORY_BIND", " 0.0.0.0:9090 "),
            ("FACTORY_TRIGGER_LABEL", "  beta "),
            ("FACTORY_API_TOKEN", ""),
            ("FACTORY_STORE", "memory"),
        ]);
        assert_eq!(config.bind, "0.0.0.0:9090");
        assert_eq!(config.trigger_label, "beta");
        assert_eq!(config.api_token, None);
        assert_eq!(config.store, StoreMode::Memory);
        assert!(!config.migrate_on_start);
    }

    #[test]
    fn memory_does_not_require_a_database_url() {
        let config = lookup(&[("FACTORY_STORE", " Memory ")]);
        assert_eq!(config.store, StoreMode::Memory);
        assert_eq!(config.database_url, None);
        assert_eq!(config.bind, "127.0.0.1:8080");
        assert_eq!(config.trigger_label, "factory");
    }

    #[test]
    fn a_database_url_selects_postgres_and_migration_is_opt_in() {
        let config = lookup(&[
            ("DATABASE_URL", " postgres://factory@localhost/factory "),
            ("FACTORY_MIGRATE_ON_START", " TRUE "),
            ("FACTORY_API_TOKEN", "top-secret"),
        ]);
        assert_eq!(config.store, StoreMode::Postgres);
        assert_eq!(
            config.database_url.as_deref(),
            Some("postgres://factory@localhost/factory")
        );
        assert!(config.migrate_on_start);
        assert_eq!(config.api_token.as_deref(), Some("top-secret"));
    }

    #[test]
    fn starting_without_a_store_is_refused() {
        let error = ServerConfig::from_lookup(|_| None).expect_err("refused");
        assert_eq!(error, ConfigError::DatabaseRequired);
        let error = ServerConfig::from_lookup(|key| match key {
            "FACTORY_STORE" => Some("postgres".to_owned()),
            _ => None,
        })
        .expect_err("refused");
        assert_eq!(error, ConfigError::DatabaseUrlRequired);
        let error = ServerConfig::from_lookup(|key| match key {
            "FACTORY_STORE" => Some("sqlite".to_owned()),
            _ => None,
        })
        .expect_err("refused");
        assert_eq!(error, ConfigError::UnknownStore);
    }

    #[test]
    fn llm_settings_require_a_model_and_a_compat_base_url() {
        let config = lookup(&[
            ("FACTORY_STORE", "memory"),
            ("FACTORY_LLM_PROVIDER", " OpenAI "),
            ("FACTORY_LLM_MODEL", " gpt-test "),
            ("FACTORY_DEMO_MODE", " YES "),
            (
                "FACTORY_LLM_KEY__ACME__OPENAI",
                "sk-sentinel-should-not-be-copied",
            ),
            ("FACTORY_DEMO_LLM_KEY", "sk-sentinel-should-not-be-copied"),
        ]);
        let llm = config.llm.as_ref().expect("provider");
        assert_eq!(llm.kind, ProviderKind::OpenAi);
        assert_eq!(llm.model, "gpt-test");
        assert!(llm.demo_mode);
        assert!(llm.base_url.is_none());
        assert!(!format!("{config:?}").contains("sk-sentinel"));

        let error = ServerConfig::from_lookup(|key| match key {
            "FACTORY_STORE" => Some("memory".to_owned()),
            "FACTORY_LLM_PROVIDER" => Some("openai".to_owned()),
            _ => None,
        })
        .expect_err("model");
        assert_eq!(error, ConfigError::LlmModelRequired);

        let error = ServerConfig::from_lookup(|key| match key {
            "FACTORY_STORE" => Some("memory".to_owned()),
            "FACTORY_LLM_PROVIDER" => Some("openai_compat".to_owned()),
            "FACTORY_LLM_MODEL" => Some("llama".to_owned()),
            _ => None,
        })
        .expect_err("base url");
        assert_eq!(error, ConfigError::LlmBaseUrlRequired);

        let error = ServerConfig::from_lookup(|key| match key {
            "FACTORY_STORE" => Some("memory".to_owned()),
            "FACTORY_LLM_PROVIDER" => Some("bedrock".to_owned()),
            _ => None,
        })
        .expect_err("kind");
        assert_eq!(error, ConfigError::UnknownLlmProvider);
    }

    #[test]
    fn shared_env_example_has_no_llm_keys() {
        let shared = include_str!("../../../.env.example");
        assert!(
            !mentions_llm_key(shared),
            ".env.example is loaded by the GitHub App and must not name an LLM key"
        );
        let server_only = include_str!("../../../.env.llm.example");
        assert!(
            mentions_llm_key(server_only),
            ".env.llm.example should show where the server-only keys go"
        );
    }

    fn mentions_llm_key(text: &str) -> bool {
        text.split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_')
            .any(|token| token.starts_with("FACTORY_") && token.contains("LLM_KEY"))
    }
}
