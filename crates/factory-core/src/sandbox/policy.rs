//! Argv policy.
//!
//! A command is a program plus arguments. Shell programs run only as
//! `/bin/sh -c <script>` (or another shell basename) when `<script>` is an
//! exact allow-list entry. That entry is how `.github/factory.yml` setup and
//! test strings reach the sandbox; this module does not parse that file.

use std::collections::BTreeSet;

use super::SandboxError;

const SHELLS: &[&str] = &[
    "sh",
    "bash",
    "zsh",
    "dash",
    "ash",
    "ksh",
    "fish",
    "pwsh",
    "powershell",
    "cmd",
    "cmd.exe",
];

/// Exact shell scripts that may run as `sh -c`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShellAllowlist {
    scripts: BTreeSet<String>,
}

impl ShellAllowlist {
    /// Build a list from exact script strings.
    #[must_use]
    pub fn new(scripts: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            scripts: scripts.into_iter().map(Into::into).collect(),
        }
    }

    /// True when `script` was listed exactly, including whitespace.
    #[must_use]
    pub fn permits(&self, script: &str) -> bool {
        self.scripts.contains(script)
    }
}

/// Programs the model may execute, plus the shell-script allow-list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandPolicy {
    programs: BTreeSet<String>,
    /// Shell scripts from repo config. Not parsed here.
    pub shell: ShellAllowlist,
}

impl CommandPolicy {
    /// `programs` are basenames (`cargo`) or full paths (`/workspace/tests/run`).
    #[must_use]
    pub fn new(
        programs: impl IntoIterator<Item = impl Into<String>>,
        shell_scripts: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        Self {
            programs: programs.into_iter().map(Into::into).collect(),
            shell: ShellAllowlist::new(shell_scripts),
        }
    }

    /// A basename entry matches the program's file name.
    /// A path entry matches `program` exactly.
    #[must_use]
    pub fn allows_program(&self, program: &str) -> bool {
        if self.programs.contains(program) {
            return true;
        }
        let base = base_name(program);
        self.programs
            .iter()
            .any(|entry| !entry.contains('/') && entry == base)
    }
}

/// Refuse argv that is empty, a smuggled shell, or not on the policy.
///
/// # Errors
///
/// Returns [`SandboxError::CommandRejected`] when the command is not allowed.
pub fn authorize_argv(policy: &CommandPolicy, argv: &[String]) -> Result<(), SandboxError> {
    if argv.is_empty() || argv.iter().any(String::is_empty) {
        return Err(rejected("argv must be non-empty"));
    }
    let program = &argv[0];
    if program.contains('\0') || program_has_shell_syntax(program) {
        return Err(rejected("argv is not a shell string"));
    }
    if is_shell(program) {
        return authorize_shell(policy, argv);
    }
    if shell_hidden_in_args(argv) {
        return Err(rejected(
            "shell strings require an allow-list entry and cannot be passed as arguments",
        ));
    }
    if policy.allows_program(program) {
        Ok(())
    } else {
        Err(rejected(format!(
            "program `{program}` is not on the allow-list"
        )))
    }
}

fn authorize_shell(policy: &CommandPolicy, argv: &[String]) -> Result<(), SandboxError> {
    match argv {
        [program, flag, script]
            if is_shell(program) && flag == "-c" && policy.shell.permits(script) =>
        {
            Ok(())
        }
        _ => Err(rejected("shell strings require an allow-list entry")),
    }
}

fn rejected(reason: impl Into<String>) -> SandboxError {
    SandboxError::CommandRejected {
        reason: reason.into(),
    }
}

fn program_has_shell_syntax(program: &str) -> bool {
    program
        .chars()
        .any(|c| matches!(c, '|' | ';' | '&' | '$' | '`' | '\n' | '>' | '<'))
}

fn is_shell(program: &str) -> bool {
    let base = base_name(program);
    SHELLS.iter().any(|shell| base.eq_ignore_ascii_case(shell))
}

fn base_name(program: &str) -> &str {
    program.rsplit(['/', '\\']).next().unwrap_or(program)
}

/// `busybox sh -c ...` is a shell string even though argv[0] is not a shell.
fn shell_hidden_in_args(argv: &[String]) -> bool {
    argv.windows(2)
        .any(|pair| is_shell(&pair[0]) && pair[1] == "-c")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> CommandPolicy {
        CommandPolicy::new(
            ["cargo", "/workspace/tests/run"],
            ["cargo test --workspace"],
        )
    }

    #[test]
    fn cargo_argv_is_allowed_and_a_shell_is_not() {
        let policy = policy();
        authorize_argv(&policy, &words(["cargo", "test", "--workspace"])).expect("cargo");
        authorize_argv(&policy, &words(["/usr/bin/cargo", "test"])).expect("basename");
        let shell =
            authorize_argv(&policy, &words(["/bin/sh", "-c", "cargo test"])).expect_err("shell");
        assert_eq!(shell.code(), "command_rejected");
        authorize_argv(&policy, &words(["/bin/sh", "-c", "cargo test --workspace"]))
            .expect("listed script");
        let smuggled =
            authorize_argv(&policy, &words(["busybox", "sh", "-c", "id"])).expect_err("busybox");
        assert_eq!(smuggled.code(), "command_rejected");
        let missing = authorize_argv(&policy, &words(["npm", "test"])).expect_err("npm");
        assert_eq!(missing.code(), "command_rejected");
    }

    #[test]
    fn a_path_entry_does_not_match_a_basename() {
        let policy = policy();
        authorize_argv(&policy, &words(["/workspace/tests/run"])).expect("exact");
        let other =
            authorize_argv(&policy, &words(["/tmp/tests/run"])).expect_err("different path");
        assert_eq!(other.code(), "command_rejected");
        assert!(authorize_argv(&policy, &words(["echo hi"])).is_err());
    }

    fn words<const N: usize>(argv: [&str; N]) -> Vec<String> {
        argv.into_iter().map(str::to_owned).collect()
    }
}
