//! LISTENING ARCS: a session he already listened to, read back as its shape and kept
//! under a name so it can be played again (task brw7b4u, the generalised "Warm Room").
//!
//! There is no second recorder. The heard ledger ([`crate::heard`]) already owns the
//! durable, bounded, spine-safe write path into the state dir (one `O_APPEND` handle,
//! `keep_sessions` retention), so a library track that STARTS sounding writes one
//! `play` row there and a manual early skip writes one `skip` row. This module is the
//! pure read side over those rows plus the small saved-arc file beside them:
//!
//! 1. [`sessions`] - segment the play rows into listening sessions by SILENCE, not by
//!    daemon process: a gap of [`ARC_GAP_SECS`] between two track starts ends one.
//!    A daemon restart mid-evening is not a new mood, and a daemon left up for a week
//!    is not one session.
//! 2. [`summary`] / [`movements`] - the arc itself: time of day, the MOVEMENTS, and
//!    the energy trajectory. A movement is a run of MOOD (measured energy x valence
//!    from the [`crate::intelligence::FeatureStore`], stamped on the play row so the
//!    read-back needs no library round trip) when most of the session was measured,
//!    and a run of one GENRE ("downtempo -> trip-hop -> ambient") when it was not.
//!    The line names which basis it used, and only MEASURED numbers are ever shown:
//!    the genre heuristic's energy would just restate the genre.
//! 3. [`SavedArc`] / [`load_saved`] / [`save_arc`] - a named arc on disk, bounded to
//!    [`MAX_SAVED_ARCS`] entries of at most [`crate::plan::MAX_ENQUEUE`] tracks.
//!
//! REPLAY is not here on purpose. It is one `Action::PlayNow { Selector::Exact }`
//! through `run_action_outcome`, so a replay is journaled and undoable exactly like an
//! agent's plan, and nothing in this module can write to Navidrome: a saved arc is a
//! local file, never a server playlist.

use std::path::Path;

use crate::heard::HeardRow;

/// Silence between two track STARTS that ends a listening session. 45 minutes is
/// longer than any album side or club edit he plays, and shorter than the gap between
/// an evening and the next morning, which is the split he actually described.
pub const ARC_GAP_SECS: u64 = 45 * 60;

/// How many recent sessions `arc` lists by default.
pub const ARC_DEFAULT_LIMIT: usize = 5;

/// The saved-arc file, beside the ledger sessions. Not `.jsonl`, so the ledger's
/// retention sweep can never take it.
pub const ARCS_FILE: &str = "arcs.json";

/// The most arcs kept. A save past this evicts the OLDEST save, so the file is
/// bounded by construction rather than by care.
pub const MAX_SAVED_ARCS: usize = 64;

/// The `arc` verb's forms (see `mpd::parse_arc`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArcCmd {
    /// `arc` / `arc limit <n>`: the recent sessions with their arcs.
    Recent(usize),
    /// `arc save <n> <name>`: name session n (1 = newest) and keep it.
    Save { n: usize, name: String },
    /// `arc saved`: the named arcs.
    Saved,
    /// `arc all`: the named arcs, then the recent sessions (default limit) - the one
    /// read a picker (dj-gui) needs.
    All,
    /// `arc play <name>`: replay a saved arc (or recent session `<n>` when no arc has
    /// that name and it is a number) through the journaled `PlayNow` action.
    Play(String),
    /// `arc forget <name>`: drop a saved arc. Local file only; the sessions it was
    /// saved from stay in the ledger until retention takes them.
    Forget(String),
}

/// One track as it sounded inside a session.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ArcTrack {
    /// The library id (the `<id>` of `song/<id>`).
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub genre: Option<String>,
    /// Energy 0..=100 as the feature seam saw it at play time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub energy_pct: Option<u8>,
    /// Valence 0..=100, only ever stamped when measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valence_pct: Option<u8>,
    /// `energy_pct` came from audio analysis. False on rows older than the flag.
    #[serde(default)]
    pub measured: bool,
    pub at_unix: u64,
    #[serde(default)]
    pub skipped: bool,
    #[serde(default)]
    pub starred: bool,
}

/// One listening session, oldest track first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub tracks: Vec<ArcTrack>,
}

