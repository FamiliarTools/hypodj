//! What the `/` jump matches beyond the label it shows.
//!
//! The jump used to compare the query with each row's visible label only. It now
//! also matches a row LITERALLY when every query word is somewhere in the metadata
//! the row already carries (a queue row's album, genre, year, composer, comment; a
//! Find row's credit), or when the daemon's `meaning` verb said the row's album
//! carries it (album tags, label, track titles the row itself does not hold). And it
//! matches a row as RELATED when the daemon placed the row's album close to what
//! the query means (`meaning`, see `hypodj_core::meaning`). Literal rows always come
//! first; related rows are visited after them, strongest first, and render
//! differently, so the eye can tell "it says so" from "it is like that".
//!
//! Everything here is pure: the parse of the `meaning` reply and the per-row
//! classification. The request is debounced by its worker (`worker::meaning_worker`).

use std::collections::HashMap;

/// One album the daemon returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeaningRow {
    pub album_uri: String,
    pub album: String,
    pub artist: String,
    pub artist_uri: Option<String>,
    pub literal: bool,
    pub why: String,
}

/// A parsed `meaning` reply.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MeaningHits {
    /// The canonical form the daemon searched for (`kdrama` -> `korean drama`).
    pub canonical: String,
    /// What the local model took the query to mean, when it answered.
    pub expansion: Option<String>,
    /// `ok`, or why the related half did not run.
    pub related: String,
    pub rows: Vec<MeaningRow>,
}

impl MeaningHits {
    pub fn related_count(&self) -> usize {
        self.rows.iter().filter(|r| !r.literal).count()
    }
}

/// Parse the flat pair list of a `meaning` reply.
pub fn parse(pairs: &[(String, String)]) -> MeaningHits {
    let mut out = MeaningHits::default();
    for (k, v) in pairs {
        match k.as_str() {
            "X-Query" => out.canonical = v.clone(),
            "X-Expansion" => out.expansion = Some(v.clone()),
            "X-Related" => out.related = v.clone(),
            "directory" => out.rows.push(MeaningRow {
                album_uri: v.clone(),
                album: String::new(),
                artist: String::new(),
                artist_uri: None,
                literal: false,
                why: String::new(),
            }),
            _ => {
                let Some(r) = out.rows.last_mut() else { continue };
                match k.as_str() {
                    "Album" => r.album = v.clone(),
                    "Artist" => r.artist = v.clone(),
                    "X-ArtistUri" => r.artist_uri = Some(v.clone()),
                    "X-Match" => r.literal = v == "literal",
                    "X-Why" => r.why = v.clone(),
                    _ => {}
                }
            }
        }
    }
    out
}

/// How a row matched the standing query.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowMatch {
    /// The query is in the row's visible label (the old jump).
    Label,
    /// The query is in the row's metadata, not its label.
    Meta,
    /// Close in meaning; the rank is the daemon's order (0 = strongest).
    Related(usize),
}

impl RowMatch {
    pub fn literal(self) -> bool {
        !matches!(self, RowMatch::Related(_))
    }
}

/// What the classifier knows about one row.
#[derive(Debug, Clone, Default)]
pub struct RowKeys {
    pub label: String,
    /// Metadata the row carries beyond its label, any order.
    pub meta: Vec<String>,
    /// The row's own uri, its album uri and its artist uri, whichever it has.
    pub uris: Vec<String>,
}

fn lower(s: &str) -> String {
    s.to_lowercase()
}

/// Classify every row against `query` and the daemon's answer for it.
pub fn classify(rows: &[RowKeys], query: &str, hits: Option<&MeaningHits>) -> Vec<Option<RowMatch>> {
    let q = lower(query.trim());
    if q.is_empty() {
        return vec![None; rows.len()];
    }
    let words: Vec<&str> = q.split_whitespace().collect();
    // album or artist uri -> (literal, rank)
    let mut by_uri: HashMap<&str, (bool, usize)> = HashMap::new();
    if let Some(h) = hits {
        for (rank, r) in h.rows.iter().enumerate() {
            by_uri.entry(r.album_uri.as_str()).or_insert((r.literal, rank));
            if let Some(a) = &r.artist_uri {
                // An artist row stands for its albums: literal if any of them is.
                let e = by_uri.entry(a.as_str()).or_insert((r.literal, rank));
                e.0 |= r.literal;
            }
        }
    }
    rows.iter()
        .map(|row| {
            if lower(&row.label).contains(&q) {
                return Some(RowMatch::Label);
            }
            let hay = lower(&format!("{} {}", row.label, row.meta.join(" ")));
            if words.iter().all(|w| hay.contains(w)) {
                return Some(RowMatch::Meta);
            }
            let best = row.uris.iter().filter_map(|u| by_uri.get(u.as_str())).min_by_key(|(lit, rank)| (!lit, *rank));
            match best {
                Some((true, _)) => Some(RowMatch::Meta),
                Some((false, rank)) => Some(RowMatch::Related(*rank)),
                None => None,
            }
        })
        .collect()
}

