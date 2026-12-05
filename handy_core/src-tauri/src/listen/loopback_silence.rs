// Detects a meeting app whose audio process loopback cannot hear.
//
// Windows process loopback never carries render streams tagged
// `AudioCategory_Communications`, in INCLUDE and EXCLUDE mode alike
// (measured 2026-10-19: a Communications test tone reads exactly zero while
// the same tone without the category is captured, and the process-loopback
// client exposes no IAudioClient2 to change that). VoIP apps such as new
// Teams tag their call audio that way, so the loopback track records pure
// digital zero for the whole call while the app's render sessions meter
// real speech.
//
// This module is the pure decision core; the Windows monitor that feeds it
// lives in `adapters::win_loopback`. A positive detection asks the capture
// worker to fall back to the default render device's loopback, which does
// carry Communications streams. Only when that fallback fails too is
// `ListenLoopbackSilentEvent` broadcast so the UI can tell the user.

/// Session peak at or above which the target app counts as audibly playing
/// (about -40 dBFS; call speech meters 0.3-0.9).
pub const TARGET_ACTIVE_PEAK: f32 = 0.01;

/// Evidence windows (about one second each) required before the deafness is
/// confirmed.
pub const REPORT_AFTER_WINDOWS: u32 = 3;

/// One observation window of the loopback track.
#[derive(Debug, Clone, Copy, Default)]
pub struct LoopbackWindow {
    /// Frames the loopback capture delivered during the window.
    pub captured_frames: u64,
    /// Whether any delivered sample was non-zero.
    pub heard_audio: bool,
    /// Loudest peak of the target process tree's active render sessions
    /// during the window; 0 when nothing plays or the meters are unavailable.
    pub target_peak: f32,
}

/// Fires exactly once per capture when process loopback stayed pure digital
/// zero while the target app was audibly playing for `REPORT_AFTER_WINDOWS`
/// windows — proof the capture cannot hear the call. Any non-zero sample
/// proves the capture works and resets the evidence; windows in which the
/// target is quiet are neutral, so pauses between sentences neither count
/// nor reset.
#[derive(Debug, Default)]
pub struct LoopbackSilenceDetector {
    evidence: u32,
    reported: bool,
}

impl LoopbackSilenceDetector {
    /// Feed one window; true exactly once, when the evidence is complete
    /// and the device-loopback fallback must be requested.
    pub fn observe(&mut self, window: &LoopbackWindow) -> bool {
        if self.reported {
            return false;
        }
        if window.heard_audio {
            self.evidence = 0;
            return false;
        }
        if window.captured_frames == 0 || window.target_peak < TARGET_ACTIVE_PEAK {
            return false;
        }
        self.evidence += 1;
        self.reported = self.evidence >= REPORT_AFTER_WINDOWS;
        self.reported
    }
}

/// Broadcast when the meeting app is audibly playing but every capture path
/// failed: process loopback stayed digitally silent and the device-loopback
/// fallback could not be activated, so the other participants are not being
/// transcribed.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, specta::Type, tauri_specta::Event)]
pub struct ListenLoopbackSilentEvent {
    pub process_id: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(frames: u64, heard: bool, peak: f32) -> LoopbackWindow {
        LoopbackWindow {
            captured_frames: frames,
            heard_audio: heard,
            target_peak: peak,
        }
    }

    /// Loopback delivering zeros while the target plays audibly.
    fn blind() -> LoopbackWindow {
        window(48_000, false, 0.5)
    }

    #[test]
    fn silent_loopback_with_an_audible_target_reports_after_the_threshold() {
        let mut detector = LoopbackSilenceDetector::default();
        for _ in 1..REPORT_AFTER_WINDOWS {
            assert!(!detector.observe(&blind()));
        }
        assert!(detector.observe(&blind()));
    }

    #[test]
    fn reports_only_once() {
        let mut detector = LoopbackSilenceDetector::default();
        let reports = (0..20).filter(|_| detector.observe(&blind())).count();
        assert_eq!(reports, 1);
    }

    #[test]
    fn loopback_that_hears_audio_never_reports() {
        let mut detector = LoopbackSilenceDetector::default();
        for _ in 0..20 {
            assert!(!detector.observe(&window(48_000, true, 0.5)));
        }
    }

    #[test]
    fn any_audible_sample_resets_the_evidence() {
        let mut detector = LoopbackSilenceDetector::default();
        for _ in 1..REPORT_AFTER_WINDOWS {
            assert!(!detector.observe(&blind()));
        }
        // e.g. a Teams notification chime rendered outside the call stream
        assert!(!detector.observe(&window(48_000, true, 0.5)));
        for _ in 1..REPORT_AFTER_WINDOWS {
            assert!(!detector.observe(&blind()));
        }
        assert!(detector.observe(&blind()));
    }

    #[test]
    fn quiet_target_windows_neither_count_nor_reset() {
        let mut detector = LoopbackSilenceDetector::default();
        let pause = window(48_000, false, 0.0);
        assert!(!detector.observe(&blind()));
        assert!(!detector.observe(&pause));
        assert!(!detector.observe(&blind()));
        assert!(!detector.observe(&pause));
        assert!(detector.observe(&blind()));
    }

    #[test]
    fn target_below_the_activity_threshold_never_reports() {
        let mut detector = LoopbackSilenceDetector::default();
        for _ in 0..20 {
            assert!(!detector.observe(&window(48_000, false, TARGET_ACTIVE_PEAK / 2.0)));
        }
    }

    #[test]
    fn a_stalled_capture_is_not_evidence() {
        let mut detector = LoopbackSilenceDetector::default();
        for _ in 0..20 {
            assert!(!detector.observe(&window(0, false, 0.5)));
        }
    }
}
