// Naming evidence and automatic names for voice clusters (spec tasks 6.6 and 6.8): who had
// an open microphone while each cluster spoke, which name that makes unambiguous, and the
// aliases that keep an old UIA name pointing at the same person.

use std::collections::BTreeMap;

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use specta::Type;

use super::{Cluster, StorageManager};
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

/// The existing person called `name`: by name first, then by alias.
pub(crate) fn person_by_name_or_alias(conn: &Connection, name: &str) -> Result<Option<i64>> {
    let by_name = conn
        .query_row("SELECT id FROM people WHERE name = ?1", [name], |row| row.get(0))
        .optional()?;
    if by_name.is_some() {
        return Ok(by_name);
    }
    Ok(conn
        .query_row("SELECT speaker_id FROM speaker_aliases WHERE alias = ?1", [name], |row| row.get(0))
        .optional()?)
}

/// The person called `name`, created when nobody is.
pub(crate) fn person_for_name(conn: &Connection, name: &str) -> Result<i64> {
    if let Some(id) = person_by_name_or_alias(conn, name)? {
        return Ok(id);
    }
    conn.execute("INSERT INTO people (name) VALUES (?1)", [name])?;
    Ok(conn.last_insert_rowid())
}

/// Remember `alias` as another name of `person`. A name that is already somebody's real
/// name is left alone (that is a merge, not an alias), and so is one that already points at
/// a person. Returns whether a new alias was stored.
pub(crate) fn record_alias(conn: &Connection, person: i64, alias: &str, source: &str) -> Result<bool> {
    let alias = alias.trim();
    if alias.is_empty() {
        return Ok(false);
    }
    let is_a_name: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM people WHERE name = ?1 COLLATE NOCASE)",
        [alias],
        |row| row.get(0),
    )?;
    if is_a_name {
        return Ok(false);
    }
    let stored = conn.execute(
        "INSERT INTO speaker_aliases (speaker_id, alias, source, first_seen)
         VALUES (?1, ?2, ?3, ?4) ON CONFLICT(alias) DO NOTHING",
        params![person, alias, source, chrono::Utc::now().timestamp_millis()],
    )?;
    Ok(stored == 1)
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
/// one as a cluster's unambiguous name. Resolution goes through aliases too.
fn drop_shared_mics(conn: &Connection, mics: &mut MicSpans) -> Result<()> {
    let mut shared = Vec::new();
    for name in mics.keys() {
        if let Some(person) = person_by_name_or_alias(conn, name)? {
            if person_is_shared(conn, person)? {
                shared.push(name.clone());
            }
        }
    }
    for name in shared {
        mics.remove(&name);
    }
    Ok(())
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
            Some(pick) => {
                let existing = person_by_name_or_alias(conn, &pick.name)?;
                // A shared account is never bound to a cluster, even if it slipped through.
                let shared = match existing {
                    Some(person) => person_is_shared(conn, person)?,
                    None => false,
                };
                if shared {
                    None
                } else {
                    // One person is one cluster per meeting; a second claim is for the user to merge.
                    let taken: bool = match existing {
                        Some(person) => conn.query_row(
                            "SELECT EXISTS(SELECT 1 FROM meeting_speakers WHERE meeting_id = ?1
                             AND speaker_id = ?2 AND cluster_key <> ?3 AND merged_into IS NULL)",
                            params![meeting, person, key],
                            |row| row.get(0),
                        )?,
                        None => false,
                    };
                    if taken {
                        None
                    } else {
                        let person = match existing {
                            Some(person) => person,
                            None => person_for_name(conn, &pick.name)?,
                        };
                        Some((person, pick.coverage))
                    }
                }
            }
            None => None,
        };
        match target {
            Some((person, score)) if automatic && bound == Some(person) => {
                conn.execute(
                    "UPDATE meeting_speakers SET bound_score = ?3 WHERE meeting_id = ?1 AND cluster_key = ?2",
                    params![meeting, key, score],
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
    /// Store a meeting's mic-open spans and name whatever clusters the evidence allows.
    /// A meeting without voice clusters (voice attribution off or in shadow mode) is left
    /// alone. Returns whether any cluster's name changed.
    pub(crate) fn auto_name_meeting(&self, meeting: i64, mic_spans: &[MicSpanRow]) -> Result<bool> {
        self.transaction(|tx| {
            let clusters: i64 = tx.query_row(
                "SELECT count(*) FROM meeting_speakers WHERE meeting_id = ?1 AND side = 'far'",
                [meeting],
                |row| row.get(0),
            )?;
            if clusters == 0 {
                return Ok(false);
            }
            tx.execute("DELETE FROM meeting_mic_spans WHERE meeting_id = ?1", [meeting])?;
            {
                let mut insert = tx.prepare(
                    "INSERT INTO meeting_mic_spans (meeting_id, name, start_ms, end_ms, is_self)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                )?;
                for span in mic_spans {
                    insert.execute(params![meeting, span.name, span.start_ms as i64, span.end_ms as i64, span.is_self])?;
                }
            }
            apply_auto_names(tx, meeting)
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
                let speaker_id = person_by_name_or_alias(&conn, &candidate.name)?;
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
            self.mgr.auto_name_meeting(self.meeting, mics).unwrap()
        }

        fn speaker(&self, key: &str) -> MeetingSpeaker {
            self.mgr.meeting_speaker(self.meeting, key).unwrap()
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
        f.mgr.rename_meeting_speaker(f.meeting, "s0", "Bob", None).unwrap();
        assert!(!f.run(&[open("Alice", 0, 60)]));
        assert_eq!(f.speaker("s0").display_name, "Bob");
        assert_eq!(f.speaker("s0").name_source.as_deref(), Some("manual"));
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
        f.mgr.rename_meeting_speaker(f.meeting, "s1", "Bob", None).unwrap();
        f.mgr.merge_meeting_speakers(f.meeting, "s1", "s0").unwrap();
        let merged = f.speaker("s0");
        assert_eq!((merged.display_name.as_str(), merged.name_source.as_deref()), ("Bob", Some("manual")));
        assert_eq!(f.row_names(), ["Bob"; 6]);
    }

    #[test]
    fn a_person_is_not_given_to_a_second_cluster_of_the_same_meeting() {
        let f = fixture();
        f.line("s0", 1, 0, 4);
        f.mgr.rename_meeting_speaker(f.meeting, "s0", "Alice", None).unwrap();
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
        let aliases: Vec<String> = f
            .mgr
            .conn()
            .prepare("SELECT alias FROM speaker_aliases WHERE speaker_id = ?1")
            .unwrap()
            .query_map([person], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(aliases, ["Jazz"]);
    }

    #[test]
    fn a_name_that_is_another_persons_alias_asks_for_a_merge() {
        let f = fixture();
        let alice = f.mgr.ensure_speaker("Alice").unwrap();
        f.mgr.rename_speaker(alice, "Ally").unwrap();
        let other = f.mgr.ensure_speaker("Someone").unwrap();
        let error = f.mgr.rename_speaker(other, "Alice").unwrap_err().to_string();
        assert!(error.contains("merge"), "{error}");
    }

    #[test]
    fn choosing_a_candidate_under_another_name_records_it_as_an_alias() {
        let f = fixture();
        f.talks("s0", 1, 0);
        f.mgr.rename_meeting_speaker(f.meeting, "s0", "Al", Some("Alice Chen")).unwrap();
        let person = f.speaker("s0").speaker_id.unwrap();
        assert_eq!(f.mgr.ensure_speaker("Alice Chen").unwrap(), person);
        // A roster name that is somebody else's real name is not taken over.
        let bob = f.mgr.ensure_speaker("Bob").unwrap();
        f.mgr.rename_meeting_speaker(f.meeting, "s0", "Al", Some("Bob")).unwrap();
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
        f.mgr.rename_meeting_speaker(f.meeting, "s1", "Bob", None).unwrap();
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

    #[test]
    fn a_v3_database_migrates_to_latest_without_losing_clusters_or_names() {
        use rusqlite_migration::{Migrations, M};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("listen.db");
        {
            let mut conn = Connection::open(&path).unwrap();
            conn.pragma_update(None, "foreign_keys", true).unwrap();
            Migrations::new(vec![
                M::up(super::super::BASELINE_SCHEMA_SQL),
                M::up(super::super::GRANOLA_ALIGNMENT_SQL),
                M::up(include_str!("../speaker_clusters.sql")),
            ])
            .to_latest(&mut conn)
            .unwrap();
            conn.execute_batch(
                "INSERT INTO meetings (id, mode, title, started_at) VALUES (7, 'meeting', 'old', 500);
                 INSERT INTO speakers (id, name) VALUES (3, 'Ada');
                 INSERT INTO meeting_speakers (meeting_id, cluster_key, side, display_index, speaker_id, name_source, merged_into)
                     VALUES (7, 's0', 'far', 1, 3, 'manual', NULL),
                            (7, 's1', 'far', 2, NULL, NULL, 's0'),
                            (7, 's2', 'far', 3, NULL, NULL, NULL);
                 INSERT INTO segments (meeting_id, speaker_id, speaker_label, cluster_key, start_ms, end_ms, text)
                     VALUES (7, 3, NULL, 's0', 500, 900, 'hello'),
                            (7, NULL, 'Speaker 3', 's2', 1000, 1400, 'world');",
            )
            .unwrap();
            let version: u32 = conn.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
            assert_eq!(version, 3);
        }

        let mgr = StorageManager::open_at(&path).unwrap();
        let speakers = mgr.list_meeting_speakers(7).unwrap();
        let shown: Vec<_> = speakers
            .iter()
            .map(|s| (s.cluster_key.as_str(), s.display_name.as_str(), s.name_source.as_deref()))
            .collect();
        assert_eq!(shown, [("s0", "Ada", Some("manual")), ("s2", "Speaker 3", None)]);
        let names: Vec<_> = mgr
            .get_meeting(7)
            .unwrap()
            .unwrap()
            .segments
            .into_iter()
            .map(|s| s.speaker_name.unwrap())
            .collect();
        assert_eq!(names, ["Ada", "Speaker 3"]);
        // The merge redirect survived the rebuild, and the new sources are accepted.
        assert_eq!(mgr.meeting_speaker(7, "s1").unwrap().cluster_key, "s0");
        mgr.conn()
            .execute("UPDATE meeting_speakers SET name_source = 'uia' WHERE meeting_id = 7 AND cluster_key = 's2'", [])
            .unwrap();
        let violations: i64 = mgr
            .conn()
            .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| row.get(0))
            .unwrap();
        assert_eq!(violations, 0);
        let version: u32 = mgr.conn().pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
        assert_eq!(version, 5);
    }
}
