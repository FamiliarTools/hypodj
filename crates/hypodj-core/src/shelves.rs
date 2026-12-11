//! SHELVES: fixed, system-named readings of data hypodj already holds
//! (`docs/design/smart-lists/README.md`). A shelf has no rule editor and no config;
//! the set is closed and adding a kind means adding a [`ShelfId`] variant here.
//!
//! This module is pure: the handler gathers the inputs (the store's sidecar songs,
//! the saved arcs, the taste lanes) and [`build`] turns them into [`Shelf`]s. The
//! one line of why on every shelf is built from the same values that chose its
//! rows, and anything the inputs cannot decide (a song with no album id) is never a
//! match: it counts in [`Shelf::left_out`] instead.
//!
//! Build step 1 covers the offline-exact shelves: On this device, Your arcs, and one
//! shelf per taste lane. A lane has no stable id (its place in `TasteLanes.lanes`
//! can move on a rebuild), so its wire token carries the lane's name as a slug and
//! [`resolve`] refuses a token whose name no longer matches the lane at that place.
//!
//! Explore is the one shelf read from the server rather than from local state: the
//! Navidrome playlist Explo rebuilds each week from ListenBrainz "Weekly
//! Exploration". Explo deletes and recreates it on every run, so its id changes
//! weekly and its exact name ([`EXPLORE_PLAYLIST`]) is the only stable handle.

use std::collections::{HashMap, HashSet};

use crate::arc::SavedArc;
use crate::model::{Album, AlbumId, Playlist, Song};
use crate::taste::TasteLanes;

/// A thinner shelf is not rendered ("Your arcs" and the lanes are exempt: two
/// saved arcs are still the two journeys he saved, and a lane is gated upstream).
pub const MIN_SHELF: usize = 3;
/// The most rows one shelf shows.
pub const SHELF_CAP: usize = 40;
/// The exact Navidrome playlist name Explo writes the weekly exploration to.
pub const EXPLORE_PLAYLIST: &str = "Weekly-Exploration";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ShelfId {
    OnDevice,
    Arcs,
    Lane(u8),
    Explore,
}

impl ShelfId {
    /// The bare wire token: "on-device", "arcs", "lane-2".
    pub fn token(self) -> String {
        match self {
            ShelfId::OnDevice => "on-device".to_string(),
            ShelfId::Arcs => "arcs".to_string(),
            ShelfId::Lane(n) => format!("lane-{n}"),
            ShelfId::Explore => "explore".to_string(),
        }
    }
}

/// A parsed `shelf/<token>`: the shelf, and for a lane the name slug the token
/// was minted with (if any), checked against the live lane by [`resolve`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShelfRef {
    pub id: ShelfId,
    pub lane_slug: Option<String>,
}

impl ShelfRef {
    /// "on-device", "arcs", "lane-<n>" or "lane-<n>-<slug>". Anything else is `None`.
    pub fn parse(s: &str) -> Option<ShelfRef> {
        match s {
            "on-device" => return Some(ShelfRef { id: ShelfId::OnDevice, lane_slug: None }),
            "arcs" => return Some(ShelfRef { id: ShelfId::Arcs, lane_slug: None }),
            "explore" => return Some(ShelfRef { id: ShelfId::Explore, lane_slug: None }),
            _ => {}
        }
        let rest = s.strip_prefix("lane-")?;
        let (num, slug) = match rest.split_once('-') {
            Some((n, sl)) => (n, Some(sl)),
            None => (rest, None),
        };
        if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let n: u8 = num.parse().ok()?;
        let lane_slug = match slug {
            Some(sl) if sl.is_empty() => return None,
            Some(sl) => Some(sl.to_string()),
            None => None,
        };
        Some(ShelfRef { id: ShelfId::Lane(n), lane_slug })
    }
}

/// The name slug a lane token carries: lowercase ASCII alphanumerics, every other
/// run folded to one hyphen. Total; an all-symbol name slugs to "lane". A name
/// with any non-ASCII character also carries `-h` plus an FNV-1a hash of the full
/// name, so names the ASCII fold would merge ("J-Pop: 宇多田ヒカル" and "J-Pop:
/// 椎名林檎") keep distinct tokens. Still only `[a-z0-9-]`, so MPD-safe.
pub fn slug(name: &str) -> String {
    let base = ascii_slug(name);
    if name.is_ascii() {
        return base;
    }
    let mut h: u32 = 0x811c_9dc5;
    for b in name.bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    format!("{base}-h{h:08x}")
}

