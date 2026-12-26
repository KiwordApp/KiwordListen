//! Local files attached to Agent Chat messages.
//!
//! Files dropped or picked in the composer are copied into a per-conversation
//! directory under the portable-aware data root
//! (`attachments/agent-chat/<session_id>/`). Stored names carry a UUID prefix
//! so they never collide or reuse unsafe original names; the agent only ever
//! receives local paths.

use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use specta::Type;
use tauri::AppHandle;

use super::event::TurnAttachment;

const AGENT_CHAT_DIR: &str = "agent-chat";

/// Largest single attachment accepted.
pub const MAX_ATTACHMENT_BYTES: u64 = 50 * 1024 * 1024;

/// Most files one save call may copy.
const MAX_ATTACHMENTS_PER_CALL: usize = 20;

/// Longest original file name kept in the stored name.
const MAX_NAME_CHARS: usize = 120;

/// One copied attachment as returned to the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AgentAttachment {
    /// Stored file name inside the session's attachment directory.
    pub file_name: String,
    /// Original display name shown to the user.
    pub name: String,
    /// File size in bytes.
    pub size: u64,
}

/// The agent-chat attachments root, nested under the app's attachments dir so
/// note attachments and chat attachments share one local data location.
pub fn root(app: &AppHandle) -> Result<PathBuf, tauri::Error> {
    Ok(crate::listen::attachments::root(app)?.join(AGENT_CHAT_DIR))
}

/// Copies each source path into the session's attachment directory. On error
/// the copies made by this call are removed and no partial result is returned.
pub fn save(
    root: &Path,
    session_id: &str,
    paths: &[PathBuf],
) -> Result<Vec<AgentAttachment>> {
    if paths.len() > MAX_ATTACHMENTS_PER_CALL {
        bail!("too many attachments in one request");
    }
    let dir = session_dir(root, session_id)?;
    std::fs::create_dir_all(&dir).context("create attachment directory")?;
    let mut saved = Vec::with_capacity(paths.len());
    let mut created: Vec<PathBuf> = Vec::with_capacity(paths.len());
    for path in paths {
        match copy_one(&dir, path) {
            Ok((attachment, stored)) => {
                created.push(stored);
                saved.push(attachment);
            }
            Err(error) => {
                for file in &created {
                    let _ = std::fs::remove_file(file);
                }
                // Drop the directory too when this call was the first writer.
                let _ = std::fs::remove_dir(&dir);
                return Err(error);
            }
        }
    }
    Ok(saved)
}

fn copy_one(dir: &Path, source: &Path) -> Result<(AgentAttachment, PathBuf)> {
    if !source.is_absolute() {
        bail!("attachment path must be absolute");
    }
    let metadata = std::fs::metadata(source).context("read attachment metadata")?;
    if !metadata.is_file() {
        bail!("attachment is not a file");
    }
    if metadata.len() > MAX_ATTACHMENT_BYTES {
        bail!(
            "attachment is larger than the {} MiB limit",
            MAX_ATTACHMENT_BYTES / (1024 * 1024)
        );
    }
    let original = source
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.trim().is_empty())
        .ok_or_else(|| anyhow!("attachment has no file name"))?;
    let stored_name = format!("{}_{}", uuid::Uuid::new_v4(), safe_name(original));
    let stored = dir.join(&stored_name);
    std::fs::copy(source, &stored).context("copy attachment file")?;
    Ok((
        AgentAttachment {
            file_name: stored_name,
            name: original.to_string(),
            size: metadata.len(),
        },
        stored,
    ))
}

/// Validates the saved file names of one send and maps them to absolute paths.
pub fn resolve_for_send(
    root: &Path,
    session_id: &str,
    file_names: &[String],
) -> Result<Vec<TurnAttachment>> {
    let dir = session_dir(root, session_id)?;
    let mut attachments = Vec::with_capacity(file_names.len());
    for file_name in file_names {
        if !is_plain_file_name(file_name) {
            bail!("invalid attachment name");
        }
        let path = dir.join(file_name);
        if !path.is_file() {
            bail!("attachment is missing");
        }
        attachments.push(TurnAttachment {
            name: display_name(file_name),
            path: path.to_string_lossy().into_owned(),
        });
    }
    Ok(attachments)
}

/// Removes one saved attachment; a missing file is not an error.
pub fn remove(root: &Path, session_id: &str, file_name: &str) -> Result<()> {
    if !is_plain_file_name(file_name) {
        bail!("invalid attachment name");
    }
    let path = session_dir(root, session_id)?.join(file_name);
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).context("remove attachment file"),
    }
}

/// Deletes a conversation's attachment directory, best-effort.
pub fn remove_session(root: &Path, session_id: &str) {
    let Ok(dir) = session_dir(root, session_id) else {
        return;
    };
    if let Err(error) = std::fs::remove_dir_all(&dir) {
        if error.kind() != std::io::ErrorKind::NotFound {
            log::warn!(
                "failed to remove agent attachment directory {}: {error}",
                dir.display()
            );
        }
    }
}

