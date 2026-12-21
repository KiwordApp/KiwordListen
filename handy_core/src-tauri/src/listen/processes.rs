// Windows process discovery for Listen capture targets (FR-1).
//
// Eligible capture targets are user-visible top-level application windows:
// we enumerate them, resolve each process's executable name, and filter out
// everything that would make a confusing capture source (hidden windows,
// blank titles, entries whose executable name cannot be resolved, Kiword
// itself, and duplicate windows of the same process). The pure filtering
// core below is unit-tested on every platform; only the enumeration itself
// is Windows-specific.

use serde::{Deserialize, Serialize};

/// One eligible capture target (FR-1): a visible application window the
/// user can pick as the Meeting loopback source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
pub struct CaptureProcess {
    pub process_id: u32,
    pub executable_name: String,
    pub window_title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon_url: Option<String>,
}

/// A raw candidate gathered from one top-level window, before filtering.
/// `executable_name` is `None` while unresolved or when resolution failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RawWindow {
    pub process_id: u32,
    pub window_title: String,
    pub executable_name: Option<String>,
}

/// Pure filtering core (FR-1): drop blank/whitespace titles, drop entries
/// without a resolvable executable name, drop Kiword's own process, keep
/// one entry per PID (the first seen), and sort deterministically by
/// executable name, then window title (case-insensitive).
pub(crate) fn filter_eligible(candidates: Vec<RawWindow>, own_pid: u32) -> Vec<CaptureProcess> {
    let mut seen_pids = std::collections::HashSet::new();
    let mut out = Vec::new();
    for candidate in candidates {
        let title = candidate.window_title.trim();
        if title.is_empty() {
            continue;
        }
        let Some(executable_name) = candidate.executable_name.as_deref() else {
            continue;
        };
        if candidate.process_id == own_pid || candidate.process_id == 0 {
            continue;
        }
        // Keep the first window seen for a PID (EnumWindows reports in
        // Z-order, so the foreground window of the process wins).
        if !seen_pids.insert(candidate.process_id) {
            continue;
        }
        out.push(CaptureProcess {
            process_id: candidate.process_id,
            executable_name: executable_name.to_string(),
            icon_url: None,
            window_title: title.to_string(),
        });
    }
    out.sort_by(|a, b| {
        a.executable_name
            .to_lowercase()
            .cmp(&b.executable_name.to_lowercase())
            .then_with(|| a.window_title.to_lowercase().cmp(&b.window_title.to_lowercase()))
    });
    out
}

/// Enumerate eligible processes (FR-1). Errors only on enumeration failure;
/// an empty result simply means no eligible application is running.
#[cfg(windows)]
pub fn list_capture_processes() -> anyhow::Result<Vec<CaptureProcess>> {
    let own_pid = std::process::id();
    let candidates = enumerate_windows()?;
    let candidates = resolve_executable_names(candidates, own_pid);
    Ok(filter_eligible(candidates, own_pid))
}

/// Non-Windows builds never expose capture targets (FR-6); the command
/// layer surfaces this message to the UI.
#[cfg(not(windows))]
pub fn list_capture_processes() -> anyhow::Result<Vec<CaptureProcess>> {
    anyhow::bail!("meeting capture is only available on Windows")
}

/// Boundary check for the start command (FR-2): the PID the user picked
/// must still be eligible immediately before capture starts. Re-runs
/// discovery, which is cheap (one window enumeration pass).
#[cfg(windows)]
pub fn ensure_process_eligible(process_id: u32) -> anyhow::Result<()> {
    if list_capture_processes()?
        .iter()
        .any(|p| p.process_id == process_id)
    {
        Ok(())
    } else {
        anyhow::bail!("the selected process is no longer available")
    }
}

/// Non-Windows builds never accept a capture target (FR-6); the command
/// layer surfaces this message to the UI.
#[cfg(not(windows))]
pub fn ensure_process_eligible(_process_id: u32) -> anyhow::Result<()> {
    anyhow::bail!("meeting capture is only available on Windows")
}

#[cfg(windows)]
mod win_impl {
    use std::collections::HashMap;

