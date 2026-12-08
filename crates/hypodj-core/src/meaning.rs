//! The `meaning` search: which albums a query names LITERALLY in their metadata, and
//! which are close to what it MEANS.
//!
//! ## Why it exists
//!
//! The `/` jump and `searchall` only ever compare the query with names. A library
//! carries far more than names (genre, every OpenSubsonic genre, record label, mood,
//! release type, composer, comment, year, the track titles, even the script the
//! credits are written in), and a person searching often types a meaning rather than
//! a name: "k drama" for a Korean drama OST whose metadata never says "drama",
//! "interstellar" for film-score music when the library has no "Interstellar".
//!
//! ## The two tiers
//!
//! - LITERAL: every query word is in the album's own metadata. Words of three or
//!   more characters match a word PREFIX (the query is typed incrementally), shorter
//!   ones a whole word. The query is tried as typed and in its [`canonical`] alias
//!   form, so `ost` finds "Original Television Soundtrack" literally. Ranked by the
//!   field the match needed: a name beats a tag, a tag beats a track title, a track
//!   title beats a comment.
//! - RELATED: cosine nearest albums in a text-embedding space, never a literal hit.
//!   The query is first spelled out by the local text model ([`EXPAND_SYSTEM`]) and
//!   the spelled-out text is what is embedded. Measured on the real library
//!   (2026-12-03, 300 albums, 7 judged queries, gpud granite): MRR 0.41 for
//!   the raw query, 1.00 for the spelled-out one; the hub correction below lifted
//!   hits@5 for the broad queries ("film music" 1 -> 3).
//!
//! Literal always sorts above related, and every row says which tier it is in and
//! WHY (the field, or what the query was taken to mean), so the client can show the
//! difference.
//!
//! ## What runs where
//!
//! Everything here is pure except [`Brain`], the seam to the model. The daemon
//! injects a `Brain` backed by the shared local GPU inference daemon, gpud (`hypodj-nl`, feature `llm-gpud`), the
//! machine's existing local inference worker; without one the search is literal
//! only and says so (`X-Related: off`), never a guess. The album documents come
//! from the fuzzy index's whole-library pass ([`crate::fuzzy::FuzzyIndex`]), so the
//! library is fetched once for both.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use crate::fuzzy::{fold, FuzzyIndex};
use crate::model::{Album, Song};

/// The local text model, as the meaning search needs it. Blocking: the handler calls
/// it from `spawn_blocking`.
pub trait Brain: Send + Sync {
    /// One short greedy completion of `user` under `system`.
    fn generate(&self, system: &str, user: &str) -> Result<String, String>;
    /// One embedding per text, in order.
    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, String>;
}

/// The instruction that spells a query out. Kept to one comma-separated line so the
/// embedding sees descriptors, not prose. The film/show clause is what turns
/// "interstellar" into "original soundtrack, composer Hans Zimmer".
pub const EXPAND_SYSTEM: &str = "You expand a music library search query into what the searcher probably means. \
Reply with ONE line: comma-separated short descriptors - related artists, composers, genres, moods, \
instruments, and the full spelled-out form of any abbreviation. If the query names a film, TV show, game or \
anime, include its composer and the words original soundtrack. No sentences, at most 12 items.";

/// At most this many related rows.
pub const RELATED_MAX: usize = 10;
/// A related row must stand at least this many standard deviations above the
/// library's mean (hub-corrected) similarity. Chosen on the live library
/// (2026-12-03): the judged targets sat between z 2.4 and 6.1, and below 2.0 the
/// list is albums that share nothing but a word with the expansion.
pub const RELATED_Z: f32 = 2.0;
/// Related rows must also stand within this many standard deviations of the
/// strongest one, so a clear answer ("korean drama" -> one OST at z 5) is not
/// followed by a tail of albums that only cleared the absolute floor.
pub const RELATED_SPAN: f32 = 2.0;
/// Partial literal evidence, in standard deviations: a RARE query word (in at most
/// [`RARE_SHARE`] of the albums) that an album does carry, and a rare multi-word
/// descriptor of the expansion an album carries whole. "TV show" names no album
/// literally, but "television" is in exactly one; measured on the live library it
/// lifted that album from third to first for "TV show" and changed no other judged
/// query's top hit.
const RARE_WORD_Z: f32 = 1.0;
const RARE_PHRASE_Z: f32 = 0.5;
const RARE_SHARE: f32 = 0.05;
/// Literal rows returned at most.
pub const LITERAL_MAX: usize = 50;
/// Neighbours averaged for an album's hub radius.
const HUB_K: usize = 10;
/// The hub radius is measured against at most this many albums, so a large library
/// costs a bounded O(n * HUB_SAMPLE) once per build, not O(n^2).
const HUB_SAMPLE: usize = 1000;
/// Track titles that go into an album's embedded text.
const DOC_TITLES: usize = 6;

