//! IMPLICIT TASTE LANES: what he usually listens to, derived from data he already
//! produces, never from a hand-written artist list.
//!
//! The inputs are SEEDS: his Navidrome favorites (getStarred) and the songs the
//! server says he plays (play counts, which is where hypodj's own scrobbles land),
//! each weighted by how strongly it speaks for him. Seeds that the offline analysis
//! embedded are clustered in that embedding space (weighted spherical k-means) into
//! a few LANES; each lane is then NAMED by its own members (the artists carrying the
//! most weight, the commonest genre), so the label is a reading of the data and not
//! an opinion. Seeds with no embedding join the lane their artist already sits in,
//! or, when no lane knows the artist, a metadata lane grouped by genre - so a
//! library with no analysis at all still has lanes, just coarser ones.
//!
//! A lane is used as a BIAS, never a filter: [`TasteLanes::affinity`] scores a
//! candidate by how close it sits to the nearest lane centre (or whether its artist
//! is in a lane), and the caller blends that into its own order at a bounded weight.
//!
//! Rebuilds are INCREMENTAL: [`build`] warm-starts from the previous lanes'
//! centres, so a new favorite nudges a lane instead of reshuffling every lane id,
//! and [`TasteLanes::key`] lets the caller skip a rebuild when nothing changed. The
//! lanes serialise whole (members included), so they keep working offline from the
//! last file written.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::model::Song;

/// Most lanes ever built. Few on purpose: a lane is something he would recognise
/// as "one of my usual things", and six already covers a broad listener.
pub const MAX_LANES: usize = 6;
/// Most metadata (unembedded, genre-grouped) lanes added beside the embedded ones.
const MAX_META_LANES: usize = 3;
/// k-means iterations; the warm start means a rebuild usually settles in two.
const ITERATIONS: usize = 20;
/// Top artists kept per lane (for the label and the artist bonus).
const LANE_ARTISTS: usize = 5;

/// One song that speaks for his taste, with how loudly.
#[derive(Clone, Debug)]
pub struct Seed {
    pub song: Song,
    pub weight: f32,
}

