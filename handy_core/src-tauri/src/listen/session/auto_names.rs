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

/// Names the far clusters whose voiceprint matches a stored profile (design
/// D4/D5), so a known person is shown as soon as their voice is heard rather
/// than waiting for the UIA warm-up. `centroid` reads a cluster's current
/// voiceprint: the live engine on the tick, the finished diarization at stop.
/// Only clusters still unnamed are bound, and the change is broadcast once.
pub(super) fn bind_profile_matches(
    storage: &StorageManager,
    app: Option<&AppHandle>,
    meeting: i64,
    centroid: impl Fn(&str) -> Option<Vec<f32>>,
) {
    match scan(storage, meeting, centroid) {
        Ok(0) => {}
        Ok(_) => {
            if let Some(app) = app {
                speakers_changed(app, meeting);
            }
        }
        Err(e) => log::warn!("profile matching skipped: {e:#}"),
    }
}

/// Binds every unnamed far cluster clearing the profile gate; returns how many.
fn scan(
    storage: &StorageManager,
    meeting: i64,
    centroid: impl Fn(&str) -> Option<Vec<f32>>,
) -> anyhow::Result<usize> {
    let mut bound = 0;
    for key in storage.unnamed_far_clusters(meeting)? {
        let Some(centroid) = centroid(&key) else { continue };
        if let Some(person) = storage.match_voice_profile(&centroid)? {
            storage.bind_by_profile(meeting, &key, person)?;
            bound += 1;
        }
    }
    Ok(bound)
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::listen::storage::Cluster;
    use crate::listen::voice::profiles;

    /// A known person's cluster is bound by profile while an unmatched one keeps
    /// its `Speaker N` label (design D4/D5) — the binding runs from the first
    /// tick, before any UIA warm-up could have elapsed.
    #[test]
    fn a_matching_voice_is_bound_by_profile_and_an_unknown_one_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let storage = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let meeting = storage.create_active_meeting("meeting", "profile", 0).unwrap();
        storage
            .transaction(|tx| {
                Cluster::ensure(tx, meeting, "known", 1)?;
                Cluster::ensure(tx, meeting, "unknown", 2)?;
                Ok(())
            })
            .unwrap();

        // The person's stored voice profile is the first cluster's voiceprint.
        let john = storage.ensure_speaker("John Chen").unwrap();
        profiles::enroll(&storage.conn(), john, &[0.6, 0.8]).unwrap();

        let centroids = [("known", vec![0.6, 0.8]), ("unknown", vec![0.0, -1.0])];
        bind_profile_matches(&storage, None, meeting, |key| {
            centroids.iter().find(|(k, _)| *k == key).map(|(_, v)| v.clone())
        });

        let known = storage.meeting_speaker(meeting, "known").unwrap();
        assert_eq!(
            (known.speaker_id, known.name_source.as_deref(), known.display_name.as_str()),
            (Some(john), Some("profile"), "John Chen")
        );
        let unknown = storage.meeting_speaker(meeting, "unknown").unwrap();
        assert_eq!(
            (unknown.speaker_id, unknown.name_source.as_deref(), unknown.display_name.as_str()),
            (None, None, "Speaker 2")
        );
    }
}
