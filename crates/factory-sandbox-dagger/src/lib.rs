//! Dagger backend for [`factory_core::Sandbox`].
//!
//! A workspace is a container built from a source snapshot the control plane
//! already fetched. Execs set `disableDaggerInDagger`, refuse root
//! capabilities, and run as a non-root user. The command timeout cancels the
//! engine query. CPU, memory, and egress are enforced by the engine
//! container and the host firewall in `deploy/dagger`, not by `withExec`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use factory_core::{
    CommandPolicy, CommandRecord, DEFAULT_LEASE_TTL, DEFAULT_RUN_TIMEOUT, EgressAllowlist,
    ExecHardening, HEARTBEAT_INTERVAL, ImageSpec, PreparedTree, RunClock, Sandbox, SandboxError,
    SandboxLease, SourceSnapshot, ToolOutput, ToolRequest, WorkspaceId, authorize_argv,
    authorize_network, run_bounded, scrub_engine_message, truncate_streams,
};
use tokio::sync::{Mutex, mpsc, oneshot};

const WORKSPACE: &str = "/workspace";

/// Self-hosted Dagger engine.
///
/// `run` refuses work. Call [`Sandbox::prepare`] so the snapshot is stripped
/// of `.git` before anything executes.
pub struct DaggerSandbox {
    policy: CommandPolicy,
    egress: EgressAllowlist,
    run_timeout: Duration,
    session: Mutex<Option<mpsc::Sender<Op>>>,
}

impl DaggerSandbox {
    /// Backend that allows `policy` and the deployment `egress` list.
    #[must_use]
    pub fn new(policy: CommandPolicy, egress: EgressAllowlist) -> Self {
        Self {
            policy,
            egress,
            run_timeout: DEFAULT_RUN_TIMEOUT,
            session: Mutex::new(None),
        }
    }

    /// Replace the default 45 minute run budget.
    #[must_use]
    pub fn with_run_timeout(mut self, timeout: Duration) -> Self {
        self.run_timeout = timeout;
        self
    }

    async fn session(&self) -> Result<mpsc::Sender<Op>, SandboxError> {
        let mut guard = self.session.lock().await;
        if let Some(sender) = guard.as_ref()
            && !sender.is_closed()
        {
            return Ok(sender.clone());
        }
        let (sender, receiver) = mpsc::channel(16);
        tokio::spawn(async move {
            let ended = dagger_sdk::connect(move |client| async move {
                session_loop(client, receiver).await;
                Ok(())
            })
            .await;
            if let Err(error) = ended {
                tracing::warn!(
                    target: "factory_sandbox::dagger",
                    error = %scrub_engine_message(&error.to_string()),
                    "dagger session stopped"
                );
            }
        });
        *guard = Some(sender.clone());
        Ok(sender)
    }

    async fn disconnect(&self) {
        let mut guard = self.session.lock().await;
        *guard = None;
    }

    async fn call<T>(
        &self,
        op: Op,
        reply: oneshot::Receiver<Result<T, SandboxError>>,
    ) -> Result<T, SandboxError> {
        let sender = self.session().await?;
        if sender.send(op).await.is_err() {
            self.disconnect().await;
            return Err(SandboxError::LeaseExpired);
        }
        match reply.await {
            Ok(result) => result,
            Err(_closed) => {
                self.disconnect().await;
                Err(SandboxError::LeaseExpired)
            }
        }
    }
}

