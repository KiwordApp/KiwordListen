// Zoom meeting provider: pure title classification.
//
// Zoom runs its own executable, but the client spawns several windows and
// its meeting window titles do not reliably carry the subject (feature
// requests for `Zoom Meetings - {MeetingName}` titles have been open for
// years), while the always-visible meeting toolbar window
// (`ZPToolBarParentWnd`) looks like a Win32 class name and must never
// become a subject. Anchoring on the locale-independent `Zoom Meeting(s)`
// brand label solves both at once: the toolbar and the localized home
// views (`Zoom - Home` / `Zoom - 主页`, …) never carry the label, so one
// hard anchor plus subject extraction covers every language without a
// localized rejection table. Titles without the label are `NotMeeting`;
// titles with it are `Ambiguous` candidates the audio corroboration gate
// (`audio_probe::decide`) decides — a Zoom window alone is never proof of
// a meeting. `user_identity` is always `None`: Zoom titles carry no
// signed-in account, and no speaker observer is needed.

use crate::adapters::meeting_detection::{MeetingProvider, Outcome};
use async_trait::async_trait;

/// Executables the Zoom client runs meetings under (lowercase; matched
/// case-insensitively): the main client process and the dedicated meeting
/// window host.
const ZOOM_EXECUTABLES: &[&str] = &["zoom.exe", "cpt-host.exe"];

/// Brand labels Zoom puts in meeting window titles (never localized;
/// searched as case-insensitive ASCII substrings, plural first so a
/// subject never keeps a stray `s`).
const MEETING_BRANDS: &[&str] = &["zoom meetings", "zoom meeting"];

/// Separators Zoom may put between the brand label and the subject
/// (longest first). Unknown shapes leave the brand label next to the
/// subject, which extraction trims around as far as these rules go.
const SEPARATORS: &[&str] = &[" - ", " – ", " — ", "-", ":"];

/// Zoom provider: claims the Zoom executables and classifies their
/// windows. The optional UIA/metadata hooks keep their defaults.
pub struct ZoomProvider;

#[async_trait]
impl MeetingProvider for ZoomProvider {
    fn id(&self) -> &'static str {
        "zoom"
    }

    fn executable_names(&self) -> &[&str] {
        ZOOM_EXECUTABLES
    }

    fn inspect(&self, executable: &str, window_title: &str) -> Outcome {
        classify(executable, window_title)
    }
}

/// Pure classifier for one candidate Zoom window (layer 1; the audio gate
/// is applied later on the `Ambiguous` case).
pub(crate) fn classify(executable: &str, window_title: &str) -> Outcome {
    // Layer 1a: claimed Zoom executables only.
    if !ZOOM_EXECUTABLES
        .iter()
        .any(|name| name.eq_ignore_ascii_case(executable))
    {
        return Outcome::NotMeeting;
    }
    // Layer 1b: hard anchor — the brand label somewhere in the title.
    // Zoom's own internal window names (`ZPToolBarParentWnd`, the meeting
    // toolbar) and localized static views (`Zoom - Home` / `Zoom - 主页`)
    // never carry it, so they are rejected right here.
    let Some((start, brand_len)) = find_brand(window_title) else {
        return Outcome::NotMeeting;
    };
    Outcome::Ambiguous {
        meeting_title: subject_from(window_title, start, brand_len),
        user_identity: None,
    }
}

/// Locate a brand label case-insensitively. `to_ascii_lowercase` keeps
/// byte indices valid for the original string, and the ASCII needles can
/// never split a multi-byte character.
fn find_brand(title: &str) -> Option<(usize, usize)> {
    let lower = title.to_ascii_lowercase();
    MEETING_BRANDS.iter().find_map(|brand| {
        lower
            .find(brand)
            .map(|start| (start, brand.len()))
    })
}

