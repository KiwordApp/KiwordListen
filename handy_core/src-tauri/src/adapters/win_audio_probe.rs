// Windows audio-session probe (task 2.3): answers "is the meeting app
// actually using the microphone right now?" for the detection pipeline's
// corroboration gate.
//
// It enumerates the audio sessions of the default capture (microphone)
// device via `IAudioSessionManager2 → GetSessionEnumerator` and matches
// each session's PID (from `IAudioSessionControl2::GetProcessId`) against
// the target process and its descendants. New Teams runs some audio work
// in child processes, hence the process-tree expansion. Any failure (no
// capture device, COM error, …) degrades to `false` with a debug log —
// the gate then rejects ambiguous titles, never false-positives.

use std::collections::HashSet;

use windows::core::Interface;
use windows::Win32::{
    Foundation::CloseHandle,
    Media::Audio::{
        eCapture, eMultimedia, AudioSessionStateActive, IAudioSessionControl2,
        IAudioSessionManager2, IMMDeviceEnumerator, MMDeviceEnumerator,
    },
    System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED},
    System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    },
};

use crate::adapters::meeting_detection::audio_probe::AudioProbe;

/// Audio-session probe backed by WASAPI (see module docs).
pub struct WinAudioProbe;

impl AudioProbe for WinAudioProbe {
    fn is_active(&self, process_id: u32) -> bool {
        match active_capture_pids() {
            Ok(pids) => descendant_pids(process_id).iter().any(|pid| pids.contains(pid)),
            Err(e) => {
                log::debug!("audio probe unavailable for pid {process_id}: {e}");
                false
            }
        }
    }
}

/// PIDs currently holding an audio session on the default capture device.
fn active_capture_pids() -> windows::core::Result<HashSet<u32>> {
    // Idempotent: S_FALSE when the thread already has COM initialized.
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };

    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = enumerator.GetDefaultAudioEndpoint(eCapture, eMultimedia)?;
        let manager: IAudioSessionManager2 = device.Activate(CLSCTX_ALL, None)?;
        let sessions = manager.GetSessionEnumerator()?;

        let count = sessions.GetCount()?;
        let mut pids = HashSet::new();
        for i in 0..count {
            let Ok(control) = sessions.GetSession(i) else {
                continue;
            };
            // Only sessions actively streaming count. Meeting apps keep
            // their audio sessions registered on the device (state
            // Inactive) long after a call ends, and a stale session must
            // never corroborate an ambiguous title.
            if control.GetState() != Ok(AudioSessionStateActive) {
                continue;
            }
            let Ok(control2) = control.cast::<IAudioSessionControl2>() else {
                continue;
            };
            if let Ok(pid) = control2.GetProcessId() {
                pids.insert(pid);
            }
        }
        Ok(pids)
    }
}

/// `root` plus every descendant process, from one Toolhelp snapshot. A
/// failed snapshot degrades to just `root` (the common single-process
/// case still works).
pub(crate) fn descendant_pids(root: u32) -> HashSet<u32> {
    let mut result = HashSet::from([root]);
    let mut pairs: Vec<(u32, u32)> = Vec::new(); // (pid, parent pid)

    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            log::debug!("process snapshot failed; probing pid {root} only");
            return result;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snapshot, &mut entry).is_ok() {
            loop {
                pairs.push((entry.th32ProcessID, entry.th32ParentProcessID));
                entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
                if Process32NextW(snapshot, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snapshot);
    }

    // BFS over child links from the root.
    let mut frontier = vec![root];
    while let Some(pid) = frontier.pop() {
        for (child, parent) in &pairs {
            if *parent == pid && result.insert(*child) {
                frontier.push(*child);
            }
        }
    }
    result
}