/// Seed weight: a favorite counts 3, and plays add `ln(1 + plays)` on top, so a
/// starred song he also plays a lot outweighs one he starred once and forgot,
/// without fifty plays drowning every favorite.
pub fn seed_weight(starred: bool, plays: Option<u32>) -> f32 {
    let star = if starred { 3.0 } else { 0.0 };
    star + (1.0 + plays.unwrap_or(0) as f32).ln()
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Lane {
    /// Unit centre in embedding space; `None` for a metadata lane.
    pub centroid: Option<Vec<f32>>,
    /// The artists carrying the most seed weight, heaviest first.
    pub artists: Vec<String>,
    /// The commonest genre among members, by weight.
    pub genre: Option<String>,
    /// Favorites among the members.
    pub favorites: usize,
    /// Total server play count over the members.
    pub plays: u32,
    /// Summed seed weight (the lane's share of his taste).
    pub weight: f32,
    /// The member songs, kept whole so the lane works offline.
    pub members: Vec<Song>,
}

impl Lane {
    /// The human name: its own heaviest artists and genre, read off the members.
    pub fn name(&self) -> String {
        let artists = self.artists.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
        match (&self.genre, artists.is_empty()) {
            (Some(g), false) => format!("{g}: {artists}"),
            (Some(g), true) => g.clone(),
            (None, false) => artists,
            (None, true) => "unnamed".to_string(),
        }
    }
}

/// How a candidate tied to a lane.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tie {
    /// It sounds like the lane: cosine to the lane centre.
    Sound(f32),
    /// Its artist is one of the lane's artists (no embedding to compare).
    Artist,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct TasteLanes {
    pub lanes: Vec<Lane>,
    /// Seeds considered and how many carried an embedding.
    pub seeds: usize,
    pub embedded: usize,
    /// Change key over the inputs ([`input_key`]); equal key, same lanes.
    pub key: u64,
    /// Epoch seconds of the build.
    pub built_at: u64,
}

/// A stable key over what the lanes are built from: seed ids, weights, and which
/// of them carry a vector. Order-independent.
pub fn input_key(seeds: &[Seed], has_vec: impl Fn(&str) -> bool) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut rows: Vec<(String, u32, bool)> = seeds
        .iter()
        .map(|s| (s.song.id.0.clone(), (s.weight * 100.0) as u32, has_vec(&s.song.id.0)))
        .collect();
    rows.sort();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    rows.hash(&mut h);
    h.finish()
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

fn unit(v: &[f32]) -> Option<Vec<f32>> {
    crate::similar::normalize(v).map(|a| a.to_vec())
}

/// How many embedded lanes `n` embedded seeds support: about `sqrt(n / 3)`, at
/// least one once there are three, never more than [`MAX_LANES`].
pub fn lane_count(n: usize) -> usize {
    if n < 3 {
        return 0;
    }
    ((n as f32 / 3.0).sqrt().round() as usize).clamp(1, MAX_LANES)
}

/// Build the lanes from `seeds`, reading each seed's unit embedding through
/// `vec_of`. `prev` warm-starts the centres (incremental rebuild). Deterministic:
/// the same inputs and `prev` give the same lanes.
pub fn build(
    seeds: &[Seed],
    vec_of: impl Fn(&str) -> Option<Arc<[f32]>>,
    prev: Option<&TasteLanes>,
    built_at: u64,
) -> TasteLanes {
    // De-duplicate by id, keeping the heaviest weight.
    let mut by_id: BTreeMap<String, Seed> = BTreeMap::new();
    for s in seeds {
        if s.weight <= 0.0 || !s.weight.is_finite() {
            continue;
        }
        let e = by_id.entry(s.song.id.0.clone()).or_insert_with(|| s.clone());
        if s.weight > e.weight {
            *e = s.clone();
        }
    }
    let seeds: Vec<Seed> = by_id.into_values().collect();
    let key = input_key(&seeds, |id| vec_of(id).is_some());
    let vecs: Vec<Option<Arc<[f32]>>> = seeds.iter().map(|s| vec_of(&s.song.id.0)).collect();
    let emb: Vec<usize> = (0..seeds.len()).filter(|&i| vecs[i].is_some()).collect();
    let dims = emb.first().map(|&i| vecs[i].as_ref().unwrap().len()).unwrap_or(0);
    let emb: Vec<usize> = emb.into_iter().filter(|&i| vecs[i].as_ref().unwrap().len() == dims).collect();
    let k = lane_count(emb.len());

    // Centres: warm start from prev when it has exactly k compatible centres,
    // otherwise farthest-point from the heaviest seed.
    let mut centres: Vec<Vec<f32>> = prev
        .map(|p| p.lanes.iter().filter_map(|l| l.centroid.clone()).filter(|c| c.len() == dims).collect())
        .unwrap_or_default();
    if centres.len() != k {
        centres.clear();
        if k > 0 {
            let first = *emb
                .iter()
                .max_by(|&&a, &&b| seeds[a].weight.total_cmp(&seeds[b].weight).then(b.cmp(&a)))
                .unwrap();
            centres.push(vecs[first].as_ref().unwrap().to_vec());
            while centres.len() < k {
                let far = emb
                    .iter()
                    .copied()
                    .max_by(|&a, &b| {
                        let da = centres.iter().map(|c| dot(c, vecs[a].as_ref().unwrap())).fold(f32::MIN, f32::max);
                        let db = centres.iter().map(|c| dot(c, vecs[b].as_ref().unwrap())).fold(f32::MIN, f32::max);
                        // Farthest = lowest best-cosine.
                        db.total_cmp(&da).then(b.cmp(&a))
                    })
                    .unwrap();
                centres.push(vecs[far].as_ref().unwrap().to_vec());
            }
        }
    }
    let mut assign: Vec<usize> = vec![0; seeds.len()];
    for _ in 0..ITERATIONS {
        let mut changed = false;
        for &i in &emb {
            let v = vecs[i].as_ref().unwrap();
            let best = (0..centres.len())
                .max_by(|&a, &b| dot(&centres[a], v).total_cmp(&dot(&centres[b], v)).then(b.cmp(&a)))
                .unwrap();
            if assign[i] != best {
                assign[i] = best;
                changed = true;
            }
        }
        let mut next = vec![vec![0f32; dims]; centres.len()];
        let mut mass = vec![0f32; centres.len()];
        for &i in &emb {
            let v = vecs[i].as_ref().unwrap();
            for (acc, x) in next[assign[i]].iter_mut().zip(v.iter()) {
                *acc += seeds[i].weight * x;
            }
            mass[assign[i]] += seeds[i].weight;
        }
        for (c, n) in centres.iter_mut().zip(next) {
            if let Some(u) = unit(&n) {
                *c = u;
            }
        }
        if !changed {
            break;
        }
    }
    let mut members: Vec<Vec<usize>> = vec![Vec::new(); centres.len()];
    for &i in &emb {
        members[assign[i]].push(i);
    }
    // Unembedded seeds: join the lane already holding their artist (heaviest such
    // lane), else wait for a metadata lane.
    let artist_of = |i: usize| seeds[i].song.artist.as_deref().map(|a| a.to_lowercase());
    let mut loose: Vec<usize> = Vec::new();
    for i in 0..seeds.len() {
        if emb.contains(&i) {
            continue;
        }
        let a = artist_of(i);
        let home = a.as_ref().and_then(|a| {
            (0..members.len())
                .filter(|&l| members[l].iter().any(|&m| artist_of(m).as_ref() == Some(a)))
                .max_by_key(|&l| members[l].len())
        });
        match home {
            Some(l) => members[l].push(i),
            None => loose.push(i),
        }
    }
    let mut lanes: Vec<Lane> = Vec::new();
    for (l, m) in members.into_iter().enumerate() {
        if m.is_empty() {
            continue;
        }
        lanes.push(lane_from(&seeds, &m, Some(centres[l].clone())));
    }
    // Metadata lanes: loose seeds grouped by genre (lowercased), heaviest first.
    let mut by_genre: HashMap<String, Vec<usize>> = HashMap::new();
    for i in loose {
        if let Some(g) = seeds[i].song.genre.as_deref().map(str::trim).filter(|g| !g.is_empty()) {
            by_genre.entry(g.to_lowercase()).or_default().push(i);
        }
    }
    let mut groups: Vec<(String, Vec<usize>)> = by_genre.into_iter().filter(|(_, v)| v.len() >= 2).collect();
    groups.sort_by(|a, b| {
        let wa: f32 = a.1.iter().map(|&i| seeds[i].weight).sum();
        let wb: f32 = b.1.iter().map(|&i| seeds[i].weight).sum();
        wb.total_cmp(&wa).then(a.0.cmp(&b.0))
    });
    for (_, m) in groups.into_iter().take(MAX_META_LANES) {
        lanes.push(lane_from(&seeds, &m, None));
    }
    lanes.sort_by(|a, b| b.weight.total_cmp(&a.weight).then(a.name().cmp(&b.name())));
    TasteLanes { lanes, seeds: seeds.len(), embedded: emb.len(), key, built_at }
}

fn lane_from(seeds: &[Seed], m: &[usize], centroid: Option<Vec<f32>>) -> Lane {
    let mut artists: HashMap<String, (String, f32)> = HashMap::new();
    let mut genres: HashMap<String, (String, f32)> = HashMap::new();
    for &i in m {
        let s = &seeds[i];
        if let Some(a) = s.song.artist.as_deref().filter(|a| !a.is_empty()) {
            artists.entry(a.to_lowercase()).or_insert_with(|| (a.to_string(), 0.0)).1 += s.weight;
        }
        if let Some(g) = s.song.genre.as_deref().map(str::trim).filter(|g| !g.is_empty()) {
            genres.entry(g.to_lowercase()).or_insert_with(|| (g.to_string(), 0.0)).1 += s.weight;
        }
    }
    let ranked = |m: HashMap<String, (String, f32)>| {
        let mut v: Vec<(String, f32)> = m.into_values().collect();
        v.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        v
    };
    let mut ms: Vec<&Seed> = m.iter().map(|&i| &seeds[i]).collect();
    ms.sort_by(|a, b| b.weight.total_cmp(&a.weight).then(a.song.id.0.cmp(&b.song.id.0)));
    Lane {
        centroid,
        artists: ranked(artists).into_iter().take(LANE_ARTISTS).map(|(a, _)| a).collect(),
        genre: ranked(genres).into_iter().next().map(|(g, _)| g),
        favorites: m.iter().filter(|&&i| seeds[i].song.starred).count(),
        plays: m.iter().map(|&i| seeds[i].song.play_count.unwrap_or(0)).sum(),
        weight: m.iter().map(|&i| seeds[i].weight).sum(),
        members: ms.into_iter().map(|s| s.song.clone()).collect(),
    }
}

impl TasteLanes {
    pub fn is_empty(&self) -> bool {
        self.lanes.is_empty()
    }

    /// The lane `song` sits closest to and how: by sound when it carries a vector
    /// (`vec`, unit) and some lane has a centre, else by artist. `None` = no tie.
    pub fn affinity(&self, song: &Song, vec: Option<&[f32]>) -> Option<(usize, Tie)> {
        if let Some(v) = vec {
            let best = self
                .lanes
                .iter()
                .enumerate()
                .filter_map(|(i, l)| l.centroid.as_ref().filter(|c| c.len() == v.len()).map(|c| (i, dot(c, v))))
                .max_by(|a, b| a.1.total_cmp(&b.1).then(b.0.cmp(&a.0)));
            if let Some((i, c)) = best {
                return Some((i, Tie::Sound(c)));
            }
        }
        let a = song.artist.as_deref()?.to_lowercase();
        self.lanes
            .iter()
            .position(|l| l.artists.iter().any(|x| x.to_lowercase() == a))
            .map(|i| (i, Tie::Artist))
    }

    /// One evidence line for a pick's tie, for `djc why`.
    pub fn describe(&self, lane: usize, tie: Tie) -> String {
        let Some(l) = self.lanes.get(lane) else { return "no lane".to_string() };
        let how = match tie {
            Tie::Sound(c) => format!("sounds like its centre (cosine {c:.2})"),
            Tie::Artist => "same artist as the lane".to_string(),
        };
        format!(
            "taste lane {} \"{}\" ({} favorites, {} plays): {how}",
            lane + 1,
            l.name(),
            l.favorites,
            l.plays
        )
    }

    /// The summary line: what the lanes were built from.
    pub fn summary(&self) -> String {
        format!(
            "taste lanes: {} built from {} favorites and played songs ({} embedded)",
            self.lanes.len(),
            self.seeds,
            self.embedded
        )
    }
}

/// Re-order `songs` by `(1 - i/n) + weight * score`, where `i` is the incoming
/// position and `score` the candidate's normalised lane closeness in `[0, 1]`
/// (min-max over the sound ties in this list; an artist tie scores 1). Stable on
/// ties; the identity when nothing ties to a lane. Returns the tie for each kept
/// position.
pub fn rerank(
    lanes: &TasteLanes,
    songs: Vec<Song>,
    vec_of: impl Fn(&str) -> Option<Arc<[f32]>>,
    weight: f32,
) -> (Vec<Song>, Vec<Option<(usize, Tie)>>) {
    let ties: Vec<Option<(usize, Tie)>> =
        songs.iter().map(|s| lanes.affinity(s, vec_of(&s.id.0).as_deref())).collect();
    if ties.iter().all(Option::is_none) || songs.len() <= 1 {
        return (songs, ties);
    }
    let sounds: Vec<f32> = ties.iter().filter_map(|t| match t {
        Some((_, Tie::Sound(c))) => Some(*c),
        _ => None,
    }).collect();
    let lo = sounds.iter().copied().fold(f32::MAX, f32::min);
    let hi = sounds.iter().copied().fold(f32::MIN, f32::max);
    let n = songs.len() as f32;
    let score = |t: &Option<(usize, Tie)>| match t {
        Some((_, Tie::Sound(c))) if hi > lo => (c - lo) / (hi - lo),
        Some((_, Tie::Sound(_))) => 1.0,
        Some((_, Tie::Artist)) => 1.0,
        None => 0.0,
    };
    let mut keyed: Vec<(usize, f32)> =
        (0..songs.len()).map(|i| (i, (1.0 - i as f32 / n) + weight * score(&ties[i]))).collect();
    keyed.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    let mut src: Vec<Option<(Song, Option<(usize, Tie)>)>> = songs.into_iter().zip(ties).map(Some).collect();
    keyed.into_iter().filter_map(|(i, _)| src[i].take()).unzip()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song(id: &str, artist: &str, genre: &str, starred: bool) -> Song {
        let mut s: Song = toml::from_str(&format!("id = \"{id}\"\ntitle = \"t{id}\"")).unwrap();
        s.artist = Some(artist.to_string());
        s.genre = Some(genre.to_string());
        s.starred = starred;
        s
    }

    fn vecs(pairs: &[(&str, [f32; 2])]) -> impl Fn(&str) -> Option<Arc<[f32]>> {
        let m: HashMap<String, Arc<[f32]>> =
            pairs.iter().map(|(i, v)| (i.to_string(), crate::similar::normalize(v).unwrap())).collect();
        move |id| m.get(id).cloned()
    }

    /// Two clear clusters of favorites become two lanes, each named by its own
    /// artists, with no artist list given anywhere.
    #[test]
    fn favorites_cluster_into_lanes_named_by_their_members() {
        let mut seeds = Vec::new();
        let mut pts = Vec::new();
        let ids = ["a1", "a2", "a3", "a4", "a5", "a6"];
        for (n, id) in ids.iter().enumerate() {
            seeds.push(Seed { song: song(id, "Tosca", "downtempo", true), weight: 3.0 });
            pts.push((*id, [1.0, 0.05 * n as f32]));
        }
        let bids = ["b1", "b2", "b3", "b4", "b5", "b6"];
        for (n, id) in bids.iter().enumerate() {
            seeds.push(Seed { song: song(id, "Derrick May", "techno", true), weight: 3.0 });
            pts.push((*id, [0.05 * n as f32, 1.0]));
        }
        let vf = vecs(&pts);
        let lanes = build(&seeds, &vf, None, 0);
        assert_eq!(lanes.lanes.len(), 2);
        let names: Vec<String> = lanes.lanes.iter().map(Lane::name).collect();
        assert!(names.contains(&"downtempo: Tosca".to_string()), "{names:?}");
        assert!(names.contains(&"techno: Derrick May".to_string()), "{names:?}");
        assert_eq!(lanes.embedded, 12);
        // A new song near the techno cluster ties to the techno lane by sound.
        let probe = song("x", "Unknown", "", false);
        let v = crate::similar::normalize(&[0.1, 1.0]).unwrap();
        let (l, tie) = lanes.affinity(&probe, Some(&v)).unwrap();
        assert_eq!(lanes.lanes[l].artists[0], "Derrick May");
        assert!(matches!(tie, Tie::Sound(c) if c > 0.95));
    }

    /// The same inputs warm-started from the previous lanes give the same lanes,
    /// and the key is order-independent.
    #[test]
    fn rebuild_is_incremental_and_stable() {
        let mut seeds = Vec::new();
        let mut pts = Vec::new();
        for n in 0..9 {
            let id = format!("s{n}");
            seeds.push(Seed { song: song(&id, if n < 5 { "A" } else { "B" }, "g", true), weight: 3.0 });
            pts.push((id, if n < 5 { [1.0, 0.1 * n as f32] } else { [0.1 * n as f32, 1.0] }));
        }
        let pts2: Vec<(&str, [f32; 2])> = pts.iter().map(|(i, v)| (i.as_str(), *v)).collect();
        let vf = vecs(&pts2);
        let a = build(&seeds, &vf, None, 0);
        let b = build(&seeds, &vf, Some(&a), 0);
        assert_eq!(a, b);
        let mut rev = seeds.clone();
        rev.reverse();
        assert_eq!(input_key(&seeds, |i| vf(i).is_some()), input_key(&rev, |i| vf(i).is_some()));
    }

    /// With no embeddings at all the lanes fall back to genre groups, and a
    /// candidate ties by artist.
    #[test]
    fn unanalysed_library_still_gets_metadata_lanes() {
        let seeds: Vec<Seed> = (0..4)
            .map(|n| Seed { song: song(&format!("m{n}"), "Perila", "ambient", true), weight: 3.0 })
            .collect();
        let lanes = build(&seeds, |_| None, None, 0);
        assert_eq!(lanes.lanes.len(), 1);
        assert!(lanes.lanes[0].centroid.is_none());
        assert_eq!(lanes.lanes[0].name(), "ambient: Perila");
        let probe = song("p", "perila", "", false);
        assert_eq!(lanes.affinity(&probe, None), Some((0, Tie::Artist)));
        assert!(lanes.affinity(&song("q", "Other", "", false), None).is_none());
    }

    /// The rerank lifts lane-tied candidates and is the identity with no ties.
    #[test]
    fn rerank_biases_toward_lanes_and_is_identity_without_ties() {
        let seeds: Vec<Seed> = (0..4)
            .map(|n| Seed { song: song(&format!("m{n}"), "Perila", "ambient", true), weight: 3.0 })
            .collect();
        let lanes = build(&seeds, |_| None, None, 0);
        let c = vec![song("1", "X", "", false), song("2", "Y", "", false), song("3", "Perila", "", false)];
        let (out, ties) = rerank(&lanes, c.clone(), |_| None, 1.0);
        assert_eq!(out[0].id.0, "3");
        assert_eq!(ties[0], Some((0, Tie::Artist)));
        let (same, _) = rerank(&TasteLanes::default(), c.clone(), |_| None, 0.6);
        assert_eq!(same.iter().map(|s| s.id.0.clone()).collect::<Vec<_>>(), ["1", "2", "3"]);
    }

    #[test]
    fn seed_weight_favors_favorites_and_saturates_plays() {
        assert!(seed_weight(true, None) > seed_weight(false, Some(10)));
        assert!(seed_weight(false, Some(100)) < 5.0);
        assert_eq!(seed_weight(false, None), 0.0);
    }

    #[test]
    fn lane_count_is_bounded() {
        assert_eq!(lane_count(2), 0);
        assert_eq!(lane_count(3), 1);
        assert_eq!(lane_count(10_000), MAX_LANES);
    }
}
