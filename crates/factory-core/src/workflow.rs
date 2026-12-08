//! The SDLC state machine.
//!
//! [`transition`] is the whole machine: every stage and event is named, so
//! adding either one fails compilation until the new edge is decided.
//! [`WorkflowRun::apply`] records an accepted edge and otherwise leaves the
//! run unchanged.

use serde::{Deserialize, Serialize};

use crate::domain::{self, Transition, WorkflowRun};

/// Label that selects an issue for the factory when none is configured.
pub const DEFAULT_TRIGGER_LABEL: &str = "factory";

/// Where a run is in the SDLC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// The run exists and has not been triaged.
    Intake,
    /// Deciding whether the factory should take the issue.
    Triage,
    /// An implementation plan exists and is waiting for approval.
    Plan,
    /// Code changes are in progress.
    Implement,
    /// The change is being tested.
    Test,
    /// A pull request is open and under review.
    Review,
    /// The pull request was accepted.
    Done,
    /// Triage declined the issue.
    Rejected,
    /// The run stopped because a stage failed and will not retry.
    Failed,
}

impl Stage {
    /// Every stage, in lifecycle order.
    ///
    /// The Postgres `runs.stage` check lists these names. Adding a stage
    /// needs a migration as well as an arm in [`transition`].
    #[must_use]
    pub const fn all() -> [Self; 9] {
        [
            Self::Intake,
            Self::Triage,
            Self::Plan,
            Self::Implement,
            Self::Test,
            Self::Review,
            Self::Done,
            Self::Rejected,
            Self::Failed,
        ]
    }

    /// Wire and log name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Intake => "intake",
            Self::Triage => "triage",
            Self::Plan => "plan",
            Self::Implement => "implement",
            Self::Test => "test",
            Self::Review => "review",
            Self::Done => "done",
            Self::Rejected => "rejected",
            Self::Failed => "failed",
        }
    }

    /// Parse [`Self::as_str`]. Unknown values return `None`.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "intake" => Some(Self::Intake),
            "triage" => Some(Self::Triage),
            "plan" => Some(Self::Plan),
            "implement" => Some(Self::Implement),
            "test" => Some(Self::Test),
            "review" => Some(Self::Review),
            "done" => Some(Self::Done),
            "rejected" => Some(Self::Rejected),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }

    /// Done, rejected, and failed runs accept no further events.
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Done | Self::Rejected | Self::Failed)
    }
}

impl std::fmt::Display for Stage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Something that happened to a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    /// The issue was received and is ready to triage.
    Receive,
    /// Triage accepted the issue.
    Accept,
    /// Triage declined the issue.
    Reject,
    /// A human or policy approved the plan.
    ApprovePlan,
    /// Implementation finished and tests should start.
    StartTests,
    /// The test stage passed.
    TestsPassed,
    /// The test stage failed and implementation should resume.
    TestsFailed,
    /// Review accepted the pull request.
    Approve,
    /// Review asked for more code changes.
    RequestChanges,
    /// The current stage failed and the run cannot continue.
    Fail,
}

impl Event {
    /// Every event the machine knows.
    #[must_use]
    pub const fn all() -> [Self; 10] {
        [
            Self::Receive,
            Self::Accept,
            Self::Reject,
            Self::ApprovePlan,
            Self::StartTests,
            Self::TestsPassed,
            Self::TestsFailed,
            Self::Approve,
            Self::RequestChanges,
            Self::Fail,
        ]
    }

    /// Wire and log name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Receive => "receive",
            Self::Accept => "accept",
            Self::Reject => "reject",
            Self::ApprovePlan => "approve_plan",
            Self::StartTests => "start_tests",
            Self::TestsPassed => "tests_passed",
            Self::TestsFailed => "tests_failed",
            Self::Approve => "approve",
            Self::RequestChanges => "request_changes",
            Self::Fail => "fail",
        }
    }

    /// Parse [`Self::as_str`]. Unknown values return `None`.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "receive" => Some(Self::Receive),
            "accept" => Some(Self::Accept),
            "reject" => Some(Self::Reject),
            "approve_plan" => Some(Self::ApprovePlan),
            "start_tests" => Some(Self::StartTests),
            "tests_passed" => Some(Self::TestsPassed),
            "tests_failed" => Some(Self::TestsFailed),
            "approve" => Some(Self::Approve),
            "request_changes" => Some(Self::RequestChanges),
            "fail" => Some(Self::Fail),
            _ => None,
        }
    }
}