impl Sandbox for DaggerSandbox {
    fn name(&self) -> &'static str {
        "dagger"
    }

    async fn run(&self, _request: ToolRequest) -> Result<ToolOutput, SandboxError> {
        Err(SandboxError::WorkspaceRequired)
    }

    async fn prepare(
        &self,
        source: SourceSnapshot,
        image: ImageSpec,
    ) -> Result<WorkspaceId, SandboxError> {
        let hardening = image.hardening()?;
        let tree = PreparedTree::prepare(&source)?;
        let (tx, rx) = oneshot::channel();
        self.call(
            Op::Prepare {
                tree,
                image: image.reference,
                user: hardening.user,
                run_timeout: self.run_timeout,
                reply: tx,
            },
            rx,
        )
        .await
    }

    async fn exec(
        &self,
        workspace: WorkspaceId,
        request: ToolRequest,
    ) -> Result<ToolOutput, SandboxError> {
        authorize_argv(&self.policy, &request.argv)?;
        if let Err(error) = authorize_network(&self.egress, &request.network) {
            if error.code() == "security_denied" {
                CommandRecord {
                    image_digest: "not-started".to_owned(),
                    network_policy: request.network.label(),
                    exit_code: None,
                    timeout: request.timeout,
                    status: "security_denied",
                    argv: request.argv.clone(),
                    limits: request.limits,
                }
                .emit();
            }
            return Err(error);
        }
        let (tx, rx) = oneshot::channel();
        self.call(
            Op::Exec {
                workspace,
                request,
                reply: tx,
            },
            rx,
        )
        .await
    }

    async fn diff(&self, workspace: WorkspaceId) -> Result<String, SandboxError> {
        let (tx, rx) = oneshot::channel();
        self.call(
            Op::Diff {
                workspace,
                reply: tx,
            },
            rx,
        )
        .await
    }

    async fn read_file(&self, workspace: WorkspaceId, path: &str) -> Result<Vec<u8>, SandboxError> {
        let (tx, rx) = oneshot::channel();
        self.call(
            Op::Read {
                workspace,
                path: path.to_owned(),
                reply: tx,
            },
            rx,
        )
        .await
    }

    async fn write_file(
        &self,
        workspace: WorkspaceId,
        path: &str,
        bytes: &[u8],
    ) -> Result<(), SandboxError> {
        let contents = String::from_utf8(bytes.to_vec()).map_err(|_| SandboxError::Engine {
            message: "workspace writes must be utf-8 text".to_owned(),
        })?;
        let (tx, rx) = oneshot::channel();
        self.call(
            Op::Write {
                workspace,
                path: path.to_owned(),
                contents,
                reply: tx,
            },
            rx,
        )
        .await
    }

    async fn heartbeat(&self) -> Result<(), SandboxError> {
        let sender = {
            let guard = self.session.lock().await;
            guard.clone()
        };
        let Some(sender) = sender else {
            return Ok(());
        };
        if sender.is_closed() {
            self.disconnect().await;
            return Err(SandboxError::LeaseExpired);
        }
        let (tx, rx) = oneshot::channel();
        self.call(Op::Heartbeat { reply: tx }, rx).await
    }
}

enum Op {
    Prepare {
        tree: PreparedTree,
        image: String,
        user: String,
        run_timeout: Duration,
        reply: oneshot::Sender<Result<WorkspaceId, SandboxError>>,
    },
    Exec {
        workspace: WorkspaceId,
        request: ToolRequest,
        reply: oneshot::Sender<Result<ToolOutput, SandboxError>>,
    },
    Diff {
        workspace: WorkspaceId,
        reply: oneshot::Sender<Result<String, SandboxError>>,
    },
    Read {
        workspace: WorkspaceId,
        path: String,
        reply: oneshot::Sender<Result<Vec<u8>, SandboxError>>,
    },
    Write {
        workspace: WorkspaceId,
        path: String,
        contents: String,
        reply: oneshot::Sender<Result<(), SandboxError>>,
    },
    Heartbeat {
        reply: oneshot::Sender<Result<(), SandboxError>>,
    },
}

struct Workspace {
    container: dagger_sdk::Container,
    tree: PreparedTree,
    image_digest: String,
    clock: RunClock,
}