/// Spelling variants that mean one thing. Matched on whole folded words, longest
/// first, and replaced by the canonical form, so `kdrama`, `k drama` and `k-drama`
/// are one query (one cache entry, one answer) before any model sees them.
const ALIASES: &[(&str, &str)] = &[
    ("korean drama", "korean drama"),
    ("k drama", "korean drama"),
    ("kdrama", "korean drama"),
    ("k dramas", "korean drama"),
    ("kdramas", "korean drama"),
    ("j drama", "japanese drama"),
    ("jdrama", "japanese drama"),
    ("c drama", "chinese drama"),
    ("cdrama", "chinese drama"),
    ("k pop", "korean pop"),
    ("kpop", "korean pop"),
    ("j pop", "japanese pop"),
    ("jpop", "japanese pop"),
    ("j rock", "japanese rock"),
    ("c pop", "chinese pop"),
    ("ost", "original soundtrack"),
    ("osts", "original soundtrack"),
    ("tv show", "television show"),
    ("tv series", "television series"),
    ("tv", "television"),
    ("bgm", "background music"),
    ("lofi", "lo fi"),
    ("dnb", "drum and bass"),
    ("d&b", "drum and bass"),
    ("edm", "electronic dance music"),
    ("idm", "intelligent dance music"),
];

/// The query in its canonical alias form: folded (see [`crate::fuzzy::fold`]) with
/// every [`ALIASES`] spelling replaced. Pure and total.
pub fn canonical(query: &str) -> String {
    // `d&b` folds to "d b"; the alias table is matched on folded keys too.
    let words: Vec<String> = fold(query).split(' ').filter(|w| !w.is_empty()).map(str::to_string).collect();
    let keys: Vec<(Vec<String>, &str)> = ALIASES
        .iter()
        .map(|(k, v)| (fold(k).split(' ').map(str::to_string).collect::<Vec<_>>(), *v))
        .collect();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let hit = keys
            .iter()
            .filter(|(k, _)| !k.is_empty() && words.len() - i >= k.len() && words[i..i + k.len()] == k[..])
            .max_by_key(|(k, _)| k.len());
        match hit {
            Some((k, v)) => {
                out.push((*v).to_string());
                i += k.len();
            }
            None => {
                out.push(words[i].clone());
                i += 1;
            }
        }
    }
    out.join(" ")
}

/// Where an album says something. The order is the literal ranking: a name match
/// outranks a tag match, and so on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Field {
    Album,
    Artist,
    Genre,
    Label,
    Mood,
    Composer,
    Year,
    /// "Album", "Compilation", "Soundtrack": the OpenSubsonic release type.
    Release,
    /// The script the credits are written in (Hangul says Korean even when no tag
    /// does).
    Language,
    Track,
    Comment,
}

impl Field {
    pub fn name(self) -> &'static str {
        match self {
            Field::Album => "album",
            Field::Artist => "artist",
            Field::Genre => "genre",
            Field::Label => "label",
            Field::Mood => "mood",
            Field::Composer => "composer",
            Field::Year => "year",
            Field::Release => "release type",
            Field::Language => "language",
            Field::Track => "track",
            Field::Comment => "comment",
        }
    }

    /// The literal ranking band: names, then descriptive tags, then track titles,
    /// then free-form comments.
    fn band(self) -> u8 {
        match self {
            Field::Album | Field::Artist => 0,
            Field::Genre
            | Field::Label
            | Field::Mood
            | Field::Composer
            | Field::Year
            | Field::Release
            | Field::Language => 1,
            Field::Track => 2,
            Field::Comment => 3,
        }
    }
}

/// One album as the meaning search sees it.
#[derive(Debug, Clone)]
pub struct AlbumDoc {
    pub id: String,
    pub name: String,
    pub artist: String,
    pub artist_id: Option<String>,
    /// Every metadata value, as shown, with its field. Deduplicated.
    pub fields: Vec<(Field, String)>,
    /// The folded words of each field, for the literal match.
    words: Vec<(Field, Vec<String>)>,
    /// The text that is embedded.
    pub text: String,
}