    use windows::core::PWSTR;
    use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM};
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId,
        IsWindowVisible,
    };

    use super::RawWindow;

    /// Upper bound for a window title we keep; titles are display-only.
    const MAX_TITLE_CHARS: usize = 512;
    /// Upper bound for an image path buffer (long-path safe).
    const MAX_IMAGE_PATH_CHARS: usize = 1024;

    /// Enumerate visible top-level windows with a non-blank title.
    pub(crate) fn enumerate_windows() -> anyhow::Result<Vec<RawWindow>> {
        let mut windows: Vec<RawWindow> = Vec::new();
        let lparam = LPARAM(&mut windows as *mut Vec<RawWindow> as isize);
        // The callback only appends panic-free entries to `windows`.
        unsafe { EnumWindows(Some(enum_callback), lparam) }?;
        Ok(windows)
    }

    unsafe extern "system" fn enum_callback(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
        let out = unsafe { &mut *(lparam.0 as *mut Vec<RawWindow>) };
        if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
            return true.into();
        }
        if unsafe { GetWindowTextLengthW(hwnd) } <= 0 {
            return true.into();
        }
        let mut buf = [0u16; MAX_TITLE_CHARS];
        let written = unsafe { GetWindowTextW(hwnd, &mut buf) };
        if written <= 0 {
            return true.into();
        }
        let title = String::from_utf16_lossy(&buf[..(written as usize).min(MAX_TITLE_CHARS)]);
        if title.trim().is_empty() {
            return true.into();
        }
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        out.push(RawWindow {
            process_id: pid,
            window_title: title,
            executable_name: None,
        });
        true.into()
    }

    /// Resolve the executable name once per distinct PID (skipping Kiword
    /// itself, which is filtered out later anyway) and fill it in on every
    /// candidate of that PID.
    pub(crate) fn resolve_executable_names(
        mut candidates: Vec<RawWindow>,
        own_pid: u32,
    ) -> Vec<RawWindow> {
        let mut cache: HashMap<u32, Option<String>> = HashMap::new();
        for candidate in &mut candidates {
            if candidate.process_id == own_pid {
                continue;
            }
            let name = cache
                .entry(candidate.process_id)
                .or_insert_with(|| process_image_name(candidate.process_id));
            candidate.executable_name = name.clone();
        }
        candidates
    }

    /// Base file name of the process's executable, or `None` when the
    /// process cannot be opened (it may have exited) or queried.
    pub(crate) fn process_image_name(pid: u32) -> Option<String> {
        let path = process_image_path(pid)?;
        std::path::Path::new(&path).file_name()?.to_str().map(str::to_owned)
    }

    pub(crate) fn process_icon(pid: u32) -> Option<String> {
        packaged_icon(pid).or_else(|| executable_thumbnail(pid))
    }

    // Packaged desktop apps can register a shell logo independently of
    // their executable thumbnail. Resolve the identity from the actual PID.
    fn packaged_icon(pid: u32) -> Option<String> {
        use windows::ApplicationModel::AppInfo;
        use windows::Foundation::Size;
        use windows::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;

        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
        let mut id = [0u16; 256];
        let mut len = id.len() as u32;
        let result = unsafe { GetApplicationUserModelId(handle, &mut len, Some(PWSTR(id.as_mut_ptr()))) };
        unsafe { let _ = CloseHandle(handle); }
        result.ok().ok()?;
        let id = windows::core::HSTRING::from_wide(id.get(..(len as usize).checked_sub(1)?)?);
        let display = AppInfo::GetFromAppUserModelId(&id).ok()?.DisplayInfo().ok()?;
        let logo = display.GetLogo(Size { Width: 48.0, Height: 48.0 }).ok()?;
        let stream = logo.OpenReadAsync().ok()?.get().ok()?;
        icon_data(stream.GetInputStreamAt(0).ok()?, stream.Size().ok()?)
    }

    fn executable_thumbnail(pid: u32) -> Option<String> {
        use windows::Storage::{FileProperties::ThumbnailMode, StorageFile};
        let path = process_image_path(pid)?;
        let file = StorageFile::GetFileFromPathAsync(&path.into()).ok()?.get().ok()?;
        let thumb = file.GetThumbnailAsyncOverloadDefaultOptions(ThumbnailMode::SingleItem, 32).ok()?.get().ok()?;
        icon_data(thumb.GetInputStreamAt(0).ok()?, thumb.Size().ok()?)
    }

    fn icon_data(stream: windows::Storage::Streams::IInputStream, size: u64) -> Option<String> {
        use base64::{engine::general_purpose::STANDARD, Engine};
        use windows::Storage::Streams::DataReader;
        let size = u32::try_from(size).ok()?;
        if size == 0 || size > 512 * 1024 { return None; }
        let reader = DataReader::CreateDataReader(&stream).ok()?;
        if reader.LoadAsync(size).ok()?.get().ok()? != size { return None; }
        let mut bytes = vec![0; size as usize];
        reader.ReadBytes(&mut bytes).ok()?;
        // Some shell providers return an empty or generic MIME type.
        let mime = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") { "image/png" }
            else if bytes.starts_with(&[0xff, 0xd8, 0xff]) { "image/jpeg" }
            else if bytes.starts_with(b"BM") { "image/bmp" }
            else if bytes.starts_with(&[0, 0, 1, 0]) { "image/x-icon" }
            else if bytes.starts_with(b"GIF8") { "image/gif" }
            else { return None; };
        Some(format!("data:{mime};base64,{}", STANDARD.encode(bytes)))
    }

    fn process_image_path(pid: u32) -> Option<String> {
        let handle =
            unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
        let mut buf = [0u16; MAX_IMAGE_PATH_CHARS];
        let mut len = buf.len() as u32;
        let queried = unsafe {
            QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_WIN32,
                PWSTR(buf.as_mut_ptr()),
                &mut len,
            )
        };
        unsafe { let _ = CloseHandle(handle); };
        queried.ok()?;
        let full = String::from_utf16_lossy(&buf[..(len as usize).min(MAX_IMAGE_PATH_CHARS)]);
        Some(full)
    }
}

