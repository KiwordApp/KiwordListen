// Naming evidence and automatic names for voice clusters (spec tasks 6.6 and 6.8): who had
// an open microphone while each cluster spoke, which name that makes unambiguous, and the
// name identifiers that keep an old UIA name pointing at the same person.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use specta::Type;

use super::{bump_meeting_revision, ensure_live_meeting, Cluster, StorageManager};
use crate::listen::migrations;
use crate::listen::voice::naming as scoring;
use scoring::{ClusterSpeech, MicSpans, Span};

/// A roster name that fits a cluster, offered when the user names it.
#[derive(Debug, Serialize, Type)]
pub struct SpeakerCandidate {
    pub name: String,
    /// Share of the cluster's speech during which this name's mic was open.
    pub coverage: f64,
    /// The person this name already belongs to (by name or alias), if any.
    pub speaker_id: Option<i64>,
    /// True when the name is a shared account (a room device or dial-in line).
    pub shared: bool,
}

/// One stretch with a participant's microphone open, in session-relative milliseconds.
pub(crate) struct MicSpanRow {
    pub name: String,
    pub start_ms: u64,
    pub end_ms: u64,
    pub is_self: bool,
}

/// One roster name seen in a meeting, for the participants table (D5).
pub(crate) struct RosterRow {
    pub name: String,
    pub first_seen_ms: i64,
    pub last_seen_ms: i64,
}

/// The person that already holds an identifier of this kind. `(kind, value)` is
/// globally unique, so at most one person can match.
pub(crate) fn person_by_identifier(conn: &Connection, kind: &str, value: &str) -> Result<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT person_id FROM person_identifiers WHERE kind = ?1 AND value = ?2",
            params![kind, value],
            |row| row.get(0),
        )
        .optional()?)
}

/// What a display name resolves to (design: person IDs are canonical, names are
/// searchable labels). Several distinct people can share one name, so a lookup
/// is zero/one/many, never "the first match".
pub(crate) enum NameMatch {
    /// Nobody holds the name (or its spelling as a name identifier).
    None,
    /// Exactly one person does.
    One(i64),
    /// Several distinct people do; the caller must ask the user which one.
    Many(Vec<i64>),
}

impl NameMatch {
    /// The one matching person, or `None` when nobody or several match.
    pub(crate) fn one(&self) -> Option<i64> {
        match self {
            Self::One(id) => Some(*id),
            _ => None,
        }
    }
}

/// Resolve a display name to the person(s) that hold it, collecting distinct
/// ids from current display names and `name` identifiers. Case-insensitive, to
/// match the identifier collation, so a spelling difference never hides an
/// ambiguity. The reserved unknown-speaker system row is excluded: a real
/// person may share its display label, but the system row is never a match for
/// an ordinary name lookup (design: identity is independent of name).
pub(crate) fn resolve_name(conn: &Connection, name: &str) -> Result<NameMatch> {
    let mut ids: Vec<i64> = conn
        .prepare("SELECT id FROM people WHERE name = ?1 COLLATE NOCASE AND is_system = 0")?
        .query_map([name], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut stmt = conn.prepare(
        "SELECT person_id FROM person_identifiers WHERE kind = 'name' AND value = ?1",
    )?;
    for id in stmt.query_map([name], |row| row.get(0))? {
        ids.push(id?);
    }
    ids.sort_unstable();
    ids.dedup();
    Ok(match ids.len() {
        0 => NameMatch::None,
        1 => NameMatch::One(ids[0]),
        _ => NameMatch::Many(ids),
    })
}

/// Create a new person row with this display name (the explicit creation path).
/// Creation never checks for an existing name: two people may share one.
pub(crate) fn create_person(conn: &Connection, name: &str) -> Result<i64> {
    let now = migrations::now_ms();
    conn.execute(
        "INSERT INTO people (name, uuid, created_at, updated_at) VALUES (?1, ?2, ?3, ?3)",
        params![name, uuid::Uuid::new_v4().to_string(), now],
    )?;
    Ok(conn.last_insert_rowid())
}

/// The person called `name`, created when nobody holds it. An ambiguous name is
/// an error: the caller must ask the user which person, rather than guess.
pub(crate) fn person_for_name(conn: &Connection, name: &str) -> Result<i64> {
    match resolve_name(conn, name)? {
        NameMatch::One(id) => Ok(id),
        NameMatch::None => create_person(conn, name),
        NameMatch::Many(ids) => {
            let ids: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
            anyhow::bail!(
                "the name {name:?} matches several people (#{}); choose one by id",
                ids.join(", #")
            )
        }
    }
}

/// Remember `name` as another name of `person`. A name that is already somebody's real
/// name is left alone (that is a merge, not an identifier), and so is one that already
/// points at a person. Returns whether a new identifier was stored.
pub(crate) fn record_name(conn: &Connection, person: i64, name: &str, source: &str) -> Result<bool> {
    let name = name.trim();
    if name.is_empty() {
        return Ok(false);
    }
    let is_a_name: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM people WHERE name = ?1 COLLATE NOCASE)",
        [name],
        |row| row.get(0),
    )?;
    if is_a_name {
        return Ok(false);
    }
    let stored = conn.execute(
        "INSERT INTO person_identifiers (person_id, kind, value, source, first_seen)
         VALUES (?1, 'name', ?2, ?3, ?4) ON CONFLICT(kind, value) DO NOTHING",
        params![person, name, source, chrono::Utc::now().timestamp_millis()],
    )?;
    Ok(stored == 1)
}

/// Canonicalize a hand-entered email: trimmed, lowercased, and required to have a
/// non-empty local part and domain. Emails are the one identifier the user types
/// by hand (D4); the table `CHECK` is the backstop for anything that slips past.
pub(crate) fn normalize_email(value: &str) -> Result<String> {
    let value = value.trim().to_lowercase();
    let valid = value
        .split_once('@')
        .map(|(local, domain)| !local.is_empty() && !domain.is_empty())
        .unwrap_or(false);
    anyhow::ensure!(valid, "enter an email address like name@example.com");
    Ok(value)
}