async fn session_loop(client: dagger_sdk::Query, mut receiver: mpsc::Receiver<Op>) {
    let mut workspaces: HashMap<WorkspaceId, Workspace> = HashMap::new();
    let mut lease = SandboxLease::new(Instant::now(), DEFAULT_LEASE_TTL);
    let (beat_tx, mut beats) = mpsc::channel(4);
    let heartbeat_client = client.clone();
    let heartbeat = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(HEARTBEAT_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            let ok = tokio::time::timeout(Duration::from_secs(5), heartbeat_client.version())
                .await
                .is_ok_and(|result| result.is_ok());
            if beat_tx.send(ok).await.is_err() || !ok {
                break;
            }
        }
    });

    loop {
        tokio::select! {
            beat = beats.recv() => {
                match beat {
                    Some(true) => lease.beat(Instant::now()),
                    Some(false) | None => {
                        lease.kill();
                        break;
                    }
                }
            }
            incoming = receiver.recv() => {
                let Some(op) = incoming else { break; };
                if !dispatch(&client, &mut workspaces, &mut lease, op).await {
                    break;
                }
            }
        }
    }

    heartbeat.abort();
}

/// Returns false when the session should stop.
async fn dispatch(
    client: &dagger_sdk::Query,
    workspaces: &mut HashMap<WorkspaceId, Workspace>,
    lease: &mut SandboxLease,
    op: Op,
) -> bool {
    if !matches!(op, Op::Prepare { .. } | Op::Heartbeat { .. })
        && lease.poll(Instant::now()).is_err()
    {
        reply_expired(op);
        return false;
    }
    match op {
        Op::Prepare {
            tree,
            image,
            user,
            run_timeout,
            reply,
        } => match prepare_workspace(client, tree, &image, &user, run_timeout).await {
            Ok(workspace) => {
                lease.beat(Instant::now());
                let id = WorkspaceId::new();
                workspaces.insert(id, workspace);
                let _ = reply.send(Ok(id));
                true
            }
            Err(error) => {
                lease.kill();
                let _ = reply.send(Err(error));
                false
            }
        },
        Op::Exec {
            workspace,
            request,
            reply,
        } => {
            let result = exec_workspace(workspaces, lease, workspace, request).await;
            let stop = matches!(result, Err(SandboxError::LeaseExpired));
            let _ = reply.send(result);
            !stop
        }
        Op::Diff { workspace, reply } => {
            let result = match workspaces.get(&workspace) {
                Some(workspace) => workspace.tree.diff(),
                None => Err(SandboxError::LeaseExpired),
            };
            let _ = reply.send(result);
            true
        }
        Op::Read {
            workspace,
            path,
            reply,
        } => {
            let result = match workspaces.get(&workspace) {
                Some(workspace) => workspace.tree.read(&path),
                None => Err(SandboxError::LeaseExpired),
            };
            let _ = reply.send(result);
            true
        }
        Op::Write {
            workspace,
            path,
            contents,
            reply,
        } => {
            let result = write_workspace(workspaces, workspace, &path, &contents).await;
            let _ = reply.send(result);
            true
        }
        Op::Heartbeat { reply } => {
            let result = lease.poll(Instant::now());
            let alive = result.is_ok();
            let _ = reply.send(result);
            alive
        }
    }
}

fn reply_expired(op: Op) {
    match op {
        Op::Prepare { reply, .. } => {
            let _ = reply.send(Err(SandboxError::LeaseExpired));
        }
        Op::Exec { reply, .. } => {
            let _ = reply.send(Err(SandboxError::LeaseExpired));
        }
        Op::Diff { reply, .. } => {
            let _ = reply.send(Err(SandboxError::LeaseExpired));
        }
        Op::Read { reply, .. } => {
            let _ = reply.send(Err(SandboxError::LeaseExpired));
        }
        Op::Write { reply, .. } => {
            let _ = reply.send(Err(SandboxError::LeaseExpired));
        }
        Op::Heartbeat { reply } => {
            let _ = reply.send(Err(SandboxError::LeaseExpired));
        }
    }
}

