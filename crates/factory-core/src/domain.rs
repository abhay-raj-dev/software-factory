//! Run, issue, and plan types the workflow moves around.
//!
//! These are domain values, not HTTP bodies. `factory-server` maps them onto
//! the JSON API.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::workflow::{Event, Stage};

/// A GitHub issue as the factory received it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueIntake {
    /// `owner/name`.
    pub repository: String,
    /// GitHub issue number. Always greater than zero at the HTTP boundary.
    pub number: u64,
    /// Issue title.
    pub title: String,
    /// Issue body. Empty when GitHub sends `null`.
    pub body: String,
    /// Label names currently on the issue.
    pub labels: Vec<String>,
    /// Browser URL of the issue. Empty when the caller has none.
    pub html_url: String,
    /// Webhook delivery id. When set, a second intake with the same id
    /// returns the original run instead of planning again.
    pub delivery_id: Option<String>,
}

/// Placeholder or model-authored implementation plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    /// Prose summary. The scaffold's stub model writes this.
    pub summary: String,
    /// Ordered steps. The scaffold uses a fixed pipeline; a later planner
    /// will emit these from the model.
    pub steps: Vec<String>,
    /// Provider model id that produced `summary`.
    pub model: String,
}

/// Why triage refused to plan an issue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RejectionReason {
    /// The trigger label (default `factory`) was not on the issue.
    MissingTriggerLabel,
}

impl RejectionReason {
    /// Stable wire value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MissingTriggerLabel => "missing_trigger_label",
        }
    }
}

impl std::fmt::Display for RejectionReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One accepted move in a run's history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Transition {
    /// Stage before the event.
    pub from: Stage,
    /// Stage after the event.
    pub to: Stage,
    /// Event that was applied.
    pub event: Event,
    /// When the transition was recorded.
    pub at: DateTime<Utc>,
}

/// One factory attempt to take an issue through the SDLC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowRun {
    /// Run id.
    pub id: Uuid,
    /// Stage the run is in now.
    pub stage: Stage,
    /// Issue this run was opened from.
    pub issue: IssueIntake,
    /// Plan, once triage has accepted the issue.
    pub plan: Option<Plan>,
    /// Set when the run is [`Stage::Rejected`].
    pub rejection_reason: Option<RejectionReason>,
    /// Accepted transitions, oldest first.
    pub history: Vec<Transition>,
    /// When the run was created, before any transition.
    pub created_at: DateTime<Utc>,
}

impl WorkflowRun {
    /// Open a run in [`Stage::Intake`] with an empty history.
    #[must_use]
    pub fn open(issue: IssueIntake) -> Self {
        Self {
            id: Uuid::new_v4(),
            stage: Stage::Intake,
            issue,
            plan: None,
            rejection_reason: None,
            history: Vec::new(),
            created_at: Utc::now(),
        }
    }

    /// Webhook delivery id, if the caller supplied one.
    #[must_use]
    pub fn delivery_id(&self) -> Option<&str> {
        self.issue.delivery_id.as_deref()
    }
}