/// Attach a hand-entered email to `person` (D4). Emails are global — `(kind, value)`
/// is unique — so one that already belongs to somebody else asks for a merge instead
/// of silently moving. The person's own email is a no-op. Returns whether a row was
/// stored. Nothing in the meeting pipeline ever calls this: emails are manual only.
pub(crate) fn record_email(conn: &Connection, person: i64, email: &str) -> Result<bool> {
    let value = normalize_email(email)?;
    if let Some(other) = person_by_identifier(conn, "email", &value)? {
        if other != person {
            anyhow::bail!(
                "email {value} is already an identifier of person {other}; merge the two people instead"
            );
        }
        return Ok(false);
    }
    let stored = conn.execute(
        "INSERT INTO person_identifiers (person_id, kind, value, source, first_seen)
         VALUES (?1, 'email', ?2, 'manual', ?3)",
        params![person, value, chrono::Utc::now().timestamp_millis()],
    )?;
    // An email links its person to a company the moment its domain is known (D5).
    super::ensure_companies_for_person(conn, person)?;
    Ok(stored == 1)
}

/// Detach one of `person`'s emails. Returns whether a row was removed.
pub(crate) fn remove_email(conn: &Connection, person: i64, email: &str) -> Result<bool> {
    let value = normalize_email(email)?;
    let removed = conn.execute(
        "DELETE FROM person_identifiers WHERE person_id = ?1 AND kind = 'email' AND value = ?2",
        params![person, value],
    )?;
    Ok(removed == 1)
}

/// Whether `person` is a shared account (a room device or dial-in line whose mic is
/// open behind several people, D3).
fn person_is_shared(conn: &Connection, person: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM people WHERE id = ?1 AND kind = 'shared')",
        [person],
        |row| row.get(0),
    )?)
}

/// Drop the mic spans whose name resolves to a shared account, so `decide` never treats
/// one as a cluster's unambiguous name. An ambiguous name is dropped too: it can never
/// name a cluster on its own (design), and the spans are keyed by name, so they could
/// belong to either person. Resolution goes through aliases too.
fn drop_shared_mics(conn: &Connection, mics: &mut MicSpans) -> Result<()> {
    let mut drop = Vec::new();
    for name in mics.keys() {
        let unusable = match resolve_name(conn, name)? {
            NameMatch::One(person) => person_is_shared(conn, person)?,
            NameMatch::Many(_) => true,
            NameMatch::None => false,
        };
        if unusable {
            drop.push(name.clone());
        }
    }
    for name in drop {
        mics.remove(&name);
    }
    Ok(())
}

/// Record a meeting's roster into `meeting_participants` (D5): each name resolves to a
/// person, created when nobody holds it yet, so silently present attendees become real
/// people too. An ambiguous name is left unresolved: it attaches to no person and
/// creates no third one (design). `spoke` is set for the people a cluster is bound to.
/// Only new or changed rows are written, so an unchanged roster writes nothing (risk:
/// write amplification). Returns whether any row was inserted or updated.
fn write_participants(conn: &Connection, meeting: i64, roster: &[RosterRow]) -> Result<bool> {
    if roster.is_empty() {
        return Ok(false);
    }
    let spoke_people: BTreeSet<i64> = {
        let mut stmt = conn.prepare(
            "SELECT DISTINCT speaker_id FROM meeting_speakers
             WHERE meeting_id = ?1 AND speaker_id IS NOT NULL",
        )?;
        let rows = stmt
            .query_map([meeting], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        rows
    };
    let mut wrote = false;
    for row in roster {
        let person = match resolve_name(conn, &row.name)? {
            NameMatch::One(person) => person,
            NameMatch::Many(_) => continue,
            NameMatch::None => create_person(conn, &row.name)?,
        };
        // A participant who already has an email links their company too (D5).
        super::ensure_companies_for_person(conn, person)?;
        let spoke = spoke_people.contains(&person);
        let existing: Option<(bool, Option<i64>, Option<i64>)> = conn
            .query_row(
                "SELECT spoke, first_seen_ms, last_seen_ms FROM meeting_participants
                 WHERE meeting_id = ?1 AND person_id = ?2",
                params![meeting, person],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        match existing {
            None => {
                let now = migrations::now_ms();
                conn.execute(
                    "INSERT INTO meeting_participants
                     (meeting_id, person_id, spoke, source, first_seen_ms, last_seen_ms,
                      uuid, created_at, updated_at)
                     VALUES (?1, ?2, ?3, 'roster', ?4, ?5, ?6, ?7, ?7)",
                    params![meeting, person, spoke, row.first_seen_ms, row.last_seen_ms,
                        uuid::Uuid::new_v4().to_string(), now],
                )?;
                wrote = true;
            }
            Some((stored_spoke, first, last)) => {
                // The roster is a full replay, so `first` never moves; widen the window
                // only when a later sighting arrived.
                let first = first.map_or(row.first_seen_ms, |v| v.min(row.first_seen_ms));
                let last = last.map_or(row.last_seen_ms, |v| v.max(row.last_seen_ms));
                if stored_spoke != spoke || first != row.first_seen_ms || last != row.last_seen_ms {
                    conn.execute(
                        "UPDATE meeting_participants SET spoke = ?3, first_seen_ms = ?4, last_seen_ms = ?5,
                            updated_at = ?6
                         WHERE meeting_id = ?1 AND person_id = ?2",
                        params![meeting, person, spoke, first, last, migrations::now_ms()],
                    )?;
                    wrote = true;
                }
            }
        }
    }
    Ok(wrote)
}

/// Who spoke where, and who had a mic open when, for one meeting.
fn load_evidence(conn: &Connection, meeting: i64) -> Result<(Vec<ClusterSpeech>, MicSpans)> {
    let epoch: i64 =
        conn.query_row("SELECT started_at FROM meetings WHERE id = ?1", [meeting], |row| row.get(0))?;
    // Rows always carry their surviving cluster key, so merged-away keys never appear.
    let mut stmt = conn.prepare(
        "SELECT s.cluster_key, s.start_ms, s.end_ms FROM segments s
         JOIN meeting_speakers c ON c.meeting_id = s.meeting_id AND c.cluster_key = s.cluster_key
         WHERE s.meeting_id = ?1 AND c.side = 'far' AND c.merged_into IS NULL
         ORDER BY s.start_ms",
    )?;
    let mut by_key: BTreeMap<String, (Vec<Span>, usize)> = BTreeMap::new();
    for row in stmt.query_map([meeting], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?, row.get::<_, i64>(2)?))
    })? {
        let (key, start, end) = row?;
        let entry = by_key.entry(key).or_default();
        entry.0.push(((start - epoch).max(0) as u64, (end - epoch).max(0) as u64));
        entry.1 += 1;
    }
    let clusters = by_key
        .into_iter()
        .map(|(key, (spans, lines))| ClusterSpeech::new(key, spans, lines))
        .collect();

    let mut mics: MicSpans = BTreeMap::new();
    let mut stmt = conn.prepare(
        "SELECT name, start_ms, end_ms FROM meeting_mic_spans WHERE meeting_id = ?1 AND is_self = 0",
    )?;
    for row in stmt.query_map([meeting], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?, row.get::<_, i64>(2)?))
    })? {
        let (name, start, end) = row?;
        mics.entry(name).or_default().push((start.max(0) as u64, end.max(0) as u64));
    }
    for spans in mics.values_mut() {
        *spans = scoring::merge_spans(std::mem::take(spans));
    }
    Ok((clusters, mics))
}

