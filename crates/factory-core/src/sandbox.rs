//! Tool sandbox port.
//!
//! Later stages will run `git`, formatters, and test commands here. The
//! scaffold's [`DisabledSandbox`] refuses every command. The HTTP API does
//! not expose [`Sandbox::run`]; only in-process orchestrator code can ask.

/// A command the implement or test stage wants to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolRequest {
    /// Executable name, not a shell string. A real sandbox will resolve this
    /// inside an image, not on the factory host.
    pub program: String,
    /// Arguments, passed separately so the caller cannot smuggle a shell.
    pub args: Vec<String>,
}

/// Result of a sandbox command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolOutput {
    /// Process exit code.
    pub exit_code: i32,
    /// Standard output, decoded as lossy UTF-8 by the sandbox implementation.
    pub stdout: String,
    /// Standard error.
    pub stderr: String,
}

/// The sandbox refused or failed the command.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SandboxError {
    /// This build of the factory does not execute tools.
    #[error("tool sandbox is disabled and refused to run `{program}`")]
    Disabled {
        /// Program that was refused.
        program: String,
    },
}

/// Isolated place to run tools for one run.
///
/// Implementations must not execute `request` on the factory host without a
/// boundary (container, microVM, or a Dagger pipeline). [`DisabledSandbox`]
/// is the safe default until that boundary exists.
pub trait Sandbox: Send + Sync {
    /// Short name for logs.
    fn name(&self) -> &'static str;

    /// Run one command.
    ///
    /// # Errors
    ///
    /// Returns [`SandboxError`] when the command cannot be run.
    fn run(
        &self,
        request: ToolRequest,
    ) -> impl std::future::Future<Output = Result<ToolOutput, SandboxError>> + Send;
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
            program: request.program,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct RecordingSandbox;

    impl Sandbox for RecordingSandbox {
        fn name(&self) -> &'static str {
            "recording"
        }

        async fn run(&self, request: ToolRequest) -> Result<ToolOutput, SandboxError> {
            Ok(ToolOutput {
                exit_code: 0,
                stdout: format!("{} {}", request.program, request.args.join(" ")),
                stderr: String::new(),
            })
        }
    }

    #[tokio::test]
    async fn disabled_sandbox_refuses_the_program() {
        let error = DisabledSandbox
            .run(ToolRequest {
                program: "cargo".to_owned(),
                args: vec!["test".to_owned()],
            })
            .await
            .expect_err("disabled sandbox must refuse");
        assert_eq!(
            error,
            SandboxError::Disabled {
                program: "cargo".to_owned()
            }
        );
        assert_eq!(DisabledSandbox.name(), "disabled");
    }

    #[tokio::test]
    async fn a_sandbox_can_return_output_without_a_shell() {
        let output = RecordingSandbox
            .run(ToolRequest {
                program: "cargo".to_owned(),
                args: vec!["test".to_owned(), "--workspace".to_owned()],
            })
            .await
            .expect("recording sandbox runs");
        assert_eq!(output.exit_code, 0);
        assert_eq!(output.stdout, "cargo test --workspace");
        assert!(output.stderr.is_empty());
    }
}