/// The language a run of credits is written in, by Unicode block. Only scripts that
/// name one language well enough to be worth saying.
fn scripts(s: &str) -> BTreeSet<&'static str> {
    let mut out = BTreeSet::new();
    for c in s.chars() {
        let o = c as u32;
        let l = match o {
            0xAC00..=0xD7AF | 0x1100..=0x11FF | 0x3130..=0x318F => "Korean",
            0x3040..=0x30FF => "Japanese",
            0x0E00..=0x0E7F => "Thai",
            0x0590..=0x05FF => "Hebrew",
            0x0370..=0x03FF => "Greek",
            0x0600..=0x06FF => "Arabic",
            0x0900..=0x097F => "Hindi",
            _ => continue,
        };
        out.insert(l);
    }
    out
}

/// Build one document per album from the album list and the songs that carry its
/// id. A song whose album is missing from the list (a race with a rescan) still
/// makes a document from the song's own album fields.
pub fn build_docs<'a>(albums: impl Iterator<Item = &'a Album>, songs: impl Iterator<Item = &'a Song>) -> Vec<AlbumDoc> {
    let mut by_album: HashMap<&str, Vec<&Song>> = HashMap::new();
    let mut order: Vec<&str> = Vec::new();
    for s in songs {
        if let Some(a) = &s.album_id {
            let e = by_album.entry(a.0.as_str()).or_default();
            if e.is_empty() {
                order.push(a.0.as_str());
            }
            e.push(s);
        }
    }
    let mut docs = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for a in albums {
        let songs = by_album.get(a.id.0.as_str()).map(Vec::as_slice).unwrap_or(&[]);
        seen.insert(a.id.0.clone());
        docs.push(doc(
            &a.id.0,
            &a.name,
            &a.artist,
            a.artist_id.as_ref().map(|x| x.0.clone()),
            Some(a),
            songs,
        ));
    }
    for id in order {
        if seen.contains(id) {
            continue;
        }
        let songs = &by_album[id];
        let first = songs[0];
        docs.push(doc(
            id,
            first.album.as_deref().unwrap_or(""),
            first.artist.as_deref().unwrap_or(""),
            None,
            None,
            songs,
        ));
    }
    docs
}

fn doc(id: &str, name: &str, artist: &str, artist_id: Option<String>, album: Option<&Album>, songs: &[&Song]) -> AlbumDoc {
    let mut fields: Vec<(Field, String)> = Vec::new();
    fn add(fields: &mut Vec<(Field, String)>, f: Field, v: &str) {
        let v = v.trim();
        if !v.is_empty() && !fields.iter().any(|(g, w)| *g == f && w.eq_ignore_ascii_case(v)) {
            fields.push((f, v.to_string()));
        }
    }
    let mut push = |f: Field, v: &str| add(&mut fields, f, v);
    push(Field::Album, name);
    push(Field::Artist, artist);
    if let Some(a) = album {
        if let Some(g) = &a.genre {
            push(Field::Genre, g);
        }
        for g in &a.tags.genres {
            push(Field::Genre, g);
        }
        for l in &a.tags.labels {
            push(Field::Label, l);
        }
        for m in &a.tags.moods {
            push(Field::Mood, m);
        }
        for r in &a.tags.release_types {
            push(Field::Release, r);
        }
        if let Some(y) = a.year.filter(|y| *y > 0) {
            push(Field::Year, &y.to_string());
        }
    }
    for s in songs {
        if let Some(x) = &s.artist {
            push(Field::Artist, x);
        }
        if let Some(g) = &s.genre {
            push(Field::Genre, g);
        }
        if let Some(c) = &s.composer {
            push(Field::Composer, c);
        }
        if let Some(y) = s.year.filter(|y| *y > 0) {
            push(Field::Year, &y.to_string());
        }
        push(Field::Track, &s.title);
        if let Some(c) = &s.comment {
            push(Field::Comment, c);
        }
    }
    let credits: String = fields
        .iter()
        .filter(|(f, _)| matches!(f, Field::Album | Field::Artist | Field::Track | Field::Composer))
        .map(|(_, v)| v.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    for l in scripts(&credits) {
        add(&mut fields, Field::Language, l);
    }
    let words = fields
        .iter()
        .map(|(f, v)| (*f, fold(v).split(' ').filter(|w| !w.is_empty()).map(str::to_string).collect()))
        .collect();
    let text = embed_text(&fields);
    AlbumDoc { id: id.to_string(), name: name.to_string(), artist: artist.to_string(), artist_id, fields, words, text }
}

/// The embedded text of an album: name, the main credits, the tags, a few track
/// titles. Comments stay out (they are mostly DJ-software key/energy notes, which
/// only add noise to a meaning).
fn embed_text(fields: &[(Field, String)]) -> String {
    let of = |f: Field, n: usize| -> Vec<&str> {
        fields.iter().filter(|(g, _)| *g == f).map(|(_, v)| v.as_str()).take(n).collect()
    };
    let mut parts: Vec<String> = Vec::new();
    parts.extend(of(Field::Album, 1).into_iter().map(str::to_string));
    let artists = of(Field::Artist, 3);
    if !artists.is_empty() {
        parts.push(format!("by {}", artists.join(", ")));
    }
    for (f, label, n) in [
        (Field::Genre, "genre", 4),
        (Field::Mood, "mood", 4),
        (Field::Label, "label", 2),
        (Field::Release, "release", 2),
        (Field::Language, "language", 2),
        (Field::Composer, "composer", 2),
    ] {
        let v = of(f, n);
        if !v.is_empty() {
            parts.push(format!("{label}: {}", v.join(", ")));
        }
    }
    if let Some(y) = of(Field::Year, 1).first() {
        parts.push((*y).to_string());
    }
    let t = of(Field::Track, DOC_TITLES);
    if !t.is_empty() {
        parts.push(format!("tracks: {}", t.join("; ")));
    }
    parts.join(". ")
}

/// Whether query word `q` matches doc word `w`: a prefix for three or more
/// characters (the query is being typed), the whole word otherwise.
fn word_match(q: &str, w: &str) -> bool {
    if q.chars().count() >= 3 {
        w.starts_with(q)
    } else {
        w == q
    }
}

/// A literal hit: the worst band it needed and the fields it used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Literal {
    pub band: u8,
    pub fields: Vec<Field>,
    /// The matched value of each field in `fields`, as the library spells it.
    pub values: Vec<String>,
    /// The canonical alias form matched, not the words as typed.
    pub via_alias: bool,
}