/// Bind or revoke the automatic names of one meeting's far-side clusters. A cluster a
/// person has named, confirmed or cleared is never touched; one that only carries an
/// automatic name follows the evidence, so it is revoked when the evidence stops holding.
fn apply_auto_names(conn: &Connection, meeting: i64) -> Result<bool> {
    let (clusters, mut mics) = load_evidence(conn, meeting)?;
    // A shared account never takes part in the decision (D3): with its name gone, a cluster
    // with only that account plus one real person open is named after the real person.
    drop_shared_mics(conn, &mut mics)?;
    let picks = scoring::decide(&clusters, &mics);
    let mut stmt = conn.prepare(
        "SELECT cluster_key, speaker_id, name_source FROM meeting_speakers
         WHERE meeting_id = ?1 AND side = 'far' AND merged_into IS NULL",
    )?;
    let current = stmt
        .query_map([meeting], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<i64>>(1)?, row.get::<_, Option<String>>(2)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let mut changed = false;
    for (key, bound, source) in current {
        let automatic = match source.as_deref() {
            None => false,
            Some("uia") => true,
            Some(_) => continue,
        };
        let target = match picks.get(&key) {
            Some(pick) => match resolve_name(conn, &pick.name)? {
                // Several people share the name: the cluster stays unbound for the
                // user to resolve, and no third person is created (design).
                NameMatch::Many(_) => None,
                NameMatch::None => {
                    // Nobody holds the name: create the person and bind the cluster.
                    let person = create_person(conn, &pick.name)?;
                    Some((person, pick.coverage))
                }
                NameMatch::One(person) => {
                    // A shared account is never bound to a cluster, even if it slipped through.
                    if person_is_shared(conn, person)? {
                        None
                    } else {
                        // One person is one cluster per meeting; a second claim is for the user to merge.
                        let taken: bool = conn.query_row(
                            "SELECT EXISTS(SELECT 1 FROM meeting_speakers WHERE meeting_id = ?1
                             AND speaker_id = ?2 AND cluster_key <> ?3 AND merged_into IS NULL)",
                            params![meeting, person, key],
                            |row| row.get(0),
                        )?;
                        if taken {
                            None
                        } else {
                            Some((person, pick.coverage))
                        }
                    }
                }
            },
            None => None,
        };
        match target {
            Some((person, score)) if automatic && bound == Some(person) => {
                conn.execute(
                    "UPDATE meeting_speakers SET bound_score = ?3, updated_at = ?4
                     WHERE meeting_id = ?1 AND cluster_key = ?2",
                    params![meeting, key, score, migrations::now_ms()],
                )?;
            }
            Some((person, score)) => {
                Cluster::bind(conn, meeting, &key, person, "uia", Some(score))?;
                changed = true;
            }
            None if automatic => {
                Cluster::unbind(conn, meeting, &key, false)?;
                changed = true;
            }
            None => {}
        }
    }
    Ok(changed)
}

impl StorageManager {
    /// Store a meeting's mic-open spans, name whatever clusters the evidence allows, and
    /// record the UIA `roster` as participants (D5). A meeting without voice clusters
    /// (voice attribution off or in shadow mode) is left unnamed, but its roster is still
    /// recorded, so silently present attendees count. Returns whether any cluster's name
    /// changed.
    pub(crate) fn auto_name_meeting(
        &self,
        meeting: i64,
        mic_spans: &[MicSpanRow],
        roster: &[RosterRow],
    ) -> Result<bool> {
        self.transaction(|tx| {
            ensure_live_meeting(tx, meeting)?;
            let clusters: i64 = tx.query_row(
                "SELECT count(*) FROM meeting_speakers WHERE meeting_id = ?1 AND side = 'far'",
                [meeting],
                |row| row.get(0),
            )?;
            let changed = if clusters == 0 {
                false
            } else {
                tx.execute("DELETE FROM meeting_mic_spans WHERE meeting_id = ?1", [meeting])?;
                {
                    let now = migrations::now_ms();
                    let mut insert = tx.prepare(
                        "INSERT INTO meeting_mic_spans (meeting_id, name, start_ms, end_ms, is_self, uuid, created_at, updated_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
                    )?;
                    for span in mic_spans {
                        insert.execute(params![
                            meeting,
                            span.name,
                            span.start_ms as i64,
                            span.end_ms as i64,
                            span.is_self,
                            uuid::Uuid::new_v4().to_string(),
                            now
                        ])?;
                    }
                }
                apply_auto_names(tx, meeting)?
            };
            // After naming, so `spoke` sees this round's bindings.
            let participants_changed = write_participants(tx, meeting, roster)?;
            if changed || participants_changed {
                bump_meeting_revision(tx, meeting)?;
            }
            Ok(changed)
        })
    }

