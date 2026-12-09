//! Docker integration for the Dagger sandbox.
//!
//! Set `FACTORY_DAGGER_INTEGRATION=1` to run it. The default test suite skips
//! it so machines without Docker still pass.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use factory_core::{
    CommandPolicy, EgressAllowlist, ImageSpec, Sandbox, SourceSnapshot, ToolRequest,
};
use factory_sandbox_dagger::DaggerSandbox;

#[tokio::test]
async fn dagger_prepares_a_repo_and_enforces_the_sandbox_rules() {
    if std::env::var("FACTORY_DAGGER_INTEGRATION").ok().as_deref() != Some("1") {
        eprintln!("skip dagger integration; set FACTORY_DAGGER_INTEGRATION=1");
        return;
    }

    let source = temp_fixture();
    let policy = CommandPolicy::new(
        ["/workspace/tests/run", "printenv", "cat", "sleep"],
        [PROBE],
    );
    let sandbox = DaggerSandbox::new(policy, EgressAllowlist::reference());
    let id = sandbox
        .prepare(
            SourceSnapshot::Directory(source),
            ImageSpec::new("alpine:3.20"),
        )
        .await
        .expect("prepare");

    let tests = sandbox
        .exec(id, ToolRequest::argv(["/workspace/tests/run"]))
        .await
        .expect("tests");
    assert_eq!(tests.exit_code, 0, "stderr={}", tests.stderr);
    assert!(tests.stdout.contains("sandbox-ok"), "{}", tests.stdout);
    assert!(tests.stderr.contains("sandbox-err"), "{}", tests.stderr);
    assert_eq!(
        sandbox
            .read_file(id, "src/from-exec.txt")
            .await
            .expect("written"),
        b"from-exec\n"
    );

    sandbox
        .write_file(id, "src/note.txt", b"from-the-factory\n")
        .await
        .expect("write");
    let diff = sandbox.diff(id).await.expect("diff");
    assert!(diff.contains("+from-exec"), "{diff}");
    assert!(diff.contains("+from-the-factory"), "{diff}");
    assert!(!diff.contains("ghs_testsecret"), "{diff}");

    let env = sandbox
        .exec(id, ToolRequest::argv(["printenv"]))
        .await
        .expect("printenv");
    assert_eq!(env.exit_code, 0, "{}", env.stderr);
    assert_clean_env(&env.stdout);

    let git_config = sandbox
        .exec(id, ToolRequest::argv(["cat", ".git/config"]))
        .await
        .expect("cat");
    assert_ne!(git_config.exit_code, 0);
    assert!(!git_config.stdout.contains("ghs_testsecret"));
    assert!(!git_config.stderr.contains("ghs_testsecret"));

    let probe = sandbox
        .exec(
            id,
            ToolRequest::shell(PROBE, &probe_allowlist()).expect("allow"),
        )
        .await
        .expect("probe");
    assert_eq!(
        probe.exit_code, 0,
        "stdout={} stderr={}",
        probe.stdout, probe.stderr
    );
    assert!(probe.stdout.contains("clean"), "{}", probe.stdout);

    let timeout = Duration::from_secs(2);
    let started = Instant::now();
    let timed_out = sandbox
        .exec(id, ToolRequest::argv(["sleep", "30"]).with_timeout(timeout))
        .await
        .expect_err("sleep must be cancelled");
    assert_eq!(timed_out.code(), "timeout");
    assert!(
        started.elapsed() < timeout + Duration::from_secs(5),
        "elapsed {:?}",
        started.elapsed()
    );
}

const PROBE: &str = "\
if printenv | grep -E '^(GITHUB_|FACTORY_|OPENAI_|ANTHROPIC_|LLM_|DAGGER_|_EXPERIMENTAL_DAGGER_)'; then
  echo secret-env
  exit 10
fi
if [ -e /run/dagger ] || [ -e /var/run/dagger ] || [ -S /run/dagger/engine.sock ]; then
  echo dagger-socket
  exit 11
fi
if wget -q -T 2 -O /tmp/dagger-body http://127.0.0.1:8080/query; then
  echo dagger-http
  exit 12
fi
echo clean
";

fn probe_allowlist() -> factory_core::ShellAllowlist {
    factory_core::ShellAllowlist::new([PROBE])
}

fn assert_clean_env(stdout: &str) {
    for line in stdout.lines() {
        let key = line.split('=').next().unwrap_or("");
        assert!(
            !factory_core::secret_env_key(key),
            "secret env reached the sandbox: {line}"
        );
    }
}

fn temp_fixture() -> PathBuf {
    let root = std::env::temp_dir().join(format!("factory-fixture-{}", uuid::Uuid::new_v4()));
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/sandbox-repo");
    copy_dir(&fixture, &root);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let script = root.join("tests/run");
        let mut mode = fs::metadata(&script).unwrap().permissions();
        mode.set_mode(0o755);
        fs::set_permissions(&script, mode).unwrap();
    }
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::write(
        root.join(".git/config"),
        "[remote \"origin\"]\n\turl = https://x-access-token:ghs_testsecret@github.com/acme/widget.git\n",
    )
    .unwrap();
    root
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let dest = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &dest);
        } else {
            fs::copy(entry.path(), dest).unwrap();
        }
    }
}
