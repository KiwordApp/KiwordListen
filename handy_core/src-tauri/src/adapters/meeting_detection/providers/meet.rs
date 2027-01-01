// Google Meet meeting provider: pure title classification.
//
// Meet has no dedicated executable; it runs inside a browser tab, so this
// provider claims the common browser processes and classifies their window
// titles. A browser window title is the active tab's `document.title`
// plus a trailing browser brand suffix (e.g. ` - Google Chrome`), which is
// stripped first. Meet's own title shapes all embed the brand, so they are
// locale-independent:
//   `Meet - <meeting name>`   calendar meeting; pre-join and in-call alike
//   `Meet: <code>`            instant/new meeting (meeting code as subject)
//   `<name> - Google Meet`    legacy shape
//   `Google Meet` / `Meet`    landing pages (static views, never a meeting)
// Classification mirrors Teams' layers:
//   1. hard anchors: claimed browser executable + one of the brand shapes
//      above;
//   2. static-view rejection: the landing-page titles;
//   3. everything else stays `NotMeeting` or `Ambiguous` — a browser tab
//      titled like a meeting is never evidence by itself, so the audio
//      corroboration gate (`audio_probe::decide`) makes the final call.
// `user_identity` is always `None`: Meet titles carry no signed-in
// account, and no speaker observer is needed.

use crate::adapters::meeting_detection::{MeetingProvider, Outcome};
use async_trait::async_trait;

/// Browsers Google Meet may run under (lowercase; matched
/// case-insensitively). Meet is a web app, so whole browser processes are
/// claimed and every non-Meet window of theirs classifies as `NotMeeting`.
const MEET_EXECUTABLES: &[&str] = &[
    "chrome.exe",
    "msedge.exe",
    "firefox.exe",
    "brave.exe",
    "opera.exe",
    "arc.exe",
];

/// Trailing brand labels the claimed browsers append to the active tab's
/// title (case-insensitive; joined with one of [`SEPARATORS`]). Only
/// brands of claimed executables are listed.
const BROWSER_BRANDS: &[&str] = &[
    "Google Chrome",
    "Chromium",
    "Microsoft Edge",
    "Mozilla Firefox",
    "Brave",
    "Opera",
    "Arc",
];

/// Separators browsers and Meet put between title segments: hyphen
/// everywhere, plus the en/em dashes Firefox and some pages use.
const SEPARATORS: &[&str] = &[" - ", " – ", " — "];

/// Prefix labels Meet puts before the subject (brand, never localized).
const MEET_PREFIXES: &[&str] = &["Meet - ", "Meet – ", "Meet: "];

/// Suffix label of the legacy shape `<name> - Google Meet`.
const MEET_SUFFIX: &str = "Google Meet";

/// Landing-page titles of meet.google.com (also PWA windows); static
/// views, never a meeting.
const MEET_STATIC_VIEWS: &[&str] = &["Google Meet", "Meet"];

/// Meet provider: claims the common browser executables and classifies
/// their windows. No speaker observer, no identity probe (defaults).
pub struct GoogleMeetProvider;

#[async_trait]
impl MeetingProvider for GoogleMeetProvider {
    fn id(&self) -> &'static str {
        "meet"
    }

    fn executable_names(&self) -> &[&str] {
        MEET_EXECUTABLES
    }

    fn inspect(&self, executable: &str, window_title: &str) -> Outcome {
        classify(executable, window_title)
    }
}

/// Pure classifier for one candidate browser window (layers 1–2; the
/// audio gate is applied later on the `Ambiguous` case).
pub(crate) fn classify(executable: &str, window_title: &str) -> Outcome {
    // Layer 1a: claimed browser executables only.
    if !MEET_EXECUTABLES
        .iter()
        .any(|name| name.eq_ignore_ascii_case(executable))
    {
        return Outcome::NotMeeting;
    }
    // Drop the zero-width spaces Edge inserts inside its brand, then strip
    // the trailing browser suffix to get Meet's own tab title.
    let normalized = window_title.replace('\u{200b}', "");
    let tab_title = strip_browser_suffix(&normalized);
    // Layer 2: landing pages are static views — never a meeting.
    if is_static_view(tab_title) {
        return Outcome::KnownView;
    }
    // Layer 1b: modern shapes — `Meet - <name>` / `Meet: <code>`.
    for prefix in MEET_PREFIXES {
        if starts_with_ci(tab_title, prefix) {
            return subject_outcome(&tab_title[prefix.len()..]);
        }
    }
    // Layer 1b: legacy shape — `<name> - Google Meet`.
    for separator in SEPARATORS {
        let tail = format!("{separator}{MEET_SUFFIX}");
        if ends_with_ci(tab_title, &tail) {
            let end = tab_title.len() - tail.len();
            return subject_outcome(&tab_title[..end]);
        }
    }
    Outcome::NotMeeting
}

/// Wrap an extracted subject: empty means the anchors matched but there is
/// nothing to record; otherwise the audio gate decides.
fn subject_outcome(subject: &str) -> Outcome {
    let subject = subject.trim();
    if subject.is_empty() {
        return Outcome::NotMeeting;
    }
    Outcome::Ambiguous {
        meeting_title: subject.to_string(),
        user_identity: None,
    }
}

