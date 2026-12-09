//! Policy on top of the state machine.
//!
//! [`Orchestrator::open_issue`] is the end-to-end stub: receive the issue,
//! triage it by trigger label, and either reject it or ask the [`LlmProvider`]
//! for a plan. It does not run tools. [`Orchestrator::run_tool`] is the seam
//! the implement stage will use, and it is not mounted on the HTTP API.

use std::time::Duration;

use crate::config::{CommandDenial, RepoResolution, RepoSnapshot, authorize_command, resolve_repo};
use crate::credentials::{CredentialError, CredentialGate};
use crate::domain::{FailureReason, IssueIntake, Plan, RejectionReason, WorkflowRun};
use crate::llm::{CompletionPurpose, CompletionRequest, LlmError, LlmProvider};
use crate::sandbox::{Sandbox, SandboxError, ToolOutput, ToolRequest};
use crate::store::{DeliveryReservation, MemoryStore, RunStore, StoreError};
use crate::workflow::{DEFAULT_TRIGGER_LABEL, Event, Stage, TransitionError};

/// Steps attached to every scaffold plan.
///
/// The model supplies the summary. These steps stay fixed until a planner
/// returns structured output, so the GitHub comment is stable in tests and
/// in the demo.
pub const SCAFFOLD_PLAN_STEPS: &[&str] = &[
    "Confirm acceptance criteria from the issue body.",
    "Draft the code change on a feature branch.",
    "Run the project test suite inside the sandbox.",
    "Open a pull request that references the issue.",
];

/// Webhook name recorded for a run opened from `POST /v1/runs`.
///
/// Comment commands will pass their own event into [`RunStore::reserve_delivery`].
const ISSUE_DELIVERY_EVENT: &str = "issues";

/// How long a caller waits for the owner of a delivery to store the run.
const DELIVERY_WAIT: Duration = Duration::from_secs(30);

/// Pause between polls while another caller owns a delivery.
const DELIVERY_POLL: Duration = Duration::from_millis(20);

/// Knobs for one factory process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FactoryConfig {
    /// Label that means "the factory should take this issue".
    pub trigger_label: String,
}

impl FactoryConfig {
    /// Normalize a trigger label. Blank input becomes [`DEFAULT_TRIGGER_LABEL`].
    #[must_use]
    pub fn new(trigger_label: impl AsRef<str>) -> Self {
        let trimmed = trigger_label.as_ref().trim();
        let trigger_label = if trimmed.is_empty() {
            DEFAULT_TRIGGER_LABEL.to_owned()
        } else {
            trimmed.to_owned()
        };
        Self { trigger_label }
    }
}

impl Default for FactoryConfig {
    fn default() -> Self {
        Self::new(DEFAULT_TRIGGER_LABEL)
    }
}

/// A run the orchestrator stored, and whether this call created it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenedRun {
    /// The stored run.
    pub run: WorkflowRun,
    /// `false` when `delivery_id` matched a run that was already stored.
    pub created: bool,
}

/// The workflow engine.
///
/// `L` writes plan prose. `S` will run tools. `R` stores runs. All three are
/// owned here so the server wires them once and handlers stay free of globals.
pub struct Orchestrator<L, S, R> {
    llm: L,
    sandbox: S,
    store: R,
    config: FactoryConfig,
    credentials: Option<CredentialGate>,
}

impl<L, S> Orchestrator<L, S, MemoryStore>
where
    L: LlmProvider,
    S: Sandbox,
{
    /// Build an engine with an empty in-memory store.
    #[must_use]
    pub fn new(llm: L, sandbox: S, config: FactoryConfig) -> Self {
        Self::with_store(llm, sandbox, config, MemoryStore::default())
    }
}

