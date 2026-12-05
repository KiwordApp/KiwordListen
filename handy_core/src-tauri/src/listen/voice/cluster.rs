// Online speaker clustering for one audio side (near or far), design D5.
//
// Greedy online assignment: a line embedding joins the closest alive cluster
// when the cosine reaches T_assign, otherwise a new cluster is created —
// unless the soft cap is reached, in which case the closest cluster absorbs
// it (spec: "4 people split into a dozen" protection). Every
// RECLUSTER_EVERY lines and once at stop, all line embeddings are
// re-clustered offline with average-linkage agglomeration at T_merge and the
// per-line keys are rewritten; clusters left with no lines are marked merged
// into the cluster that absorbed them. Ghost clusters (spec: fewer than 2
// lines and under 3 s of speech) fold into a similar neighbour at T_fold or
// fall back to UIA. Cluster keys (`s0`, `s1`, ...) and "Speaker N" display
// indices are assigned on first appearance and never reused or reordered
// within a meeting; merges leave holes behind.
//
// The thresholds are initial values from the design parameter table and must
// be re-fitted on the in-house validation set before `on` becomes the
// default.

use super::embedding::cosine_similarity;

/// Greedy-assignment and agglomeration thresholds (design parameter table).
/// The defaults are the initial values; task 5.5 re-fits them on the in-house
/// validation set, and the replay harness sweeps them by overriding this.
#[derive(Clone, Copy)]
pub struct ClusterThresholds {
    /// Join the closest alive cluster when its cosine reaches this.
    pub assign: f32,
    /// Average-linkage agglomeration keeps merging while the pair's mean
    /// cosine stays at or above this.
    pub merge: f32,
    /// Ghost protection folds a cluster into a neighbour at this cosine.
    pub fold: f32,
}

impl Default for ClusterThresholds {
    fn default() -> Self {
        Self {
            assign: 0.55,
            merge: 0.50,
            fold: 0.40,
        }
    }
}

const RECLUSTER_EVERY: usize = 20;
const GHOST_MAX_LINES: usize = 1;
const GHOST_MAX_SPEECH_MS: u64 = 3000;

pub struct OnlineClusterer {
    // Far side: max(2, UIA roster far-end count) + 2; near side: 4. The
    // caller computes this per meeting; it must be >= 1.
    soft_cap: usize,
    thresholds: ClusterThresholds,
    clusters: Vec<Cluster>,
    lines: Vec<Line>,
    next_id: usize,
    since_recluster: usize,
}

struct Line {
    embedding: Vec<f32>,
    speech_ms: u64,
    // Index into `clusters`; None once the line fell back to UIA.
    cluster: Option<usize>,
}

struct Cluster {
    // Stable within the meeting; key = `s{id}`, display index = id + 1.
    id: usize,
    centroid: Vec<f32>,
    line_indices: Vec<usize>,
    alive: bool,
    // Set when the cluster dies: index of the surviving cluster that absorbed
    // its lines, or None when its lines fell back to UIA.
    merged_into: Option<usize>,
}

impl OnlineClusterer {
    pub fn new(soft_cap: usize, thresholds: ClusterThresholds) -> Self {
        Self {
            soft_cap: soft_cap.max(1),
            thresholds,
            clusters: Vec::new(),
            lines: Vec::new(),
            next_id: 0,
            since_recluster: 0,
        }
    }

    // Assign one committed line. Returns the line's cluster key, or None when
    // a later recluster drops it to UIA fallback (the key written to storage
    // must then be cleared via `line_key`).
    pub fn assign(&mut self, embedding: &[f32], speech_ms: u64) -> Option<String> {
        let li = self.lines.len();
        self.lines.push(Line {
            embedding: embedding.to_vec(),
            speech_ms,
            cluster: None,
        });
        let mut best: Option<(usize, f32)> = None;
        for (ci, c) in self.clusters.iter().enumerate().filter(|(_, c)| c.alive) {
            let s = cosine_similarity(embedding, &c.centroid);
            if best.map_or(true, |(_, bs)| s > bs) {
                best = Some((ci, s));
            }
        }
        let at_cap = self.alive_count() >= self.soft_cap;
        let target = match best {
            Some((ci, s)) if s >= self.thresholds.assign => ci,
            Some((ci, _)) if at_cap => ci,
            _ => self.new_cluster(embedding),
        };
        self.clusters[target].line_indices.push(li);
        self.lines[li].cluster = Some(target);
        self.recompute_centroid(target);

        self.since_recluster += 1;
        if self.since_recluster >= RECLUSTER_EVERY {
            self.since_recluster = 0;
            self.recluster();
        }
        self.line_key(li)
    }

