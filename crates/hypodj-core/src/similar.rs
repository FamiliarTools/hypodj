//! The ONE similar-track seam (task t:01m8ba6). Every place that walks "songs like
//! this" - radio/autofill, "more like this", "something calmer", the mood pool -
//! asks [`walk`], which tries a fixed ladder of sources and records which one
//! answered, so `why` can name the rung:
//!
//! 1. [`Rung::Navidrome`] - the server's own similar songs (sonicSimilarity, then
//!    `getSimilarSongs2`, which Navidrome backs with Last.fm). From 2026-12-01 a
//!    Last.fm key needs a paid account, so this rung is expected to go empty.
//! 2. [`Rung::Embedding`] - cosine nearest neighbours over the MEASURED
//!    discogs-effnet embeddings the offline `hypodj-mir` batch writes
//!    ([`EmbeddingIndex`]). Needs no network at all.
//! 3. [`Rung::ListenBrainz`] - ListenBrainz Labs similar recordings (by recording
//!    MBID) or similar artists (by artist MBID), mapped back into the library
//!    ([`crate::listenbrainz`]). Key-free.
//! 4. [`Rung::Genre`] then [`Rung::Random`] - only for callers that promise
//!    "something", never for the autofill walk, which promises SIMILAR.
//!
//! The ladder itself is pure orchestration over the [`Rungs`] trait, so its order
//! is unit-tested without a server; the handler supplies the real rungs.

use std::sync::Arc;

use crate::model::{Song, SongId};

/// Which source answered a similar ask.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rung {
    Navidrome,
    Embedding,
    ListenBrainz,
    Genre,
    Random,
}

impl Rung {
    /// The phrase `why` reads: where the candidates came from.
    pub fn describe(self) -> &'static str {
        match self {
            Rung::Navidrome => "the server's similar tracks for the seed",
            Rung::Embedding => "songs that sound like the seed (measured audio embeddings)",
            Rung::ListenBrainz => "ListenBrainz listeners' similar picks, found in the library",
            Rung::Genre => "the seed's genre (no similar source had anything)",
            Rung::Random => "random songs (no similar source and no genre to fall back on)",
        }
    }

    /// The short word for logs and the `HYPODJ_SIMILAR_OFF` switch.
    pub fn as_str(self) -> &'static str {
        match self {
            Rung::Navidrome => "navidrome",
            Rung::Embedding => "embedding",
            Rung::ListenBrainz => "listenbrainz",
            Rung::Genre => "genre",
            Rung::Random => "random",
        }
    }
}

/// Rungs switched off for this process (`HYPODJ_SIMILAR_OFF=navidrome,embedding`).
/// Exists so a live proof can force the ladder past a rung that still answers, and so
/// a user can keep his seeds off ListenBrainz. Only the three similar sources can be
/// switched off; the genre/random floor is the caller's promise, not a source.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Off {
    pub navidrome: bool,
    pub embedding: bool,
    pub listenbrainz: bool,
}

impl Off {
    /// Parse a comma/space separated list. Unknown words are ignored (returned so the
    /// caller can warn about them).
    pub fn parse(s: &str) -> (Off, Vec<String>) {
        let mut off = Off::default();
        let mut unknown = Vec::new();
        for w in s.split([',', ' ']).map(str::trim).filter(|w| !w.is_empty()) {
            match w.to_ascii_lowercase().as_str() {
                "navidrome" => off.navidrome = true,
                "embedding" => off.embedding = true,
                "listenbrainz" => off.listenbrainz = true,
                _ => unknown.push(w.to_string()),
            }
        }
        (off, unknown)
    }
}

/// Rungs that send data off the machine, and so run ONLY when asked for
/// (`HYPODJ_SIMILAR_ON=listenbrainz`). Local-first: with nothing set, a seed's
/// MusicBrainz ids never leave the machine. Only ListenBrainz is a rung of this
/// kind (Navidrome is the user's own server, the embedding lookup is local).
/// `HYPODJ_SIMILAR_OFF` still wins over an opt-in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct On {
    pub listenbrainz: bool,
}

