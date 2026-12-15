//! The pure half of the search provider: what a typed query MEANS, and how a result
//! is named. No D-Bus, no socket, no clock - the service in main.rs owns those and
//! asks this module what to offer, so every decision here is unit-testable.
//!
//! The provider DECIDES what matches (GNOME only forwards the terms), so the
//! synonyms live here. Transport phrasing is not re-invented: it goes through
//! `hypodj_client::route::route`, the same router the `dj` CLI and the dj-gui `:`
//! line use, so "next song" means one thing on every surface. Only the reversible
//! transport verbs are run straight from the search box; an open-ended phrase is
//! offered as "Ask the DJ", which opens `djc <phrase>` in a terminal where the plan is
//! echoed and confirmed before anything is armed.

use hypodj_client::route::{route, Action};

/// Words that address hypodj itself. A query starting with one is explicitly for
/// us, which is what licenses the open-ended "Ask the DJ" row - without it every
/// Activities search would grow an ask row nobody wanted.
const TRIGGERS: &[&str] = &["hypodj", "dj", "music"];

/// How far a louder/quieter nudge moves the level, matching the TUI knob detent
/// doubled (one Activities search is a coarser gesture than a scroll tick).
pub const VOLUME_STEP: i32 = 10;

/// Below this many characters a library query is noise (every album has an "a").
const MIN_LIBRARY_QUERY: usize = 3;

/// One result row, before it is an id on the bus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hit {
    /// A reversible transport line, run as-is on activation.
    Command(String),
    /// A relative volume nudge, resolved against the live level on activation.
    Volume(i32),
    /// A library item (artist/album/song/station uri): enqueued and played on
    /// activation. `uri` is the daemon's, verbatim; `approx` marks a "did you mean" hit.
    Library { uri: String, name: String, detail: String, approx: bool },
    /// An open-ended phrase: opens `dj <phrase>`, where it is announced; never armed here.
    Ask(String),
}

/// What the query parsed to before any library lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parsed {
    /// Deterministic rows, already decided.
    pub hits: Vec<Hit>,
    /// The phrase to look up in the library, when it is worth a round trip.
    pub library_query: Option<String>,
}

/// The transport lines safe to run from a search box: each is undone by another
/// keystroke (play/pause/next/previous/volume). `stop` drops the position, but so
/// does the media key; `clear`, plans and anything NL never come through here.
fn is_reversible(cmd: &str) -> bool {
    matches!(cmd, "play" | "pause" | "pause 0" | "stop" | "next" | "previous")
        || cmd.strip_prefix("setvol ").is_some_and(|n| n.parse::<u32>().is_ok_and(|n| n <= 100))
}

/// Single-word verbs offered while still being typed ("nex" -> next). Only the
/// unambiguous transport words, so a prefix never lands on the wrong one.
const PREFIX_VERBS: &[(&str, &str)] = &[
    ("next", "next"),
    ("skip", "next"),
    ("previous", "previous"),
    ("pause", "pause"),
    ("resume", "pause 0"),
    ("louder", "+"),
    ("quieter", "-"),
];

fn volume_phrase(words: &[&str]) -> Option<i32> {
    match words {
        ["louder"] | ["volume", "up"] | ["vol", "up"] | ["turn", "it", "up"] | ["turn", "up"] => {
            Some(VOLUME_STEP)
        }
        ["quieter"] | ["softer"] | ["volume", "down"] | ["vol", "down"] | ["turn", "it", "down"]
        | ["turn", "down"] => Some(-VOLUME_STEP),
        _ => None,
    }
}

/// Decide what a query offers. `terms` are GNOME's whitespace-split terms.
pub fn parse(terms: &[String]) -> Parsed {
    let lowered: Vec<String> = terms.iter().map(|t| t.to_lowercase()).collect();
    let mut words: Vec<&str> = lowered.iter().map(String::as_str).filter(|w| !w.is_empty()).collect();
    let triggered = words.first().is_some_and(|w| TRIGGERS.contains(w));
    if triggered {
        words.remove(0);
    }
    if words.is_empty() {
        return Parsed { hits: Vec::new(), library_query: None };
    }

    if let Some(d) = volume_phrase(&words) {
        return Parsed { hits: vec![Hit::Volume(d)], library_query: None };
    }
    let owned: Vec<String> = words.iter().map(|w| w.to_string()).collect();
    if let Action::Command(cmd) = route(&owned) {
        if is_reversible(&cmd) {
            return Parsed { hits: vec![Hit::Command(cmd)], library_query: None };
        }
    }

    let mut hits = Vec::new();
    if let [w] = words.as_slice() {
        if w.len() >= 3 {
            for (verb, cmd) in PREFIX_VERBS {
                if verb.starts_with(w) && verb != w {
                    hits.push(match *cmd {
                        "+" => Hit::Volume(VOLUME_STEP),
                        "-" => Hit::Volume(-VOLUME_STEP),
                        c => Hit::Command(c.to_string()),
                    });
                    break;
                }
            }
        }
    }
    // The phrase as the user typed it (original case), minus the trigger word.
    let phrase = terms
        .iter()
        .filter(|t| !t.is_empty())
        .skip(usize::from(triggered))
        .cloned()
        .collect::<Vec<_>>()
        .join(" ");
    if triggered {
        hits.insert(0, Hit::Ask(phrase.clone()));
    }
    // "play radiohead" looks up "radiohead": the verb is the activation, not the name.
    let lookup = match phrase.split_once(' ') {
        Some((first, rest)) if first.eq_ignore_ascii_case("play") => rest.trim().to_string(),
        _ => phrase,
    };
    let library_query = (lookup.chars().count() >= MIN_LIBRARY_QUERY).then_some(lookup);
    Parsed { hits, library_query }
}