impl<L, S, R> Orchestrator<L, S, R>
where
    L: LlmProvider,
    S: Sandbox,
    R: RunStore,
{
    /// Build an engine on `store`.
    #[must_use]
    pub fn with_store(llm: L, sandbox: S, config: FactoryConfig, store: R) -> Self {
        Self {
            llm,
            sandbox,
            store,
            config,
            credentials: None,
        }
    }

    /// Resolve a language-model key before planning.
    ///
    /// The key is dropped before the model is called. A missing key stores a
    /// failed run instead of calling the model. With no gate, planning stays
    /// on the injected [`LlmProvider`] and records no credential source.
    #[must_use]
    pub fn with_credential_gate(mut self, gate: CredentialGate) -> Self {
        self.credentials = Some(gate);
        self
    }

    /// Trigger label this engine triages with.
    #[must_use]
    pub fn trigger_label(&self) -> &str {
        &self.config.trigger_label
    }

    /// Sandbox name, for startup logs.
    #[must_use]
    pub fn sandbox_name(&self) -> &'static str {
        self.sandbox.name()
    }

    /// How many runs are stored.
    ///
    /// # Errors
    ///
    /// Returns the store error when the run list cannot be read.
    pub async fn run_count(&self) -> Result<usize, OrchestratorError> {
        Ok(self.store.list().await?.len())
    }

    /// Fetch a stored run.
    ///
    /// # Errors
    ///
    /// Returns the store error when the run cannot be read. A missing id is
    /// `Ok(None)`.
    pub async fn get(&self, id: uuid::Uuid) -> Result<Option<WorkflowRun>, OrchestratorError> {
        Ok(self.store.get(id).await?)
    }

    /// Triage an issue and, when it carries the trigger label, plan it.
    ///
    /// Equivalent to [`Self::open_issue_with_repo`] with an empty snapshot, so
    /// a missing `.github/factory.yml` is plan-only.
    ///
    /// # Errors
    ///
    /// See [`Self::open_issue_with_repo`].
    pub async fn open_issue(&self, issue: IssueIntake) -> Result<OpenedRun, OrchestratorError> {
        self.open_issue_with_repo(issue, RepoSnapshot::default())
            .await
    }

    /// Triage an issue using files already read from the default branch.
    ///
    /// A repeated `delivery_id` returns the stored run and does not call the
    /// model again. The claim is taken before the model call, so overlapping
    /// requests share one plan. The model is not called for a rejected issue
    /// or for an invalid `.github/factory.yml`, or for a run that fails because
    /// no key is configured. A provider failure stores nothing and releases
    /// the claim. A missing key stores a failed run and releases the delivery,
    /// so a redelivery can try again after the key is set.
    ///
    /// `repo` must be the default-branch snapshot. This method does not fetch
    /// GitHub itself.
    ///
    /// # Errors
    ///
    /// Returns [`OrchestratorError::Transition`] if the machine refuses an
    /// event the policy applies, [`OrchestratorError::Llm`] if the provider
    /// fails, or [`OrchestratorError::Store`] if the run cannot be saved.
    /// [`OrchestratorError::DeliveryBusy`] means another caller held the
    /// delivery without storing a run before the wait elapsed.
    pub async fn open_issue_with_repo(
        &self,
        issue: IssueIntake,
        repo: RepoSnapshot,
    ) -> Result<OpenedRun, OrchestratorError> {
        let delivery_id = issue.delivery_id.clone();
        if let Some(delivery_id) = delivery_id.as_deref()
            && let Some(existing) = self.wait_for_delivery(delivery_id).await?
        {
            tracing::info!(
                run_id = %existing.id,
                delivery_id,
                "returning existing run for delivery"
            );
            return Ok(OpenedRun {
                run: existing,
                created: false,
            });
        }

        let mut run = match self.plan_new_run(issue, repo).await {
            Ok(run) => run,
            Err(error) => {
                self.release_claim(delivery_id.as_deref()).await;
                return Err(error);
            }
        };
        // A missing key is something the operator can fix. Leave the delivery
        // free so GitHub's redelivery plans instead of replaying this failure.
        let release_delivery = run.failure_reason == Some(FailureReason::MissingCredentials);
        if release_delivery {
            run.issue.delivery_id = None;
        }

        match self.store.create_run(&run).await {
            Ok(()) => {
                if release_delivery {
                    self.release_claim(delivery_id.as_deref()).await;
                }
                let stored = self.reload(run.id).await?;
                Ok(OpenedRun {
                    run: stored,
                    created: true,
                })
            }
            Err(StoreError::DeliveryTaken { run_id, .. }) => {
                let existing = self.reload(run_id).await?;
                Ok(OpenedRun {
                    run: existing,
                    created: false,
                })
            }
            Err(error) => {
                self.release_claim(delivery_id.as_deref()).await;
                Err(error.into())
            }
        }
    }

    /// Run one tool command for a stored run, after the config gate.
    ///
    /// Plan-only runs and programs outside `allowed_commands` are refused
    /// here and are not passed to [`Sandbox::run`](crate::Sandbox::run). The
    /// HTTP API does not call this.
    ///
    /// # Errors
    ///
    /// Returns [`ToolGateError::PlanOnly`] or [`ToolGateError::NotAllowed`]
    /// when the gate refuses the command, [`ToolGateError::Sandbox`] when the
    /// sandbox fails, or a store error when the run cannot be read.
    pub async fn run_tool(
        &self,
        run_id: uuid::Uuid,
        request: ToolRequest,
    ) -> Result<ToolOutput, ToolGateError> {
        let Some(run) = self.store.get(run_id).await? else {
            return Err(ToolGateError::NotFound(run_id));
        };
        if let Err(denial) = authorize_command(&run.repo, &request.program) {
            tracing::info!(
                run_id = %run_id,
                program = %request.program,
                %denial,
                "refused sandbox command"
            );
            return Err(denial.into());
        }
        Ok(self.sandbox.run(request).await?)
    }

    async fn plan_new_run(
        &self,
        issue: IssueIntake,
        repo: RepoSnapshot,
    ) -> Result<WorkflowRun, OrchestratorError> {
        let mut run = WorkflowRun::open(issue);

        if !self.has_trigger(&run) {
            run.apply(Event::Receive)?;
            run.apply(Event::Reject)?;
            run.rejection_reason = Some(RejectionReason::MissingTriggerLabel);
            tracing::info!(run_id = %run.id, "rejected issue without trigger label");
            return Ok(run);
        }

        match resolve_repo(&repo) {
            RepoResolution::Invalid(context) => {
                let key = context
                    .config_error
                    .as_ref()
                    .map(|fault| fault.key.clone())
                    .unwrap_or_else(|| "factory.yml".to_owned());
                run.repo = context;
                run.apply(Event::Fail)?;
                tracing::info!(run_id = %run.id, key, "invalid factory.yml failed at intake");
                return Ok(run);
            }
            RepoResolution::Ready(context) => {
                tracing::info!(
                    run_id = %run.id,
                    mode = %context.mode,
                    "resolved repository config"
                );
                run.repo = context;
            }
        }

        run.apply(Event::Receive)?;
        if let Some(gate) = &self.credentials {
            match gate.record(&run.issue.repository, Stage::Plan) {
                Ok(used) => {
                    tracing::info!(
                        run_id = %run.id,
                        provider = used.kind.as_str(),
                        model = %used.model,
                        credential_source = used.source.as_str(),
                        "resolved llm credentials"
                    );
                    run.provider_kind = Some(used.kind);
                    run.model = Some(used.model);
                    run.credential_source = Some(used.source);
                }
                Err(CredentialError::Missing { env_var, comment }) => {
                    missing_credentials(&mut run, gate, comment, Some(&env_var))?;
                    return Ok(run);
                }
                Err(CredentialError::InvalidOwner { comment }) => {
                    missing_credentials(&mut run, gate, comment, None)?;
                    return Ok(run);
                }
                Err(error) => return Err(error.into()),
            }
        }

        run.apply(Event::Accept)?;
        let completion = self.llm.complete(&plan_request(&run)).await?;
        let plan = Plan {
            summary: completion.text,
            steps: SCAFFOLD_PLAN_STEPS
                .iter()
                .map(|step| (*step).to_owned())
                .collect(),
            model: completion.model.clone(),
        };
        if run.model.is_none() {
            run.model = Some(completion.model);
        }
        tracing::info!(
            run_id = %run.id,
            model = %plan.model,
            stage = %Stage::Plan,
            "planned issue"
        );
        run.plan_hash = Some(plan.content_hash());
        run.plan = Some(plan);
        Ok(run)
    }

    /// `Ok(None)` means this caller now owns the delivery.
    async fn wait_for_delivery(
        &self,
        delivery_id: &str,
    ) -> Result<Option<WorkflowRun>, OrchestratorError> {
        let started = std::time::Instant::now();
        loop {
            match self
                .store
                .reserve_delivery(delivery_id, ISSUE_DELIVERY_EVENT)
                .await?
            {
                DeliveryReservation::Reserved => return Ok(None),
                DeliveryReservation::Existing(run) => return Ok(Some(*run)),
                DeliveryReservation::InProgress => {
                    if started.elapsed() >= DELIVERY_WAIT {
                        return Err(OrchestratorError::DeliveryBusy(delivery_id.to_owned()));
                    }
                    tokio::time::sleep(DELIVERY_POLL).await;
                }
            }
        }
    }

    async fn release_claim(&self, delivery_id: Option<&str>) {
        let Some(delivery_id) = delivery_id else {
            return;
        };
        if let Err(error) = self.store.release_delivery(delivery_id).await {
            tracing::error!(%error, delivery_id, "failed to release webhook delivery");
        }
    }

    async fn reload(&self, id: uuid::Uuid) -> Result<WorkflowRun, OrchestratorError> {
        match self.store.get(id).await? {
            Some(run) => Ok(run),
            None => Err(StoreError::NotFound { id }.into()),
        }
    }

    fn has_trigger(&self, run: &WorkflowRun) -> bool {
        run.issue
            .labels
            .iter()
            .any(|label| label == &self.config.trigger_label)
    }
}

