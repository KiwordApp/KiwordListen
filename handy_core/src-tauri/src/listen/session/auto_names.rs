// Automatic naming of voice clusters from the UIA mic state: record who had a microphone
// open so far, then name the clusters that evidence settles (spec task 6.8). Runs on a
// timer while a voice-attributed meeting records and once more when it stops.

use std::collections::BTreeMap;
use std::sync::Arc;

use tauri::AppHandle;

use crate::adapters::SpeakerEvent;
use crate::listen::commands::speakers_changed;
use crate::listen::speaker::SpeakerTimeline;
use crate::listen::storage::{MicSpanRow, RosterRow, StorageManager};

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
    let roster = roster_rows(events);
    match storage.auto_name_meeting(meeting, &spans, &roster) {
        Ok(true) => {
            if let Some(app) = app {
                speakers_changed(app, meeting);
            }
        }
        Ok(false) => {}
        Err(e) => log::warn!("automatic speaker naming skipped: {e:#}"),
    }
}

/// Everyone the roster showed, with the first and last moment they were seen (D5).
/// The observer reports silently present members on first sight too, so they are here
/// even though they never had a mic open.
fn roster_rows(events: &[SpeakerEvent]) -> Vec<RosterRow> {
    let mut seen: BTreeMap<&str, (i64, i64)> = BTreeMap::new();
    for event in events {
        let ts = event.timestamp_ms as i64;
        seen.entry(event.speaker_name.as_str())
            .and_modify(|(first, last)| {
                *first = (*first).min(ts);
                *last = (*last).max(ts);
            })
            .or_insert((ts, ts));
    }
    seen.into_iter()
        .map(|(name, (first_seen_ms, last_seen_ms))| RosterRow {
            name: name.to_owned(),
            first_seen_ms,
            last_seen_ms,
        })
        .collect()
}
