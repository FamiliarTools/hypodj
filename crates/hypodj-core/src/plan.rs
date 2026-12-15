//! P2 pure Plan IR + validator + fire predicate.
//!
//! FOUNDATION (P2), built to LAST. This module is PURE: no clock, no timers, no
//! handler, no mpv, no model inference. Every function here operates on OWNED
//! data ([`RawPlan`], [`QueueSnapshot`], [`DjEvent`], [`PlanBounds`] + an injected
//! `now`/`now_civil`), so the whole trusted path ([`validate`] + [`fires`]) is
//! unit-testable with scripted events and fabricated snapshots - never a real
//! clock or a live model.
//!
//! ## Identities, not indices (the headline invariant)
//!
//! Mirrors [`crate::event`]'s "identities, not indices": the RAW IR (what a DSL
//! or an LLM emits) may hold positions and relative selectors, but an ARMED plan
//! ([`Resolved`]) holds ONLY concrete [`QueueId`]/[`AlbumId`]/absolute [`Instant`]
//! anchors - never a mutable index or a relative selector. "Misfire on the wrong
//! track after a queue mutation" is therefore UNREPRESENTABLE post-arm: it rests
//! on a hard raw-vs-armed TYPE split ([`RawPlan`] -> [`validate`] -> [`Resolved`]).
//!
//! A queue mutation between arm and fire is caught at fire time: [`fires`]
//! re-validates the armed [`QueueId`] against the CURRENT snapshot and returns
//! [`Fire::Stale`] (fail loud, never fire on a neighbor) when the target is gone
//! or has already been passed.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use crate::config::FadeConfig;
use crate::event::{DjEvent, DjEventKind, QueueId, QueueSnapshot, TimerId};
use crate::model::{AlbumId, SongId};

/// Absolute cap on an [`Action::Enqueue`] count, independent of any fade knob.
/// Append-only + count-clamped is the ONLY reason the string [`Selector`]s are an
/// acceptable bounded hole in an otherwise fully-bounded IR.
pub const MAX_ENQUEUE: u32 = 100;

/// Longest "in N" delay a [`RawTrigger::SpanElapsed`] may ask for: one day. The span
/// used to clamp to the FADE length cap (`fade.max_dur_secs`, 30 min by default),
/// which was never a design constraint on a timer delay - it was the nearest bound
/// at hand when the trigger landed (5e5e816) - and it silently armed "stop in 40
/// minutes" as 30. A delay is now honored as asked up to this cap and REFUSED past
/// it with [`PlanError::SpanTooLong`], never quietly shortened.
/// The feature timers (`sleep in N`, `winddown in N`, an NL "in N") are held to
/// the SAME cap through [`check_span`]: one bound for every relative timer.
pub const MAX_SPAN_SECS: f64 = 24.0 * 3600.0;

/// Refuse a relative delay past [`MAX_SPAN_SECS`] with the value actually asked.
pub fn check_span(secs: f64) -> Result<(), PlanError> {
    if secs > MAX_SPAN_SECS {
        return Err(PlanError::SpanTooLong { asked_secs: secs });
    }
    Ok(())
}

/// A span in one unit family for a human message: "24 h", "24 h 0.5 s",
/// "1 h 30 min". Both sides of the SpanTooLong message use it, so the cap and
/// the asked value are always comparable and the asked value is never truncated
/// to a coarser unit.
pub fn fmt_span(secs: f64) -> String {
    if !secs.is_finite() {
        return format!("{secs} s");
    }
    let h = (secs / 3600.0).floor();
    let rest = secs - h * 3600.0;
    let m = (rest / 60.0).floor();
    // Round to milliseconds, then trim, so 0.5 reads "0.5" and 7 reads "7".
    let s = ((rest - m * 60.0) * 1000.0).round() / 1000.0;
    let mut parts = Vec::new();
    if h > 0.0 {
        parts.push(format!("{h:.0} h"));
    }
    if m > 0.0 {
        parts.push(format!("{m:.0} min"));
    }
    if s > 0.0 || parts.is_empty() {
        parts.push(format!("{s} s"));
    }
    parts.join(" ")
}

/// The origins the DAEMON stamps on the plans it arms for the convenience
/// sleep/winddown/wake features, so its own single active instance of a feature
/// is identifiable in the registry (replace/cancel/status).
///
/// `RawPlan::origin` is a free, producer-chosen string - a client can send
/// `plan add ... origin sleep` - so these names are NOT a capability and the
/// registry never treats the string alone as one. The single-instance lookups
/// match a registry-side flag (`PendingPlan::reserved`, set only where the
/// daemon itself arms the plan) AND the origin.
pub const ORIGIN_SLEEP: &str = "sleep";
pub const ORIGIN_WINDDOWN: &str = "winddown";
pub const ORIGIN_WAKE: &str = "wake";

fn one() -> u16 {
    1
}

/// A monotonic, never-reused plan identity. Minted by the registry
/// ([`crate::handler`]); a stale cancel/replace can never hit a recycled plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PlanId(pub u64);

/// The RAW, serde-serializable plan an untrusted producer (DSL / LLM) emits.
///
/// Bounded `#[non_exhaustive]` enums so a hallucinated plan cannot express an
/// unsafe op; versioned so the shape can evolve without a breaking change.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RawPlan {
    #[serde(default = "one")]
    pub version: u16,
    pub trigger: RawTrigger,
    pub action: Action,
    #[serde(default)]
    pub once: bool,
    #[serde(default)]
    pub origin: String,
}

/// The RAW trigger: positions + relative selectors + civil time, resolved to a
/// concrete [`Resolved`] anchor by [`validate`].
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum RawTrigger {
    /// Execute immediately at add-time (never a stored edge).
    Immediate,
    /// The `n`-th queue position, counted per [`PosBase`].
    QueuePosition { n: usize, base: PosBase },
    /// The single track right after the current one.
    TrackAfterCurrent,
    /// Fire when `secs` remain on `track`.
    TimeRemaining { track: TrackSel, secs: f64 },
    /// Fire in the gap after `track` when the next track is a different album.
    AlbumBoundary { track: TrackSel },
    /// Fire at an absolute civil (wall-clock) instant.
    WallClock { at: chrono::DateTime<chrono::Utc> },
    /// Fire `secs` from now (a monotonic span).
    SpanElapsed { secs: f64 },
    /// RECURRING: fire at the LOCAL time-of-day `hour:minute` on every day in
    /// `days`, and re-arm for the next occurrence after each fire (the only
    /// trigger that is not single-use; `once` does not apply to it). Each
    /// occurrence is resolved against the system zone at arm time, so a DST
    /// change between two fires moves the UTC instant, never the local time -
    /// see [`next_daily_fire`] for the gap/overlap rule.
    Daily { hour: u8, minute: u8, days: DaySet },
}

impl RawTrigger {
    /// Whether this trigger re-arms after it fires (every other trigger's armed
    /// anchor is single-use and is dropped at selection).
    pub fn is_recurring(&self) -> bool {
        matches!(self, RawTrigger::Daily { .. })
    }
}

/// The weekdays a [`RawTrigger::Daily`] fires on: bit 0 is Monday, bit 6 Sunday.
/// Serialized as the bare bitmask so the wire/persisted shape stays a number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DaySet(pub u8);

const DAY_WORDS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];

impl DaySet {
    pub const EVERY: DaySet = DaySet(0x7f);
    pub const WEEKDAYS: DaySet = DaySet(0x1f);
    pub const WEEKENDS: DaySet = DaySet(0x60);

    pub fn contains(self, wd: chrono::Weekday) -> bool {
        self.0 & (1 << wd.num_days_from_monday()) != 0
    }

    pub fn is_empty(self) -> bool {
        self.0 & 0x7f == 0
    }

    /// Parse the DSL spelling: `daily`, `weekdays`, `weekends`, or a comma list
    /// of three-letter day names (`mon,wed,fri`). `None` for anything else or an
    /// empty set.
    pub fn parse(s: &str) -> Option<DaySet> {
        let s = s.to_ascii_lowercase();
        let set = match s.as_str() {
            "daily" | "everyday" => DaySet::EVERY,
            "weekdays" => DaySet::WEEKDAYS,
            "weekends" => DaySet::WEEKENDS,
            list => {
                let mut bits = 0u8;
                for w in list.split(',') {
                    let i = DAY_WORDS.iter().position(|d| *d == w.trim())?;
                    bits |= 1 << i;
                }
                DaySet(bits)
            }
        };
        (!set.is_empty()).then_some(set)
    }

    /// The canonical DSL spelling, the inverse of [`Self::parse`].
    pub fn word(self) -> String {
        match DaySet(self.0 & 0x7f) {
            DaySet::EVERY => "daily".into(),
            DaySet::WEEKDAYS => "weekdays".into(),
            DaySet::WEEKENDS => "weekends".into(),
            d => (0..7)
                .filter(|i| d.0 & (1 << i) != 0)
                .map(|i| DAY_WORDS[i])
                .collect::<Vec<_>>()
                .join(","),
        }
    }
}

/// PURE. The first instant STRICTLY after `after` at which a daily trigger fires
/// in zone `tz`: the next date (from `after`'s local date, up to 8 days on) whose
/// weekday is in `days`, at local `hour:minute`.
///
/// DST, decided once here so every caller agrees:
/// - a local time that occurs TWICE (the autumn overlap) fires at the EARLIER of
///   the two, once - the later reading of the same date is never revisited
///   because a re-arm always asks for the next occurrence after the fire;
/// - a local time that does NOT exist (the spring gap) fires at the first minute
///   that does exist after it (02:30 in a 02:00 -> 03:00 jump fires at 03:00),
///   so a wake inside the gap is late by the gap, never skipped for the day.
///
/// `None` only for an out-of-range time or an empty day set.
pub fn next_daily_fire<Tz: chrono::TimeZone>(
    tz: &Tz,
    hour: u8,
    minute: u8,
    days: DaySet,
    after: chrono::DateTime<chrono::Utc>,
) -> Option<chrono::DateTime<chrono::Utc>> {
    use chrono::{Datelike, LocalResult};
    if hour > 23 || minute > 59 || days.is_empty() {
        return None;
    }
    let start = after.with_timezone(tz).date_naive();
    for off in 0..=8 {
        let date = start.checked_add_signed(chrono::Duration::days(off))?;
        if !days.contains(date.weekday()) {
            continue;
        }
        let mut naive = date.and_hms_opt(hour.into(), minute.into(), 0)?;
        // Walk forward out of a gap a minute at a time; no real zone has a gap
        // longer than a few hours, and the bound keeps this total.
        let mut inst = None;
        for _ in 0..=24 * 60 {
            match tz.from_local_datetime(&naive) {
                LocalResult::Single(d) => {
                    inst = Some(d);
                    break;
                }
                LocalResult::Ambiguous(early, _) => {
                    inst = Some(early);
                    break;
                }
                LocalResult::None => naive += chrono::Duration::minutes(1),
            }
        }
        let inst = inst?.with_timezone(&chrono::Utc);
        if inst > after {
            return Some(inst);
        }
    }
    None
}

/// Reduce a civil instant to a monotonic deadline on the shared clock. A
/// non-positive delta is already in the past.
fn civil_deadline(
    at: chrono::DateTime<chrono::Utc>,
    now: Instant,
    now_civil: chrono::DateTime<chrono::Utc>,
) -> Result<Instant, PlanError> {
    (at - now_civil).to_std().map(|d| now + d).map_err(|_| PlanError::PastDeadline)
}