/// Strip one trailing browser brand suffix from a normalized window title
/// (case-insensitive, any known separator); unknown suffixes are kept and
/// the anchors below simply fail on them.
fn strip_browser_suffix(title: &str) -> &str {
    for brand in BROWSER_BRANDS {
        for separator in SEPARATORS {
            let tail = format!("{separator}{brand}");
            if ends_with_ci(title, &tail) {
                return &title[..title.len() - tail.len()];
            }
        }
    }
    title
}

/// Layer 2 lookup: true when the tab title is a Meet landing page
/// (case-insensitive).
fn is_static_view(tab_title: &str) -> bool {
    MEET_STATIC_VIEWS
        .iter()
        .any(|view| tab_title.eq_ignore_ascii_case(view))
}

/// ASCII-case-insensitive `starts_with`; byte-safe on multi-byte titles
/// (non-ASCII bytes must match exactly, which brand anchors do).
fn starts_with_ci(haystack: &str, prefix: &str) -> bool {
    haystack
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

/// ASCII-case-insensitive `ends_with` (see [`starts_with_ci`]).
fn ends_with_ci(haystack: &str, suffix: &str) -> bool {
    haystack
        .len()
        .checked_sub(suffix.len())
        .and_then(|start| haystack.get(start..))
        .is_some_and(|tail| tail.eq_ignore_ascii_case(suffix))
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
    fn calendar_meeting_title_is_ambiguous_candidate() {
        // Chrome appends its own brand after Meet's tab title.
        assert_eq!(
            classify("chrome.exe", "Meet - Sprint Planning - Google Chrome"),
            ambiguous("Sprint Planning")
        );
    }

    #[test]
    fn tab_title_without_browser_suffix_still_parses() {
        // PWA / embedded windows carry the bare tab title.
        assert_eq!(
            classify("chrome.exe", "Meet - Sprint Planning"),
            ambiguous("Sprint Planning")
        );
    }

    #[test]
    fn instant_meeting_code_form_is_parsed() {
        assert_eq!(
            classify("chrome.exe", "Meet: abc-defg-hij - Microsoft Edge"),
            ambiguous("abc-defg-hij")
        );
    }

    #[test]
    fn legacy_subject_brand_suffix_form_is_parsed() {
        assert_eq!(
            classify("chrome.exe", "Team standup - Google Meet - Google Chrome"),
            ambiguous("Team standup")
        );
    }

    #[test]
    fn edge_zero_width_space_in_brand_is_stripped() {
        assert_eq!(
            classify("msedge.exe", "Meet - Standup - Microsoft\u{200b} Edge"),
            ambiguous("Standup")
        );
    }

    #[test]
    fn firefox_em_dash_suffix_is_stripped() {
        assert_eq!(
            classify("firefox.exe", "Meet - Standup — Mozilla Firefox"),
            ambiguous("Standup")
        );
    }

    #[test]
    fn anchors_are_case_insensitive() {
        assert_eq!(
            classify("chrome.exe", "meet: abc-defg-hij - Google Chrome"),
            ambiguous("abc-defg-hij")
        );
    }

    #[test]
    fn landing_pages_are_known_views() {
        assert_eq!(
            classify("chrome.exe", "Google Meet - Google Chrome"),
            Outcome::KnownView
        );
        assert_eq!(classify("chrome.exe", "Google Meet"), Outcome::KnownView);
        assert_eq!(classify("chrome.exe", "Meet"), Outcome::KnownView);
    }

    #[test]
    fn empty_subjects_are_not_meetings() {
        assert_eq!(
            classify("chrome.exe", "Meet -  - Google Chrome"),
            Outcome::NotMeeting
        );
        assert_eq!(classify("chrome.exe", "Meet: "), Outcome::NotMeeting);
        assert_eq!(
            classify("chrome.exe", " - Google Meet - Google Chrome"),
            Outcome::NotMeeting
        );
    }

    #[test]
    fn other_browser_windows_are_not_meetings() {
        assert_eq!(
            classify(
                "chrome.exe",
                "Some docs - Online document editor - Google Chrome"
            ),
            Outcome::NotMeeting
        );
        assert_eq!(
            classify("chrome.exe", "New Tab - Google Chrome"),
            Outcome::NotMeeting
        );
    }

    #[test]
    fn other_executables_never_match() {
        // The registry routes by executable; Teams windows never reach
        // this classifier, and anything unclaimed is `NotMeeting`.
        assert_eq!(
            classify("ms-teams.exe", "Meet - Standup - Google Chrome"),
            Outcome::NotMeeting
        );
        assert_eq!(classify("notepad.exe", "Meet - Standup"), Outcome::NotMeeting);
    }

    #[test]
    fn meeting_names_with_inner_separators_are_preserved() {
        assert_eq!(
            classify(
                "chrome.exe",
                "Meet - Sprint Planning - Q1 kickoff - Google Chrome"
            ),
            ambiguous("Sprint Planning - Q1 kickoff")
        );
    }
}
