// Automatic naming of unknown voice clusters (spec tasks 6.6 and 6.8).
//
// UIA reports which microphones are open, never who is talking, so the only sound
// inference is an exclusion: someone who was muted while a cluster spoke is not that
// cluster's voice. These pure functions score one cluster's speech against the
// mic-open spans of every roster name, so a live meeting and a finished one share
// one implementation.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

pub(crate) type Span = (u64, u64);
/// Mic-open spans per roster name, in session-relative milliseconds.
pub(crate) type MicSpans = BTreeMap<String, Vec<Span>>;

/// Share of a cluster's speech a sole candidate's mic must have been open for (`C_auto`).
const COVERAGE_AUTO: f64 = 0.8;
/// Speech and lines a cluster needs before it may be named.
const MIN_VOICED_MS: u64 = 8_000;
const MIN_LINES: usize = 3;
/// A name that was muted for longer than the larger of these is excluded.
const MUTE_FLOOR_MS: u64 = 2_000;
const MUTE_SHARE: f64 = 0.10;

/// Where one cluster spoke and over how many transcript lines.
#[derive(Debug, Clone)]
pub(crate) struct ClusterSpeech {
    pub key: String,
    spans: Vec<Span>,
    lines: usize,
}

impl ClusterSpeech {
    pub(crate) fn new(key: impl Into<String>, spans: Vec<Span>, lines: usize) -> Self {
        Self { key: key.into(), spans: merge_spans(spans), lines }
    }

    fn voiced_ms(&self) -> u64 {
        self.spans.iter().map(|(start, end)| end - start).sum()
    }

    fn qualifies(&self) -> bool {
        self.voiced_ms() >= MIN_VOICED_MS && self.lines >= MIN_LINES
    }
}

/// One roster name scored against one cluster.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Candidate {
    pub name: String,
    /// Share of the cluster's speech during which this name's mic was open.
    pub coverage: f64,
    /// Muted for too much of the speech for the voice to be theirs.
    pub excluded: bool,
}

/// A name chosen for a cluster, with the evidence behind it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Pick {
    pub name: String,
    pub coverage: f64,
}

