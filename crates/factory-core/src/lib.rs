//! Software Factory orchestration core.
//!
//! This crate is the workflow engine. It models one SDLC run from intake
//! through triage, planning, implementation, test, and review, and it defines
//! the two ports later stages call: an [`LlmProvider`] and a [`Sandbox`].
//!
//! [`Orchestrator::open_issue`] is the scaffold's only policy: an issue that
//! carries the trigger label moves to [`Stage::Plan`] and receives a
//! placeholder plan. The HTTP server in `factory-server` is a thin adapter
//! over that method. The GitHub App does not link this crate; it speaks JSON.
//!
//! Runs go through [`RunStore`]. This crate ships [`MemoryStore`]. Postgres
//! is `factory-store-pg`, so this crate does not depend on `sqlx`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod config;
mod credentials;
mod domain;
mod llm;
mod orchestrator;
mod sandbox;
mod store;
mod workflow;

pub use config::{
    AGENTS_MD_MAX_BYTES, CommandDenial, ConfigFault, FACTORY_YML_MAX_BYTES, RepoCommand,
    RepoConfig, RepoContext, RepoLanguage, RepoLimits, RepoPaths, RepoResolution, RepoSnapshot,
    RunMode, authorize_command, detect_language, resolve_repo, truncate_agents_md,
};
pub use credentials::{
    BuiltProvider, CredentialError, CredentialGate, CredentialRef, CredentialResolver,
    CredentialScope, CredentialSource, CredentialUse, DEMO_ENV_VAR, EnvCredentialResolver,
    EnvLookup, LlmSettings, ProcessEnv, ProviderConfig, ProviderKind, ProviderRegistry,
};
pub use domain::{
    FailureReason, IssueIntake, Plan, RejectionReason, Transition, WorkflowRun, utc_now,
};
pub use llm::{
    Completion, CompletionPurpose, CompletionRequest, LlmError, LlmProvider, ProviderCapabilities,
    STUB_MODEL, StubLlm,
};
pub use orchestrator::{
    FactoryConfig, OpenedRun, Orchestrator, OrchestratorError, SCAFFOLD_PLAN_STEPS, ToolGateError,
};
pub use sandbox::{DisabledSandbox, Sandbox, SandboxError, ToolOutput, ToolRequest};
pub use store::{DeliveryReservation, MemoryStore, RunStore, StoreError};
pub use workflow::{DEFAULT_TRIGGER_LABEL, Event, Stage, TransitionError, transition};
