//! Argv requests, resource limits, and in-process deadlines.
//!
//! CPU and memory limits are recorded for the engine container and for a
//! later backend. Dagger's public `withExec` has no per-exec cgroup argument,
//! so v1 does not pretend to apply them inside the call.

use std::future::Future;
use std::time::{Duration, Instant};

use super::SandboxError;

/// Default per-command deadline.
pub const DEFAULT_COMMAND_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// Default deadline for a whole workspace, measured from prepare.
pub const DEFAULT_RUN_TIMEOUT: Duration = Duration::from_secs(45 * 60);

/// CPU and memory the caller asked for.
///
/// `None` means the engine container's cgroup is the only cap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ResourceLimits {
    /// CPU cap in millicores (1000 = one core).
    pub cpu_millicores: Option<u32>,
    /// Memory cap in bytes.
    pub memory_bytes: Option<u64>,
}

/// Whether this command is expected to open outbound connections.
///
/// [`Denied`](NetworkPolicy::Denied) records that the command was given no
/// host list. Dagger cannot turn the network off per exec, so the host
/// firewall is what actually drops traffic. [`Allowlist`](NetworkPolicy::Allowlist)
/// is checked against the deployment allowlist before the exec starts.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum NetworkPolicy {
    /// No hosts requested.
    #[default]
    Denied,
    /// Hosts the command may contact. Each one must be on the deployment list.
    Allowlist(Vec<String>),
}

impl NetworkPolicy {
    /// Short label for the command log.
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::Denied => "denied".to_owned(),
            Self::Allowlist(hosts) => format!("allowlist:{}", hosts.join(",")),
        }
    }
}

/// Flags every Dagger exec must set.
///
/// The public API defaults `disableDaggerInDagger` to false, which lets the
/// command dial the engine. These values flip that off and refuse root
/// capabilities.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecHardening {
    /// Command cannot dial the Dagger API.
    pub disable_dagger_in_dagger: bool,
    /// Command does not receive full root capabilities.
    pub insecure_root_capabilities: bool,
    /// Deprecated nesting switch. Kept off.
    pub experimental_privileged_nesting: bool,
    /// Image user. Never root.
    pub user: String,
}

impl ExecHardening {
    /// Hardening for `user`, or an error when `user` is root.
    ///
    /// # Errors
    ///
    /// Returns [`SandboxError::RootUser`] for an empty name, `root`, or `0`.
    pub fn enforced(user: impl Into<String>) -> Result<Self, SandboxError> {
        let user = user.into();
        if user.is_empty() || user.eq_ignore_ascii_case("root") || user == "0" {
            return Err(SandboxError::RootUser { user });
        }
        Ok(Self {
            disable_dagger_in_dagger: true,
            insecure_root_capabilities: false,
            experimental_privileged_nesting: false,
            user,
        })
    }
}

/// Image the workspace is created from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageSpec {
    /// Registry reference, for example `alpine:3.20`.
    pub reference: String,
    /// Non-root user inside the image.
    pub user: String,
}

impl ImageSpec {
    /// `reference` running as `nobody`.
    #[must_use]
    pub fn new(reference: impl Into<String>) -> Self {
        Self {
            reference: reference.into(),
            user: "nobody".to_owned(),
        }
    }

    /// Hardening derived from [`Self::user`].
    ///
    /// # Errors
    ///
    /// Returns [`SandboxError::RootUser`] when the user is root.
    pub fn hardening(&self) -> Result<ExecHardening, SandboxError> {
        ExecHardening::enforced(&self.user)
    }
}

/// One argv command.
///
/// This is not a shell string. A shell is only constructed by
/// [`ToolRequest::shell`], and only when the script is on the allow-list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolRequest {
    /// `argv[0]` is the program. Later entries are arguments.
    pub argv: Vec<String>,
    /// Deadline for this command, capped by the run budget.
    pub timeout: Duration,
    /// Recorded limits. See [`ResourceLimits`].
    pub limits: ResourceLimits,
    /// Network intent. See [`NetworkPolicy`].
    pub network: NetworkPolicy,
}

impl ToolRequest {
    /// Argv command with the default timeout, no host list, and no extra limits.
    #[must_use]
    pub fn argv(argv: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            argv: argv.into_iter().map(Into::into).collect(),
            timeout: DEFAULT_COMMAND_TIMEOUT,
            limits: ResourceLimits::default(),
            network: NetworkPolicy::Denied,
        }
    }

    /// `/bin/sh -c script`, only when `allowlist` contains `script` exactly.
    ///
    /// # Errors
    ///
    /// Returns [`SandboxError::CommandRejected`] when the script is not listed.
    pub fn shell(
        script: impl Into<String>,
        allowlist: &super::ShellAllowlist,
    ) -> Result<Self, SandboxError> {
        let script = script.into();
        if script.is_empty() || !allowlist.permits(&script) {
            return Err(SandboxError::CommandRejected {
                reason: "shell string is not on the allow-list".to_owned(),
            });
        }
        Ok(Self::argv([
            String::from("/bin/sh"),
            String::from("-c"),
            script,
        ]))
    }

    /// `argv[0]`, or empty when argv is empty.
    #[must_use]
    pub fn program(&self) -> &str {
        self.argv.first().map(String::as_str).unwrap_or("")
    }

    /// Replace the command timeout.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Replace the recorded limits.
    #[must_use]
    pub fn with_limits(mut self, limits: ResourceLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Replace the network intent.
    #[must_use]
    pub fn with_network(mut self, network: NetworkPolicy) -> Self {
        self.network = network;
        self
    }
}

