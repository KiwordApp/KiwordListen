// Builtin meeting provider set. Adding a provider (Zoom, Meet, …) is one
// new `providers/*.rs` file plus one line in `builtin_providers`; the
// monitor, overlay, picker, and events need zero changes (FR8).

use super::MeetingProvider;

pub mod teams;

/// All providers shipped with the app (v1: Teams only).
pub fn builtin_providers() -> Vec<Box<dyn MeetingProvider>> {
    vec![Box::new(teams::TeamsProvider)]
}
