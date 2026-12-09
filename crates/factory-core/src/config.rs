//! Per-repository `.github/factory.yml` and `AGENTS.md`.
//!
//! The GitHub App reads both files from the repository default branch and
//! passes the bytes in. This crate does not call GitHub and does not hold an
//! App key. [`resolve_repo`] checks the YAML against the published JSON Schema
//! in `schema/factory-config.schema.json`, fills defaults, and either returns
//! an executable config or a plan-only context.
//!
//! [`authorize_command`] is the sandbox gate. Call it before [`crate::Sandbox::run`].
//! Plan-only runs and programs outside `allowed_commands` never reach the sandbox.

use std::collections::HashSet;
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Largest `.github/factory.yml` the resolver will parse.
pub const FACTORY_YML_MAX_BYTES: usize = 64 * 1024;

/// Largest `AGENTS.md` excerpt stored on a run and copied into the plan prompt.
pub const AGENTS_MD_MAX_BYTES: usize = 32 * 1024;

const SCHEMA: &str = include_str!("../../../schema/factory-config.schema.json");
const RUST_EXAMPLE: &str = include_str!("../../../docs/examples/factory.rust.yml");
const NODE_EXAMPLE: &str = include_str!("../../../docs/examples/factory.node.yml");
const PYTHON_EXAMPLE: &str = include_str!("../../../docs/examples/factory.python.yml");

const SAFETY_DENY: [&str; 2] = [".github/workflows/**", "**/*.pem"];
const DEFAULT_MAX_TEST_ATTEMPTS: u32 = 3;
const DEFAULT_COMMAND_TIMEOUT_SECONDS: u64 = 10 * 60;
const DEFAULT_RUN_TIMEOUT_SECONDS: u64 = 45 * 60;
const MAX_COMMAND_TIMEOUT_SECONDS: u64 = 60 * 60;
const MIN_RUN_TIMEOUT_SECONDS: u64 = 60;
const MAX_RUN_TIMEOUT_SECONDS: u64 = 3 * 60 * 60;

/// Whether the implement loop may start a sandbox for this run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunMode {
    /// `.github/factory.yml` is missing. Planning still runs.
    PlanOnly,
    /// A valid config is stored and commands are allowlisted.
    Execute,
}

impl std::fmt::Display for RunMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::PlanOnly => "plan_only",
            Self::Execute => "execute",
        })
    }
}

/// Language guessed from root file names on the default branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepoLanguage {
    /// `Cargo.toml` is present. It wins over Node and Python markers.
    Rust,
    /// `package.json` is present and `Cargo.toml` is not.
    Node,
    /// A Python project file is present and the other markers are not.
    Python,
    /// None of the known markers were on the default-branch root.
    Unknown,
}

impl RepoLanguage {
    fn as_str(self) -> &'static str {
        match self {
            Self::Rust => "Rust",
            Self::Node => "Node",
            Self::Python => "Python",
            Self::Unknown => "unknown",
        }
    }
}

impl std::fmt::Display for RepoLanguage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One argv command from `setup` or `test`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoCommand {
    /// Executable name. No path separators.
    pub program: String,
    /// Arguments, already split. Not a shell string.
    pub args: Vec<String>,
    /// The YAML string this command was parsed from.
    pub raw: String,
}

/// Time and attempt caps, with defaults filled in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoLimits {
    /// How many times the test stage may fail before the run fails.
    pub max_test_attempts: u32,
    /// Per-command budget, in seconds.
    pub command_timeout_seconds: u64,
    /// Whole-run budget, in seconds.
    pub run_timeout_seconds: u64,
}

/// Paths the implement loop must not write.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoPaths {
    /// Glob patterns. The safety patterns are always included.
    pub deny: Vec<String>,
}

/// Resolved `.github/factory.yml` stored on the run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoConfig {
    /// Contract version. Always `1` for a config this resolver accepts.
    pub version: u32,
    /// Image name and tag.
    pub image: String,
    /// Commands run before tests.
    pub setup: Vec<RepoCommand>,
    /// Commands that decide whether the change passes.
    pub test: Vec<RepoCommand>,
    /// Program names the model, setup, and test may run.
    pub allowed_commands: Vec<String>,
    /// Limits with defaults applied.
    pub limits: RepoLimits,
    /// Denied paths, including the safety globs.
    pub paths: RepoPaths,
}

impl RepoConfig {
    /// Whether `program` is an allowlisted executable name.
    #[must_use]
    pub fn allows(&self, program: &str) -> bool {
        self.allowed_commands
            .iter()
            .any(|allowed| allowed == program)
    }
}

/// Why `.github/factory.yml` was rejected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigFault {
    /// Offending key, such as `version` or `limits.command_timeout`.
    pub key: String,
    /// What is wrong with that key. Safe to show in an issue comment.
    pub message: String,
}

impl ConfigFault {
    fn new(key: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            message: message.into(),
        }
    }
}

impl std::fmt::Display for ConfigFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.key, self.message)
    }
}

/// Files the caller read from the default branch, plus the branch name.
///
/// `factory_yml: None` means the file was absent. An empty string is the same.
/// The caller must not put a pull-request head in `default_branch`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RepoSnapshot {
    /// Branch the bytes were read from. Recorded on the run.
    pub default_branch: Option<String>,
    /// Raw `.github/factory.yml`, when the file exists.
    pub factory_yml: Option<String>,
    /// Set when the path exists but is not a readable file.
    pub factory_read_error: Option<String>,
    /// Raw `AGENTS.md`, when the file exists.
    pub agents_md: Option<String>,
    /// Root file names used to pick a starter config.
    pub markers: Vec<String>,
}

/// Config, plan-only context, and the optional `AGENTS.md` excerpt for one run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoContext {
    /// `execute` only when `config` is present and valid.
    pub mode: RunMode,
    /// Default branch the files were read from, when the caller named one.
    #[serde(default)]
    pub default_branch: Option<String>,
    /// Resolved config. Absent in plan-only mode and after an invalid file.
    #[serde(default)]
    pub config: Option<RepoConfig>,
    /// Truncated `AGENTS.md`. Advisory. Not executed.
    #[serde(default)]
    pub agents_md: Option<String>,
    /// Comment to post for a missing or invalid file.
    #[serde(default)]
    pub intake_comment: Option<String>,
    /// Present when the file was rejected. `key` is the offending key.
    #[serde(default)]
    pub config_error: Option<ConfigFault>,
}