/// Does `doc` carry every word of `query` (folded words)?
fn literal_words(doc: &AlbumDoc, words: &[&str]) -> Option<(u8, Vec<Field>, Vec<String>)> {
    if words.is_empty() {
        return None;
    }
    let mut band = 0u8;
    let mut used: Vec<Field> = Vec::new();
    let mut values: Vec<String> = Vec::new();
    for q in words {
        // The best (lowest band) field value that has this word. `words` is aligned
        // with `fields`, so the index names the value too.
        let (i, f) = doc
            .words
            .iter()
            .enumerate()
            .filter(|(_, (_, ws))| ws.iter().any(|w| word_match(q, w)))
            .map(|(i, (f, _))| (i, *f))
            .min_by_key(|(i, f)| (f.band(), *f, *i))?;
        band = band.max(f.band());
        if !used.contains(&f) {
            used.push(f);
            values.push(doc.fields[i].1.clone());
        }
    }
    Some((band, used, values))
}

/// The literal match of `doc` against the query as typed, else its alias form.
pub fn literal(doc: &AlbumDoc, query: &str) -> Option<Literal> {
    let raw = fold(query);
    let raw_w: Vec<&str> = raw.split(' ').filter(|w| !w.is_empty()).collect();
    let canon = canonical(query);
    let can_w: Vec<&str> = canon.split(' ').filter(|w| !w.is_empty()).collect();
    let a = literal_words(doc, &raw_w).map(|(band, fields, values)| Literal { band, fields, values, via_alias: false });
    let b = if can_w != raw_w {
        literal_words(doc, &can_w).map(|(band, fields, values)| Literal { band, fields, values, via_alias: true })
    } else {
        None
    };
    match (a, b) {
        (Some(a), Some(b)) => Some(if b.band < a.band { b } else { a }),
        (a, b) => a.or(b),
    }
}

/// The library side: the documents and, when the model answered, their vectors and
/// hub radii.
pub struct MeaningIndex {
    pub docs: Vec<AlbumDoc>,
    /// One unit vector per doc, or empty when the embedding was not available.
    vecs: Vec<Vec<f32>>,
    /// Per doc: the mean similarity to its [`HUB_K`] nearest albums. An album that
    /// is close to everything (a "hub") is close to every query too; subtracting
    /// half of this (CSLS) stops it from answering every question.
    hub: Vec<f32>,
    /// The fuzzy build this came from, so a rebuilt library is noticed.
    pub source: std::time::Instant,
}

impl MeaningIndex {
    /// Documents only, no vectors: the literal half works, related is off.
    pub fn literal_only(fuzzy: &FuzzyIndex) -> Self {
        MeaningIndex { docs: build_docs(fuzzy.albums(), fuzzy.songs()), vecs: Vec::new(), hub: Vec::new(), source: fuzzy.built_at }
    }

    pub fn has_vectors(&self) -> bool {
        !self.vecs.is_empty()
    }

