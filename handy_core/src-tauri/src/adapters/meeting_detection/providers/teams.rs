// Microsoft Teams meeting provider: pure title classification.
//
// New-Teams window titles look like
//   `ms-teams.exe - <subject> | <org> | <account> | Microsoft Teams`
// where `<subject>` is a static view name (Calendar, Chat, …) when the user
// is not in a meeting. Classification is layered so an uncovered UI
// language can never cause a popup storm:
//   1. hard anchors (locale-independent): claimed executable + the
//      `Microsoft Teams` brand suffix (never localizes) + ≥ 3 pipe
//      segments + exactly one account (`@`) segment;
//   2. known-view rejection: the context segment (first) is looked up in a
//      localized static-view table — a hit is never a meeting; in-meeting
//      helper windows (sharing control bar, compact view) are rejected
//      the same way, so they never supply the subject;
//   3. anything else stays `Ambiguous`: the audio corroboration gate
//      (`audio_probe::decide`) makes the final call.
// Everything below is pure string work and unit-tested with the user's
// real samples.

use crate::adapters::meeting_detection::{MeetingProvider, Outcome};
use async_trait::async_trait;

/// Executables new Teams may run under (lowercase; matched
/// case-insensitively).
const TEAMS_EXECUTABLES: &[&str] = &["ms-teams.exe", "teams.exe"];

/// Brand suffix segment; Teams never localizes this part of the title.
const TEAMS_BRAND: &str = "Microsoft Teams";

/// Localized static-view names that can never be a meeting subject
/// (pipeline layer 2). Plain string data: adding a language or a view is
/// one entry here. Grouped per view, one row per shipped language
/// (en, zh-CN, zh-TW, ja, ko, de, fr, es, pt, ru, it).
const KNOWN_STATIC_VIEWS: &[&str] = &[
    // Calendar
    "Calendar",
    "日历",
    "日曆",
    "行事曆",
    "カレンダー",
    "일정",
    "Kalender",
    "Calendrier",
    "Calendario",
    "Calendário",
    "Календарь",
    // Chat
    "Chat",
    "聊天",
    "チャット",
    "채팅",
    "Conversation",
    "Discussions",
    // Calls
    "Calls",
    "通话",
    "通話",
    "통화",
    "Anrufe",
    "Appels",
    "Llamadas",
    "Chamadas",
    "Звонки",
    "Chiamate",
    // Communities
    "Communities",
    "社区",
    "社群",
    "コミュニティ",
    "커뮤니티",
    "Communautés",
    "Comunidades",
    "Сообщества",
    // Voicemail
    "Voicemail",
    "语音邮件",
    "語音信箱",
    "ボイスメール",
    "음성 메일",
    "Messagerie vocale",
    "Correo de voz",
    "Correio de voz",
    "Голосовая почта",
    "Segreteria",
    // Activity
    "Activity",
    "活动",
    "活動",
    "アクティビティ",
    "활동",
    "Aktivität",
    "Aktivitäten",
    "Activité",
    "Actividad",
    "Atividade",
    "Активность",
    "Attività",
    // Settings
    "Settings",
    "设置",
    "設定",
    "설정",
    "Einstellungen",
    "Paramètres",
    "Configuración",
    "Configurações",
    "Параметры",
    "Impostazioni",
];

/// Localized labels of in-meeting helper windows (pipeline layer 2, kept
/// apart from the static views: these only exist during a meeting).
/// Presenting pops a topmost sharing control bar; minimizing the meeting
/// window pops the compact-view gallery. Both carry the full title shape,
/// but their context is a fixed label, never the subject. Meanwhile the
/// meeting window stays enumerable (Teams minimizes it with
/// `SW_SHOWMINNOACTIVE`, which keeps `WS_VISIBLE`) and supplies the
/// subject. Values are Teams' own `calling` strings
/// (`calling_presenter_toolbar_window_title`, and the label part of
/// `calling_call_monitor_window_title` = `<label> | {{callMonitorTitle}}`),
/// grouped per window, one row per shipped language.
const KNOWN_MEETING_HELPERS: &[&str] = &[
    // Sharing control bar
    "Sharing control bar",
    "共享控制栏",
    "共用控制列",
    "共有コントロール バー",
    "컨트롤 막대 공유",
    "Freigabesteuerungsleiste",
    "Barre de contrôle de partage",
    "Barra de control de uso compartido",
    "Barra de controle de compartilhamento",
    "Barra de controlo de Partilha",
    "Панель управления \"Общий доступ\"",
    "Barra di controllo Condivisione",
    // Meeting compact view
    "Meeting compact view",
    "会议紧凑视图",
    "會議精簡檢視",
    "会議のコンパクト ビュー",
    "모임 간단히 보기",
    "Kompakte Besprechungsansicht",
    "Affichage compact de réunion",
    "Affichage compact de la réunion",
    "Vista compacta de la reunión",
    "Modo de exibição compacto da reunião",
    "Vista de reunião compacta",
    "Компактное представление собрания",
    "Visualizzazione compatta delle riunioni",
];

