//! Source snapshots.
//!
//! The control plane fetches the repo with its own short-lived token and
//! hands the sandbox a directory or a tarball. There is no git URL here, so
//! a token cannot land in `.git/config`. Import still drops `.git` and known
//! credential filenames in case the caller included them.

/// Bytes or a directory the control plane already fetched.
#[derive(Debug, Clone)]
pub enum SourceSnapshot {
    /// A directory tree on the factory host. `.git` is not copied.
    Directory(std::path::PathBuf),
    /// A tar archive, optionally gzip-compressed.
    Tarball(Vec<u8>),
}

const SECRET_PREFIXES: &[&str] = &[
    "GITHUB_",
    "FACTORY_",
    "OPENAI_",
    "ANTHROPIC_",
    "LLM_",
    "DAGGER_",
    "_EXPERIMENTAL_DAGGER_",
    "AZURE_OPENAI_",
];

/// True for environment names that must not enter a sandbox.
#[must_use]
pub fn secret_env_key(key: &str) -> bool {
    let key = key.to_ascii_uppercase();
    SECRET_PREFIXES.iter().any(|prefix| key.starts_with(prefix))
}

/// Drop secret variables. The Dagger backend passes no host environment;
/// this is the check for any explicit overlay.
#[must_use]
pub fn scrub_env(vars: impl IntoIterator<Item = (String, String)>) -> Vec<(String, String)> {
    vars.into_iter()
        .filter(|(key, _)| !secret_env_key(key))
        .collect()
}

/// File names that are credentials rather than source.
#[must_use]
pub fn credential_file_name(name: &str) -> bool {
    matches!(
        name,
        ".git-credentials" | ".netrc" | ".pypirc" | "id_rsa" | "id_dsa" | "id_ecdsa" | "id_ed25519"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_environment_names_are_removed() {
        let kept = scrub_env([
            ("PATH".to_owned(), "/usr/bin".to_owned()),
            ("GITHUB_TOKEN".to_owned(), "ghs_secret".to_owned()),
            ("FACTORY_API_TOKEN".to_owned(), "local".to_owned()),
            ("OPENAI_API_KEY".to_owned(), "sk-test".to_owned()),
            ("ANTHROPIC_API_KEY".to_owned(), "sk-ant".to_owned()),
            ("LLM_API_KEY".to_owned(), "llm".to_owned()),
            ("DAGGER_SESSION_TOKEN".to_owned(), "session".to_owned()),
            ("DAGGER_SESSION_PORT".to_owned(), "1234".to_owned()),
            ("HOME".to_owned(), "/workspace".to_owned()),
        ]);
        let keys: Vec<_> = kept.into_iter().map(|(key, _)| key).collect();
        assert_eq!(keys, vec!["PATH".to_owned(), "HOME".to_owned()]);
    }
}