impl On {
    /// Parse a comma/space separated list of opt-in rungs. Unknown words (including
    /// rungs that need no opt-in) are ignored and returned so the caller can warn.
    pub fn parse(s: &str) -> (On, Vec<String>) {
        let mut on = On::default();
        let mut unknown = Vec::new();
        for w in s.split([',', ' ']).map(str::trim).filter(|w| !w.is_empty()) {
            match w.to_ascii_lowercase().as_str() {
                "listenbrainz" => on.listenbrainz = true,
                _ => unknown.push(w.to_string()),
            }
        }
        (on, unknown)
    }
}

impl Off {
    /// The effective switches once the opt-ins are applied: a network rung that was
    /// not opted in is off, and an explicit off beats an opt-in.
    pub fn with_opt_in(mut self, on: On) -> Off {
        self.listenbrainz = self.listenbrainz || !on.listenbrainz;
        self
    }
}

/// A rung's songs, plus an optional note on HOW it found them (evidence for `why`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Found {
    pub songs: Vec<Song>,
    pub note: Option<String>,
}

impl From<Vec<Song>> for Found {
    fn from(songs: Vec<Song>) -> Self {
        Found { songs, note: None }
    }
}

/// One rung's answer: what it found, or why it had none (a note for `why`).
pub type RungResult = Result<Found, String>;

/// The real sources behind the ladder. The handler implements it over the Subsonic
/// client, the feature store and the ListenBrainz client; tests implement it with
/// scripted answers. Each method returns `Err(note)` for "nothing here, and why".
#[allow(async_fn_in_trait)]
pub trait Rungs {
    async fn navidrome(&self, seed: &SongId, want: usize) -> RungResult;
    async fn embedding(&self, seed: &SongId, want: usize) -> RungResult;
    async fn listenbrainz(&self, seed: &SongId, want: usize) -> RungResult;
    async fn genre(&self, genre: &str) -> RungResult;
    async fn random(&self, want: usize) -> RungResult;
}

/// What a [`walk`] produced.
#[derive(Debug, Clone, PartialEq)]
pub struct Walk {
    /// The candidates, seed already removed. Empty only when every rung was empty.
    pub songs: Vec<Song>,
    /// The rung that answered, `None` when none did.
    pub rung: Option<Rung>,
    /// One line per rung consulted, in order: the evidence `why` shows.
    pub evidence: Vec<String>,
    /// The Navidrome rung's transport error, if it failed rather than came back empty
    /// (autofill logs a failed fetch differently from an empty one).
    pub navidrome_error: Option<String>,
}

impl Walk {
    /// The `why` line naming the source: "picked from <rung>".
    pub fn source_line(&self) -> String {
        match self.rung {
            Some(r) => format!("similar source: {} ({})", r.as_str(), r.describe()),
            None => "similar source: none (every similar source came back empty)".to_string(),
        }
    }
}