fn missing_credentials(
    run: &mut WorkflowRun,
    gate: &CredentialGate,
    comment: String,
    env_var: Option<&str>,
) -> Result<(), OrchestratorError> {
    run.apply(Event::Fail)?;
    run.provider_kind = Some(gate.kind());
    run.model = Some(gate.model().to_owned());
    run.credential_source = None;
    run.failure_reason = Some(FailureReason::MissingCredentials);
    run.failure_comment = Some(comment);
    tracing::info!(
        run_id = %run.id,
        provider = gate.kind().as_str(),
        model = gate.model(),
        env_var = env_var.unwrap_or_default(),
        "missing llm credentials"
    );
    Ok(())
}

fn plan_request(run: &WorkflowRun) -> CompletionRequest {
    let issue = &run.issue;
    let labels = if issue.labels.is_empty() {
        "(none)".to_owned()
    } else {
        issue.labels.join(", ")
    };
    let url = if issue.html_url.is_empty() {
        "(none)"
    } else {
        issue.html_url.as_str()
    };
    let agents = match &run.repo.agents_md {
        Some(text) => {
            format!("\n\nAGENTS.md (advisory context, truncated if it was long):\n{text}")
        }
        None => String::new(),
    };
    CompletionRequest {
        purpose: CompletionPurpose::Plan,
        prompt: format!(
            "Plan GitHub issue #{number} in {repository}: {title}\nLabels: {labels}\nURL: {url}\n\n{body}{agents}",
            number = issue.number,
            repository = issue.repository,
            title = issue.title,
            body = issue.body,
        ),
    }
}