impl Default for RepoContext {
    fn default() -> Self {
        Self {
            mode: RunMode::PlanOnly,
            default_branch: None,
            config: None,
            agents_md: None,
            intake_comment: None,
            config_error: None,
        }
    }
}

/// Outcome of [`resolve_repo`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepoResolution {
    /// Plan-only, or a valid config. The run may continue to planning.
    Ready(RepoContext),
    /// The file is invalid. Fail the run at intake and post `intake_comment`.
    Invalid(RepoContext),
}

/// Why the sandbox gate refused a command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandDenial {
    /// The run has no executable config, so the sandbox must not start.
    PlanOnly,
    /// `program` is not in `allowed_commands`.
    NotAllowed {
        /// Program that was refused.
        program: String,
    },
}

impl std::fmt::Display for CommandDenial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PlanOnly => f.write_str("plan-only run does not start the sandbox"),
            Self::NotAllowed { program } => {
                write!(f, "command `{program}` is not in allowed_commands")
            }
        }
    }
}

/// Guess a starter language from default-branch root file names.
///
/// `Cargo.toml` wins when several markers exist.
#[must_use]
pub fn detect_language(markers: &[String]) -> RepoLanguage {
    let has = |name: &str| {
        markers.iter().any(|marker| {
            marker == name
                && !marker.contains('/')
                && !marker.contains('\\')
                && !marker.contains("..")
        })
    };
    if has("Cargo.toml") {
        RepoLanguage::Rust
    } else if has("package.json") {
        RepoLanguage::Node
    } else if has("pyproject.toml")
        || has("requirements.txt")
        || has("setup.py")
        || has("setup.cfg")
    {
        RepoLanguage::Python
    } else {
        RepoLanguage::Unknown
    }
}

/// Validate a default-branch snapshot.
///
/// A missing file is [`RepoResolution::Ready`] in plan-only mode. A present
/// file that fails the schema or the limits is [`RepoResolution::Invalid`].
#[must_use]
pub fn resolve_repo(snapshot: &RepoSnapshot) -> RepoResolution {
    let branch = blank_to_none(snapshot.default_branch.as_deref());
    let agents_md = normalize_agents(snapshot.agents_md.as_deref());
    if let Some(message) = blank_to_none(snapshot.factory_read_error.as_deref()) {
        return RepoResolution::Invalid(invalid_context(
            branch,
            ConfigFault::new("factory.yml", message),
        ));
    }
    let Some(raw) = snapshot.factory_yml.as_deref() else {
        return RepoResolution::Ready(plan_only_context(branch, agents_md, &snapshot.markers));
    };
    let raw = strip_bom(raw);
    if raw.trim().is_empty() {
        return RepoResolution::Ready(plan_only_context(branch, agents_md, &snapshot.markers));
    }
    match parse_factory_yml(raw) {
        Ok(config) => RepoResolution::Ready(RepoContext {
            mode: RunMode::Execute,
            default_branch: branch,
            config: Some(config),
            agents_md,
            intake_comment: None,
            config_error: None,
        }),
        Err(fault) => RepoResolution::Invalid(invalid_context(branch, fault)),
    }
}

/// Sandbox gate for one command.
///
/// Returns [`CommandDenial::PlanOnly`] without implying the sandbox was
/// started. Returns [`CommandDenial::NotAllowed`] when `program` is outside
/// the resolved allowlist. Callers must not call the sandbox after `Err`.
pub fn authorize_command(repo: &RepoContext, program: &str) -> Result<(), CommandDenial> {
    if repo.mode != RunMode::Execute {
        return Err(CommandDenial::PlanOnly);
    }
    let Some(config) = &repo.config else {
        return Err(CommandDenial::PlanOnly);
    };
    if config.allows(program) {
        Ok(())
    } else {
        Err(CommandDenial::NotAllowed {
            program: program.to_owned(),
        })
    }
}

/// Truncate `AGENTS.md` on a UTF-8 boundary.
#[must_use]
pub fn truncate_agents_md(raw: &str) -> String {
    let raw = strip_bom(raw);
    if raw.len() <= AGENTS_MD_MAX_BYTES {
        return raw.to_owned();
    }
    let mut end = AGENTS_MD_MAX_BYTES;
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = raw[..end].to_owned();
    out.push_str("\n\n[AGENTS.md truncated]\n");
    out
}

fn plan_only_context(
    branch: Option<String>,
    agents_md: Option<String>,
    markers: &[String],
) -> RepoContext {
    let language = detect_language(markers);
    RepoContext {
        mode: RunMode::PlanOnly,
        intake_comment: Some(plan_only_comment(branch.as_deref(), language)),
        default_branch: branch,
        config: None,
        agents_md,
        config_error: None,
    }
}

fn invalid_context(branch: Option<String>, fault: ConfigFault) -> RepoContext {
    let intake_comment = Some(invalid_config_comment(&fault, branch.as_deref()));
    RepoContext {
        mode: RunMode::PlanOnly,
        default_branch: branch,
        config: None,
        agents_md: None,
        intake_comment,
        config_error: Some(fault),
    }
}

fn invalid_config_comment(fault: &ConfigFault, branch: Option<&str>) -> String {
    format!(
        "## Software Factory stopped at intake\n\n\
         `.github/factory.yml` on {where} is invalid at `{key}`.\n\n\
         {message}\n\n\
         The run failed at intake. No plan was written and the sandbox was not started.\n\n\
         See docs/factory-config.md.\n",
        where = where_read(branch),
        key = fault.key,
        message = fault.message,
    )
}

