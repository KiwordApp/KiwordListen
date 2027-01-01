// Builtin meeting provider set. Adding a provider (Zoom, Meet, …) is one
// new `providers/*.rs` file plus one line in `builtin_providers`; the
// monitor, overlay, picker, and events need zero changes (FR8).

use super::MeetingProvider;

pub mod meet;
pub mod teams;
pub mod zoom;

/// All providers shipped with the app.
pub fn builtin_providers() -> Vec<Box<dyn MeetingProvider>> {
    vec![
        Box::new(teams::TeamsProvider),
        Box::new(meet::GoogleMeetProvider),
        Box::new(zoom::ZoomProvider),
    ]
}