impl Session {
    pub fn start_unix(&self) -> u64 {
        self.tracks.first().map_or(0, |t| t.at_unix)
    }
    pub fn end_unix(&self) -> u64 {
        self.tracks.last().map_or(0, |t| t.at_unix)
    }
    /// What a replay plays: every track he did NOT skip, in order. A skip was a
    /// rejection inside the arc, so putting it back would replay his "no" as a "yes".
    pub fn kept_ids(&self) -> Vec<String> {
        self.tracks.iter().filter(|t| !t.skipped).map(|t| t.id.clone()).collect()
    }
}

fn song_id(uri: Option<&str>) -> Option<String> {
    uri.and_then(|u| u.strip_prefix("song/")).filter(|s| !s.is_empty()).map(str::to_string)
}

/// Segment ledger rows into sessions, oldest first. Pure.
///
/// `play` rows are the tracks; a `skip` row flags the newest earlier play of the same
/// song; a STARRED `mark` row flags it too. Rows of any other kind are ignored, so a
/// ledger written before plays were recorded simply yields no sessions.
pub fn sessions(rows: &[HeardRow]) -> Vec<Session> {
    let mut plays: Vec<ArcTrack> = Vec::new();
    let mut sorted: Vec<&HeardRow> = rows.iter().collect();
    // Stable, so rows sharing a second keep their file order (play before its skip).
    sorted.sort_by_key(|r| r.at_unix);
    for r in sorted {
        let Some(id) = song_id(r.match_uri.as_deref()) else { continue };
        match r.ev.as_str() {
            "play" => plays.push(ArcTrack {
                id,
                artist: r.artist.clone(),
                title: r.title.clone(),
                genre: r.genre.clone(),
                energy_pct: r.energy_pct,
                valence_pct: r.valence_pct,
                measured: r.measured,
                at_unix: r.at_unix,
                skipped: false,
                starred: r.starred,
            }),
            "skip" | "mark" => {
                if r.ev == "mark" && !r.starred {
                    continue;
                }
                if let Some(t) = plays.iter_mut().rev().find(|t| t.id == id) {
                    if r.ev == "skip" {
                        t.skipped = true;
                    } else {
                        t.starred = true;
                    }
                }
            }
            _ => {}
        }
    }
    let mut out: Vec<Session> = Vec::new();
    for t in plays {
        match out.last_mut() {
            Some(s) if t.at_unix.saturating_sub(s.end_unix()) <= ARC_GAP_SECS => s.tracks.push(t),
            _ => out.push(Session { tracks: vec![t] }),
        }
    }
    out
}

/// The time-of-day word for a LOCAL hour.
pub fn time_of_day(hour: u32) -> &'static str {
    match hour {
        5..=11 => "morning",
        12..=16 => "afternoon",
        17..=21 => "evening",
        _ => "night",
    }
}

/// What a session's movements were cut on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Basis {
    /// Measured energy x valence: most of the session was analysed.
    Mood,
    /// Genre tags: too little of the session was measured to read its mood.
    Genre,
}

/// One movement: a run of consecutive tracks sharing a mood (or a genre).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Movement {
    /// The mood words ([`mood_word`]) or the lowercased genre.
    pub label: String,
    pub len: usize,
    /// Mean MEASURED energy 0..=100 over the run's measured tracks.
    pub energy_pct: Option<u8>,
    /// Mean measured valence 0..=100 over the run's measured tracks.
    pub valence_pct: Option<u8>,
    /// Tracks in the run with no measurement (they ride the run they fall in).
    pub unmeasured: usize,
}

fn genre_key(t: &ArcTrack) -> String {
    t.genre
        .as_deref()
        .map(|g| g.trim().to_lowercase())
        .filter(|g| !g.is_empty())
        .unwrap_or_else(|| "unknown genre".to_string())
}

fn mean(vals: impl Iterator<Item = u8>) -> Option<u8> {
    let (sum, n) = vals.fold((0u32, 0u32), |(s, n), v| (s + v as u32, n + 1));
    (n > 0).then(|| ((sum + n / 2) / n) as u8)
}

/// The measured (energy, valence) of a track, or `None` when either is a guess.
fn mood_of(t: &ArcTrack) -> Option<(u8, u8)> {
    if !t.measured {
        return None;
    }
    Some((t.energy_pct?, t.valence_pct?))
}

/// The basis a session reads on: [`Basis::Mood`] when at least half its tracks (and
/// at least two) carry a measured mood, else [`Basis::Genre`]. Pure.
pub fn basis(s: &Session) -> Basis {
    let measured = s.tracks.iter().filter(|t| mood_of(t).is_some()).count();
    if measured >= 2 && measured * 2 >= s.tracks.len() {
        Basis::Mood
    } else {
        Basis::Genre
    }
}

