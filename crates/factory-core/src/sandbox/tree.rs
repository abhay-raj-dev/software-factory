//! Workspace tree import, read, write, and diff.
//!
//! The copy on disk is what a backend uploads. The original file map is the
//! diff baseline and does not move when the workspace is edited.

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use super::SandboxError;
use super::source::{SourceSnapshot, credential_file_name};

const MAX_FILE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_TREE_BYTES: u64 = 256 * 1024 * 1024;

/// Sanitized snapshot plus later edits.
pub struct PreparedTree {
    root: TempDir,
    original: BTreeMap<String, Vec<u8>>,
}

impl PreparedTree {
    /// Copy `source`, dropping `.git` and credential files.
    ///
    /// # Errors
    ///
    /// Returns [`SandboxError`] when the snapshot cannot be read or is too large.
    pub fn prepare(source: &SourceSnapshot) -> Result<Self, SandboxError> {
        let root = TempDir::new()?;
        let mut total = 0_u64;
        match source {
            SourceSnapshot::Directory(path) => copy_dir(path, root.path(), &mut total)?,
            SourceSnapshot::Tarball(bytes) => extract_tarball(bytes, root.path(), &mut total)?,
        }
        let mut tree = Self {
            root,
            original: BTreeMap::new(),
        };
        tree.original = snapshot(tree.root.path())?;
        Ok(tree)
    }

    /// Directory that should be uploaded to the engine.
    #[must_use]
    pub fn root(&self) -> &Path {
        self.root.path()
    }

    /// Read a relative path.
    ///
    /// # Errors
    ///
    /// Returns [`SandboxError::InvalidPath`] or [`SandboxError::NotFound`].
    pub fn read(&self, path: &str) -> Result<Vec<u8>, SandboxError> {
        let relative = check_workspace_path(path)?;
        let full = self.root.path().join(&relative);
        if !full.is_file() {
            return Err(SandboxError::NotFound { path: relative });
        }
        fs::read(&full).map_err(io_error)
    }

    /// Write a relative path, creating parent directories.
    ///
    /// # Errors
    ///
    /// Returns [`SandboxError::InvalidPath`] for credential paths and escapes.
    pub fn write(&mut self, path: &str, bytes: &[u8]) -> Result<(), SandboxError> {
        let relative = check_workspace_path(path)?;
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(SandboxError::SourceTooLarge);
        }
        let full = self.root.path().join(&relative);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).map_err(io_error)?;
            set_dir_mode(parent)?;
        }
        fs::write(&full, bytes).map_err(io_error)?;
        set_file_mode(&full, false)?;
        Ok(())
    }

    /// Replace the working tree with an engine export, keeping the baseline.
    ///
    /// # Errors
    ///
    /// Returns [`SandboxError`] when the export cannot be copied.
    pub fn replace_with_export(&mut self, exported: &Path) -> Result<(), SandboxError> {
        clear_children(self.root.path())?;
        let mut total = 0_u64;
        copy_dir(exported, self.root.path(), &mut total)?;
        Ok(())
    }

    /// Unified diff from the imported snapshot to the current tree.
    ///
    /// # Errors
    ///
    /// Returns [`SandboxError`] when the working tree cannot be read.
    pub fn diff(&self) -> Result<String, SandboxError> {
        let current = snapshot(self.root.path())?;
        Ok(render_diff(&self.original, &current))
    }
}

/// Refuse absolute paths, `..`, `.git`, and credential file names.
///
/// # Errors
///
/// Returns [`SandboxError::InvalidPath`] when `path` is not a workspace path.
pub fn check_workspace_path(path: &str) -> Result<String, SandboxError> {
    if path.is_empty() || path.contains('\0') || path.starts_with('/') || path.starts_with('\\') {
        return Err(SandboxError::InvalidPath {
            path: path.to_owned(),
        });
    }
    let mut parts = Vec::new();
    for part in path.split(['/', '\\']) {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." || part == ".git" || credential_file_name(part) {
            return Err(SandboxError::InvalidPath {
                path: path.to_owned(),
            });
        }
        parts.push(part);
    }
    if parts.is_empty() {
        return Err(SandboxError::InvalidPath {
            path: path.to_owned(),
        });
    }
    Ok(parts.join("/"))
}