/// Walk the ladder for `seed`. `genre` is the seed's genre when known; `floor` asks
/// for the genre/random floor after the three similar sources. Errors from the floor
/// rungs propagate (an outage must not read as an empty library); errors from the
/// similar sources never do - they are evidence, and the next rung is tried.
pub async fn walk<R: Rungs>(
    r: &R,
    seed: &SongId,
    genre: Option<&str>,
    want: usize,
    floor: bool,
    off: Off,
) -> Result<Walk, String> {
    let mut w = Walk { songs: Vec::new(), rung: None, evidence: Vec::new(), navidrome_error: None };
    // Never the seed, never the same song twice (two lookups can land on one row).
    let keep = |v: Vec<Song>| -> Vec<Song> {
        let mut seen = std::collections::HashSet::new();
        v.into_iter().filter(|s| &s.id != seed && seen.insert(s.id.clone())).collect()
    };
    let sources: [(Rung, bool); 3] =
        [(Rung::Navidrome, off.navidrome), (Rung::Embedding, off.embedding), (Rung::ListenBrainz, off.listenbrainz)];
    for (rung, is_off) in sources {
        if is_off {
            w.evidence.push(format!("{}: switched off", rung.as_str()));
            continue;
        }
        let got = match rung {
            Rung::Navidrome => r.navidrome(seed, want).await,
            Rung::Embedding => r.embedding(seed, want).await,
            _ => r.listenbrainz(seed, want).await,
        };
        match got.map(|f| (keep(f.songs), f.note)) {
            Ok((v, note)) if !v.is_empty() => {
                let how = note.map(|n| format!(" ({n})")).unwrap_or_default();
                w.evidence.push(format!("{}: {} candidates{how}", rung.as_str(), v.len()));
                w.songs = v;
                w.rung = Some(rung);
                return Ok(w);
            }
            Ok(_) => w.evidence.push(format!("{}: nothing", rung.as_str())),
            Err(note) => {
                if rung == Rung::Navidrome {
                    w.navidrome_error = Some(note.clone());
                }
                w.evidence.push(format!("{}: {note}", rung.as_str()));
            }
        }
    }
    if !floor {
        return Ok(w);
    }
    if let Some(g) = genre {
        let v = keep(r.genre(g).await?.songs);
        if !v.is_empty() {
            w.evidence.push(format!("genre {}: {} candidates", hypodj_dsl::quote_display(g), v.len()));
            w.songs = v;
            w.rung = Some(Rung::Genre);
            return Ok(w);
        }
    }
    let v = keep(r.random(want).await?.songs);
    w.evidence.push(format!("random: {} candidates", v.len()));
    if !v.is_empty() {
        w.rung = Some(Rung::Random);
    }
    w.songs = v;
    Ok(w)
}

// ─────────────────────────────────────────────────────────────────────────────
// The embedding index
// ─────────────────────────────────────────────────────────────────────────────

/// Unit-normalise `v`, or `None` when it is empty, non-finite or all zero (such a
/// vector has no direction, so it can be nobody's neighbour).
pub fn normalize(v: &[f32]) -> Option<Arc<[f32]>> {
    if v.is_empty() || !v.iter().all(|x| x.is_finite()) {
        return None;
    }
    // f64: a finite f32 vector's squared norm can overflow f32 (1e20^2), never f64.
    let n = v.iter().map(|&x| f64::from(x) * f64::from(x)).sum::<f64>().sqrt();
    if !n.is_finite() || n <= f64::from(f32::EPSILON) {
        return None;
    }
    Some(v.iter().map(|&x| (f64::from(x) / n) as f32).collect())
}

/// Cosine nearest neighbours over unit-normalised embeddings. Brute force on
/// purpose: the library is a few thousand songs, so one ask is a few million
/// multiply-adds - milliseconds off the runtime - and an ANN structure would only
/// add a dependency and an approximation. Built INCREMENTALLY by
/// [`EmbeddingIndex::rebuild`]: an entry whose source did not change keeps its
/// normalised vector, so a store reload never renormalises the whole library.
#[derive(Debug, Default, Clone)]
pub struct EmbeddingIndex {
    /// (song id, source identity, unit vector). The identity is an opaque token the
    /// caller derives from the file it read (the store uses the parsed file's address).
    entries: Vec<(String, usize, Arc<[f32]>)>,
}