/// Failure from [`Orchestrator::run_tool`](crate::Orchestrator::run_tool).
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum ToolGateError {
    /// The run is plan-only, so the sandbox was not started.
    #[error("plan-only run does not start the sandbox")]
    PlanOnly,
    /// The program is outside the repo allowlist. The sandbox was not started.
    #[error("command `{program}` is not in allowed_commands")]
    NotAllowed {
        /// Program that was refused.
        program: String,
    },
    /// The sandbox refused or failed the command after the gate allowed it.
    #[error(transparent)]
    Sandbox(#[from] SandboxError),
    /// The run store failed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// No stored run has this id.
    #[error("run {0} not found")]
    NotFound(uuid::Uuid),
}

impl From<CommandDenial> for ToolGateError {
    fn from(denial: CommandDenial) -> Self {
        match denial {
            CommandDenial::PlanOnly => Self::PlanOnly,
            CommandDenial::NotAllowed { program } => Self::NotAllowed { program },
        }
    }
}

/// Failure while opening or advancing a run.
#[derive(Debug, thiserror::Error)]
pub enum OrchestratorError {
    /// The state machine refused a policy event.
    #[error(transparent)]
    Transition(#[from] TransitionError),
    /// The language-model provider failed.
    #[error(transparent)]
    Llm(#[from] LlmError),
    /// The run store failed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// Provider settings or a credential rule failed before a key could be used.
    #[error(transparent)]
    Credentials(#[from] CredentialError),
    /// Another caller held the delivery and did not store a run in time.
    #[error("timed out waiting for delivery {0}")]
    DeliveryBusy(String),
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use std::sync::Mutex;

    use super::*;
    use crate::config::{RepoSnapshot, RunMode};
    use crate::credentials::{
        CredentialGate, CredentialSource, DEMO_ENV_VAR, EnvCredentialResolver, LlmSettings,
        ProviderKind,
    };
    use crate::domain::FailureReason;
    use crate::llm::{Completion, LlmError, STUB_MODEL, StubLlm};
    use crate::sandbox::{DisabledSandbox, SandboxError};

    const RUST_FACTORY_YML: &str = include_str!("../../../docs/examples/factory.rust.yml");
    const SENTINEL: &str = "sk-sentinel-9f3c1a7b0e4d4c8a9b2f6e1d0c7a5b34";

    fn issue(labels: &[&str], delivery_id: Option<&str>) -> IssueIntake {
        IssueIntake {
            repository: "acme/widget".to_owned(),
            number: 42,
            title: "Add a health endpoint".to_owned(),
            body: "Expose GET /health for the factory server.".to_owned(),
            labels: labels.iter().map(|label| (*label).to_owned()).collect(),
            html_url: "https://github.com/acme/widget/issues/42".to_owned(),
            delivery_id: delivery_id.map(str::to_owned),
        }
    }

    fn engine() -> Orchestrator<StubLlm, DisabledSandbox, MemoryStore> {
        Orchestrator::new(StubLlm::new(), DisabledSandbox, FactoryConfig::default())
    }

    struct CountingLlm {
        calls: AtomicUsize,
        fail: bool,
        yield_before_count: bool,
    }

    impl LlmProvider for CountingLlm {
        async fn complete(&self, request: &CompletionRequest) -> Result<Completion, LlmError> {
            if self.yield_before_count {
                tokio::task::yield_now().await;
            }
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.fail {
                return Err(LlmError::new("model unavailable"));
            }
            Ok(Completion {
                model: "counting".to_owned(),
                text: format!("planned:{}", request.prompt.lines().next().unwrap_or("")),
            })
        }
    }

    #[test]
    fn blank_trigger_label_falls_back_to_factory() {
        assert_eq!(FactoryConfig::new("   ").trigger_label, "factory");
        assert_eq!(FactoryConfig::new("  beta ").trigger_label, "beta");
    }

    #[tokio::test]
    async fn labeled_issue_is_planned_with_the_scaffold_pipeline() {
        let orchestrator = engine();
        let opened = orchestrator
            .open_issue(issue(&["enhancement", "factory"], Some("delivery-1")))
            .await
            .expect("open");
        assert!(opened.created);
        let run = opened.run;
        assert_eq!(run.stage, Stage::Plan);
        assert!(run.rejection_reason.is_none());
        assert!(run.plan_hash.is_some());
        let plan = run.plan.as_ref().expect("plan");
        assert_eq!(plan.model, STUB_MODEL);
        assert!(plan.summary.contains("Add a health endpoint"));
        assert!(plan.summary.contains("placeholder"));
        assert_eq!(
            plan.steps,
            SCAFFOLD_PLAN_STEPS
                .iter()
                .map(|step| (*step).to_owned())
                .collect::<Vec<_>>()
        );
        assert_eq!(
            run.history
                .iter()
                .map(|step| (step.from, step.event, step.to))
                .collect::<Vec<_>>(),
            vec![
                (Stage::Intake, Event::Receive, Stage::Triage),
                (Stage::Triage, Event::Accept, Stage::Plan),
            ]
        );
        let stored = orchestrator
            .get(run.id)
            .await
            .expect("get")
            .expect("stored");
        assert_eq!(stored, run);
        assert_eq!(orchestrator.run_count().await.expect("count"), 1);
        assert_eq!(orchestrator.sandbox_name(), "disabled");
    }

    #[tokio::test]
    async fn missing_label_rejects_without_calling_the_model() {
        let llm = CountingLlm {
            calls: AtomicUsize::new(0),
            fail: false,
            yield_before_count: false,
        };
        let orchestrator = Orchestrator::new(llm, DisabledSandbox, FactoryConfig::new("factory"));
        let opened = orchestrator
            .open_issue(issue(&["bug"], None))
            .await
            .expect("open");
        assert!(opened.created);
        assert_eq!(opened.run.stage, Stage::Rejected);
        assert_eq!(
            opened.run.rejection_reason,
            Some(RejectionReason::MissingTriggerLabel)
        );
        assert!(opened.run.plan.is_none());
        assert_eq!(orchestrator.llm.calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn the_same_delivery_does_not_plan_twice() {
        let llm = CountingLlm {
            calls: AtomicUsize::new(0),
            fail: false,
            yield_before_count: false,
        };
        let orchestrator = Orchestrator::new(llm, DisabledSandbox, FactoryConfig::default());
        let first = orchestrator
            .open_issue(issue(&["factory"], Some("same")))
            .await
            .expect("first");
        let second = orchestrator
            .open_issue(issue(&["factory"], Some("same")))
            .await
            .expect("second");
        assert!(first.created);
        assert!(!second.created);
        assert_eq!(first.run.id, second.run.id);
        assert_eq!(orchestrator.llm.calls.load(Ordering::SeqCst), 1);
        assert_eq!(orchestrator.run_count().await.expect("count"), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn concurrent_deliveries_plan_once() {
        let llm = CountingLlm {
            calls: AtomicUsize::new(0),
            fail: false,
            yield_before_count: true,
        };
        let orchestrator = Arc::new(Orchestrator::new(
            llm,
            DisabledSandbox,
            FactoryConfig::default(),
        ));
        let mut tasks = Vec::with_capacity(50);
        for _ in 0..50 {
            let orchestrator = Arc::clone(&orchestrator);
            tasks.push(tokio::spawn(async move {
                orchestrator
                    .open_issue(issue(&["factory"], Some("same")))
                    .await
                    .expect("open")
            }));
        }
        let mut created = 0;
        let mut replayed = 0;
        let mut id = None;
        for task in tasks {
            let opened = task.await.expect("join");
            let seen = *id.get_or_insert(opened.run.id);
            assert_eq!(opened.run.id, seen);
            if opened.created {
                created += 1;
            } else {
                replayed += 1;
            }
        }
        assert_eq!(created, 1);
        assert_eq!(replayed, 49);
        assert_eq!(orchestrator.llm.calls.load(Ordering::SeqCst), 1);
        assert_eq!(orchestrator.run_count().await.expect("count"), 1);
    }

    #[tokio::test]
    async fn distinct_deliveries_create_distinct_runs() {
        let orchestrator = engine();
        let first = orchestrator
            .open_issue(issue(&["factory"], Some("a")))
            .await
            .expect("a");
        let second = orchestrator
            .open_issue(issue(&["factory"], Some("b")))
            .await
            .expect("b");
        assert_ne!(first.run.id, second.run.id);
        assert_eq!(orchestrator.run_count().await.expect("count"), 2);
    }

    #[tokio::test]
    async fn a_provider_failure_stores_nothing() {
        let llm = CountingLlm {
            calls: AtomicUsize::new(0),
            fail: true,
            yield_before_count: false,
        };
        let orchestrator = Orchestrator::new(llm, DisabledSandbox, FactoryConfig::default());
        let error = orchestrator
            .open_issue(issue(&["factory"], Some("boom")))
            .await
            .expect_err("provider fails");
        assert_eq!(error.to_string(), "model unavailable");
        assert_eq!(orchestrator.run_count().await.expect("count"), 0);
        let replay = orchestrator
            .open_issue(issue(&["factory"], Some("boom")))
            .await
            .expect_err("still failing, nothing was stored");
        assert_eq!(replay.to_string(), "model unavailable");
        assert_eq!(orchestrator.llm.calls.load(Ordering::SeqCst), 2);
    }

    struct PromptLlm {
        calls: AtomicUsize,
        prompt: Mutex<String>,
    }

    impl LlmProvider for PromptLlm {
        async fn complete(&self, request: &CompletionRequest) -> Result<Completion, LlmError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            *self.prompt.lock().expect("prompt") = request.prompt.clone();
            Ok(Completion {
                model: "prompt".to_owned(),
                text: "planned".to_owned(),
            })
        }
    }

    struct CountingSandbox {
        calls: AtomicUsize,
    }

    impl Sandbox for CountingSandbox {
        fn name(&self) -> &'static str {
            "counting"
        }

        async fn run(&self, request: ToolRequest) -> Result<ToolOutput, SandboxError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(ToolOutput {
                exit_code: 0,
                stdout: request.program,
                stderr: String::new(),
            })
        }
    }

    fn rust_snapshot(agents: Option<&str>) -> RepoSnapshot {
        RepoSnapshot {
            default_branch: Some("main".to_owned()),
            factory_yml: Some(RUST_FACTORY_YML.to_owned()),
            factory_read_error: None,
            agents_md: agents.map(str::to_owned),
            markers: vec!["Cargo.toml".to_owned()],
        }
    }

    #[tokio::test]
    async fn a_missing_file_is_plan_only_and_puts_agents_md_in_the_prompt() {
        let llm = PromptLlm {
            calls: AtomicUsize::new(0),
            prompt: Mutex::new(String::new()),
        };
        let sandbox = CountingSandbox {
            calls: AtomicUsize::new(0),
        };
        let orchestrator = Orchestrator::new(llm, sandbox, FactoryConfig::default());
        let repo = RepoSnapshot {
            agents_md: Some("Prefer small diffs.\n".to_owned()),
            markers: vec!["Cargo.toml".to_owned()],
            ..RepoSnapshot::default()
        };
        let opened = orchestrator
            .open_issue_with_repo(issue(&["factory"], Some("plan-only")), repo)
            .await
            .expect("open");
        assert_eq!(opened.run.stage, Stage::Plan);
        assert_eq!(opened.run.repo.mode, RunMode::PlanOnly);
        assert!(opened.run.repo.config.is_none());
        let comment = opened.run.repo.intake_comment.expect("comment");
        assert!(comment.contains("plan-only"));
        assert!(comment.contains("cargo test --workspace"));
        let prompt = orchestrator.llm.prompt.lock().expect("prompt").clone();
        assert!(prompt.contains("Prefer small diffs."));
        assert!(prompt.contains("AGENTS.md"));
        let error = orchestrator
            .run_tool(
                opened.run.id,
                ToolRequest {
                    program: "cargo".to_owned(),
                    args: vec!["test".to_owned()],
                },
            )
            .await
            .expect_err("plan-only");
        assert_eq!(error, ToolGateError::PlanOnly);
        assert_eq!(orchestrator.sandbox.calls.load(Ordering::SeqCst), 0);
        assert_eq!(orchestrator.llm.calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn invalid_config_fails_at_intake_without_calling_the_model() {
        let llm = CountingLlm {
            calls: AtomicUsize::new(0),
            fail: false,
            yield_before_count: false,
        };
        let orchestrator = Orchestrator::new(llm, DisabledSandbox, FactoryConfig::default());
        let repo = RepoSnapshot {
            default_branch: Some("main".to_owned()),
            factory_yml: Some(RUST_FACTORY_YML.replace("version: 1", "version: 2")),
            factory_read_error: None,
            agents_md: Some("ignored when the file is invalid\n".to_owned()),
            markers: vec!["Cargo.toml".to_owned()],
        };
        let opened = orchestrator
            .open_issue_with_repo(issue(&["factory"], Some("bad-yml")), repo)
            .await
            .expect("open");
        assert_eq!(opened.run.stage, Stage::Failed);
        assert!(opened.run.plan.is_none());
        assert_eq!(
            opened
                .run
                .repo
                .config_error
                .as_ref()
                .map(|fault| fault.key.as_str()),
            Some("version")
        );
        let comment = opened.run.repo.intake_comment.expect("comment");
        assert!(comment.contains("`version`"));
        assert!(comment.contains("failed at intake"));
        assert_eq!(
            opened
                .run
                .history
                .iter()
                .map(|step| (step.from, step.event, step.to))
                .collect::<Vec<_>>(),
            vec![(Stage::Intake, Event::Fail, Stage::Failed)]
        );
        assert_eq!(orchestrator.llm.calls.load(Ordering::SeqCst), 0);
        assert!(opened.run.repo.agents_md.is_none());
    }

    #[tokio::test]
    async fn a_missing_label_ignores_an_invalid_config() {
        let orchestrator = engine();
        let repo = RepoSnapshot {
            default_branch: Some("main".to_owned()),
            factory_yml: Some("version: 2\n".to_owned()),
            ..RepoSnapshot::default()
        };
        let opened = orchestrator
            .open_issue_with_repo(issue(&["bug"], None), repo)
            .await
            .expect("open");
        assert_eq!(opened.run.stage, Stage::Rejected);
        assert!(opened.run.repo.config_error.is_none());
    }

    #[tokio::test]
    async fn run_tool_refuses_commands_outside_the_allowlist_before_the_sandbox() {
        let sandbox = CountingSandbox {
            calls: AtomicUsize::new(0),
        };
        let orchestrator = Orchestrator::new(
            PromptLlm {
                calls: AtomicUsize::new(0),
                prompt: Mutex::new(String::new()),
            },
            sandbox,
            FactoryConfig::default(),
        );
        let opened = orchestrator
            .open_issue_with_repo(
                issue(&["factory"], Some("exec")),
                rust_snapshot(Some("Run cargo test.\n")),
            )
            .await
            .expect("open");
        assert_eq!(opened.run.repo.mode, RunMode::Execute);
        let prompt = orchestrator.llm.prompt.lock().expect("prompt").clone();
        assert!(prompt.contains("Run cargo test."));
        assert!(prompt.contains("AGENTS.md"));
        let allowed = orchestrator
            .run_tool(
                opened.run.id,
                ToolRequest {
                    program: "cargo".to_owned(),
                    args: vec!["test".to_owned(), "--workspace".to_owned()],
                },
            )
            .await
            .expect("allowed");
        assert_eq!(allowed.stdout, "cargo");
        let refused = orchestrator
            .run_tool(
                opened.run.id,
                ToolRequest {
                    program: "rm".to_owned(),
                    args: vec!["-rf".to_owned()],
                },
            )
            .await
            .expect_err("refused");
        assert_eq!(
            refused,
            ToolGateError::NotAllowed {
                program: "rm".to_owned()
            }
        );
        assert_eq!(orchestrator.sandbox.calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn run_tool_uses_the_sandbox_and_is_not_an_http_feature() {
        let orchestrator = engine();
        let opened = orchestrator
            .open_issue_with_repo(issue(&["factory"], Some("disabled")), rust_snapshot(None))
            .await
            .expect("open");
        let error = orchestrator
            .run_tool(
                opened.run.id,
                ToolRequest {
                    program: "cargo".to_owned(),
                    args: vec!["test".to_owned()],
                },
            )
            .await
            .expect_err("default sandbox refuses");
        assert_eq!(
            error,
            ToolGateError::Sandbox(SandboxError::Disabled {
                program: "cargo".to_owned()
            })
        );
    }

    fn gate(
        demo_mode: bool,
        lookup: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
    ) -> CredentialGate {
        CredentialGate::new(
            LlmSettings {
                kind: ProviderKind::OpenAi,
                model: "gpt-test".to_owned(),
                base_url: None,
                demo_mode,
            },
            std::sync::Arc::new(EnvCredentialResolver::new(lookup)),
        )
        .expect("settings")
    }

    struct LogCapture(std::sync::Arc<Mutex<String>>);

    impl std::io::Write for LogCapture {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .expect("log")
                .push_str(&String::from_utf8_lossy(buf));
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn capture_logs() -> (
        tracing::dispatcher::DefaultGuard,
        std::sync::Arc<Mutex<String>>,
    ) {
        let logs = std::sync::Arc::new(Mutex::new(String::new()));
        let writer = std::sync::Arc::clone(&logs);
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .without_time()
            .with_writer(move || LogCapture(std::sync::Arc::clone(&writer)))
            .finish();
        let guard = tracing::subscriber::set_default(subscriber);
        (guard, logs)
    }

    #[tokio::test]
    async fn a_missing_key_fails_the_run_and_names_the_variable() {
        let llm = CountingLlm {
            calls: AtomicUsize::new(0),
            fail: false,
            yield_before_count: false,
        };
        let lookups = Arc::new(AtomicUsize::new(0));
        let lookups_for_gate = Arc::clone(&lookups);
        let orchestrator = Orchestrator::new(llm, DisabledSandbox, FactoryConfig::default())
            .with_credential_gate(gate(false, move |_name: &str| {
                lookups_for_gate.fetch_add(1, Ordering::SeqCst);
                None
            }));
        let opened = orchestrator
            .open_issue(issue(&["factory"], Some("missing-key")))
            .await
            .expect("stored failure");
        assert!(opened.created);
        assert_eq!(opened.run.stage, Stage::Failed);
        assert_eq!(
            opened.run.failure_reason,
            Some(FailureReason::MissingCredentials)
        );
        let comment = opened.run.failure_comment.as_deref().expect("comment");
        assert_eq!(
            comment,
            "Set FACTORY_LLM_KEY__ACME__OPENAI to this installation's language-model API key, then redeliver the webhook."
        );
        assert!(!comment.contains('\n'));
        assert!(opened.run.plan.is_none());
        assert!(opened.run.delivery_id().is_none());
        assert_eq!(opened.run.provider_kind, Some(ProviderKind::OpenAi));
        assert_eq!(opened.run.model.as_deref(), Some("gpt-test"));
        assert!(opened.run.credential_source.is_none());
        assert_eq!(orchestrator.llm.calls.load(Ordering::SeqCst), 0);
        assert_eq!(lookups.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_redelivered_webhook_retries_a_missing_key_instead_of_replaying_it() {
        let ready = Arc::new(AtomicUsize::new(0));
        let ready_for_gate = Arc::clone(&ready);
        let orchestrator =
            Orchestrator::new(StubLlm::new(), DisabledSandbox, FactoryConfig::default())
                .with_credential_gate(gate(false, move |name: &str| {
                    if ready_for_gate.load(Ordering::SeqCst) == 0 {
                        return None;
                    }
                    (name == "FACTORY_LLM_KEY__ACME__OPENAI").then(|| SENTINEL.to_owned())
                }));
        let failed = orchestrator
            .open_issue(issue(&["factory"], Some("retry-key")))
            .await
            .expect("missing");
        assert!(failed.created);
        assert_eq!(failed.run.stage, Stage::Failed);
        assert!(failed.run.delivery_id().is_none());
        ready.store(1, Ordering::SeqCst);
        let planned = orchestrator
            .open_issue(issue(&["factory"], Some("retry-key")))
            .await
            .expect("retry");
        assert!(planned.created);
        assert_ne!(planned.run.id, failed.run.id);
        assert_eq!(planned.run.stage, Stage::Plan);
        assert_eq!(planned.run.delivery_id(), Some("retry-key"));
        assert_eq!(
            planned.run.credential_source,
            Some(CredentialSource::Installation)
        );
        assert!(!format!("{:?}", planned.run).contains(SENTINEL));
        assert_eq!(orchestrator.run_count().await.expect("count"), 2);
    }

    #[tokio::test]
    async fn a_resolved_key_is_recorded_and_absent_from_the_run_and_logs() {
        let (_guard, logs) = capture_logs();
        let orchestrator =
            Orchestrator::new(StubLlm::new(), DisabledSandbox, FactoryConfig::default())
                .with_credential_gate(gate(true, |name: &str| {
                    (name == "FACTORY_LLM_KEY__ACME__OPENAI").then(|| SENTINEL.to_owned())
                }));
        let opened = orchestrator
            .open_issue(issue(&["factory"], Some("with-key")))
            .await
            .expect("planned");
        assert_eq!(opened.run.stage, Stage::Plan);
        assert_eq!(opened.run.provider_kind, Some(ProviderKind::OpenAi));
        assert_eq!(opened.run.model.as_deref(), Some("gpt-test"));
        assert_eq!(
            opened.run.credential_source,
            Some(CredentialSource::Installation)
        );
        assert_eq!(
            opened.run.plan.as_ref().map(|plan| plan.model.as_str()),
            Some(STUB_MODEL)
        );
        let stored = orchestrator
            .get(opened.run.id)
            .await
            .expect("get")
            .expect("stored");
        let record = serde_json::json!({
            "stage": stored.stage.as_str(),
            "provider_kind": stored.provider_kind.map(|kind| kind.as_str()),
            "model": stored.model,
            "credential_source": stored.credential_source.map(|source| source.as_str()),
            "failure_reason": stored.failure_reason.map(|reason| reason.as_str()),
            "failure_comment": stored.failure_comment,
            "plan": stored.plan,
            "transitions": stored.history,
        });
        let rendered = format!("{record} {stored:?} {}", logs.lock().expect("log"));
        assert!(!rendered.contains(SENTINEL), "{rendered}");
        assert!(rendered.contains("installation"));
        assert!(rendered.contains("resolved llm credentials"));
    }

    #[tokio::test]
    async fn a_demo_key_can_plan_and_is_marked_on_the_run() {
        let orchestrator =
            Orchestrator::new(StubLlm::new(), DisabledSandbox, FactoryConfig::default())
                .with_credential_gate(gate(true, |name: &str| {
                    (name == DEMO_ENV_VAR).then(|| SENTINEL.to_owned())
                }));
        let opened = orchestrator
            .open_issue(issue(&["factory"], None))
            .await
            .expect("demo plan");
        assert_eq!(opened.run.stage, Stage::Plan);
        assert_eq!(opened.run.credential_source, Some(CredentialSource::Demo));
        assert!(!format!("{:?}", opened.run).contains(SENTINEL));
    }

    #[tokio::test]
    async fn an_unlabeled_issue_does_not_resolve_a_key() {
        let lookups = Arc::new(AtomicUsize::new(0));
        let lookups_for_gate = Arc::clone(&lookups);
        let orchestrator =
            Orchestrator::new(StubLlm::new(), DisabledSandbox, FactoryConfig::default())
                .with_credential_gate(gate(false, move |_name: &str| {
                    lookups_for_gate.fetch_add(1, Ordering::SeqCst);
                    Some(SENTINEL.to_owned())
                }));
        let opened = orchestrator
            .open_issue(issue(&["bug"], None))
            .await
            .expect("rejected");
        assert_eq!(opened.run.stage, Stage::Rejected);
        assert_eq!(lookups.load(Ordering::SeqCst), 0);
        assert!(!format!("{:?}", opened.run).contains(SENTINEL));
    }

    #[tokio::test]
    async fn a_provider_failure_after_a_resolved_key_stores_nothing_and_does_not_log_the_key() {
        let (_guard, logs) = capture_logs();
        let llm = CountingLlm {
            calls: AtomicUsize::new(0),
            fail: true,
            yield_before_count: false,
        };
        let orchestrator = Orchestrator::new(llm, DisabledSandbox, FactoryConfig::default())
            .with_credential_gate(gate(false, |name: &str| {
                (name == "FACTORY_LLM_KEY__ACME__OPENAI").then(|| SENTINEL.to_owned())
            }));
        let error = orchestrator
            .open_issue(issue(&["factory"], Some("boom-key")))
            .await
            .expect_err("provider");
        assert_eq!(error.to_string(), "model unavailable");
        assert!(!error.to_string().contains(SENTINEL));
        assert!(!logs.lock().expect("log").contains(SENTINEL));
        assert_eq!(orchestrator.run_count().await.expect("count"), 0);
    }
}