    /// Attach the document vectors (one per doc, in order). A count mismatch or a
    /// zero vector leaves the index literal-only rather than mis-aligned.
    pub fn with_vectors(mut self, vecs: Vec<Vec<f32>>) -> Self {
        if vecs.len() != self.docs.len() {
            return self;
        }
        let Some(vecs) = vecs.into_iter().map(|v| unit(&v)).collect::<Option<Vec<_>>>() else {
            return self;
        };
        self.hub = hub_radii(&vecs);
        self.vecs = vecs;
        self
    }
}

fn unit(v: &[f32]) -> Option<Vec<f32>> {
    let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    (n.is_finite() && n > 0.0).then(|| v.iter().map(|x| x / n).collect())
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

fn hub_radii(vecs: &[Vec<f32>]) -> Vec<f32> {
    let step = vecs.len().div_ceil(HUB_SAMPLE).max(1);
    let sample: Vec<usize> = (0..vecs.len()).step_by(step).collect();
    vecs.iter()
        .enumerate()
        .map(|(i, v)| {
            let mut s: Vec<f32> = sample.iter().filter(|&&j| j != i).map(|&j| dot(v, &vecs[j])).collect();
            s.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
            let k = s.len().min(HUB_K);
            if k == 0 {
                0.0
            } else {
                s[..k].iter().sum::<f32>() / k as f32
            }
        })
        .collect()
}

/// What a query was taken to mean: the model's spelled-out descriptors (when it
/// answered) and the query vector.
#[derive(Debug, Clone)]
pub struct QueryMeaning {
    pub expansion: Option<String>,
    pub vec: Vec<f32>,
}

/// The text embedded for a query: the canonical query, then what it was taken to
/// mean.
pub fn query_text(canon: &str, expansion: Option<&str>) -> String {
    match expansion {
        Some(e) if !e.trim().is_empty() => format!("{canon}. {}", e.trim()),
        _ => canon.to_string(),
    }
}

/// The first line of a model answer, trimmed, without a leading list marker or a
/// "Descriptors:" style preamble, capped so a runaway answer cannot bloat a reply.
pub fn clean_expansion(text: &str) -> Option<String> {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    let line = line.trim_start_matches(['-', '*', ' ']);
    let line = match line.split_once(':') {
        Some((head, rest)) if head.split_whitespace().count() <= 2 && !rest.trim().is_empty() => rest.trim(),
        _ => line,
    };
    let capped: String = line.chars().take(300).collect();
    (!capped.is_empty()).then_some(capped)
}

/// How a row matched.
#[derive(Debug, Clone, PartialEq)]
pub enum Match {
    Literal(Literal),
    /// Hub-corrected similarity and its standard score over the library.
    Related { score: f32, z: f32 },
}

/// One ranked album.
#[derive(Debug, Clone)]
pub struct Hit<'a> {
    pub doc: &'a AlbumDoc,
    pub how: Match,
}

impl Hit<'_> {
    /// The human reason: the fields a literal hit matched, with their values; for a
    /// related hit the caller states the expansion once for the whole reply.
    pub fn why(&self) -> String {
        match &self.how {
            Match::Literal(l) => {
                let mut parts: Vec<String> = Vec::new();
                for (f, v) in l.fields.iter().zip(&l.values) {
                    match f {
                        Field::Album => parts.push(f.name().to_string()),
                        _ => parts.push(format!("{} {v}", f.name())),
                    }
                }
                let s = parts.join(", ");
                if l.via_alias { format!("{s} (alias)") } else { s }
            }
            Match::Related { .. } => {
                let tags: Vec<&str> = self
                    .doc
                    .fields
                    .iter()
                    .filter(|(f, _)| matches!(f, Field::Genre | Field::Language | Field::Mood))
                    .map(|(_, v)| v.as_str())
                    .take(3)
                    .collect();
                if tags.is_empty() { "close in meaning".to_string() } else { format!("close in meaning ({})", tags.join(", ")) }
            }
        }
    }
}