/// The re-arm margin: after a recurring plan fires, the next occurrence is
/// sought strictly after `now_civil + REARM_MARGIN`, so a timer that fires a
/// moment EARLY on the civil clock (monotonic vs wall drift) can never resolve
/// the very occurrence it just fired. Any real day set is >= ~23h apart.
pub const REARM_MARGIN: chrono::Duration = chrono::Duration::hours(1);

/// PURE (given the zone). The next armed anchor for a RECURRING trigger after it
/// fired, or `None` for a single-use trigger (which is dropped at selection).
pub fn rearm_in<Tz: chrono::TimeZone>(
    tz: &Tz,
    trigger: &RawTrigger,
    now: Instant,
    now_civil: chrono::DateTime<chrono::Utc>,
) -> Option<Resolved> {
    match trigger {
        RawTrigger::Daily { hour, minute, days } => {
            let at = next_daily_fire(tz, *hour, *minute, *days, now_civil + REARM_MARGIN)?;
            civil_deadline(at, now, now_civil).ok().map(Resolved::OnDeadline)
        }
        _ => None,
    }
}

/// [`rearm_in`] against the system zone (`chrono::Local`, DST-aware).
pub fn rearm(trigger: &RawTrigger, now: Instant, now_civil: chrono::DateTime<chrono::Utc>) -> Option<Resolved> {
    rearm_in(&chrono::Local, trigger, now, now_civil)
}

/// How a [`RawTrigger::QueuePosition`] counts.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PosBase {
    /// `n == 1` is the CURRENT track ("counting current as 1st").
    CurrentIsOne,
    /// `n` is an absolute 1-based queue position.
    Absolute,
}

/// A RAW track selector (raw input only). RENAMED from the spec's `TrackRef` to
/// avoid colliding with [`crate::event::TrackRef`].
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "sel", content = "v", rename_all = "snake_case")]
pub enum TrackSel {
    /// The current track.
    Current,
    /// `n` tracks relative to the current one (may be negative).
    RelToCurrent(i32),
    /// A concrete stable queue id.
    QueueId(u64),
}

/// A bounded plan action. Mirrors the [`crate::handler::FadeIntent`] seam EXACTLY
/// for fades (no arbitrary curve, no Ramp), so nothing here can express an op the
/// startle-safe primitive would refuse.
///
/// ## What "bounded" does and does NOT mean (read before trusting a comment here)
///
/// Bounded means EXPRESSIVE bounds: a producer can only name ops in this enum,
/// numerics are clamped ([`clamp_action`]), and the queue-edit selectors resolve
/// against the live queue at execute time (a no-match is a clean no-op, never a
/// wrong-target edit). That is the guarantee this module actually enforces.
///
/// It is NOT an authorization boundary, and no variant here is gated by the
/// daemon. The `nl` route does announce a translated plan and act only after a
/// countdown anyone may cancel, but that is ONE route: `plan add trigger immediate action
/// clear all` arms and runs the same action with no announcement, the MPD
/// socket has NO authentication of any kind, and the executor re-enters these
/// actions internally on a timer with no client connected. So any process that
/// can open the port can run the destructive ones. Treat the echo
/// ([`crate::echo`]) as a FIDELITY mechanism - "what is armed is what was shown"
/// - not as a permission check.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
// ADJACENTLY tagged (`content = "v"`), like the other enums here with newtype
// variants over a primitive (`SetVolume(u8)`, `Query(String)`): serde cannot
// serialize an INTERNALLY tagged newtype of a non-map, so the persisted plans
// file (`crate::plan_store`) could not write those plans at all.
#[serde(tag = "act", content = "v", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Action {
    Fade(FadeIntentIr),
    Stop,
    Pause,
    SetVolume(u8),
    /// INVARIANT: `Enqueue` is APPEND-ONLY + count-clamped - the only reason the
    /// string [`Selector`]s are an acceptable bounded hole.
    Enqueue { selector: Selector, count: u32 },
    /// A gentle alarm: at the deadline, optionally enqueue `selector` (append-only,
    /// count-clamped), force playback to start from silence, then ramp IN to the
    /// saved comfort level. ONE atomic effect (enqueue -> silence -> play ->
    /// wake ramp), so the ordering cannot be split across independent timers.
    Wake { selector: Option<Selector>, count: u32 },
    /// Remove the entries a [`QueueSelector`] resolves against the LIVE queue. The
    /// selector resolves at EXECUTE time (like [`Action::Enqueue`]'s content
    /// selector), never pre-baked to indices, so a NO-MATCH is a clean no-op -
    /// never a wrong-target delete.
    ///
    /// DESTRUCTIVE, and NOT gated by the daemon (see the [`Action`] note): what
    /// the selector buys is AIM, not authority.
    Remove { sel: QueueSelector },
    /// Move the selected entries to a destination position (order preserved). A
    /// no-match is a clean no-op. The currently-playing entry is tracked by stable
    /// id across the rebuild, so playback never jumps to a neighbour.
    Move { sel: QueueSelector, dest: MoveDest },
    /// Clear part or all of the queue. DESTRUCTIVE, and NOT gated by the daemon
    /// (see the [`Action`] note).
    Clear { scope: ClearScope },
    /// Jump playback to the FIRST entry the selector resolves. A no-match is a
    /// clean no-op (playback is left exactly where it was).
    Play { sel: QueueSelector },
    /// Resolve a LIBRARY [`Selector`] (search3/genre/radio, NOT the live-queue
    /// [`QueueSelector`] that [`Action::Play`] uses), APPEND the resolved songs
    /// (append-only + count-clamped, exactly like [`Action::Enqueue`]), then START
    /// playback on the first newly-appended track. This is the honest "play this
    /// specific library song NOW" operation: enqueue-then-start. Non-destructive
    /// (never deletes); the label resolves to ids at EXECUTE time, never from the
    /// model. Distinct from [`Action::Enqueue`], which stays APPEND-ONLY.
    PlayNow { selector: Selector, count: u32 },
    /// No operation: an off-topic / non-music / non-queue / non-playback request
    /// that maps to NO valid action. Emitting this (honest "no action") is how the
    /// model avoids fabricating a wrong enqueue for a request it cannot express.
    Noop,
    /// Set a playback mode (random/repeat/single/consume) on or off. Executes
    /// through the SAME handler path as the MPD `random`/`repeat`/`single`/
    /// `consume` commands, so NL and the direct verbs cannot diverge. Idempotent,
    /// bounded (a bool), non-destructive.
    SetMode { mode: PlayMode, on: bool },
    /// Lift a held curation exclusion (see [`CurateFilter::is_sticky`]): `Some(f)`
    /// lifts that one filter ("allow remixes again"), `None` lifts every one
    /// ("clear filters"). Touches NO row, the deck or the level - it only widens
    /// what autofill / radio may pick from here on. A filter that is not held is a
    /// clean no-op. Retractable like a mode flag: the journal snapshot carries the
    /// held set.
    Allow { filter: Option<CurateFilter> },
}

/// A playback mode an [`Action::SetMode`] toggles. Mirrors the four MPD mode
/// commands one-to-one.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PlayMode {
    Random,
    Repeat,
    Single,
    Consume,
}

impl PlayMode {
    /// The MPD command word for this mode (also its `plan add` DSL spelling).
    pub fn word(self) -> &'static str {
        match self {
            PlayMode::Random => "random",
            PlayMode::Repeat => "repeat",
            PlayMode::Single => "single",
            PlayMode::Consume => "consume",
        }
    }

    /// Parse the MPD command word back to a mode.
    pub fn from_word(w: &str) -> Option<Self> {
        match w {
            "random" => Some(PlayMode::Random),
            "repeat" => Some(PlayMode::Repeat),
            "single" => Some(PlayMode::Single),
            "consume" => Some(PlayMode::Consume),
            _ => None,
        }
    }
}

/// Which queue entries a queue-edit action targets. Resolved DETERMINISTICALLY
/// against the LIVE queue at EXECUTE time by [`resolve_selector`]. Positions are
/// 1-based (matching the queue the user sees). A no-match resolves to the empty
/// set - the caller treats that as a clean no-op, never a wrong-target edit.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "qsel", content = "v", rename_all = "snake_case")]
#[non_exhaustive]
pub enum QueueSelector {
    /// The 1-based queue position `n`.
    Position(usize),
    /// A 1-based inclusive position range `[start, end]`.
    Range { start: usize, end: usize },
    /// Every entry whose title/artist/album contains this (case-insensitive) query.
    QueryMatch(String),
    /// The currently-playing track.
    Current,
    /// The last `n` entries in the queue.
    Last(usize),
    /// The one entry carrying this STABLE queue id, whatever position it now sits
    /// at. The only selector safe to aim from a reading taken earlier: every
    /// position-based variant is invalidated by `State::trim_spent` draining spent
    /// rows off the FRONT of the queue (and by autofill appending), which shifts
    /// every index while the ids stay put. A gone id resolves to the empty set -
    /// a clean no-op, never the row that inherited the position.
    Qid(u64),
    /// The UPCOMING rows (strictly after the current one, or every row when nothing
    /// is current) that a [`CurateFilter`] matches on structured metadata. Never
    /// the playing row, by construction: a refinement sculpts what is still to
    /// come, it does not yank the music out from under him. Resolves only through
    /// [`resolve_selector_rows`] (it needs fields, not one flattened string);
    /// [`resolve_selector`] has only text and so resolves it to the empty set - a
    /// clean no-op, never a guess.
    Upcoming(CurateFilter),
    /// "Dedupe the queue": every row whose identity (song id, or stream URL)
    /// repeats an EARLIER row's, so the first copy stays. Never the playing row: a
    /// repeat that is playing keeps playing. Two different songs that share a
    /// title, artist and album are NOT duplicates. Resolves only through
    /// [`resolve_selector_rows`]; text alone resolves it to nothing.
    Duplicates,
    /// The rows carrying these STABLE queue ids: an announcement's rows, pinned
    /// when it was announced (`docs/design/announce-then-act.md` section 4), so the
    /// act touches exactly the rows the announcement named and never a row that
    /// arrived since. INTERNAL ONLY: never parsed from the wire, never serialised
    /// (a plan carrying it is never persisted: it is built for an immediate act
    /// and run at once), never offered to a translator.
    #[serde(skip)]
    #[cfg_attr(feature = "schema", schemars(skip))]
    Qids(Vec<u64>),
}

/// A subtractive curation predicate over queue metadata hypodj actually HAS
/// (title, the artist credit string, album id). Anything needing audio content
/// ("no voices", "more motion") is deliberately NOT representable here: those are
/// SELECTORS over the measured feature store ([`Selector::Instrumental`],
/// [`Selector::MoodInstrumental`], [`Selector::Mood`]), never a title guess.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "filter", content = "v", rename_all = "snake_case")]
#[non_exhaustive]
pub enum CurateFilter {
    /// Titles carrying a remix marker (`remix`, `rmx`, `re-mix`, `rework`).
    Remixes,
    /// Titles carrying a live-version marker (`(live`, `[live`, ` - live`).
    Live,
    /// Rows on the current track's album (same album id). Empty with nothing current.
    RestOfAlbum,
    /// Any credit for this artist: lead, co-lead, or featured (artist field or a
    /// `feat.` segment in the title).
    Artist(String),
    /// Only rows where this artist is a LEAD credit (before any feat/ft/with
    /// marker in the artist field); rows that merely feature them stay.
    LeadArtist(String),
}