/// Teams provider: claims the Teams executables and classifies their
/// windows. The optional UIA/metadata hooks keep their defaults for now.
pub struct TeamsProvider;

#[async_trait]
impl MeetingProvider for TeamsProvider {
    fn id(&self) -> &'static str {
        "teams"
    }

    fn executable_names(&self) -> &[&str] {
        TEAMS_EXECUTABLES
    }

    #[cfg(windows)]
    fn speaker_observer(&self) -> Option<Box<dyn crate::adapters::MeetingObserver>> {
        Some(Box::new(crate::adapters::win_uia_observer::TeamsObserver))
    }

    fn inspect(&self, executable: &str, window_title: &str) -> Outcome {
        classify(executable, window_title)
    }
}

/// Pure three-layer classifier for one candidate window (layers 1–2; the
/// audio gate is applied later on the `Ambiguous` case).
pub(crate) fn classify(executable: &str, window_title: &str) -> Outcome {
    // Layer 1a: claimed executable only.
    if !TEAMS_EXECUTABLES
        .iter()
        .any(|name| name.eq_ignore_ascii_case(executable))
    {
        return Outcome::NotMeeting;
    }
    let segments: Vec<&str> = window_title.split('|').map(str::trim).collect();
    // Layer 1b: hard anchors — enough structure, brand suffix, and exactly
    // one account (`@`) segment. All locale-independent.
    if segments.len() < 3 {
        return Outcome::NotMeeting;
    }
    if !segments
        .last()
        .is_some_and(|brand| brand.eq_ignore_ascii_case(TEAMS_BRAND))
    {
        return Outcome::NotMeeting;
    }
    if segments.iter().filter(|s| s.contains('@')).count() != 1 {
        return Outcome::NotMeeting;
    }
    // The first segment is the context: a static view name or the meeting
    // subject (possibly prefixed with an executable name by new Teams).
    let context = strip_executable_prefix(segments[0]);
    if context.is_empty() {
        return Outcome::NotMeeting;
    }
    // Layer 2: known static view (localized) — never a meeting.
    if is_known_static_view(context) {
        return Outcome::KnownView;
    }
    // Layer 2: in-meeting helper window (localized) — never the subject;
    // the meeting window of the same process supplies it.
    if is_meeting_helper(context) {
        return Outcome::KnownView;
    }
    // Layer 3 candidate: unknown context; the audio probe decides.
    let user_identity = segments
        .iter()
        .find(|segment| segment.contains('@'))
        .map(|segment| (*segment).to_string());
    Outcome::Ambiguous {
        meeting_title: context.to_string(),
        user_identity,
    }
}

/// Drop a leading `<executable> - ` (or bare executable) prefix from the
/// context segment; new Teams titles start with an image name, classic ones
/// do not. Every claimed executable is tried, because the embedded prefix
/// can differ from the actual process image (e.g. process `Teams.exe` with
/// a `ms-teams.exe - ` title prefix). Byte-wise compare keeps multi-byte
/// titles safe.
fn strip_executable_prefix<'a>(context: &'a str) -> &'a str {
    let trimmed = context.trim_start();
    let bytes = trimmed.as_bytes();
    for executable in TEAMS_EXECUTABLES {
        if bytes.len() >= executable.len()
            && bytes[..executable.len()].eq_ignore_ascii_case(executable.as_bytes())
        {
            let rest = trimmed[executable.len()..].trim_start();
            return rest.strip_prefix('-').map_or(rest, str::trim_start);
        }
    }
    trimmed
}

/// Layer 2 lookup: true when `context` is a known static view in any
/// shipped language (case-insensitive).
fn is_known_static_view(context: &str) -> bool {
    let candidate = context.trim().to_lowercase();
    KNOWN_STATIC_VIEWS
        .iter()
        .any(|view| view.to_lowercase() == candidate)
}

/// Layer 2 lookup: true when `context` labels an in-meeting helper window
/// in any shipped language (case-insensitive).
fn is_meeting_helper(context: &str) -> bool {
    let candidate = context.trim().to_lowercase();
    KNOWN_MEETING_HELPERS
        .iter()
        .any(|label| label.to_lowercase() == candidate)
}

