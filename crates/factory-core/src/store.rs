//! Run persistence.
//!
//! [`RunStore`] is the port. [`MemoryStore`] keeps it in the process so tests
//! and `FACTORY_STORE=memory` need no database. Postgres lives in
//! `factory-store-pg` and stays out of this crate.
//!
//! A delivery is claimed with [`RunStore::reserve_delivery`] before any model
//! call. The Postgres primary key plus `INSERT ... ON CONFLICT DO NOTHING`
//! makes that claim atomic across processes. The in-memory map does the same
//! under its mutex, which is enough for one process.

use std::collections::HashMap;
use std::future::Future;
use std::sync::Mutex;

use uuid::Uuid;

use crate::domain::WorkflowRun;
use crate::workflow::{Event, TransitionError};

/// Failure from a [`RunStore`] call.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StoreError {
    /// No run has this id.
    #[error("run {id} not found")]
    NotFound {
        /// Missing run.
        id: Uuid,
    },
    /// `expected_version` did not match the stored revision, so the write was not applied.
    #[error("run {id} changed before version {expected_version} could be written")]
    Conflict {
        /// Run that was not written.
        id: Uuid,
        /// Version the caller expected to still be current.
        expected_version: i64,
    },
    /// The delivery id already belongs to a stored run.
    #[error("delivery {delivery_id} is already stored as run {run_id}")]
    DeliveryTaken {
        /// Delivery the caller tried to attach.
        delivery_id: String,
        /// Run that already owns the delivery.
        run_id: Uuid,
    },
    /// The state machine refused the event. The stored run is unchanged.
    #[error(transparent)]
    Transition(#[from] TransitionError),
    /// The backend failed. The message is safe to log and contains no connection URL.
    #[error("run store: {0}")]
    Backend(String),
}

/// Result of trying to claim a webhook delivery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeliveryReservation {
    /// This caller owns the delivery. It must store the run or release the claim.
    Reserved,
    /// Another caller owns the delivery and has not stored a run yet.
    InProgress,
    /// The delivery already has a stored run.
    Existing(Box<WorkflowRun>),
}

/// Persistence for runs and webhook deliveries.
///
/// `create_run`, `get`, `transition`, and `list` are the stored-run API.
/// `reserve_delivery` and `release_delivery` exist so two overlapping
/// deliveries cannot both call the model: the claim is taken before the
/// provider, and a provider failure gives the claim back.
pub trait RunStore: Send + Sync {
    /// Insert `run`.
    ///
    /// When `run` has a delivery id, a pending claim for that id is attached
    /// to the run. A claim that already points at another run returns
    /// [`StoreError::DeliveryTaken`] and leaves that run in place.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::DeliveryTaken`] when the delivery is already
    /// stored, or [`StoreError::Backend`] when the backend rejects the write.
    fn create_run(&self, run: &WorkflowRun) -> impl Future<Output = Result<(), StoreError>> + Send;

    /// Load one run.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::Backend`] when the backend cannot be read.
    /// A missing id is `Ok(None)`.
    fn get(&self, id: Uuid)
    -> impl Future<Output = Result<Option<WorkflowRun>, StoreError>> + Send;

    /// Apply `event` when the stored revision is still `expected_version`.
    ///
    /// The write is `UPDATE ... WHERE id = $1 AND version = $2`. A stale
    /// version returns [`StoreError::Conflict`] and does not change the row.
    /// An illegal event returns [`StoreError::Transition`] and does not
    /// change the row either.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::NotFound`], [`StoreError::Conflict`],
    /// [`StoreError::Transition`], or [`StoreError::Backend`].
    fn transition(
        &self,
        id: Uuid,
        expected_version: i64,
        event: Event,
    ) -> impl Future<Output = Result<WorkflowRun, StoreError>> + Send;

    /// Every stored run, newest `created_at` first, then `id` descending.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::Backend`] when the backend cannot be read.
    fn list(&self) -> impl Future<Output = Result<Vec<WorkflowRun>, StoreError>> + Send;

    /// Claim `delivery_id` before doing work that must happen once.
    ///
    /// `event` is the webhook name (`issues` for intake). Postgres stores it
    /// on the delivery row. A second caller sees [`DeliveryReservation::InProgress`]
    /// until the owner stores the run, then [`DeliveryReservation::Existing`].
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::Backend`] when the claim cannot be recorded.
    fn reserve_delivery(
        &self,
        delivery_id: &str,
        event: &str,
    ) -> impl Future<Output = Result<DeliveryReservation, StoreError>> + Send;

    /// Drop a claim that did not produce a run, so a later delivery can retry.
    ///
    /// A claim that already has a run is left alone.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::Backend`] when the backend cannot be updated.
    fn release_delivery(
        &self,
        delivery_id: &str,
    ) -> impl Future<Output = Result<(), StoreError>> + Send;

    /// The run stored for `delivery_id`, if the claim has been finished.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::Backend`] when the backend cannot be read.
    fn get_by_delivery(
        &self,
        delivery_id: &str,
    ) -> impl Future<Output = Result<Option<WorkflowRun>, StoreError>> + Send;
}