fn session_dir(root: &Path, session_id: &str) -> Result<PathBuf> {
    if !is_plain_file_name(session_id) {
        bail!("invalid session id");
    }
    Ok(root.join(session_id))
}

/// Rejects empty names, `.`/`..`, and anything with a path separator or a
/// control character.
fn is_plain_file_name(value: &str) -> bool {
    if value.is_empty() || value == "." || value == ".." {
        return false;
    }
    !value
        .chars()
        .any(|c| c == '/' || c == '\\' || c == '\0' || c.is_control())
}

/// Recovers the original name from a stored `<uuid>_<name>` file name.
fn display_name(file_name: &str) -> String {
    file_name
        .split_once('_')
        .map(|(_, name)| name.to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| file_name.to_string())
}

/// Keeps the original name readable while replacing path separators, Windows
/// reserved characters, and control characters.
fn safe_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
                || c.is_control()
            {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    let truncated: String = trimmed.chars().take(MAX_NAME_CHARS).collect();
    if truncated.is_empty() {
        "file".to_string()
    } else {
        truncated
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn save_copies_files_into_the_session_directory() {
        let root = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();
        let notes = source(sources.path(), "会议纪要.txt", b"hello");

        let saved = save(root.path(), "s1", &[notes]).unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].name, "会议纪要.txt");
        assert_eq!(saved[0].size, 5);
        // The stored name is prefixed with a UUID and keeps the readable name.
        let stored = root.path().join("s1").join(&saved[0].file_name);
        assert_eq!(std::fs::read(&stored).unwrap(), b"hello");
        let (prefix, rest) = saved[0].file_name.split_once('_').unwrap();
        assert!(uuid::Uuid::parse_str(prefix).is_ok());
        assert_eq!(rest, "会议纪要.txt");
    }

    #[test]
    fn save_rejects_directories_and_oversized_files_without_creating_a_directory() {
        let root = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();

        assert!(save(root.path(), "s1", &[sources.path().to_path_buf()]).is_err());
        assert!(!root.path().join("s1").exists());

        let big = sources.path().join("big.bin");
        std::fs::File::create(&big)
            .unwrap()
            .set_len(MAX_ATTACHMENT_BYTES + 1)
            .unwrap();
        assert!(save(root.path(), "s1", &[big]).is_err());
        assert!(!root.path().join("s1").exists());
    }

    #[test]
    fn save_cleans_up_earlier_copies_when_a_later_file_fails() {
        let root = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();
        let good = source(sources.path(), "good.txt", b"ok");
        let missing = sources.path().join("missing.txt");

        assert!(save(root.path(), "s1", &[good, missing]).is_err());
        let remaining: Vec<_> = std::fs::read_dir(root.path().join("s1"))
            .map(|entries| entries.filter_map(|entry| entry.ok()).collect())
            .unwrap_or_default();
        assert!(remaining.is_empty());
    }

    #[test]
    fn resolve_for_send_maps_saved_names_to_absolute_paths() {
        let root = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();
        let notes = source(sources.path(), "agenda.md", b"# agenda");
        let saved = save(root.path(), "s1", &[notes]).unwrap();

        let resolved =
            resolve_for_send(root.path(), "s1", &[saved[0].file_name.clone()]).unwrap();
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].name, "agenda.md");
        assert!(Path::new(&resolved[0].path).is_absolute());
        assert!(Path::new(&resolved[0].path).is_file());
    }

    #[test]
    fn resolve_for_send_rejects_traversal_and_missing_files() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("s1")).unwrap();
        for name in [
            "../other/file.txt",
            "..\\other\\file.txt",
            "sub/file.txt",
            "..",
            "",
            "missing.txt",
        ] {
            assert!(
                resolve_for_send(root.path(), "s1", &[name.to_string()]).is_err(),
                "{name:?} should be rejected"
            );
        }
        assert!(resolve_for_send(root.path(), "../s1", &[]).is_err());
    }

    #[test]
    fn remove_deletes_one_file_and_remove_session_clears_the_directory() {
        let root = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();
        let first = source(sources.path(), "first.txt", b"1");
        let second = source(sources.path(), "second.txt", b"2");
        let saved = save(root.path(), "s1", &[first, second]).unwrap();

        remove(root.path(), "s1", &saved[0].file_name).unwrap();
        assert!(!root.path().join("s1").join(&saved[0].file_name).exists());
        assert!(root.path().join("s1").join(&saved[1].file_name).exists());
        // Removing a missing file stays silent.
        remove(root.path(), "s1", &saved[0].file_name).unwrap();

        remove_session(root.path(), "s1");
        assert!(!root.path().join("s1").exists());
    }
}