/// The midline of both axes, and how far past it a track must sit to END a run on
/// that axis. The hysteresis keeps a song hovering at 0.50 from cutting the arc into
/// one-track movements.
const MOOD_MID: i16 = 50;
const MOOD_HYSTERESIS: i16 = 6;

/// The quadrant words for (high energy, high valence).
pub fn mood_word(high_energy: bool, high_valence: bool) -> &'static str {
    match (high_energy, high_valence) {
        (true, true) => "bright and lively",
        (true, false) => "intense",
        (false, true) => "warm and calm",
        (false, false) => "dark and still",
    }
}

/// The side of the midline `v` is on, given the side the run is already on: it stays
/// put until `v` is clearly across.
fn side(v: u8, current: Option<bool>) -> bool {
    let d = v as i16 - MOOD_MID;
    match current {
        Some(true) if d > -MOOD_HYSTERESIS => true,
        Some(false) if d < MOOD_HYSTERESIS => false,
        _ => d >= 0,
    }
}

/// The movements of a session, in order, on its [`basis`]. Pure.
pub fn movements(s: &Session) -> Vec<Movement> {
    let finish = |label: String, run: &[&ArcTrack]| {
        let measured: Vec<(u8, u8)> = run.iter().filter_map(|t| mood_of(t)).collect();
        Movement {
            label,
            len: run.len(),
            energy_pct: mean(run.iter().filter(|t| t.measured).filter_map(|t| t.energy_pct)),
            valence_pct: mean(measured.iter().map(|m| m.1)),
            unmeasured: run.iter().filter(|t| !t.measured).count(),
        }
    };
    match basis(s) {
        Basis::Genre => {
            let mut out: Vec<(String, Vec<&ArcTrack>)> = Vec::new();
            for t in &s.tracks {
                let g = genre_key(t);
                match out.last_mut() {
                    Some((lg, run)) if *lg == g => run.push(t),
                    _ => out.push((g, vec![t])),
                }
            }
            out.into_iter().map(|(g, run)| finish(g, &run)).collect()
        }
        Basis::Mood => {
            // (quadrant, run). An unmeasured track rides the run it falls in; one
            // before the first measurement waits and joins the first run.
            let mut out: Vec<((bool, bool), Vec<&ArcTrack>)> = Vec::new();
            let mut waiting: Vec<&ArcTrack> = Vec::new();
            for t in &s.tracks {
                let Some((e, v)) = mood_of(t) else {
                    match out.last_mut() {
                        Some((_, run)) => run.push(t),
                        None => waiting.push(t),
                    }
                    continue;
                };
                let cur = out.last().map(|(q, _)| *q);
                let q = (side(e, cur.map(|c| c.0)), side(v, cur.map(|c| c.1)));
                match out.last_mut() {
                    Some((lq, run)) if *lq == q => run.push(t),
                    _ => {
                        let mut run = std::mem::take(&mut waiting);
                        run.push(t);
                        out.push((q, run));
                    }
                }
            }
            out.into_iter().map(|((he, hv), run)| finish(mood_word(he, hv).to_string(), &run)).collect()
        }
    }
}

/// The MEASURED energy shape over a session: the first third against the last
/// third of its measured tracks. `None` with fewer than two measured. Pure.
pub fn energy_shape(s: &Session) -> Option<String> {
    let e: Vec<u8> = s.tracks.iter().filter(|t| t.measured).filter_map(|t| t.energy_pct).collect();
    if e.len() < 2 {
        return None;
    }
    let third = (e.len() / 3).max(1);
    let open = mean(e[..third].iter().copied())?;
    let close = mean(e[e.len() - third..].iter().copied())?;
    let word = match close as i16 - open as i16 {
        d if d <= -10 => "winding down",
        d if d >= 10 => "lifting",
        _ => "steady",
    };
    Some(format!("energy {:.2} -> {:.2} {word}", open as f32 / 100.0, close as f32 / 100.0))
}

fn human_span(secs: u64) -> String {
    let m = secs / 60;
    if m >= 60 {
        format!("{}h{:02}m", m / 60, m % 60)
    } else {
        format!("{m}m")
    }
}