fn render_diff(before: &BTreeMap<String, Vec<u8>>, after: &BTreeMap<String, Vec<u8>>) -> String {
    let mut paths: BTreeMap<&str, ()> = BTreeMap::new();
    for path in before.keys().chain(after.keys()) {
        paths.insert(path.as_str(), ());
    }
    let mut diff = String::new();
    for path in paths.into_keys() {
        let old = before.get(path).map(Vec::as_slice);
        let new = after.get(path).map(Vec::as_slice);
        if old == new {
            continue;
        }
        diff.push_str(&unified(path, old, new));
    }
    diff
}

fn unified(path: &str, before: Option<&[u8]>, after: Option<&[u8]>) -> String {
    let header = format!("diff --git a/{path} b/{path}\n");
    if is_binary(before) || is_binary(after) {
        return format!("{header}Binary files a/{path} and b/{path} differ\n");
    }
    let old = before
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .unwrap_or("");
    let new = after
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .unwrap_or("");
    let old_lines = split_lines(old);
    let new_lines = split_lines(new);
    let (old_label, new_label) = match (before, after) {
        (None, Some(_)) => ("/dev/null".to_owned(), format!("b/{path}")),
        (Some(_), None) => (format!("a/{path}"), "/dev/null".to_owned()),
        _ => (format!("a/{path}"), format!("b/{path}")),
    };
    let mut body = format!("{header}--- {old_label}\n+++ {new_label}\n");
    body.push_str(&format!(
        "@@ -{},{} +{},{} @@\n",
        if old_lines.is_empty() { 0 } else { 1 },
        old_lines.len(),
        if new_lines.is_empty() { 0 } else { 1 },
        new_lines.len()
    ));
    for line in old_lines {
        push_line(&mut body, '-', line);
    }
    for line in new_lines {
        push_line(&mut body, '+', line);
    }
    body
}

fn push_line(body: &mut String, marker: char, line: &str) {
    body.push(marker);
    body.push_str(line);
    if !line.ends_with('\n') {
        body.push('\n');
        body.push_str("\\ No newline at end of file\n");
    }
}

fn split_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        Vec::new()
    } else {
        text.split_inclusive('\n').collect()
    }
}

fn is_binary(bytes: Option<&[u8]>) -> bool {
    bytes.is_some_and(|bytes| bytes.contains(&0))
}

fn snapshot(root: &Path) -> Result<BTreeMap<String, Vec<u8>>, SandboxError> {
    let mut files = BTreeMap::new();
    walk_files(root, root, &mut files)?;
    Ok(files)
}

fn walk_files(
    root: &Path,
    dir: &Path,
    files: &mut BTreeMap<String, Vec<u8>>,
) -> Result<(), SandboxError> {
    if !dir.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(dir).map_err(io_error)? {
        let entry = entry.map_err(io_error)?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(io_error)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            walk_files(root, &path, files)?;
            continue;
        }
        if !meta.is_file() {
            continue;
        }
        let relative = path
            .strip_prefix(root)
            .map_err(|_| SandboxError::InvalidPath {
                path: path.display().to_string(),
            })?
            .to_string_lossy()
            .replace('\\', "/");
        files.insert(relative, fs::read(&path).map_err(io_error)?);
    }
    Ok(())
}