#[cfg(windows)]
pub(crate) use win_impl::{enumerate_windows, resolve_executable_names, process_icon, process_image_name};

#[cfg(test)]
mod tests {
    use super::{filter_eligible, CaptureProcess, RawWindow};

    fn raw(pid: u32, title: &str, exe: Option<&str>) -> RawWindow {
        RawWindow {
            process_id: pid,
            window_title: title.to_string(),
            executable_name: exe.map(str::to_string),
        }
    }

    /// Kiword's own process id used across these tests.
    const OWN: u32 = 4242;

    #[test]
    fn drops_hidden_outputs_blank_titles() {
        // Hidden windows never become candidates (checked at enumeration);
        // blank/whitespace titles are dropped by the filter.
        let out = filter_eligible(
            vec![raw(1, "", Some("a.exe")), raw(2, "   ", Some("b.exe"))],
            OWN,
        );
        assert!(out.is_empty());
    }

    #[test]
    fn drops_unresolved_executable_names() {
        let out = filter_eligible(vec![raw(7, "Teams", None)], OWN);
        assert!(out.is_empty());
    }

    #[test]
    fn drops_own_process_and_zero_pid() {
        let out = filter_eligible(
            vec![raw(OWN, "Kiword", Some("kiword.exe")), raw(0, "System", Some("x.exe"))],
            OWN,
        );
        assert!(out.is_empty());
    }

    #[test]
    fn keeps_first_window_per_pid() {
        let out = filter_eligible(
            vec![
                raw(9, "Meeting Window", Some("teams.exe")),
                raw(9, "Second Window", Some("teams.exe")),
            ],
            OWN,
        );
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].window_title, "Meeting Window");
    }

    #[test]
    fn sorts_by_executable_then_title_case_insensitive() {
        let out = filter_eligible(
            vec![
                raw(3, "zoom chat", Some("Zoom.exe")),
                raw(1, "Alpha", Some("teams.exe")),
                raw(2, "beta", Some("TEAMS.EXE")),
            ],
            OWN,
        );
        let exes: Vec<(String, String)> = out
            .iter()
            .map(|p: &CaptureProcess| (p.executable_name.clone(), p.window_title.clone()))
            .collect();
        assert_eq!(
            exes,
            vec![
                ("teams.exe".to_string(), "Alpha".to_string()),
                ("TEAMS.EXE".to_string(), "beta".to_string()),
                ("Zoom.exe".to_string(), "zoom chat".to_string()),
            ]
        );
    }

    #[test]
    fn trims_titles_in_output() {
        let out = filter_eligible(vec![raw(5, "  Padded Title  ", Some("app.exe"))], OWN);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].window_title, "Padded Title");
    }
}
