//! Sandbox session lease.
//!
//! A heartbeat keeps the lease alive for the workspace lifetime. When the
//! heartbeat stops, the workspace is treated as gone. The caller prepares a
//! new one instead of reusing the old tree.

use std::time::{Duration, Instant};

use super::SandboxError;

/// How long a session may go without a heartbeat while idle.
pub const DEFAULT_LEASE_TTL: Duration = Duration::from_secs(90);

/// How often a live backend should call [`SandboxLease::beat`].
pub const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(30);

/// Deadline for one sandbox session.
#[derive(Debug, Clone)]
pub struct SandboxLease {
    ttl: Duration,
    deadline: Instant,
    dead: bool,
}

impl SandboxLease {
    /// Lease that expires `ttl` after `now` unless beaten.
    #[must_use]
    pub fn new(now: Instant, ttl: Duration) -> Self {
        Self {
            ttl,
            deadline: now + ttl,
            dead: false,
        }
    }

    /// Push the deadline out by the idle ttl.
    ///
    /// A dead lease stays dead. Prepare a new workspace instead.
    pub fn beat(&mut self, now: Instant) {
        if self.dead {
            return;
        }
        self.deadline = now + self.ttl;
    }

    /// Keep the lease alive at least through a command that lasts `hold`.
    ///
    /// The background heartbeat cannot always run while one exec is in
    /// flight. The exec still has to finish or fail before `hold` elapses,
    /// and a failed engine call must [`Self::kill`] the lease.
    pub fn hold(&mut self, now: Instant, hold: Duration) {
        if self.dead {
            return;
        }
        let until = now + hold;
        if until > self.deadline {
            self.deadline = until;
        }
    }

    /// The session is gone. Later heartbeats do not revive it.
    pub fn kill(&mut self) {
        self.dead = true;
    }

    /// Whether [`Self::kill`] or an expired poll has fired.
    #[must_use]
    pub fn is_dead(&self) -> bool {
        self.dead
    }

    /// Fail once `now` is past the deadline.
    ///
    /// # Errors
    ///
    /// Returns [`SandboxError::LeaseExpired`] when the lease is dead.
    pub fn poll(&mut self, now: Instant) -> Result<(), SandboxError> {
        if self.dead || now >= self.deadline {
            self.dead = true;
            return Err(SandboxError::LeaseExpired);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missed_heartbeat_expires_the_lease_until_restart() {
        let start = Instant::now();
        let mut lease = SandboxLease::new(start, Duration::from_millis(30));
        lease
            .poll(start + Duration::from_millis(10))
            .expect("fresh");
        lease.beat(start + Duration::from_millis(20));
        lease
            .poll(start + Duration::from_millis(40))
            .expect("heartbeat extended it");
        let expired = lease
            .poll(start + Duration::from_millis(60))
            .expect_err("idle past ttl");
        assert_eq!(expired.code(), "lease_expired");
        assert!(expired.to_string().contains("prepare a new workspace"));
        lease.beat(start + Duration::from_millis(70));
        assert!(lease.poll(start + Duration::from_millis(70)).is_err());
        let mut restarted =
            SandboxLease::new(start + Duration::from_millis(80), Duration::from_millis(30));
        restarted
            .poll(start + Duration::from_millis(90))
            .expect("a new workspace starts clean");
    }

    #[test]
    fn a_command_hold_covers_the_exec_and_a_failure_kills_the_lease() {
        let start = Instant::now();
        let mut lease = SandboxLease::new(start, Duration::from_millis(10));
        lease.hold(start, Duration::from_millis(100));
        lease.poll(start + Duration::from_millis(50)).expect("held");
        lease.kill();
        assert!(lease.is_dead());
        assert_eq!(
            lease
                .poll(start + Duration::from_millis(50))
                .expect_err("killed")
                .code(),
            "lease_expired"
        );
    }
}