#[cfg(test)]
mod tests {
    use super::{classify, is_known_static_view};
    use crate::adapters::meeting_detection::Outcome;

    /// User-supplied sample: in-meeting window title.
    const MEETING_TITLE: &str =
        "ms-teams.exe - test | Fluxink Technology Inc. | kevin.cheng@robzo.ai | Microsoft Teams";
    /// User-supplied sample: Calendar view window title.
    const CALENDAR_TITLE: &str = "ms-teams.exe - Calendar | Fluxink Technology Inc. | kevin.cherng@robzo.ai | Microsoft Teams";
    /// Real sample (Teams WebView2 history, 2026-10-17): floating gallery
    /// shown while the meeting window is minimized; `TDF` is the meeting.
    const COMPACT_VIEW_TITLE: &str =
        "Meeting compact view | TDF | FluxInk Technology Inc. | kevin.cheng@robzo.ai | Microsoft Teams";
    /// Sharing control bar: a fixed label plus the common title suffix (it
    /// surfaced as the prompt subject in handy.log on 2026-10-17).
    const SHARING_BAR_TITLE: &str =
        "Sharing control bar | FluxInk Technology Inc. | kevin.cheng@robzo.ai | Microsoft Teams";

    fn ambiguous(title: &str, identity: &str) -> Outcome {
        Outcome::Ambiguous {
            meeting_title: title.to_string(),
            user_identity: Some(identity.to_string()),
        }
    }

    #[test]
    fn user_meeting_sample_is_ambiguous_candidate() {
        assert_eq!(
            classify("ms-teams.exe", MEETING_TITLE),
            ambiguous("test", "kevin.cheng@robzo.ai")
        );
    }

    #[test]
    fn user_calendar_sample_is_known_view() {
        assert_eq!(classify("ms-teams.exe", CALENDAR_TITLE), Outcome::KnownView);
    }

    #[test]
    fn title_without_executable_prefix_still_parses() {
        let title = "test | Fluxink Technology Inc. | kevin.cheng@robzo.ai | Microsoft Teams";
        assert_eq!(
            classify("ms-teams.exe", title),
            ambiguous("test", "kevin.cheng@robzo.ai")
        );
    }

    #[test]
    fn subject_with_spaces_and_case_is_preserved() {
        let title =
            "ms-teams.exe - Sprint Planning (v2) | Org | user@example.com | Microsoft Teams";
        assert_eq!(
            classify("Teams.exe", title),
            ambiguous("Sprint Planning (v2)", "user@example.com")
        );
    }

    #[test]
    fn other_executables_never_match() {
        assert_eq!(classify("zoom.exe", MEETING_TITLE), Outcome::NotMeeting);
        assert_eq!(classify("notepad.exe", CALENDAR_TITLE), Outcome::NotMeeting);
    }

    #[test]
    fn missing_brand_suffix_is_not_meeting() {
        let title = "ms-teams.exe - test | Org | user@example.com";
        assert_eq!(classify("ms-teams.exe", title), Outcome::NotMeeting);
    }

    #[test]
    fn legacy_two_segment_title_is_not_meeting() {
        // Classic Teams shape: no org/account segments.
        let title = "ms-teams.exe - standup | Microsoft Teams";
        assert_eq!(classify("ms-teams.exe", title), Outcome::NotMeeting);
    }

    #[test]
    fn two_account_segments_are_rejected() {
        let title = "ms-teams.exe - a@b | Org | user@example.com | Microsoft Teams";
        assert_eq!(classify("ms-teams.exe", title), Outcome::NotMeeting);
    }

    #[test]
    fn zero_account_segments_are_rejected() {
        let title = "ms-teams.exe - test | Org | nowhere | Microsoft Teams";
        assert_eq!(classify("ms-teams.exe", title), Outcome::NotMeeting);
    }

    #[test]
    fn empty_context_is_not_meeting() {
        let title = "ms-teams.exe -  | Org | user@example.com | Microsoft Teams";
        assert_eq!(classify("ms-teams.exe", title), Outcome::NotMeeting);
    }

