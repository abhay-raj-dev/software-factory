//! Tool sandbox port.
//!
//! [`Sandbox::prepare`] loads a source snapshot into a workspace.
//! [`Sandbox::exec`] runs an argv command inside it. [`DisabledSandbox`]
//! refuses every operation. The HTTP API does not expose this trait; only
//! in-process orchestrator code can ask.
//!
//! The Dagger backend is `factory-sandbox-dagger`. CPU, memory, and egress
//! are properties of the engine container and the host firewall. This module
//! records the requested limits, enforces the timeout in-process, and refuses
//! hosts that are outside the deployment allowlist.

mod egress;
mod lease;
mod policy;
mod request;
mod source;
mod tree;

pub use egress::{EgressAllowlist, authorize_network, render_nftables};
pub use lease::{DEFAULT_LEASE_TTL, HEARTBEAT_INTERVAL, SandboxLease};
pub use policy::{CommandPolicy, ShellAllowlist, authorize_argv};
pub use request::{
    DEFAULT_COMMAND_TIMEOUT, DEFAULT_RUN_TIMEOUT, ExecHardening, ImageSpec, NetworkPolicy,
    ResourceLimits, RunClock, ToolRequest, run_bounded,
};
pub use source::{SourceSnapshot, scrub_env, secret_env_key};
pub use tree::PreparedTree;

use std::time::Duration;

/// Identifier of one prepared workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WorkspaceId(uuid::Uuid);

impl WorkspaceId {
    /// New random id.
    #[must_use]
    pub fn new() -> Self {
        Self(uuid::Uuid::new_v4())
    }

    /// Stable string form.
    #[must_use]
    pub fn as_string(self) -> String {
        self.0.to_string()
    }
}

impl Default for WorkspaceId {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Display for WorkspaceId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Result of a sandbox command that was allowed to finish.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolOutput {
    /// Process exit code. A non-zero code is still a finished command.
    pub exit_code: i32,
    /// Standard output, lossy UTF-8, truncated to [`MAX_OUTPUT_BYTES`].
    pub stdout: String,
    /// Standard error, same truncation rules as `stdout`.
    pub stderr: String,
    /// True when `stdout` or `stderr` was cut to [`MAX_OUTPUT_BYTES`].
    pub truncated: bool,
}

/// Maximum bytes kept from one stream. The event log (#4) can store this
/// flag later; the sandbox does not write that log.
pub const MAX_OUTPUT_BYTES: usize = 64 * 1024;

/// Keep at most [`MAX_OUTPUT_BYTES`], on a char boundary.
#[must_use]
pub fn truncate_output(text: &str) -> (String, bool) {
    if text.len() <= MAX_OUTPUT_BYTES {
        return (text.to_owned(), false);
    }
    let mut end = MAX_OUTPUT_BYTES;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    (text[..end].to_owned(), true)
}

/// Apply [`truncate_output`] to both streams.
#[must_use]
pub fn truncate_streams(stdout: &str, stderr: &str) -> (String, String, bool) {
    let (stdout, out_cut) = truncate_output(stdout);
    let (stderr, err_cut) = truncate_output(stderr);
    (stdout, stderr, out_cut || err_cut)
}

/// What happened to one command, for the log line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandRecord {
    /// Image identity the exec ran against. A digest when the engine
    /// resolved one, otherwise the image reference.
    pub image_digest: String,
    /// `denied` or `allowlist:<hosts>`.
    pub network_policy: String,
    /// Set when the process exited. Empty on timeout.
    pub exit_code: Option<i32>,
    /// Timeout that was armed for this command.
    pub timeout: Duration,
    /// `exited`, `timeout`, or `security_denied`.
    pub status: &'static str,
    /// Argv that was authorized.
    pub argv: Vec<String>,
    /// Limits requested by the caller. The Dagger API does not apply them
    /// per exec; the engine container cgroup does.
    pub limits: ResourceLimits,
}