fn plan_only_comment(branch: Option<&str>, language: RepoLanguage) -> String {
    let mut comment = format!(
        "## Software Factory is in plan-only mode\n\n\
         No `.github/factory.yml` was found on {where}, so this run will plan only. \
         The sandbox was not started.\n\n\
         Add this file on the default branch. A pull request branch is not read.\n\n\
         Detected language: {language}.\n\n",
        where = where_read(branch),
    );
    match language {
        RepoLanguage::Rust => push_example(&mut comment, "Rust", RUST_EXAMPLE),
        RepoLanguage::Node => push_example(&mut comment, "Node", NODE_EXAMPLE),
        RepoLanguage::Python => push_example(&mut comment, "Python", PYTHON_EXAMPLE),
        RepoLanguage::Unknown => {
            push_example(&mut comment, "Rust", RUST_EXAMPLE);
            push_example(&mut comment, "Node", NODE_EXAMPLE);
            push_example(&mut comment, "Python", PYTHON_EXAMPLE);
        }
    }
    comment.push_str(
        "`AGENTS.md` on the same branch, when present, is advisory context for the plan. \
         Executable settings belong in `.github/factory.yml`.\n",
    );
    comment
}

fn push_example(comment: &mut String, title: &str, example: &str) {
    let _ = write!(
        comment,
        "### {title}\n\n```yaml\n{example}```\n\n",
        example = example
    );
}

fn where_read(branch: Option<&str>) -> String {
    match branch {
        Some(branch) => format!("the default branch `{branch}`"),
        None => "the repository default branch".to_owned(),
    }
}

fn check_yaml_syntax(raw: &str) -> Result<(), ConfigFault> {
    reject_anchors_and_aliases(raw)?;
    reject_duplicate_keys(raw)
}

fn reject_anchors_and_aliases(raw: &str) -> Result<(), ConfigFault> {
    let chars: Vec<char> = raw.chars().collect();
    let mut index = 0;
    let mut token_start = true;
    while index < chars.len() {
        let current = chars[index];
        if current == '\'' || current == '"' {
            index = skip_quoted(&chars, index);
            token_start = false;
            continue;
        }
        if current == '#' && token_start {
            index = skip_comment(&chars, index);
            token_start = true;
            continue;
        }
        if current == '\n' || current.is_whitespace() {
            index += 1;
            token_start = true;
            continue;
        }
        if matches!(current, '[' | ']' | '{' | '}' | ',') {
            index += 1;
            token_start = true;
            continue;
        }
        if current == '-'
            && token_start
            && chars
                .get(index + 1)
                .is_some_and(|next| next.is_whitespace())
        {
            index += 1;
            token_start = true;
            continue;
        }
        if current == ':' && colon_separates_value(&chars, index) {
            index += 1;
            token_start = true;
            continue;
        }
        if token_start && (current == '&' || current == '*') {
            return Err(ConfigFault::new(
                "factory.yml",
                "YAML aliases and anchors are not allowed",
            ));
        }
        token_start = false;
        index += 1;
    }
    Ok(())
}

fn reject_duplicate_keys(raw: &str) -> Result<(), ConfigFault> {
    let chars: Vec<char> = raw.chars().collect();
    let mut scan = KeyScan {
        chars: &chars,
        index: 0,
        column: 0,
    };
    scan.block_mapping(0, "")
}

struct KeyScan<'a> {
    chars: &'a [char],
    index: usize,
    column: usize,
}