    #[test]
    fn localized_known_views_are_rejected_in_every_shipped_language() {
        // One representative context per view category per language row of
        // the table; every one of them must be a layer-2 rejection.
        let views: [&[&str]; 7] = [
            // Calendar
            &["Calendar", "日历", "日曆", "行事曆", "カレンダー", "일정", "Kalender", "Calendrier", "Calendario", "Calendário", "Календарь"],
            // Chat
            &["Chat", "聊天", "チャット", "채팅", "Conversation", "Discussions"],
            // Calls
            &["Calls", "通话", "通話", "통화", "Anrufe", "Appels", "Llamadas", "Chamadas", "Звонки", "Chiamate"],
            // Communities
            &["Communities", "社区", "社群", "コミュニティ", "커뮤니티", "Communautés", "Comunidades", "Сообщества"],
            // Voicemail
            &["Voicemail", "语音邮件", "語音信箱", "ボイスメール", "음성 메일", "Messagerie vocale", "Correo de voz", "Correio de voz", "Голосовая почта", "Segreteria"],
            // Activity
            &["Activity", "活动", "活動", "アクティビティ", "활동", "Aktivität", "Aktivitäten", "Activité", "Actividad", "Atividade", "Активность", "Attività"],
            // Settings
            &["Settings", "设置", "設定", "설정", "Einstellungen", "Paramètres", "Configuración", "Configurações", "Параметры", "Impostazioni"],
        ];
        for row in views.into_iter().flatten() {
            assert!(
                is_known_static_view(row),
                "`{row}` must be a known static view"
            );
            let title = format!("ms-teams.exe - {row} | Org | user@example.com | Microsoft Teams");
            assert_eq!(
                classify("ms-teams.exe", &title),
                Outcome::KnownView,
                "title `{title}` must be rejected as a known view"
            );
        }
    }

    #[test]
    fn sharing_control_bar_is_not_a_meeting_title() {
        assert_eq!(
            classify("ms-teams.exe", SHARING_BAR_TITLE),
            Outcome::KnownView
        );
    }

    #[test]
    fn meeting_compact_view_is_not_a_meeting_title() {
        assert_eq!(
            classify("ms-teams.exe", COMPACT_VIEW_TITLE),
            Outcome::KnownView
        );
    }

    #[test]
    fn presenting_window_stack_yields_the_meeting_subject() {
        // Z-order while presenting: the topmost helpers first, the main
        // window, then the minimized meeting window. The monitor keeps the
        // first candidate per process, which must be the meeting itself.
        let stack = [
            SHARING_BAR_TITLE,
            COMPACT_VIEW_TITLE,
            "Chat | TDF/CSDF/DTI | FluxInk Technology Inc. | kevin.cheng@robzo.ai | Microsoft Teams",
            "TDF | FluxInk Technology Inc. | kevin.cheng@robzo.ai | Microsoft Teams",
        ];
        let first = stack
            .iter()
            .map(|title| classify("ms-teams.exe", title))
            .find(|outcome| matches!(outcome, Outcome::Ambiguous { .. }));
        assert_eq!(first, Some(ambiguous("TDF", "kevin.cheng@robzo.ai")));
    }

    #[test]
    fn localized_meeting_helpers_are_rejected_in_every_shipped_language() {
        // Teams' own `calling` string tables, one row per shipped language
        // (regional variants where they differ).
        let helpers: [&[&str]; 2] = [
            // Sharing control bar
            &[
                "Sharing control bar",
                "共享控制栏",
                "共用控制列",
                "共有コントロール バー",
                "컨트롤 막대 공유",
                "Freigabesteuerungsleiste",
                "Barre de contrôle de partage",
                "Barra de control de uso compartido",
                "Barra de controle de compartilhamento",
                "Barra de controlo de Partilha",
                "Панель управления \"Общий доступ\"",
                "Barra di controllo Condivisione",
            ],
            // Meeting compact view (`<label> | {{callMonitorTitle}}`)
            &[
                "Meeting compact view",
                "会议紧凑视图",
                "會議精簡檢視",
                "会議のコンパクト ビュー",
                "모임 간단히 보기",
                "Kompakte Besprechungsansicht",
                "Affichage compact de réunion",
                "Affichage compact de la réunion",
                "Vista compacta de la reunión",
                "Modo de exibição compacto da reunião",
                "Vista de reunião compacta",
                "Компактное представление собрания",
                "Visualizzazione compatta delle riunioni",
            ],
        ];
        for label in helpers.into_iter().flatten() {
            let title =
                format!("ms-teams.exe - {label} | Org | user@example.com | Microsoft Teams");
            assert_eq!(
                classify("ms-teams.exe", &title),
                Outcome::KnownView,
                "helper title `{title}` must never become a meeting subject"
            );
        }
    }

    #[test]
    fn real_meeting_subjects_survive_the_view_table() {
        for subject in ["test", "Sprint Planning", "1:1 with Kevin", "project-x"] {
            assert!(!is_known_static_view(subject));
        }
    }
}
