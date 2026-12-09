//! HTTP API for the factory core.
//!
//! `GET /health` is unauthenticated. `POST /v1/runs` and `GET /v1/runs/{id}`
//! require a bearer token when `FACTORY_API_TOKEN` is set, and accept any
//! caller when it is empty so local development needs no secret.
//!
//! The binary chooses [`factory_core::MemoryStore`] or Postgres from the
//! environment. [`build_app`] always uses memory so the HTTP tests and the
//! smoke script can run without a database.

#![forbid(unsafe_code)]

mod error;
mod routes;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use axum::Router;
use factory_core::{
    CredentialGate, DisabledSandbox, FactoryConfig, IssueIntake, LlmProvider, MemoryStore,
    OpenedRun, Orchestrator, OrchestratorError, RepoSnapshot, RunStore, Sandbox, StubLlm,
    WorkflowRun,
};
use tower_http::limit::RequestBodyLimitLayer;
use tower_http::trace::TraceLayer;
use uuid::Uuid;

pub use routes::{ConfigError, ServerConfig, StoreMode};

/// Largest JSON body accepted by `POST /v1/runs`.
const MAX_BODY_BYTES: usize = 1024 * 1024;

/// What the HTTP handlers need from the orchestrator.
///
/// Erasing the store and the model keeps the router one type. The binary
/// builds either a memory orchestrator or a Postgres one and both fit here.
trait Serve: Send + Sync {
    fn open_issue<'a>(
        &'a self,
        issue: IssueIntake,
        repo: RepoSnapshot,
    ) -> Pin<Box<dyn Future<Output = Result<OpenedRun, OrchestratorError>> + Send + 'a>>;

    fn get<'a>(
        &'a self,
        id: Uuid,
    ) -> Pin<Box<dyn Future<Output = Result<Option<WorkflowRun>, OrchestratorError>> + Send + 'a>>;
}

impl<L, S, R> Serve for Orchestrator<L, S, R>
where
    L: LlmProvider + 'static,
    S: Sandbox + 'static,
    R: RunStore + 'static,
{
    fn open_issue<'a>(
        &'a self,
        issue: IssueIntake,
        repo: RepoSnapshot,
    ) -> Pin<Box<dyn Future<Output = Result<OpenedRun, OrchestratorError>> + Send + 'a>> {
        Box::pin(Orchestrator::open_issue_with_repo(self, issue, repo))
    }

    fn get<'a>(
        &'a self,
        id: Uuid,
    ) -> Pin<Box<dyn Future<Output = Result<Option<WorkflowRun>, OrchestratorError>> + Send + 'a>>
    {
        Box::pin(Orchestrator::get(self, id))
    }
}

#[derive(Clone)]
pub(crate) struct AppState {
    orchestrator: Arc<dyn Serve>,
    api_token: Option<Arc<str>>,
}

/// Build the router used by the HTTP tests and by `FACTORY_STORE=memory`.
///
/// `config.store` is ignored. The binary calls [`build_app_with_store`] when
/// the environment selects Postgres.
pub fn build_app(config: &ServerConfig) -> Router {
    assemble(
        config,
        StubLlm::new(),
        DisabledSandbox,
        MemoryStore::default(),
        gate_from(config),
    )
}

/// Build the router on `store`, using the stub model.
pub fn build_app_with_store<R>(config: &ServerConfig, store: R) -> Router
where
    R: RunStore + 'static,
{
    assemble(
        config,
        StubLlm::new(),
        DisabledSandbox,
        store,
        gate_from(config),
    )
}

/// Build the router from explicit engine parts, without a credential gate.
///
/// Tests use this to count model calls. The binary uses [`build_app`] or
/// [`build_app_with_store`].
pub fn build_app_with_parts<L, S, R>(config: &ServerConfig, llm: L, sandbox: S, store: R) -> Router
where
    L: LlmProvider + 'static,
    S: Sandbox + 'static,
    R: RunStore + 'static,
{
    assemble(config, llm, sandbox, store, None)
}

/// Build the router with an explicit credential gate and the stub planner.
///
/// The gate resolves a key and drops it before the stub writes the plan text.
/// The HTTP client that would send the key is not part of this crate.
pub fn build_app_with_credentials<L, S, R>(
    config: &ServerConfig,
    llm: L,
    sandbox: S,
    store: R,
    gate: CredentialGate,
) -> Router
where
    L: LlmProvider + 'static,
    S: Sandbox + 'static,
    R: RunStore + 'static,
{
    assemble(config, llm, sandbox, store, Some(gate))
}

fn gate_from(config: &ServerConfig) -> Option<CredentialGate> {
    config.llm.clone().map(CredentialGate::from_process_env)
}

fn assemble<L, S, R>(
    config: &ServerConfig,
    llm: L,
    sandbox: S,
    store: R,
    gate: Option<CredentialGate>,
) -> Router
where
    L: LlmProvider + 'static,
    S: Sandbox + 'static,
    R: RunStore + 'static,
{
    let factory = FactoryConfig::new(&config.trigger_label);
    let mut orchestrator = Orchestrator::with_store(llm, sandbox, factory, store);
    if let Some(gate) = gate {
        orchestrator = orchestrator.with_credential_gate(gate);
    }
    let orchestrator: Arc<dyn Serve> = Arc::new(orchestrator);
    let state = AppState {
        orchestrator,
        api_token: config
            .api_token
            .as_deref()
            .filter(|token| !token.is_empty())
            .map(Arc::<str>::from),
    };

    routes::router()
        .layer(RequestBodyLimitLayer::new(MAX_BODY_BYTES))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}