impl KeyScan<'_> {
    fn block_mapping(&mut self, indent: usize, path: &str) -> Result<(), ConfigFault> {
        let mut keys = HashSet::new();
        loop {
            self.skip_to_content();
            if self.done() || self.column < indent {
                return Ok(());
            }
            if self.starts_list_item() {
                return Ok(());
            }
            let key = self.read_key()?;
            if key.is_empty() {
                return Ok(());
            }
            if !keys.insert(key.clone()) {
                return Err(duplicate_key(path, &key));
            }
            self.skip_inline_space();
            let child = child_path(path, &key);
            if self.peek() == Some('{') {
                self.bump();
                self.flow_mapping(&child)?;
            } else if self.peek() == Some('[') {
                self.skip_flow_collection('[', ']')?;
            } else if self.peek() == Some('\n') || self.peek() == Some('#') || self.peek().is_none()
            {
                if self.nested_block_is_mapping(indent) {
                    let nested_indent = self.column;
                    self.block_mapping(nested_indent, &child)?;
                } else {
                    self.skip_indented_block(indent);
                }
            } else {
                self.skip_plain(false)?;
            }
        }
    }

    fn flow_mapping(&mut self, path: &str) -> Result<(), ConfigFault> {
        let mut keys = HashSet::new();
        loop {
            self.skip_to_content();
            if self.done() {
                return Ok(());
            }
            if self.peek() == Some('}') {
                self.bump();
                return Ok(());
            }
            let key = self.read_key()?;
            if !keys.insert(key.clone()) {
                return Err(duplicate_key(path, &key));
            }
            self.skip_inline_space();
            let child = child_path(path, &key);
            if self.peek() == Some('{') {
                self.bump();
                self.flow_mapping(&child)?;
            } else if self.peek() == Some('[') {
                self.skip_flow_collection('[', ']')?;
            } else {
                self.skip_plain(true)?;
            }
            self.skip_inline_space();
            if self.peek() == Some(',') {
                self.bump();
            }
        }
    }

    fn nested_block_is_mapping(&mut self, parent_indent: usize) -> bool {
        let saved_index = self.index;
        let saved_column = self.column;
        self.skip_to_content();
        let mapping = !self.done() && self.column > parent_indent && self.looks_like_key();
        if !mapping {
            self.index = saved_index;
            self.column = saved_column;
        }
        mapping
    }

    fn looks_like_key(&self) -> bool {
        if self.starts_list_item() {
            return false;
        }
        let mut index = self.index;
        let mut quote: Option<char> = None;
        while index < self.chars.len() && self.chars[index] != '\n' {
            let current = self.chars[index];
            if let Some(mark) = quote {
                if current == mark {
                    quote = None;
                }
                index += 1;
                continue;
            }
            if current == '\'' || current == '"' {
                quote = Some(current);
                index += 1;
                continue;
            }
            if current == '#' {
                return false;
            }
            if current == ':' && colon_separates_value(self.chars, index) {
                return true;
            }
            index += 1;
        }
        false
    }

    fn read_key(&mut self) -> Result<String, ConfigFault> {
        let mut key = String::new();
        loop {
            if self.done() || self.at_key_colon() {
                if self.at_key_colon() {
                    self.bump();
                }
                break;
            }
            let Some(current) = self.bump() else {
                break;
            };
            if current == '\n' || current == '#' {
                break;
            }
            if current == '\'' || current == '"' {
                key.push_str(&self.quoted(current));
            } else {
                key.push(current);
            }
        }
        Ok(key.trim().to_owned())
    }

    fn quoted(&mut self, mark: char) -> String {
        let mut text = String::new();
        if mark == '\'' {
            while let Some(current) = self.bump() {
                if current == '\'' {
                    if self.peek() == Some('\'') {
                        self.bump();
                        text.push('\'');
                    } else {
                        break;
                    }
                } else {
                    text.push(current);
                }
            }
            return text;
        }
        let mut escaped = false;
        while let Some(current) = self.bump() {
            if escaped {
                text.push(current);
                escaped = false;
                continue;
            }
            if current == '\\' {
                escaped = true;
                continue;
            }
            if current == '"' {
                break;
            }
            text.push(current);
        }
        text
    }

    fn skip_plain(&mut self, flow: bool) -> Result<(), ConfigFault> {
        loop {
            if self.done() {
                return Ok(());
            }
            let current = self.chars[self.index];
            if current == '\'' || current == '"' {
                self.bump();
                let _ = self.quoted(current);
                continue;
            }
            if current == '#' {
                self.skip_comment();
                continue;
            }
            if current == '{' || current == '[' {
                let end = if current == '{' { '}' } else { ']' };
                self.bump();
                self.skip_flow_collection_from(end)?;
                continue;
            }
            if flow && (current == ',' || current == '}' || current == ']') {
                return Ok(());
            }
            if !flow && current == '\n' {
                return Ok(());
            }
            self.bump();
        }
    }

    fn skip_flow_collection(&mut self, open: char, close: char) -> Result<(), ConfigFault> {
        if self.peek() == Some(open) {
            self.bump();
        }
        self.skip_flow_collection_from(close)
    }

    fn skip_flow_collection_from(&mut self, close: char) -> Result<(), ConfigFault> {
        let mut depth = 1;
        while let Some(current) = self.bump() {
            if current == '\'' || current == '"' {
                let _ = self.quoted(current);
                continue;
            }
            if current == '#' {
                self.skip_comment();
                continue;
            }
            if current == close {
                depth -= 1;
                if depth == 0 {
                    return Ok(());
                }
            } else if (close == '}' && current == '{') || (close == ']' && current == '[') {
                depth += 1;
            }
        }
        Ok(())
    }

    fn skip_indented_block(&mut self, parent_indent: usize) {
        loop {
            let saved_index = self.index;
            let saved_column = self.column;
            self.skip_to_content();
            if self.done() || self.column <= parent_indent {
                self.index = saved_index;
                self.column = saved_column;
                return;
            }
            while self.peek().is_some_and(|current| current != '\n') {
                if self.peek() == Some('\'') || self.peek() == Some('"') {
                    let mark = self.bump().unwrap_or('"');
                    let _ = self.quoted(mark);
                } else {
                    self.bump();
                }
            }
        }
    }

    fn skip_to_content(&mut self) {
        loop {
            self.skip_inline_space();
            if self.peek() == Some('#') {
                self.skip_comment();
            }
            if self.peek() == Some('\n') {
                self.bump();
                continue;
            }
            break;
        }
    }

    fn skip_inline_space(&mut self) {
        while self
            .peek()
            .is_some_and(|current| current == ' ' || current == '\t')
        {
            self.bump();
        }
    }

    fn skip_comment(&mut self) {
        while self.peek().is_some_and(|current| current != '\n') {
            self.bump();
        }
    }

    fn starts_list_item(&self) -> bool {
        self.chars.get(self.index) == Some(&'-')
            && self
                .chars
                .get(self.index + 1)
                .is_some_and(|next| next.is_whitespace())
    }

    fn at_key_colon(&self) -> bool {
        self.chars.get(self.index) == Some(&':') && colon_separates_value(self.chars, self.index)
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.index).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let current = self.peek()?;
        self.index += 1;
        if current == '\n' {
            self.column = 0;
        } else {
            self.column += 1;
        }
        Some(current)
    }

    fn done(&self) -> bool {
        self.index >= self.chars.len()
    }
}

fn duplicate_key(path: &str, key: &str) -> ConfigFault {
    let name = if path.is_empty() {
        key.to_owned()
    } else {
        format!("{path}.{key}")
    };
    ConfigFault::new(name, format!("mapping key `{key}` is duplicated"))
}

fn child_path(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_owned()
    } else {
        format!("{path}.{key}")
    }
}

fn skip_quoted(chars: &[char], start: usize) -> usize {
    let mark = chars[start];
    let mut index = start + 1;
    if mark == '\'' {
        while index < chars.len() {
            if chars[index] == '\'' {
                if chars.get(index + 1) == Some(&'\'') {
                    index += 2;
                    continue;
                }
                return index + 1;
            }
            index += 1;
        }
        return index;
    }
    let mut escaped = false;
    while index < chars.len() {
        let current = chars[index];
        index += 1;
        if escaped {
            escaped = false;
            continue;
        }
        if current == '\\' {
            escaped = true;
            continue;
        }
        if current == '"' {
            break;
        }
    }
    index
}

fn skip_comment(chars: &[char], start: usize) -> usize {
    let mut index = start;
    while index < chars.len() && chars[index] != '\n' {
        index += 1;
    }
    index
}

fn colon_separates_value(chars: &[char], index: usize) -> bool {
    match chars.get(index + 1) {
        None => true,
        Some(next) if next.is_whitespace() => true,
        Some(',' | ']' | '}' | '#') => true,
        _ => false,
    }
}

fn parse_factory_yml(raw: &str) -> Result<RepoConfig, ConfigFault> {
    if raw.len() > FACTORY_YML_MAX_BYTES {
        return Err(ConfigFault::new(
            "factory.yml",
            format!("file is larger than {FACTORY_YML_MAX_BYTES} bytes"),
        ));
    }
    check_yaml_syntax(raw)?;
    let value: Value = serde_yaml::from_str(raw).map_err(|error| {
        ConfigFault::new(
            "factory.yml",
            format!(
                "YAML could not be parsed: {}",
                truncate(&error.to_string(), 300)
            ),
        )
    })?;
    if !value.is_object() {
        return Err(ConfigFault::new(
            "factory.yml",
            "document must be a mapping",
        ));
    }
    if let Some(key) = first_unknown_key(&value) {
        return Err(ConfigFault::new(
            key.clone(),
            format!("`{key}` is not a factory.yml key"),
        ));
    }
    validate_schema(&value)?;
    build_config(&value)
}