    // Recluster once more (spec: also at meeting stop).
    pub fn finish(&mut self) {
        self.recluster();
    }

    // Current key of a line; None after a fallback to UIA. Keys can change
    // when a recluster rewrites earlier lines.
    pub fn line_key(&self, li: usize) -> Option<String> {
        self.lines[li].cluster.map(|ci| self.cluster_key(ci))
    }

    // Follow merge links from any key to the surviving alive cluster.
    fn resolve_index(&self, key: &str) -> Option<usize> {
        let id: usize = key.strip_prefix('s')?.parse().ok()?;
        let mut ci = self.clusters.iter().position(|c| c.id == id)?;
        while let Some(next) = self.clusters[ci].merged_into {
            ci = next;
        }
        self.clusters[ci].alive.then_some(ci)
    }

    // Follow merge links from any key to the surviving cluster's key; None
    // when the cluster's lines fell back to UIA (no surviving target).
    pub fn resolve_key(&self, key: &str) -> Option<String> {
        self.resolve_index(key).map(|ci| self.cluster_key(ci))
    }

    // "Speaker N" display index (1-based, assigned on first appearance,
    // never reused within the meeting).
    pub fn display_index(&self, key: &str) -> Option<usize> {
        self.resolve_index(key).map(|ci| self.clusters[ci].id + 1)
    }

    // Normalized centroid of the cluster a key resolves to; None when the
    // key has no surviving cluster.
    pub fn centroid(&self, key: &str) -> Option<Vec<f32>> {
        self.resolve_index(key)
            .map(|ci| self.clusters[ci].centroid.clone())
    }

    // Closest alive cluster to `embedding` and their cosine similarity,
    // without touching the clusters (used by live probing). None when no
    // cluster is alive yet.
    pub fn nearest(&self, embedding: &[f32]) -> Option<(String, f32)> {
        self.clusters
            .iter()
            .enumerate()
            .filter(|(_, c)| c.alive)
            .map(|(ci, c)| (self.cluster_key(ci), cosine_similarity(embedding, &c.centroid)))
            .max_by(|a, b| a.1.total_cmp(&b.1))
    }

    fn new_cluster(&mut self, embedding: &[f32]) -> usize {
        let id = self.next_id;
        self.next_id += 1;
        self.clusters.push(Cluster {
            id,
            centroid: normalize(embedding),
            line_indices: Vec::new(),
            alive: true,
            merged_into: None,
        });
        self.clusters.len() - 1
    }

    fn alive_count(&self) -> usize {
        self.clusters.iter().filter(|c| c.alive).count()
    }

    fn cluster_key(&self, ci: usize) -> String {
        format!("s{}", self.clusters[ci].id)
    }

    fn cluster_speech_ms(&self, ci: usize) -> u64 {
        self.clusters[ci]
            .line_indices
            .iter()
            .map(|&li| self.lines[li].speech_ms)
            .sum()
    }

    fn is_ghost(&self, ci: usize) -> bool {
        self.clusters[ci].line_indices.len() <= GHOST_MAX_LINES
            && self.cluster_speech_ms(ci) < GHOST_MAX_SPEECH_MS
    }

    // Centroid = normalized mean of the member line embeddings.
    fn recompute_centroid(&mut self, ci: usize) {
        let indices = std::mem::take(&mut self.clusters[ci].line_indices);
        let dim = self.lines[indices[0]].embedding.len();
        let mut mean = vec![0.0_f32; dim];
        for &li in &indices {
            for (m, x) in mean.iter_mut().zip(&self.lines[li].embedding) {
                *m += x;
            }
        }
        let n = indices.len() as f32;
        for m in &mut mean {
            *m /= n;
        }
        self.clusters[ci].line_indices = indices;
        self.clusters[ci].centroid = normalize(&mean);
    }

