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
// worker to fall back to a render endpoint's loopback, which does
// carry Communications streams. Only when that fallback fails too is
// `ListenLoopbackSilentEvent` broadcast so the UI can tell the user.

use std::time::{Duration, Instant};

/// Session peak at or above which the target app counts as audibly playing
/// (about -40 dBFS; call speech meters 0.3-0.9).
pub const TARGET_ACTIVE_PEAK: f32 = 0.01;

/// Evidence windows (about one second each) required before the deafness is
/// confirmed.
pub const REPORT_AFTER_WINDOWS: u32 = 3;

pub(crate) struct EndpointPeak {
    pub id: String,
    pub peak: f32,
}

/// Keep the current audible endpoint when it is within 20% of the loudest
/// peak. At exactly 20% below the maximum, the louder endpoint wins.
pub(crate) fn choose_endpoint(
    candidates: &[EndpointPeak],
    current: Option<&str>,
) -> Option<String> {
    let mut active = candidates
        .iter()
        .filter(|entry| entry.peak >= TARGET_ACTIVE_PEAK);
    let loudest = active.clone().max_by(|a, b| a.peak.total_cmp(&b.peak))?;
    let retained =
        active.find(|entry| Some(entry.id.as_str()) == current && entry.peak > loudest.peak * 0.8);
    Some(retained.unwrap_or(loudest).id.clone())
}

#[derive(Default)]
pub(crate) struct RetargetState {
    silent_windows: u32,
    last_request: Option<Instant>,
    requests: u32,
}

impl RetargetState {
    pub(crate) fn has_budget(&self) -> bool {
        self.requests < 10
    }
}

/// Only full, consecutive device windows count. A dead packet stream can
/// qualify even when it delivered zero frames during a window.
pub(crate) fn decide_retarget(
    state: &mut RetargetState,
    window: &LoopbackWindow,
    hosting: Option<&str>,
    current: Option<&str>,
    now: Instant,
) -> Option<String> {
    if current.is_none() || !window.silent_while_target_active() {
        state.silent_windows = 0;
        return None;
    }
    state.silent_windows = state.silent_windows.saturating_add(1);
    let hosting = hosting?;
    if state.silent_windows < 3
        || Some(hosting) == current
        || !state.has_budget()
        || state
            .last_request
            .is_some_and(|last| now.duration_since(last) < Duration::from_secs(5))
    {
        return None;
    }
    state.silent_windows = 0;
    state.requests += 1;
    state.last_request = Some(now);
    Some(hosting.to_owned())
}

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

impl LoopbackWindow {
    pub(crate) fn silent_while_target_active(&self) -> bool {
        !self.heard_audio && self.target_peak >= TARGET_ACTIVE_PEAK
    }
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
    fn endpoint_choice_filters_quiet_peaks_and_holds_close_calls() {
        let choose = |a, b, current: Option<&str>| {
            let candidates = [
                EndpointPeak {
                    id: "a".into(),
                    peak: a,
                },
                EndpointPeak {
                    id: "b".into(),
                    peak: b,
                },
            ];
            choose_endpoint(&candidates, current)
        };
        assert_eq!(choose_endpoint(&[], None), None);
        assert_eq!(choose(0.009, 0.0, Some("a")), None);
        assert_eq!(
            choose(0.009, TARGET_ACTIVE_PEAK, Some("a")).as_deref(),
            Some("b")
        );
        assert_eq!(choose(0.41, 0.5, None).as_deref(), Some("b"));
        assert_eq!(choose(0.41, 0.5, Some("a")).as_deref(), Some("a"));
        assert_eq!(choose(0.4, 0.5, Some("a")).as_deref(), Some("b"));
    }

    #[test]
    fn retarget_requires_three_consecutive_silent_windows_with_an_audible_target() {
        let mut state = RetargetState::default();
        let now = Instant::now();
        let mut observe = |w| decide_retarget(&mut state, &w, Some("b"), Some("a"), now);
        for interruption in [window(100, true, 0.5), window(0, false, 0.0)] {
            assert_eq!(observe(blind()), None);
            assert_eq!(observe(blind()), None);
            assert_eq!(observe(interruption), None);
        }
        assert_eq!(observe(blind()), None);
        assert_eq!(observe(blind()), None);
        assert_eq!(
            observe(window(0, false, TARGET_ACTIVE_PEAK)).as_deref(),
            Some("b")
        );
    }

    #[test]
    fn retarget_needs_two_known_different_endpoints() {
        for (hosting, current) in [(Some("a"), Some("a")), (None, Some("a")), (Some("b"), None)] {
            let mut state = RetargetState::default();
            for _ in 0..5 {
                let next = decide_retarget(&mut state, &blind(), hosting, current, Instant::now());
                assert_eq!(next, None);
            }
        }
    }

    #[test]
    fn retarget_spacing_and_limit_apply_across_endpoints() {
        let mut state = RetargetState::default();
        let start = Instant::now();
        let (mut current, mut hosting) = ("a", "b");
        let mut switches = Vec::new();
        for second in 0..65 {
            let decision = decide_retarget(
                &mut state,
                &blind(),
                Some(hosting),
                Some(current),
                start + Duration::from_secs(second),
            );
            if let Some(id) = decision {
                assert_eq!(id, hosting);
                switches.push(second);
                std::mem::swap(&mut current, &mut hosting);
            }
        }
        assert_eq!(switches, [2, 7, 12, 17, 22, 27, 32, 37, 42, 47]);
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