impl CurateFilter {
    /// Does arming this filter also HOLD it as a session exclusion, so autofill /
    /// radio cannot bring a match straight back? True for every filter that names a
    /// KIND of track. [`CurateFilter::RestOfAlbum`] is relative to whatever is
    /// playing at that instant ("skip the rest of THIS album"), so holding it would
    /// silently ban a record the human never named - it stays one-shot.
    pub fn is_sticky(&self) -> bool {
        !matches!(self, CurateFilter::RestOfAlbum)
    }

    /// The short human label of a held exclusion (status line, outcome text).
    pub fn label(&self) -> String {
        match self {
            CurateFilter::Remixes => "remixes".into(),
            CurateFilter::Live => "live".into(),
            CurateFilter::RestOfAlbum => "this album".into(),
            CurateFilter::Artist(a) => format!("artist \"{a}\""),
            CurateFilter::LeadArtist(a) => format!("lead \"{a}\""),
        }
    }

    /// Case-insensitive identity for the held set, so "no Daft Punk" twice holds
    /// one entry and "allow daft punk" lifts it.
    pub fn same_as(&self, other: &CurateFilter) -> bool {
        let n = |s: &str| s.trim().to_lowercase();
        match (self, other) {
            (CurateFilter::Artist(a), CurateFilter::Artist(b))
            | (CurateFilter::LeadArtist(a), CurateFilter::LeadArtist(b)) => n(a) == n(b),
            (a, b) => a == b,
        }
    }
}

/// PURE. Is a library candidate excluded by ANY held filter? The candidate-side
/// twin of [`curate_matches`]: same predicate, applied to a song autofill / radio
/// is about to pick instead of a row already queued. `RestOfAlbum` is never held
/// (see [`CurateFilter::is_sticky`]) and so never matches here.
pub fn excluded_by(held: &[CurateFilter], title: &str, artist: Option<&str>) -> bool {
    if held.is_empty() {
        return false;
    }
    let row = RowMeta {
        text: String::new(),
        title: title.to_string(),
        artist: artist.map(str::to_string),
        album_id: None,
        key: None,
    };
    held.iter().any(|f| f.is_sticky() && curate_matches(f, &row, None))
}

/// The per-row metadata [`resolve_selector_rows`] reads: `text` is the same
/// flattened search text [`resolve_selector`] uses, the rest are the structured
/// fields a [`CurateFilter`] needs. Taken from ONE queue snapshot.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RowMeta {
    pub text: String,
    pub title: String,
    pub artist: Option<String>,
    pub album_id: Option<String>,
    /// The entry's identity: the library song id, or the stream URL. What
    /// [`QueueSelector::Duplicates`] compares; `None` is never a duplicate.
    pub key: Option<String>,
}

/// Credit markers that separate the lead credit from featured guests, matched on
/// a lowercased string. Order does not matter: the EARLIEST hit splits.
const FEAT_MARKERS: &[&str] = &[
    " feat. ", " feat ", " ft. ", " ft ", " featuring ", " with ", "(feat. ", "(feat ",
    "(ft. ", "(ft ", "(featuring ", "[feat. ", "[feat ", "[ft. ", "(with ",
];

/// Split a lowercased credit at its first feat marker: `(lead, featured)`.
fn split_credit(low: &str) -> (&str, &str) {
    match FEAT_MARKERS.iter().filter_map(|m| low.find(m)).min() {
        Some(i) => (&low[..i], &low[i..]),
        None => (low, ""),
    }
}

/// Whole-word containment: `name` occurs in `hay` with no alphanumeric glued on
/// either side, so "ane" never matches "kanye". Both already lowercased.
fn has_name(hay: &str, name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let mut from = 0;
    while let Some(off) = hay[from..].find(name) {
        let i = from + off;
        let j = i + name.len();
        let before = hay[..i].chars().next_back().is_none_or(|c| !c.is_alphanumeric());
        let after = hay[j..].chars().next().is_none_or(|c| !c.is_alphanumeric());
        if before && after {
            return true;
        }
        from = i + hay[i..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

/// PURE. Does one row match `f`? `cur_album` is the current row's album id (only
/// [`CurateFilter::RestOfAlbum`] reads it).
pub fn curate_matches(f: &CurateFilter, row: &RowMeta, cur_album: Option<&str>) -> bool {
    let title = row.title.to_lowercase();
    let artist = row.artist.as_deref().unwrap_or("").to_lowercase();
    match f {
        CurateFilter::Remixes => ["remix", "rmx", "re-mix", "rework"].iter().any(|m| title.contains(m)),
        CurateFilter::Live => ["(live", "[live", " - live"].iter().any(|m| title.contains(m)),
        CurateFilter::RestOfAlbum => {
            matches!((cur_album, row.album_id.as_deref()), (Some(a), Some(b)) if a == b)
        }
        CurateFilter::Artist(n) => {
            let n = n.trim().to_lowercase();
            has_name(&artist, &n) || has_name(split_credit(&title).1, &n)
        }
        CurateFilter::LeadArtist(n) => has_name(split_credit(&artist).0, &n.trim().to_lowercase()),
    }
}

/// PURE. [`resolve_selector`] over structured rows: identical for every text
/// variant, and the only resolver for [`QueueSelector::Upcoming`], which matches
/// strictly AFTER `current` (every row when nothing is current) - never the
/// playing row.
pub fn resolve_selector_rows(
    sel: &QueueSelector,
    rows: &[RowMeta],
    qids: &[u64],
    current: Option<usize>,
) -> Vec<usize> {
    match sel {
        QueueSelector::Upcoming(f) => {
            let cur_album = current.and_then(|c| rows.get(c)).and_then(|r| r.album_id.as_deref());
            if matches!(f, CurateFilter::RestOfAlbum) && cur_album.is_none() {
                return Vec::new();
            }
            let start = current.map_or(0, |c| c + 1);
            (start..rows.len()).filter(|&i| curate_matches(f, &rows[i], cur_album)).collect()
        }
        QueueSelector::Duplicates => {
            let mut seen = std::collections::HashSet::new();
            (0..rows.len())
                .filter(|&i| match rows[i].key.as_deref() {
                    Some(k) => !seen.insert(k) && Some(i) != current,
                    None => false,
                })
                .collect()
        }
        other => {
            let texts: Vec<String> = rows.iter().map(|r| r.text.clone()).collect();
            resolve_selector(other, &texts, qids, current)
        }
    }
}

/// Where an [`Action::Move`] places the selected entries.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "movedest", content = "v", rename_all = "snake_case")]
#[non_exhaustive]
pub enum MoveDest {
    /// To the 1-based absolute position among the remaining entries.
    Position(usize),
    /// Relative to the current track's position (may be negative: -1 = just before).
    Relative(i32),
}

/// How much an [`Action::Clear`] removes.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "clearscope", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ClearScope {
    /// The whole queue.
    All,
    /// Everything AFTER the current track (keep the current track and its history).
    AfterCurrent,
    /// A 1-based inclusive position range.
    Range { start: usize, end: usize },
}

/// PURE. Resolve a [`QueueSelector`] to a sorted set of 0-based queue indices
/// against a queue described by its per-entry searchable text, per-entry stable
/// queue id, and current index. `texts` and `qids` are parallel, taken from the
/// SAME snapshot of the queue; a shorter `qids` simply makes those rows
/// unaddressable by id (never mis-addressable). A no-match returns an EMPTY vec
/// (the caller treats that as a clean no-op). Unit-testable with fabricated text -
/// no queue, no player.
pub fn resolve_selector(
    sel: &QueueSelector,
    texts: &[String],
    qids: &[u64],
    current: Option<usize>,
) -> Vec<usize> {
    let n = texts.len();
    let idx1 = |p: usize| -> Option<usize> {
        if p >= 1 && p <= n { Some(p - 1) } else { None }
    };
    match sel {
        QueueSelector::Position(p) => idx1(*p).into_iter().collect(),
        QueueSelector::Range { start, end } => {
            let (a, b) = if start <= end { (*start, *end) } else { (*end, *start) };
            (a..=b).filter_map(idx1).collect()
        }
        QueueSelector::QueryMatch(q) => {
            let ql = q.trim().to_lowercase();
            if ql.is_empty() {
                return Vec::new();
            }
            texts
                .iter()
                .enumerate()
                .filter(|(_, t)| t.to_lowercase().contains(&ql))
                .map(|(i, _)| i)
                .collect()
        }
        QueueSelector::Current => current.filter(|c| *c < n).into_iter().collect(),
        QueueSelector::Last(k) => {
            if *k == 0 || n == 0 {
                return Vec::new();
            }
            let k = (*k).min(n);
            (n - k..n).collect()
        }
        QueueSelector::Qid(id) => qids
            .iter()
            .enumerate()
            .filter(|(i, q)| *i < n && **q == *id)
            .map(|(i, _)| i)
            .collect(),
        QueueSelector::Qids(want) => qids
            .iter()
            .enumerate()
            .filter(|(i, q)| *i < n && want.contains(q))
            .map(|(i, _)| i)
            .collect(),
        // Text alone cannot honour a structured filter: resolve to nothing (a clean
        // no-op) rather than approximate. Callers that hold rows use
        // [`resolve_selector_rows`].
        QueueSelector::Upcoming(_) => Vec::new(),
        QueueSelector::Duplicates => Vec::new(),
    }
}

/// A local serde mirror of [`crate::handler::FadeIntent`], plus the duration the
/// bare handler intent leaves implicit. `secs` is CLAMPED to `[min_dur, max_dur]`.
///
/// INVARIANT (the echo cannot lie about loudness): a level-targeting variant
/// carries ONLY `vol` (0..=100). The perceptual dB the envelope actually drives
/// toward is DERIVED from it through the cubic-softvol seam
/// ([`crate::player::mpv_volume_to_db`]) at execute time
/// ([`crate::executor::map_fade`]) - it is never a second, independent field.
/// It used to be one, and because only `vol` reached the echo, a plan a human
/// read as "fade to volume 40" could carry `target_db: -120` and actually fade to
/// silence. Deriving makes that divergence UNREPRESENTABLE rather than merely
/// unlikely: the rendered number IS the driven level.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "dir", rename_all = "snake_case")]
pub enum FadeIntentIr {
    /// Ramp to silence, then stop and restore the pre-fade baseline.
    Out { secs: f64 },
    /// Wake ramp up to the comfort ceiling.
    In { secs: f64 },
    /// Deliberate cue to an explicit level, committing `vol` on completion.
    To { vol: u8, secs: f64 },
    /// Sub-JND wind-down to the configured non-silence floor (`floor_level_db`),
    /// leaving playback running. The floor is read from the LIVE config at spawn
    /// (never baked into the raw plan), so `secs` is the only knob carried here.
    ToFloor { secs: f64 },
}

/// A bounded content selector for [`Action::Enqueue`]. Unimplemented variants
/// return a loud not-yet at EXECUTE time (never silently drop); P4 swaps richer
/// behavior behind the same enum.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "select", content = "v", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Selector {
    Query(String),
    Exact(Vec<SongId>),
    /// A SAVED listening arc by name ([`crate::arc`]), resolved at EXECUTE time from
    /// the local arcs file to its unskipped tracks in order. A name, never an id, so
    /// it is model-safe: an agent can replay an arc it read from `arc saved` without
    /// ever naming a library id, and the replay stays one journaled `Action`.
    Arc(String),
    Similar(SongId),
    /// "More like what is playing." Carries NO id - the MODEL emits this token
    /// (the off-surface-id safety boundary forbids the model naming a library id),
    /// and the daemon fills the seed server-side at EXECUTE time from the current
    /// (or first-queued) song. An honest no-op when nothing is playing/queued.
    SimilarToCurrent,
    Calmer(SongId),
    Genre(String),
    Radio,
    /// The user's starred (favorited) songs, resolved server-side at EXECUTE time
    /// from the live star set. Carries no id, so it is model-safe.
    Starred,
    /// "No vocals" / "instrumental only": songs whose MEASURED P(voice) is below
    /// [`crate::features::VOICE_INSTRUMENTAL_BELOW`], drawn from the feature store
    /// at EXECUTE time. Never guessed from titles or genres: an unanalysed song is
    /// not a candidate, and when none qualify the action fails naming how many
    /// songs are measured. Carries no id, so it is model-safe.
    Instrumental,
    /// A STATION he has not saved, picked for a lane (`None` = the lane of what he is
    /// listening to) by [`crate::beyond`], probed, and tuned in. Only meaningful under
    /// `PlayNow`: the handler appends ONE stream entry and starts it, so the journal
    /// snapshot and undo (remove the row, restore the deck) cover it like any play-now.
    /// Carries no id, so it is model-safe.
    Station(Option<String>),
    /// A NAMED listening need ("waking up music", "end of day", "calm not eerie"):
    /// candidates from around what is playing plus a random spread, ranked by
    /// closeness to the need's [`crate::intelligence::Mood::target`] over the
    /// feature store (measured where analysed, the genre lexicon where not). Also
    /// HOLDS the need for the autofill walk for a while, so the continuation keeps
    /// leaning the same way. Carries no id, so it is model-safe.
    Mood(crate::intelligence::Mood),
    /// A named need with no voices ("coding beats no voices"): [`Selector::Mood`]
    /// ranking over ONLY the songs MEASURED instrumental, like
    /// [`Selector::Instrumental`]. An unanalysed song is never a candidate. Carries
    /// no id, so it is model-safe.
    MoodInstrumental(crate::intelligence::Mood),
    /// "Something I like" / "my usual": songs from his implicit TASTE LANES
    /// ([`crate::taste`]), derived at EXECUTE time from his favorites and play counts
    /// clustered over the measured embeddings. No artist is ever named by the model
    /// or by code; each pick's lane is witnessed in the journal. Carries no id, so it
    /// is model-safe.
    Taste,
}

/// The numeric clamps, sourced from the SAME [`FadeConfig`] knobs the fade
/// primitive normalizes against (one source of truth).
#[derive(Clone, Copy, Debug)]
pub struct PlanBounds {
    pub min_dur: Duration,
    pub max_dur: Duration,
    pub synth_floor_db: f64,
    pub wake_ceiling_db: f64,
    pub max_secs: f64,
    pub max_enqueue: u32,
    pub lead: Duration,
}

impl PlanBounds {
    /// Derive the clamps from the live (already-normalized) fade config.
    pub fn from_fade_config(cfg: &FadeConfig) -> Self {
        Self {
            min_dur: Duration::from_millis(cfg.min_slew_ms),
            max_dur: Duration::from_secs(cfg.max_dur_secs),
            synth_floor_db: cfg.synth_floor_db,
            wake_ceiling_db: cfg.wake_ceiling_db,
            max_secs: cfg.max_dur_secs as f64,
            max_enqueue: MAX_ENQUEUE,
            lead: Duration::from_millis(cfg.min_slew_ms),
        }
    }
}

/// The BOUNDED, concrete, POST-arm resolution: no relative refs, no mutable
/// index. This is the type that makes a wrong-track misfire unrepresentable.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Resolved {
    /// Execute at add-time (the target IS the current track, whose `TrackStart`
    /// already fired), never a stored edge.
    Immediate,
    /// Fire on `TrackStart` of this concrete entry.
    OnTrackStart(QueueId),
    /// Fire on `TrackEnd(last)` when the successor is a different album.
    OnAlbumBoundary { last: QueueId, album: AlbumId },
    /// Fire on the `WallClock` of the timer armed for this absolute deadline.
    OnDeadline(Instant),
    /// Fire on the `WallClock` armed `lead` before `track` ends.
    OnTrackRemaining { track: QueueId, lead: Duration },
}