    fn recluster(&mut self) {
        let clustered: Vec<usize> = (0..self.lines.len())
            .filter(|&i| self.lines[i].cluster.is_some())
            .collect();
        if clustered.is_empty() {
            return;
        }
        let embeddings: Vec<Vec<f32>> = clustered
            .iter()
            .map(|&i| self.lines[i].embedding.clone())
            .collect();
        let groups = average_linkage_groups(&embeddings, self.thresholds.merge);

        // Each group inherits the earliest-created cluster id among its
        // lines, so surviving keys keep their identity and display index.
        let mut group_cluster = Vec::with_capacity(groups.len());
        for group in &groups {
            let &ci = group
                .iter()
                .map(|&pos| self.lines[clustered[pos]].cluster.as_ref().unwrap())
                .min_by_key(|&&ci| self.clusters[ci].id)
                .unwrap();
            group_cluster.push(ci);
        }

        let before: Vec<(usize, Vec<usize>)> = self
            .clusters
            .iter()
            .enumerate()
            .filter(|(_, c)| c.alive)
            .map(|(ci, c)| (ci, c.line_indices.clone()))
            .collect();
        for c in &mut self.clusters {
            c.line_indices.clear();
        }
        for (gi, group) in groups.iter().enumerate() {
            let ci = group_cluster[gi];
            for &pos in group {
                let li = clustered[pos];
                self.lines[li].cluster = Some(ci);
                self.clusters[ci].line_indices.push(li);
            }
        }
        // Clusters left without lines were merged away; point them at the
        // cluster that absorbed their former members.
        for (ci, former) in &before {
            if self.clusters[*ci].alive && self.clusters[*ci].line_indices.is_empty() {
                self.clusters[*ci].alive = false;
                self.clusters[*ci].merged_into = self.lines[former[0]].cluster;
            }
        }
        for ci in 0..self.clusters.len() {
            if self.clusters[ci].alive {
                self.recompute_centroid(ci);
            }
        }

        // Ghost protection: fold into a similar non-ghost neighbour or drop
        // the lines back to UIA.
        let mut ghosts = Vec::new();
        for ci in 0..self.clusters.len() {
            if self.clusters[ci].alive && self.is_ghost(ci) {
                ghosts.push(ci);
            }
        }
        for gi in ghosts {
            let centroid = self.clusters[gi].centroid.clone();
            let mut target: Option<(usize, f32)> = None;
            for (ci, c) in self.clusters.iter().enumerate() {
                if !c.alive || ci == gi || self.is_ghost(ci) {
                    continue;
                }
                let s = cosine_similarity(&centroid, &c.centroid);
                if target.map_or(true, |(_, ts)| s > ts) {
                    target = Some((ci, s));
                }
            }
            match target {
                Some((ci, s)) if s >= self.thresholds.fold => {
                    for &li in &self.clusters[gi].line_indices.clone() {
                        self.lines[li].cluster = Some(ci);
                        self.clusters[ci].line_indices.push(li);
                    }
                    self.clusters[gi].alive = false;
                    self.clusters[gi].merged_into = Some(ci);
                    self.recompute_centroid(ci);
                }
                _ => {
                    for &li in &self.clusters[gi].line_indices.clone() {
                        self.lines[li].cluster = None;
                    }
                    self.clusters[gi].alive = false;
                    self.clusters[gi].merged_into = None;
                }
            }
        }
    }
}

// Average-linkage agglomerative clustering: repeatedly merge the pair of
// groups with the highest mean pairwise cosine while it stays >= threshold.
// Groups are returned as lists of positions into `embeddings`. Lance-Williams
// update keeps the running mean per group pair.
fn average_linkage_groups(embeddings: &[Vec<f32>], threshold: f32) -> Vec<Vec<usize>> {
    let n = embeddings.len();
    let mut sim: Vec<Vec<f32>> = (0..n)
        .map(|i| {
            (0..n)
                .map(|j| cosine_similarity(&embeddings[i], &embeddings[j]))
                .collect()
        })
        .collect();
    let mut members: Vec<Vec<usize>> = (0..n).map(|i| vec![i]).collect();
    let mut alive: Vec<bool> = vec![true; n];
    loop {
        let mut best: Option<(usize, usize, f32)> = None;
        for i in 0..n {
            if !alive[i] {
                continue;
            }
            for j in (i + 1)..n {
                if !alive[j] {
                    continue;
                }
                if best.map_or(true, |(_, _, bs)| sim[i][j] > bs) {
                    best = Some((i, j, sim[i][j]));
                }
            }
        }
        let (a, b, _) = match best {
            Some(pair) if pair.2 >= threshold => pair,
            _ => break,
        };
        let (na, nb) = (members[a].len() as f32, members[b].len() as f32);
        for c in 0..n {
            if c != a && c != b && alive[c] {
                sim[a][c] = (na * sim[a][c] + nb * sim[b][c]) / (na + nb);
                sim[c][a] = sim[a][c];
            }
        }
        let mut absorbed = std::mem::take(&mut members[b]);
        members[a].append(&mut absorbed);
        alive[b] = false;
    }
    (0..n)
        .filter(|&i| alive[i])
        .map(|i| std::mem::take(&mut members[i]))
        .collect()
}

