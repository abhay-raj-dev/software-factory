//! Software Factory orchestration core.
//!
//! This crate is the workflow engine. It models one SDLC run from intake
//! through triage, planning, implementation, test, and review, and it defines
//! the two ports later stages call: an [`LlmProvider`] and a [`Sandbox`].
//! The Dagger backend that implements [`Sandbox`] is the `factory-sandbox-dagger` crate.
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

mod domain;
mod llm;
mod orchestrator;
mod sandbox;
mod store;
mod workflow;

pub use domain::{IssueIntake, Plan, RejectionReason, Transition, WorkflowRun, utc_now};
pub use llm::{
    Completion, CompletionPurpose, CompletionRequest, LlmError, LlmProvider, STUB_MODEL, StubLlm,
};
pub use orchestrator::{
    FactoryConfig, OpenedRun, Orchestrator, OrchestratorError, SCAFFOLD_PLAN_STEPS,
};
pub use sandbox::{
    CommandPolicy, CommandRecord, DEFAULT_COMMAND_TIMEOUT, DEFAULT_LEASE_TTL, DEFAULT_RUN_TIMEOUT,
    DisabledSandbox, EgressAllowlist, ExecHardening, HEARTBEAT_INTERVAL, ImageSpec, NetworkPolicy,
    PreparedTree, ResourceLimits, RunClock, Sandbox, SandboxError, SandboxLease, ShellAllowlist,
    SourceSnapshot, ToolOutput, ToolRequest, WorkspaceId, authorize_argv, authorize_network,
    render_nftables, run_bounded, scrub_engine_message, scrub_env, secret_env_key, truncate_output,
    truncate_streams,
};
pub use store::{DeliveryReservation, MemoryStore, RunStore, StoreError};
pub use workflow::{DEFAULT_TRIGGER_LABEL, Event, Stage, TransitionError, transition};