/// Extract the meeting subject around the brand label: everything before
/// or after it, minus one separator that ties the parts together. A bare
/// brand (a no-topic meeting falls back to exactly this) yields the brand
/// itself, so the event never carries an empty title.
fn subject_from(title: &str, start: usize, brand_len: usize) -> String {
    let head = strip_trailing_separator(&title[..start]);
    let tail = strip_leading_separator(&title[start + brand_len..]);
    let subject = if !tail.trim().is_empty() {
        tail.trim()
    } else {
        head.trim()
    };
    if subject.is_empty() {
        title[start..start + brand_len].to_string()
    } else {
        subject.to_string()
    }
}

/// Drop one separator from the start of a subject side.
fn strip_leading_separator(s: &str) -> &str {
    for separator in SEPARATORS {
        if let Some(rest) = s.strip_prefix(separator) {
            return rest.trim_start();
        }
    }
    s
}

/// Drop one separator from the end of a subject side.
fn strip_trailing_separator(s: &str) -> &str {
    for separator in SEPARATORS {
        if let Some(rest) = s.strip_suffix(separator) {
            return rest.trim_end();
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::classify;
    use crate::adapters::meeting_detection::Outcome;

    fn ambiguous(title: &str) -> Outcome {
        Outcome::Ambiguous {
            meeting_title: title.to_string(),
            user_identity: None,
        }
    }

    #[test]
    fn subject_after_brand_is_extracted() {
        assert_eq!(
            classify("zoom.exe", "Zoom Meeting - Sprint Planning"),
            ambiguous("Sprint Planning")
        );
    }

    #[test]
    fn subject_before_brand_is_extracted() {
        assert_eq!(
            classify("zoom.exe", "Sprint Planning - Zoom Meeting"),
            ambiguous("Sprint Planning")
        );
    }

    #[test]
    fn plural_brand_is_preferred() {
        assert_eq!(
            classify("zoom.exe", "Zoom Meetings - Sprint Planning"),
            ambiguous("Sprint Planning")
        );
    }

    #[test]
    fn bare_brand_titles_fall_back_to_the_brand() {
        // No-topic meetings show exactly the brand label; the audio gate
        // still gets a candidate and the event never carries an empty
        // title.
        assert_eq!(classify("zoom.exe", "Zoom Meeting"), ambiguous("Zoom Meeting"));
        assert_eq!(
            classify("zoom.exe", "Zoom Meetings"),
            ambiguous("Zoom Meetings")
        );
    }

    #[test]
    fn meeting_host_executable_matches() {
        // CptHost.exe hosts the actual meeting window (confluent lessons
        // from sibling tools: never trust Zoom's longest title heuristic).
        assert_eq!(
            classify("cpt-host.exe", "Zoom Meeting - Standup"),
            ambiguous("Standup")
        );
    }

    #[test]
    fn anchors_are_case_insensitive() {
        assert_eq!(
            classify("zoom.exe", "zoom meeting - standup"),
            ambiguous("standup")
        );
    }

    #[test]
    fn internal_toolbar_window_is_rejected() {
        // `ZPToolBarParentWnd` stays visible for the whole meeting and
        // looks like a Win32 class name; it must never become a subject.
        assert_eq!(
            classify("zoom.exe", "ZPToolBarParentWnd"),
            Outcome::NotMeeting
        );
    }

    #[test]
    fn localized_home_views_are_rejected() {
        assert_eq!(classify("zoom.exe", "Zoom - Home"), Outcome::NotMeeting);
        assert_eq!(classify("zoom.exe", "Zoom - 主页"), Outcome::NotMeeting);
        assert_eq!(classify("zoom.exe", "Zoom - 设置"), Outcome::NotMeeting);
    }

    #[test]
    fn other_executables_never_match() {
        // Browser windows mentioning Zoom belong to the Meet provider's
        // claim; unclaimed executables are `NotMeeting` either way.
        assert_eq!(
            classify("chrome.exe", "Zoom Meeting - Standup - Google Chrome"),
            Outcome::NotMeeting
        );
        assert_eq!(
            classify("ms-teams.exe", "Zoom Meeting - Standup"),
            Outcome::NotMeeting
        );
    }
}
