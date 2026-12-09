//! Run, issue, and plan types the workflow moves around.
//!
//! These are domain values, not HTTP bodies. `factory-server` maps them onto
//! the JSON API.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::config::RepoContext;
use crate::credentials::{CredentialSource, ProviderKind};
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

impl Plan {
    /// SHA-256 of this plan's canonical JSON, as 64 lowercase hex characters.
    ///
    /// The bytes are `serde_json`'s compact encoding in struct order
    /// (`summary`, `steps`, `model`). Approval can keep the digest and notice
    /// a changed plan. The digest is not a secret.
    #[must_use]
    pub fn content_hash(&self) -> String {
        use sha2::{Digest, Sha256};
        let json = serde_json::to_vec(self).expect("plan is a plain struct and serializes");
        hex_encode(Sha256::digest(json))
    }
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

    /// Parse [`Self::as_str`]. Unknown values return `None`.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "missing_trigger_label" => Some(Self::MissingTriggerLabel),
            _ => None,
        }
    }
}

impl std::fmt::Display for RejectionReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Why a run is [`crate::Stage::Failed`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureReason {
    /// No environment variable held a key for this installation and provider.
    MissingCredentials,
    /// The only key was the demo key, and the run tried to leave the plan stage.
    DemoCredentials,
}

impl FailureReason {
    /// Stable wire value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MissingCredentials => "missing_credentials",
            Self::DemoCredentials => "demo_credentials",
        }
    }

    /// Parse [`Self::as_str`]. Unknown values return `None`.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "missing_credentials" => Some(Self::MissingCredentials),
            "demo_credentials" => Some(Self::DemoCredentials),
            _ => None,
        }
    }
}

impl std::fmt::Display for FailureReason {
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
    /// Run id. New runs use time-ordered UUID v7.
    pub id: Uuid,
    /// Stage the run is in now.
    pub stage: Stage,
    /// Issue this run was opened from.
    pub issue: IssueIntake,
    /// Plan, once triage has accepted the issue.
    pub plan: Option<Plan>,
    /// [`Plan::content_hash`] of `plan`, when a plan is stored.
    pub plan_hash: Option<String>,
    /// Set when the run is [`Stage::Rejected`].
    pub rejection_reason: Option<RejectionReason>,
    /// Provider the run was configured with. Never a key.
    pub provider_kind: Option<ProviderKind>,
    /// Model id recorded for the run. The plan's own model id stays on [`Plan::model`].
    pub model: Option<String>,
    /// Which environment variable supplied the key, when one was resolved.
    pub credential_source: Option<CredentialSource>,
    /// Set when the run is [`Stage::Failed`] for a credential rule.
    pub failure_reason: Option<FailureReason>,
    /// One-line operator comment. Names an environment variable, never a key.
    pub failure_comment: Option<String>,
    /// Stored revision. Starts at 1. Each successful [`crate::RunStore::transition`] increments it.
    pub version: i64,
    /// Accepted transitions, oldest first.
    ///
    /// Kept on the run so `GET /v1/runs/{id}` is unchanged. The `run_events`
    /// table in a later issue replaces this list.
    pub history: Vec<Transition>,
    /// When the run was created, before any transition.
    pub created_at: DateTime<Utc>,
    /// When the run was last stored.
    pub updated_at: DateTime<Utc>,
    /// Resolved `.github/factory.yml`, plan-only mode, and `AGENTS.md` excerpt.
    pub repo: RepoContext,
}

impl WorkflowRun {
    /// Open a run in [`Stage::Intake`] with an empty history and version 1.
    #[must_use]
    pub fn open(issue: IssueIntake) -> Self {
        let now = utc_now();
        Self {
            id: Uuid::now_v7(),
            stage: Stage::Intake,
            issue,
            plan: None,
            plan_hash: None,
            rejection_reason: None,
            provider_kind: None,
            model: None,
            credential_source: None,
            failure_reason: None,
            failure_comment: None,
            version: 1,
            history: Vec::new(),
            created_at: now,
            updated_at: now,
            repo: RepoContext::default(),
        }
    }

    /// Webhook delivery id, if the caller supplied one.
    #[must_use]
    pub fn delivery_id(&self) -> Option<&str> {
        self.issue.delivery_id.as_deref()
    }
}

/// Current UTC time, truncated to microseconds.
///
/// Postgres `timestamptz` stores microseconds. Truncating on the way in lets a
/// value the app wrote compare equal to the value it reads back.
#[must_use]
pub fn utc_now() -> DateTime<Utc> {
    let now = Utc::now();
    DateTime::from_timestamp_micros(now.timestamp_micros()).unwrap_or(now)
}

fn hex_encode(bytes: impl AsRef<[u8]>) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let bytes = bytes.as_ref();
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_hash_is_the_sha256_of_the_canonical_json() {
        let plan = Plan {
            summary: "s".to_owned(),
            steps: vec!["a".to_owned()],
            model: "m".to_owned(),
        };
        assert_eq!(
            plan.content_hash(),
            "b412ebe662e042062825a009e924d5461671564b41bfd71266b40784bd16e857"
        );
    }

    #[test]
    fn rejection_reason_wire_value_round_trips() {
        let reason = RejectionReason::MissingTriggerLabel;
        assert_eq!(RejectionReason::parse(reason.as_str()), Some(reason));
        assert_eq!(RejectionReason::parse("nope"), None);
    }

    #[test]
    fn failure_reason_wire_value_round_trips() {
        for reason in [
            FailureReason::MissingCredentials,
            FailureReason::DemoCredentials,
        ] {
            assert_eq!(FailureReason::parse(reason.as_str()), Some(reason));
        }
        assert_eq!(FailureReason::parse("missing_trigger_label"), None);
    }
}