impl EmbeddingIndex {
    /// Build from `(id, identity, raw embedding)`, reusing `prev`'s unit vector for
    /// every id whose identity is unchanged. Returns the index and how many vectors
    /// were (re)normalised - the incremental build's own receipt.
    pub fn rebuild<'a>(
        prev: &EmbeddingIndex,
        items: impl IntoIterator<Item = (&'a str, usize, &'a [f32])>,
    ) -> (EmbeddingIndex, usize) {
        let old: std::collections::HashMap<&str, (usize, &Arc<[f32]>)> =
            prev.entries.iter().map(|(id, ident, v)| (id.as_str(), (*ident, v))).collect();
        let mut normalized = 0usize;
        let mut entries = Vec::new();
        for (id, ident, raw) in items {
            let v = match old.get(id) {
                Some((i, v)) if *i == ident => (*v).clone(),
                _ => {
                    normalized += 1;
                    match normalize(raw) {
                        Some(v) => v,
                        None => continue,
                    }
                }
            };
            entries.push((id.to_string(), ident, v));
        }
        // A stable order makes ties deterministic.
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        (EmbeddingIndex { entries }, normalized)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The unit vector held for `id`, if any.
    pub fn vector(&self, id: &str) -> Option<Arc<[f32]>> {
        self.entries.iter().find(|(i, _, _)| i == id).map(|(_, _, v)| v.clone())
    }

    /// The `k` songs closest to an arbitrary unit `query` by cosine, best first.
    /// Vectors of another length are skipped, never compared. This is what a taste
    /// lane centre (a point no single song sits on) uses to find its neighbours.
    pub fn nearest_to(&self, query: &[f32], k: usize) -> Vec<(String, f32)> {
        let mut scored: Vec<(String, f32)> = self
            .entries
            .iter()
            .filter(|(_, _, v)| v.len() == query.len())
            .map(|(id, _, v)| (id.clone(), v.iter().zip(query.iter()).map(|(a, b)| a * b).sum::<f32>()))
            .filter(|(_, c)| c.is_finite())
            .collect();
        scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        scored.truncate(k);
        scored
    }

    /// Does the index hold a vector for `id`?
    pub fn contains(&self, id: &str) -> bool {
        self.entries.iter().any(|(i, _, _)| i == id)
    }

    /// The `k` songs closest to `seed` by cosine, best first, seed excluded. `None`
    /// when the seed has no vector here (the rung is skipped, not empty). Vectors of
    /// another length than the seed's are skipped, never compared.
    pub fn nearest(&self, seed: &str, k: usize) -> Option<Vec<(String, f32)>> {
        let (_, _, sv) = self.entries.iter().find(|(id, _, _)| id == seed)?;
        let mut scored: Vec<(String, f32)> = self
            .entries
            .iter()
            .filter(|(id, _, v)| id != seed && v.len() == sv.len())
            .map(|(id, _, v)| (id.clone(), v.iter().zip(sv.iter()).map(|(a, b)| a * b).sum::<f32>()))
            .filter(|(_, c)| c.is_finite())
            .collect();
        scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        scored.truncate(k);
        Some(scored)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn song(id: &str) -> Song {
        toml::from_str(&format!("id = \"{id}\"\ntitle = \"t\"")).unwrap()
    }

    #[test]
    fn nearest_orders_by_cosine_and_excludes_seed() {
        let a = [1.0, 0.0];
        let b = [0.9, 0.1];
        let c = [0.0, 1.0];
        let d = [-1.0, 0.0];
        let (ix, n) = EmbeddingIndex::rebuild(
            &EmbeddingIndex::default(),
            [("a", 1, &a[..]), ("b", 1, &b[..]), ("c", 1, &c[..]), ("d", 1, &d[..])],
        );
        assert_eq!(n, 4);
        let got = ix.nearest("a", 3).unwrap();
        let ids: Vec<&str> = got.iter().map(|(i, _)| i.as_str()).collect();
        assert_eq!(ids, ["b", "c", "d"]);
        assert!((got[2].1 + 1.0).abs() < 1e-6);
        assert_eq!(ix.nearest("a", 1).unwrap().len(), 1);
    }

    #[test]
    fn nearest_is_scale_invariant() {
        let a = [1.0, 1.0];
        let big = [100.0, 100.0];
        let other = [1.0, 0.0];
        let (ix, _) = EmbeddingIndex::rebuild(
            &EmbeddingIndex::default(),
            [("a", 0, &a[..]), ("big", 0, &big[..]), ("o", 0, &other[..])],
        );
        let got = ix.nearest("a", 2).unwrap();
        assert_eq!(got[0].0, "big");
        assert!((got[0].1 - 1.0).abs() < 1e-5);
    }

    #[test]
    fn nearest_without_a_seed_vector_is_none_and_bad_vectors_are_dropped() {
        let z = [0.0, 0.0];
        let nan = [f32::NAN, 1.0];
        let ok = [1.0, 0.0];
        let short = [1.0];
        let (ix, _) = EmbeddingIndex::rebuild(
            &EmbeddingIndex::default(),
            [("z", 0, &z[..]), ("nan", 0, &nan[..]), ("ok", 0, &ok[..]), ("short", 0, &short[..])],
        );
        assert_eq!(ix.len(), 2);
        assert!(ix.nearest("z", 5).is_none());
        assert!(ix.nearest("missing", 5).is_none());
        // A different-length vector is never compared.
        assert!(ix.nearest("ok", 5).unwrap().is_empty());
    }

    #[test]
    fn rebuild_renormalises_only_what_changed() {
        let a = [1.0, 0.0];
        let b = [0.0, 1.0];
        let (ix, n) =
            EmbeddingIndex::rebuild(&EmbeddingIndex::default(), [("a", 1, &a[..]), ("b", 1, &b[..])]);
        assert_eq!(n, 2);
        let b2 = [1.0, 0.0];
        let c = [0.5, 0.5];
        // a unchanged, b changed identity, c new.
        let (ix2, n2) = EmbeddingIndex::rebuild(&ix, [("a", 1, &a[..]), ("b", 2, &b2[..]), ("c", 1, &c[..])]);
        assert_eq!(n2, 2);
        assert_eq!(ix2.len(), 3);
        assert!((ix2.nearest("a", 1).unwrap()[0].1 - 1.0).abs() < 1e-6, "b's NEW vector is used");
        // Same identities again: nothing renormalised; a removed id drops out.
        let (ix3, n3) = EmbeddingIndex::rebuild(&ix2, [("a", 1, &a[..]), ("c", 1, &c[..])]);
        assert_eq!(n3, 0);
        assert!(!ix3.contains("b"));
    }

    /// Scripted rungs that record the order they were asked in.
    struct Fake {
        nav: RungResult,
        emb: RungResult,
        lb: RungResult,
        genre: RungResult,
        random: RungResult,
        asked: RefCell<Vec<&'static str>>,
    }

    impl Fake {
        fn new() -> Self {
            Fake {
                nav: Ok(vec![].into()),
                emb: Ok(vec![].into()),
                lb: Ok(vec![].into()),
                genre: Ok(vec![].into()),
                random: Ok(vec![].into()),
                asked: RefCell::new(vec![]),
            }
        }
    }

    impl Rungs for Fake {
        async fn navidrome(&self, _: &SongId, _: usize) -> RungResult {
            self.asked.borrow_mut().push("navidrome");
            self.nav.clone()
        }
        async fn embedding(&self, _: &SongId, _: usize) -> RungResult {
            self.asked.borrow_mut().push("embedding");
            self.emb.clone()
        }
        async fn listenbrainz(&self, _: &SongId, _: usize) -> RungResult {
            self.asked.borrow_mut().push("listenbrainz");
            self.lb.clone()
        }
        async fn genre(&self, _: &str) -> RungResult {
            self.asked.borrow_mut().push("genre");
            self.genre.clone()
        }
        async fn random(&self, _: usize) -> RungResult {
            self.asked.borrow_mut().push("random");
            self.random.clone()
        }
    }

    fn seed() -> SongId {
        SongId("seed".into())
    }

    #[tokio::test]
    async fn navidrome_answers_first_and_nothing_else_is_asked() {
        let mut f = Fake::new();
        f.nav = Ok(vec![song("n1")].into());
        f.emb = Ok(vec![song("e1")].into());
        let w = walk(&f, &seed(), Some("Rock"), 5, true, Off::default()).await.unwrap();
        assert_eq!(w.rung, Some(Rung::Navidrome));
        assert_eq!(*f.asked.borrow(), ["navidrome"]);
    }

    #[tokio::test]
    async fn empty_navidrome_falls_to_embedding_then_listenbrainz() {
        let mut f = Fake::new();
        f.emb = Err("the seed has no measured embedding".into());
        f.lb = Ok(vec![song("l1"), song("seed"), song("l1")].into());
        let w = walk(&f, &seed(), None, 5, true, Off::default()).await.unwrap();
        assert_eq!(w.rung, Some(Rung::ListenBrainz));
        assert_eq!(*f.asked.borrow(), ["navidrome", "embedding", "listenbrainz"]);
        assert_eq!(w.songs.len(), 1, "never the seed, never a duplicate");
        assert_eq!(w.evidence[0], "navidrome: nothing");
        assert!(w.evidence[1].contains("no measured embedding"));
        assert!(w.source_line().contains("listenbrainz"));
    }

    #[tokio::test]
    async fn a_seed_only_answer_counts_as_empty() {
        let mut f = Fake::new();
        f.nav = Ok(vec![song("seed")].into());
        f.emb = Ok(vec![song("e1")].into());
        let w = walk(&f, &seed(), None, 5, false, Off::default()).await.unwrap();
        assert_eq!(w.rung, Some(Rung::Embedding));
    }

    #[tokio::test]
    async fn the_floor_runs_only_when_asked_and_genre_before_random() {
        let mut f = Fake::new();
        f.nav = Err("transport down".into());
        f.genre = Ok(vec![song("g1")].into());
        f.random = Ok(vec![song("r1")].into());
        let w = walk(&f, &seed(), Some("Jazz"), 5, false, Off::default()).await.unwrap();
        assert_eq!(w.rung, None);
        assert!(w.songs.is_empty());
        assert_eq!(w.navidrome_error.as_deref(), Some("transport down"));
        assert_eq!(*f.asked.borrow(), ["navidrome", "embedding", "listenbrainz"]);

        f.asked.borrow_mut().clear();
        let w = walk(&f, &seed(), Some("Jazz"), 5, true, Off::default()).await.unwrap();
        assert_eq!(w.rung, Some(Rung::Genre));
        f.asked.borrow_mut().clear();
        let w = walk(&f, &seed(), None, 5, true, Off::default()).await.unwrap();
        assert_eq!(w.rung, Some(Rung::Random));
        assert_eq!(*f.asked.borrow(), ["navidrome", "embedding", "listenbrainz", "random"]);
    }

    #[tokio::test]
    async fn a_floor_error_propagates() {
        let mut f = Fake::new();
        f.random = Err("server down".into());
        assert!(walk(&f, &seed(), None, 5, true, Off::default()).await.is_err());
    }

    #[tokio::test]
    async fn switched_off_rungs_are_never_asked() {
        let mut f = Fake::new();
        f.nav = Ok(vec![song("n1")].into());
        f.emb = Ok(vec![song("e1")].into());
        let (off, unknown) = Off::parse("navidrome, bogus");
        assert_eq!(unknown, ["bogus"]);
        let w = walk(&f, &seed(), None, 5, true, off).await.unwrap();
        assert_eq!(w.rung, Some(Rung::Embedding));
        assert_eq!(*f.asked.borrow(), ["embedding"]);
        assert_eq!(w.evidence[0], "navidrome: switched off");
    }

    #[test]
    fn listenbrainz_is_off_unless_opted_in_and_off_wins() {
        // Nothing set: off (nothing leaves the machine).
        assert!(Off::default().with_opt_in(On::default()).listenbrainz);
        // Opted in: on, and the local rungs are untouched.
        let (on, unknown) = On::parse("ListenBrainz");
        assert!(unknown.is_empty());
        let eff = Off::default().with_opt_in(on);
        assert_eq!(eff, Off::default());
        // An explicit off beats the opt-in.
        let (off, _) = Off::parse("listenbrainz");
        assert!(off.with_opt_in(on).listenbrainz);
        // Words that are not opt-in rungs are returned, never enabled.
        let (on, unknown) = On::parse("navidrome, bogus");
        assert_eq!(on, On::default());
        assert_eq!(unknown, ["navidrome", "bogus"]);
    }

    // ADVERSARIAL: a finite, non-zero vector whose squared norm overflows f32.
    #[test]
    fn adv_large_finite_vector_is_indexed() {
        assert!(normalize(&[1e20, 1e20]).is_some(), "finite vector with a direction dropped");
    }
}