fn ascii_slug(name: &str) -> String {
    let mut out = String::new();
    let mut gap = false;
    for c in name.chars().flat_map(|c| c.to_lowercase()) {
        if c.is_ascii_alphanumeric() {
            if gap && !out.is_empty() {
                out.push('-');
            }
            gap = false;
            out.push(c);
        } else {
            gap = true;
        }
    }
    if out.is_empty() { "lane".to_string() } else { out }
}

#[derive(Clone, Debug)]
pub enum Row {
    Album { album: Album, on_device: bool, why: Option<String> },
    Arc { name: String, tracks: usize, on_disk: usize, summary: String },
    /// A playable song row (Explore lists the week's songs, not their albums).
    Song { song: Song, on_device: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Freshness {
    Live,
    Snapshot { age_secs: u64 },
}

#[derive(Clone, Debug)]
pub struct Shelf {
    pub id: ShelfId,
    /// System-authored; for a lane, `Lane::name()`.
    pub name: String,
    /// Exactly one line, built from the values that chose the rows.
    pub why: String,
    pub rows: Vec<Row>,
    /// Candidates the inputs could not decide: never a match, counted here.
    pub left_out: u32,
    pub as_of: Freshness,
}

impl Shelf {
    /// The full wire token: a lane carries its name slug so a later read can tell
    /// when the lane at that place has changed.
    pub fn token(&self) -> String {
        match self.id {
            ShelfId::Lane(_) => format!("{}-{}", self.id.token(), slug(&self.name)),
            _ => self.id.token(),
        }
    }
}

pub struct ShelfInputs<'a> {
    pub lanes: Option<&'a TasteLanes>,
    pub arcs: &'a [SavedArc],
    /// Every song the offline store holds, read from its sidecars.
    pub stored: &'a [Song],
    /// Epoch seconds, from the caller's clock.
    pub now_unix: u64,
    /// The weekly exploration playlist WITH its songs, if the server has one.
    pub explore: Option<&'a Playlist>,
}

/// The weekly exploration playlist among the server's playlists: the exact name,
/// and when more than one carries it (a run that recreated before deleting), the
/// most recently changed. `None` when there is none, which hides the shelf.
pub fn pick_explore(playlists: &[Playlist]) -> Option<&Playlist> {
    playlists
        .iter()
        .filter(|p| p.name == EXPLORE_PLAYLIST)
        .max_by(|a, b| a.changed.cmp(&b.changed).then_with(|| b.id.0.cmp(&a.id.0)))
}

/// The albums the weekly exploration brought in: every album id with at least one
/// song in the CURRENT playlist. Kept tracks (moved out by Explo's keep step) are
/// not in it, so their albums are not either. No playlist is no exclusion.
pub fn explore_album_ids(explore: Option<&Playlist>) -> HashSet<AlbumId> {
    explore.map(|pl| pl.songs.iter().filter_map(|s| s.album_id.clone()).collect()).unwrap_or_default()
}

/// How many albums to ask the server for so that `page` remain after dropping
/// `excluded`: each excluded id removes at most one album, so this always fills
/// the page in one call (bounded by the server's own 500 cap).
pub fn newest_fetch_size(page: usize, excluded: &HashSet<AlbumId>) -> usize {
    page.saturating_add(excluded.len()).min(500)
}

/// Newest without the exploration: drop every album in `excluded`, keep the
/// server's order, cut to `page`.
pub fn newest_without_explore(albums: Vec<Album>, excluded: &HashSet<AlbumId>, page: usize) -> Vec<Album> {
    albums.into_iter().filter(|a| !excluded.contains(&a.id)).take(page).collect()
}

/// How a shelf read resolved.
#[derive(Debug)]
pub enum Resolved {
    Found(Shelf),
    /// The token names no shelf there is now (bad token, lane gone, shelf too thin).
    Missing,
    /// A lane token whose name no longer matches the lane at that place.
    Moved { asked: String, now: String },
}

/// Every shelf that has enough rows to render, in display order.
pub fn build(inputs: &ShelfInputs<'_>) -> Vec<Shelf> {
    let mut out = Vec::new();
    let on_device = on_device(inputs);
    if on_device.rows.len() >= MIN_SHELF {
        out.push(on_device);
    }
    if !inputs.arcs.is_empty() {
        out.push(arcs(inputs));
    }
    if let Some(s) = explore(inputs) {
        out.push(s);
    }
    if let Some(l) = inputs.lanes {
        for i in 0..l.lanes.len().min(u8::MAX as usize) {
            // A lane is exempt from MIN_SHELF like the arcs: taste already gated it
            // on its own seed count, and a lane that lives on one or two albums
            // (a soundtrack, one band) is still a lane he has.
            let s = lane(inputs, l, i as u8);
            if !s.rows.is_empty() {
                out.push(s);
            }
        }
    }
    out
}

/// One shelf by reference. A lane slug that no longer matches refuses as `Moved`.
pub fn resolve(inputs: &ShelfInputs<'_>, r: &ShelfRef) -> Resolved {
    if let (ShelfId::Lane(n), Some(asked), Some(l)) = (r.id, &r.lane_slug, inputs.lanes) {
        if let Some(lane) = l.lanes.get(n as usize) {
            let now = slug(&lane.name());
            if &now != asked {
                return Resolved::Moved { asked: asked.clone(), now };
            }
        }
    }
    build(inputs).into_iter().find(|s| s.id == r.id).map_or(Resolved::Missing, Resolved::Found)
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// Group songs into album rows by album id, artist then album order, case-blind.
/// A song with no album id cannot name an album row: it is returned as left out.
fn albums_of(songs: &[&Song], held: &HashSet<&str>) -> (Vec<Row>, u32) {
    let mut by_id: HashMap<&AlbumId, (Album, bool)> = HashMap::new();
    let mut left_out = 0u32;
    for s in songs {
        let Some(id) = &s.album_id else {
            left_out += 1;
            continue;
        };
        let on = held.contains(s.id.0.as_str());
        by_id
            .entry(id)
            .and_modify(|(a, d)| {
                a.song_count += 1;
                *d |= on;
            })
            .or_insert_with(|| {
                (
                    Album {
                        tags: Default::default(),
                        id: id.clone(),
                        name: s.album.clone().unwrap_or_else(|| "(no album)".to_string()),
                        artist: s.artist.clone().unwrap_or_default(),
                        artist_id: None,
                        year: s.year,
                        genre: s.genre.clone(),
                        cover_art: s.cover_art.clone(),
                        song_count: 1,
                        created: None,
                        play_count: None,
                        starred: false,
                    },
                    on,
                )
            });
    }
    let mut v: Vec<(Album, bool)> = by_id.into_values().collect();
    v.sort_by(|(a, _), (b, _)| {
        (a.artist.to_lowercase(), a.name.to_lowercase(), &a.id.0)
            .cmp(&(b.artist.to_lowercase(), b.name.to_lowercase(), &b.id.0))
    });
    let rows = v.into_iter().map(|(album, on_device)| Row::Album { album, on_device, why: None }).collect();
    (rows, left_out)
}

fn held_ids<'a>(inputs: &'a ShelfInputs<'_>) -> HashSet<&'a str> {
    inputs.stored.iter().map(|s| s.id.0.as_str()).collect()
}

/// On this device: every album the offline store holds songs of. Not capped - it
/// is the answer to "what can I play with no network", and a partial answer would
/// read as the whole one.
fn on_device(inputs: &ShelfInputs<'_>) -> Shelf {
    let held = held_ids(inputs);
    let songs: Vec<&Song> = inputs.stored.iter().collect();
    let (rows, left_out) = albums_of(&songs, &held);
    Shelf {
        id: ShelfId::OnDevice,
        name: "On this device".to_string(),
        why: format!(
            "plays with no network: {} from {} the offline store holds",
            plural(rows.len(), "album", "albums"),
            plural(inputs.stored.len(), "song", "songs"),
        ),
        rows,
        left_out,
        as_of: Freshness::Live,
    }
}

/// Your arcs: the saved journeys, newest first, each with how many of its kept
/// tracks the store holds.
fn arcs(inputs: &ShelfInputs<'_>) -> Shelf {
    let held = held_ids(inputs);
    let mut arcs: Vec<&SavedArc> = inputs.arcs.iter().collect();
    arcs.sort_by(|a, b| b.saved_unix.cmp(&a.saved_unix).then_with(|| a.name.cmp(&b.name)));
    let rows: Vec<Row> = arcs
        .iter()
        .map(|a| {
            let kept = a.kept_ids();
            Row::Arc {
                name: a.name.clone(),
                tracks: kept.len(),
                on_disk: kept.iter().filter(|id| held.contains(id.as_str())).count(),
                summary: a.summary.lines().next().unwrap_or("").trim().to_string(),
            }
        })
        .collect();
    let names: Vec<&str> = arcs.iter().take(2).map(|a| a.name.as_str()).collect();
    let more = arcs.len().saturating_sub(names.len());
    let why = if more == 0 {
        format!("journeys you saved, replayed as they were: {}", names.join(", "))
    } else {
        format!("journeys you saved, replayed as they were: {}, {more} more", names.join(", "))
    };
    Shelf { id: ShelfId::Arcs, name: "Your arcs".to_string(), why, rows, left_out: 0, as_of: Freshness::Live }
}

/// One taste lane: the albums of its member songs (kept whole in the lanes, so it
/// reads offline), heaviest-played first, capped. A snapshot as old as the lanes.
fn lane(inputs: &ShelfInputs<'_>, lanes: &TasteLanes, i: u8) -> Shelf {
    let l = &lanes.lanes[i as usize];
    let held = held_ids(inputs);
    let songs: Vec<&Song> = l.members.iter().collect();
    let (mut rows, left_out) = albums_of(&songs, &held);
    // Heaviest first: the albums with the most member songs carry the lane.
    rows.sort_by_key(|r| match r {
        Row::Album { album, .. } => std::cmp::Reverse(album.song_count),
        Row::Arc { .. } | Row::Song { .. } => std::cmp::Reverse(0),
    });
    rows.truncate(SHELF_CAP);
    let lead = l.artists.iter().take(2).cloned().collect::<Vec<_>>().join(" and ");
    let why = format!(
        "your starred and most played around {}: {}, {}",
        if lead.is_empty() { "this lane".to_string() } else { lead },
        plural(l.favorites, "favorite", "favorites"),
        plural(l.plays as usize, "play", "plays"),
    );
    Shelf {
        id: ShelfId::Lane(i),
        name: l.name(),
        why,
        rows,
        left_out,
        as_of: Freshness::Snapshot { age_secs: inputs.now_unix.saturating_sub(lanes.built_at) },
    }
}

/// Explore: the songs of the weekly exploration playlist in Explo's order. Not
/// capped (it is one week's list, read whole) and exempt from MIN_SHELF; an empty
/// or absent playlist is no shelf at all.
fn explore(inputs: &ShelfInputs<'_>) -> Option<Shelf> {
    let pl = inputs.explore?;
    if pl.songs.is_empty() {
        return None;
    }
    let held = held_ids(inputs);
    let rows: Vec<Row> = pl
        .songs
        .iter()
        .map(|s| Row::Song { song: s.clone(), on_device: held.contains(s.id.0.as_str()) })
        .collect();
    let when = pl.changed.as_deref().and_then(|c| c.get(..10)).filter(|d| d.len() == 10);
    let why = match when {
        Some(d) => format!(
            "ListenBrainz weekly exploration from your listening: {}, refreshed {d}",
            plural(rows.len(), "song", "songs")
        ),
        None => format!("ListenBrainz weekly exploration from your listening: {}", plural(rows.len(), "song", "songs")),
    };
    Some(Shelf { id: ShelfId::Explore, name: "Explore".to_string(), why, rows, left_out: 0, as_of: Freshness::Live })
}

/// "3 days", "5 hours", "12 minutes", "moments": the age a snapshot marker shows.
pub fn human_age(secs: u64) -> String {
    let (n, unit) = match secs {
        s if s >= 86_400 => (s / 86_400, "day"),
        s if s >= 3_600 => (s / 3_600, "hour"),
        s if s >= 60 => (s / 60, "minute"),
        _ => return "moments".to_string(),
    };
    format!("{n} {unit}{}", if n == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arc::ArcTrack;
    use crate::taste::Lane;

    fn song(id: &str, album: Option<&str>, artist: &str) -> Song {
        let mut s: Song = serde_json::from_value(serde_json::json!({"id": id, "title": id})).unwrap();
        s.album_id = album.map(|a| AlbumId(a.to_string()));
        s.album = album.map(|a| format!("Album {a}"));
        s.artist = Some(artist.to_string());
        s
    }

    fn track(id: &str, skipped: bool) -> ArcTrack {
        serde_json::from_value(serde_json::json!({"id": id, "at_unix": 0, "skipped": skipped})).unwrap()
    }

    fn lane_of(members: Vec<Song>, artists: &[&str]) -> Lane {
        Lane {
            centroid: None,
            artists: artists.iter().map(|a| a.to_string()).collect(),
            genre: Some("MPB".to_string()),
            favorites: 2,
            plays: 10,
            weight: 1.0,
            members,
        }
    }

    fn stored() -> Vec<Song> {
        vec![
            song("s1", Some("a1"), "Burial"),
            song("s2", Some("a1"), "Burial"),
            song("s3", Some("a2"), "Grouper"),
            song("s4", Some("a3"), "Jorge Ben"),
            song("s5", None, "Nobody"),
        ]
    }

    #[test]
    fn tokens_round_trip_and_bad_tokens_refuse() {
        assert_eq!(ShelfRef::parse("on-device").unwrap().id, ShelfId::OnDevice);
        assert_eq!(ShelfRef::parse("arcs").unwrap().id, ShelfId::Arcs);
        assert_eq!(ShelfRef::parse("lane-2"), Some(ShelfRef { id: ShelfId::Lane(2), lane_slug: None }));
        assert_eq!(
            ShelfRef::parse("lane-0-mpb-jorge-ben"),
            Some(ShelfRef { id: ShelfId::Lane(0), lane_slug: Some("mpb-jorge-ben".into()) })
        );
        for bad in ["", "lane-", "lane-x", "lane-1-", "lane-999", "new", "Lists", "lane--2"] {
            assert_eq!(ShelfRef::parse(bad), None, "{bad}");
        }
        assert_eq!(slug("MPB: Jorge Ben, Caetano Veloso"), "mpb-jorge-ben-caetano-veloso");
        assert_eq!(slug("!!"), "lane");
    }

    #[test]
    fn on_device_groups_by_album_and_an_id_less_song_is_left_out() {
        let st = stored();
        let i = ShelfInputs { lanes: None, arcs: &[], stored: &st, now_unix: 0, explore: None };
        let s = on_device(&i);
        assert_eq!(s.rows.len(), 3);
        assert_eq!(s.left_out, 1);
        assert_eq!(s.as_of, Freshness::Live);
        let Row::Album { album, on_device, .. } = &s.rows[0] else { panic!() };
        assert_eq!((album.artist.as_str(), album.song_count, *on_device), ("Burial", 2, true));
        assert!(s.why.contains("3 albums"), "{}", s.why);
        assert_eq!(build(&i).len(), 1);
    }

    #[test]
    fn a_thin_on_device_shelf_is_not_rendered() {
        let st = vec![song("s1", Some("a1"), "Burial")];
        let i = ShelfInputs { lanes: None, arcs: &[], stored: &st, now_unix: 0, explore: None };
        assert!(build(&i).is_empty());
        assert!(matches!(resolve(&i, &ShelfRef::parse("on-device").unwrap()), Resolved::Missing));
    }

    #[test]
    fn arcs_count_only_kept_tracks_the_store_holds() {
        let st = stored();
        let arc = SavedArc {
            name: "Warm Room".into(),
            saved_unix: 5,
            summary: "evening, warm -> still\nmore".into(),
            tracks: vec![track("s1", false), track("s3", true), track("zz", false), track("s4", false)],
        };
        let arcs_v = vec![arc];
        let i = ShelfInputs { lanes: None, arcs: &arcs_v, stored: &st, now_unix: 0, explore: None };
        let s = arcs(&i);
        assert_eq!(s.rows.len(), 1);
        let Row::Arc { name, tracks, on_disk, summary } = &s.rows[0] else { panic!() };
        assert_eq!((name.as_str(), *tracks, *on_disk, summary.as_str()), ("Warm Room", 3, 2, "evening, warm -> still"));
        assert!(s.why.contains("Warm Room"));
    }

    #[test]
    fn a_lane_is_a_snapshot_and_a_renamed_lane_refuses() {
        let st = stored();
        let members = vec![
            song("m1", Some("b1"), "Jorge Ben"),
            song("m2", Some("b1"), "Jorge Ben"),
            song("m3", Some("b2"), "Jorge Ben"),
            song("m4", Some("b3"), "Caetano"),
            song("m5", None, "Caetano"),
            song("s4", Some("a3"), "Jorge Ben"),
        ];
        let lanes = TasteLanes {
            lanes: vec![lane_of(members, &["Jorge Ben", "Caetano"])],
            seeds: 6,
            embedded: 0,
            key: 1,
            built_at: 1_000,
        };
        let i = ShelfInputs { lanes: Some(&lanes), arcs: &[], stored: &st, now_unix: 1_000 + 2 * 86_400, explore: None };
        let shelves = build(&i);
        let s = shelves.iter().find(|s| s.id == ShelfId::Lane(0)).unwrap();
        assert_eq!(s.as_of, Freshness::Snapshot { age_secs: 2 * 86_400 });
        assert_eq!(human_age(2 * 86_400), "2 days");
        assert_eq!(s.left_out, 1);
        assert_eq!(s.rows.len(), 4);
        let Row::Album { album, .. } = &s.rows[0] else { panic!() };
        assert_eq!(album.id.0, "b1");
        let on: Vec<bool> = s.rows.iter().map(|r| matches!(r, Row::Album { on_device: true, .. })).collect();
        assert_eq!(on.iter().filter(|b| **b).count(), 1);
        assert_eq!(s.token(), "lane-0-mpb-jorge-ben-caetano");
        let ok = ShelfRef::parse(&s.token()).unwrap();
        assert!(matches!(resolve(&i, &ok), Resolved::Found(_)));
        let stale = ShelfRef::parse("lane-0-burial").unwrap();
        assert!(matches!(resolve(&i, &stale), Resolved::Moved { .. }));
        assert!(matches!(resolve(&i, &ShelfRef::parse("lane-0").unwrap()), Resolved::Found(_)));
        assert!(matches!(resolve(&i, &ShelfRef::parse("lane-7").unwrap()), Resolved::Missing));
    }
}

#[cfg(test)]
mod explore_tests {
    use super::*;
    use crate::model::PlaylistId;

    fn song(id: &str) -> Song {
        serde_json::from_value(serde_json::json!({"id": id, "title": id})).unwrap()
    }

    fn pl(id: &str, name: &str, changed: Option<&str>, songs: &[&str]) -> Playlist {
        Playlist {
            id: PlaylistId(id.into()),
            name: name.into(),
            song_count: songs.len() as u32,
            songs: songs.iter().map(|s| song(s)).collect(),
            changed: changed.map(str::to_string),
        }
    }

    #[test]
    fn pick_takes_the_exact_name_and_the_newest_change() {
        let list = vec![
            pl("a", "Weekly-Exploration-2026-Week48", Some("2026-11-30T09:00:00Z"), &[]),
            pl("b", "Weekly-Exploration", Some("2026-11-30T09:00:00Z"), &[]),
            pl("c", "Weekly-Exploration", Some("2026-12-07T09:00:00Z"), &[]),
            pl("d", "weekly-exploration", Some("2026-12-08T09:00:00Z"), &[]),
        ];
        assert_eq!(pick_explore(&list).unwrap().id.0, "c");
        assert!(pick_explore(&list[..1]).is_none());
        assert!(pick_explore(&[]).is_none());
    }

    #[test]
    fn explore_lists_songs_in_order_with_a_dated_why_and_hides_when_empty() {
        let stored = vec![song("s2")];
        let p = pl("c", EXPLORE_PLAYLIST, Some("2026-12-07T09:12:00Z"), &["s1", "s2", "s3"]);
        let i = ShelfInputs { lanes: None, arcs: &[], stored: &stored, now_unix: 0, explore: Some(&p) };
        let shelves = build(&i);
        assert_eq!(shelves.len(), 1, "a thin store hides On this device, Explore stays");
        let s = &shelves[0];
        assert_eq!((s.id, s.token().as_str(), s.name.as_str()), (ShelfId::Explore, "explore", "Explore"));
        assert_eq!(s.why, "ListenBrainz weekly exploration from your listening: 3 songs, refreshed 2026-12-07");
        let ids: Vec<(&str, bool)> = s
            .rows
            .iter()
            .map(|r| match r {
                Row::Song { song, on_device } => (song.id.0.as_str(), *on_device),
                _ => panic!("explore rows are songs"),
            })
            .collect();
        assert_eq!(ids, vec![("s1", false), ("s2", true), ("s3", false)]);
        assert!(matches!(resolve(&i, &ShelfRef::parse("explore").unwrap()), Resolved::Found(_)));

        let undated = pl("c", EXPLORE_PLAYLIST, None, &["s1"]);
        let i = ShelfInputs { lanes: None, arcs: &[], stored: &[], now_unix: 0, explore: Some(&undated) };
        assert_eq!(build(&i)[0].why, "ListenBrainz weekly exploration from your listening: 1 song");

        let empty = pl("c", EXPLORE_PLAYLIST, None, &[]);
        for e in [Some(&empty), None] {
            let i = ShelfInputs { lanes: None, arcs: &[], stored: &[], now_unix: 0, explore: e };
            assert!(build(&i).is_empty());
            assert!(matches!(resolve(&i, &ShelfRef::parse("explore").unwrap()), Resolved::Missing));
        }
    }
}

#[cfg(test)]
mod rev51 { use super::*; use crate::taste::Lane;
 fn s(id:&str,album:&str)->Song{ let mut s:Song=serde_json::from_value(serde_json::json!({"id":id,"title":id})).unwrap(); s.album_id=Some(AlbumId(album.to_string())); s }
 fn lane(artist:&str,album:&str)->Lane{ Lane{centroid:None,artists:vec![artist.into()],genre:Some("J-Pop".into()),favorites:1,plays:1,weight:1.0,members:vec![s(album,album)]} }
 #[test] fn rev51_drifted_lane_with_non_ascii_name_is_not_refused(){
  let before=TasteLanes{lanes:vec![lane("宇多田ヒカル","a1")],..Default::default()};
  let i=ShelfInputs{lanes:Some(&before),arcs:&[],stored:&[],now_unix:0, explore: None}; let token=build(&i)[0].token();
  let after=TasteLanes{lanes:vec![lane("椎名林檎","a2")],..Default::default()};
  let i=ShelfInputs{lanes:Some(&after),arcs:&[],stored:&[],now_unix:0, explore: None};
  let r=resolve(&i,&ShelfRef::parse(&token).unwrap()); assert!(matches!(r,Resolved::Moved{..}),"token {token} resolved to {r:?}"); } }

#[cfg(test)]
mod newest_tests {
    use super::*;
    use crate::model::PlaylistId;

    fn song(id: &str) -> Song {
        serde_json::from_value(serde_json::json!({"id": id, "title": id})).unwrap()
    }

    fn pl(songs: Vec<Song>) -> Playlist {
        Playlist { id: PlaylistId("w".into()), name: EXPLORE_PLAYLIST.into(), song_count: songs.len() as u32, songs, changed: None }
    }

    fn song_on(id: &str, album: &str) -> Song {
        Song { album_id: Some(AlbumId(album.into())), ..song(id) }
    }

    fn album(id: &str) -> Album {
        Album {
            id: AlbumId(id.into()),
            name: id.into(),
            artist: "x".into(),
            artist_id: None,
            year: None,
            genre: None,
            cover_art: None,
            song_count: 1,
            created: None,
            play_count: None,
            starred: false,
            tags: Default::default(),
        }
    }

    fn ids(v: &[Album]) -> Vec<&str> {
        v.iter().map(|a| a.id.0.as_str()).collect()
    }

    #[test]
    fn newest_drops_albums_with_a_song_in_the_exploration() {
        let p = pl(vec![song_on("s1", "n2"), song_on("s2", "n2"), song_on("s3", "n4"), song("loose")]);
        let ex = explore_album_ids(Some(&p));
        assert_eq!(ex.len(), 2);
        let got = newest_without_explore(["n1", "n2", "n3", "n4", "n5"].map(album).to_vec(), &ex, 10);
        assert_eq!(ids(&got), ["n1", "n3", "n5"]);
    }

    #[test]
    fn an_absent_playlist_excludes_nothing() {
        let ex = explore_album_ids(None);
        assert!(ex.is_empty());
        assert_eq!(newest_fetch_size(100, &ex), 100);
        let got = newest_without_explore(["n1", "n2"].map(album).to_vec(), &ex, 100);
        assert_eq!(ids(&got), ["n1", "n2"]);
    }

    #[test]
    fn the_page_stays_full_after_exclusion() {
        let p = pl(vec![song_on("s1", "a0"), song_on("s2", "a1"), song_on("s3", "zz")]);
        let ex = explore_album_ids(Some(&p));
        let page = 4;
        let n = newest_fetch_size(page, &ex);
        assert_eq!(n, 7);
        let server: Vec<Album> = (0..n).map(|i| album(&format!("a{i}"))).collect();
        let got = newest_without_explore(server, &ex, page);
        assert_eq!(ids(&got), ["a2", "a3", "a4", "a5"]);
        assert_eq!(newest_fetch_size(499, &ex), 500);
    }
}
