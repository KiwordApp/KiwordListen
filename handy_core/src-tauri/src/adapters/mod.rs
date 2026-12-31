// Cross-platform adapter abstractions for kiword Listen.
//
// These traits isolate every platform-specific capability (process loopback
// audio capture, UI Automation meeting observation) behind a common shape so
// Windows ships first and macOS can implement the same contracts later.
// Shapes follow docs/tech/speacker_resolver_pipeline.md §4 verbatim.

use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::mpsc;

use crate::listen::speaker::FarEndActivity;

pub mod meeting_detection;

/// One raw capture frame: interleaved PCM exactly as captured, at the
/// device's native sample rate and channel count. Resampling, VAD, and
/// segmentation happen downstream in the audio session, never in the
/// capture adapter.
#[derive(Debug, Clone)]
pub struct AudioChunk {
    /// Session-relative capture time in milliseconds, mapped onto the one
    /// monotonic session clock: zero at session start, pause gaps preserved
    /// across capture restarts (device-local sample counters stay private
    /// to the capture workers).
    pub capture_start_ms: u64,
    /// Interleaved f32 PCM samples.
    pub pcm_data: Vec<f32>,
    /// Native sample rate of the capture stream.
    pub sample_rate: u32,
    /// Channel count of the capture stream.
    pub channels: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpeakerSignal {
    Microphone,
    ActiveSpeaker,
}

/// A speaker activity signal reported by a meeting app's accessibility tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpeakerEvent {
    /// Observation timestamp in milliseconds since session start.
    pub timestamp_ms: u64,
    pub speaker_name: String,
    pub signal: SpeakerSignal,
    pub is_speaking: bool,
    /// True when the event describes the local user's own tile (the Teams
    /// "Myself video" prefix). Only the gallery-tile polling channel sets
    /// it; the announce channels never know about self.
    pub is_self: bool,
}

/// Audio capture abstraction: process loopback (remote side) plus the local
/// microphone. Implementations must deliver `AudioChunk`s on the provided
/// channel until [`AudioCaptureEngine::stop`] is called.
#[async_trait]
pub trait AudioCaptureEngine: Send + Sync {
    /// Capture the speaker output of the process (and its child processes)
    /// identified by `process_id` (e.g. the meeting app).
    async fn start_process_capture(
        &self,
        process_id: u32,
        tx: mpsc::Sender<AudioChunk>,
    ) -> anyhow::Result<()>;

    /// Capture the local physical microphone ("me" track).
    async fn start_mic_capture(&self, tx: mpsc::Sender<AudioChunk>) -> anyhow::Result<()>;

    /// Capture the current default render endpoint's mix (device loopback).
    /// Generic Meeting sessions without a target application use this track.
    /// Engines without device-loopback support fail through the default impl.
    async fn start_device_capture(&self, _tx: mpsc::Sender<AudioChunk>) -> anyhow::Result<()> {
        anyhow::bail!("device loopback capture is not supported by this engine")
    }

    /// Re-anchor the session-relative capture clock for a new session.
    /// Called once before the first capture start of a session so timestamps
    /// begin at zero. Pause/resume restarts skip it: the next capture epoch
    /// rebases onto the current session timestamp instead, preserving the
    /// pause gap instead of restarting at zero.
    fn begin_session(&self) {}

    /// When the captured meeting app audibly played, on the session clock;
    /// speaker attribution uses it to tell local from remote speech. `None`
    /// when the engine cannot meter the app.
    fn far_end_activity(&self) -> Option<Arc<FarEndActivity>> {
        None
    }

    /// Stop all active capture streams started by this engine.
    async fn stop(&self) -> anyhow::Result<()>;
}

/// Meeting context observation abstraction: listens to a meeting app's
/// accessibility tree and reports speaker activity.
#[async_trait]
pub trait MeetingObserver: Send + Sync {
    /// Start observing UI/accessibility events of the process identified by
    /// `process_id`, pushing [`SpeakerEvent`]s as speaking state changes.
    async fn observe(
        &self,
        process_id: u32,
        event_tx: mpsc::Sender<SpeakerEvent>,
    ) -> anyhow::Result<()>;

    /// Pull the list of currently visible (or speaking) participants.
    async fn query_visible_participants(&self, process_id: u32) -> anyhow::Result<Vec<String>>;
}

#[cfg(windows)]
mod win_loopback;

#[cfg(windows)]
pub(crate) mod win_audio_probe;

#[cfg(windows)]
mod win_uia_observer;

#[cfg(windows)]
pub use win_loopback::WinCaptureEngine;
#[cfg(windows)]
pub struct AppMeetingObserver;

#[cfg(windows)]
fn speaker_observer_for(executable: &str) -> Option<Box<dyn MeetingObserver>> {
    meeting_detection::providers::builtin_providers().into_iter()
        .filter(|provider| provider.claims_executable(executable))
        .find_map(|provider| provider.speaker_observer())
}

#[cfg(windows)]
#[async_trait]
impl MeetingObserver for AppMeetingObserver {
    async fn observe(&self, pid: u32, tx: mpsc::Sender<SpeakerEvent>) -> anyhow::Result<()> {
        if let Some(observer) = crate::listen::processes::process_image_name(pid)
            .as_deref().and_then(speaker_observer_for) {
            observer.observe(pid, tx).await?;
        }
        Ok(())
    }

    async fn query_visible_participants(&self, pid: u32) -> anyhow::Result<Vec<String>> {
        match crate::listen::processes::process_image_name(pid).as_deref().and_then(speaker_observer_for) {
            Some(observer) => observer.query_visible_participants(pid).await,
            None => Ok(Vec::new()),
        }
    }
}

#[cfg(all(test, windows))]
#[test]
fn speaker_observer_is_scoped_to_the_meeting_app() {
    assert!(speaker_observer_for("MS-Teams.exe").is_some());
    assert!(speaker_observer_for("zoom.exe").is_none());
    assert!(speaker_observer_for("chrome.exe").is_none());
}

/// Non-Windows placeholder engine: every capture request fails with a clear
/// message. It keeps the session manager constructible, so the lifecycle
/// commands stay registered and return errors instead of panicking on
/// platforms without capture support.
#[cfg(not(windows))]
#[derive(Default)]
pub struct UnsupportedCaptureEngine;

#[cfg(not(windows))]
#[async_trait]
impl AudioCaptureEngine for UnsupportedCaptureEngine {
    async fn start_process_capture(
        &self,
        _process_id: u32,
        _tx: mpsc::Sender<AudioChunk>,
    ) -> anyhow::Result<()> {
        anyhow::bail!("process capture is only available on Windows")
    }

    async fn start_mic_capture(&self, _tx: mpsc::Sender<AudioChunk>) -> anyhow::Result<()> {
        anyhow::bail!("microphone capture is only available on Windows")
    }

    async fn stop(&self) -> anyhow::Result<()> {
        Ok(())
    }
}
