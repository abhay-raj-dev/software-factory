//! In-memory run store.
//!
//! The process is the database. A restart drops every run. Delivery ids are
//! remembered so a retried webhook can find the run it already created.
//!
//! Check-then-insert is best-effort. Two overlapping requests with the same
//! delivery id can both miss the map and both insert; a single-flight lock
//! is a later milestone. The GitHub App path is synchronous and retries are
//! sequential, which is the case this map is for.

use std::collections::HashMap;
use std::sync::Mutex;

use uuid::Uuid;

use crate::domain::WorkflowRun;

#[derive(Debug, Default)]
pub struct MemoryStore {
    inner: Mutex<StoreInner>,
}

#[derive(Debug, Default)]
struct StoreInner {
    runs: HashMap<Uuid, WorkflowRun>,
    by_delivery: HashMap<String, Uuid>,
}

impl MemoryStore {
    pub fn insert(&self, run: WorkflowRun) {
        let mut guard = self.lock();
        if let Some(delivery_id) = run.delivery_id().map(str::to_owned) {
            guard.by_delivery.insert(delivery_id, run.id);
        }
        guard.runs.insert(run.id, run);
    }

    pub fn get(&self, id: Uuid) -> Option<WorkflowRun> {
        self.lock().runs.get(&id).cloned()
    }

    pub fn get_by_delivery(&self, delivery_id: &str) -> Option<WorkflowRun> {
        let guard = self.lock();
        let id = *guard.by_delivery.get(delivery_id)?;
        guard.runs.get(&id).cloned()
    }

    pub fn len(&self) -> usize {
        self.lock().runs.len()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, StoreInner> {
        // A poisoned lock means a thread panicked while holding the map.
        // The data is still the map we want; dropping it would wedge the process.
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}