/// Rank the library for `query`: every literal hit (best band first, then library
/// order), then up to [`RELATED_MAX`] related hits that are not literal, strongest
/// first. `meaning` is `None` when the model could not be asked; the reply is then
/// literal only.
pub fn rank<'a>(index: &'a MeaningIndex, query: &str, meaning: Option<&QueryMeaning>) -> Vec<Hit<'a>> {
    let mut lit: Vec<(usize, Literal)> =
        index.docs.iter().enumerate().filter_map(|(i, d)| literal(d, query).map(|l| (i, l))).collect();
    lit.sort_by_key(|(i, l)| (l.band, *i));
    lit.truncate(LITERAL_MAX);
    let literal_ids: BTreeSet<usize> = lit.iter().map(|(i, _)| *i).collect();
    let mut out: Vec<Hit<'a>> =
        lit.into_iter().map(|(i, l)| Hit { doc: &index.docs[i], how: Match::Literal(l) }).collect();
    let Some(m) = meaning else { return out };
    if !index.has_vectors() {
        return out;
    }
    let Some(q) = unit(&m.vec) else { return out };
    let scores: Vec<f32> = index.vecs.iter().zip(&index.hub).map(|(v, h)| dot(&q, v) - 0.5 * h).collect();
    let n = scores.len() as f32;
    let mean = scores.iter().sum::<f32>() / n;
    let sd = (scores.iter().map(|s| (s - mean) * (s - mean)).sum::<f32>() / n).sqrt();
    if !(sd > 0.0) {
        return out;
    }
    let bonus = partial_evidence(index, query, m.expansion.as_deref());
    let mut rel: Vec<(usize, f32, f32)> = scores
        .iter()
        .enumerate()
        .filter(|(i, _)| !literal_ids.contains(i))
        .map(|(i, s)| (i, *s, (s - mean) / sd + bonus[i]))
        .filter(|(_, _, z)| *z >= RELATED_Z)
        .collect();
    rel.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal).then(a.0.cmp(&b.0)));
    if let Some(top) = rel.first().map(|r| r.2) {
        rel.retain(|r| r.2 >= top - RELATED_SPAN);
    }
    rel.truncate(RELATED_MAX);
    out.extend(rel.into_iter().map(|(i, score, z)| Hit { doc: &index.docs[i], how: Match::Related { score, z } }));
    out
}

/// Per album, the z bonus from partial literal evidence (see [`RARE_WORD_Z`]).
fn partial_evidence(index: &MeaningIndex, query: &str, expansion: Option<&str>) -> Vec<f32> {
    let n = index.docs.len();
    let mut out = vec![0.0f32; n];
    if n == 0 {
        return out;
    }
    let rare_cap = ((n as f32) * RARE_SHARE).max(1.0) as usize;
    let canon = canonical(query);
    let mut words: Vec<String> = canon.split(' ').filter(|w| w.chars().count() >= 4).map(str::to_string).collect();
    words.dedup();
    let phrases: Vec<Vec<String>> = expansion
        .unwrap_or("")
        .split([',', ';'])
        .map(|p| fold(p).split(' ').filter(|w| !w.is_empty()).map(str::to_string).collect::<Vec<_>>())
        .filter(|p| p.len() >= 2)
        .collect();
    let has_word = |d: &AlbumDoc, q: &str| d.words.iter().any(|(_, ws)| ws.iter().any(|w| word_match(q, w)));
    let has_phrase = |d: &AlbumDoc, p: &[String]| {
        d.words.iter().any(|(_, ws)| ws.windows(p.len()).any(|win| win.iter().zip(p).all(|(a, b)| a == b)))
    };
    for w in &words {
        let hits: Vec<usize> = (0..n).filter(|&i| has_word(&index.docs[i], w)).collect();
        if !hits.is_empty() && hits.len() <= rare_cap {
            for i in hits {
                out[i] += RARE_WORD_Z;
            }
        }
    }
    for p in &phrases {
        let hits: Vec<usize> = (0..n).filter(|&i| has_phrase(&index.docs[i], p)).collect();
        if !hits.is_empty() && hits.len() <= rare_cap {
            for i in hits {
                out[i] += RARE_PHRASE_Z;
            }
        }
    }
    out
}