/// Why a raw plan could not be armed. Maps 1:1 to a fail-loud ACK.
#[derive(Clone, Debug, thiserror::Error, PartialEq)]
pub enum PlanError {
    #[error("target queue slot is gone")]
    Unresolvable,
    #[error("target already played")]
    AlreadyPassed,
    #[error("{field} out of range")]
    OutOfBounds { field: &'static str },
    #[error("no known duration (stream)")]
    NoDuration,
    #[error("no album metadata")]
    NoAlbum,
    #[error("deadline already in the past")]
    PastDeadline,
    #[error("selector not yet supported: {0}")]
    Unsupported(String),
    #[error("bad action for trigger")]
    Untimed,
    #[error("a timer can be at most {} away; {} was asked", fmt_span(MAX_SPAN_SECS), fmt_span(*.asked_secs))]
    SpanTooLong { asked_secs: f64 },
}

/// The pure ARMED plan: concrete data only, NEVER serialized. The RAII
/// [`crate::timer::TimerGuard`] that disarms a deadline plan is held ALONGSIDE
/// this in the registry, not inside it, so this type stays `Clone` + pure.
#[derive(Clone, Debug)]
pub struct ArmedPlan {
    pub id: PlanId,
    pub raw: RawPlan,
    pub resolved: Resolved,
    pub armed_at: Instant,
    pub once: bool,
    /// The timer this plan fires on, when it is a deadline/remaining plan. `None`
    /// until a [`Resolved::OnTrackRemaining`] plan is lazily armed by the executor.
    pub timer_id: Option<TimerId>,
}

/// Whether an armed plan fires on a given event.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fire {
    /// This event is the armed edge and the target is still valid: execute.
    Yes,
    /// Not this edge.
    No,
    /// The target is gone or already passed: fail loud, never fire on a neighbor.
    Stale,
}

/// Clamp every numeric in a raw action into its safe range (never reject). The
/// trigger numerics are clamped inside [`validate`] (they feed [`Resolved`]);
/// this handles the action side, applied by the registry before storing.
pub fn clamp_action(action: &Action, bounds: &PlanBounds) -> Action {
    let clamp_secs = |s: f64| -> f64 {
        let lo = bounds.min_dur.as_secs_f64();
        let hi = bounds.max_dur.as_secs_f64();
        if s.is_finite() {
            s.clamp(lo, hi)
        } else {
            lo
        }
    };
    match action {
        Action::Fade(FadeIntentIr::Out { secs }) => {
            Action::Fade(FadeIntentIr::Out { secs: clamp_secs(*secs) })
        }
        Action::Fade(FadeIntentIr::In { secs }) => {
            Action::Fade(FadeIntentIr::In { secs: clamp_secs(*secs) })
        }
        Action::Fade(FadeIntentIr::To { vol, secs }) => Action::Fade(FadeIntentIr::To {
            vol: clamp_vol(*vol, bounds),
            secs: clamp_secs(*secs),
        }),
        Action::Fade(FadeIntentIr::ToFloor { secs }) => {
            Action::Fade(FadeIntentIr::ToFloor { secs: clamp_secs(*secs) })
        }
        Action::SetVolume(v) => Action::SetVolume((*v).min(100)),
        Action::Enqueue { selector, count } => Action::Enqueue {
            selector: selector.clone(),
            count: (*count).min(bounds.max_enqueue),
        },
        Action::Wake { selector, count } => Action::Wake {
            selector: selector.clone(),
            count: (*count).min(bounds.max_enqueue),
        },
        // PlayNow shares Enqueue's exact bounded-hole justification: a count-clamped
        // string Selector resolved label->id at execute (never an id from the model).
        Action::PlayNow { selector, count } => Action::PlayNow {
            selector: selector.clone(),
            count: (*count).min(bounds.max_enqueue),
        },
        Action::Stop => Action::Stop,
        Action::Pause => Action::Pause,
        // Queue-edit actions carry only a selector/scope/dest that resolves SAFELY
        // at execute time (a huge/absent position simply no-matches), so there is no
        // unbounded numeric to coerce here; pass them through unchanged.
        Action::Remove { .. }
        | Action::Move { .. }
        | Action::Clear { .. }
        | Action::Play { .. }
        | Action::Noop
        | Action::SetMode { .. }
        | Action::Allow { .. } => action.clone(),
    }
}

/// Return a fully-clamped copy of a raw plan (action + trigger numerics), ready
/// to arm. The registry stores THIS, so a hallucinated numeric is coerced once.
pub fn clamp_raw(raw: &RawPlan, bounds: &PlanBounds) -> RawPlan {
    let mut out = raw.clone();
    out.action = clamp_action(&raw.action, bounds);
    match &mut out.trigger {
        RawTrigger::TimeRemaining { secs, .. } => *secs = clamp_secs_field(*secs, bounds),
        RawTrigger::SpanElapsed { secs } => *secs = clamp_span(*secs, bounds),
        _ => {}
    }
    out
}

/// Clamp a fade target volume into `0..=ceiling`, where the ceiling is the mpv
/// volume equivalent of the configured `wake_ceiling_db` (the SAME comfort
/// ceiling the old `target_db` clamp used, expressed in the one field that now
/// carries the level). Clamping the VOLUME rather than a separate dB keeps the
/// echoed number and the driven level in lockstep - clamping the dB alone used
/// to leave `vol` reporting a level the envelope never reached. TOTAL: a
/// non-finite configured ceiling falls back to the full 0..=100 range rather
/// than feeding NaN into a comparison.
fn clamp_vol(vol: u8, bounds: &PlanBounds) -> u8 {
    let ceiling = if bounds.wake_ceiling_db.is_finite() {
        crate::player::db_to_mpv_volume(bounds.wake_ceiling_db).round().clamp(0.0, 100.0) as u8
    } else {
        100
    };
    vol.min(100).min(ceiling)
}

fn clamp_secs_field(s: f64, bounds: &PlanBounds) -> f64 {
    if s.is_finite() {
        s.clamp(0.0, bounds.max_secs)
    } else {
        0.0
    }
}

/// Floor a span at the slew minimum. NO upper clamp: an over-long span is refused
/// in [`validate`] (see [`MAX_SPAN_SECS`]), because shortening a timer the user
/// named is a silent lie about when it fires.
fn clamp_span(s: f64, bounds: &PlanBounds) -> f64 {
    let lo = bounds.min_dur.as_secs_f64();
    if s.is_finite() {
        s.max(lo)
    } else {
        lo
    }
}

/// The cursor index, or `None` when playback is stopped (no current track).
fn cursor_of(snap: &QueueSnapshot) -> Option<usize> {
    snap.current.as_ref().map(|c| c.index)
}