/// The visiting order: literal rows in list order starting at `origin` (wrapping),
/// then related rows strongest first.
pub fn order(classes: &[Option<RowMatch>], origin: usize) -> Vec<usize> {
    let n = classes.len();
    let mut out: Vec<usize> = Vec::new();
    if n == 0 {
        return out;
    }
    for step in 0..n {
        let i = (origin % n + step) % n;
        if classes[i].is_some_and(RowMatch::literal) {
            out.push(i);
        }
    }
    let mut rel: Vec<(usize, usize)> = classes
        .iter()
        .enumerate()
        .filter_map(|(i, c)| match c {
            Some(RowMatch::Related(r)) => Some((*r, i)),
            _ => None,
        })
        .collect();
    rel.sort();
    out.extend(rel.into_iter().map(|(_, i)| i));
    out
}

/// The next (or previous) match from `cursor` in the visiting order of
/// [`order`] (taken from row 0): the one after the cursor's own place when the
/// cursor sits on a match, else the first literal past it in list order, else the
/// first related.
pub fn step(classes: &[Option<RowMatch>], cursor: usize, forward: bool) -> Option<usize> {
    let seq = order(classes, 0);
    if seq.is_empty() {
        return None;
    }
    let len = seq.len();
    if let Some(p) = seq.iter().position(|&i| i == cursor) {
        let next = if forward { (p + 1) % len } else { (p + len - 1) % len };
        return Some(seq[next]);
    }
    let lits: Vec<usize> = seq.iter().copied().filter(|&i| classes[i].is_some_and(RowMatch::literal)).collect();
    if !lits.is_empty() {
        let pick = if forward {
            lits.iter().copied().find(|&i| i > cursor).unwrap_or(lits[0])
        } else {
            lits.iter().rev().copied().find(|&i| i < cursor).unwrap_or(lits[lits.len() - 1])
        };
        return Some(pick);
    }
    Some(seq[0])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(k: &str, v: &str) -> (String, String) {
        (k.into(), v.into())
    }

    fn reply() -> MeaningHits {
        parse(&[
            p("X-Query", "korean drama"),
            p("X-Expansion", "K-drama, Korean television series"),
            p("X-Related", "ok"),
            p("directory", "album/score"),
            p("Album", "Minecraft"),
            p("Artist", "C418"),
            p("X-ArtistUri", "artist/c418"),
            p("X-Match", "literal"),
            p("X-Why", "genre Score"),
            p("directory", "album/cloy"),
            p("Album", "Crash Landing on You"),
            p("X-Match", "related"),
            p("X-Score", "0.1 z=3.0"),
            p("X-Why", "close in meaning (Film, Korean)"),
        ])
    }

    fn row(label: &str, meta: &[&str], uris: &[&str]) -> RowKeys {
        RowKeys {
            label: label.into(),
            meta: meta.iter().map(|s| s.to_string()).collect(),
            uris: uris.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn parses_tiers_and_preamble() {
        let h = reply();
        assert_eq!(h.canonical, "korean drama");
        assert_eq!(h.related, "ok");
        assert_eq!(h.rows.len(), 2);
        assert!(h.rows[0].literal && !h.rows[1].literal);
        assert_eq!(h.rows[1].why, "close in meaning (Film, Korean)");
        assert_eq!(h.related_count(), 1);
    }

    #[test]
    fn literal_before_related_and_label_before_meta() {
        let h = reply();
        let rows = vec![
            row("The Song for My Brother - Nam", &["Crash Landing on You"], &["song/1", "album/cloy"]),
            row("Sweden - C418", &["Minecraft", "Score", "2011"], &["song/2", "album/score"]),
            row("Kdrama Mix", &[], &["song/3"]),
            row("Parklife - Blur", &["Britpop"], &["song/4", "album/blur"]),
        ];
        let c = classify(&rows, "score", None);
        assert_eq!(c, vec![None, Some(RowMatch::Meta), None, None]);
        let c = classify(&rows, "kdrama", Some(&h));
        assert_eq!(c[0], Some(RowMatch::Related(1)));
        assert_eq!(c[2], Some(RowMatch::Label));
        assert_eq!(c[1], Some(RowMatch::Meta), "the daemon called its album literal");
        assert_eq!(order(&c, 0), vec![1, 2, 0], "literal rows in list order first, the related one after");
        assert_eq!(classify(&rows, "britpop", None)[3], Some(RowMatch::Meta), "metadata without the daemon");
    }

    #[test]
    fn step_walks_literals_then_related_and_wraps() {
        let c = vec![Some(RowMatch::Related(0)), Some(RowMatch::Label), None, Some(RowMatch::Meta), Some(RowMatch::Related(1))];
        assert_eq!(step(&c, 1, true), Some(3));
        assert_eq!(step(&c, 3, true), Some(0));
        assert_eq!(step(&c, 0, true), Some(4));
        assert_eq!(step(&c, 4, true), Some(1));
        assert_eq!(step(&c, 1, false), Some(4));
        assert_eq!(step(&c, 2, true), Some(3), "off a match: the next literal in list order");
        assert_eq!(step(&[None, None], 0, true), None);
    }

    #[test]
    fn an_artist_row_matches_through_its_album() {
        let h = reply();
        let c = classify(&[row("C418", &[], &["artist/c418"])], "score", Some(&h));
        assert_eq!(c[0], Some(RowMatch::Meta));
    }
}
