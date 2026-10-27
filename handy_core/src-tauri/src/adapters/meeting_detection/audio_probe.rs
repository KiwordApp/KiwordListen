// Audio corroboration gate (pipeline layer 3).
//
// A title outside the localized static-view table may be a meeting subject
// OR an uncovered view name — the window title alone cannot tell. The gate
// probes whether the meeting process currently owns an audio session: audio
// active ⇒ in-meeting, silent ⇒ not. The probe is injected as a trait so
// the decision logic is unit-testable without an OS; the Windows
// implementation (`IAudioSessionManager2` session enumeration) lives in
// `win_audio_probe.rs`.

use super::{DetectedMeeting, Outcome};

/// Read-only probe for whether a process tree currently owns an active
/// audio session (e.g. the meeting is producing sound right now).
pub trait AudioProbe: Send + Sync {
    /// True when the process (or its children) currently owns an audio
    /// session. Implementations must never panic: a failed probe means
    /// `false` (no corroboration).
    fn is_active(&self, process_id: u32) -> bool;
}

/// Pure gate decision: a known view (or a non-match) is never a meeting;
/// an ambiguous context is a meeting only when the audio probe
/// corroborates it. This is the single place the pipeline answers
/// "is this window a meeting?".
pub fn decide(
    provider_id: &'static str,
    process_id: u32,
    outcome: Outcome,
    audio_active: bool,
) -> Option<DetectedMeeting> {
    match outcome {
        Outcome::NotMeeting | Outcome::KnownView => None,
        Outcome::Ambiguous {
            meeting_title,
            user_identity,
        } if audio_active => Some(DetectedMeeting {
            provider_id,
            process_id,
            meeting_title,
            user_identity,
        }),
        Outcome::Ambiguous { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use super::decide;
    use crate::adapters::meeting_detection::{DetectedMeeting, Outcome};

    fn ambiguous() -> Outcome {
        Outcome::Ambiguous {
            meeting_title: "test".to_string(),
            user_identity: Some("user@example.com".to_string()),
        }
    }

    fn expected_meeting(pid: u32) -> DetectedMeeting {
        DetectedMeeting {
            provider_id: "teams",
            process_id: pid,
            meeting_title: "test".to_string(),
            user_identity: Some("user@example.com".to_string()),
        }
    }

    #[test]
    fn ambiguous_with_audio_is_a_meeting() {
        assert_eq!(
            decide("teams", 42, ambiguous(), true),
            Some(expected_meeting(42))
        );
    }

    #[test]
    fn ambiguous_without_audio_is_not_a_meeting() {
        assert_eq!(decide("teams", 42, ambiguous(), false), None);
    }

    #[test]
    fn known_view_is_never_a_meeting_regardless_of_audio() {
        for audio_active in [false, true] {
            assert_eq!(
                decide("teams", 42, Outcome::KnownView, audio_active),
                None
            );
        }
    }

    #[test]
    fn not_meeting_is_never_a_meeting() {
        assert_eq!(decide("teams", 42, Outcome::NotMeeting, true), None);
    }
}