impl CommandRecord {
    /// Write one info event. Fields are the support record for a command.
    pub fn emit(&self) {
        tracing::info!(
            target: "factory_sandbox::command",
            image_digest = %self.image_digest,
            network_policy = %self.network_policy,
            exit_code = self.exit_code.map(|code| code.to_string()).unwrap_or_default(),
            timeout_ms = self.timeout.as_millis() as u64,
            status = self.status,
            cpu_millicores = self.limits.cpu_millicores.unwrap_or(0),
            memory_bytes = self.limits.memory_bytes.unwrap_or(0),
            argv = %self.argv.join("\u{1f}"),
            "sandbox command"
        );
    }
}

/// The sandbox refused or failed the command.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SandboxError {
    /// This build of the factory does not execute tools.
    #[error("tool sandbox is disabled and refused to run `{program}`")]
    Disabled {
        /// Program or operation that was refused.
        program: String,
    },
    /// The backend does not implement this operation.
    #[error("sandbox operation `{operation}` is not implemented")]
    Unsupported {
        /// Trait method name.
        operation: &'static str,
    },
    /// Argv or shell string failed the command policy.
    #[error("command rejected: {reason}")]
    CommandRejected {
        /// Why the argv was refused.
        reason: String,
    },
    /// A host is outside the deployment egress allowlist.
    #[error("security_denied: host `{host}` is not on the egress allowlist")]
    SecurityDenied {
        /// Host that was blocked.
        host: String,
    },
    /// The command or the run exceeded its deadline.
    #[error("timeout")]
    Timeout {
        /// Deadline that fired.
        limit: Duration,
    },
    /// The session heartbeat stopped. The caller prepares a new workspace.
    #[error("lease_expired: sandbox is gone; prepare a new workspace")]
    LeaseExpired,
    /// `run` was used where a workspace is required.
    #[error("prepare a workspace before running commands")]
    WorkspaceRequired,
    /// The image user would be root.
    #[error("image user `{user}` is not allowed")]
    RootUser {
        /// Rejected user name.
        user: String,
    },
    /// A workspace path escapes the tree or names a credential file.
    #[error("path `{path}` is not allowed in the workspace")]
    InvalidPath {
        /// Path the caller passed.
        path: String,
    },
    /// `read_file` did not find the path.
    #[error("workspace file `{path}` was not found")]
    NotFound {
        /// Missing relative path.
        path: String,
    },
    /// The snapshot is larger than the import cap.
    #[error("sandbox source is too large")]
    SourceTooLarge,
    /// The engine call failed. The message has session tokens stripped.
    #[error("sandbox engine error: {message}")]
    Engine {
        /// Scrubbed engine message.
        message: String,
    },
}

impl SandboxError {
    /// Stable status string. Timeouts report `timeout`. Blocked hosts
    /// report `security_denied`.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Disabled { .. } => "disabled",
            Self::Unsupported { .. } => "unsupported",
            Self::CommandRejected { .. } => "command_rejected",
            Self::SecurityDenied { .. } => "security_denied",
            Self::Timeout { .. } => "timeout",
            Self::LeaseExpired => "lease_expired",
            Self::WorkspaceRequired => "workspace_required",
            Self::RootUser { .. } => "root_user",
            Self::InvalidPath { .. } => "invalid_path",
            Self::NotFound { .. } => "not_found",
            Self::SourceTooLarge => "source_too_large",
            Self::Engine { .. } => "engine",
        }
    }

    /// Unsupported default for trait methods a backend did not override.
    #[must_use]
    pub fn unsupported(operation: &'static str) -> Self {
        Self::Unsupported { operation }
    }
}

/// Remove session tokens from an engine error before it is stored or logged.
#[must_use]
pub fn scrub_engine_message(message: &str) -> String {
    let mut cleaned = message.to_owned();
    for key in ["DAGGER_SESSION_TOKEN", "DAGGER_SESSION_PORT"] {
        if let Ok(value) = std::env::var(key)
            && !value.is_empty()
        {
            cleaned = cleaned.replace(&value, "[redacted]");
        }
    }
    cleaned
}