/// The wire reply of `meaning <query>`: a preamble stating what the query was taken
/// to mean and whether the related tier ran, then one block per album.
pub fn render(hits: &[Hit<'_>], canon: &str, meaning: Option<&QueryMeaning>, related: &str) -> Vec<(String, String)> {
    let mut p: Vec<(String, String)> = vec![("X-Query".into(), canon.to_string())];
    if let Some(e) = meaning.and_then(|m| m.expansion.as_deref()) {
        p.push(("X-Expansion".into(), e.to_string()));
    }
    p.push(("X-Related".into(), related.to_string()));
    for h in hits {
        p.push(("directory".into(), format!("album/{}", h.doc.id)));
        p.push(("Album".into(), h.doc.name.clone()));
        if !h.doc.artist.is_empty() {
            p.push(("Artist".into(), h.doc.artist.clone()));
        }
        if let Some(a) = &h.doc.artist_id {
            p.push(("X-ArtistUri".into(), format!("artist/{a}")));
        }
        match &h.how {
            Match::Literal(_) => p.push(("X-Match".into(), "literal".into())),
            Match::Related { score, z } => {
                p.push(("X-Match".into(), "related".into()));
                p.push(("X-Score".into(), format!("{score:.3} z={z:.1}")));
            }
        }
        p.push(("X-Why".into(), h.why()));
    }
    p
}

/// Bounded memo of what queries meant, keyed by the canonical query, so alias forms
/// and retyping cost one model call. Cleared whole when full: a query cache is not
/// worth an LRU.
#[derive(Default)]
pub struct MeaningCache {
    map: std::sync::Mutex<HashMap<String, Arc<QueryMeaning>>>,
}

/// Entries kept before the memo is cleared.
const CACHE_MAX: usize = 512;

impl MeaningCache {
    pub fn get(&self, canon: &str) -> Option<Arc<QueryMeaning>> {
        self.map.lock().unwrap().get(canon).cloned()
    }

    pub fn put(&self, canon: &str, m: Arc<QueryMeaning>) {
        let mut g = self.map.lock().unwrap();
        if g.len() >= CACHE_MAX {
            g.clear();
        }
        g.insert(canon.to_string(), m);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AlbumId, AlbumTags, ArtistId, SongId};

    fn album(id: &str, name: &str, artist: &str, genre: Option<&str>) -> Album {
        Album {
            id: AlbumId(id.into()),
            name: name.into(),
            artist: artist.into(),
            artist_id: Some(ArtistId(format!("ar-{id}"))),
            year: Some(2020),
            genre: genre.map(str::to_string),
            cover_art: None,
            song_count: 1,
            created: None,
            play_count: None,
            starred: false,
            tags: AlbumTags::default(),
        }
    }

    fn song(album_id: &str, title: &str, artist: &str) -> Song {
        Song {
            id: SongId(format!("s-{album_id}-{title}")),
            title: title.into(),
            album: None,
            album_id: Some(AlbumId(album_id.into())),
            artist: Some(artist.into()),
            track: None,
            duration_secs: None,
            cover_art: None,
            starred: false,
            musicbrainz_id: None,
            disc: None,
            year: None,
            genre: None,
            bitrate: None,
            comment: Some("9B - Energy 2".into()),
            user_rating: None,
            composer: None,
            performer: None,
            artist_id: None,
            bpm: None,
            sampling_rate: None,
            bit_depth: None,
            channel_count: None,
            size: None,
            suffix: None,
            content_type: None,
            created: None,
            play_count: None,
            played: None,
        }
    }

    fn lib() -> Vec<AlbumDoc> {
        let mut cloy = album("cloy", "Crash Landing on You (Original Television Soundtrack)", "Various", Some("Film"));
        cloy.tags.labels = vec!["Stone Music".into()];
        let albums = [
            cloy,
            album("mc", "Minecraft - Volume Alpha", "C418", Some("Score")),
            album("blur", "Parklife", "Blur", Some("Britpop")),
        ];
        let songs = [
            song("cloy", "The Song for My Brother", "남혜승 & 박상희"),
            song("mc", "Sweden", "C418"),
            song("blur", "Girls & Boys", "Blur"),
        ];
        build_docs(albums.iter(), songs.iter())
    }

    #[test]
    fn aliases_are_one_query() {
        assert_eq!(canonical("kdrama"), "korean drama");
        assert_eq!(canonical("K drama"), "korean drama");
        assert_eq!(canonical("k-drama"), "korean drama");
        assert_eq!(canonical("Korean Drama"), "korean drama");
        assert_eq!(canonical("TV Show"), "television show");
        assert_eq!(canonical("best ost"), "best original soundtrack");
        // A word that merely contains an alias is left alone.
        assert_eq!(canonical("ghost"), "ghost");
        assert_eq!(canonical("interstellar"), "interstellar");
    }

    #[test]
    fn literal_reaches_beyond_names() {
        let d = lib();
        let by = |q: &str| -> Vec<&str> { d.iter().filter(|x| literal(x, q).is_some()).map(|x| x.id.as_str()).collect() };
        assert_eq!(by("score"), vec!["mc"], "genre");
        assert_eq!(by("stone music"), vec!["cloy"], "label");
        assert_eq!(by("sweden"), vec!["mc"], "track title");
        assert_eq!(by("korean"), vec!["cloy"], "Hangul credits say Korean");
        assert_eq!(by("soundtr"), vec!["cloy"], "a typed prefix");
        assert_eq!(by("ost"), vec!["cloy"], "the alias form matches literally");
        assert_eq!(by("energy").len(), 3, "comments are metadata too");
        assert!(by("k drama").is_empty(), "no album SAYS drama: that is a related hit");
    }

    #[test]
    fn literal_band_prefers_names_over_tracks_and_comments() {
        let d = lib();
        let mc = d.iter().find(|x| x.id == "mc").unwrap();
        assert_eq!(literal(mc, "minecraft").unwrap().band, 0);
        assert_eq!(literal(mc, "score").unwrap().band, 1);
        assert_eq!(literal(mc, "sweden").unwrap().band, 2);
        assert_eq!(literal(mc, "energy").unwrap().band, 3);
    }

    #[test]
    fn short_words_match_whole_words_only() {
        let d = lib();
        let mc = d.iter().find(|x| x.id == "mc").unwrap();
        // "sw" is two characters: it must not prefix-match "sweden".
        assert!(literal(mc, "sw").is_none());
    }

    #[test]
    fn related_ranks_below_literal_and_excludes_it() {
        let d = lib();
        let n = d.len();
        // Unit axes: doc i points along axis i; the query leans on cloy, then mc.
        let vecs: Vec<Vec<f32>> = (0..n).map(|i| (0..n + 1).map(|j| f32::from(u8::from(i == j))).collect()).collect();
        let index = MeaningIndex { docs: d, vecs: vec![], hub: vec![], source: std::time::Instant::now() }.with_vectors(vecs);
        let cloy = index.docs.iter().position(|x| x.id == "cloy").unwrap();
        let mut q = vec![0.0; n + 1];
        q[cloy] = 1.0;
        let m = QueryMeaning { expansion: Some("korean drama".into()), vec: q };
        // "score" is literal on mc; the vector points at cloy.
        let hits = rank(&index, "score", Some(&m));
        assert_eq!(hits[0].doc.id, "mc");
        assert!(matches!(hits[0].how, Match::Literal(_)));
        assert!(hits.iter().skip(1).all(|h| matches!(h.how, Match::Related { .. })));
        assert!(hits.iter().filter(|h| h.doc.id == "mc").count() == 1, "a literal hit is never repeated as related");
    }

    #[test]
    fn no_model_means_literal_only() {
        let d = lib();
        let index = MeaningIndex { docs: d, vecs: vec![], hub: vec![], source: std::time::Instant::now() };
        let hits = rank(&index, "score", None);
        assert_eq!(hits.len(), 1);
        let pairs = render(&hits, "score", None, "off: no local model");
        assert!(pairs.contains(&("X-Related".into(), "off: no local model".into())));
        assert!(pairs.contains(&("X-Match".into(), "literal".into())));
        assert!(pairs.contains(&("X-Why".into(), "genre Score".into())));
    }

    #[test]
    fn mismatched_vectors_leave_the_index_literal_only() {
        let d = lib();
        let index = MeaningIndex { docs: d, vecs: vec![], hub: vec![], source: std::time::Instant::now() }
            .with_vectors(vec![vec![1.0, 0.0]]);
        assert!(!index.has_vectors());
    }

    #[test]
    fn why_names_the_value_that_matched() {
        let d = lib();
        let mc = d.iter().find(|x| x.id == "mc").unwrap();
        let hit = Hit { doc: mc, how: Match::Literal(literal(mc, "sweden").unwrap()) };
        assert_eq!(hit.why(), "track Sweden");
    }

    #[test]
    fn a_rare_query_word_lifts_the_album_that_carries_it() {
        let d = lib();
        let index = MeaningIndex { docs: d, vecs: vec![], hub: vec![], source: std::time::Instant::now() };
        // "television" is in one album of three: above the 5% share only because the
        // floor is one album, which is the case this guards.
        let b = partial_evidence(&index, "TV show", Some("television show, original soundtrack"));
        let cloy = index.docs.iter().position(|x| x.id == "cloy").unwrap();
        assert_eq!(b[cloy], RARE_WORD_Z, "the word, not the phrase: \"original soundtrack\" is not contiguous in its name");
        assert!(b.iter().enumerate().all(|(i, z)| i == cloy || *z == 0.0));
    }

    #[test]
    fn expansion_is_one_clean_line() {
        assert_eq!(clean_expansion("Descriptors: space, sci-fi\nmore").as_deref(), Some("space, sci-fi"));
        assert_eq!(clean_expansion("- ambient, piano").as_deref(), Some("ambient, piano"));
        assert_eq!(clean_expansion("  \n"), None);
        assert_eq!(query_text("korean drama", Some(" k-drama ")), "korean drama. k-drama");
    }
}