fn local(at_unix: u64) -> chrono::DateTime<chrono::Local> {
    use chrono::TimeZone;
    chrono::Local
        .timestamp_opt(at_unix as i64, 0)
        .single()
        .unwrap_or_else(|| chrono::Local.timestamp_opt(0, 0).unwrap())
}

/// The one-paragraph arc of a session: when, how long, what it did, and its shape.
/// Pure over the session plus the LOCAL hour of its start (passed in, so tests do not
/// depend on the machine's timezone).
pub fn summary(s: &Session, start_hour: u32, clock: &str) -> String {
    let skipped = s.tracks.iter().filter(|t| t.skipped).count();
    let starred = s.tracks.iter().filter(|t| t.starred).count();
    let mut head = format!(
        "{} {clock}, {}, {} track{}",
        time_of_day(start_hour),
        human_span(s.end_unix().saturating_sub(s.start_unix())),
        s.tracks.len(),
        if s.tracks.len() == 1 { "" } else { "s" }
    );
    let mut extra = Vec::new();
    if skipped > 0 {
        extra.push(format!("{skipped} skipped"));
    }
    if starred > 0 {
        extra.push(format!("{starred} starred"));
    }
    if !extra.is_empty() {
        head.push_str(&format!(" ({})", extra.join(", ")));
    }
    let flow: Vec<String> = movements(s)
        .iter()
        .map(|m| {
            let mut w = format!("{} x{}", m.label, m.len);
            if let Some(e) = m.energy_pct {
                w.push_str(&format!(" e{:.2}", e as f32 / 100.0));
            }
            if let Some(v) = m.valence_pct {
                w.push_str(&format!(" v{:.2}", v as f32 / 100.0));
            }
            w
        })
        .collect();
    let on = match basis(s) {
        Basis::Mood => "mood",
        Basis::Genre => "genre (mood unmeasured)",
    };
    let mut out = format!("{head} | {on}: {}", flow.join(" -> "));
    if let Some(shape) = energy_shape(s) {
        out.push_str(&format!(" | {shape}"));
    }
    out
}

/// The summary with the start hour and clock string taken from the local timezone.
pub fn summary_local(s: &Session) -> String {
    use chrono::Timelike;
    let a = local(s.start_unix());
    let b = local(s.end_unix());
    let clock = format!("{} {}-{}", a.format("%Y-%m-%d"), a.format("%H:%M"), b.format("%H:%M"));
    summary(s, a.hour(), &clock)
}

/// Render the `arc` listing: newest session first, numbered as `arc save <n>` takes
/// them. Pure apart from the local-time formatting.
pub fn render_recent(all: &[Session], limit: usize) -> Vec<String> {
    if all.is_empty() {
        return vec![
            "no listening sessions recorded yet - a session is written as library tracks play".to_string(),
        ];
    }
    let mut out = Vec::new();
    for (i, s) in all.iter().rev().take(limit).enumerate() {
        out.push(format!("[{}] {}", i + 1, summary_local(s)));
    }
    out
}

/// Session `n` in the listing's numbering (1 = newest).
pub fn nth_recent(all: &[Session], n: usize) -> Option<&Session> {
    n.checked_sub(1).and_then(|i| all.iter().rev().nth(i))
}

/// A named, saved arc.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SavedArc {
    pub name: String,
    pub saved_unix: u64,
    /// The arc paragraph as it read when saved.
    pub summary: String,
    pub tracks: Vec<ArcTrack>,
}

impl SavedArc {
    pub fn from_session(name: &str, s: &Session, saved_unix: u64) -> Self {
        let max = crate::plan::MAX_ENQUEUE as usize;
        SavedArc {
            name: name.trim().to_string(),
            saved_unix,
            summary: summary_local(s),
            tracks: s.tracks.iter().take(max).cloned().collect(),
        }
    }
    /// What a replay plays: the unskipped tracks, in order.
    pub fn kept_ids(&self) -> Vec<String> {
        self.tracks.iter().filter(|t| !t.skipped).map(|t| t.id.clone()).collect()
    }
}

/// Insert `arc`, replacing a same-named arc (case-insensitive) and evicting the oldest
/// saves past [`MAX_SAVED_ARCS`]. Pure.
pub fn upsert(mut arcs: Vec<SavedArc>, arc: SavedArc) -> Vec<SavedArc> {
    arcs.retain(|a| !a.name.eq_ignore_ascii_case(&arc.name));
    arcs.push(arc);
    arcs.sort_by_key(|a| a.saved_unix);
    let over = arcs.len().saturating_sub(MAX_SAVED_ARCS);
    arcs.drain(..over);
    arcs
}