/// Isolated place to run tools for one run.
///
/// Implementations must not execute commands on the factory host.
/// [`DisabledSandbox`] is the safe default until a backend is wired.
pub trait Sandbox: Send + Sync {
    /// Short name for logs.
    fn name(&self) -> &'static str;

    /// Run one command without a workspace.
    ///
    /// Backends that import source in [`Self::prepare`] should refuse this
    /// and require a workspace, so a caller cannot skip credential stripping.
    ///
    /// # Errors
    ///
    /// Returns [`SandboxError`] when the command cannot be run.
    fn run(
        &self,
        request: ToolRequest,
    ) -> impl std::future::Future<Output = Result<ToolOutput, SandboxError>> + Send;

    /// Import `source` into a new workspace based on `image`.
    ///
    /// # Errors
    ///
    /// Returns [`SandboxError`] when the snapshot or the image user is refused.
    fn prepare(
        &self,
        source: SourceSnapshot,
        image: ImageSpec,
    ) -> impl std::future::Future<Output = Result<WorkspaceId, SandboxError>> + Send {
        let _ = (source, image);
        async { Err(SandboxError::unsupported("prepare")) }
    }

    /// Run `request` in `workspace`.
    ///
    /// # Errors
    ///
    /// Returns [`SandboxError`] when policy, the allowlist, the lease, or
    /// the engine refuses the command. A non-zero exit code is
    /// [`Ok`](ToolOutput), not an error.
    fn exec(
        &self,
        workspace: WorkspaceId,
        request: ToolRequest,
    ) -> impl std::future::Future<Output = Result<ToolOutput, SandboxError>> + Send {
        let _ = (workspace, request);
        async { Err(SandboxError::unsupported("exec")) }
    }

    /// Unified diff of the workspace against the imported snapshot.
    ///
    /// # Errors
    ///
    /// Returns [`SandboxError`] when the workspace is gone.
    fn diff(
        &self,
        workspace: WorkspaceId,
    ) -> impl std::future::Future<Output = Result<String, SandboxError>> + Send {
        let _ = workspace;
        async { Err(SandboxError::unsupported("diff")) }
    }

    /// Read one workspace file.
    ///
    /// # Errors
    ///
    /// Returns [`SandboxError::NotFound`] when the path is absent.
    fn read_file(
        &self,
        workspace: WorkspaceId,
        path: &str,
    ) -> impl std::future::Future<Output = Result<Vec<u8>, SandboxError>> + Send {
        let _ = (workspace, path);
        async { Err(SandboxError::unsupported("read_file")) }
    }

    /// Write one workspace file. Credential paths are refused.
    ///
    /// # Errors
    ///
    /// Returns [`SandboxError::InvalidPath`] for paths outside the tree.
    fn write_file(
        &self,
        workspace: WorkspaceId,
        path: &str,
        bytes: &[u8],
    ) -> impl std::future::Future<Output = Result<(), SandboxError>> + Send {
        let _ = (workspace, path, bytes);
        async { Err(SandboxError::unsupported("write_file")) }
    }

    /// Prove the backend is still alive.
    ///
    /// A failure means the workspace is gone. The next step is
    /// [`Self::prepare`], which starts a clean workspace.
    ///
    /// # Errors
    ///
    /// Returns [`SandboxError::LeaseExpired`] when the session is dead.
    fn heartbeat(&self) -> impl std::future::Future<Output = Result<(), SandboxError>> + Send {
        async { Ok(()) }
    }
}

/// Sandbox that records nothing and runs nothing.
#[derive(Debug, Default, Clone, Copy)]
pub struct DisabledSandbox;