/// Resolve a [`TrackSel`] to a concrete queue id against the snapshot.
fn resolve_track(sel: &TrackSel, snap: &QueueSnapshot) -> Result<QueueId, PlanError> {
    match sel {
        TrackSel::Current => snap
            .current
            .as_ref()
            .map(|c| c.queue_id)
            .ok_or(PlanError::Unresolvable),
        TrackSel::RelToCurrent(delta) => {
            let cursor = cursor_of(snap).ok_or(PlanError::Unresolvable)? as i64;
            let idx = cursor + *delta as i64;
            if idx < 0 {
                return Err(PlanError::AlreadyPassed);
            }
            let idx = idx as usize;
            if idx >= snap.entries.len() {
                return Err(PlanError::OutOfBounds { field: "track" });
            }
            Ok(snap.entries[idx].queue_id)
        }
        TrackSel::QueueId(id) => {
            let qid = QueueId(*id);
            snap.find(qid).map(|_| qid).ok_or(PlanError::Unresolvable)
        }
    }
}

/// Resolve a position-based trigger to an absolute queue index, guarding the
/// arithmetic so a crafted huge `n` can NEVER overflow `usize` (debug panic /
/// release wrap). Overflow fails loud as [`PlanError::OutOfBounds`]; the
/// past-the-queue bound is enforced by [`classify_position`].
fn resolve_pos_index(cursor: usize, n: usize, base: PosBase) -> Result<usize, PlanError> {
    let idx = match base {
        // n == 1 is the current track; n-1 slots ahead of the cursor. Checked so a
        // near-usize::MAX n fails loud instead of overflowing.
        PosBase::CurrentIsOne => cursor.checked_add(n.saturating_sub(1)),
        PosBase::Absolute => Some(n.saturating_sub(1)),
    };
    idx.ok_or(PlanError::OutOfBounds { field: "position" })
}

/// Resolve a position-based trigger index against the cursor, classifying the
/// result relative to the current track (the shared Immediate/AlreadyPassed/
/// OutOfBounds/OnTrackStart branch).
fn classify_position(idx: usize, cursor: usize, snap: &QueueSnapshot) -> Result<Resolved, PlanError> {
    if idx == cursor {
        // The target IS the current track: its TrackStart already fired and never
        // re-fires, so execute at add-time.
        return Ok(Resolved::Immediate);
    }
    if idx < cursor {
        return Err(PlanError::AlreadyPassed);
    }
    if idx >= snap.entries.len() {
        return Err(PlanError::OutOfBounds { field: "position" });
    }
    Ok(Resolved::OnTrackStart(snap.entries[idx].queue_id))
}

/// PURE. Resolve a raw plan into a concrete [`Resolved`] anchor (or fail loud).
/// Clamps every trigger numeric it consumes; the action numerics are clamped by
/// [`clamp_action`]/[`clamp_raw`] before this is called.
///
/// `now` is the shared monotonic clock instant; `now_civil` is the wall-clock
/// instant used ONLY to reduce a [`RawTrigger::WallClock`] to a monotonic delay
/// (so the timeline never touches civil time - fake-clock deterministic).
pub fn validate(
    raw: &RawPlan,
    snap: &QueueSnapshot,
    now: Instant,
    now_civil: chrono::DateTime<chrono::Utc>,
    bounds: &PlanBounds,
) -> Result<Resolved, PlanError> {
    match &raw.trigger {
        RawTrigger::Immediate => Ok(Resolved::Immediate),

        RawTrigger::QueuePosition { n, base } => {
            let cursor = cursor_of(snap).ok_or(PlanError::Unresolvable)?;
            let idx = resolve_pos_index(cursor, *n, *base)?;
            classify_position(idx, cursor, snap)
        }

        RawTrigger::TrackAfterCurrent => {
            let cursor = cursor_of(snap).ok_or(PlanError::Unresolvable)?;
            let idx = cursor.checked_add(1).ok_or(PlanError::OutOfBounds { field: "position" })?;
            classify_position(idx, cursor, snap)
        }

        RawTrigger::TimeRemaining { track, secs } => {
            let qid = resolve_track(track, snap)?;
            let (_, entry) = snap.find(qid).ok_or(PlanError::Unresolvable)?;
            if entry.duration.is_none() {
                return Err(PlanError::NoDuration);
            }
            let lead = Duration::try_from_secs_f64(clamp_secs_field(*secs, bounds))
                .unwrap_or(Duration::ZERO);
            Ok(Resolved::OnTrackRemaining { track: qid, lead })
        }

        RawTrigger::AlbumBoundary { track } => {
            let qid = resolve_track(track, snap)?;
            let (_, entry) = snap.find(qid).ok_or(PlanError::Unresolvable)?;
            let album = entry.album_id.clone().ok_or(PlanError::NoAlbum)?;
            Ok(Resolved::OnAlbumBoundary { last: qid, album })
        }

        RawTrigger::WallClock { at } => {
            // Reduce civil time to a monotonic delay; the timeline never touches
            // wall-clock. A non-positive delta is already in the past.
            civil_deadline(*at, now, now_civil).map(Resolved::OnDeadline)
        }

        RawTrigger::Daily { hour, minute, days } => {
            if *hour > 23 || *minute > 59 {
                return Err(PlanError::OutOfBounds { field: "time" });
            }
            if days.is_empty() {
                return Err(PlanError::OutOfBounds { field: "days" });
            }
            // The local zone is the one input read here besides the arguments:
            // a "7:00" promise is local, DST-aware (see `next_daily_fire`).
            let at = next_daily_fire(&chrono::Local, *hour, *minute, *days, now_civil)
                .ok_or(PlanError::OutOfBounds { field: "days" })?;
            civil_deadline(at, now, now_civil).map(Resolved::OnDeadline)
        }

        RawTrigger::SpanElapsed { secs } => {
            let span = clamp_span(*secs, bounds);
            if span > MAX_SPAN_SECS {
                return Err(PlanError::SpanTooLong { asked_secs: span });
            }
            let dur = Duration::try_from_secs_f64(span)
                .unwrap_or(bounds.min_dur);
            Ok(Resolved::OnDeadline(now + dur))
        }
    }
}

