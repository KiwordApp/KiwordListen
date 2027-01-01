//! Local image attachments for meeting notes (change
//! `add-listen-note-attachments`).
//!
//! An image inserted into a note is copied into a per-meeting directory under
//! the portable-aware data root. The note keeps a relative reference
//! `attachments/<meeting_uuid>/<uuid>.<ext>`; the absolute path stays on the
//! backend and is derived again on read (design: the note stores a relative
//! reference). The directory is keyed by the meeting's stable uuid so the
//! layout survives a database rebuild and sync.

use std::path::{Component, Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use tauri::AppHandle;

/// Directory under the data root that holds every meeting's attachments. It is
/// also the first segment of a stored reference, so the writer and the MCP
/// reader derive the same layout from different roots.
const ATTACHMENT_DIR: &str = "attachments";

/// Largest image accepted. Bytes cross IPC as a JSON number array, so the cap
/// keeps one insert from stalling the UI (design: image bytes over IPC).
const MAX_ATTACHMENT_BYTES: usize = 10 * 1024 * 1024;

/// Image extensions accepted; the original name supplies only the extension.
const ALLOWED_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "bmp"];

/// The attachments root inside the portable-aware data directory, next to
/// `listen.db` (design: store files in `<app_data_dir>/attachments`).
pub fn root(app: &AppHandle) -> Result<PathBuf, tauri::Error> {
    Ok(crate::portable::app_data_dir(app)?.join(ATTACHMENT_DIR))
}

/// Copy `bytes` in as a new attachment for `meeting_uuid` and return the
/// stored reference. The original name is used only to derive the extension;
/// the stored name is a fresh UUID (design: the UUID name is required).
pub fn save(root: &Path, meeting_uuid: &str, original_name: &str, bytes: &[u8]) -> Result<String> {
    let extension = extension_of(original_name)?;
    if bytes.len() > MAX_ATTACHMENT_BYTES {
        bail!(
            "image is larger than the {} MiB limit",
            MAX_ATTACHMENT_BYTES / (1024 * 1024)
        );
    }
    let dir = root.join(meeting_uuid);
    std::fs::create_dir_all(&dir).context("create attachment directory")?;
    let file_name = format!("{}.{}", uuid::Uuid::new_v4(), extension);
    std::fs::write(dir.join(&file_name), bytes).context("write attachment file")?;
    Ok(format!("{ATTACHMENT_DIR}/{meeting_uuid}/{file_name}"))
}

/// Turn a stored reference into an absolute path. Anything that would resolve
/// outside the attachments root is rejected instead of read (spec: attachment
/// references stay inside the attachment directory).
pub fn resolve(root: &Path, reference: &str) -> Result<PathBuf> {
    // References are written with forward slashes; a backslash is a Windows
    // separator and is never produced by `save`.
    if reference.contains('\\') {
        bail!("attachment reference must use forward slashes");
    }
    let stripped = Path::new(reference)
        .strip_prefix(ATTACHMENT_DIR)
        .map_err(|_| anyhow!("attachment reference must start with {ATTACHMENT_DIR}/"))?;
    if stripped.as_os_str().is_empty() {
        bail!("attachment reference points at the attachments root");
    }
    let mut path = root.to_path_buf();
    for component in stripped.components() {
        match component {
            Component::Normal(part) => path.push(part),
            // Root, prefix, `.` and `..` are all rejected so the result cannot
            // climb out of the attachments root.
            _ => bail!("attachment reference escapes the attachments root"),
        }
    }
    Ok(path)
}

/// Remove a meeting's attachment directory, best-effort: the meeting delete
/// must succeed even when files cannot be removed (design: a meeting delete
/// removes its attachment directory).
pub fn remove_meeting(root: &Path, meeting_uuid: &str) {
    let dir = root.join(meeting_uuid);
    if let Err(error) = std::fs::remove_dir_all(&dir) {
        if error.kind() != std::io::ErrorKind::NotFound {
            log::warn!(
                "failed to remove attachment directory {}: {error}",
                dir.display()
            );
        }
    }
}