/// Run-level deadline, measured from workspace prepare.
#[derive(Debug, Clone, Copy)]
pub struct RunClock {
    started: Instant,
    run_timeout: Duration,
}

impl RunClock {
    /// Clock that expires `run_timeout` after `now`.
    #[must_use]
    pub fn new(now: Instant, run_timeout: Duration) -> Self {
        Self {
            started: now,
            run_timeout,
        }
    }

    /// `min(requested, time left in the run)`.
    ///
    /// # Errors
    ///
    /// Returns [`SandboxError::Timeout`] when the run or the request has no
    /// time left.
    pub fn effective(&self, requested: Duration, now: Instant) -> Result<Duration, SandboxError> {
        if requested.is_zero() {
            return Err(SandboxError::Timeout { limit: requested });
        }
        let elapsed = now.saturating_duration_since(self.started);
        if elapsed >= self.run_timeout {
            return Err(SandboxError::Timeout {
                limit: self.run_timeout,
            });
        }
        Ok(requested.min(self.run_timeout - elapsed))
    }
}

/// Run `future` until `timeout`, then drop it and report `timeout`.
///
/// Dropping the future is the kill switch for an in-process wait. The Dagger
/// backend wraps the engine call in this so a cancelled query stops the exec.
///
/// # Errors
///
/// Returns [`SandboxError::Timeout`] when `timeout` elapses first.
pub async fn run_bounded<T>(
    timeout: Duration,
    future: impl Future<Output = T>,
) -> Result<T, SandboxError> {
    match tokio::time::timeout(timeout, future).await {
        Ok(value) => Ok(value),
        Err(_elapsed) => Err(SandboxError::Timeout { limit: timeout }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sandbox::ShellAllowlist;

    #[test]
    fn shell_strings_require_an_allow_list_entry() {
        let allow = ShellAllowlist::new(["cargo test --workspace"]);
        let denied = ToolRequest::shell("rm -rf /", &allow).expect_err("not listed");
        assert_eq!(denied.code(), "command_rejected");
        let allowed = ToolRequest::shell("cargo test --workspace", &allow).expect("listed");
        assert_eq!(
            allowed.argv,
            vec![
                "/bin/sh".to_owned(),
                "-c".to_owned(),
                "cargo test --workspace".to_owned()
            ]
        );
        assert_eq!(allowed.timeout, DEFAULT_COMMAND_TIMEOUT);
        assert_eq!(allowed.network, NetworkPolicy::Denied);
    }

    #[test]
    fn argv_stays_a_vector() {
        let request = ToolRequest::argv(["cargo", "test"])
            .with_timeout(Duration::from_secs(4))
            .with_network(NetworkPolicy::Allowlist(vec!["crates.io".to_owned()]))
            .with_limits(ResourceLimits {
                cpu_millicores: Some(250),
                memory_bytes: Some(1024),
            });
        assert_eq!(request.program(), "cargo");
        assert_eq!(request.argv, vec!["cargo".to_owned(), "test".to_owned()]);
        assert_eq!(request.limits.cpu_millicores, Some(250));
        assert_eq!(request.network.label(), "allowlist:crates.io");
    }

    #[test]
    fn root_is_not_an_image_user() {
        let error = ImageSpec {
            reference: "alpine:3.20".to_owned(),
            user: "root".to_owned(),
        }
        .hardening()
        .expect_err("root");
        assert_eq!(error.code(), "root_user");
        let hardening = ExecHardening::enforced("nobody").expect("nobody");
        assert!(hardening.disable_dagger_in_dagger);
        assert!(!hardening.insecure_root_capabilities);
        assert!(!hardening.experimental_privileged_nesting);
        assert_eq!(hardening.user, "nobody");
    }

    #[test]
    fn the_run_clock_caps_the_command_timeout() {
        let start = Instant::now();
        let clock = RunClock::new(start, Duration::from_secs(10));
        let capped = clock
            .effective(Duration::from_secs(30), start + Duration::from_secs(8))
            .expect("time left");
        assert_eq!(capped, Duration::from_secs(2));
        let expired = clock
            .effective(Duration::from_secs(30), start + Duration::from_secs(10))
            .expect_err("run budget");
        assert_eq!(expired.code(), "timeout");
        let zero = clock.effective(Duration::ZERO, start).expect_err("zero");
        assert_eq!(zero.code(), "timeout");
    }
}