fn validate_schema(instance: &Value) -> Result<(), ConfigFault> {
    let schema: Value = serde_json::from_str(SCHEMA).expect("factory config schema is JSON");
    let validator = jsonschema::draft202012::options()
        .build(&schema)
        .expect("factory config schema compiles");
    let Some(error) = validator.iter_errors(instance).next() else {
        return Ok(());
    };
    Err(fault_from_schema(&error))
}

fn fault_from_schema(error: &jsonschema::ValidationError<'_>) -> ConfigFault {
    use jsonschema::error::ValidationErrorKind;
    let pointer = error.instance_path().as_str();
    let key = match error.kind() {
        ValidationErrorKind::AdditionalProperties { unexpected } => {
            let name = unexpected
                .first()
                .map(String::as_str)
                .unwrap_or("factory.yml");
            join_key(pointer, name)
        }
        ValidationErrorKind::Required { property } => {
            join_key(pointer, property.as_str().unwrap_or("factory.yml"))
        }
        _ => pointer_to_key(pointer),
    };
    let message = match error.kind() {
        ValidationErrorKind::AdditionalProperties { unexpected } => {
            let name = unexpected.first().map(String::as_str).unwrap_or("property");
            format!("`{name}` is not a factory.yml key")
        }
        ValidationErrorKind::Required { property } => format!("{property} is required"),
        ValidationErrorKind::Constant { expected_value } => format!("must be {expected_value}"),
        ValidationErrorKind::Pattern { .. } => "has the wrong form".to_owned(),
        ValidationErrorKind::Type { .. } => "has the wrong type".to_owned(),
        ValidationErrorKind::MinItems { limit } => format!("must contain at least {limit} item"),
        ValidationErrorKind::Minimum { .. } | ValidationErrorKind::Maximum { .. } => {
            "is outside the allowed range".to_owned()
        }
        _ => truncate(&error.to_string(), 300),
    };
    ConfigFault::new(key, message)
}

fn build_config(value: &Value) -> Result<RepoConfig, ConfigFault> {
    let version = value.get("version").and_then(Value::as_u64).unwrap_or(0);
    if version != 1 {
        return Err(ConfigFault::new("version", "must be 1"));
    }
    let image = value
        .get("image")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    if image.is_empty() {
        return Err(ConfigFault::new("image", "must be an image name and tag"));
    }
    let allowed_commands = string_list(value, "allowed_commands")?;
    let setup = match value.get("setup") {
        None => Vec::new(),
        Some(_) => command_list(value, "setup")?,
    };
    let test = command_list(value, "test")?;
    ensure_allowed(&setup, "setup", &allowed_commands)?;
    ensure_allowed(&test, "test", &allowed_commands)?;
    Ok(RepoConfig {
        version: 1,
        image,
        setup,
        test,
        allowed_commands,
        limits: limits_of(value)?,
        paths: paths_of(value)?,
    })
}

fn ensure_allowed(
    commands: &[RepoCommand],
    key: &str,
    allowed: &[String],
) -> Result<(), ConfigFault> {
    for (index, command) in commands.iter().enumerate() {
        if !allowed.iter().any(|name| name == &command.program) {
            return Err(ConfigFault::new(
                format!("{key}[{index}]"),
                format!("program `{}` is not in `allowed_commands`", command.program),
            ));
        }
    }
    Ok(())
}

fn command_list(value: &Value, key: &str) -> Result<Vec<RepoCommand>, ConfigFault> {
    let items = value
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| ConfigFault::new(key, "must be an array of commands"))?;
    items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let raw = item
                .as_str()
                .ok_or_else(|| ConfigFault::new(format!("{key}[{index}]"), "must be a string"))?;
            split_command(raw)
                .map_err(|message| ConfigFault::new(format!("{key}[{index}]"), message))
        })
        .collect()
}

fn split_command(raw: &str) -> Result<RepoCommand, String> {
    let mut parts = raw.split(' ');
    let Some(program) = parts.next().filter(|part| !part.is_empty()) else {
        return Err("must name a program".to_owned());
    };
    let args: Vec<String> = parts.map(str::to_owned).collect();
    if args.iter().any(String::is_empty) {
        return Err("must use single spaces between arguments".to_owned());
    }
    Ok(RepoCommand {
        program: program.to_owned(),
        args,
        raw: raw.to_owned(),
    })
}

fn string_list(value: &Value, key: &str) -> Result<Vec<String>, ConfigFault> {
    let items = value
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| ConfigFault::new(key, "must be an array of strings"))?;
    items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            item.as_str()
                .map(str::to_owned)
                .ok_or_else(|| ConfigFault::new(format!("{key}[{index}]"), "must be a string"))
        })
        .collect()
}

fn limits_of(value: &Value) -> Result<RepoLimits, ConfigFault> {
    let limits = value.get("limits").and_then(Value::as_object);
    let max_test_attempts = match limits.and_then(|map| map.get("max_test_attempts")) {
        None => DEFAULT_MAX_TEST_ATTEMPTS,
        Some(raw) => u32::try_from(raw.as_u64().unwrap_or(0)).unwrap_or(0),
    };
    if !(1..=20).contains(&max_test_attempts) {
        return Err(ConfigFault::new(
            "limits.max_test_attempts",
            "must be from 1 to 20",
        ));
    }
    let command_timeout_seconds = match limits
        .and_then(|map| map.get("command_timeout"))
        .and_then(Value::as_str)
    {
        None => DEFAULT_COMMAND_TIMEOUT_SECONDS,
        Some(raw) => parse_duration(
            raw,
            "limits.command_timeout",
            1,
            MAX_COMMAND_TIMEOUT_SECONDS,
            "must be from 1s to 60m",
        )?,
    };
    let run_timeout_seconds = match limits
        .and_then(|map| map.get("run_timeout"))
        .and_then(Value::as_str)
    {
        None => DEFAULT_RUN_TIMEOUT_SECONDS,
        Some(raw) => parse_duration(
            raw,
            "limits.run_timeout",
            MIN_RUN_TIMEOUT_SECONDS,
            MAX_RUN_TIMEOUT_SECONDS,
            "must be from 1m to 3h",
        )?,
    };
    if command_timeout_seconds > run_timeout_seconds {
        return Err(ConfigFault::new(
            "limits.command_timeout",
            "command_timeout must not be longer than run_timeout",
        ));
    }
    Ok(RepoLimits {
        max_test_attempts,
        command_timeout_seconds,
        run_timeout_seconds,
    })
}