    /// The roster names whose mic was open while the cluster spoke, best fit first.
    pub fn speaker_candidates(&self, meeting: i64, key: &str) -> Result<Vec<SpeakerCandidate>> {
        let conn = self.lock_conn();
        let key = Cluster::lookup(&conn, meeting, key)?.cluster_key;
        let (clusters, mics) = load_evidence(&conn, meeting)?;
        let Some(speech) = clusters.iter().find(|cluster| cluster.key == key) else {
            return Ok(Vec::new());
        };
        scoring::candidates(speech, &mics)
            .into_iter()
            .filter(|candidate| !candidate.excluded && candidate.coverage > 0.0)
            .map(|candidate| {
                // Only a uniquely matching name offers a person to pick here; an
                // ambiguous one leaves the slot empty so the user resolves it by id
                // (the ID list is surfaced by the speaker-assignment UI).
                let speaker_id = resolve_name(&conn, &candidate.name)?.one();
                // A shared account is still listed, marked so the user can pick it by hand.
                let shared = match speaker_id {
                    Some(person) => person_is_shared(&conn, person)?,
                    None => false,
                };
                Ok(SpeakerCandidate {
                    speaker_id,
                    name: candidate.name,
                    coverage: candidate.coverage,
                    shared,
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::listen::storage::SegmentInput;

    const EPOCH: i64 = 1_000_000;

    struct Fixture {
        _dir: tempfile::TempDir,
        mgr: StorageManager,
        meeting: i64,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let meeting = mgr.create_active_meeting("meeting", "weekly", EPOCH).unwrap();
        Fixture { _dir: dir, mgr, meeting }
    }

    impl Fixture {
        /// One row spoken by cluster `key` between two points of the meeting, in seconds.
        fn line(&self, key: &str, index: usize, start_s: i64, end_s: i64) {
            self.mgr
                .transaction(|tx| {
                    let cluster = Cluster::ensure(tx, self.meeting, key, index)?;
                    let input = SegmentInput {
                        speaker_id: None,
                        start_ms: EPOCH + start_s * 1000,
                        end_ms: EPOCH + end_s * 1000,
                        text: "words".into(),
                        chapter_title: None,
                        is_overlapping: false,
                    };
                    Cluster::write_segment(tx, self.meeting, &input, Some(&cluster), None)
                })
                .unwrap();
        }

        /// Enough speech for a cluster to qualify: three rows and twelve seconds.
        fn talks(&self, key: &str, index: usize, from_s: i64) {
            for turn in 0..3 {
                let start = from_s + turn * 5;
                self.line(key, index, start, start + 4);
            }
        }

        fn run(&self, mics: &[MicSpanRow]) -> bool {
            self.run_with(mics, &[])
        }

        fn run_with(&self, mics: &[MicSpanRow], roster: &[RosterRow]) -> bool {
            self.mgr.auto_name_meeting(self.meeting, mics, roster).unwrap()
        }

        /// Participants as `(name, spoke, first_ms, last_ms)`, ordered by name.
        fn participants(&self) -> Vec<(String, bool, Option<i64>, Option<i64>)> {
            let conn = self.mgr.conn();
            let mut stmt = conn
                .prepare(
                    "SELECT p.name, mp.spoke, mp.first_seen_ms, mp.last_seen_ms
                     FROM meeting_participants mp JOIN people p ON p.id = mp.person_id
                     ORDER BY p.name",
                )
                .unwrap();
            let rows = stmt
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            rows
        }

        fn speaker(&self, key: &str) -> MeetingSpeaker {
            self.mgr.meeting_speaker(self.meeting, key).unwrap()
        }

        /// Every `email` identifier as `(person_id, value)`, ordered.
        fn emails(&self) -> Vec<(i64, String)> {
            let conn = self.mgr.conn();
            let mut stmt = conn
                .prepare("SELECT person_id, value FROM person_identifiers WHERE kind = 'email' ORDER BY value")
                .unwrap();
            let rows = stmt
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            rows
        }

        fn row_names(&self) -> Vec<String> {
            self.mgr
                .get_meeting(self.meeting)
                .unwrap()
                .unwrap()
                .segments
                .into_iter()
                .map(|segment| segment.speaker_name.unwrap())
                .collect()
        }
    }

    use super::super::MeetingSpeaker;

    fn open(name: &str, start_s: u64, end_s: u64) -> MicSpanRow {
        MicSpanRow { name: name.into(), start_ms: start_s * 1000, end_ms: end_s * 1000, is_self: false }
    }

    fn roster(name: &str, first_s: i64, last_s: i64) -> RosterRow {
        RosterRow { name: name.into(), first_seen_ms: first_s * 1000, last_seen_ms: last_s * 1000 }
    }

    #[test]
    fn a_silently_present_attendee_is_recorded_as_a_participant() {
        // A meeting without voice clusters still records its roster; the attendee never
        // had a mic open, so `spoke` stays 0.
        let f = fixture();
        f.run_with(&[], &[roster("Lucy Liu", 0, 30)]);
        assert_eq!(f.participants(), [("Lucy Liu".into(), false, Some(0), Some(30_000))]);
    }

    #[test]
    fn a_shared_account_and_a_named_one_are_both_participants() {
        let f = fixture();
        let room = f.mgr.ensure_speaker("Meeting Room").unwrap();
        f.mgr.set_person_kind(room, "shared").unwrap();
        f.run_with(&[], &[roster("Meeting Room", 0, 60), roster("Alice", 0, 60)]);
        let names: Vec<String> = f.participants().into_iter().map(|(name, ..)| name).collect();
        assert_eq!(names, ["Alice", "Meeting Room"]);
    }

    #[test]
    fn a_bound_person_is_marked_as_having_spoken() {
        let f = fixture();
        f.talks("s0", 1, 0);
        f.run_with(&[open("Alice", 0, 60)], &[roster("Alice", 0, 60), roster("Lucy Liu", 0, 60)]);
        assert_eq!(
            f.participants(),
            [
                ("Alice".into(), true, Some(0), Some(60_000)),
                ("Lucy Liu".into(), false, Some(0), Some(60_000)),
            ]
        );
    }

    #[test]
    fn an_unchanged_roster_writes_nothing_on_the_next_round() {
        let f = fixture();
        let roster = [roster("Lucy Liu", 0, 30), roster("Alice", 0, 60)];
        f.run_with(&[], &roster);
        let before = f.mgr.conn().total_changes();
        f.run_with(&[], &roster);
        assert_eq!(f.mgr.conn().total_changes(), before);
    }

    #[test]
    fn the_meeting_pipeline_never_touches_emails() {
        // Emails are hand-entered only (D4): a full round of naming and participant
        // writing leaves the `email` identifiers exactly as they were.
        let f = fixture();
        let alice = f.mgr.ensure_speaker("Alice").unwrap();
        f.mgr.add_person_email(alice, "Alice@Corp.com").unwrap();
        let before = f.emails();
        assert_eq!(before, [(alice, "alice@corp.com".into())]);

        f.talks("s0", 1, 0);
        f.run_with(&[open("Alice", 0, 60)], &[roster("Alice", 0, 60), roster("Bob", 0, 60)]);
        assert_eq!(f.emails(), before);
    }

    #[test]
    fn a_cluster_with_one_open_mic_is_named_and_its_rows_follow() {
        let f = fixture();
        f.talks("s0", 1, 0);
        assert_eq!(f.row_names(), ["Speaker 1"; 3]);
        assert!(f.run(&[open("Alice", 0, 60), open("Bob", 0, 0)]));
        let speaker = f.speaker("s0");
        assert_eq!(speaker.display_name, "Alice");
        assert_eq!(speaker.name_source.as_deref(), Some("uia"));
        assert!(speaker.bound_score.unwrap() > 0.99);
        assert_eq!(f.row_names(), ["Alice"; 3]);
        // The same evidence changes nothing the second time.
        assert!(!f.run(&[open("Alice", 0, 60)]));
    }

    #[test]
    fn an_automatic_name_is_revoked_when_a_second_cluster_claims_it() {
        let f = fixture();
        f.talks("s0", 1, 0);
        assert!(f.run(&[open("Alice", 0, 120)]));
        assert_eq!(f.speaker("s0").display_name, "Alice");
        f.talks("s1", 2, 30);
        assert!(f.run(&[open("Alice", 0, 120)]));
        for key in ["s0", "s1"] {
            let speaker = f.speaker(key);
            assert_eq!(speaker.speaker_id, None, "{key}");
            assert_eq!(speaker.name_source, None, "{key}");
        }
        assert_eq!(f.speaker("s0").display_name, "Speaker 1");
        assert_eq!(f.row_names()[0], "Speaker 1");
    }

    #[test]
    fn a_name_a_person_gave_is_never_overwritten() {
        let f = fixture();
        f.talks("s0", 1, 0);
        f.mgr.rename_meeting_speaker(f.meeting, "s0", "Bob", None, None).unwrap();
        assert!(!f.run(&[open("Alice", 0, 60)]));
        assert_eq!(f.speaker("s0").display_name, "Bob");
        assert_eq!(f.speaker("s0").name_source.as_deref(), Some("manual"));
    }

    #[test]
    fn a_uia_suggestion_does_not_overwrite_a_profile_binding() {
        // A profile match outranks a UIA guess (D8): the cluster keeps the profile's
        // person even though Alice's mic was open for the whole cluster.
        let f = fixture();
        f.talks("s0", 1, 0);
        let john = f.mgr.ensure_speaker("John Chen").unwrap();
        f.mgr
            .transaction(|tx| Cluster::bind(tx, f.meeting, "s0", john, "profile", None))
            .unwrap();
        assert!(!f.run(&[open("Alice", 0, 60)]));
        let speaker = f.speaker("s0");
        assert_eq!(speaker.speaker_id, Some(john));
        assert_eq!(speaker.name_source.as_deref(), Some("profile"));
        assert_eq!(speaker.display_name, "John Chen");
    }

    #[test]
    fn confirming_an_automatic_name_locks_it() {
        let f = fixture();
        f.talks("s0", 1, 0);
        f.run(&[open("Alice", 0, 120)]);
        f.mgr.confirm_meeting_speaker(f.meeting, "s0").unwrap();
        assert_eq!(f.speaker("s0").name_source.as_deref(), Some("manual"));
        f.talks("s1", 2, 30);
        // The second claim would have revoked an automatic name; a confirmed one stays.
        f.run(&[open("Alice", 0, 120)]);
        assert_eq!(f.speaker("s0").display_name, "Alice");
        assert_eq!(f.speaker("s1").display_name, "Speaker 2");
    }

    #[test]
    fn clearing_a_cluster_keeps_the_automatic_naming_away() {
        let f = fixture();
        f.talks("s0", 1, 0);
        f.run(&[open("Alice", 0, 60)]);
        f.mgr.clear_meeting_speaker(f.meeting, "s0").unwrap();
        let speaker = f.speaker("s0");
        assert_eq!((speaker.speaker_id, speaker.name_source.as_deref()), (None, Some("manual")));
        assert_eq!(f.row_names(), ["Speaker 1"; 3]);
        assert!(!f.run(&[open("Alice", 0, 60)]));
        assert_eq!(f.speaker("s0").display_name, "Speaker 1");
    }

    #[test]
    fn a_name_a_person_chose_beats_an_automatic_one_when_clusters_merge() {
        let f = fixture();
        f.talks("s0", 1, 0);
        f.talks("s1", 2, 30);
        // Alice's mic was open only while s0 spoke, so only s0 is named.
        f.run(&[open("Alice", 0, 20)]);
        assert_eq!(f.speaker("s0").display_name, "Alice");
        assert_eq!(f.speaker("s1").display_name, "Speaker 2");
        f.mgr.rename_meeting_speaker(f.meeting, "s1", "Bob", None, None).unwrap();
        f.mgr.merge_meeting_speakers(f.meeting, "s1", "s0").unwrap();
        let merged = f.speaker("s0");
        assert_eq!((merged.display_name.as_str(), merged.name_source.as_deref()), ("Bob", Some("manual")));
        assert_eq!(f.row_names(), ["Bob"; 6]);
    }

    #[test]
    fn a_person_is_not_given_to_a_second_cluster_of_the_same_meeting() {
        let f = fixture();
        f.line("s0", 1, 0, 4);
        f.mgr.rename_meeting_speaker(f.meeting, "s0", "Alice", None, None).unwrap();
        f.talks("s1", 2, 10);
        assert!(!f.run(&[open("Alice", 0, 60)]));
        assert_eq!(f.speaker("s1").display_name, "Speaker 2");
    }

    #[test]
    fn a_roster_name_that_belongs_to_a_renamed_person_names_the_cluster_after_that_person() {
        let f = fixture();
        let person = f.mgr.ensure_speaker("Alice Chen").unwrap();
        f.mgr.rename_speaker(person, "Ally").unwrap();
        f.talks("s0", 1, 0);
        assert!(f.run(&[open("Alice Chen", 0, 60)]));
        assert_eq!(f.speaker("s0").speaker_id, Some(person));
        assert_eq!(f.speaker("s0").display_name, "Ally");
        assert_eq!(f.row_names(), ["Ally"; 3]);
    }

    #[test]
    fn mic_state_of_the_local_user_never_names_a_cluster() {
        let f = fixture();
        f.talks("s0", 1, 0);
        let mut me = open("Me", 0, 60);
        me.is_self = true;
        assert!(!f.run(&[me]));
        assert_eq!(f.speaker("s0").display_name, "Speaker 1");
    }

    #[test]
    fn a_meeting_without_voice_clusters_is_left_alone() {
        let f = fixture();
        assert!(!f.run(&[open("Alice", 0, 60)]));
        let stored: i64 = f
            .mgr
            .conn()
            .query_row("SELECT count(*) FROM meeting_mic_spans", [], |row| row.get(0))
            .unwrap();
        assert_eq!(stored, 0);
    }

    #[test]
    fn candidates_list_open_names_with_the_person_each_one_already_is() {
        let f = fixture();
        f.talks("s0", 1, 0);
        let alice = f.mgr.ensure_speaker("Alice").unwrap();
        let mut me = open("Me", 0, 60);
        me.is_self = true;
        f.run(&[open("Alice", 0, 60), open("Bob", 0, 60), open("Cara", 40, 60), me]);
        // Alice and Bob share the cluster, so nothing was named; the dialog still lists both.
        let candidates = f.mgr.speaker_candidates(f.meeting, "s0").unwrap();
        let listed: Vec<_> = candidates.iter().map(|c| (c.name.as_str(), c.speaker_id)).collect();
        assert_eq!(listed, [("Alice", Some(alice)), ("Bob", None)]);
        assert!(candidates.iter().all(|c| c.coverage > 0.99));
    }

    #[test]
    fn renaming_a_person_keeps_the_old_name_resolving_to_them() {
        let f = fixture();
        let person = f.mgr.ensure_speaker("Jazz Zhang").unwrap();
        f.mgr.rename_speaker(person, "Jazz").unwrap();
        assert_eq!(f.mgr.ensure_speaker("Jazz Zhang").unwrap(), person);
        assert_eq!(f.mgr.ensure_speaker("jazz zhang").unwrap(), person);
        assert!(!f.mgr.list_speakers().unwrap().iter().any(|p| p.name == "Jazz Zhang"));
        // Taking the old name back makes it the name again, not an alias of itself.
        f.mgr.rename_speaker(person, "Jazz Zhang").unwrap();
        let names: Vec<String> = f
            .mgr
            .conn()
            .prepare("SELECT value FROM person_identifiers WHERE person_id = ?1 AND kind = 'name'")
            .unwrap()
            .query_map([person], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(names, ["Jazz"]);
    }

    #[test]
    fn a_rename_may_reuse_a_name_that_is_only_another_persons_alias() {
        let f = fixture();
        let alice = f.mgr.ensure_speaker("Alice").unwrap();
        f.mgr.rename_speaker(alice, "Ally").unwrap(); // "Alice" stays as alice's alias
        let other = f.mgr.ensure_speaker("Someone").unwrap();
        f.mgr.rename_speaker(other, "Alice").unwrap();
        assert_ne!(alice, other);
        // "Alice" now names two people: one by display name, one by alias.
        let conn = f.mgr.conn();
        match resolve_name(&conn, "Alice").unwrap() {
            NameMatch::Many(ids) => assert!(ids.contains(&alice) && ids.contains(&other), "{ids:?}"),
            _ => panic!("a name held by two people must be ambiguous"),
        }
    }

    #[test]
    fn choosing_a_candidate_under_another_name_records_it_as_an_alias() {
        let f = fixture();
        f.talks("s0", 1, 0);
        f.mgr.rename_meeting_speaker(f.meeting, "s0", "Al", None, Some("Alice Chen")).unwrap();
        let person = f.speaker("s0").speaker_id.unwrap();
        assert_eq!(f.mgr.ensure_speaker("Alice Chen").unwrap(), person);
        // A roster name that is somebody else's real name is not taken over.
        let bob = f.mgr.ensure_speaker("Bob").unwrap();
        f.mgr.rename_meeting_speaker(f.meeting, "s0", "Al", None, Some("Bob")).unwrap();
        assert_eq!(f.mgr.ensure_speaker("Bob").unwrap(), bob);
    }

    #[test]
    fn merging_people_keeps_both_names_resolving_to_the_survivor() {
        let f = fixture();
        let alice = f.mgr.ensure_speaker("Alice").unwrap();
        let ally = f.mgr.ensure_speaker("Ally").unwrap();
        f.mgr.rename_speaker(alice, "Alice Chen").unwrap();
        f.mgr.merge_speakers(alice, ally).unwrap();
        for name in ["Alice", "Alice Chen", "Ally"] {
            assert_eq!(f.mgr.ensure_speaker(name).unwrap(), ally, "{name}");
        }
    }

    #[test]
    fn deleting_a_person_leaves_their_clusters_unknown_and_locked() {
        let f = fixture();
        f.talks("s0", 1, 0);
        f.run(&[open("Alice", 0, 60)]);
        let person = f.speaker("s0").speaker_id.unwrap();
        f.mgr.delete_speaker(person).unwrap();
        let speaker = f.speaker("s0");
        assert_eq!((speaker.speaker_id, speaker.name_source.as_deref()), (None, Some("manual")));
        assert!(!f.run(&[open("Alice", 0, 60)]));
    }

    #[test]
    fn a_shared_account_never_names_a_cluster_on_its_own() {
        let f = fixture();
        f.talks("s0", 1, 0);
        let room = f.mgr.ensure_speaker("Meeting Room").unwrap();
        f.mgr.set_person_kind(room, "shared").unwrap();
        // The account and one real person both have their mic open for the whole cluster;
        // the account is left out, so the person is the only candidate and takes the name.
        assert!(f.run(&[open("Meeting Room", 0, 60), open("Alice", 0, 60)]));
        let speaker = f.speaker("s0");
        assert_eq!(speaker.display_name, "Alice");
        assert_eq!(speaker.speaker_id, Some(f.mgr.ensure_speaker("Alice").unwrap()));
    }

    #[test]
    fn marking_a_person_shared_revokes_the_automatic_name_but_not_a_manual_one() {
        let f = fixture();
        f.talks("s0", 1, 0);
        f.run(&[open("Alice", 0, 60)]);
        let alice = f.speaker("s0").speaker_id.unwrap();
        assert_eq!(f.speaker("s0").name_source.as_deref(), Some("uia"));
        f.mgr.set_person_kind(alice, "shared").unwrap();
        assert!(f.run(&[open("Alice", 0, 60)]));
        let speaker = f.speaker("s0");
        assert_eq!((speaker.speaker_id, speaker.name_source.as_deref()), (None, None));

        // A name a person chose by hand is left alone even when they are a shared account.
        f.talks("s1", 2, 30);
        f.mgr.rename_meeting_speaker(f.meeting, "s1", "Bob", None, None).unwrap();
        f.mgr.set_person_kind(f.mgr.ensure_speaker("Bob").unwrap(), "shared").unwrap();
        assert!(!f.run(&[open("Bob", 30, 60)]));
        assert_eq!(f.speaker("s1").display_name, "Bob");
    }

    #[test]
    fn clearing_shared_lets_the_account_name_clusters_again() {
        let f = fixture();
        f.talks("s0", 1, 0);
        let room = f.mgr.ensure_speaker("Meeting Room").unwrap();
        f.mgr.set_person_kind(room, "shared").unwrap();
        assert!(!f.run(&[open("Meeting Room", 0, 60)]));
        assert_eq!(f.speaker("s0").display_name, "Speaker 1");
        f.mgr.set_person_kind(room, "person").unwrap();
        assert!(f.run(&[open("Meeting Room", 0, 60)]));
        assert_eq!(f.speaker("s0").speaker_id, Some(room));
        assert_eq!(f.speaker("s0").display_name, "Meeting Room");
    }

    #[test]
    fn candidates_still_list_a_shared_account_with_its_marker() {
        let f = fixture();
        f.talks("s0", 1, 0);
        let room = f.mgr.ensure_speaker("Meeting Room").unwrap();
        f.mgr.set_person_kind(room, "shared").unwrap();
        f.run(&[open("Meeting Room", 0, 60)]);
        let candidates = f.mgr.speaker_candidates(f.meeting, "s0").unwrap();
        assert_eq!(candidates.len(), 1);
        assert!(candidates[0].shared);
        assert_eq!(candidates[0].speaker_id, Some(room));
    }

    #[test]
    fn an_alias_of_a_shared_account_is_left_out_of_naming() {
        let f = fixture();
        f.talks("s0", 1, 0);
        let room = f.mgr.ensure_speaker("Meeting Room").unwrap();
        f.mgr.rename_speaker(room, "Room Account").unwrap(); // the old name becomes an alias
        f.mgr.set_person_kind(room, "shared").unwrap();
        // The roster still shows the alias; it is left out of the decision.
        assert!(!f.run(&[open("Meeting Room", 0, 60)]));
        assert_eq!(f.speaker("s0").display_name, "Speaker 1");
    }

    /// A display name resolves to a person only when exactly one holds it. Two
    /// people may share one, and the lookup then reports every id (design).
    #[test]
    fn a_shared_display_name_reports_all_holders() {
        let f = fixture();
        let first = f.mgr.ensure_speaker("Kevin").unwrap();
        let conn = f.mgr.conn();
        // A second, distinct person with the same display name.
        conn.execute(
            "INSERT INTO people (name, uuid, created_at, updated_at) VALUES ('Kevin', ?1, 1, 1)",
            [uuid::Uuid::new_v4().to_string()],
        )
        .unwrap();
        let second = conn.last_insert_rowid();
        assert_ne!(first, second);

        let mut ids = match resolve_name(&conn, "Kevin").unwrap() {
            NameMatch::Many(ids) => ids,
            _ => panic!("a repeated name must report an ambiguity"),
        };
        ids.sort_unstable();
        let mut want = vec![first, second];
        want.sort_unstable();
        assert_eq!(ids, want);
        // Case differences never hide the ambiguity, and the single-match helper
        // refuses to pick.
        assert!(resolve_name(&conn, "kevin").unwrap().one().is_none());
        assert!(resolve_name(&conn, "Kevin").unwrap().one().is_none());
        assert_eq!(resolve_name(&conn, "Nobody").unwrap().one(), None);
        // Guessing one person for an ambiguous name is an explicit error.
        assert!(person_for_name(&conn, "Kevin").is_err());
    }

    /// An ambiguous roster name attaches to no person and creates no third one,
    /// and an ambiguous mic name never names a cluster (design: name-only
    /// ingestion never guesses).
    #[test]
    fn an_ambiguous_roster_name_neither_binds_nor_creates() {
        let f = fixture();
        f.talks("s0", 1, 0);
        {
            let conn = f.mgr.conn();
            for _ in 0..2 {
                conn.execute(
                    "INSERT INTO people (name, uuid, created_at, updated_at) VALUES ('Kevin', ?1, 1, 1)",
                    [uuid::Uuid::new_v4().to_string()],
                )
                .unwrap();
            }
        }
        let before: i64 = f
            .mgr
            .conn()
            .query_row("SELECT count(*) FROM people", [], |r| r.get(0))
            .unwrap();

        f.run_with(&[open("Kevin", 0, 60)], &[roster("Kevin", 0, 60)]);

        // The cluster stays unbound...
        assert_eq!(f.speaker("s0").speaker_id, None);
        // ...and the roster added neither a participant nor a person.
        let conn = f.mgr.conn();
        let after: i64 = conn.query_row("SELECT count(*) FROM people", [], |r| r.get(0)).unwrap();
        assert_eq!(after, before);
        let participants: i64 = conn
            .query_row("SELECT count(*) FROM meeting_participants", [], |r| r.get(0))
            .unwrap();
        assert_eq!(participants, 0);
    }

    /// A UIA-only binding is the weakest kind: when the mic name it came from
    /// stops being unique (a second person adopts the same label), re-evaluating
    /// the evidence revokes the binding instead of leaving an arbitrary person
    /// attached (spec: ambiguous names never silently bind).
    #[test]
    fn an_ambiguous_uia_name_revokes_a_uia_only_binding() {
        let f = fixture();
        f.talks("s0", 1, 0);
        let kevin = f.mgr.ensure_speaker("Kevin").unwrap();
        // First round: the name is unique, so UIA binds the cluster.
        assert!(f.run(&[open("Kevin", 0, 60)]));
        assert_eq!(f.speaker("s0").speaker_id, Some(kevin));
        assert_eq!(f.speaker("s0").name_source.as_deref(), Some("uia"));

        // A second real person now shares the display label.
        f.mgr
            .conn()
            .execute(
                "INSERT INTO people (name, uuid, created_at, updated_at) VALUES ('Kevin', ?1, 1, 1)",
                [uuid::Uuid::new_v4().to_string()],
            )
            .unwrap();

        // Re-evaluating the same mic evidence must drop the now-ambiguous binding.
        assert!(f.run(&[open("Kevin", 0, 60)]));
        let speaker = f.speaker("s0");
        assert_eq!(speaker.speaker_id, None);
        assert_eq!(speaker.name_source, None);
    }

    /// A voice-profile match binds by person id and outranks any name evidence.
    /// When two people share a display name, an ambiguous UIA name for that
    /// label must not touch a binding that a profile established by id (spec).
    #[test]
    fn an_ambiguous_uia_name_leaves_a_profile_binding_by_id_untouched() {
        let f = fixture();
        f.talks("s0", 1, 0);
        let first = f.mgr.ensure_speaker("Kevin").unwrap();
        f.mgr
            .conn()
            .execute(
                "INSERT INTO people (name, uuid, created_at, updated_at) VALUES ('Kevin', ?1, 1, 1)",
                [uuid::Uuid::new_v4().to_string()],
            )
            .unwrap();
        f.mgr
            .transaction(|tx| Cluster::bind(tx, f.meeting, "s0", first, "profile", None))
            .unwrap();

        assert!(!f.run(&[open("Kevin", 0, 60)]));
        let speaker = f.speaker("s0");
        assert_eq!(speaker.speaker_id, Some(first));
        assert_eq!(speaker.name_source.as_deref(), Some("profile"));
    }

    /// A manual choice is the strongest evidence and is recorded by id. An
    /// ambiguous UIA name that resolves to multiple people must never move a
    /// cluster that the user attached to a specific person (spec).
    #[test]
    fn an_ambiguous_uia_name_leaves_a_manual_binding_by_id_untouched() {
        let f = fixture();
        f.talks("s0", 1, 0);
        let first = f.mgr.ensure_speaker("Kevin").unwrap();
        f.mgr
            .conn()
            .execute(
                "INSERT INTO people (name, uuid, created_at, updated_at) VALUES ('Kevin', ?1, 1, 1)",
                [uuid::Uuid::new_v4().to_string()],
            )
            .unwrap();
        // Manual rename that selects the first Kevin by id.
        f.mgr.rename_meeting_speaker(f.meeting, "s0", "Kevin", Some(first), None).unwrap();

        assert!(!f.run(&[open("Kevin", 0, 60)]));
        let speaker = f.speaker("s0");
        assert_eq!(speaker.speaker_id, Some(first));
        assert_eq!(speaker.name_source.as_deref(), Some("manual"));
    }
}