/// Escape one id field so a tab (the separator) or backslash inside it survives:
/// a station name is the user's and may contain either.
fn esc(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\t', "\\t")
}

/// Inverse of [`esc`].
fn unesc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('t') => out.push('\t'),
                Some(o) => out.push(o),
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// The result id on the bus: tab-separated, every free-text field escaped, so the
/// encoding is lossless and the uri activation sends is exactly the daemon's.
pub fn id_of(hit: &Hit) -> String {
    match hit {
        Hit::Command(c) => format!("cmd\t{}", esc(c)),
        Hit::Volume(d) => format!("vol\t{d}"),
        Hit::Library { uri, name, detail, approx } => format!(
            "uri\t{}\t{}\t{}\t{}",
            esc(uri),
            esc(name),
            esc(detail),
            u8::from(*approx)
        ),
        Hit::Ask(p) => format!("ask\t{}", esc(p)),
    }
}

/// Inverse of [`id_of`]. An id is self-describing so GetResultMetas and
/// ActivateResult need no cache that a second Shell search could race.
pub fn hit_of(id: &str) -> Option<Hit> {
    let mut parts = id.split('\t').map(unesc);
    let kind = parts.next()?;
    match kind.as_str() {
        "cmd" => parts.next().filter(|c| is_reversible(c)).map(Hit::Command),
        // Only the two nudges this provider emits; a forged id carries nothing else.
        "vol" => parts.next()?.parse::<i32>().ok().filter(|d| d.unsigned_abs() == VOLUME_STEP.unsigned_abs()).map(Hit::Volume),
        "uri" => {
            let uri = parts.next()?;
            let name = parts.next().unwrap_or_default();
            let detail = parts.next().unwrap_or_default();
            let approx = parts.next().as_deref() == Some("1");
            Some(Hit::Library { uri, name, detail, approx })
        }
        "ask" => parts.next().map(Hit::Ask),
        _ => None,
    }
}

/// (name, description, themed icon) for a result row.
pub fn meta_of(hit: &Hit) -> (String, String, &'static str) {
    match hit {
        Hit::Command(c) => {
            let (name, icon) = match c.as_str() {
                "play" => ("Play", "media-playback-start-symbolic"),
                "pause" => ("Pause", "media-playback-pause-symbolic"),
                "pause 0" => ("Resume", "media-playback-start-symbolic"),
                "stop" => ("Stop", "media-playback-stop-symbolic"),
                "next" => ("Next track", "media-skip-forward-symbolic"),
                "previous" => ("Previous track", "media-skip-backward-symbolic"),
                _ => ("", "audio-volume-medium-symbolic"),
            };
            if let Some(n) = c.strip_prefix("setvol ") {
                (format!("Volume {n}%"), "hypodj".into(), "audio-volume-medium-symbolic")
            } else {
                (name.to_string(), "hypodj".into(), icon)
            }
        }
        Hit::Volume(d) if *d > 0 => {
            (format!("Louder (+{d})"), "hypodj".into(), "audio-volume-high-symbolic")
        }
        Hit::Volume(d) => (format!("Quieter ({d})"), "hypodj".into(), "audio-volume-low-symbolic"),
        Hit::Library { uri, name, detail, approx } => {
            let icon = if uri.starts_with("artist/") {
                "avatar-default-symbolic"
            } else if uri.starts_with("album/") {
                "media-optical-symbolic"
            } else if uri.starts_with("station/") {
                "network-wireless-symbolic"
            } else {
                "audio-x-generic-symbolic"
            };
            let kind = uri.split('/').next().unwrap_or_default();
            let mean = if *approx { "did you mean? " } else { "" };
            let desc = if detail.is_empty() {
                format!("hypodj - {mean}play {kind}")
            } else {
                format!("hypodj - {mean}play {kind} - {detail}")
            };
            (name.clone(), desc, icon)
        }
        Hit::Ask(p) => (
            format!("Ask the DJ: {p}"),
            "hypodj - opens the plan and its countdown".into(),
            "audio-x-generic-symbolic",
        ),
    }
}