fn parse_duration(
    raw: &str,
    key: &str,
    min_seconds: u64,
    max_seconds: u64,
    range_message: &str,
) -> Result<u64, ConfigFault> {
    let Some(unit_at) = raw.len().checked_sub(1) else {
        return Err(ConfigFault::new(key, range_message));
    };
    let (number, unit) = raw.split_at(unit_at);
    let Ok(value) = number.parse::<u64>() else {
        return Err(ConfigFault::new(key, "must be a duration such as 10m"));
    };
    let seconds = match unit {
        "s" => Some(value),
        "m" => value.checked_mul(60),
        "h" => value.checked_mul(3_600),
        _ => None,
    };
    let Some(seconds) = seconds else {
        return Err(ConfigFault::new(key, "must be a duration such as 10m"));
    };
    if seconds < min_seconds || seconds > max_seconds {
        return Err(ConfigFault::new(key, range_message));
    }
    Ok(seconds)
}

fn paths_of(value: &Value) -> Result<RepoPaths, ConfigFault> {
    let mut deny = Vec::new();
    if let Some(paths) = value.get("paths")
        && let Some(list) = paths.get("deny").and_then(Value::as_array)
    {
        for (index, item) in list.iter().enumerate() {
            let pattern = item.as_str().ok_or_else(|| {
                ConfigFault::new(format!("paths.deny[{index}]"), "must be a string")
            })?;
            if !valid_glob(pattern) {
                return Err(ConfigFault::new(
                    format!("paths.deny[{index}]"),
                    "glob must be a relative pattern without `..`",
                ));
            }
            if !deny.iter().any(|existing| existing == pattern) {
                deny.push(pattern.to_owned());
            }
        }
    }
    for required in SAFETY_DENY {
        if !deny.iter().any(|pattern| pattern == required) {
            deny.push(required.to_owned());
        }
    }
    Ok(RepoPaths { deny })
}

fn valid_glob(pattern: &str) -> bool {
    !pattern.is_empty()
        && !pattern.starts_with('/')
        && !pattern.contains('\\')
        && !pattern.contains("..")
        && pattern.chars().all(|c| !c.is_control())
}

fn normalize_agents(raw: Option<&str>) -> Option<String> {
    let raw = strip_bom(raw?);
    if raw.trim().is_empty() {
        None
    } else {
        Some(truncate_agents_md(raw))
    }
}

