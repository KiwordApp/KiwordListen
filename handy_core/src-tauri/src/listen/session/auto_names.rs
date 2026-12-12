// Automatic naming of voice clusters from the UIA mic state: record who had a microphone
// open so far, then name the clusters that evidence settles (spec task 6.8). Runs on a
// timer while a voice-attributed meeting records and once more when it stops.

use std::sync::Arc;

use tauri::AppHandle;

use crate::adapters::SpeakerEvent;
use crate::listen::commands::speakers_changed;
use crate::listen::speaker::SpeakerTimeline;
use crate::listen::storage::{MicSpanRow, StorageManager};

/// `end_ms` closes the mic spans that are still open: the newest moment known.
pub(super) fn run(
    storage: &Arc<StorageManager>, app: Option<&AppHandle>, meeting: i64, events: &[SpeakerEvent],
    end_ms: u64,
) {
    let timeline = SpeakerTimeline::from_events(events, end_ms);
    let own = timeline.self_name().map(str::to_owned);
    let spans: Vec<MicSpanRow> = timeline
        .spans()
        .flat_map(|(name, spans)| {
            let is_self = own.as_deref() == Some(name);
            spans.iter().map(move |&(start_ms, end_ms)| MicSpanRow {
                name: name.to_owned(),
                start_ms,
                end_ms,
                is_self,
            })
        })
        .collect();
    match storage.auto_name_meeting(meeting, &spans) {
        Ok(true) => {
            if let Some(app) = app {
                speakers_changed(app, meeting);
            }
        }
        Ok(false) => {}
        Err(e) => log::warn!("automatic speaker naming skipped: {e:#}"),
    }
}