fn copy_dir(src: &Path, dst: &Path, total: &mut u64) -> Result<(), SandboxError> {
    fs::create_dir_all(dst).map_err(io_error)?;
    set_dir_mode(dst)?;
    if !src.exists() {
        return Err(SandboxError::Engine {
            message: format!("source directory {} was not found", src.display()),
        });
    }
    for entry in fs::read_dir(src).map_err(io_error)? {
        let entry = entry.map_err(io_error)?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name == ".git" || credential_file_name(name) {
            continue;
        }
        let from = entry.path();
        let meta = fs::symlink_metadata(&from).map_err(io_error)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        let to = dst.join(name);
        if meta.is_dir() {
            copy_dir(&from, &to, total)?;
        } else if meta.is_file() {
            copy_file(&from, &to, meta.len(), total)?;
        }
    }
    Ok(())
}

fn copy_file(from: &Path, to: &Path, len: u64, total: &mut u64) -> Result<(), SandboxError> {
    if len > MAX_FILE_BYTES || total.saturating_add(len) > MAX_TREE_BYTES {
        return Err(SandboxError::SourceTooLarge);
    }
    *total += len;
    let mode = fs::metadata(from)
        .map(|meta| file_is_executable(&meta))
        .unwrap_or(false);
    fs::copy(from, to).map_err(io_error)?;
    set_file_mode(to, mode)?;
    Ok(())
}

fn extract_tarball(bytes: &[u8], root: &Path, total: &mut u64) -> Result<(), SandboxError> {
    if bytes.starts_with(&[0x1f, 0x8b]) {
        let decoder = flate2::read::GzDecoder::new(std::io::Cursor::new(bytes));
        extract_archive(decoder, root, total)
    } else {
        extract_archive(std::io::Cursor::new(bytes), root, total)
    }
}

fn extract_archive<R: Read>(reader: R, root: &Path, total: &mut u64) -> Result<(), SandboxError> {
    let mut archive = tar::Archive::new(reader);
    let entries = archive.entries().map_err(io_error)?;
    for entry in entries {
        let mut entry = entry.map_err(io_error)?;
        let path = entry.path().map_err(io_error)?.into_owned();
        if !safe_archive_path(&path) {
            continue;
        }
        let kind = entry.header().entry_type();
        let relative = path.to_string_lossy().replace('\\', "/");
        let target = root.join(&relative);
        if kind.is_dir() {
            fs::create_dir_all(&target).map_err(io_error)?;
            set_dir_mode(&target)?;
            continue;
        }
        if !kind.is_file() {
            continue;
        }
        let size = entry.header().size().map_err(io_error)?;
        if size > MAX_FILE_BYTES || total.saturating_add(size) > MAX_TREE_BYTES {
            return Err(SandboxError::SourceTooLarge);
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(io_error)?;
            set_dir_mode(parent)?;
        }
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes).map_err(io_error)?;
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(SandboxError::SourceTooLarge);
        }
        *total += bytes.len() as u64;
        fs::write(&target, &bytes).map_err(io_error)?;
        let executable = entry
            .header()
            .mode()
            .map(|mode| mode & 0o111 != 0)
            .unwrap_or(false);
        set_file_mode(&target, executable)?;
    }
    Ok(())
}

fn safe_archive_path(path: &Path) -> bool {
    let mut saw_part = false;
    for part in path.components() {
        match part {
            std::path::Component::Normal(name) => {
                let Some(name) = name.to_str() else {
                    return false;
                };
                if name == ".git" || credential_file_name(name) {
                    return false;
                }
                saw_part = true;
            }
            std::path::Component::CurDir => {}
            _ => return false,
        }
    }
    saw_part
}

fn clear_children(root: &Path) -> Result<(), SandboxError> {
    if !root.exists() {
        fs::create_dir_all(root).map_err(io_error)?;
        return Ok(());
    }
    for entry in fs::read_dir(root).map_err(io_error)? {
        let entry = entry.map_err(io_error)?;
        let path = entry.path();
        if path.is_dir() {
            fs::remove_dir_all(&path).map_err(io_error)?;
        } else {
            fs::remove_file(&path).map_err(io_error)?;
        }
    }
    Ok(())
}