async fn prepare_workspace(
    client: &dagger_sdk::Query,
    tree: PreparedTree,
    image: &str,
    user: &str,
    run_timeout: Duration,
) -> Result<Workspace, SandboxError> {
    let _ = ExecHardening::enforced(user)?;
    let root = tree.root().to_path_buf();
    let base = client.container().from(image);
    let image_digest = base.image_ref().await.map_err(engine)?.trim().to_owned();
    if image_digest.is_empty() {
        return Err(SandboxError::Engine {
            message: "engine returned an empty image ref".to_owned(),
        });
    }
    let container = base
        .with_directory(WORKSPACE, client.host().directory(path_string(&root)?))
        .with_workdir(WORKSPACE)
        .with_user(user);
    let container = container.sync().await.map_err(engine)?;
    Ok(Workspace {
        container,
        tree,
        image_digest,
        clock: RunClock::new(Instant::now(), run_timeout),
    })
}

async fn exec_workspace(
    workspaces: &mut HashMap<WorkspaceId, Workspace>,
    lease: &mut SandboxLease,
    id: WorkspaceId,
    request: ToolRequest,
) -> Result<ToolOutput, SandboxError> {
    let Some(workspace) = workspaces.get_mut(&id) else {
        return Err(SandboxError::LeaseExpired);
    };
    lease.poll(Instant::now())?;
    let timeout = workspace.clock.effective(request.timeout, Instant::now())?;
    lease.hold(Instant::now(), timeout + HEARTBEAT_INTERVAL);
    let argv = request.argv.clone();
    let network = request.network.label();
    let limits = request.limits;
    let digest = workspace.image_digest.clone();
    let next = workspace
        .container
        .with_exec_opts(argv.clone(), exec_opts());
    let code = match run_bounded(timeout, next.exit_code()).await {
        Err(timed_out) => {
            CommandRecord {
                image_digest: digest,
                network_policy: network,
                exit_code: None,
                timeout,
                status: "timeout",
                argv,
                limits,
            }
            .emit();
            lease.kill();
            return Err(timed_out);
        }
        Ok(Err(error)) => return Err(engine(error)),
        Ok(Ok(code)) => code,
    };
    let stdout = next.stdout().await.map_err(engine)?;
    let stderr = next.stderr().await.map_err(engine)?;
    let (stdout, stderr, truncated) = truncate_streams(&stdout, &stderr);
    let container = next.sync().await.map_err(engine)?;
    sync_tree(&container, &mut workspace.tree).await?;
    workspace.container = container;
    let exit_code = i32::try_from(code).unwrap_or(i32::MAX);
    CommandRecord {
        image_digest: digest,
        network_policy: network,
        exit_code: Some(exit_code),
        timeout,
        status: "exited",
        argv,
        limits,
    }
    .emit();
    Ok(ToolOutput {
        exit_code,
        stdout,
        stderr,
        truncated,
    })
}

async fn write_workspace(
    workspaces: &mut HashMap<WorkspaceId, Workspace>,
    id: WorkspaceId,
    path: &str,
    contents: &str,
) -> Result<(), SandboxError> {
    let Some(workspace) = workspaces.get_mut(&id) else {
        return Err(SandboxError::LeaseExpired);
    };
    workspace.tree.write(path, contents.as_bytes())?;
    let full = format!("{WORKSPACE}/{path}");
    workspace.container = workspace.container.with_new_file(full, contents);
    Ok(())
}

async fn sync_tree(
    container: &dagger_sdk::Container,
    tree: &mut PreparedTree,
) -> Result<(), SandboxError> {
    let parent = std::env::temp_dir().join(format!("factory-export-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&parent).map_err(|error| SandboxError::Engine {
        message: error.to_string(),
    })?;
    // Export wants a path that does not exist yet.
    let export = parent.join("workspace");
    let exported = container
        .directory(WORKSPACE)
        .export(path_string(&export)?)
        .await
        .map_err(engine);
    let copied = match exported {
        Ok(_) => tree.replace_with_export(&export),
        Err(error) => Err(error),
    };
    let _ = std::fs::remove_dir_all(&parent);
    copied
}