/// Process-local store.
///
/// The mutex covers the check-and-set of a delivery, so two tasks in this
/// process cannot both claim it. A second process needs Postgres.
#[derive(Debug, Default)]
pub struct MemoryStore {
    inner: Mutex<StoreInner>,
}

#[derive(Debug, Default)]
struct StoreInner {
    runs: HashMap<Uuid, WorkflowRun>,
    deliveries: HashMap<String, DeliverySlot>,
}

#[derive(Debug)]
enum DeliverySlot {
    Pending,
    Ready(Uuid),
}

impl MemoryStore {
    fn lock(&self) -> std::sync::MutexGuard<'_, StoreInner> {
        // A poisoned lock means a thread panicked while holding the map.
        // The data is still the map we want; dropping it would wedge the process.
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl RunStore for MemoryStore {
    async fn create_run(&self, run: &WorkflowRun) -> Result<(), StoreError> {
        let mut guard = self.lock();
        if guard.runs.contains_key(&run.id) {
            return Err(StoreError::Backend(format!(
                "run {} is already stored",
                run.id
            )));
        }
        if let Some(delivery_id) = run.delivery_id() {
            match guard.deliveries.get(delivery_id) {
                Some(DeliverySlot::Ready(existing)) if *existing != run.id => {
                    return Err(StoreError::DeliveryTaken {
                        delivery_id: delivery_id.to_owned(),
                        run_id: *existing,
                    });
                }
                Some(DeliverySlot::Pending | DeliverySlot::Ready(_)) | None => {
                    guard
                        .deliveries
                        .insert(delivery_id.to_owned(), DeliverySlot::Ready(run.id));
                }
            }
        }
        guard.runs.insert(run.id, run.clone());
        Ok(())
    }

    async fn get(&self, id: Uuid) -> Result<Option<WorkflowRun>, StoreError> {
        Ok(self.lock().runs.get(&id).cloned())
    }

    async fn transition(
        &self,
        id: Uuid,
        expected_version: i64,
        event: Event,
    ) -> Result<WorkflowRun, StoreError> {
        let mut guard = self.lock();
        let Some(stored) = guard.runs.get(&id).cloned() else {
            return Err(StoreError::NotFound { id });
        };
        if stored.version != expected_version {
            return Err(StoreError::Conflict {
                id,
                expected_version,
            });
        }
        let mut run = stored;
        run.apply(event)?;
        run.version = run.version.saturating_add(1);
        run.updated_at = crate::domain::utc_now();
        guard.runs.insert(id, run.clone());
        Ok(run)
    }

    async fn list(&self) -> Result<Vec<WorkflowRun>, StoreError> {
        let mut runs: Vec<WorkflowRun> = self.lock().runs.values().cloned().collect();
        runs.sort_by(|left, right| {
            right
                .created_at
                .cmp(&left.created_at)
                .then_with(|| right.id.cmp(&left.id))
        });
        Ok(runs)
    }

    async fn reserve_delivery(
        &self,
        delivery_id: &str,
        event: &str,
    ) -> Result<DeliveryReservation, StoreError> {
        // Postgres stores `event` on the delivery row. This map only needs the id.
        let _ = event;
        let mut guard = self.lock();
        match guard.deliveries.get(delivery_id) {
            Some(DeliverySlot::Pending) => Ok(DeliveryReservation::InProgress),
            Some(DeliverySlot::Ready(id)) => {
                let id = *id;
                let run = guard.runs.get(&id).cloned().ok_or_else(|| {
                    StoreError::Backend(format!(
                        "delivery {delivery_id} points at missing run {id}"
                    ))
                })?;
                Ok(DeliveryReservation::Existing(Box::new(run)))
            }
            None => {
                guard
                    .deliveries
                    .insert(delivery_id.to_owned(), DeliverySlot::Pending);
                Ok(DeliveryReservation::Reserved)
            }
        }
    }

    async fn release_delivery(&self, delivery_id: &str) -> Result<(), StoreError> {
        let mut guard = self.lock();
        if matches!(
            guard.deliveries.get(delivery_id),
            Some(DeliverySlot::Pending)
        ) {
            guard.deliveries.remove(delivery_id);
        }
        Ok(())
    }

    async fn get_by_delivery(&self, delivery_id: &str) -> Result<Option<WorkflowRun>, StoreError> {
        let guard = self.lock();
        let Some(DeliverySlot::Ready(id)) = guard.deliveries.get(delivery_id) else {
            return Ok(None);
        };
        Ok(guard.runs.get(id).cloned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{IssueIntake, Plan};
    use crate::workflow::Stage;

    fn issue(delivery_id: Option<&str>) -> IssueIntake {
        IssueIntake {
            repository: "acme/widget".to_owned(),
            number: 42,
            title: "Add a health endpoint".to_owned(),
            body: "Expose GET /health.".to_owned(),
            labels: vec!["factory".to_owned()],
            html_url: "https://github.com/acme/widget/issues/42".to_owned(),
            delivery_id: delivery_id.map(str::to_owned),
        }
    }

    fn planned(delivery_id: Option<&str>) -> WorkflowRun {
        let mut run = WorkflowRun::open(issue(delivery_id));
        run.apply(Event::Receive).expect("receive");
        run.apply(Event::Accept).expect("accept");
        let plan = Plan {
            summary: "Add a health endpoint".to_owned(),
            steps: vec!["Confirm acceptance criteria from the issue body.".to_owned()],
            model: "stub-planner-v0".to_owned(),
        };
        run.plan_hash = Some(plan.content_hash());
        run.plan = Some(plan);
        assert_eq!(run.stage, Stage::Plan);
        assert_eq!(run.version, 1);
        run
    }

    #[tokio::test]
    async fn create_get_and_list_round_trip() {
        let store = MemoryStore::default();
        let first = planned(None);
        let mut second = planned(None);
        second.created_at = first.created_at - chrono::Duration::seconds(5);
        second.updated_at = second.created_at;
        store.create_run(&first).await.expect("first");
        store.create_run(&second).await.expect("second");
        let loaded = store.get(first.id).await.expect("get").expect("present");
        assert_eq!(loaded, first);
        let listed = store.list().await.expect("list");
        assert_eq!(listed[0].id, first.id);
        assert_eq!(listed[1].id, second.id);
    }

    #[tokio::test]
    async fn a_stale_version_does_not_overwrite() {
        let store = MemoryStore::default();
        let run = planned(None);
        store.create_run(&run).await.expect("create");
        let moved = store
            .transition(run.id, run.version, Event::ApprovePlan)
            .await
            .expect("approve");
        assert_eq!(moved.stage, Stage::Implement);
        assert_eq!(moved.version, 2);

        let stale = store
            .transition(run.id, run.version, Event::Fail)
            .await
            .expect_err("stale");
        assert_eq!(
            stale,
            StoreError::Conflict {
                id: run.id,
                expected_version: run.version,
            }
        );
        let current = store.get(run.id).await.expect("get").expect("present");
        assert_eq!(current.stage, Stage::Implement);
        assert_eq!(current.version, 2);
        assert_eq!(current.history.len(), 3);
    }

    #[tokio::test]
    async fn an_illegal_event_leaves_the_revision_alone() {
        let store = MemoryStore::default();
        let run = planned(None);
        store.create_run(&run).await.expect("create");
        let error = store
            .transition(run.id, run.version, Event::Receive)
            .await
            .expect_err("illegal");
        assert!(matches!(error, StoreError::Transition(_)));
        let current = store.get(run.id).await.expect("get").expect("present");
        assert_eq!(current, run);
    }

    #[tokio::test]
    async fn reserve_is_single_flight_until_the_run_is_stored() {
        let store = MemoryStore::default();
        let first = store
            .reserve_delivery("same", "issues")
            .await
            .expect("claim");
        assert_eq!(first, DeliveryReservation::Reserved);
        let second = store
            .reserve_delivery("same", "issues")
            .await
            .expect("wait");
        assert_eq!(second, DeliveryReservation::InProgress);

        store.release_delivery("same").await.expect("release");
        let again = store
            .reserve_delivery("same", "issues")
            .await
            .expect("reclaim");
        assert_eq!(again, DeliveryReservation::Reserved);

        let run = planned(Some("same"));
        store.create_run(&run).await.expect("store");
        match store
            .reserve_delivery("same", "issues")
            .await
            .expect("done")
        {
            DeliveryReservation::Existing(existing) => assert_eq!(existing.id, run.id),
            other => panic!("expected the stored run, got {other:?}"),
        }
        let found = store
            .get_by_delivery("same")
            .await
            .expect("lookup")
            .expect("run");
        assert_eq!(found, run);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_reserves_have_one_winner() {
        let store = std::sync::Arc::new(MemoryStore::default());
        let mut tasks = Vec::with_capacity(50);
        for _ in 0..50 {
            let store = std::sync::Arc::clone(&store);
            tasks.push(tokio::spawn(async move {
                store
                    .reserve_delivery("same", "issues")
                    .await
                    .expect("reserve")
            }));
        }
        let mut reserved = 0;
        let mut waiting = 0;
        for task in tasks {
            match task.await.expect("join") {
                DeliveryReservation::Reserved => reserved += 1,
                DeliveryReservation::InProgress => waiting += 1,
                DeliveryReservation::Existing(_) => panic!("nothing was stored"),
            }
        }
        assert_eq!(reserved, 1);
        assert_eq!(waiting, 49);
    }
}