/// Library rows from a `searchall` answer, read by the SAME
/// `hypodj_client::search::hits` djg and djq render, so the overview offers exactly
/// what the in-app search shows (artists, albums, songs and saved stations), capped so
/// one provider never floods the Shell. Built from the reader's structured fields,
/// never by parsing its display subtitle, and the uri is carried verbatim.
pub fn library_hits(pairs: &[(String, String)], cap: usize) -> Vec<Hit> {
    hypodj_client::search::hits(pairs)
        .into_iter()
        .take(cap)
        .map(|h| Hit::Library {
            uri: h.uri,
            name: h.title,
            // "play station"/"play artist" already say the kind; this is the artist or host.
            detail: h.detail.unwrap_or_default(),
            approx: h.approx,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(q: &str) -> Parsed {
        parse(&q.split_whitespace().map(str::to_string).collect::<Vec<_>>())
    }

    #[test]
    fn transport_phrasing_runs_through_the_shared_router() {
        assert_eq!(p("next song").hits, vec![Hit::Command("next".into())]);
        assert_eq!(p("skip").hits, vec![Hit::Command("next".into())]);
        assert_eq!(p("pause").hits, vec![Hit::Command("pause".into())]);
        assert_eq!(p("resume").hits, vec![Hit::Command("pause 0".into())]);
        assert_eq!(p("vol 30").hits, vec![Hit::Command("setvol 30".into())]);
        assert_eq!(p("dj next").hits, vec![Hit::Command("next".into())], "trigger is stripped");
        assert_eq!(p("Next Song").library_query, None, "a verb is not a library search");
    }

    #[test]
    fn louder_and_quieter_are_relative_nudges() {
        assert_eq!(p("louder").hits, vec![Hit::Volume(VOLUME_STEP)]);
        assert_eq!(p("volume down").hits, vec![Hit::Volume(-VOLUME_STEP)]);
    }

    #[test]
    fn destructive_or_open_ended_lines_never_run_from_the_box() {
        // `clear` routes to an announcement, never a Command; nothing here may arm it.
        assert!(p("clear").hits.iter().all(|h| !matches!(h, Hit::Command(_))));
        assert_eq!(hit_of("cmd\tclear"), None, "a forged id cannot smuggle a line in");
        assert_eq!(hit_of("cmd\tsetvol 900"), None);
    }

    // Regression (adversarial review F): a forged `vol` id carried any i32 into
    // `now + d` (an overflow panic in debug). Only the two ids this provider
    // emits are accepted, and the arithmetic saturates into 0..=100.
    #[test]
    fn forged_volume_ids_are_refused_and_nudges_saturate() {
        assert_eq!(hit_of(&id_of(&Hit::Volume(VOLUME_STEP))), Some(Hit::Volume(VOLUME_STEP)));
        assert_eq!(hit_of(&id_of(&Hit::Volume(-VOLUME_STEP))), Some(Hit::Volume(-VOLUME_STEP)));
        for forged in ["vol\t2147483647", "vol\t-2147483648", "vol\t0", "vol\t7", "vol\t", "vol"] {
            assert_eq!(hit_of(forged), None, "{forged}");
        }
        assert_eq!(nudged_volume(95, VOLUME_STEP), 100);
        assert_eq!(nudged_volume(3, -VOLUME_STEP), 0);
        assert_eq!(nudged_volume(i32::MAX, i32::MAX), 100);
        assert_eq!(nudged_volume(i32::MIN, i32::MIN), 0);
        assert_eq!(nudged_volume(40, VOLUME_STEP), 50);
    }

    #[test]
    fn a_prefix_offers_the_verb_while_typing() {
        assert_eq!(p("nex").hits, vec![Hit::Command("next".into())]);
        assert_eq!(p("loud").hits, vec![Hit::Volume(VOLUME_STEP)]);
        assert_eq!(p("ne").hits, vec![], "two letters is too little to guess");
    }

    #[test]
    fn a_trigger_word_offers_ask_the_dj_and_keeps_the_typed_case() {
        let got = p("dj something calm for Reading");
        assert_eq!(got.hits, vec![Hit::Ask("something calm for Reading".into())]);
        assert_eq!(got.library_query.as_deref(), Some("something calm for Reading"));
        assert!(p("something calm").hits.is_empty(), "no trigger, no ask row");
        assert_eq!(p("play Radiohead").library_query.as_deref(), Some("Radiohead"));
        assert_eq!(p("dj").hits, vec![], "a bare trigger has nothing to ask");
    }

    #[test]
    fn ids_round_trip() {
        for h in [
            Hit::Command("next".into()),
            Hit::Command("setvol 40".into()),
            Hit::Volume(-10),
            Hit::Library { uri: "album/7".into(), name: "Seed".into(), detail: "Klangstof".into(), approx: false },
            Hit::Ask("play something calmer".into()),
        ] {
            assert_eq!(hit_of(&id_of(&h)), Some(h));
        }
    }

    #[test]
    fn library_hits_rank_artists_then_albums_then_songs() {
        let pairs: Vec<(String, String)> = [
            ("file", "song/1"),
            ("Title", "Everest"),
            ("Artist", "Klangstof"),
            ("directory", "album/7"),
            ("Album", "Seed"),
            ("Artist", "Klangstof"),
            ("directory", "artist/3"),
            ("Artist", "Klangstof"),
            ("directory", "playlist/x"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let got = library_hits(&pairs, 5);
        let uris: Vec<_> = got
            .iter()
            .map(|h| match h {
                Hit::Library { uri, .. } => uri.as_str(),
                _ => "",
            })
            .collect();
        assert_eq!(uris, ["artist/3", "album/7", "song/1"]);
        assert_eq!(
            got[1],
            Hit::Library { uri: "album/7".into(), name: "Seed".into(), detail: "Klangstof".into(), approx: false }
        );
        assert_eq!(library_hits(&pairs, 1).len(), 1, "capped");
    }

    // Regression (w40 review): a tab in a station name was cleaned to a space in the
    // uri, so activation sent a uri the daemon does not know; an approximate station
    // lost its host and an approximate artist its marker; nameless and foreign rows
    // leaked through.
    #[test]
    fn library_ids_are_lossless_and_structured() {
        let pairs: Vec<(String, String)> = [
            ("file", "station/Late\tNight \\ Radio"),
            ("Title", "Late\tNight \\ Radio"),
            ("X-StreamHost", "h.example"),
            ("X-Approximate", "1"),
            ("directory", "artist/4"),
            ("Artist", "Massive Attack"),
            ("X-Approximate", "1"),
            ("directory", "artist/5"),
            ("file", "playlist/x"),
            ("Title", "x"),
            ("file", "station/Bare"),
            ("Title", ""),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let got = library_hits(&pairs, 10);
        assert_eq!(got.len(), 3, "{got:?}");
        let back: Vec<Hit> = got.iter().map(|h| hit_of(&id_of(h)).unwrap()).collect();
        assert_eq!(back, got);
        assert_eq!(
            back[1],
            Hit::Library {
                uri: "station/Late\tNight \\ Radio".into(),
                name: "Late\tNight \\ Radio".into(),
                detail: "h.example".into(),
                approx: true,
            }
        );
        assert_eq!(meta_of(&back[0]).1, "hypodj - did you mean? play artist");
        assert_eq!(meta_of(&back[1]).1, "hypodj - did you mean? play station - h.example");
        assert_eq!(meta_of(&back[2]).0, "Bare");
    }

    // Regression: "nts radio" found two stations in djg and nothing in the overview,
    // because this file's own parser dropped every `station/` row. The frame is the
    // daemon's `station_hit_pairs` shape; both must come back, ids round-trip, and
    // the meta reads as a station.
    #[test]
    fn stations_reach_the_overview() {
        let pairs: Vec<(String, String)> = [
            ("file", "station/NTS Radio Live 1 - London"),
            ("Title", "NTS Radio Live 1 - London"),
            ("X-StreamHost", "stream-relay-geo.ntslive.net"),
            ("file", "station/NTS Radio Live 2 - Los Angeles"),
            ("Title", "NTS Radio Live 2 - Los Angeles"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let got = library_hits(&pairs, 5);
        assert_eq!(got.len(), 2);
        assert_eq!(hit_of(&id_of(&got[1])), Some(got[1].clone()));
        let (name, desc, icon) = meta_of(&got[0]);
        assert_eq!(name, "NTS Radio Live 1 - London");
        assert_eq!(desc, "hypodj - play station - stream-relay-geo.ntslive.net");
        assert_eq!(icon, "network-wireless-symbolic");
    }
}

/// The level a volume nudge lands on from `now`: saturating, then clamped into
/// MPD's 0..=100, so no reported level or delta can overflow or escape the range.
pub fn nudged_volume(now: i32, d: i32) -> i32 {
    now.clamp(0, 100).saturating_add(d).clamp(0, 100)
}