fn normalize(v: &[f32]) -> Vec<f32> {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm == 0.0 {
        return v.to_vec();
    }
    v.iter().map(|x| x / norm).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Flat unit vectors: `first()` is the reference voice, `at_cosine(c)`
    // has cosine c with it, `perpendicular()` has cosine 0 with both.
    fn first() -> Vec<f32> {
        normalize(&[1.0, 0.0, 0.0, 0.0])
    }
    fn at_cosine(c: f32) -> Vec<f32> {
        normalize(&[c, (1.0 - c * c).sqrt(), 0.0, 0.0])
    }
    fn perpendicular() -> Vec<f32> {
        normalize(&[0.0, 1.0, 0.0, 0.0])
    }
    const SPEECH_MS: u64 = 4000;

    #[test]
    fn greedy_assignment_joins_close_cluster_or_creates_new() {
        let mut c = OnlineClusterer::new(4, ClusterThresholds::default());
        assert_eq!(c.assign(&first(), SPEECH_MS).as_deref(), Some("s0"));
        assert_eq!(c.assign(&at_cosine(0.9), SPEECH_MS).as_deref(), Some("s0"));
        assert_eq!(c.assign(&perpendicular(), SPEECH_MS).as_deref(), Some("s1"));
        assert_eq!(c.display_index("s0"), Some(1));
        assert_eq!(c.display_index("s1"), Some(2));
    }

    #[test]
    fn finish_merges_borderline_clusters_and_keeps_survivor_key() {
        let mut c = OnlineClusterer::new(4, ClusterThresholds::default());
        assert_eq!(c.assign(&first(), SPEECH_MS).as_deref(), Some("s0"));
        assert_eq!(c.assign(&at_cosine(0.52), SPEECH_MS).as_deref(), Some("s1"));
        c.finish();
        // Average linkage 0.52 >= T_MERGE: both lines end up in the first
        // cluster, which keeps its key.
        assert_eq!(c.line_key(0).as_deref(), Some("s0"));
        assert_eq!(c.line_key(1).as_deref(), Some("s0"));
        assert_eq!(c.resolve_key("s1").as_deref(), Some("s0"));
        // The merged id is never reused; the next cluster gets the next id.
        assert_eq!(c.assign(&perpendicular(), SPEECH_MS).as_deref(), Some("s2"));
        assert_eq!(c.display_index("s2"), Some(3));
    }

    #[test]
    fn ghost_cluster_folds_into_similar_neighbour() {
        let mut c = OnlineClusterer::new(4, ClusterThresholds::default());
        c.assign(&first(), SPEECH_MS);
        // One line, 2 s of speech: a ghost. Cosine 0.45 < T_ASSIGN so it is a
        // separate cluster, but >= T_FOLD so the recluster folds it into s0.
        assert_eq!(c.assign(&at_cosine(0.45), 2000).as_deref(), Some("s1"));
        c.finish();
        assert_eq!(c.line_key(1).as_deref(), Some("s0"));
        assert_eq!(c.resolve_key("s1").as_deref(), Some("s0"));
    }

    #[test]
    fn ghost_cluster_without_neighbour_falls_back_to_uia() {
        let mut c = OnlineClusterer::new(4, ClusterThresholds::default());
        c.assign(&first(), SPEECH_MS);
        assert_eq!(c.assign(&perpendicular(), 2000).as_deref(), Some("s1"));
        c.finish();
        // Cosine 0 with the only other cluster: below T_FOLD, the line loses
        // its audio label and falls back to UIA.
        assert_eq!(c.line_key(0).as_deref(), Some("s0"));
        assert_eq!(c.line_key(1), None);
        assert_eq!(c.resolve_key("s1"), None);
    }

    #[test]
    fn soft_cap_forces_join_instead_of_new_cluster() {
        let mut c = OnlineClusterer::new(1, ClusterThresholds::default());
        assert_eq!(c.assign(&first(), SPEECH_MS).as_deref(), Some("s0"));
        // Cosine 0 with s0 would normally create a new cluster; the cap of 1
        // forces the join instead.
        assert_eq!(c.assign(&perpendicular(), SPEECH_MS).as_deref(), Some("s0"));
    }

    #[test]
    fn periodic_recluster_rewrites_earlier_lines() {
        let mut c = OnlineClusterer::new(4, ClusterThresholds::default());
        c.assign(&first(), SPEECH_MS);
        c.assign(&at_cosine(0.52), SPEECH_MS);
        for _ in 2..19 {
            c.assign(&at_cosine(0.9), SPEECH_MS);
        }
        // No recluster has run before the 20th line, so line 1 still points
        // at its original cluster.
        assert_eq!(c.line_key(1).as_deref(), Some("s1"));
        c.assign(&at_cosine(0.9), SPEECH_MS);
        // RECLUSTER_EVERY reached: the borderline cluster folded into s0 and
        // the earlier line was rewritten.
        assert_eq!(c.line_key(1).as_deref(), Some("s0"));
    }
}