/// PURE. Whether `armed` fires on `ev`, re-validating any armed [`QueueId`]
/// against the CURRENT `snap`. Reads `ev.now` internally (no redundant `now`).
///
/// Returns [`Fire::Stale`] the instant the target is gone (`snap.find` is `None`)
/// or has already been passed (its index is behind the cursor) - so a
/// deleted/moved-past target fails loud rather than firing on a neighbor.
pub fn fires(armed: &ArmedPlan, ev: &DjEvent, snap: &QueueSnapshot) -> Fire {
    let cursor = cursor_of(snap).unwrap_or(0);
    match &armed.resolved {
        // Immediate is executed at add-time; it never fires on a stored edge.
        Resolved::Immediate => Fire::No,

        Resolved::OnTrackStart(qid) => match snap.find(*qid) {
            None => Fire::Stale,
            Some((idx, _)) => {
                if idx < cursor {
                    return Fire::Stale;
                }
                match &ev.kind {
                    DjEventKind::TrackStart(t) if t.queue_id == *qid => Fire::Yes,
                    _ => Fire::No,
                }
            }
        },

        Resolved::OnAlbumBoundary { last, album } => match &ev.kind {
            // Fire off the TrackEnd(last) EVENT IDENTITY, never a live-cursor
            // staleness re-read. TrackEnd(last) is published BEFORE advance_on_eof
            // repoints `current`, so a `last.index < cursor` check would race the
            // async advance and silently drop the very boundary this plan exists to
            // catch. The finishing track's identity in the event is authoritative;
            // we locate `last` by stable identity only to peek its successor album.
            DjEventKind::TrackEnd(t) if t.queue_id == *last => match snap.find(*last) {
                None => Fire::Stale,
                Some((idx, _)) => {
                    // A different successor album (or NO successor - the fail-safe
                    // boundary where Stop lands in the gap) means the boundary is real.
                    let succ_album = snap.entries.get(idx + 1).and_then(|e| e.album_id.clone());
                    if succ_album.as_ref() == Some(album) {
                        Fire::No
                    } else {
                        Fire::Yes
                    }
                }
            },
            _ => Fire::No,
        },

        Resolved::OnDeadline(_) => match &ev.kind {
            DjEventKind::WallClock(id) if Some(*id) == armed.timer_id => Fire::Yes,
            _ => Fire::No,
        },

        Resolved::OnTrackRemaining { track, .. } => {
            // The remaining-timer is bound to `track` being the CURRENT track. If it
            // is gone OR no longer current (a skip advanced past it), fail loud - the
            // stale deadline must NEVER fire on the now-playing (wrong) track.
            match snap.find(*track) {
                None => Fire::Stale,
                Some((idx, _)) => {
                    if Some(idx) != cursor_of(snap) {
                        return Fire::Stale;
                    }
                    match &ev.kind {
                        DjEventKind::WallClock(id) if Some(*id) == armed.timer_id => Fire::Yes,
                        _ => Fire::No,
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Cursor, EntrySnapshot, TrackRef};

    fn entry(id: u64, album: Option<&str>, dur: Option<u64>) -> EntrySnapshot {
        EntrySnapshot {
            queue_id: QueueId(id),
            song: Some(SongId(format!("s{id}"))),
            album_id: album.map(|a| AlbumId(a.into())),
            duration: dur.map(Duration::from_secs),
        }
    }

    /// A 5-entry queue with the cursor at `cur`, ids 10..15 (so an index is never
    /// mistaken for a queue id).
    fn snap5(cur: usize) -> QueueSnapshot {
        let entries: Vec<_> = (0..5)
            .map(|i| entry(10 + i as u64, Some("A"), Some(200)))
            .collect();
        QueueSnapshot {
            playlist_version: 1,
            current: Some(Cursor {
                index: cur,
                queue_id: entries[cur].queue_id,
            }),
            entries,
        }
    }

    fn bounds() -> PlanBounds {
        PlanBounds::from_fade_config(&FadeConfig::default())
    }

    fn now() -> Instant {
        Instant::now()
    }

    fn civil() -> chrono::DateTime<chrono::Utc> {
        chrono::Utc::now()
    }

    fn raw(trigger: RawTrigger) -> RawPlan {
        RawPlan {
            version: 1,
            trigger,
            action: Action::Stop,
            once: true,
            origin: "test".into(),
        }
    }

    // mapping: CurrentIsOne n=3 -> cursor+2; Absolute n -> n-1; TrackAfterCurrent.
    #[test]
    fn position_mapping_resolves_intended_entry() {
        let snap = snap5(0);
        // n=3 counting current as 1st -> cursor(0)+2 -> entries[2] = QueueId(12).
        let r = validate(
            &raw(RawTrigger::QueuePosition { n: 3, base: PosBase::CurrentIsOne }),
            &snap,
            now(),
            civil(),
            &bounds(),
        )
        .unwrap();
        assert_eq!(r, Resolved::OnTrackStart(QueueId(12)));

        // Absolute n=4 -> index 3 -> QueueId(13).
        let r = validate(
            &raw(RawTrigger::QueuePosition { n: 4, base: PosBase::Absolute }),
            &snap,
            now(),
            civil(),
            &bounds(),
        )
        .unwrap();
        assert_eq!(r, Resolved::OnTrackStart(QueueId(13)));

        // TrackAfterCurrent -> cursor+1 -> QueueId(11).
        let r = validate(&raw(RawTrigger::TrackAfterCurrent), &snap, now(), civil(), &bounds()).unwrap();
        assert_eq!(r, Resolved::OnTrackStart(QueueId(11)));
    }

    // classify: idx==cursor -> Immediate; idx<cursor -> AlreadyPassed; idx>=len.
    #[test]
    fn classify_immediate_passed_oob() {
        let snap = snap5(2);
        // n=1 CurrentIsOne -> idx = cursor -> Immediate.
        let r = validate(
            &raw(RawTrigger::QueuePosition { n: 1, base: PosBase::CurrentIsOne }),
            &snap,
            now(),
            civil(),
            &bounds(),
        )
        .unwrap();
        assert_eq!(r, Resolved::Immediate);

        // Absolute n=1 -> idx 0 < cursor 2 -> AlreadyPassed.
        let e = validate(
            &raw(RawTrigger::QueuePosition { n: 1, base: PosBase::Absolute }),
            &snap,
            now(),
            civil(),
            &bounds(),
        )
        .unwrap_err();
        assert_eq!(e, PlanError::AlreadyPassed);

        // Absolute n=99 -> idx 98 >= len -> OutOfBounds.
        let e = validate(
            &raw(RawTrigger::QueuePosition { n: 99, base: PosBase::Absolute }),
            &snap,
            now(),
            civil(),
            &bounds(),
        )
        .unwrap_err();
        assert!(matches!(e, PlanError::OutOfBounds { .. }));
    }

    // reject untimed: TimeRemaining / AlbumBoundary on missing metadata.
    #[test]
    fn reject_no_duration_and_no_album() {
        let mut snap = snap5(0);
        snap.entries[0].duration = None;
        snap.entries[0].album_id = None;
        let e = validate(
            &raw(RawTrigger::TimeRemaining { track: TrackSel::Current, secs: 10.0 }),
            &snap,
            now(),
            civil(),
            &bounds(),
        )
        .unwrap_err();
        assert_eq!(e, PlanError::NoDuration);

        let e = validate(
            &raw(RawTrigger::AlbumBoundary { track: TrackSel::Current }),
            &snap,
            now(),
            civil(),
            &bounds(),
        )
        .unwrap_err();
        assert_eq!(e, PlanError::NoAlbum);
    }

    // WallClock: past -> PastDeadline; future -> OnDeadline with delay = at-now.
    #[test]
    fn wallclock_past_and_future() {
        let snap = snap5(0);
        let n = now();
        let c = civil();
        let past = c - chrono::Duration::seconds(60);
        let e = validate(&raw(RawTrigger::WallClock { at: past }), &snap, n, c, &bounds()).unwrap_err();
        assert_eq!(e, PlanError::PastDeadline);

        let future = c + chrono::Duration::seconds(120);
        let r = validate(&raw(RawTrigger::WallClock { at: future }), &snap, n, c, &bounds()).unwrap();
        match r {
            Resolved::OnDeadline(inst) => {
                let delay = inst - n;
                // ~120s, within a small slop for the civil->std conversion.
                assert!(delay >= Duration::from_secs(119) && delay <= Duration::from_secs(121));
            }
            other => panic!("expected OnDeadline, got {other:?}"),
        }
    }

    // clamps: fade vol into 0..=the ceiling volume, SetVolume to 100,
    // secs/span/count clamped (clamped, never rejected).
    #[test]
    fn clamps_every_numeric() {
        let b = bounds();
        // vol clamps to the ceiling volume (100 at the default 0 dB ceiling).
        let a = clamp_action(&Action::Fade(FadeIntentIr::To { vol: 250, secs: 1e9 }), &b);
        match a {
            Action::Fade(FadeIntentIr::To { vol, secs }) => {
                assert_eq!(vol, 100);
                assert!(secs <= b.max_dur.as_secs_f64());
            }
            other => panic!("got {other:?}"),
        }
        assert!(matches!(clamp_action(&Action::SetVolume(200), &b), Action::SetVolume(100)));
        match clamp_action(&Action::Enqueue { selector: Selector::Radio, count: 9999 }, &b) {
            Action::Enqueue { count, .. } => assert_eq!(count, MAX_ENQUEUE),
            other => panic!("got {other:?}"),
        }
        // PlayNow clamps count exactly like Enqueue (shared bounded hole).
        match clamp_action(
            &Action::PlayNow { selector: Selector::Query("x".into()), count: 9999 },
            &b,
        ) {
            Action::PlayNow { count, .. } => assert_eq!(count, MAX_ENQUEUE),
            other => panic!("got {other:?}"),
        }
        // SpanElapsed is honored AS ASKED past the fade cap (40 min arms 40 min,
        // not the 30 min fade max) and refused loudly past MAX_SPAN_SECS.
        let snap = snap5(0);
        assert!(b.max_secs < 2400.0, "the regression needs a span past the fade cap");
        let n = now();
        let arm = |secs: f64| {
            validate(&clamp_raw(&raw(RawTrigger::SpanElapsed { secs }), &b), &snap, n, civil(), &b)
        };
        match arm(2400.0).unwrap() {
            Resolved::OnDeadline(at) => assert_eq!(at, n + Duration::from_secs(2400)),
            other => panic!("expected OnDeadline, got {other:?}"),
        }
        match arm(MAX_SPAN_SECS).unwrap() {
            Resolved::OnDeadline(at) => assert_eq!(at, n + Duration::from_secs(86400)),
            other => panic!("expected OnDeadline, got {other:?}"),
        }
        let err = arm(1e9).unwrap_err();
        assert!(matches!(err, PlanError::SpanTooLong { .. }), "{err:?}");
        assert!(err.to_string().contains("at most 24 h away"), "{err}");
        // The asked value is reported in full and in the cap's units, never
        // truncated to a coarser unit (86400.5 s used to read "1440 minutes").
        let err = arm(86400.5).unwrap_err();
        assert_eq!(err, PlanError::SpanTooLong { asked_secs: 86400.5 });
        assert_eq!(err.to_string(), "a timer can be at most 24 h away; 24 h 0.5 s was asked");
        assert_eq!(fmt_span(5400.0), "1 h 30 min");
        assert_eq!(fmt_span(0.0), "0 s");
    }

    // The comfort ceiling now bounds the fade target VOLUME (the single field that
    // carries the level), so a ceiling below 0 dB is not a dead knob and the
    // clamped number is still exactly what the envelope drives to. TOTAL: a
    // non-finite ceiling degrades to the full 0..=100 range, never a NaN compare.
    #[test]
    fn fade_vol_clamped_by_the_comfort_ceiling() {
        let mut b = bounds();
        b.wake_ceiling_db = crate::player::mpv_volume_to_db(50.0);
        match clamp_action(&Action::Fade(FadeIntentIr::To { vol: 100, secs: 5.0 }), &b) {
            Action::Fade(FadeIntentIr::To { vol, .. }) => assert_eq!(vol, 50),
            other => panic!("got {other:?}"),
        }
        // Below the ceiling is untouched.
        match clamp_action(&Action::Fade(FadeIntentIr::To { vol: 20, secs: 5.0 }), &b) {
            Action::Fade(FadeIntentIr::To { vol, .. }) => assert_eq!(vol, 20),
            other => panic!("got {other:?}"),
        }
        b.wake_ceiling_db = f64::NAN;
        match clamp_action(&Action::Fade(FadeIntentIr::To { vol: 200, secs: 5.0 }), &b) {
            Action::Fade(FadeIntentIr::To { vol, .. }) => assert_eq!(vol, 100),
            other => panic!("got {other:?}"),
        }
    }

    // The NEW convenience-feature IR variants clamp exactly like their siblings:
    // ToFloor secs into [min,max]; Action::Wake count -> MAX_ENQUEUE.
    #[test]
    fn clamp_convenience_fade_and_wake_variants() {
        let b = bounds();
        match clamp_action(&Action::Fade(FadeIntentIr::ToFloor { secs: 1e9 }), &b) {
            Action::Fade(FadeIntentIr::ToFloor { secs }) => {
                assert!(secs >= b.min_dur.as_secs_f64() && secs <= b.max_dur.as_secs_f64());
            }
            other => panic!("got {other:?}"),
        }
        match clamp_action(
            &Action::Wake { selector: Some(Selector::Query("x".into())), count: 9999 },
            &b,
        ) {
            Action::Wake { count, .. } => assert_eq!(count, MAX_ENQUEUE),
            other => panic!("got {other:?}"),
        }
    }

    // The WallClock horizon is UNCLAMPED: an `at` 1h out (> max_dur = 30min) yields
    // OnDeadline ~now+3600, proving the fade-duration cap never bounds the timer.
    #[test]
    fn wallclock_horizon_unclamped_beyond_max_dur() {
        let snap = snap5(0);
        let n = now();
        let c = civil();
        let future = c + chrono::Duration::seconds(3600); // 1h, well past max_dur
        let r = validate(&raw(RawTrigger::WallClock { at: future }), &snap, n, c, &bounds()).unwrap();
        match r {
            Resolved::OnDeadline(inst) => {
                let delay = inst - n;
                assert!(
                    delay >= Duration::from_secs(3599) && delay <= Duration::from_secs(3601),
                    "horizon not capped at max_dur, got {delay:?}"
                );
            }
            other => panic!("expected OnDeadline, got {other:?}"),
        }
    }

    fn ev(kind: DjEventKind, snap: &QueueSnapshot) -> DjEvent {
        DjEvent {
            kind,
            now: now(),
            seq: 1,
            playlist_version: snap.playlist_version,
            cursor: snap.current.as_ref().map(|c| c.queue_id),
        }
    }

    fn tref(id: u64) -> TrackRef {
        TrackRef {
            queue_id: QueueId(id),
            queue_index: None,
            song: None,
            album_id: None,
            duration: None,
        }
    }

    fn armed(resolved: Resolved) -> ArmedPlan {
        ArmedPlan {
            id: PlanId(1),
            raw: raw(RawTrigger::Immediate),
            resolved,
            armed_at: now(),
            once: true,
            timer_id: None,
        }
    }

    // fires() happy: OnTrackStart(qid) + TrackStart(qid) present -> Yes.
    #[test]
    fn fires_happy_track_start() {
        let snap = snap5(0);
        let a = armed(Resolved::OnTrackStart(QueueId(12)));
        let e = ev(DjEventKind::TrackStart(tref(12)), &snap);
        assert_eq!(fires(&a, &e, &snap), Fire::Yes);
        // A different track's start does not fire.
        let e2 = ev(DjEventKind::TrackStart(tref(11)), &snap);
        assert_eq!(fires(&a, &e2, &snap), Fire::No);
    }

    // fires() Stale (core safety): target gone -> Stale; index<cursor -> Stale;
    // never Yes.
    #[test]
    fn fires_stale_never_yes() {
        // Target deleted: snapshot without QueueId(12).
        let mut snap = snap5(0);
        snap.entries.retain(|e| e.queue_id != QueueId(12));
        let a = armed(Resolved::OnTrackStart(QueueId(12)));
        let e = ev(DjEventKind::TrackStart(tref(12)), &snap);
        assert_eq!(fires(&a, &e, &snap), Fire::Stale);

        // Target behind the cursor: cursor at 3, armed on QueueId(11) (index 1).
        let snap = snap5(3);
        let a = armed(Resolved::OnTrackStart(QueueId(11)));
        let e = ev(DjEventKind::TrackStart(tref(11)), &snap);
        assert_eq!(fires(&a, &e, &snap), Fire::Stale);
    }

    // fires() AlbumBoundary: fires on TrackEnd(last) only when the successor album
    // differs; two album-less tracks -> None successor path is a defined boundary.
    #[test]
    fn fires_album_boundary_defined() {
        // Cursor at 0, album A entries 10..12 then album B at index 2.
        let mut snap = snap5(0);
        snap.entries[2].album_id = Some(AlbumId("B".into()));
        let a = armed(Resolved::OnAlbumBoundary { last: QueueId(11), album: AlbumId("A".into()) });
        // last is index 1 (album A), successor index 2 is album B -> boundary.
        // But cursor must be <= idx: move cursor to 1 so it is not stale.
        let mut snap_b = snap.clone();
        snap_b.current = Some(Cursor { index: 1, queue_id: QueueId(11) });
        let e = ev(DjEventKind::TrackEnd(tref(11)), &snap_b);
        assert_eq!(fires(&a, &e, &snap_b), Fire::Yes);

        // Same-album successor -> not a boundary.
        let a2 = armed(Resolved::OnAlbumBoundary { last: QueueId(10), album: AlbumId("A".into()) });
        let snap_c = snap5(0); // all album A
        let e2 = ev(DjEventKind::TrackEnd(tref(10)), &snap_c);
        assert_eq!(fires(&a2, &e2, &snap_c), Fire::No);

        // Two album-less tracks: successor album None != Some(album) -> boundary.
        let mut snap_d = snap5(0);
        for en in &mut snap_d.entries {
            en.album_id = None;
        }
        // But an album-less last can't arm (NoAlbum); construct the Resolved
        // directly to exercise the None-successor branch of fires().
        let a3 = armed(Resolved::OnAlbumBoundary { last: QueueId(10), album: AlbumId("A".into()) });
        let e3 = ev(DjEventKind::TrackEnd(tref(10)), &snap_d);
        assert_eq!(fires(&a3, &e3, &snap_d), Fire::Yes);
    }

    // F4: AlbumBoundary fires off the TrackEnd(last) event identity even when the
    // async EOF advance already repointed the cursor PAST `last` (so a live-cursor
    // staleness re-read would wrongly drop it). Cursor at index 1, last is index 0.
    #[test]
    fn fires_album_boundary_survives_eof_advance() {
        let mut snap = snap5(0);
        snap.entries[1].album_id = Some(AlbumId("B".into())); // successor differs
        // The advance already moved current to index 1; `last` (index 0, id 10) is
        // now behind the cursor. The old idx<cursor guard would return Stale here.
        snap.current = Some(Cursor { index: 1, queue_id: QueueId(11) });
        let a = armed(Resolved::OnAlbumBoundary { last: QueueId(10), album: AlbumId("A".into()) });
        let e = ev(DjEventKind::TrackEnd(tref(10)), &snap);
        assert_eq!(fires(&a, &e, &snap), Fire::Yes, "boundary not lost to the advance");
    }

    // F2c: an OnTrackRemaining plan whose target is no longer the CURRENT track (a
    // skip advanced past it) is Stale on its WallClock fire - never fires on the
    // wrong, now-playing track.
    #[test]
    fn fires_track_remaining_stale_when_not_current() {
        let snap = snap5(0); // cursor at index 0 (QueueId 10)
        // Target is QueueId(11) (index 1) - present but NOT current.
        let mut a = armed(Resolved::OnTrackRemaining { track: QueueId(11), lead: Duration::ZERO });
        a.timer_id = Some(TimerId(7));
        let e = ev(DjEventKind::WallClock(TimerId(7)), &snap);
        assert_eq!(fires(&a, &e, &snap), Fire::Stale, "never fires on the wrong track");

        // Same plan when the target IS current fires normally.
        let snap_cur = snap5(1); // cursor at index 1 (QueueId 11)
        let e2 = ev(DjEventKind::WallClock(TimerId(7)), &snap_cur);
        assert_eq!(fires(&a, &e2, &snap_cur), Fire::Yes);
    }

    // F5: a crafted huge QueuePosition n fails loud with OutOfBounds - never a
    // usize overflow panic (debug) or wrap (release).
    #[test]
    fn queue_position_huge_n_fails_loud_no_panic() {
        let snap = snap5(2); // cursor at index 2
        let e = validate(
            &raw(RawTrigger::QueuePosition { n: usize::MAX, base: PosBase::CurrentIsOne }),
            &snap,
            now(),
            civil(),
            &bounds(),
        )
        .unwrap_err();
        assert!(matches!(e, PlanError::OutOfBounds { .. }), "got {e:?}");

        // Absolute base with a huge n also fails loud (past the queue), no wrap.
        let e = validate(
            &raw(RawTrigger::QueuePosition { n: usize::MAX, base: PosBase::Absolute }),
            &snap,
            now(),
            civil(),
            &bounds(),
        )
        .unwrap_err();
        assert!(matches!(e, PlanError::OutOfBounds { .. }), "got {e:?}");
    }

    fn row(title: &str, artist: &str, album: &str) -> RowMeta {
        RowMeta {
            text: format!("{title} {artist}"),
            title: title.into(),
            artist: Some(artist.into()),
            album_id: (!album.is_empty()).then(|| album.into()),
            key: None,
        }
    }

    // The curation predicate: title markers, whole-word artist credits, and the
    // lead-vs-featured split on feat/ft/with markers.
    #[test]
    fn curate_predicate_markers_and_credits() {
        use CurateFilter as F;
        let m = |f: &F, r: &RowMeta| curate_matches(f, r, None);
        assert!(m(&F::Remixes, &row("Strobe (Deadmau5 Remix)", "x", "")));
        assert!(m(&F::Remixes, &row("Song [RMX]", "x", "")));
        assert!(m(&F::Remixes, &row("Song - Re-Mix", "x", "")));
        assert!(!m(&F::Remixes, &row("Song (Original Mix)", "x", "")), "not every mix is a remix");
        assert!(m(&F::Live, &row("Song (Live at Wembley)", "x", "")));
        assert!(m(&F::Live, &row("Song - Live", "x", "")));
        assert!(!m(&F::Live, &row("Live Forever", "x", "")), "a title word is not a version marker");

        let feat = row("Get Lucky", "Daft Punk feat. Pharrell Williams", "");
        let feat_title = row("Blurred Lines (feat. Pharrell)", "Robin Thicke", "");
        let duo = row("Song", "Simon & Garfunkel", "");
        assert!(m(&F::Artist("pharrell".into()), &feat));
        assert!(m(&F::Artist("Pharrell".into()), &feat_title), "a title feat credit counts");
        assert!(!m(&F::LeadArtist("pharrell".into()), &feat), "a feature is not a lead");
        assert!(!m(&F::LeadArtist("pharrell".into()), &feat_title));
        assert!(m(&F::LeadArtist("daft punk".into()), &feat));
        assert!(m(&F::LeadArtist("garfunkel".into()), &duo), "a co-lead is a lead");
        assert!(!m(&F::Artist("ane".into()), &row("x", "Kanye West", "")), "whole words only");
        assert!(!m(&F::Artist("".into()), &duo), "an empty name matches nothing");
    }

    // Upcoming(..) never reaches the playing row or anything before it, and
    // RestOfAlbum needs a current album.
    #[test]
    fn curate_resolves_only_upcoming_rows() {
        let rows = vec![
            row("A (Remix)", "x", "al1"),
            row("B (Remix)", "x", "al1"),
            row("C", "x", "al1"),
            row("D (Remix)", "y", "al2"),
            row("E", "x", "al1"),
        ];
        let q: Vec<u64> = (1..=5).collect();
        let up = |f| QueueSelector::Upcoming(f);
        assert_eq!(resolve_selector_rows(&up(CurateFilter::Remixes), &rows, &q, Some(1)), vec![3]);
        assert_eq!(resolve_selector_rows(&up(CurateFilter::Remixes), &rows, &q, None), vec![0, 1, 3]);
        assert_eq!(resolve_selector_rows(&up(CurateFilter::RestOfAlbum), &rows, &q, Some(1)), vec![2, 4]);
        assert!(resolve_selector_rows(&up(CurateFilter::RestOfAlbum), &rows, &q, None).is_empty());
        // Text-only resolution refuses rather than guesses.
        let texts: Vec<String> = rows.iter().map(|r| r.text.clone()).collect();
        assert!(resolve_selector(&up(CurateFilter::Remixes), &texts, &q, Some(1)).is_empty());
        // Non-curate selectors resolve exactly as before.
        assert_eq!(resolve_selector_rows(&QueueSelector::Last(2), &rows, &q, Some(1)), vec![3, 4]);
    }

    // resolve_selector: every selector variant resolves to the intended 0-based
    // index set, and a no-match (bad position, empty/absent query, empty queue)
    // is a clean EMPTY set - the caller's clean no-op, never a wrong-target edit.
    #[test]
    fn duplicates_keep_the_first_copy_and_never_the_playing_row() {
        let r = |k: Option<&str>| RowMeta { key: k.map(str::to_string), ..Default::default() };
        let rows = vec![r(Some("a")), r(Some("b")), r(Some("a")), r(None), r(Some("b")), r(Some("a")), r(None)];
        let d = |cur| resolve_selector_rows(&QueueSelector::Duplicates, &rows, &[], cur);
        assert_eq!(d(None), vec![2, 4, 5]);
        // The playing repeat stays; rows without identity never match.
        assert_eq!(d(Some(4)), vec![2, 5]);
        assert!(resolve_selector(&QueueSelector::Duplicates, &["x".into(), "x".into()], &[], None).is_empty());
    }

    #[test]
    fn resolve_selector_variants_and_no_match() {
        let texts: Vec<String> = vec![
            "Miles Davis - So What".into(),
            "Bill Evans - Peace Piece".into(),
            "Miles Davis - Blue in Green".into(),
            "Aphex Twin - Rhubarb".into(),
        ];
        // Stable queue ids, parallel to `texts`, deliberately NOT 1..=4 and not in
        // position order - a Qid must resolve by identity, never by arithmetic.
        let qids: Vec<u64> = vec![41, 7, 900, 42];
        let cur = Some(1usize);

        // Position (1-based) -> single index; out-of-range -> empty.
        assert_eq!(resolve_selector(&QueueSelector::Position(1), &texts, &qids, cur), vec![0]);
        assert_eq!(resolve_selector(&QueueSelector::Position(4), &texts, &qids, cur), vec![3]);
        assert!(resolve_selector(&QueueSelector::Position(9), &texts, &qids, cur).is_empty());
        assert!(resolve_selector(&QueueSelector::Position(0), &texts, &qids, cur).is_empty());

        // Range inclusive, order-normalized, clamped to the queue.
        assert_eq!(
            resolve_selector(&QueueSelector::Range { start: 2, end: 3 }, &texts, &qids, cur),
            vec![1, 2]
        );
        assert_eq!(
            resolve_selector(&QueueSelector::Range { start: 3, end: 2 }, &texts, &qids, cur),
            vec![1, 2]
        );
        assert_eq!(
            resolve_selector(&QueueSelector::Range { start: 3, end: 99 }, &texts, &qids, cur),
            vec![2, 3]
        );

        // QueryMatch: case-insensitive substring across all matching entries.
        assert_eq!(
            resolve_selector(&QueueSelector::QueryMatch("miles".into()), &texts, &qids, cur),
            vec![0, 2]
        );
        assert_eq!(
            resolve_selector(&QueueSelector::QueryMatch("rhubarb".into()), &texts, &qids, cur),
            vec![3]
        );
        // No match / blank query -> clean empty set (the no-op).
        assert!(resolve_selector(&QueueSelector::QueryMatch("nonesuch".into()), &texts, &qids, cur).is_empty());
        assert!(resolve_selector(&QueueSelector::QueryMatch("   ".into()), &texts, &qids, cur).is_empty());

        // Current -> the cursor index; guarded against a stale out-of-range cursor.
        assert_eq!(resolve_selector(&QueueSelector::Current, &texts, &qids, cur), vec![1]);
        assert!(resolve_selector(&QueueSelector::Current, &texts, &qids, None).is_empty());
        assert!(resolve_selector(&QueueSelector::Current, &texts, &qids, Some(99)).is_empty());

        // Last(n) -> the tail; clamped to the queue length; 0 / empty -> empty.
        assert_eq!(resolve_selector(&QueueSelector::Last(2), &texts, &qids, cur), vec![2, 3]);
        assert_eq!(resolve_selector(&QueueSelector::Last(99), &texts, &qids, cur), vec![0, 1, 2, 3]);
        assert!(resolve_selector(&QueueSelector::Last(0), &texts, &qids, cur).is_empty());
        assert!(resolve_selector(&QueueSelector::Position(1), &[], &[], None).is_empty());

        // Qid -> the row carrying that id, wherever it sits; an id that is gone is
        // the clean EMPTY set, never the row that inherited its position.
        assert_eq!(resolve_selector(&QueueSelector::Qid(41), &texts, &qids, cur), vec![0]);
        assert_eq!(resolve_selector(&QueueSelector::Qid(900), &texts, &qids, cur), vec![2]);
        assert_eq!(resolve_selector(&QueueSelector::Qid(42), &texts, &qids, cur), vec![3]);
        assert!(resolve_selector(&QueueSelector::Qid(1), &texts, &qids, cur).is_empty());
        assert!(resolve_selector(&QueueSelector::Qid(0), &texts, &qids, cur).is_empty());
        assert!(resolve_selector(&QueueSelector::Qid(41), &[], &[], None).is_empty());
        // A short qids slice makes those rows unaddressable, never mis-addressable.
        assert!(resolve_selector(&QueueSelector::Qid(900), &texts, &qids[..2], cur).is_empty());
    }

    // THE point of Qid: a position read earlier names a DIFFERENT row after
    // `trim_spent` drains spent rows off the FRONT, while the id still names the
    // row that was read. This is the whole reason an agent-facing target is an id.
    #[test]
    fn qid_survives_a_front_trim_that_invalidates_positions() {
        let before_texts: Vec<String> = vec![
            "spent one".into(),
            "spent two".into(),
            "Miles Davis - So What".into(),
            "Aphex Twin - Rhubarb".into(),
        ];
        let before_qids: Vec<u64> = vec![10, 11, 12, 13];
        // The caller reads "So What": position 3 (1-based), id 12.
        assert_eq!(
            resolve_selector(&QueueSelector::Position(3), &before_texts, &before_qids, Some(2)),
            vec![2]
        );
        assert_eq!(
            resolve_selector(&QueueSelector::Qid(12), &before_texts, &before_qids, Some(2)),
            vec![2]
        );

        // The two spent rows are trimmed off the front; ids do not renumber.
        let after_texts: Vec<String> = before_texts[2..].to_vec();
        let after_qids: Vec<u64> = before_qids[2..].to_vec();

        // Position 3 is now out of the queue entirely (and position 1 is a
        // different row than it named before) - the id still lands on "So What".
        assert!(
            resolve_selector(&QueueSelector::Position(3), &after_texts, &after_qids, Some(0))
                .is_empty()
        );
        let by_id = resolve_selector(&QueueSelector::Qid(12), &after_texts, &after_qids, Some(0));
        assert_eq!(by_id, vec![0]);
        assert_eq!(after_texts[by_id[0]], "Miles Davis - So What");
    }
    // DaySet: every DSL spelling parses and renders back to itself; junk and the
    // empty set are refused.
    #[test]
    fn dayset_parse_word_round_trip() {
        for w in ["daily", "weekdays", "weekends", "mon,wed,fri", "sun"] {
            let d = DaySet::parse(w).unwrap();
            assert_eq!(d.word(), w);
            assert_eq!(DaySet::parse(&d.word()), Some(d));
        }
        assert_eq!(DaySet::parse("sat,sun"), Some(DaySet::WEEKENDS));
        assert!(DaySet::parse("funday").is_none());
        assert!(DaySet::parse("").is_none());
        assert!(DaySet(0).is_empty());
    }

    fn lisbon_utc(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> chrono::DateTime<chrono::Utc> {
        use chrono::TimeZone;
        chrono_tz::Europe::Lisbon
            .with_ymd_and_hms(y, mo, d, h, mi, 0)
            .earliest()
            .unwrap()
            .with_timezone(&chrono::Utc)
    }

    // Next fire: later today when still ahead, tomorrow once passed, and a
    // weekday set skips the weekend (2026-11-20 is a Friday).
    #[test]
    fn next_daily_fire_today_tomorrow_and_weekdays() {
        let tz = chrono_tz::Europe::Lisbon;
        let fri_6 = lisbon_utc(2026, 11, 20, 6, 0);
        assert_eq!(
            next_daily_fire(&tz, 7, 0, DaySet::EVERY, fri_6),
            Some(lisbon_utc(2026, 11, 20, 7, 0))
        );
        let fri_8 = lisbon_utc(2026, 11, 20, 8, 0);
        assert_eq!(
            next_daily_fire(&tz, 7, 0, DaySet::EVERY, fri_8),
            Some(lisbon_utc(2026, 11, 21, 7, 0))
        );
        // Friday 08:00, weekdays only -> Monday 23rd.
        assert_eq!(
            next_daily_fire(&tz, 7, 0, DaySet::WEEKDAYS, fri_8),
            Some(lisbon_utc(2026, 11, 23, 7, 0))
        );
        // Exactly AT the fire instant is not "after" it: the next one is tomorrow.
        assert_eq!(
            next_daily_fire(&tz, 7, 0, DaySet::EVERY, lisbon_utc(2026, 11, 20, 7, 0)),
            Some(lisbon_utc(2026, 11, 21, 7, 0))
        );
        assert!(next_daily_fire(&tz, 24, 0, DaySet::EVERY, fri_8).is_none());
        assert!(next_daily_fire(&tz, 7, 0, DaySet(0), fri_8).is_none());
    }

    // DST: the local time is kept, the UTC instant moves. Lisbon is UTC+0 in
    // winter and UTC+1 in summer; 2026-03-29 jumps 01:00 -> 02:00 and 2026-10-25
    // repeats 01:00..02:00.
    #[test]
    fn next_daily_fire_dst_keeps_local_time() {
        use chrono::TimeZone;
        let tz = chrono_tz::Europe::Lisbon;
        let utc = |y, mo, d, h, mi| chrono::Utc.with_ymd_and_hms(y, mo, d, h, mi, 0).unwrap();
        // 07:00 local the day before spring-forward is 07:00 UTC; the day after
        // it is 06:00 UTC.
        let sat = next_daily_fire(&tz, 7, 0, DaySet::EVERY, utc(2026, 3, 28, 0, 0)).unwrap();
        assert_eq!(sat, utc(2026, 3, 28, 7, 0));
        let sun = next_daily_fire(&tz, 7, 0, DaySet::EVERY, sat + REARM_MARGIN).unwrap();
        assert_eq!(sun, utc(2026, 3, 29, 6, 0));
        // A time inside the gap (01:30 does not exist) fires at the first real
        // minute after it, 02:00 local = 01:00 UTC; never skipped for the day.
        let gap = next_daily_fire(&tz, 1, 30, DaySet::EVERY, utc(2026, 3, 29, 0, 0)).unwrap();
        assert_eq!(gap, utc(2026, 3, 29, 1, 0));
        // A time inside the overlap (01:30 happens twice) fires at the EARLIER,
        // once: 01:30 WEST = 00:30 UTC; the re-arm then lands on the next day.
        let first = next_daily_fire(&tz, 1, 30, DaySet::EVERY, utc(2026, 10, 24, 23, 0)).unwrap();
        assert_eq!(first, utc(2026, 10, 25, 0, 30));
        let again = next_daily_fire(&tz, 1, 30, DaySet::EVERY, first + REARM_MARGIN).unwrap();
        assert_eq!(again, utc(2026, 10, 26, 1, 30));
    }

    // Re-arm: a recurring trigger yields the NEXT occurrence (at least the margin
    // past the fire, so never the one just fired); a single-use trigger yields
    // nothing and is dropped by the executor.
    #[test]
    fn rearm_only_recurring_and_never_the_same_occurrence() {
        let tz = chrono_tz::Europe::Lisbon;
        let n = now();
        // Fired at 07:00:00.5 local on Friday.
        let fired = lisbon_utc(2026, 11, 20, 7, 0) + chrono::Duration::milliseconds(500);
        let trig = RawTrigger::Daily { hour: 7, minute: 0, days: DaySet::EVERY };
        match rearm_in(&tz, &trig, n, fired) {
            Some(Resolved::OnDeadline(at)) => {
                let d = at - n;
                assert!(d > Duration::from_secs(86_390) && d < Duration::from_secs(86_400), "{d:?}");
            }
            other => panic!("expected OnDeadline, got {other:?}"),
        }
        // Fired a moment EARLY on the civil clock (06:59:59): still not today.
        let early = lisbon_utc(2026, 11, 20, 7, 0) - chrono::Duration::seconds(1);
        match rearm_in(&tz, &trig, n, early) {
            Some(Resolved::OnDeadline(at)) => assert!(at - n > Duration::from_secs(86_000)),
            other => panic!("expected OnDeadline, got {other:?}"),
        }
        assert!(rearm_in(&tz, &RawTrigger::WallClock { at: fired }, n, fired).is_none());
        assert!(rearm_in(&tz, &RawTrigger::SpanElapsed { secs: 5.0 }, n, fired).is_none());
        assert!(trig.is_recurring());
        assert!(!RawTrigger::Immediate.is_recurring());
    }

    // validate: a Daily trigger arms an OnDeadline within the next 8 days; bad
    // time / empty set fail loud.
    #[test]
    fn validate_daily_bounds() {
        let snap = snap5(0);
        let n = now();
        let r = validate(
            &raw(RawTrigger::Daily { hour: 7, minute: 30, days: DaySet::WEEKDAYS }),
            &snap,
            n,
            civil(),
            &bounds(),
        )
        .unwrap();
        match r {
            Resolved::OnDeadline(at) => assert!(at - n <= Duration::from_secs(8 * 86_400)),
            other => panic!("expected OnDeadline, got {other:?}"),
        }
        let e = validate(
            &raw(RawTrigger::Daily { hour: 25, minute: 0, days: DaySet::EVERY }),
            &snap,
            n,
            civil(),
            &bounds(),
        )
        .unwrap_err();
        assert_eq!(e, PlanError::OutOfBounds { field: "time" });
        let e = validate(
            &raw(RawTrigger::Daily { hour: 7, minute: 0, days: DaySet(0) }),
            &snap,
            n,
            civil(),
            &bounds(),
        )
        .unwrap_err();
        assert_eq!(e, PlanError::OutOfBounds { field: "days" });
    }
}

