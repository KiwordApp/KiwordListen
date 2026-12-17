use std::collections::BTreeMap;

use super::embedding::cosine_similarity;
use super::identity::Embedder;
use crate::audio_toolkit::constants::WHISPER_SAMPLE_RATE;
use crate::listen::side_tap::VoicedSamples;

const WINDOW_SAMPLES: usize = 2 * WHISPER_SAMPLE_RATE as usize;
const HOP_SAMPLES: usize = WHISPER_SAMPLE_RATE as usize;
// ASR text timestamps lag the speech on the session clock.
pub(crate) const LINE_PRE_MARGIN_MS: u64 = 800;
pub(crate) const LINE_POST_MARGIN_MS: u64 = 200;

#[derive(Clone, Copy)]
pub(crate) struct WindowThresholds {
    pub join: f32,
    pub merge: f32,
    pub min_new_windows: usize,
    pub min_piece_ms: u64,
    pub min_voiced_window_ms: u64,
}

impl Default for WindowThresholds {
    fn default() -> Self {
        // Initial values to be fitted from shadow logs.
        Self {
            join: 0.65,
            merge: 0.72,
            min_new_windows: 3,
            min_piece_ms: 1500,
            min_voiced_window_ms: 1200,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct LinePiece {
    pub start_ms: u64,
    pub end_ms: u64,
    pub cluster_key: String,
    pub display_index: usize,
    pub confidence: f32,
}

struct Window {
    start_ms: u64,
    end_ms: u64,
    embedding: Vec<f32>,
    cluster: Option<usize>,
}

impl Window {
    fn centre(&self) -> u64 {
        self.start_ms + (self.end_ms - self.start_ms) / 2
    }
}

#[derive(Default)]
struct Cluster {
    // Sum of unit vectors; cosine normalizes it when comparing centroids.
    sum: Vec<f32>,
    count: usize,
    merged_into: Option<usize>,
}

impl Cluster {
    fn add(&mut self, embedding: &[f32]) {
        if self.sum.is_empty() {
            self.sum.resize(embedding.len(), 0.0);
        }
        for (total, x) in self.sum.iter_mut().zip(embedding) {
            *total += x;
        }
        self.count += 1;
    }
}

pub(crate) struct WindowClusterer {
    pub thresholds: WindowThresholds,
    cap: usize,
    clusters: Vec<Cluster>,
    windows: Vec<Window>,
    by_time: BTreeMap<(u64, u64), usize>,
    candidate: Vec<usize>,
    candidate_mean: Cluster,
    merges: usize,
    pub(super) key_rewrites: Vec<(String, String, usize)>,
}

impl WindowClusterer {
    pub fn new(cap: usize, thresholds: WindowThresholds) -> Self {
        Self {
            thresholds,
            cap: cap.max(1),
            clusters: Vec::new(),
            windows: Vec::new(),
            by_time: BTreeMap::new(),
            candidate: Vec::new(),
            candidate_mean: Cluster::default(),
            merges: 0,
            key_rewrites: Vec::new(),
        }
    }

    fn survivor(&self, mut id: usize) -> usize {
        while let Some(parent) = self.clusters[id].merged_into {
            id = parent;
        }
        id
    }

    fn resolve_index(&self, key: &str) -> Option<usize> {
        let id = key.strip_prefix('s')?.parse().ok()?;
        self.clusters.get(id)?;
        Some(self.survivor(id))
    }

    pub fn resolve_key(&self, key: &str) -> Option<String> {
        self.resolve_index(key).map(|id| format!("s{id}"))
    }

    pub fn display_index(&self, key: &str) -> Option<usize> {
        self.resolve_index(key).map(|id| id + 1)
    }

    fn closest(&self, embedding: &[f32]) -> Option<(usize, f32)> {
        self.clusters.iter().enumerate()
            .filter(|(_, c)| c.merged_into.is_none())
            .map(|(id, c)| (id, cosine_similarity(embedding, &c.sum)))
            .max_by(|a, b| a.1.total_cmp(&b.1))
    }

    pub fn nearest(&self, embedding: &[f32]) -> Option<(String, f32)> {
        self.closest(embedding).map(|(id, score)| (format!("s{id}"), score))
    }

    /// The resolved cluster's voiceprint: the unit-normalized sum of its
    /// windows' embeddings (design D9). `None` for an unknown key or a
    /// degenerate cluster with no direction.
    pub fn centroid(&self, key: &str) -> Option<Vec<f32>> {
        let id = self.resolve_index(key)?;
        let sum = &self.clusters[id].sum;
        (sum.iter().map(|x| x * x).sum::<f32>() > 0.0).then(|| super::profiles::unit_normalized(sum))
    }

    /// Key and unit-normalized voiceprint of every surviving cluster, in key
    /// order (design D9). Written once at stop so later meetings can match
    /// these clusters; merged-away and directionless clusters are absent.
    pub fn centroids(&self) -> Vec<(String, Vec<f32>)> {
        self.clusters.iter().enumerate()
            .filter(|(_, cluster)| cluster.merged_into.is_none())
            .filter_map(|(id, cluster)| {
                let squared: f32 = cluster.sum.iter().map(|x| x * x).sum();
                (squared > 0.0).then(|| (format!("s{id}"), super::profiles::unit_normalized(&cluster.sum)))
            })
            .collect()
    }

    pub fn alive_count(&self) -> usize {
        self.clusters.len() - self.merges
    }

    /// Embed before committing any new windows, so a failed line cannot
    /// leave a partial candidate. Adjacent ASR lines may share a margin.
    pub fn observe(
        &mut self,
        audio: &VoicedSamples,
        embedder: &mut dyn Embedder,
    ) -> Result<Vec<usize>, String> {
        let mut batch = Vec::new();
        for start in (0..audio.pcm.len()).step_by(HOP_SAMPLES) {
            let end = (start + WINDOW_SAMPLES).min(audio.pcm.len());
            let voiced_ms = (end - start) as u64 * 1000 / WHISPER_SAMPLE_RATE as u64;
            if voiced_ms < self.thresholds.min_voiced_window_ms {
                break;
            }
            let bounds = audio.bounds_ms(start, end);
            let embedding = if self.by_time.contains_key(&bounds) {
                None
            } else {
                let mut vector = embedder.embed(&audio.pcm[start..end])?;
                let norm = vector.iter().map(|x| x * x).sum::<f32>().sqrt();
                if !norm.is_finite() || norm == 0.0 {
                    return Err("invalid speaker embedding".into());
                }
                vector.iter_mut().for_each(|x| *x /= norm);
                Some(vector)
            };
            batch.push((bounds, embedding));
            if end == audio.pcm.len() {
                break;
            }
        }
        Ok(batch.into_iter().map(|(bounds, embedding)| match embedding {
            Some(vector) => self.assign(bounds, vector),
            None => self.by_time[&bounds],
        }).collect())
    }

    fn assign(&mut self, bounds: (u64, u64), embedding: Vec<f32>) -> usize {
        let index = self.windows.len();
        let nearest = self.closest(&embedding);
        let inherited = self.windows.last().and_then(|w| w.cluster);
        self.windows.push(Window {
            start_ms: bounds.0, end_ms: bounds.1, embedding, cluster: inherited,
        });
        self.by_time.insert(bounds, index);
        let vector = &self.windows[index].embedding;
        if let Some((id, _)) = nearest.filter(|(_, score)| *score >= self.thresholds.join) {
            self.candidate.clear();
            self.candidate_mean = Cluster::default();
            self.clusters[id].add(vector);
            self.windows[index].cluster = Some(id);
        } else {
            if !self.candidate.is_empty()
                && cosine_similarity(vector, &self.candidate_mean.sum) < self.thresholds.join
            {
                self.candidate.clear();
                self.candidate_mean = Cluster::default();
            }
            self.candidate.push(index);
            self.candidate_mean.add(vector);
            if self.candidate.len() >= self.thresholds.min_new_windows {
                let group = std::mem::take(&mut self.candidate_mean);
                let id = if self.alive_count() < self.cap {
                    self.clusters.push(group);
                    self.clusters.len() - 1
                } else {
                    // Keep the cap without moving a trusted centroid toward outliers.
                    self.closest(&group.sum).expect("positive cap is full").0
                };
                for wi in self.candidate.drain(..) {
                    self.windows[wi].cluster = Some(id);
                }
            }
        }
        if self.windows.len() % 10 == 0 {
            self.merge_pass();
        }
        index
    }

    /// Start with centroid cosines, then update linkage by the sizes of
    /// the two groups. Earlier IDs survive regular merges.
    pub fn merge_pass(&mut self) {
        let mut alive: Vec<_> = (0..self.clusters.len())
            .filter(|&id| self.clusters[id].merged_into.is_none()).collect();
        let mut scores = BTreeMap::new();
        for (i, &a) in alive.iter().enumerate() {
            for &b in &alive[i + 1..] {
                scores.insert((a, b), cosine_similarity(&self.clusters[a].sum, &self.clusters[b].sum));
            }
        }
        let pair = |a: usize, b: usize| (a.min(b), a.max(b));
        while let Some((a, b, score)) = scores.iter()
            .filter_map(|(&(a, b), &score)| {
                let ghost = self.clusters[a].count.min(self.clusters[b].count) < 3;
                (score >= self.thresholds.merge || (ghost && score >= 0.5))
                    .then_some((a, b, score))
            })
            .max_by(|a, b| a.2.total_cmp(&b.2))
        {
            let fold_ghost = score < self.thresholds.merge
                && self.clusters[a].count < 3 && self.clusters[b].count >= 3;
            let (keep, drop) = if fold_ghost {
                (b, a)
            } else {
                (a, b)
            };
            let n = self.clusters[keep].count as f32;
            let removed_count = self.clusters[drop].count;
            let m = removed_count as f32;
            for &other in &alive {
                if other != keep && other != drop {
                    let score = (scores[&pair(keep, other)] * n + scores[&pair(drop, other)] * m) / (n + m);
                    scores.insert(pair(keep, other), score);
                }
            }
            scores.retain(|&(i, j), _| i != drop && j != drop);
            alive.retain(|&id| id != drop);
            let removed = std::mem::take(&mut self.clusters[drop].sum);
            for (sum, x) in self.clusters[keep].sum.iter_mut().zip(removed) {
                *sum += x;
            }
            self.clusters[keep].count += removed_count;
            self.clusters[drop].merged_into = Some(keep);
            self.key_rewrites.push((format!("s{drop}"), format!("s{keep}"), keep + 1));
            self.merges += 1;
        }
    }

    /// The outer edges belong to the ASR line. Between adjacent centres the
    /// midpoint is the estimated change of speaker, clamped to those edges.
    pub fn pieces(&self, indices: &[usize], start_ms: u64, end_ms: u64) -> Vec<LinePiece> {
        if end_ms <= start_ms {
            return Vec::new();
        }
        let first_window = indices.partition_point(|&wi| {
            self.windows[wi].centre() < start_ms.saturating_sub(LINE_PRE_MARGIN_MS)
        });
        let after_last = indices.partition_point(|&wi| {
            self.windows[wi].centre() <= end_ms.saturating_add(LINE_POST_MARGIN_MS)
        });
        let indices = &indices[first_window..after_last];
        let assigned = |wi: usize| self.windows[wi].cluster.map(|id| self.survivor(id));
        let Some(first) = indices.iter().find_map(|&wi| assigned(wi)) else {
            return Vec::new();
        };
        let mut ids: Vec<_> = indices.iter().map(|&wi| assigned(wi).unwrap_or(first)).collect();
        let edge = |pos: usize| {
            if pos == 0 { return start_ms; }
            if pos == indices.len() { return end_ms; }
            let left = self.windows[indices[pos - 1]].centre();
            let right = self.windows[indices[pos]].centre();
            (left + (right - left) / 2).clamp(start_ms, end_ms)
        };
        loop {
            let mut runs = Vec::new();
            let mut begin = 0;
            for end in 1..=ids.len() {
                if end == ids.len() || ids[end] != ids[begin] {
                    runs.push((begin, end));
                    begin = end;
                }
            }
            let duration = |&(s, e): &(usize, usize)| edge(e) - edge(s);
            let shortest = runs.iter().enumerate().min_by_key(|(_, run)| duration(run)).unwrap().0;
            if runs.len() == 1 || (runs.len() <= 4 && duration(&runs[shortest]) >= self.thresholds.min_piece_ms) {
                return runs.into_iter().map(|(s, e)| {
                    let id = ids[s];
                    let sum: f32 = indices[s..e].iter().map(|&wi| {
                        cosine_similarity(&self.windows[wi].embedding, &self.clusters[id].sum)
                    }).sum();
                    LinePiece {
                        start_ms: edge(s), end_ms: edge(e), cluster_key: format!("s{id}"),
                        display_index: id + 1, confidence: sum / (e - s) as f32,
                    }
                }).collect();
            }
            let (s, e) = runs[shortest];
            let neighbour = match (s.checked_sub(1), ids.get(e).copied()) {
                (Some(left), Some(right)) => {
                    let similarity = |id: usize| cosine_similarity(&self.clusters[ids[s]].sum, &self.clusters[id].sum);
                    if similarity(right) > similarity(ids[left]) { right } else { ids[left] }
                }
                (Some(left), None) => ids[left],
                (None, Some(right)) => right,
                (None, None) => unreachable!("only multiple runs are absorbed"),
            };
            ids[s..e].fill(neighbour);
        }
    }

    pub fn summary(&self) -> String {
        let mut counts = vec![0; self.clusters.len()];
        let mut turns = Vec::new();
        let mut last: Option<(usize, u64, u64, u64)> = None;
        let mut chronological: Vec<_> = self.windows.iter().collect();
        chronological.sort_by_key(|w| w.centre());
        for w in chronological {
            let Some(id) = w.cluster.map(|id| self.survivor(id)) else { continue };
            counts[id] += 1usize;
            match last {
                Some((prev, start, end, _)) if prev == id && w.start_ms <= end => {
                    last = Some((id, start, end.max(w.end_ms), w.centre()));
                }
                Some((_, start, end, centre)) if w.start_ms <= end => {
                    let cut = (centre + (w.centre() - centre) / 2).clamp(w.start_ms.max(start), end);
                    turns.push(cut - start);
                    last = Some((id, cut, w.end_ms, w.centre()));
                }
                _ => {
                    if let Some((_, start, end, _)) = last { turns.push(end - start); }
                    last = Some((id, w.start_ms, w.end_ms, w.centre()));
                }
            }
        }
        if let Some((_, start, end, _)) = last { turns.push(end - start); }
        turns.sort_unstable();
        let median = if turns.is_empty() { 0 } else {
            let mid = turns.len() / 2;
            (turns[(turns.len() - 1) / 2] + turns[mid]) / 2
        };
        let total: usize = counts.iter().sum();
        let shares: Vec<_> = counts.iter().enumerate().filter(|(_, n)| **n > 0)
            .map(|(id, &n)| format!("s{id} {:.0}%", 100.0 * n as f64 / total as f64)).collect();
        format!("clusters={} [{}] windows={} merges={} median_turn_ms={median}",
            self.alive_count(), shares.join(", "), self.windows.len(), self.merges)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(clusterer: &mut WindowClusterer, vector: &[f32], n: usize) -> Vec<usize> {
        (0..n).map(|_| {
            let start = clusterer.windows.len() as u64 * 1000;
            clusterer.assign((start, start + 2000), vector.to_vec())
        }).collect()
    }

    #[test]
    fn oversplit_keys_resolve_after_periodic_and_final_merges() {
        // Force two online births at cosine 0.75, above the merge threshold.
        let thresholds = WindowThresholds { join: 0.85, ..WindowThresholds::default() };
        let a = [1.0, 0.0, 0.0];
        let b = [0.75, (1.0_f32 - 0.75 * 0.75).sqrt(), 0.0];
        for periodic in [false, true] {
            let mut c = WindowClusterer::new(8, thresholds);
            feed(&mut c, &a, 3);
            let second = feed(&mut c, &b, 3);
            assert_eq!(c.resolve_key("s1").as_deref(), Some("s1"));
            if periodic {
                feed(&mut c, &b, 4);
            } else {
                c.merge_pass();
            }
            assert_eq!(c.merges, 1);
            assert_eq!(c.resolve_key("s1").as_deref(), Some("s0"));
            assert_eq!(c.display_index("s1"), Some(1));
            assert_eq!(c.pieces(&second, 3000, 7000)[0].cluster_key, "s0");
            feed(&mut c, &[0.0, 0.0, 1.0], 3);
            assert_eq!(c.display_index("s2"), Some(3));
        }
    }

    #[test]
    fn inconsistent_noise_cannot_bootstrap_or_move_a_trusted_centroid() {
        let mut c = WindowClusterer::new(8, WindowThresholds::default());
        let a = [1.0, 0.0, 0.0];
        let b = [0.0, 1.0, 0.0];
        let noise = [0.0, 0.0, 1.0];
        feed(&mut c, &noise, 2);
        feed(&mut c, &b, 2);
        assert!(c.clusters.is_empty());
        feed(&mut c, &a, 3);
        let uncertain = feed(&mut c, &noise, 2);
        feed(&mut c, &a, 1);
        assert_eq!(c.clusters.len(), 1);
        assert_eq!(c.clusters[0].count, 4);
        let piece = &c.pieces(&uncertain, 7000, 10_000)[0];
        assert_eq!(piece.cluster_key, "s0");
        assert_eq!(piece.confidence, 0.0);
    }

    #[test]
    fn ghost_folds_at_lower_threshold_and_cap_bounds_confirmed_births() {
        let thresholds = WindowThresholds { min_new_windows: 1, ..WindowThresholds::default() };
        let mut c = WindowClusterer::new(2, thresholds);
        feed(&mut c, &[1.0, 0.0, 0.0], 3);
        feed(&mut c, &[0.6, 0.8, 0.0], 1);
        c.merge_pass();
        assert_eq!(c.resolve_key("s1").as_deref(), Some("s0"));
        feed(&mut c, &[0.0, 0.0, 1.0], 3);
        feed(&mut c, &[0.0, -1.0, 0.0], 3);
        assert_eq!(c.clusters.len() - c.merges, 2);
    }

    #[test]
    fn centroid_exposes_a_unit_voiceprint_close_to_its_windows() {
        let mut c = WindowClusterer::new(8, WindowThresholds::default());
        let a = [0.6, 0.8, 0.0];
        feed(&mut c, &a, 3);
        let centroid = c.centroid("s0").expect("a born cluster has a centroid");
        assert!(cosine_similarity(&centroid, &a) >= c.thresholds.join);
        let norm = centroid.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-6, "centroid must be unit length");
        assert!(c.centroid("s9").is_none(), "unknown keys have no centroid");
    }

    #[test]
    fn surviving_clusters_persist_one_unit_voiceprint_each_and_drop_merged_keys() {
        use crate::listen::storage::StorageManager;
        use crate::listen::voice::profiles;

        // Two online births at cosine 0.75 (above the merge threshold).
        let thresholds = WindowThresholds { join: 0.85, ..WindowThresholds::default() };
        let a = [1.0, 0.0, 0.0];
        let b = [0.75, (1.0_f32 - 0.75 * 0.75).sqrt(), 0.0];
        let mut c = WindowClusterer::new(8, thresholds);
        feed(&mut c, &a, 3);
        feed(&mut c, &b, 3);
        c.merge_pass();
        assert_eq!(c.merges, 1);

        let centroids = c.centroids();
        assert_eq!(centroids.len(), 1, "the merged-away key is gone");
        assert_eq!(centroids[0].0, "s0");

        // Round-trip through the real schema: one unit row per surviving cluster.
        let dir = tempfile::tempdir().unwrap();
        let storage = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let meeting = storage.create_active_meeting("meeting", "centroids", 0).unwrap();
        profiles::save_meeting_centroids(&storage.conn(), meeting, &centroids).unwrap();
        let stored = profiles::meeting_centroids(&storage.conn(), meeting).unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].0, "s0");
        let norm = stored[0].1.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-6, "stored voiceprints are unit length");
    }

    #[test]
    fn run_absorption_caps_pieces_and_keeps_confidence_of_absorbed_windows() {
        let thresholds = WindowThresholds { min_new_windows: 1, ..WindowThresholds::default() };
        let mut c = WindowClusterer::new(8, thresholds);
        let mut indices = Vec::new();
        for (speaker, n) in [(0, 3), (1, 1), (0, 3), (1, 3), (0, 3), (1, 3), (0, 3)] {
            let mut vector = [0.0; 2];
            vector[speaker] = 1.0;
            indices.extend(feed(&mut c, &vector, n));
        }
        let pieces = c.pieces(&indices, 0, 20_000);
        assert!(pieces.len() <= 4);
        assert!(pieces.iter().all(|p| p.end_ms - p.start_ms >= 1500));
        assert!(pieces.iter().any(|p| p.confidence < 1.0));
        assert_eq!(pieces[0].start_ms, 0);
        assert_eq!(pieces.last().unwrap().end_ms, 20_000);
        assert!(pieces.windows(2).all(|w| w[0].end_ms == w[1].start_ms));
    }
}