fn path_string(path: &Path) -> Result<String, SandboxError> {
    path.to_str()
        .filter(|text| !text.is_empty())
        .map(ToOwned::to_owned)
        .ok_or_else(|| SandboxError::Engine {
            message: "workspace path is not utf-8".to_owned(),
        })
}

/// Exec options every command uses.
///
/// `dagger_in_dagger_new_session` is left unset. The engine rejects that
/// argument together with `disableDaggerInDagger`.
pub(crate) fn exec_opts() -> dagger_sdk::ContainerWithExecOpts<'static> {
    dagger_sdk::ContainerWithExecOpts {
        dagger_in_dagger_new_session: None,
        disable_dagger_in_dagger: Some(true),
        expand: Some(false),
        expect: Some(dagger_sdk::ReturnType::Any),
        experimental_privileged_nesting: Some(false),
        insecure_root_capabilities: Some(false),
        no_init: None,
        redirect_stderr: None,
        redirect_stdin: None,
        redirect_stdout: None,
        stdin: None,
        transparent_huge_pages: None,
        use_entrypoint: Some(false),
    }
}

fn engine(error: impl std::fmt::Display) -> SandboxError {
    SandboxError::Engine {
        message: scrub_engine_message(&error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use factory_core::NetworkPolicy;

    #[test]
    fn every_exec_disables_the_dagger_api_and_root_capabilities() {
        let opts = exec_opts();
        assert_eq!(opts.disable_dagger_in_dagger, Some(true));
        assert_eq!(opts.insecure_root_capabilities, Some(false));
        assert_eq!(opts.experimental_privileged_nesting, Some(false));
        assert_eq!(opts.dagger_in_dagger_new_session, None);
        assert_eq!(opts.expect, Some(dagger_sdk::ReturnType::Any));
        assert_eq!(opts.expand, Some(false));
        assert_eq!(opts.use_entrypoint, Some(false));
    }

    #[tokio::test]
    async fn rejected_commands_do_not_start_an_engine() {
        let sandbox = DaggerSandbox::new(
            factory_core::CommandPolicy::new(["cargo"], std::iter::empty::<&str>()),
            EgressAllowlist::reference(),
        );
        let shell = sandbox
            .exec(
                WorkspaceId::new(),
                ToolRequest::argv(["/bin/sh", "-c", "id"]),
            )
            .await
            .expect_err("shell");
        assert_eq!(shell.code(), "command_rejected");
        let blocked = sandbox
            .exec(
                WorkspaceId::new(),
                ToolRequest::argv(["cargo", "fetch"])
                    .with_network(NetworkPolicy::Allowlist(vec!["evil.example".to_owned()])),
            )
            .await
            .expect_err("host");
        assert_eq!(blocked.code(), "security_denied");
        assert_eq!(
            sandbox
                .run(ToolRequest::argv(["cargo", "test"]))
                .await
                .expect_err("one-shot")
                .code(),
            "workspace_required"
        );
        let root = sandbox
            .prepare(
                SourceSnapshot::Tarball(Vec::new()),
                ImageSpec {
                    reference: "alpine:3.20".to_owned(),
                    user: "root".to_owned(),
                },
            )
            .await
            .expect_err("root");
        assert_eq!(root.code(), "root_user");
    }

    #[test]
    fn the_reference_engine_image_matches_the_sdk() {
        let compose = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../deploy/dagger/docker-compose.yml"),
        )
        .expect("compose");
        assert!(
            compose.contains(dagger_sdk::core::DAGGER_ENGINE_VERSION),
            "{compose}"
        );
        assert!(compose.contains("privileged: true"), "{compose}");
        assert!(!compose.contains("ports:"), "{compose}");
    }
}