fn blank_to_none(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn strip_bom(text: &str) -> &str {
    text.strip_prefix('\u{feff}').unwrap_or(text)
}

fn first_unknown_key(value: &Value) -> Option<String> {
    let object = value.as_object()?;
    for key in object.keys() {
        if !matches!(
            key.as_str(),
            "version" | "image" | "setup" | "test" | "allowed_commands" | "limits" | "paths"
        ) {
            return Some(key.clone());
        }
    }
    if let Some(limits) = object.get("limits").and_then(Value::as_object) {
        for key in limits.keys() {
            if !matches!(
                key.as_str(),
                "max_test_attempts" | "command_timeout" | "run_timeout"
            ) {
                return Some(format!("limits.{key}"));
            }
        }
    }
    if let Some(paths) = object.get("paths").and_then(Value::as_object) {
        for key in paths.keys() {
            if key != "deny" {
                return Some(format!("paths.{key}"));
            }
        }
    }
    None
}

fn pointer_to_key(pointer: &str) -> String {
    let trimmed = pointer.trim_start_matches('/');
    if trimmed.is_empty() {
        return "factory.yml".to_owned();
    }
    let mut key = String::new();
    for (index, segment) in trimmed.split('/').enumerate() {
        let segment = decode_pointer(segment);
        let numeric = !segment.is_empty() && segment.chars().all(|c| c.is_ascii_digit());
        if index > 0 && numeric {
            key.push('[');
            key.push_str(&segment);
            key.push(']');
        } else {
            if index > 0 {
                key.push('.');
            }
            key.push_str(&segment);
        }
    }
    if key.is_empty() {
        "factory.yml".to_owned()
    } else {
        key
    }
}

fn join_key(pointer: &str, name: &str) -> String {
    if pointer.trim_start_matches('/').is_empty() {
        name.to_owned()
    } else {
        format!("{}.{}", pointer_to_key(pointer), name)
    }
}

fn decode_pointer(segment: &str) -> String {
    segment.replace("~1", "/").replace("~0", "~")
}

fn truncate(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = text[..end].to_owned();
    out.push_str("...");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(factory_yml: Option<&str>, markers: &[&str]) -> RepoSnapshot {
        RepoSnapshot {
            default_branch: Some("main".to_owned()),
            factory_yml: factory_yml.map(str::to_owned),
            factory_read_error: None,
            agents_md: None,
            markers: markers.iter().map(|marker| (*marker).to_owned()).collect(),
        }
    }

    fn ready(snapshot: &RepoSnapshot) -> RepoContext {
        match resolve_repo(snapshot) {
            RepoResolution::Ready(context) => context,
            RepoResolution::Invalid(context) => {
                panic!(
                    "expected a ready config, got {}",
                    context.config_error.expect("fault")
                )
            }
        }
    }

    fn invalid(snapshot: &RepoSnapshot) -> ConfigFault {
        match resolve_repo(snapshot) {
            RepoResolution::Invalid(context) => context.config_error.expect("fault"),
            RepoResolution::Ready(_) => panic!("expected an invalid config"),
        }
    }

    #[test]
    fn published_examples_match_the_docs_and_resolve() {
        let doc = include_str!("../../../docs/factory-config.md");
        for example in [RUST_EXAMPLE, NODE_EXAMPLE, PYTHON_EXAMPLE] {
            assert!(doc.contains(example.trim_end()));
            let context = ready(&snapshot(Some(example), &[]));
            assert_eq!(context.mode, RunMode::Execute);
            let config = context.config.expect("config");
            assert_eq!(config.version, 1);
            assert!(
                config
                    .paths
                    .deny
                    .iter()
                    .any(|pattern| pattern == ".github/workflows/**")
            );
            assert!(
                config
                    .paths
                    .deny
                    .iter()
                    .any(|pattern| pattern == "**/*.pem")
            );
            assert_eq!(config.limits.command_timeout_seconds, 600);
            assert_eq!(config.limits.run_timeout_seconds, 45 * 60);
            assert_eq!(config.limits.max_test_attempts, 3);
        }
    }

    #[test]
    fn rust_example_splits_the_test_command() {
        let context = ready(&snapshot(Some(RUST_EXAMPLE), &["Cargo.toml"]));
        let config = context.config.expect("config");
        assert_eq!(config.image, "rust:1.85");
        assert_eq!(config.test[0].program, "cargo");
        assert_eq!(
            config.test[0].args,
            vec!["test".to_owned(), "--workspace".to_owned()]
        );
        assert_eq!(config.allowed_commands, vec!["cargo".to_owned()]);
    }

    #[test]
    fn unknown_key_is_named() {
        let fault = invalid(&snapshot(Some("network: true\nversion: 1\n"), &[]));
        assert_eq!(fault.key, "network");
        assert!(fault.message.contains("network"));
        let context = match resolve_repo(&snapshot(Some("network: true\n"), &[])) {
            RepoResolution::Invalid(context) => context,
            RepoResolution::Ready(_) => panic!("invalid"),
        };
        let comment = context.intake_comment.expect("comment");
        assert!(comment.contains("`network`"));
        assert!(comment.contains("failed at intake"));
        assert!(comment.contains("sandbox was not started"));
    }

    #[test]
    fn wrong_version_names_version() {
        let yaml = RUST_EXAMPLE.replace("version: 1", "version: 2");
        let fault = invalid(&snapshot(Some(&yaml), &[]));
        assert_eq!(fault.key, "version");
        let comment = match resolve_repo(&snapshot(Some(&yaml), &[])) {
            RepoResolution::Invalid(context) => context.intake_comment.expect("comment"),
            RepoResolution::Ready(_) => panic!("invalid"),
        };
        assert!(comment.contains("`version`"));
    }

    #[test]
    fn a_command_outside_the_allowlist_names_the_command_key() {
        let yaml = r#"
version: 1
image: rust:1.85
test:
  - cargo test
allowed_commands:
  - git
"#;
        let fault = invalid(&snapshot(Some(yaml), &[]));
        assert_eq!(fault.key, "test[0]");
        assert!(fault.message.contains("cargo"));
    }

    #[test]
    fn shell_syntax_names_the_command_key() {
        let yaml = r#"
version: 1
image: rust:1.85
test:
  - "cargo test; rm -rf /"
allowed_commands:
  - cargo
"#;
        let fault = invalid(&snapshot(Some(yaml), &[]));
        assert_eq!(fault.key, "test[0]");
    }

    #[test]
    fn command_timeout_cannot_exceed_the_run() {
        let yaml = r#"
version: 1
image: rust:1.85
test:
  - cargo test
allowed_commands:
  - cargo
limits:
  command_timeout: 30m
  run_timeout: 10m
"#;
        let fault = invalid(&snapshot(Some(yaml), &[]));
        assert_eq!(fault.key, "limits.command_timeout");
    }

    #[test]
    fn a_bad_duration_names_the_limit() {
        let yaml = r#"
version: 1
image: rust:1.85
test:
  - cargo test
allowed_commands:
  - cargo
limits:
  command_timeout: 10minutes
"#;
        let fault = invalid(&snapshot(Some(yaml), &[]));
        assert_eq!(fault.key, "limits.command_timeout");
    }

    #[test]
    fn omitted_limits_and_paths_use_the_safe_defaults() {
        let yaml = r#"
version: 1
image: rust:1.85
test:
  - cargo test
allowed_commands:
  - cargo
"#;
        let config = ready(&snapshot(Some(yaml), &[])).config.expect("config");
        assert_eq!(config.limits.max_test_attempts, 3);
        assert_eq!(config.limits.command_timeout_seconds, 600);
        assert_eq!(config.limits.run_timeout_seconds, 45 * 60);
        assert_eq!(
            config.paths.deny,
            vec![".github/workflows/**".to_owned(), "**/*.pem".to_owned()]
        );
    }

    #[test]
    fn user_deny_patterns_keep_the_safety_globs() {
        let yaml = r#"
version: 1
image: rust:1.85
test:
  - cargo test
allowed_commands:
  - cargo
paths:
  deny:
    - secret/**
    - ".github/workflows/**"
"#;
        let config = ready(&snapshot(Some(yaml), &[])).config.expect("config");
        assert_eq!(
            config.paths.deny,
            vec![
                "secret/**".to_owned(),
                ".github/workflows/**".to_owned(),
                "**/*.pem".to_owned()
            ]
        );
    }

    #[test]
    fn a_parent_directory_glob_is_rejected() {
        let yaml = r#"
version: 1
image: rust:1.85
test:
  - cargo test
allowed_commands:
  - cargo
paths:
  deny:
    - "../secret"
"#;
        let fault = invalid(&snapshot(Some(yaml), &[]));
        assert_eq!(fault.key, "paths.deny[0]");
    }

    #[test]
    fn yaml_anchors_are_rejected_before_parsing() {
        let fault = invalid(&snapshot(Some("version: &a 1\n"), &[]));
        assert_eq!(fault.key, "factory.yml");
        assert!(fault.message.contains("aliases"));
        let alias = format!("{RUST_EXAMPLE}value: *a\n");
        let fault = invalid(&snapshot(Some(&alias), &[]));
        assert_eq!(fault.key, "factory.yml");
    }

    #[test]
    fn an_ampersand_in_a_comment_or_a_quote_is_not_an_anchor() {
        let yaml = r#"
# R&D setup
version: 1
image: "rust:1.85"
test:
  - cargo test
allowed_commands:
  - cargo
"#;
        let config = ready(&snapshot(Some(yaml), &[])).config.expect("config");
        assert_eq!(config.image, "rust:1.85");
    }

    #[test]
    fn a_duplicated_mapping_key_is_rejected_in_either_order() {
        for yaml in [
            "version: 1\nversion: 2\nimage: rust:1.85\ntest: [\"cargo test\"]\nallowed_commands: [\"cargo\"]\n",
            "version: 2\nversion: 1\nimage: rust:1.85\ntest: [\"cargo test\"]\nallowed_commands: [\"cargo\"]\n",
        ] {
            let fault = invalid(&snapshot(Some(yaml), &[]));
            assert_eq!(fault.key, "version");
            assert!(fault.message.contains("duplicated"));
        }
        let yaml = r#"
version: 1
image: rust:1.85
test: ["cargo test"]
allowed_commands: ["cargo"]
limits: { command_timeout: 10m, command_timeout: 1m }
"#;
        let fault = invalid(&snapshot(Some(yaml), &[]));
        assert_eq!(fault.key, "limits.command_timeout");
    }

    #[test]
    fn flow_style_limits_still_resolve() {
        let yaml = r#"
version: 1
image: rust:1.85
setup: ["cargo fetch"]
test: ["cargo test --workspace"]
allowed_commands: ["cargo"]
limits: { max_test_attempts: 3, command_timeout: 10m, run_timeout: 45m }
paths: { deny: [".github/workflows/**", "**/*.pem"] }
"#;
        let config = ready(&snapshot(Some(yaml), &[])).config.expect("config");
        assert_eq!(config.limits.command_timeout_seconds, 600);
        assert_eq!(config.test[0].program, "cargo");
    }

    #[test]
    fn an_oversized_file_names_factory_yml() {
        let mut yaml = "version: 1\nimage: rust:1.85\n# ".to_owned();
        yaml.push_str(&"x".repeat(FACTORY_YML_MAX_BYTES));
        let fault = invalid(&snapshot(Some(&yaml), &[]));
        assert_eq!(fault.key, "factory.yml");
    }

    #[test]
    fn a_missing_file_is_plan_only_and_suggests_the_detected_language() {
        let context = ready(&snapshot(None, &["package.json", "requirements.txt"]));
        assert_eq!(context.mode, RunMode::PlanOnly);
        assert!(context.config.is_none());
        let comment = context.intake_comment.as_deref().expect("comment");
        assert!(comment.contains("plan-only"));
        assert!(comment.contains("sandbox was not started"));
        assert!(comment.contains("Detected language: Node."));
        assert!(comment.contains("npm test"));
        assert!(!comment.contains("cargo test --workspace"));
        assert!(authorize_command(&context, "npm").is_err());
    }

    #[test]
    fn cargo_toml_wins_over_package_json() {
        let context = ready(&snapshot(None, &["package.json", "Cargo.toml"]));
        let comment = context.intake_comment.expect("comment");
        assert!(comment.contains("Detected language: Rust."));
        assert!(comment.contains("cargo test --workspace"));
    }

    #[test]
    fn an_unknown_language_includes_every_example() {
        let context = ready(&snapshot(None, &["README.md"]));
        let comment = context.intake_comment.expect("comment");
        assert!(comment.contains("Detected language: unknown."));
        assert!(comment.contains("cargo test --workspace"));
        assert!(comment.contains("npm test"));
        assert!(comment.contains("pytest"));
    }

    #[test]
    fn agents_md_is_truncated_on_a_character_boundary_and_kept_for_planning() {
        let mut text = "ä".repeat(AGENTS_MD_MAX_BYTES);
        text.push('z');
        let mut snapshot = snapshot(None, &["Cargo.toml"]);
        snapshot.agents_md = Some(text);
        let context = ready(&snapshot);
        let agents = context.agents_md.expect("agents");
        assert!(agents.ends_with("[AGENTS.md truncated]\n"));
        assert!(agents.is_char_boundary(agents.len()));
        assert!(!agents.contains('z'));
    }

    #[test]
    fn short_agents_md_is_kept_whole() {
        let mut snapshot = snapshot(Some(RUST_EXAMPLE), &[]);
        snapshot.agents_md = Some("Use cargo fmt.\n".to_owned());
        let context = ready(&snapshot);
        assert_eq!(context.agents_md.as_deref(), Some("Use cargo fmt.\n"));
        assert_eq!(context.mode, RunMode::Execute);
    }

    #[test]
    fn authorize_command_refuses_programs_outside_the_allowlist() {
        let context = ready(&snapshot(Some(RUST_EXAMPLE), &[]));
        assert_eq!(authorize_command(&context, "cargo"), Ok(()));
        assert_eq!(
            authorize_command(&context, "rm"),
            Err(CommandDenial::NotAllowed {
                program: "rm".to_owned()
            })
        );
        assert_eq!(
            authorize_command(&context, "Cargo"),
            Err(CommandDenial::NotAllowed {
                program: "Cargo".to_owned()
            })
        );
    }

    #[test]
    fn a_read_error_fails_at_the_factory_yml_key() {
        let mut snapshot = snapshot(None, &[]);
        snapshot.factory_read_error =
            Some("`.github/factory.yml` on the default branch is not a file".to_owned());
        let fault = invalid(&snapshot);
        assert_eq!(fault.key, "factory.yml");
    }

    #[test]
    fn node_and_python_examples_allow_their_test_programs() {
        let node = ready(&snapshot(Some(NODE_EXAMPLE), &[]))
            .config
            .expect("node");
        assert!(node.allows("npm"));
        assert!(node.allows("npx"));
        assert_eq!(node.test[0].raw, "npm test");
        let python = ready(&snapshot(Some(PYTHON_EXAMPLE), &[]))
            .config
            .expect("python");
        assert!(python.allows("pytest"));
        assert_eq!(
            python.setup[0].args,
            vec![
                "install".to_owned(),
                "-r".to_owned(),
                "requirements.txt".to_owned()
            ]
        );
    }
}