/// The MIME type of a stored attachment reference, derived from its
/// extension. Only accepted image extensions can be stored (see
/// [`ALLOWED_EXTENSIONS`]), so the fallback never fires for a reference
/// `save` produced; it keeps the manifest total for anything else.
pub fn mime_type(reference: &str) -> &'static str {
    match reference.rsplit('.').next().unwrap_or("") {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        _ => "application/octet-stream",
    }
}

/// The lowercased extension of `name`, accepted only when it is a known image
/// type. A name without a usable extension is rejected (spec: refuse a file
/// that is not a supported image).
fn extension_of(name: &str) -> Result<String> {
    let extension = Path::new(name)
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase);
    match extension.as_deref() {
        Some(value) if ALLOWED_EXTENSIONS.contains(&value) => Ok(value.to_string()),
        _ => bail!("unsupported image type"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MEETING: &str = "0d0e0f0a-1111-4222-8333-444455556666";

    #[test]
    fn save_copies_a_valid_image_into_the_meeting_directory() {
        let root = tempfile::tempdir().unwrap();
        let reference = save(root.path(), MEETING, "whiteboard.png", &[1, 2, 3]).unwrap();

        let file_name = reference.rsplit('/').next().unwrap();
        let stored = root.path().join(MEETING).join(file_name);
        assert_eq!(std::fs::read(stored).unwrap(), vec![1, 2, 3]);
    }

    #[test]
    fn save_names_the_file_as_a_uuid_not_the_original() {
        let root = tempfile::tempdir().unwrap();
        let reference = save(root.path(), MEETING, "whiteboard photo (final).png", &[0]).unwrap();

        let file_name = reference.rsplit('/').next().unwrap();
        assert_ne!(file_name, "whiteboard photo (final).png");
        let stem = file_name.strip_suffix(".png").unwrap();
        assert!(uuid::Uuid::parse_str(stem).is_ok());
    }

    #[test]
    fn save_rejects_a_non_image_without_writing() {
        let root = tempfile::tempdir().unwrap();
        assert!(save(root.path(), MEETING, "notes.txt", &[1]).is_err());
        assert!(!root.path().join(MEETING).exists());
    }

    #[test]
    fn save_rejects_an_oversized_file_without_writing() {
        let root = tempfile::tempdir().unwrap();
        let oversized = vec![0u8; MAX_ATTACHMENT_BYTES + 1];
        assert!(save(root.path(), MEETING, "big.png", &oversized).is_err());
        assert!(!root.path().join(MEETING).exists());
    }

    #[test]
    fn resolve_accepts_a_stored_reference() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(
            resolve(root.path(), "attachments/7/abc.png").unwrap(),
            root.path().join("7").join("abc.png")
        );
    }

    #[test]
    fn resolve_rejects_references_outside_the_attachment_root() {
        let root = tempfile::tempdir().unwrap();
        for reference in [
            "attachments/../secret.png",
            "attachments/7/../../secret.png",
            "/etc/passwd",
            "C:/Windows/win.ini",
            "C:\\Windows\\win.ini",
            "other/7/abc.png",
            "attachments",
        ] {
            assert!(
                resolve(root.path(), reference).is_err(),
                "{reference} should be rejected"
            );
        }
    }

    #[test]
    fn remove_meeting_deletes_only_its_own_directory() {
        let root = tempfile::tempdir().unwrap();
        save(root.path(), MEETING, "a.png", &[1]).unwrap();
        let other = "aaabbbcc-1111-4222-8333-444455556666";
        save(root.path(), other, "b.png", &[2]).unwrap();

        remove_meeting(root.path(), MEETING);

        assert!(!root.path().join(MEETING).exists());
        assert!(root.path().join(other).exists());
    }

    #[test]
    fn remove_meeting_does_not_fail_when_removal_fails() {
        let root = tempfile::tempdir().unwrap();
        // A file where the meeting directory would be makes `remove_dir_all`
        // fail; the meeting delete must still succeed, so this stays silent.
        std::fs::write(root.path().join(MEETING), b"not a directory").unwrap();
        remove_meeting(root.path(), MEETING);
        assert!(root.path().join(MEETING).exists());
    }
}