/// The recent-session number a play target names: `session <n>` or a bare `<n>`.
/// These forms are RESERVED: no saved arc may take one as its name ([`find`] never
/// resolves one, `arc save` refuses one), so a session row can never replay an arc
/// that happens to be called "1".
pub fn session_target(name: &str) -> Option<usize> {
    let t = name.trim();
    let num = match t.get(..8) {
        Some(head) if head.eq_ignore_ascii_case("session ") => t[8..].trim(),
        _ => t,
    };
    num.parse::<usize>().ok().filter(|n| *n > 0)
}

/// True for a name `arc save` must refuse ([`session_target`]).
pub fn is_reserved_name(name: &str) -> bool {
    session_target(name).is_some() || name.trim().parse::<u64>().is_ok()
}

/// Find a saved arc by name, case-insensitive. A reserved session form never
/// resolves to an arc, even one saved under it before names were reserved.
pub fn find<'a>(arcs: &'a [SavedArc], name: &str) -> Option<&'a SavedArc> {
    if is_reserved_name(name) {
        return None;
    }
    arcs.iter().find(|a| a.name.eq_ignore_ascii_case(name.trim()))
}

/// Read the saved arcs. A missing or unreadable file is an empty list. Sync:
/// `spawn_blocking` territory.
pub fn load_saved(dir: &Path) -> Vec<SavedArc> {
    std::fs::read(dir.join(ARCS_FILE))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// One process-wide lock over every read-merge-write of [`ARCS_FILE`]: two concurrent
/// saves (or a save and a forget) would each read the same old list and the later
/// rename would drop the other's change. A std Mutex is right here - it is only taken
/// on a blocking thread, never across an await. A poisoned lock still serializes; the
/// file itself is atomic.
static SAVE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Save `arc` (upsert + bound) atomically. Sync: `spawn_blocking` territory.
pub fn save_arc(dir: &Path, arc: SavedArc) -> std::io::Result<()> {
    let _guard = SAVE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    std::fs::create_dir_all(dir)?;
    let arcs = upsert(load_saved(dir), arc);
    let bytes = serde_json::to_vec_pretty(&arcs).map_err(std::io::Error::other)?;
    crate::resume::atomic_write_bytes(&dir.join(ARCS_FILE), &bytes)
}

/// Remove the saved arc named `name` (case-insensitive) atomically. `Ok(Some(name))`
/// is the arc's own spelling when one was removed, `Ok(None)` when none had that name
/// (the file is then left untouched). Sync: `spawn_blocking` territory.
pub fn forget_arc(dir: &Path, name: &str) -> std::io::Result<Option<String>> {
    let _guard = SAVE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut arcs = load_saved(dir);
    let Some(i) = arcs.iter().position(|a| a.name.eq_ignore_ascii_case(name.trim())) else {
        return Ok(None);
    };
    let gone = arcs.remove(i).name;
    let bytes = serde_json::to_vec_pretty(&arcs).map_err(std::io::Error::other)?;
    crate::resume::atomic_write_bytes(&dir.join(ARCS_FILE), &bytes)?;
    Ok(Some(gone))
}

/// Render the saved arcs, newest save first.
pub fn render_saved(arcs: &[SavedArc]) -> Vec<String> {
    if arcs.is_empty() {
        return vec!["no saved arcs - name one with: arc save <n> <name>".to_string()];
    }
    arcs.iter()
        .rev()
        .map(|a| format!("{}: {} kept of {} | {}", a.name, a.kept_ids().len(), a.tracks.len(), a.summary))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A play row with MEASURED energy and no measured valence.
    fn play(at: u64, id: &str, genre: &str, e: u8) -> HeardRow {
        HeardRow {
            at_unix: at,
            ev: "play".into(),
            match_uri: Some(format!("song/{id}")),
            title: Some(id.into()),
            genre: Some(genre.into()),
            energy_pct: Some(e),
            measured: true,
            ..Default::default()
        }
    }

    /// A play row with a measured mood.
    fn mood(at: u64, id: &str, e: u8, v: u8) -> HeardRow {
        HeardRow { valence_pct: Some(v), ..play(at, id, "Electronic", e) }
    }

    #[test]
    fn a_measured_session_moves_by_mood_with_hysteresis() {
        let rows = vec![
            HeardRow { measured: false, energy_pct: Some(70), ..play(0, "0", "Pop", 70) },
            mood(1, "1", 70, 70),
            mood(2, "2", 52, 47), // near the midline: stays in the bright run
            mood(3, "3", 30, 70),
            mood(4, "4", 25, 65),
            HeardRow { measured: false, ..play(5, "5", "Ambient", 10) },
            mood(6, "6", 20, 30),
        ];
        let s = &sessions(&rows)[0];
        assert_eq!(basis(s), Basis::Mood);
        let m = movements(s);
        assert_eq!(
            m.iter().map(|m| (m.label.as_str(), m.len, m.unmeasured)).collect::<Vec<_>>(),
            vec![("bright and lively", 3, 1), ("warm and calm", 3, 1), ("dark and still", 1, 0)]
        );
        assert_eq!(m[0].energy_pct, Some(61), "only the measured tracks are averaged");
        let line = summary(s, 20, "x");
        assert!(line.contains("| mood: bright and lively x3 e0.61 v0.59 -> warm and calm x3"), "{line}");
    }

    #[test]
    fn an_unmeasured_session_falls_back_to_genre_and_shows_no_guessed_numbers() {
        let legacy = |at, id: &str, g: &str| HeardRow { measured: false, ..play(at, id, g, 40) };
        let rows = vec![legacy(0, "a", "Jazz"), legacy(1, "b", "Jazz"), mood(2, "c", 80, 80), legacy(3, "d", "Soul")];
        let s = &sessions(&rows)[0];
        assert_eq!(basis(s), Basis::Genre, "one of four measured is not a mood reading");
        let line = summary(s, 9, "x");
        assert!(line.contains("| genre (mood unmeasured): jazz x2 -> electronic x1 e0.80 v0.80 -> soul x1"), "{line}");
        assert!(!line.contains("e0.40"), "a heuristic energy is never shown: {line}");
        assert!(energy_shape(s).is_none());
    }

    fn row(at: u64, ev: &str, id: &str, starred: bool) -> HeardRow {
        HeardRow { at_unix: at, ev: ev.into(), match_uri: Some(format!("song/{id}")), starred, ..Default::default() }
    }

    #[test]
    fn silence_splits_sessions_and_a_restart_does_not() {
        let t0 = 1_700_000_000;
        let rows = vec![
            play(t0, "a", "Downtempo", 50),
            HeardRow { at_unix: t0 + 100, ev: "session".into(), ..Default::default() },
            play(t0 + 240, "b", "Downtempo", 40),
            play(t0 + 240 + ARC_GAP_SECS + 1, "c", "Ambient", 20),
        ];
        let s = sessions(&rows);
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].tracks.len(), 2, "a daemon restart inside the gap is the same session");
        assert_eq!(s[1].tracks[0].id, "c");
    }

    #[test]
    fn skips_and_stars_attach_to_the_latest_play_and_skips_are_not_replayed() {
        let rows = vec![
            play(10, "a", "x", 50),
            play(20, "b", "x", 50),
            row(25, "skip", "b", false),
            row(30, "mark", "a", true),
            row(31, "mark", "b", false),
            play(40, "c", "x", 50),
        ];
        let s = &sessions(&rows)[0];
        assert!(s.tracks[1].skipped);
        assert!(s.tracks[0].starred && !s.tracks[1].starred);
        assert_eq!(s.kept_ids(), vec!["a", "c"]);
    }

    #[test]
    fn movements_and_energy_trace_the_warm_room_shape() {
        let rows = vec![
            play(0, "1", "Downtempo", 60),
            play(1, "2", "downtempo", 56),
            play(2, "3", "Trip-Hop", 45),
            play(3, "4", "Ambient", 20),
            play(4, "5", "Ambient", 16),
            play(5, "6", "Ambient", 14),
        ];
        let s = &sessions(&rows)[0];
        let m = movements(s);
        assert_eq!(basis(s), Basis::Genre, "energy alone is not a mood");
        assert_eq!(
            m.iter().map(|m| (m.label.as_str(), m.len)).collect::<Vec<_>>(),
            vec![("downtempo", 2), ("trip-hop", 1), ("ambient", 3)]
        );
        assert_eq!(m[0].energy_pct, Some(58));
        let line = summary(s, 23, "x");
        assert!(line.starts_with("night x, 0m, 6 tracks"), "{line}");
        assert!(line.contains("genre (mood unmeasured): downtempo x2 e0.58 -> trip-hop x1 e0.45 -> ambient x3 e0.17"), "{line}");
        assert!(line.ends_with("energy 0.58 -> 0.15 winding down"), "{line}");
    }

    #[test]
    fn time_of_day_covers_every_hour() {
        assert_eq!(time_of_day(3), "night");
        assert_eq!(time_of_day(8), "morning");
        assert_eq!(time_of_day(14), "afternoon");
        assert_eq!(time_of_day(20), "evening");
        assert_eq!(time_of_day(23), "night");
    }

    #[test]
    fn nth_recent_counts_from_the_newest() {
        let rows = vec![play(0, "old", "x", 1), play(ARC_GAP_SECS * 3, "new", "x", 1)];
        let s = sessions(&rows);
        assert_eq!(nth_recent(&s, 1).unwrap().tracks[0].id, "new");
        assert_eq!(nth_recent(&s, 2).unwrap().tracks[0].id, "old");
        assert!(nth_recent(&s, 0).is_none() && nth_recent(&s, 3).is_none());
    }

    #[test]
    fn session_forms_are_reserved_and_never_resolve_as_names() {
        assert_eq!(session_target("session 2"), Some(2));
        assert_eq!(session_target("Session 3"), Some(3));
        assert_eq!(session_target("1"), Some(1));
        assert_eq!(session_target("Warm Room"), None);
        assert!(is_reserved_name("0") && is_reserved_name("session 1") && !is_reserved_name("Room 1"));
        let saved = vec![SavedArc { name: "session 1".into(), saved_unix: 0, summary: String::new(), tracks: vec![] }];
        assert!(find(&saved, "session 1").is_none());
    }

    #[test]
    fn upsert_replaces_by_name_and_stays_bounded() {
        let mk = |name: &str, at: u64| SavedArc { name: name.into(), saved_unix: at, summary: String::new(), tracks: vec![] };
        let mut arcs = Vec::new();
        for i in 0..(MAX_SAVED_ARCS as u64 + 5) {
            arcs = upsert(arcs, mk(&format!("a{i}"), i));
        }
        assert_eq!(arcs.len(), MAX_SAVED_ARCS);
        assert_eq!(arcs[0].name, "a5", "the oldest saves go first");
        let arcs = upsert(arcs, mk("A10", 999));
        assert_eq!(arcs.len(), MAX_SAVED_ARCS);
        assert_eq!(find(&arcs, "a10").unwrap().saved_unix, 999);
    }

    #[test]
    fn saved_arcs_round_trip_on_disk() {
        let dir = std::env::temp_dir().join(format!("hypodj-arc-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let s = &sessions(&[play(0, "a", "x", 10), play(5, "b", "x", 10)])[0];
        save_arc(&dir, SavedArc::from_session(" Warm Room ", s, 7)).unwrap();
        let back = load_saved(&dir);
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].name, "Warm Room");
        assert_eq!(back[0].kept_ids(), vec!["a", "b"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn forget_removes_only_the_named_arc() {
        let dir = std::env::temp_dir().join(format!("hypodj-arc-forget-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (i, n) in ["Warm Room", "Bright Morning"].iter().enumerate() {
            let arc = SavedArc { name: n.to_string(), saved_unix: i as u64, summary: String::new(), tracks: vec![] };
            save_arc(&dir, arc).unwrap();
        }
        assert_eq!(forget_arc(&dir, " warm room ").unwrap().as_deref(), Some("Warm Room"));
        assert_eq!(forget_arc(&dir, "warm room").unwrap(), None, "already gone");
        let left = load_saved(&dir);
        assert_eq!(left.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), vec!["Bright Morning"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_saves_of_distinct_names_all_land() {
        let dir = std::env::temp_dir().join(format!("hypodj-arc-race-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let threads: Vec<_> = (0..16)
            .map(|i| {
                let dir = dir.clone();
                std::thread::spawn(move || {
                    let arc = SavedArc { name: format!("arc {i}"), saved_unix: i, summary: String::new(), tracks: vec![] };
                    save_arc(&dir, arc).unwrap();
                })
            })
            .collect();
        threads.into_iter().for_each(|t| t.join().unwrap());
        assert_eq!(load_saved(&dir).len(), 16);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