/// Sort, drop empty spans and join overlapping or touching ones.
pub(crate) fn merge_spans(mut spans: Vec<Span>) -> Vec<Span> {
    spans.retain(|(start, end)| end > start);
    spans.sort_unstable();
    let mut merged: Vec<Span> = Vec::with_capacity(spans.len());
    for (start, end) in spans {
        match merged.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    merged
}

/// Total overlap of two lists that are each sorted and merged.
fn overlap_ms(a: &[Span], b: &[Span]) -> u64 {
    let (mut i, mut j, mut total) = (0, 0, 0);
    while i < a.len() && j < b.len() {
        let start = a[i].0.max(b[j].0);
        let end = a[i].1.min(b[j].1);
        if end > start {
            total += end - start;
        }
        if a[i].1 < b[j].1 {
            i += 1;
        } else {
            j += 1;
        }
    }
    total
}

/// Every roster name scored against one cluster: names that were not muted for long
/// first, best coverage first. A name with no open time at all is still listed (as
/// excluded), so the caller decides what to show.
pub(crate) fn candidates(speech: &ClusterSpeech, mics: &MicSpans) -> Vec<Candidate> {
    let voiced = speech.voiced_ms();
    if voiced == 0 {
        return Vec::new();
    }
    let allowed_mute = MUTE_FLOOR_MS.max((voiced as f64 * MUTE_SHARE) as u64);
    let mut scored: Vec<Candidate> = mics
        .iter()
        .map(|(name, open)| {
            let open_ms = overlap_ms(&speech.spans, open).min(voiced);
            Candidate {
                name: name.clone(),
                coverage: open_ms as f64 / voiced as f64,
                excluded: voiced - open_ms > allowed_mute,
            }
        })
        .collect();
    scored.sort_by(|a, b| {
        a.excluded
            .cmp(&b.excluded)
            .then(b.coverage.partial_cmp(&a.coverage).unwrap_or(Ordering::Equal))
            .then_with(|| a.name.cmp(&b.name))
    });
    scored
}

/// The clusters that can be named without asking, keyed by cluster key.
///
/// A cluster is named when exactly one roster name is left after the muted ones are
/// excluded and that name's mic covered at least `C_auto` of its speech. A name that is
/// the only candidate of two or more clusters is a shared account (a meeting-room
/// device, a dial-in line): its mic says nothing about who spoke, so it is dropped from
/// every cluster before uniqueness is checked. A cluster whose other candidate remains
/// can then still be named. Only clusters with enough speech count either way; a stray
/// fragment neither gets a name nor blocks one.
pub(crate) fn decide(clusters: &[ClusterSpeech], mics: &MicSpans) -> BTreeMap<String, Pick> {
    let scored: Vec<(&ClusterSpeech, Vec<Candidate>)> = clusters
        .iter()
        .filter(|cluster| cluster.qualifies())
        .map(|cluster| (cluster, candidates(cluster, mics)))
        .collect();
    let mut left: Vec<BTreeSet<&str>> = scored
        .iter()
        .map(|(_, scores)| {
            scores.iter().filter(|c| !c.excluded).map(|c| c.name.as_str()).collect()
        })
        .collect();

    loop {
        let mut sole_of: BTreeMap<&str, usize> = BTreeMap::new();
        for names in &left {
            if let (1, Some(name)) = (names.len(), names.iter().next()) {
                *sole_of.entry(name).or_default() += 1;
            }
        }
        let shared: Vec<&str> =
            sole_of.into_iter().filter(|(_, count)| *count >= 2).map(|(name, _)| name).collect();
        if shared.is_empty() {
            break;
        }
        for names in &mut left {
            for name in &shared {
                names.remove(name);
            }
        }
    }

    scored
        .iter()
        .zip(&left)
        .filter_map(|((cluster, scores), names)| {
            let name = match (names.len(), names.iter().next()) {
                (1, Some(name)) => *name,
                _ => return None,
            };
            let coverage = scores.iter().find(|c| c.name == name)?.coverage;
            (coverage >= COVERAGE_AUTO)
                .then(|| (cluster.key.clone(), Pick { name: name.to_owned(), coverage }))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mics(entries: &[(&str, &[Span])]) -> MicSpans {
        entries.iter().map(|(name, spans)| (name.to_string(), merge_spans(spans.to_vec()))).collect()
    }

    fn speech(key: &str, spans: &[Span], lines: usize) -> ClusterSpeech {
        ClusterSpeech::new(key, spans.to_vec(), lines)
    }

    /// The shape of the first minutes of a real Teams meeting: a room account whose
    /// mic never closed, and one participant who opened theirs only while the first
    /// voice spoke. Times are session-relative milliseconds.
    fn room_meeting() -> (Vec<ClusterSpeech>, MicSpans) {
        let mics = mics(&[
            ("Room Guest", &[(0, 170_000)]),
            ("Dana", &[(11_000, 47_000), (69_000, 90_000)]),
            ("Eli", &[]),
        ]);
        let clusters = vec![
            speech("s0", &[(10_700, 38_700), (42_700, 46_700), (68_700, 76_700), (85_700, 87_700)], 6),
            speech(
                "s1",
                &[(46_700, 53_700), (55_700, 66_700), (76_700, 93_700), (132_700, 155_700)],
                14,
            ),
            speech("s2", &[(93_700, 132_700), (152_700, 168_700)], 30),
        ];
        (clusters, mics)
    }

    #[test]
    fn room_account_is_dropped_so_the_distinguishing_mic_names_its_cluster() {
        let (clusters, mics) = room_meeting();
        let picks = decide(&clusters, &mics);
        assert_eq!(picks.keys().collect::<Vec<_>>(), ["s0"]);
        assert_eq!(picks["s0"].name, "Dana");
        assert!(picks["s0"].coverage > 0.95);
    }

    #[test]
    fn two_clusters_behind_one_open_mic_stay_unnamed() {
        let mics = mics(&[("Room Guest", &[(0, 100_000)])]);
        let clusters = vec![
            speech("s0", &[(1_000, 20_000)], 5),
            speech("s1", &[(30_000, 60_000)], 7),
        ];
        assert!(decide(&clusters, &mics).is_empty());
    }

    #[test]
    fn a_one_to_one_call_names_the_remote_participant() {
        let mics = mics(&[("Alice", &[(0, 60_000)]), ("Bob", &[])]);
        let picks = decide(&[speech("s0", &[(1_000, 30_000)], 4)], &mics);
        assert_eq!(picks["s0"].name, "Alice");
    }

    #[test]
    fn two_open_mics_leave_the_cluster_unnamed() {
        let mics = mics(&[("Alice", &[(0, 60_000)]), ("Bob", &[(0, 60_000)])]);
        assert!(decide(&[speech("s0", &[(1_000, 30_000)], 4)], &mics).is_empty());
    }

    #[test]
    fn muting_beyond_ten_percent_excludes_a_name() {
        // 40 s of speech allow 4 s of mute: 3 s keeps Alice, 5 s excludes her.
        let speech = speech("s0", &[(0, 40_000)], 5);
        let kept = candidates(&speech, &mics(&[("Alice", &[(3_000, 40_000)])]));
        assert!(!kept[0].excluded);
        let gone = candidates(&speech, &mics(&[("Alice", &[(5_000, 40_000)])]));
        assert!(gone[0].excluded);
    }

    #[test]
    fn short_speech_gets_a_two_second_mute_allowance() {
        // 10 s of speech: 10 % is 1 s, but the floor is 2 s.
        let speech = speech("s0", &[(0, 10_000)], 4);
        let kept = candidates(&speech, &mics(&[("Alice", &[(1_500, 10_000)])]));
        assert!(!kept[0].excluded);
        let gone = candidates(&speech, &mics(&[("Alice", &[(2_500, 10_000)])]));
        assert!(gone[0].excluded);
    }

    #[test]
    fn clusters_with_too_little_speech_or_too_few_lines_are_not_named() {
        let mics = mics(&[("Alice", &[(0, 60_000)])]);
        assert!(decide(&[speech("s0", &[(0, 7_000)], 5)], &mics).is_empty());
        assert!(decide(&[speech("s0", &[(0, 30_000)], 2)], &mics).is_empty());
    }

    #[test]
    fn a_small_fragment_does_not_block_a_qualifying_cluster() {
        let mics = mics(&[("Alice", &[(0, 100_000)])]);
        let clusters = vec![
            speech("s0", &[(1_000, 30_000)], 6),
            speech("s1", &[(40_000, 43_000)], 1),
        ];
        let picks = decide(&clusters, &mics);
        assert_eq!(picks.keys().collect::<Vec<_>>(), ["s0"]);
    }

    #[test]
    fn candidates_rank_by_coverage_and_list_excluded_names_last() {
        let speech = speech("s0", &[(0, 20_000)], 4);
        let ranked = candidates(
            &speech,
            &mics(&[
                ("Alice", &[(0, 20_000)]),
                ("Bob", &[(1_000, 20_000)]),
                ("Cara", &[(0, 5_000)]),
                ("Dan", &[]),
            ]),
        );
        let names: Vec<_> = ranked.iter().map(|c| (c.name.as_str(), c.excluded)).collect();
        assert_eq!(names, [("Alice", false), ("Bob", false), ("Cara", true), ("Dan", true)]);
        assert_eq!(ranked[0].coverage, 1.0);
    }

    #[test]
    fn merging_spans_joins_overlaps_and_drops_empty_ones() {
        assert_eq!(
            merge_spans(vec![(5, 9), (1, 3), (3, 4), (8, 12), (20, 20)]),
            [(1, 4), (5, 12)]
        );
    }
}