impl Sandbox for DisabledSandbox {
    fn name(&self) -> &'static str {
        "disabled"
    }

    async fn run(&self, request: ToolRequest) -> Result<ToolOutput, SandboxError> {
        Err(SandboxError::Disabled {
            program: request.program().to_owned(),
        })
    }

    async fn prepare(
        &self,
        _source: SourceSnapshot,
        _image: ImageSpec,
    ) -> Result<WorkspaceId, SandboxError> {
        Err(SandboxError::Disabled {
            program: "prepare".to_owned(),
        })
    }

    async fn exec(
        &self,
        _workspace: WorkspaceId,
        request: ToolRequest,
    ) -> Result<ToolOutput, SandboxError> {
        Err(SandboxError::Disabled {
            program: request.program().to_owned(),
        })
    }

    async fn diff(&self, _workspace: WorkspaceId) -> Result<String, SandboxError> {
        Err(SandboxError::Disabled {
            program: "diff".to_owned(),
        })
    }

    async fn read_file(
        &self,
        _workspace: WorkspaceId,
        _path: &str,
    ) -> Result<Vec<u8>, SandboxError> {
        Err(SandboxError::Disabled {
            program: "read_file".to_owned(),
        })
    }

    async fn write_file(
        &self,
        _workspace: WorkspaceId,
        _path: &str,
        _bytes: &[u8],
    ) -> Result<(), SandboxError> {
        Err(SandboxError::Disabled {
            program: "write_file".to_owned(),
        })
    }

    async fn heartbeat(&self) -> Result<(), SandboxError> {
        Err(SandboxError::Disabled {
            program: "heartbeat".to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use super::*;

    struct RecordingSandbox;

    impl Sandbox for RecordingSandbox {
        fn name(&self) -> &'static str {
            "recording"
        }

        async fn run(&self, request: ToolRequest) -> Result<ToolOutput, SandboxError> {
            Ok(ToolOutput {
                exit_code: 0,
                stdout: request.argv.join(" "),
                stderr: String::new(),
                truncated: false,
            })
        }
    }

    struct Capture(Mutex<Vec<String>>);

    impl tracing::Subscriber for Capture {
        fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
            true
        }

        fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

        fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

        fn event(&self, event: &tracing::Event<'_>) {
            let mut visitor = FieldVisitor(String::new());
            event.record(&mut visitor);
            self.0.lock().expect("capture").push(visitor.0);
        }

        fn enter(&self, _span: &tracing::span::Id) {}

        fn exit(&self, _span: &tracing::span::Id) {}
    }

    struct FieldVisitor(String);

    impl tracing::field::Visit for FieldVisitor {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            self.push(field.name(), &format!("{value:?}"));
        }

        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            self.push(field.name(), value);
        }

        fn record_bool(&mut self, field: &tracing::field::Field, value: bool) {
            self.push(field.name(), &value.to_string());
        }

        fn record_i64(&mut self, field: &tracing::field::Field, value: i64) {
            self.push(field.name(), &value.to_string());
        }

        fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
            self.push(field.name(), &value.to_string());
        }
    }

    impl FieldVisitor {
        fn push(&mut self, name: &str, value: &str) {
            self.0.push_str(name);
            self.0.push('=');
            self.0.push_str(value);
            self.0.push(';');
        }
    }

    #[tokio::test]
    async fn disabled_sandbox_refuses_every_operation() {
        let sandbox = DisabledSandbox;
        let error = sandbox
            .run(ToolRequest::argv(["cargo", "test"]))
            .await
            .expect_err("disabled sandbox must refuse");
        assert_eq!(error.code(), "disabled");
        assert_eq!(
            error,
            SandboxError::Disabled {
                program: "cargo".to_owned()
            }
        );
        assert_eq!(sandbox.name(), "disabled");
        assert_eq!(
            sandbox
                .prepare(
                    SourceSnapshot::Tarball(Vec::new()),
                    ImageSpec::new("alpine:3.20")
                )
                .await
                .expect_err("prepare")
                .code(),
            "disabled"
        );
        let id = WorkspaceId::new();
        assert_eq!(
            sandbox
                .exec(id, ToolRequest::argv(["cargo", "test"]))
                .await
                .expect_err("exec")
                .code(),
            "disabled"
        );
        assert_eq!(sandbox.diff(id).await.expect_err("diff").code(), "disabled");
        assert_eq!(
            sandbox
                .read_file(id, "Cargo.toml")
                .await
                .expect_err("read")
                .code(),
            "disabled"
        );
        assert_eq!(
            sandbox
                .write_file(id, "Cargo.toml", b"x")
                .await
                .expect_err("write")
                .code(),
            "disabled"
        );
        assert_eq!(
            sandbox.heartbeat().await.expect_err("beat").code(),
            "disabled"
        );
    }

    #[tokio::test]
    async fn a_sandbox_can_return_output_without_a_shell() {
        let output = RecordingSandbox
            .run(ToolRequest::argv(["cargo", "test", "--workspace"]))
            .await
            .expect("recording sandbox runs");
        assert_eq!(output.exit_code, 0);
        assert_eq!(output.stdout, "cargo test --workspace");
        assert!(output.stderr.is_empty());
        assert!(!output.truncated);
    }

    #[test]
    fn truncation_stops_at_a_char_boundary() {
        let text = "é".repeat(MAX_OUTPUT_BYTES);
        let (kept, truncated) = truncate_output(&text);
        assert!(truncated);
        assert!(kept.len() <= MAX_OUTPUT_BYTES);
        assert!(kept.is_char_boundary(kept.len()));
        let (same, cut) = truncate_output("ok");
        assert_eq!(same, "ok");
        assert!(!cut);
    }

    #[test]
    fn command_log_fields_include_the_digest_and_timeout() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let capture = Capture(Mutex::new(Vec::new()));
        // Re-read through a subscriber that shares storage.
        let shared = Arc::clone(&events);
        struct Shared(Arc<Mutex<Vec<String>>>);
        impl tracing::Subscriber for Shared {
            fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
                true
            }
            fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
                tracing::span::Id::from_u64(1)
            }
            fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
            fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
            fn event(&self, event: &tracing::Event<'_>) {
                let mut visitor = FieldVisitor(String::new());
                event.record(&mut visitor);
                self.0.lock().expect("events").push(visitor.0);
            }
            fn enter(&self, _: &tracing::span::Id) {}
            fn exit(&self, _: &tracing::span::Id) {}
        }
        let _ = capture;
        tracing::subscriber::with_default(Shared(shared), || {
            CommandRecord {
                image_digest: "sha256:abc".to_owned(),
                network_policy: "denied".to_owned(),
                exit_code: None,
                timeout: Duration::from_secs(10),
                status: "timeout",
                argv: vec!["sleep".to_owned(), "30".to_owned()],
                limits: ResourceLimits::default(),
            }
            .emit();
        });
        let got = events.lock().expect("events");
        let line = &got[0];
        assert!(line.contains("sha256:abc"), "{line}");
        assert!(line.contains("denied"), "{line}");
        assert!(line.contains("timeout"), "{line}");
        assert!(line.contains("10000"), "{line}");
    }

    #[test]
    fn timeout_and_security_denied_use_stable_codes() {
        assert_eq!(
            SandboxError::Timeout {
                limit: Duration::from_secs(1)
            }
            .code(),
            "timeout"
        );
        assert_eq!(
            SandboxError::Timeout {
                limit: Duration::from_secs(1)
            }
            .to_string(),
            "timeout"
        );
        assert_eq!(
            SandboxError::SecurityDenied {
                host: "evil.example".to_owned()
            }
            .code(),
            "security_denied"
        );
        assert_eq!(SandboxError::LeaseExpired.code(), "lease_expired");
    }

    #[tokio::test]
    async fn a_slow_command_is_cancelled_and_reported_as_timeout() {
        let timeout = Duration::from_millis(50);
        let started = std::time::Instant::now();
        let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Arc::clone(&dropped);
        let error = run_bounded(timeout, async move {
            struct Bomb(Arc<std::sync::atomic::AtomicBool>);
            impl Drop for Bomb {
                fn drop(&mut self) {
                    self.0.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }
            let _bomb = Bomb(flag);
            tokio::time::sleep(Duration::from_secs(30)).await;
        })
        .await
        .expect_err("must time out");
        assert_eq!(error.code(), "timeout");
        assert!(started.elapsed() < timeout + Duration::from_secs(5));
        assert!(
            dropped.load(std::sync::atomic::Ordering::SeqCst),
            "the command future must be dropped when the timeout fires"
        );
    }
}