impl std::fmt::Display for Event {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The machine refused an event in the run's current stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("cannot apply {event} while the run is in {from}")]
pub struct TransitionError {
    /// Stage the run was in.
    pub from: Stage,
    /// Event that was refused.
    pub event: Event,
}

/// Next stage for `(from, event)`, or an error when the edge does not exist.
///
/// # Examples
///
/// ```
/// use factory_core::{transition, Event, Stage};
///
/// assert_eq!(
///     transition(Stage::Triage, Event::Accept).unwrap(),
///     Stage::Plan
/// );
/// assert!(transition(Stage::Done, Event::Fail).is_err());
/// ```
pub fn transition(from: Stage, event: Event) -> Result<Stage, TransitionError> {
    let illegal = |event| TransitionError { from, event };
    let next = match from {
        Stage::Intake => match event {
            Event::Receive => Stage::Triage,
            Event::Fail => Stage::Failed,
            Event::Accept
            | Event::Reject
            | Event::ApprovePlan
            | Event::StartTests
            | Event::TestsPassed
            | Event::TestsFailed
            | Event::Approve
            | Event::RequestChanges => return Err(illegal(event)),
        },
        Stage::Triage => match event {
            Event::Accept => Stage::Plan,
            Event::Reject => Stage::Rejected,
            Event::Fail => Stage::Failed,
            Event::Receive
            | Event::ApprovePlan
            | Event::StartTests
            | Event::TestsPassed
            | Event::TestsFailed
            | Event::Approve
            | Event::RequestChanges => return Err(illegal(event)),
        },
        Stage::Plan => match event {
            Event::ApprovePlan => Stage::Implement,
            Event::Fail => Stage::Failed,
            Event::Receive
            | Event::Accept
            | Event::Reject
            | Event::StartTests
            | Event::TestsPassed
            | Event::TestsFailed
            | Event::Approve
            | Event::RequestChanges => return Err(illegal(event)),
        },
        Stage::Implement => match event {
            Event::StartTests => Stage::Test,
            Event::Fail => Stage::Failed,
            Event::Receive
            | Event::Accept
            | Event::Reject
            | Event::ApprovePlan
            | Event::TestsPassed
            | Event::TestsFailed
            | Event::Approve
            | Event::RequestChanges => return Err(illegal(event)),
        },
        Stage::Test => match event {
            Event::TestsPassed => Stage::Review,
            Event::TestsFailed => Stage::Implement,
            Event::Fail => Stage::Failed,
            Event::Receive
            | Event::Accept
            | Event::Reject
            | Event::ApprovePlan
            | Event::StartTests
            | Event::Approve
            | Event::RequestChanges => return Err(illegal(event)),
        },
        Stage::Review => match event {
            Event::Approve => Stage::Done,
            Event::RequestChanges => Stage::Implement,
            Event::Fail => Stage::Failed,
            Event::Receive
            | Event::Accept
            | Event::Reject
            | Event::ApprovePlan
            | Event::StartTests
            | Event::TestsPassed
            | Event::TestsFailed => return Err(illegal(event)),
        },
        Stage::Done | Stage::Rejected | Stage::Failed => return Err(illegal(event)),
    };
    Ok(next)
}

impl WorkflowRun {
    /// Apply `event` and append it to the history.
    ///
    /// On an illegal event the stage and history stay as they were.
    ///
    /// # Errors
    ///
    /// Returns [`TransitionError`] when [`transition`] refuses the event.
    pub fn apply(&mut self, event: Event) -> Result<(), TransitionError> {
        let next = transition(self.stage, event)?;
        self.history.push(Transition {
            from: self.stage,
            to: next,
            event,
            at: domain::utc_now(),
        });
        self.stage = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::IssueIntake;

    fn sample_issue() -> IssueIntake {
        IssueIntake {
            repository: "acme/widget".to_owned(),
            number: 42,
            title: "Add a health endpoint".to_owned(),
            body: "Expose GET /health.".to_owned(),
            labels: vec!["factory".to_owned()],
            html_url: "https://github.com/acme/widget/issues/42".to_owned(),
            delivery_id: None,
        }
    }

    #[test]
    fn legal_edges_match_the_sdlc() {
        let cases = [
            (Stage::Intake, Event::Receive, Stage::Triage),
            (Stage::Intake, Event::Fail, Stage::Failed),
            (Stage::Triage, Event::Accept, Stage::Plan),
            (Stage::Triage, Event::Reject, Stage::Rejected),
            (Stage::Triage, Event::Fail, Stage::Failed),
            (Stage::Plan, Event::ApprovePlan, Stage::Implement),
            (Stage::Plan, Event::Fail, Stage::Failed),
            (Stage::Implement, Event::StartTests, Stage::Test),
            (Stage::Implement, Event::Fail, Stage::Failed),
            (Stage::Test, Event::TestsPassed, Stage::Review),
            (Stage::Test, Event::TestsFailed, Stage::Implement),
            (Stage::Test, Event::Fail, Stage::Failed),
            (Stage::Review, Event::Approve, Stage::Done),
            (Stage::Review, Event::RequestChanges, Stage::Implement),
            (Stage::Review, Event::Fail, Stage::Failed),
        ];
        for (from, event, to) in cases {
            assert_eq!(
                transition(from, event).unwrap_or_else(|error| panic!("{error}")),
                to,
                "{event} from {from}"
            );
        }
    }

    #[test]
    fn illegal_edges_are_refused() {
        let cases = [
            (Stage::Intake, Event::Accept),
            (Stage::Plan, Event::Receive),
            (Stage::Implement, Event::Approve),
            (Stage::Test, Event::ApprovePlan),
            (Stage::Done, Event::Fail),
            (Stage::Rejected, Event::Accept),
            (Stage::Failed, Event::Receive),
            (Stage::Review, Event::TestsPassed),
        ];
        for (from, event) in cases {
            let error = transition(from, event).expect_err("edge should be illegal");
            assert_eq!(error.from, from);
            assert_eq!(error.event, event);
        }
    }

    #[test]
    fn every_non_terminal_stage_can_fail_and_terminal_stages_cannot() {
        for stage in Stage::all() {
            let result = transition(stage, Event::Fail);
            if stage.is_terminal() {
                assert!(result.is_err(), "{stage} should refuse fail");
            } else {
                assert_eq!(
                    result.unwrap_or_else(|error| panic!("{error}")),
                    Stage::Failed
                );
            }
        }
    }

    #[test]
    fn stage_and_event_wire_names_round_trip() {
        for stage in Stage::all() {
            let json = serde_json::to_string(&stage).expect("serialize stage");
            assert_eq!(json, format!("\"{}\"", stage.as_str()));
            let parsed: Stage = serde_json::from_str(&json).expect("deserialize stage");
            assert_eq!(parsed, stage);
            assert_eq!(Stage::parse(stage.as_str()), Some(stage));
        }
        for event in Event::all() {
            let json = serde_json::to_string(&event).expect("serialize event");
            assert_eq!(json, format!("\"{}\"", event.as_str()));
            let parsed: Event = serde_json::from_str(&json).expect("deserialize event");
            assert_eq!(parsed, event);
            assert_eq!(Event::parse(event.as_str()), Some(event));
        }
        assert_eq!(Stage::parse("nope"), None);
        assert_eq!(Event::parse("nope"), None);
    }

    #[test]
    fn refused_event_does_not_change_the_run() {
        let mut run = WorkflowRun::open(sample_issue());
        let error = run
            .apply(Event::Approve)
            .expect_err("approve is illegal in intake");
        assert_eq!(error.from, Stage::Intake);
        assert_eq!(run.stage, Stage::Intake);
        assert!(run.history.is_empty());
    }

    #[test]
    fn apply_records_history_in_order() {
        let mut run = WorkflowRun::open(sample_issue());
        run.apply(Event::Receive).expect("receive");
        run.apply(Event::Accept).expect("accept");
        assert_eq!(run.stage, Stage::Plan);
        assert_eq!(run.history.len(), 2);
        assert_eq!(run.history[0].from, Stage::Intake);
        assert_eq!(run.history[0].to, Stage::Triage);
        assert_eq!(run.history[0].event, Event::Receive);
        assert_eq!(run.history[1].from, Stage::Triage);
        assert_eq!(run.history[1].to, Stage::Plan);
        assert_eq!(run.history[1].event, Event::Accept);
        assert!(run.history[0].at <= run.history[1].at);
    }
}