fn set_dir_mode(path: &Path) -> Result<(), SandboxError> {
    // The sandbox user is not root. Directories have to be writable by
    // other so that user can create build output.
    set_mode(path, 0o777)
}

fn set_file_mode(path: &Path, executable: bool) -> Result<(), SandboxError> {
    // The sandbox user is unprivileged. Group and other need read, and
    // execute when the source file was executable, so `nobody` can run tests
    // and write new files.
    let mode = if executable { 0o755 } else { 0o666 };
    set_mode(path, mode)
}

fn set_mode(path: &Path, mode: u32) -> Result<(), SandboxError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).map_err(io_error)?;
    }
    let _ = (path, mode);
    Ok(())
}

fn file_is_executable(meta: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        false
    }
}

fn io_error(error: std::io::Error) -> SandboxError {
    SandboxError::Engine {
        message: error.to_string(),
    }
}

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Result<Self, SandboxError> {
        let path = std::env::temp_dir().join(format!("factory-sandbox-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).map_err(io_error)?;
        Ok(Self(path))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_drops_git_config_and_keeps_source() {
        let dir = std::env::temp_dir().join(format!("factory-src-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(dir.join(".git")).unwrap();
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(
            dir.join(".git/config"),
            "[remote \"origin\"]\n\turl = https://x-access-token:ghs_testsecret@github.com/acme/widget.git\n",
        )
        .unwrap();
        fs::write(
            dir.join(".git-credentials"),
            "https://user:token@github.com\n",
        )
        .unwrap();
        fs::write(dir.join(".netrc"), "machine github.com password secret\n").unwrap();
        fs::write(dir.join("src/app.txt"), "hello\n").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc/passwd", dir.join("src/escape")).unwrap();

        let source = SourceSnapshot::Directory(dir.clone());
        let mut tree = PreparedTree::prepare(&source).expect("prepare");
        assert_eq!(tree.read("src/app.txt").expect("source"), b"hello\n");
        assert_eq!(
            tree.read(".git/config").expect_err("git").code(),
            "invalid_path"
        );
        assert!(!tree.root().join(".git").exists());
        assert!(!tree.root().join(".git-credentials").exists());
        assert!(!tree.root().join(".netrc").exists());
        assert!(!tree.root().join("src/escape").exists());
        let leaked = fs::read_to_string(tree.root().join("src/app.txt")).unwrap();
        assert!(!leaked.contains("ghs_testsecret"));

        tree.write("src/app.txt", b"hello world\n").expect("write");
        let error = tree
            .write(".git/config", b"token")
            .expect_err("no git write");
        assert_eq!(error.code(), "invalid_path");
        let diff = tree.diff().expect("diff");
        assert!(
            diff.contains("diff --git a/src/app.txt b/src/app.txt"),
            "{diff}"
        );
        assert!(diff.contains("-hello\n"), "{diff}");
        assert!(diff.contains("+hello world\n"), "{diff}");
        assert!(!diff.contains("ghs_testsecret"), "{diff}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_tarball_is_imported_without_git_credentials() {
        let dir = std::env::temp_dir().join(format!("factory-tar-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(dir.join(".git")).unwrap();
        fs::write(
            dir.join(".git/config"),
            "url = https://x-access-token:ghs_tar@github.com/acme/widget.git\n",
        )
        .unwrap();
        fs::write(dir.join("README"), "fixture\n").unwrap();
        let bytes = gzip_dir(&dir);
        let tree = PreparedTree::prepare(&SourceSnapshot::Tarball(bytes)).expect("tar");
        assert_eq!(tree.read("README").expect("readme"), b"fixture\n");
        assert!(!tree.root().join(".git/config").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    fn gzip_dir(dir: &Path) -> Vec<u8> {
        let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        let mut builder = tar::Builder::new(encoder);
        builder.append_dir_all(".", dir).unwrap();
        let encoder = builder.into_inner().unwrap();
        encoder.finish().unwrap()
    }
}
