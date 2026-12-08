//! Policy on top of the state machine.
//!
//! [`Orchestrator::open_issue`] is the end-to-end stub: receive the issue,
//! triage it by trigger label, and either reject it or ask the [`LlmProvider`]
//! for a plan. It does not run tools. [`Orchestrator::run_tool`] is the seam
//! the implement stage will use, and it is not mounted on the HTTP API.

use crate::domain::{IssueIntake, Plan, RejectionReason, WorkflowRun};
use crate::llm::{CompletionPurpose, CompletionRequest, LlmError, LlmProvider};
use crate::sandbox::{Sandbox, SandboxError, ToolOutput, ToolRequest};
use crate::store::MemoryStore;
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
/// `L` writes plan prose. `S` will run tools. Both are owned here so the
/// server wires them once and handlers stay free of globals.
pub struct Orchestrator<L, S> {
    llm: L,
    sandbox: S,
    store: MemoryStore,
    config: FactoryConfig,
}

impl<L, S> Orchestrator<L, S>
where
    L: LlmProvider,
    S: Sandbox,
{
    /// Build an engine with an empty in-memory store.
    #[must_use]
    pub fn new(llm: L, sandbox: S, config: FactoryConfig) -> Self {
        Self {
            llm,
            sandbox,
            store: MemoryStore::default(),
            config,
        }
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
    #[must_use]
    pub fn run_count(&self) -> usize {
        self.store.len()
    }

    /// Fetch a stored run.
    #[must_use]
    pub fn get(&self, id: uuid::Uuid) -> Option<WorkflowRun> {
        self.store.get(id)
    }

    /// Triage an issue and, when it carries the trigger label, plan it.
    ///
    /// A repeated `delivery_id` returns the stored run and does not call the
    /// model again. The model is not called for a rejected issue.
    ///
    /// # Errors
    ///
    /// Returns [`OrchestratorError::Transition`] if the machine refuses an
    /// event the policy applies, or [`OrchestratorError::Llm`] if the
    /// provider fails. A provider failure stores nothing.
    pub async fn open_issue(&self, issue: IssueIntake) -> Result<OpenedRun, OrchestratorError> {
        if let Some(delivery_id) = issue.delivery_id.as_deref() {
            if let Some(existing) = self.store.get_by_delivery(delivery_id) {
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
        }

        let mut run = WorkflowRun::open(issue);
        run.apply(Event::Receive)?;

        if !self.has_trigger(&run) {
            run.apply(Event::Reject)?;
            run.rejection_reason = Some(RejectionReason::MissingTriggerLabel);
            tracing::info!(run_id = %run.id, "rejected issue without trigger label");
            self.store.insert(run.clone());
            return Ok(OpenedRun { run, created: true });
        }

        run.apply(Event::Accept)?;
        let completion = self.llm.complete(&plan_request(&run)).await?;
        let plan = Plan {
            summary: completion.text,
            steps: SCAFFOLD_PLAN_STEPS
                .iter()
                .map(|step| (*step).to_owned())
                .collect(),
            model: completion.model,
        };
        tracing::info!(run_id = %run.id, model = %plan.model, stage = %Stage::Plan, "planned issue");
        run.plan = Some(plan);
        self.store.insert(run.clone());
        Ok(OpenedRun { run, created: true })
    }

    /// Delegate one tool command to the sandbox.
    ///
    /// The HTTP API does not call this. It exists so the implement stage has
    /// a typed seam and so tests can prove the default sandbox refuses work.
    ///
    /// # Errors
    ///
    /// Returns the sandbox error unchanged.
    pub async fn run_tool(&self, request: ToolRequest) -> Result<ToolOutput, SandboxError> {
        self.sandbox.run(request).await
    }

    fn has_trigger(&self, run: &WorkflowRun) -> bool {
        run.issue
            .labels
            .iter()
            .any(|label| label == &self.config.trigger_label)
    }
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
    CompletionRequest {
        purpose: CompletionPurpose::Plan,
        prompt: format!(
            "Plan GitHub issue #{number} in {repository}: {title}\nLabels: {labels}\nURL: {url}\n\n{body}",
            number = issue.number,
            repository = issue.repository,
            title = issue.title,
            body = issue.body,
        ),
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
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::llm::{Completion, LlmError, STUB_MODEL, StubLlm};
    use crate::sandbox::{DisabledSandbox, SandboxError};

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

    fn engine() -> Orchestrator<StubLlm, DisabledSandbox> {
        Orchestrator::new(StubLlm::new(), DisabledSandbox, FactoryConfig::default())
    }

    struct CountingLlm {
        calls: AtomicUsize,
        fail: bool,
    }

    impl LlmProvider for CountingLlm {
        async fn complete(&self, request: &CompletionRequest) -> Result<Completion, LlmError> {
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
        let stored = orchestrator.get(run.id).expect("stored");
        assert_eq!(stored, run);
        assert_eq!(orchestrator.run_count(), 1);
        assert_eq!(orchestrator.sandbox_name(), "disabled");
    }

    #[tokio::test]
    async fn missing_label_rejects_without_calling_the_model() {
        let llm = CountingLlm {
            calls: AtomicUsize::new(0),
            fail: false,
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
        assert_eq!(orchestrator.run_count(), 1);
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
        assert_eq!(orchestrator.run_count(), 2);
    }

    #[tokio::test]
    async fn a_provider_failure_stores_nothing() {
        let llm = CountingLlm {
            calls: AtomicUsize::new(0),
            fail: true,
        };
        let orchestrator = Orchestrator::new(llm, DisabledSandbox, FactoryConfig::default());
        let error = orchestrator
            .open_issue(issue(&["factory"], Some("boom")))
            .await
            .expect_err("provider fails");
        assert_eq!(error.to_string(), "model unavailable");
        assert_eq!(orchestrator.run_count(), 0);
        let replay = orchestrator
            .open_issue(issue(&["factory"], Some("boom")))
            .await
            .expect_err("still failing, nothing was stored");
        assert_eq!(replay.to_string(), "model unavailable");
        assert_eq!(orchestrator.llm.calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn run_tool_uses_the_sandbox_and_is_not_an_http_feature() {
        let orchestrator = engine();
        let error = orchestrator
            .run_tool(ToolRequest {
                program: "cargo".to_owned(),
                args: vec!["test".to_owned()],
            })
            .await
            .expect_err("default sandbox refuses");
        assert_eq!(
            error,
            SandboxError::Disabled {
                program: "cargo".to_owned()
            }
        );
    }
}
