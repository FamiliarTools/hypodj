//! Audio player abstraction.
//!
//! FOUNDATION - and this is the load-bearing foundation decision the persona
//! critiques all converged on, so it is settled NOW rather than after the MPD
//! server is built on top of it.
//!
//! ## Why an actor, not a `&mut self` trait
//!
//! The chosen backend is `libmpv2` (wraps libmpv - see README/deps rationale).
//! `libmpv2::Mpv` is NOT freely `Send`/`Sync`, and mpv's event model is a
//! pull-based blocking `wait_event` loop that must be drained on every wakeup or
//! its ring buffer overflows and drops events. The natural shape is therefore a
//! dedicated OS thread that owns the `Mpv` handle, receiving commands over a
//! channel and pushing events back out.
//!
//! So the public boundary is a cloneable [`PlayerHandle`]:
//!   - commands go over an `mpsc` and get a `oneshot` reply (so callers `&self`,
//!     never `&mut self`; the MPD server holds a clone per connection while the
//!     real state lives behind the actor - MPD state is SHARED across clients);
//!   - playback state is a `watch::Receiver<PlayState>` (cheap, always-current
//!     snapshot, no round-trip);
//!   - an event stream ([`PlayerEvent`]: time-pos / eof / state) flows back out.
//!     This is a FOUNDATION concern, not a later detail: eof + time-pos are
//!     exactly what drives queue-advance and the scrobble trigger (feature 1).
//!
//! [`NullPlayer::spawn`] is a REAL working actor over this exact boundary
//! (headless / tests), which proves the handle contract before mpv lands. The
//! Phase-1 `MpvPlayer` slots in behind the SAME [`PlayerHandle`] by swapping the
//! actor body for the mpv thread; nothing above it changes.

use crate::handler::reconcile::HeadKey;
use crate::event::QueueId;
use crate::model::SongId;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Margin added to mpv's `audio-buffer` before a drained stop: the sound server's
/// own quantum sits behind mpv's buffer.
const STOP_DRAIN_MARGIN_SECS: f64 = 0.15;
use tokio::sync::{mpsc, oneshot, watch};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlayState {
    #[default]
    Stopped,
    Playing,
    Paused,
}

/// The play state to REPORT outward (MPD `status`, MPRIS `PlaybackStatus`,
/// resume checkpoints). A media player with nothing loaded is Stopped, never
/// Playing/Paused, regardless of the raw backend state: an mpv started under
/// `--idle` can report not-paused before any file is loaded, and that must not
/// leak out as a phantom Playing. `has_current` is whether a current queue item
/// actually exists. This is the single source of truth for the idle guard.
pub fn effective_play_state(raw: PlayState, has_current: bool) -> PlayState {
    if has_current {
        raw
    } else {
        PlayState::Stopped
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PlayerError {
    #[error("player backend: {0}")]
    Backend(String),
    #[error("player actor is gone")]
    Gone,
}

/// What a BOUNDED cache dump actually produced. EVIDENCE, never a status.
///
/// `Ok(())` would be a lie here and that is measured, not theoretical.
/// `libmpv2::Mpv::command` is `mpv_err((), mpv_command_string(...))` - the success path
/// discards everything and yields `()`. The `"error":"success"` the design study saw is
/// the JSON IPC envelope, invisible through this API, and it was WRONG anyway: it
/// accompanied a zero-byte file after a warm switch destroyed 110 s of history. mpv's own
/// manual says the same prospectively - "If no data is cached at the given time range,
/// nothing may be dumped (creating a file with no packets)". So the reply carries what
/// can be checked instead of what mpv claims.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DumpOutcome {
    /// Bytes on disk, from a `metadata()` stat taken ON the actor thread immediately
    /// after the command returned - before any queue advance can land between the two.
    pub bytes: u64,
    /// The window actually requested (entry-relative seconds), echoed back so the sidecar
    /// records what was ASKED FOR rather than what a caller believed.
    pub start: f64,
    pub end: f64,
    /// `time-pos` as the actor read it in the same instant it resolved the window. The
    /// only position reading taken on the same thread as the dump itself, which is what a
    /// later ffmpeg re-cut needs to anchor against.
    pub pos_at_dump: f64,
    /// `time-pos` read immediately AFTER the dump, so a caller can see how far the
    /// playhead moved while the actor was blocked.
    pub pos_after: Option<f64>,
    /// Whether mpv still held the beginning of the entry.
    pub bof_cached: bool,
    /// WHOSE audio this is: the queue entry the ACTOR was holding at the instant it ran
    /// the dump, read on the actor thread from the same latch that stamps `TimePos`.
    ///
    /// Load-bearing, and the reason a caller must not trust its own snapshot: MPD `next`
    /// advances the handler's reported current IMMEDIATELY while the warm switch lands
    /// one to two seconds later, so a press inside that window snapshots the NEW entry
    /// and dumps the OLD entry's audio. Observed live, twice, in both directions, with
    /// the codec proving it - a sidecar naming an mp3 station over aac bytes. The
    /// caller compares this against what it snapshotted and refuses to label a segment
    /// it cannot attribute.
    pub entry: Option<QueueId>,
}

/// Why a cache dump produced nothing usable.
///
/// Deliberately NOT a new [`PlayerError`] variant: `PlayerError` is `pub`, flows through
/// `fade::FadeError::SinkError` and eleven handler signatures, and widening it would be a
/// blast radius for no gain. `TooThin` carrying `available` is load-bearing - it is what
/// lets a caller WAIT the deficit instead of refetching anything over the network.
#[derive(Debug, Clone, PartialEq)]
pub enum DumpFailure {
    /// Nothing is loaded, or the backend has no cache at all (the headless actor).
    NoEntry,
    /// The cache holds less than the caller's floor. No mpv command was spent.
    TooThin { available: f64 },
    /// mpv returned success and wrote a ZERO-BYTE file. The measured case.
    Empty,
    /// mpv refused the command.
    Backend(String),
    /// The actor is gone.
    Gone,
}

impl std::fmt::Display for DumpFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DumpFailure::NoEntry => write!(f, "nothing is loaded to capture from"),
            DumpFailure::TooThin { available } => {
                write!(f, "only {available:.0}s is buffered so far")
            }
            DumpFailure::Empty => write!(f, "the cache was emptied before the dump landed"),
            DumpFailure::Backend(e) => write!(f, "player backend: {e}"),
            DumpFailure::Gone => write!(f, "player actor is gone"),
        }
    }
}

impl std::error::Error for DumpFailure {}

/// A deck waiting on the network: sound was asked for and none can come until more
/// bytes arrive. Either the stream has not produced its first audio yet, or mpv paused
/// itself on an empty cache (`paused-for-cache`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Buffering {
    /// mpv's `cache-buffering-state` (0..=100): how far the refill has come. `None`
    /// while the stream is still connecting, when there is nothing to measure.
    pub pct: Option<u8>,
}

/// What one deck's current load is delivering, published by its actor. Reset by every
/// load, stop and end, so it never describes a track that is no longer there.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct DeckFlow {
    /// The current load's first audio has arrived. `loadfile` returning Ok says only
    /// that the load was queued; this is the signal that there is something to hear.
    pub sounding: bool,
    pub buffering: Option<Buffering>,
}

/// Events pushed OUT of the player actor. In the mpv impl these originate from
/// mpv's `time-pos` / `end-file` observations. The MPD server + a scrobble
/// driver subscribe to this stream.
#[derive(Debug, Clone)]
pub enum PlayerEvent {
    /// Current playback position, seconds. Emitted periodically while playing.
    ///
    /// `queue_id` is the LATCHED identity of the entry the actor is currently
    /// playing (stamped at load time, not derived from any mutable index). The
    /// enrichment join uses it to attribute a buffered position to the right
    /// entry even after an off-spine `next`/`prev`/`delete` repointed the current
    /// index. `None` only if nothing is latched.
    TimePos { pos: f64, queue_id: Option<QueueId> },
    /// The current track finished (natural end). Triggers queue-advance +
    /// scrobble submission. `song` is `None` for a raw stream (never scrobbled);
    /// `queue_id` is the latched entry identity, present for anything we play -
    /// so a mid-queue STREAM end still advances (emits `Eof { song: None,
    /// queue_id: Some(..) }`) instead of silently halting.
    Eof {
        song: Option<SongId>,
        queue_id: Option<QueueId>,
        /// True ONLY when a warmed continuation station AUTO-ADVANCED at this finishing
        /// track's natural EOF - the gapless handoff LANDED. The actor has already
        /// repointed its own latches onto the (now playing) station; the handler then
        /// ATTRIBUTES it as continuation-started (append the Stream row, repoint current,
        /// set the one-shot latch) instead of cold-starting. False on EVERY ordinary Eof
        /// and honest stop, where the handler cold-starts (or stops honestly) as slice 1.
        continuation_landed: bool,
        /// Whether this end was an ERROR rather than a natural end: an `EndFile(Error)`
        /// (a track that died AFTER a successful loadfile) or a top-level open failure
        /// (`is_active_load_failure` - where mpv actually reports a file it could not
        /// open, since loadfile's Ok is premature). False for a natural EOF and for the
        /// landed continuation handoff, which is a natural end by construction.
        ///
        /// Paired with `was_local` this is the offline store's SUSPECT signal: local
        /// bytes that fail to play are de-offered until a verified replacement lands.
        errored: bool,
        /// Whether the entry that just ended was playing LOCAL STORE BYTES rather than a
        /// network URL. Latched by the actor at load time (it rides `play_url` /
        /// a continuation warm into the actor and back out here), NEVER re-derived at
        /// processing time: the handler's `st.current` is repointed after the `play_url`
        /// await, so an interleaved play would misattribute a re-read.
        was_local: bool,
        /// True ONLY when this track ended because a CROSSFADE replaced it: the deck was
        /// silenced a beat before its own natural EOF, so the finish would otherwise be
        /// invisible - no TrackEnd edge, and no scrobble for a track that played through.
        ///
        /// It is a SUPPRESSION flag, and that is the load-bearing part. The crossfade has
        /// ALREADY moved the queue (its commit is the advance), so a consumer must
        /// publish the end and scrobble it but must NOT run `advance_on_eof` - doing both
        /// is the phantom double-advance that skips a track. False on every other Eof,
        /// where the advance is exactly what should happen.
        crossfaded: bool,
    },
    /// Play state changed (e.g. paused, stopped). Carries the id of the song the
    /// state applies to so the scrobbler is self-describing: it can start a
    /// now-playing on a NEW Playing id and attribute later `TimePos` to that
    /// latched id. `song`/`queue_id` are `None` on Stop (no current entry).
    StateChanged(PlayState, Option<SongId>, Option<QueueId>),
    /// A deck started or stopped waiting on the network, or its refill moved on by a
    /// visible step ([`BUFFERING_STEP_PCT`]). Low-rate, so clients can be woken on it.
    Buffering { queue_id: Option<QueueId>, buffering: Option<Buffering> },
    /// A post-decode audio LEVEL sample for the cosmetic HUD visualizer, read from
    /// the labelled `@viz` lavfi `astats` node at mpv's af-metadata cadence (~20 Hz).
    /// `rms_db`/`peak_db` are the RAW (pre-softvol) levels in dBFS; `gain_db` is the
    /// actor's current softvol gain (from `cur_vol`), so a subscriber recovers the
    /// AUDIBLE post-gain level as `rms_db + gain_db` (a startle-safe fade then reads
    /// as a genuine descent of the bars). Emitted best-effort via `try_send`
    /// (drop-on-Full): a stale level is harmless to lose and MUST NEVER wedge the
    /// actor. `NullPlayer` never emits it; a filter failure degrades to no Viz.
    Viz {
        rms_db: f32,
        peak_db: f32,
        gain_db: f32,
        playing: bool,
    },
    /// Live ICY/Icecast now-playing metadata for the current RAW STREAM entry,
    /// scraped from mpv's `metadata` property map (keys `icy-name` / `icy-title`).
    /// Fires once when mpv connects to the stream and again on every mid-stream ICY
    /// title change (a new track on the station), so - unlike the ~20 Hz Viz /
    /// TimePos taps - it is a LOW-RATE, per-track LABEL and rides the guaranteed
    /// `blocking_send`, never a droppable `try_send`: a dropped now-playing line
    /// would leave a stale title. `name` is the station (icy-name), `title` the
    /// now-playing line (icy-title); either may be `None`. `queue_id` is the LATCHED
    /// entry identity, so a consumer can only ever decorate the stream entry the
    /// metadata belongs to. `NullPlayer` never emits it; a non-ICY stream never
    /// fires it (the URL fallback stays).
    StreamMetadata {
        queue_id: Option<QueueId>,
        name: Option<String>,
        title: Option<String>,
        /// The station's ICY self-description (`icy-genre` / `icy-description`),
        /// verbatim and trimmed; junk filtering is the station-metadata cache's job
        /// ([`crate::station_meta::clean_icy_value`]). Task wxpnbso.
        genre: Option<String>,
        description: Option<String>,
    },
}

/// Live now-playing metadata scraped from an HTTP ICY (Icecast/SHOUTcast) stream's
/// `metadata` property. `name` is the station identity (icy-name); `title` is the
/// current now-playing line (icy-title, an "Artist - Track" string). Either may be
/// absent - a stream can advertise one without the other. Mirrors real MPD, which
/// puts the station in `Name:` and the now-playing in `Title:`.
///
/// The SPLIT tag fields below carry a RECOGNIZED hit's structured metadata (task
/// 5578wi6). ICY only ever yields `name`/`title`, so they stay `None` on that path;
/// a songrec hit fills them so `currentsong` can emit real `Artist`/`Album`/`Date`/
/// `Genre` tags instead of collapsing the artist into the `Title` line (which is
/// what left MPRIS clients showing "Unknown artist").
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StreamMeta {
    pub name: Option<String>,
    pub title: Option<String>,
    /// The recognized performing artist, for the `Artist` tag.
    pub artist: Option<String>,
    /// The recognized track title WITHOUT the artist prefix, for the `Title` tag
    /// when a split rendering is wanted.
    pub track_title: Option<String>,
    /// The recognized album, for the `Album` tag.
    pub album: Option<String>,
    /// The recognized release year/date, for the `Date` tag.
    pub date: Option<String>,
    /// The recognized primary genre, for the `Genre` tag.
    pub genre: Option<String>,
    /// The recognized record label, for the `Label` tag.
    pub label: Option<String>,
}

/// Commands sent INTO the player actor. Each carries a `oneshot` for its reply,
/// so the caller-facing methods on [`PlayerHandle`] are `&self` + `await`.
///
/// `allow(dead_code)`: `PlayUrl.url` and `SetVolume.vol` are part of the locked
/// command contract but the headless `NullPlayer` actor ignores them; the mpv
/// actor (next-phase) reads both (loadfile(url) / set_property("volume", vol)).
#[allow(dead_code)]
enum PlayerCommand {
    PlayUrl {
        /// The song id to attribute playback to, or `None` for a raw stream
        /// (internet radio) that must never be scrobbled.
        song: Option<SongId>,
        /// The stable queue-entry identity to LATCH so every subsequent event
        /// (TimePos/StateChanged/Eof) is attributed to this exact entry.
        queue_id: Option<QueueId>,
        url: String,
        /// Whether `url` is a LOCAL offline-store path. LATCHED beside the identity so
        /// a later [`PlayerEvent::Eof`] can report `was_local` without anyone re-reading
        /// mutable handler state (see the event's doc).
        local: bool,
        /// Where to start, seconds into the file: a per-file `start=` option on the
        /// load itself, so the first buffer is already at that position (no audible
        /// seek after the fact). `None` starts from the top.
        start: Option<f64>,
        /// Load FROZEN: pause is set before the load and never released, so the
        /// file neither sounds nor advances (a paused restore). Reports Paused.
        paused: bool,
        reply: oneshot::Sender<Result<(), PlayerError>>,
    },
    /// Emit this deck's entry's [`PlayerEvent::Eof`] with `crossfaded: true`, then
    /// forget the latch - the "this track was replaced by a crossfade" report.
    ///
    /// A crossfaded-out track ENDS but is not stopped by the listener and never reaches
    /// its own natural EOF (the promotion silences the deck a beat before it would), so
    /// without this the finish is invisible: no TrackEnd edge, and no scrobble for a
    /// track that played to the end. The flag is what keeps that from becoming a
    /// double-advance - the crossfade already moved the queue, so the director publishes
    /// and scrobbles the finish WITHOUT running the advance.
    EmitCrossfadedEof {
        reply: oneshot::Sender<Result<(), PlayerError>>,
    },
    /// Re-publish this deck's `StateChanged(Playing)` for the entry it carries, when it
    /// is playing. A REVERSED overlap hands the head back to a deck that never stopped,
    /// so it emits no edge of its own; without this the director stays latched on the
    /// abandoned incoming leg and drops every tick of the real head (elapsed froze).
    Reannounce {
        reply: oneshot::Sender<Result<(), PlayerError>>,
    },
    /// Drop a parked (warmed) continuation entry WITHOUT switching to it:
    /// `playlist-clear` (removes the appended entry, KEEPS the current playing entry)
    /// and restore `keep-open=no` so the current track's own natural EOF once again
    /// auto-ends exactly like a plain single-entry track. Idempotent and best-effort:
    /// with no warm entry it is a harmless no-op.
    DropWarm {
        reply: oneshot::Sender<Result<(), PlayerError>>,
    },
    /// Warm (prefetch) the end-of-queue CONTINUATION station behind a finite current
    /// track for a GAPLESS handoff: `playlist-clear` then `loadfile ... append`, with
    /// keep-open `no`, because here the current's EOF auto-advancing into the appended
    /// entry IS the feature (the gapless continuation handoff). On Ok the actor latches
    /// [`WarmKind::Continuation`] with the station's queue id + url so the `EndFile(Eof)`
    /// arm can ATTRIBUTE the landed advance (emit the finishing track's Eof with
    /// `continuation_landed: true` and repoint its own latches onto the station). Purely
    /// best-effort: an append failure leaves NO warm so `advance_on_eof`'s slice-1
    /// cold-start remains the load-bearing floor.
    PrefetchContinuation {
        url: String,
        queue_id: QueueId,
        /// The warm target's SONG identity, `None` for a station.
        ///
        /// Load-bearing rather than cosmetic: the attribution below latches this as the
        /// actor's `current`, and `current` is what every downstream TrackEnd and
        /// SCROBBLE is attributed to. A station is deliberately id-less (it must never
        /// scrobble), but a warmed QUEUE TRACK is an ordinary library song, and dropping
        /// its id here would make every gapless advance silently unscrobbled - the
        /// listening history quietly losing exactly the tracks that played best.
        song: Option<SongId>,
        /// Whether the warmed target resolves to bytes already on disk, so the local
        /// latch travels with the entry across the gapless handoff.
        local: bool,
        reply: oneshot::Sender<Result<(), PlayerError>>,
    },
    /// Dump a BOUNDED PAST window of the current entry's demuxer cache to `path` as a
    /// bitstream copy. The end is ALWAYS a finite number.
    ///
    /// THE ONE FAILURE WITH NO RUNTIME RECOVERY, stated here because this is where a
    /// future edit would introduce it: the continuous-append form of the mpv command
    /// (a literal `no` where the end bound goes) returns only when playback STOPS, and
    /// libmpv2 4.1.0 re-exports neither `mpv_command_async` nor `mpv_abort_async_command`
    /// (both exist in libmpv2-sys and neither is wrapped). Issuing it would permanently
    /// wedge the thread that drives EOF and queue advance, with no way back short of
    /// restarting the daemon. It is made UNREPRESENTABLE here - `back` and `fwd` are
    /// plain `f64` with no `Option` and no sentinel, and the arm formats both resolved
    /// bounds with `{:.3}` - and a source-text guard test pins that shut.
    ///
    /// The window is resolved ON THE ACTOR from a `time-pos` and a `demuxer-cache-state`
    /// it reads itself, rather than passed in absolute: the only position a caller can
    /// see is `HypodjHandler::last_elapsed_secs`, a lossy ~1 Hz copy off a droppable
    /// broadcast, which is good enough to choose a generous window and not good enough to
    /// be a cut anchor.
    DumpCache {
        /// Seconds of PAST to ask for, relative to the actor's own `time-pos`.
        back: f64,
        /// Seconds of FUTURE, clamped on the actor to what the forward cache holds.
        fwd: f64,
        /// The span cap, seconds. Applied AFTER the cache-state read so neither a config
        /// typo nor a caller can widen the actor's blocking budget.
        max_secs: f64,
        /// The floor below which the dump is refused without spending an mpv command.
        min_secs: f64,
        /// Where mpv writes. mpv writes it from its OWN thread; the caller renames.
        path: std::path::PathBuf,
        reply: oneshot::Sender<Result<DumpOutcome, DumpFailure>>,
    },
    /// TEST-ONLY: make the actor emit a natural `Eof` for the latched entry
    /// (mirrors an mpv `EndFile(Eof)`), so a director test can drive a queue
    /// boundary headlessly without a real mpv end-of-stream.
    #[cfg(test)]
    TestEof,
    /// TEST-ONLY: script the null actor's network. `cold` makes every later remote load
    /// wait for its first audio; `flow` publishes a feed state now.
    #[cfg(test)]
    TestFlow { cold: bool, flow: Option<DeckFlow>, reply: oneshot::Sender<Result<(), PlayerError>> },
    /// TEST-ONLY: read what this deck is ACTUALLY doing, from mpv itself (the
    /// transition witness samples it). Read-only: no property is written.
    #[cfg(test)]
    WitnessProbe(oneshot::Sender<DeckProbe>),
    /// Read what this deck is audibly doing (see [`Audibility`]). Read-only.
    Audibility(oneshot::Sender<Audibility>),
    Pause(oneshot::Sender<Result<(), PlayerError>>),
    Resume(oneshot::Sender<Result<(), PlayerError>>),
    Stop(oneshot::Sender<Result<(), PlayerError>>),
    /// Stop only once what is already buffered has played out. Replies at once (the
    /// caller never waits on the drain), then holds the actor for the output latency
    /// before stopping, so any command sent after it (a re-arm of this deck) still
    /// runs after the stop. For a deck whose gain was just taken to zero: mpv applies
    /// a volume change ahead of its output buffer, so a plain stop cuts the last
    /// buffered stretch of the fade, still audible, and that cut is a click.
    StopDrained(oneshot::Sender<Result<(), PlayerError>>),
    Seek {
        secs: f64,
        reply: oneshot::Sender<Result<(), PlayerError>>,
    },
    SetVolume {
        vol: u8,
        reply: oneshot::Sender<Result<(), PlayerError>>,
    },
    /// Fractional volume set, used by the sub-dB fade envelope (see
    /// [`crate::fade`]). Distinct from `SetVolume(u8)` because mpv's softvol is
    /// CUBIC (gain = (vol/100)^3), so a fade must step in equal-dB and invert the
    /// cube to fractional mpv volume - a u8 step 0..=100 is the fast-then-plunge
    /// startle curve the fade design forbids. This is the seam BELOW the dB sink.
    SetVolumeF64 {
        vol: f64,
        reply: oneshot::Sender<Result<(), PlayerError>>,
    },
}

/// Perceptual floor of the mpv softvol curve, in dB. At or below this the fade
/// driver treats the signal as silence (mpv volume 0). Keeping the domain
/// bottomed at a finite -60 dB (rather than -inf) is what lets the schedule math
/// stay finite: `mpv_volume_to_db(0)` returns this, never negative infinity.
pub(crate) const SYNTH_FLOOR_DB: f64 = -60.0;

/// Invert the cubic softvol curve: perceptual dB -> mpv `volume` (0..=100).
///
/// mpv softvol applies gain = (volume/100)^3, so dB = 60*log10(volume/100) and
/// the inverse is volume = 100 * 10^(dB/60). At or below [`SYNTH_FLOOR_DB`] we
/// snap to 0 (true silence); above 0 dB we clamp to 100 (no boost). Sanity:
/// 0 dB -> 100, -18.06 dB -> ~50, -36.12 dB -> ~25, floor -> 0.
pub(crate) fn db_to_mpv_volume(db: f64) -> f64 {
    if db <= SYNTH_FLOOR_DB {
        return 0.0;
    }
    (100.0 * 10f64.powf(db / 60.0)).clamp(0.0, 100.0)
}

/// The forward cubic softvol mapping: mpv `volume` (0..=100) -> perceptual dB.
/// `vol <= 0` maps to [`SYNTH_FLOOR_DB`] (a finite floor, NOT -inf) so a fade
/// resumed from silence never feeds negative infinity into the schedule math.
pub(crate) fn mpv_volume_to_db(vol: f64) -> f64 {
    if vol <= 0.0 {
        return SYNTH_FLOOR_DB;
    }
    60.0 * (vol / 100.0).log10()
}

/// A silent, not-playing Viz frame. The af-metadata arm only emits while audio is
/// decoding, so pause/stop/EOF must push ONE resting frame or the client's
/// latest-wins viz slot keeps the last playing=true level and freezes the level
/// field lit. `rms_db`/`peak_db` sit at the silence floor and `playing = false`, so
/// the client targets the resting hairline regardless of the reported level.
fn resting_viz(cur_vol: f64) -> PlayerEvent {
    PlayerEvent::Viz {
        rms_db: -120.0,
        peak_db: -120.0,
        gain_db: mpv_volume_to_db(cur_vol) as f32,
        playing: false,
    }
}

/// One deck's channel ends: an actor to command, and the state it publishes.
#[derive(Clone)]
struct DeckLink {
    cmd_tx: mpsc::Sender<PlayerCommand>,
    state_rx: watch::Receiver<PlayState>,
    flow_rx: watch::Receiver<DeckFlow>,
    /// Interrupts the actor's blocking `wait_event` so a command is served NOW rather
    /// than at mpv's next event. `None` for actors that do not block (the null player).
    waker: Option<MpvWaker>,
}

impl DeckLink {
    /// Queue `cmd` on this deck and wake its actor. Every command goes through here:
    /// the actor drains commands only between `wait_event` returns, so without the wake
    /// a command waits up to that timeout (100 ms) for an unrelated mpv event. That
    /// latency is paid PER COMMAND, and a crossfade step is two of them, so a 1.5 s
    /// envelope of 25 ms steps stretched past 3.5 s.
    async fn send(&self, cmd: PlayerCommand) -> Result<(), mpsc::error::SendError<PlayerCommand>> {
        self.cmd_tx.send(cmd).await?;
        if let Some(w) = &self.waker {
            w.wake();
        }
        Ok(())
    }
}

/// A thread-safe `mpv_wakeup` for one actor's handle. The raw handle is only ever
/// touched under the mutex, and the actor clears it (under the same mutex) before the
/// `Mpv` is destroyed, so a wake racing the actor's exit finds `None` instead of a
/// freed handle.
#[derive(Clone)]
pub(crate) struct MpvWaker(Arc<std::sync::Mutex<Option<MpvCtx>>>);

/// The raw handle, asserted `Send` so the waker can cross threads. Sound because
/// `mpv_wakeup` is documented thread-safe and every use is guarded as above.
struct MpvCtx(std::ptr::NonNull<libmpv2_sys::mpv_handle>);
// SAFETY: see MpvCtx; the pointer is only dereferenced by libmpv's thread-safe
// mpv_wakeup, under the MpvWaker mutex, while the owning Mpv is alive.
unsafe impl Send for MpvCtx {}

impl MpvWaker {
    pub(crate) fn new(mpv: &libmpv2::Mpv) -> Self {
        MpvWaker(Arc::new(std::sync::Mutex::new(Some(MpvCtx(mpv.ctx)))))
    }

    pub(crate) fn wake(&self) {
        if let Some(ctx) = self.0.lock().unwrap().as_ref() {
            // SAFETY: the handle is alive while it is Some (cleared before drop).
            unsafe { libmpv2_sys::mpv_wakeup(ctx.0.as_ptr()) };
        }
    }

    /// Called by the actor before its `Mpv` drops.
    pub(crate) fn retire(&self) {
        *self.0.lock().unwrap() = None;
    }
}

/// The cloneable handle every other layer holds. Cheap to clone (just channel
/// senders + a watch receiver). This is the whole public player surface.
///
/// ONE handle, one or TWO decks. A crossfade needs two sources audible at once and
/// mpv gives one gain per context, so the pair is the only way to overlap; but every
/// existing command still addresses exactly one deck - the ACTIVE one, the deck that
/// owns the queue's identity - so pause, resume, seek, the glide, the sleep fade, the
/// warm-skip prefetch and the gapless continuation all read and behave precisely as
/// they did with a single deck. The second deck is inert except during the seconds a
/// crossfade is actually running.
///
/// A single-deck handle (the null player, and mpv with crossfade off) is not a
/// degraded pair: `crossfade_arm` refuses, the handler falls back to today's proven
/// duck-swap skip, and nothing else in the tree can tell the difference.
#[derive(Clone)]
pub struct PlayerHandle {
    /// One entry for a single-deck player, two for a crossfading pair. Never empty.
    decks: Arc<Vec<DeckLink>>,
    /// Index into `decks` of the deck that currently owns the queue's identity.
    /// Flipped ONLY by [`crossfade_commit`](Self::crossfade_commit).
    active: Arc<AtomicUsize>,
    /// How long after a commanded gain it is actually what plays (see
    /// [`GAIN_SETTLE`]): zero for a deck with no audio path (the null player).
    settle: Duration,
}

impl PlayerHandle {
    /// The time from a commanded gain to the room hearing it. A fade's terminal (a
    /// freeze, a stop, a load at the trough) waits this out after its last step, so
    /// it never cuts audio that is still sounding at an earlier gain.
    pub fn gain_settle(&self) -> Duration {
        self.settle
    }

    /// The deck every ordinary command addresses.
    fn deck(&self) -> &DeckLink {
        // `active` is only ever written with an index this handle produced from
        // `decks.len()`, so the index is in range by construction.
        &self.decks[self.active.load(Ordering::Acquire) % self.decks.len()]
    }

    /// The other deck, when there is one: the crossfade's incoming side.
    fn spare(&self) -> Option<&DeckLink> {
        if self.decks.len() < 2 {
            return None;
        }
        Some(&self.decks[(self.active.load(Ordering::Acquire) + 1) % self.decks.len()])
    }

    /// TEST-ONLY: every deck's play state, so a test can observe the ONE thing a single
    /// deck cannot do - two sources playing at the same instant.
    #[cfg(test)]
    pub(crate) fn deck_states(&self) -> Vec<PlayState> {
        self.decks.iter().map(|d| *d.state_rx.borrow()).collect()
    }

    /// What the ACTIVE deck's load is delivering.
    pub(crate) fn flow(&self) -> DeckFlow {
        *self.deck().flow_rx.borrow()
    }

    /// What the INCOMING deck's load is delivering (the default with one deck).
    pub(crate) fn incoming_flow(&self) -> DeckFlow {
        self.spare().map(|d| *d.flow_rx.borrow()).unwrap_or_default()
    }

    /// The INCOMING deck's play state: Stopped once its load has failed.
    pub(crate) fn incoming_state(&self) -> PlayState {
        self.spare().map(|d| *d.state_rx.borrow()).unwrap_or(PlayState::Stopped)
    }

    /// Resolves once a crossfade armed on the incoming deck has a reason to start: that
    /// deck's first audio arrived, or the outgoing one ended and there is nothing left to
    /// hold. Bound to the two decks as they stand now, and owns its receivers, so a task
    /// can await it without holding the handle.
    pub(crate) fn incoming_ready(&self) -> impl std::future::Future<Output = ()> + Send + 'static {
        let mut out = self.deck().state_rx.clone();
        let inn = self.spare().map(|d| d.flow_rx.clone());
        async move {
            let sounding = async {
                let heard = match inn {
                    Some(mut rx) => rx.wait_for(|f| f.sounding).await.is_ok(),
                    None => false,
                };
                // An actor that went away never sounds; the caller's bound decides.
                if !heard {
                    std::future::pending::<()>().await;
                }
            };
            tokio::select! {
                _ = sounding => {}
                _ = out.wait_for(|s| *s == PlayState::Stopped) => {}
            }
        }
    }

    /// TEST-ONLY: script deck `i`'s network (see [`PlayerCommand::TestFlow`]).
    #[cfg(test)]
    pub(crate) async fn test_flow(&self, i: usize, cold: bool, flow: Option<DeckFlow>) {
        Self::request_on(&self.decks[i], |reply| PlayerCommand::TestFlow { cold, flow, reply })
            .await
            .expect("the null actor answers");
    }

    /// Whether this handle can actually overlap two sources - i.e. whether a
    /// crossfade is available at all. The handler asks BEFORE it commits to the
    /// crossfade shape, so a single-deck player takes the duck-swap path rather than
    /// discovering the refusal at the trough.
    pub fn can_crossfade(&self) -> bool {
        self.decks.len() >= 2
    }

    /// Load `url` on the IDLE deck, silent, and start it playing.
    ///
    /// Silent FIRST, then load, then play: the incoming deck must not be audible for
    /// even one buffer before the envelope owns it, and mpv's softvol persists across
    /// `loadfile`, so setting the gain before the load is what makes that airtight.
    ///
    /// The identity latches ride in exactly like [`play_url`](Self::play_url), so when
    /// the deck is later promoted it already reports the right song, queue entry and
    /// locality - the promotion is a bookkeeping flip, not a re-identification.
    ///
    /// Does NOT flip `active`: through the whole transition the OUTGOING deck still
    /// owns the identity, so a supersede that aborts mid-crossfade leaves a deck that
    /// is playing what the queue says it is playing.
    pub(crate) async fn crossfade_arm(
        &self,
        _key: &HeadKey,
        song: Option<SongId>,
        queue_id: Option<QueueId>,
        url: &str,
        local: bool,
        start: Option<f64>,
    ) -> Result<(), PlayerError> {
        let Some(spare) = self.spare().cloned() else {
            return Err(PlayerError::Backend("no second deck to crossfade with".into()));
        };
        Self::request_on(&spare, |reply| PlayerCommand::SetVolumeF64 { vol: 0.0, reply }).await?;
        Self::request_on(&spare, |reply| PlayerCommand::PlayUrl {
            song,
            queue_id,
            url: url.to_string(),
            local,
            start,
            paused: false,
            reply,
        })
        .await
    }

    /// Promote the incoming deck and silence the outgoing one.
    ///
    /// Ordered flip-then-stop: `active` moves first, so from the instant the outgoing
    /// deck is told to stop, its `EndFile(Stop)` and any late event it emits belong to
    /// a deck nothing is reading as current. The incoming deck is already at the
    /// baseline (the envelope's last step put it there), so nothing is re-asserted and
    /// there is no seam to hear.
    /// `attribute_finish` says whether the outgoing track PLAYED OUT rather than being
    /// abandoned. A boundary crossfade replaces a track a beat before its natural end, so
    /// that track finished and must be published and scrobbled - which only happens if
    /// the deck says so, because the stop below yields `EndFile(Stop)` and a Stop is
    /// deliberately not an Eof. A SKIP crossfade passes `false`: the outgoing track was
    /// abandoned mid-play, exactly as it is on today's dip path, and inventing a finish
    /// for it would scrobble music he skipped.
    pub(crate) async fn crossfade_commit(
        &self,
        _key: &HeadKey,
        attribute_finish: bool,
    ) -> Result<(), PlayerError> {
        if self.decks.len() < 2 {
            return Err(PlayerError::Backend("no second deck to promote".into()));
        }
        let outgoing = self.deck().clone();
        if attribute_finish {
            let _ =
                Self::request_on(&outgoing, |reply| PlayerCommand::EmitCrossfadedEof { reply })
                    .await;
        }
        self.active.fetch_add(1, Ordering::AcqRel);
        // Drained: the outgoing leg's last gains are still in its output buffer.
        Self::request_on(&outgoing, PlayerCommand::StopDrained).await
    }

    /// Re-publish the Playing edge of one deck of the pair (`active`: the deck owning the
    /// identity, else the spare). Engine-only: a reversed overlap names which leg is the
    /// head again, so the director re-latches the row the room is actually playing.
    pub(crate) async fn reannounce(&self, _key: &HeadKey, active: bool) -> Result<(), PlayerError> {
        let deck = if active { Some(self.deck().clone()) } else { self.spare().cloned() };
        match deck {
            Some(d) => Self::request_on(&d, |reply| PlayerCommand::Reannounce { reply }).await,
            None => Ok(()),
        }
    }

    /// Abandon a crossfade WITHOUT promoting: stop the incoming deck and leave the
    /// outgoing one exactly where it is. The caller still owns restoring the outgoing
    /// gain to the baseline - this only guarantees the other deck goes quiet, which is
    /// the half that must never be skipped (two decks left audible is the one outcome
    /// worse than either alone).
    pub(crate) async fn crossfade_abort(&self, _key: &HeadKey) -> Result<(), PlayerError> {
        let Some(spare) = self.spare().cloned() else {
            return Ok(());
        };
        Self::request_on(&spare, PlayerCommand::Stop).await
    }

    /// Retire the spare deck after a REVERSED overlap landed: its gain is already zero,
    /// so it stops once its buffered tail has drained (see `StopDrained`).
    pub(crate) async fn crossfade_retire(&self, _key: &HeadKey) -> Result<(), PlayerError> {
        let Some(spare) = self.spare().cloned() else {
            return Ok(());
        };
        Self::request_on(&spare, PlayerCommand::StopDrained).await
    }

    /// A one-deck handle: no crossfade, every command to the one actor.
    fn single(
        cmd_tx: mpsc::Sender<PlayerCommand>,
        state_rx: watch::Receiver<PlayState>,
        flow_rx: watch::Receiver<DeckFlow>,
    ) -> Self {
        PlayerHandle {
            decks: Arc::new(vec![DeckLink { cmd_tx, state_rx, flow_rx, waker: None }]),
            active: Arc::new(AtomicUsize::new(0)),
            settle: Duration::ZERO,
        }
    }

    /// A two-deck handle. Deck 0 starts active; the pair alternates from there.
    fn pair(links: Vec<DeckLink>) -> Self {
        PlayerHandle { decks: Arc::new(links), active: Arc::new(AtomicUsize::new(0)), settle: Duration::ZERO }
    }

    async fn request_on<F>(deck: &DeckLink, make: F) -> Result<(), PlayerError>
    where
        F: FnOnce(oneshot::Sender<Result<(), PlayerError>>) -> PlayerCommand,
    {
        let (tx, rx) = oneshot::channel();
        deck.send(make(tx)).await.map_err(|_| PlayerError::Gone)?;
        rx.await.map_err(|_| PlayerError::Gone)?
    }
}

impl PlayerHandle {
    /// Write both decks' gains as one step of an overlap: `active_db` to the deck that
    /// owns the identity, `spare_db` to the other. Engine-only (it is how an overlap,
    /// forward or reversed, drives the pair); the crossfade never learns mpv's softvol
    /// curve, the cube inversion lives below the dB seam here as for the single gain.
    pub(crate) async fn set_deck_pair_db(
        &self,
        _key: &HeadKey,
        active_db: f64,
        spare_db: f64,
    ) -> Result<(), PlayerError> {
        let out = self.deck().clone();
        let inc = self.spare().cloned();
        let out_vol = db_to_mpv_volume(active_db);
        let in_vol = db_to_mpv_volume(spare_db);
        {
            // The INCOMING leg first. If the pair is ever momentarily inconsistent -
            // two property writes can never be one atom - the harmless order is the one
            // that briefly holds the total slightly LOW, which is inaudible, rather than
            // slightly high, which is the loudness bump the equal-power curve exists to
            // rule out.
            if let Some(inc_deck) = inc {
                Self::request_on(&inc_deck, |reply| PlayerCommand::SetVolumeF64 {
                    vol: in_vol,
                    reply,
                })
                .await?;
            }
            Self::request_on(&out, |reply| PlayerCommand::SetVolumeF64 { vol: out_vol, reply })
                .await
        }
    }
}

impl PlayerHandle {
    /// Load a resolved stream URL and begin playback. `song` is `Some(id)` for a
    /// library track (scrobbled) or `None` for a raw internet-radio stream
    /// (never scrobbled - the player emits no id-bearing now-playing/eof for it).
    ///
    /// `local` says whether `url` is an offline-store PATH rather than a network URL;
    /// the actor latches it beside the identity so a later [`PlayerEvent::Eof`] carries
    /// `was_local` (the offline store's suspect attribution).
    pub(crate) async fn play_url(
        &self,
        _key: &HeadKey,
        song: Option<SongId>,
        queue_id: Option<QueueId>,
        url: &str,
        local: bool,
    ) -> Result<(), PlayerError> {
        self.play_url_at(_key, song, queue_id, url, local, None, false).await
    }

    /// [`play_url`](Self::play_url) starting `start` seconds into the file, as a
    /// per-file `start=` option on the load itself (see [`PlayerCommand::PlayUrl`]),
    /// so the playhead is already there when the file opens. A seek issued right
    /// after a load races the open and is lost; this cannot be.
    pub(crate) async fn play_url_at(
        &self,
        _key: &HeadKey,
        song: Option<SongId>,
        queue_id: Option<QueueId>,
        url: &str,
        local: bool,
        start: Option<f64>,
        paused: bool,
    ) -> Result<(), PlayerError> {
        self.request(|reply| PlayerCommand::PlayUrl {
            song,
            queue_id,
            url: url.to_string(),
            local,
            start,
            paused,
            reply,
        })
        .await
    }

    /// Drop a parked (warmed) entry without switching to it (see
    /// [`PlayerCommand::DropWarm`]), so a stale warm cannot auto-advance behind the
    /// still-playing current track.
    /// Best-effort + idempotent: the caller IGNORES the result.
    pub async fn drop_warm(&self) -> Result<(), PlayerError> {
        self.request(|reply| PlayerCommand::DropWarm { reply }).await
    }

    /// Warm the end-of-queue CONTINUATION station for a gapless handoff (see
    /// [`PlayerCommand::PrefetchContinuation`]). `queue_id` is the identity the
    /// handler will attribute the landed advance to. Best-effort: an Err just leaves
    /// the slice-1 cold-start as the floor.
    pub async fn prefetch_continuation(
        &self,
        url: &str,
        queue_id: QueueId,
        song: Option<SongId>,
        local: bool,
    ) -> Result<(), PlayerError> {
        self.request(|reply| PlayerCommand::PrefetchContinuation {
            url: url.to_string(),
            queue_id,
            song: song.clone(),
            local,
            reply,
        })
        .await
    }

    /// TEST-ONLY: one [`DeckProbe`] per deck, in deck order, plus the active deck's
    /// index. A deck that does not answer reads as the default (silent, nothing loaded).
    #[cfg(test)]
    pub(crate) async fn witness_probe(&self) -> (Vec<DeckProbe>, usize) {
        let mut out = Vec::with_capacity(self.decks.len());
        for d in self.decks.iter() {
            let (tx, rx) = oneshot::channel();
            let probe = if d.send(PlayerCommand::WitnessProbe(tx)).await.is_ok() {
                rx.await.unwrap_or_default()
            } else {
                DeckProbe::default()
            };
            out.push(probe);
        }
        (out, self.active.load(Ordering::Acquire) % self.decks.len())
    }

    /// TEST-ONLY: drive a natural end-of-file for the latched entry.
    #[cfg(test)]
    pub(crate) async fn test_emit_eof(&self) -> Result<(), PlayerError> {
        let (tx, rx) = oneshot::channel::<()>();
        // TestEof carries no reply; use a throwaway to keep `request` shape simple.
        drop(tx);
        drop(rx);
        self.deck()
            .send(PlayerCommand::TestEof)
            .await
            .map_err(|_| PlayerError::Gone)
    }

    pub async fn pause(&self) -> Result<(), PlayerError> {
        self.request(PlayerCommand::Pause).await
    }

    pub async fn resume(&self) -> Result<(), PlayerError> {
        self.request(PlayerCommand::Resume).await
    }

    pub async fn stop(&self) -> Result<(), PlayerError> {
        self.request(PlayerCommand::Stop).await
    }

    /// The ACTIVE deck's [`Audibility`], `None` when it does not answer. For the
    /// journal: a transport act logs what the deck that carries the head sounds like.
    pub(crate) async fn audibility(&self) -> Option<Audibility> {
        let (tx, rx) = oneshot::channel();
        self.deck().send(PlayerCommand::Audibility(tx)).await.ok()?;
        rx.await.ok()
    }

    /// Seek to absolute position in seconds.
    pub async fn seek(&self, secs: f64) -> Result<(), PlayerError> {
        self.request(|reply| PlayerCommand::Seek { secs, reply }).await
    }

    /// Set volume; `0..=100` to match MPD's range.
    ///
    /// This is the EXTERNAL (MPD/MPRIS) volume seam: its integer 0..=100 IS the
    /// cubic softvol control, exactly what a user's `setvol` expects. Sub-dB fade
    /// envelopes must NOT step this integer (that is the fast-then-plunge startle
    /// curve); they use [`set_volume_f64`](Self::set_volume_f64) with
    /// [`db_to_mpv_volume`] instead. Manual `setvol` cancels any in-flight fade
    /// first (see the handler), so the two never fight.
    pub async fn set_volume(&self, vol: u8) -> Result<(), PlayerError> {
        self.request(|reply| PlayerCommand::SetVolume { vol, reply })
            .await
    }

    /// Set a FRACTIONAL mpv volume (0.0..=100.0). The fade envelope drives this
    /// through the [`VolumeSink`](crate::fade::VolumeSink) impl so it can invert
    /// the cubic softvol curve and step in equal perceptual dB. Not for external
    /// callers - use [`set_volume`](Self::set_volume) for user-facing volume.
    pub async fn set_volume_f64(&self, vol: f64) -> Result<(), PlayerError> {
        self.request(|reply| PlayerCommand::SetVolumeF64 { vol, reply })
            .await
    }

    /// Always-current play state snapshot (no round-trip to the actor).
    pub fn state(&self) -> PlayState {
        *self.deck().state_rx.borrow()
    }

    /// Subscribe to state changes (e.g. for `idle player` in the MPD layer).
    pub fn subscribe_state(&self) -> watch::Receiver<PlayState> {
        self.deck().state_rx.clone()
    }

    /// Dump the last `back` seconds (plus up to `fwd` seconds of whatever the forward
    /// cache already holds) of the current entry to `path`, bounded by `max_secs` and
    /// refused below `min_secs`.
    ///
    /// The FIRST value-returning player command in the tree, which is why it is a
    /// separate helper rather than a change to [`Self::request`]: that helper's reply is
    /// hard-pinned to `Result<(), PlayerError>` and widening it would touch all eleven
    /// call sites.
    ///
    /// COST: one synchronous `mpv_command_string` on the actor thread, so `wait_event` is
    /// not called for its duration - measured at ~45 ms for an 8-minute mp3 window at
    /// ~350 MB/s, and bounded by `max_secs`. Affordable against the fade driver's 250 ms
    /// `min_slew` and the ~20 Hz property cadence. What is NOT affordable is a QUEUE of
    /// these: the actor's command arm `continue`s without pumping events, so a burst
    /// starves EOF for the sum of its dumps. Callers must single-flight (the handler's
    /// `taping` flag), never loop.
    pub async fn dump_cache(
        &self,
        back: f64,
        fwd: f64,
        max_secs: f64,
        min_secs: f64,
        path: &std::path::Path,
    ) -> Result<DumpOutcome, DumpFailure> {
        let (tx, rx) = oneshot::channel();
        self.deck()
            .send(PlayerCommand::DumpCache {
                back,
                fwd,
                max_secs,
                min_secs,
                path: path.to_path_buf(),
                reply: tx,
            })
            .await
            .map_err(|_| DumpFailure::Gone)?;
        rx.await.map_err(|_| DumpFailure::Gone)?
    }

    async fn request<F>(&self, make: F) -> Result<(), PlayerError>
    where
        F: FnOnce(oneshot::Sender<Result<(), PlayerError>>) -> PlayerCommand,
    {
        Self::request_on(self.deck(), make).await
    }
}

/// A handler-less deck for the probe binaries (see [`MpvPlayer::spawn_probe`]).
pub struct ProbeDeck(PlayerHandle);

impl ProbeDeck {
    pub async fn play_url(&self, song: Option<SongId>, url: &str) -> Result<(), PlayerError> {
        self.0.play_url(crate::handler::reconcile::probe_key(), song, None, url, false).await
    }

    pub fn state(&self) -> PlayState {
        self.0.state()
    }

    pub async fn stop(&self) -> Result<(), PlayerError> {
        self.0.stop().await
    }
}

/// A no-op player ACTOR over the real [`PlayerHandle`] boundary. Used to exercise
/// the handle contract and the MPD layer without an audio device (headless CI,
/// unit tests). It is a genuine actor (owns state, processes the command loop,
/// updates the `watch`), not a stub that pretends to play. NOT the production
/// backend - that is `MpvPlayer` (next-phase).
pub struct NullPlayer;

/// TEST-ONLY observability for the headless warm surface: the NullPlayer no-ops
/// DropWarm / PrefetchContinuation (there is no mpv), so a handler test cannot
/// otherwise see WHICH warm command a path issued. This shared probe counts them.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct WarmProbe {
    pub drop: std::sync::atomic::AtomicUsize,
    /// Counts `PrefetchContinuation` commands so a fake-clock handler test can assert
    /// the continuation warm actually reached the actor at fire time.
    pub prefetch_continuation: std::sync::atomic::AtomicUsize,
    /// Counts `DumpCache` commands, and SCRIPTS the headless reply so the thin-cache
    /// retry is drivable without a real mpv: the FIRST dump answers
    /// [`DumpFailure::TooThin`] (a cache that has not filled yet), every later one answers
    /// [`DumpFailure::NoEntry`]. It never answers `Ok` - a headless actor has no cache, and
    /// fabricating a byte count would let a test go green about a file that does not exist.
    pub dump: std::sync::atomic::AtomicUsize,
    /// Counts `PlayUrl` commands - i.e. actual LOADS. The gapless advance is defined by
    /// what it does NOT do, so proving it needs a counter that stays still.
    pub load: std::sync::atomic::AtomicUsize,
}

/// How much audio the scripted first headless dump claims to hold. Below every caller's
/// floor, so it exercises exactly the deficit-and-retry path.
#[cfg(test)]
pub(crate) const PROBE_THIN_AVAILABLE: f64 = 5.0;

impl NullPlayer {
    /// Spawn the actor; returns the handle plus the event stream receiver.
    /// (The event stream is unused by NullPlayer beyond `StateChanged`, but the
    /// wiring is real so the mpv impl inherits an identical spawn contract.)
    pub fn spawn() -> (PlayerHandle, mpsc::Receiver<PlayerEvent>) {
        Self::spawn_inner(
            #[cfg(test)]
            None,
            #[cfg(test)]
            false,
        )
    }

    /// TEST-ONLY: spawn a headless PAIR, so the handler's crossfade path is drivable
    /// under a fake clock with no audio device. Both decks accept commands and publish
    /// their own play state, which is what the crossfade actually exercises.
    #[cfg(test)]
    pub(crate) fn spawn_pair() -> (PlayerHandle, mpsc::Receiver<PlayerEvent>) {
        let (a, a_rx) = Self::spawn_inner(None, false);
        let (b, _b_rx) = Self::spawn_inner(None, false);
        // The second actor's event stream is dropped: the null actor synthesizes its
        // events per command and the handler only ever reads one stream. What the
        // crossfade needs from deck B is that it takes loads and volume writes.
        let links = vec![a.decks[0].clone(), b.decks[0].clone()];
        (PlayerHandle::pair(links), a_rx)
    }

    /// TEST-ONLY: spawn an actor whose LOADS always fail, so a handler test can drive
    /// the by-stable-id batch ROLLBACK legs (`radio <thing>` and the autofill refill both
    /// promise the user's queue is never collateral damage when the first appended song
    /// will not load). The ordinary [`Self::spawn`] can never fail a load, which is
    /// exactly why those legs would otherwise be untestable.
    #[cfg(test)]
    pub(crate) fn spawn_failing() -> (PlayerHandle, mpsc::Receiver<PlayerEvent>) {
        Self::spawn_inner(None, true)
    }

    /// TEST-ONLY: spawn with a shared [`WarmProbe`] so a handler test can observe
    /// the warm-skip commands the handler issues (prefetch / switch / drop counts).
    #[cfg(test)]
    pub(crate) fn spawn_with_probe(
    ) -> (PlayerHandle, mpsc::Receiver<PlayerEvent>, std::sync::Arc<WarmProbe>) {
        let probe = std::sync::Arc::new(WarmProbe::default());
        let (h, rx) = Self::spawn_inner(Some(probe.clone()), false);
        (h, rx, probe)
    }

    fn spawn_inner(
        #[cfg(test)] probe: Option<std::sync::Arc<WarmProbe>>,
        #[cfg(test)] fail_loads: bool,
    ) -> (PlayerHandle, mpsc::Receiver<PlayerEvent>) {
        let (cmd_tx, mut cmd_rx) = mpsc::channel::<PlayerCommand>(32);
        let (state_tx, state_rx) = watch::channel(PlayState::Stopped);
        let (flow_tx, flow_rx) = watch::channel(DeckFlow::default());
        let (evt_tx, evt_rx) = mpsc::channel::<PlayerEvent>(64);

        tokio::spawn(async move {
            #[cfg(test)]
            let probe = probe;
            let mut current: Option<SongId> = None;
            let mut current_qid: Option<QueueId> = None;
            // Mirrors the mpv actor's latch (see `mpv_actor`): whether the loaded entry
            // came off the offline store, so a synthesized Eof reports `was_local`
            // exactly like the real backend.
            let mut current_local = false;
            // Headless audio "arrives" with the load, unless a test scripts a slow link.
            #[cfg(test)]
            let mut cold = false;
            #[cfg(not(test))]
            let cold = false;
            while let Some(cmd) = cmd_rx.recv().await {
                match cmd {
                    PlayerCommand::PlayUrl { song, queue_id, url: _, local, start, paused, reply } => {
                        #[cfg(test)]
                        if let Some(p) = probe.as_ref() {
                            p.load.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        }
                        // A scripted load failure: nothing becomes current, no state
                        // change, no event - exactly what a dead file / 404 looks like
                        // to the handler, which is what the rollback legs react to.
                        #[cfg(test)]
                        if fail_loads {
                            let _ = reply.send(Err(PlayerError::Backend(
                                "test player: load always fails".into(),
                            )));
                            continue;
                        }
                        current = song.clone();
                        current_qid = queue_id;
                        current_local = local;
                        let loaded_state = if paused { PlayState::Paused } else { PlayState::Playing };
                        let connecting = cold && !local;
                        let _ = flow_tx.send(DeckFlow {
                            sounding: !connecting,
                            buffering: connecting.then(Buffering::default),
                        });
                        let _ = state_tx.send(loaded_state);
                        // A load into the file reports its playhead, as the mpv actor
                        // does (and as a seek does): before the reply, never blocking.
                        if let Some(pos) = start.filter(|s| s.is_finite() && *s > 0.0) {
                            let _ = evt_tx.try_send(PlayerEvent::TimePos { pos, queue_id });
                        }
                        // Reply BEFORE the (bounded) event send so a full event
                        // channel can never wedge the caller's play_url().await
                        // (the deadlock-avoidance discipline; mirrors the mpv actor).
                        let _ = reply.send(Ok(()));
                        let _ = evt_tx
                            .send(PlayerEvent::StateChanged(loaded_state, song, queue_id))
                            .await;
                    }
                    PlayerCommand::Reannounce { reply } => {
                        let playing = *state_tx.borrow() == PlayState::Playing;
                        let _ = reply.send(Ok(()));
                        if playing && current_qid.is_some() {
                            let _ = evt_tx
                                .send(PlayerEvent::StateChanged(
                                    PlayState::Playing,
                                    current.clone(),
                                    current_qid,
                                ))
                                .await;
                        }
                    }
                    PlayerCommand::EmitCrossfadedEof { reply } => {
                        // Same shape as the mpv arm: report the entry this deck was
                        // carrying as FINISHED-by-crossfade, then forget it.
                        let song = current.take();
                        let qid = current_qid.take();
                        let was_local = std::mem::take(&mut current_local);
                        if qid.is_some() {
                            let _ = evt_tx
                                .send(PlayerEvent::Eof {
                                    song,
                                    queue_id: qid,
                                    continuation_landed: false,
                                    errored: false,
                                    was_local,
                                    crossfaded: true,
                                })
                                .await;
                        }
                        let _ = reply.send(Ok(()));
                    }
                    PlayerCommand::DropWarm { reply } => {
                        // Headless: no mpv playlist to prune. A no-op keeps the command
                        // total; no warm entry ever exists here.
                        #[cfg(test)]
                        if let Some(p) = &probe {
                            p.drop.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        }
                        let _ = reply.send(Ok(()));
                    }
                    PlayerCommand::PrefetchContinuation {
                        url: _,
                        queue_id: _,
                        song: _,
                        local: _,
                        reply,
                    } => {
                        // Headless: no mpv to warm. A no-op keeps the command total; the
                        // handler still flips its slot warmed=true on this Ok, and a
                        // fake-clock test drives the landed attribution via advance_on_eof
                        // directly (NullPlayer never auto-advances).
                        #[cfg(test)]
                        if let Some(p) = &probe {
                            p.prefetch_continuation
                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        }
                        let _ = reply.send(Ok(()));
                    }
                    // Both transport arms mirror the mpv actor's [`holds_entry`] gate:
                    // pausing / resuming an actor that holds NOTHING publishes no play
                    // state at all, so the headless backend cannot claim Paused or
                    // Playing over an empty deck either.
                    PlayerCommand::Pause(reply) => {
                        let holds = holds_entry(&current, &current_qid);
                        if holds {
                            let _ = state_tx.send(PlayState::Paused);
                        }
                        let _ = reply.send(Ok(()));
                        if holds {
                            let _ = evt_tx
                                .send(PlayerEvent::StateChanged(
                                    PlayState::Paused,
                                    current.clone(),
                                    current_qid,
                                ))
                                .await;
                        }
                    }
                    PlayerCommand::Resume(reply) => {
                        let holds = holds_entry(&current, &current_qid);
                        if holds {
                            let _ = state_tx.send(PlayState::Playing);
                        }
                        let _ = reply.send(Ok(()));
                        if holds {
                            let _ = evt_tx
                                .send(PlayerEvent::StateChanged(
                                    PlayState::Playing,
                                    current.clone(),
                                    current_qid,
                                ))
                                .await;
                        }
                    }
                    PlayerCommand::Stop(reply) | PlayerCommand::StopDrained(reply) => {
                        current = None;
                        current_qid = None;
                        current_local = false;
                        let _ = flow_tx.send(DeckFlow::default());
                        let _ = state_tx.send(PlayState::Stopped);
                        let _ = reply.send(Ok(()));
                        let _ = evt_tx
                            .send(PlayerEvent::StateChanged(PlayState::Stopped, None, None))
                            .await;
                    }
                    PlayerCommand::Seek { secs, reply } => {
                        let _ = reply.send(Ok(()));
                        let _ = evt_tx
                            .send(PlayerEvent::TimePos { pos: secs, queue_id: current_qid })
                            .await;
                    }
                    PlayerCommand::SetVolume { vol: _, reply } => {
                        let _ = reply.send(Ok(()));
                    }
                    PlayerCommand::SetVolumeF64 { vol: _, reply } => {
                        let _ = reply.send(Ok(()));
                    }
                    PlayerCommand::DumpCache { reply, .. } => {
                        // A headless actor has NO demuxer cache, so the honest answer is
                        // an error. It must NEVER reply `Ok(DumpOutcome { bytes: 0, .. })`:
                        // fabricating success would let a test - and the certless nix
                        // sandbox, where `handler_with_null_player()` returns `None` - go
                        // green about a filename for a file that does not exist, which is
                        // the exact lie this whole feature exists to prevent.
                        #[cfg(test)]
                        if let Some(p) = &probe {
                            // Scripted, and still never an Ok: the FIRST dump reports a
                            // cache too thin to fingerprint, which is the only way a
                            // headless test can drive the wait-then-retry path.
                            let n = p.dump.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            let _ = reply.send(Err(if n == 0 {
                                DumpFailure::TooThin { available: PROBE_THIN_AVAILABLE }
                            } else {
                                DumpFailure::NoEntry
                            }));
                            continue;
                        }
                        let _ = reply.send(Err(DumpFailure::NoEntry));
                    }
                    #[cfg(test)]
                    PlayerCommand::WitnessProbe(reply) => {
                        let _ = reply.send(DeckProbe::default());
                    }
                    PlayerCommand::Audibility(reply) => {
                        let _ = reply.send(Audibility::default());
                    }
                    #[cfg(test)]
                    PlayerCommand::TestFlow { cold: c, flow, reply } => {
                        cold = c;
                        if let Some(f) = flow {
                            let _ = flow_tx.send(f);
                        }
                        let _ = reply.send(Ok(()));
                        if let Some(f) = flow {
                            let _ = evt_tx
                                .send(PlayerEvent::Buffering { queue_id: current_qid, buffering: f.buffering })
                                .await;
                        }
                    }
                    #[cfg(test)]
                    PlayerCommand::TestEof => {
                        // Mirror the mpv EndFile(Eof) shape: emit Eof for the
                        // latched entry, then the trailing Stopped. `song` is None
                        // for a raw stream; `queue_id` present for anything played.
                        let song = current.take();
                        let qid = current_qid.take();
                        let was_local = std::mem::take(&mut current_local);
                        let _ = flow_tx.send(DeckFlow::default());
                        let _ = state_tx.send(PlayState::Stopped);
                        if qid.is_some() {
                            let _ = evt_tx
                                .send(PlayerEvent::Eof {
                                    song,
                                    queue_id: qid,
                                    continuation_landed: false,
                                    // A synthesized NATURAL end: never an error.
                                    errored: false,
                                    was_local,
                                    crossfaded: false,
                                })
                                .await;
                        }
                        let _ = evt_tx
                            .send(PlayerEvent::StateChanged(PlayState::Stopped, None, None))
                            .await;
                    }
                }
            }
            // Channel closed: nothing more to do. `current`/`current_qid`/
            // `current_local` kept only to model what the real actor tracks.
            let _ = current;
            let _ = current_qid;
            let _ = current_local;
        });

        (PlayerHandle::single(cmd_tx, state_rx, flow_rx), evt_rx)
    }
}

/// Audio-output configuration for [`MpvPlayer`]. The whole point is the HARD
/// CONSTRAINT: a test/headless run must NEVER hit the real speakers.
#[derive(Debug, Clone, Default)]
pub enum AudioOut {
    /// Decode audio but send it nowhere (`ao=null`). Fully headless, no device
    /// touched, no file written. This is the default so a mistaken construction
    /// can never play to the user's speakers.
    #[default]
    Null,
    /// Decode and encode audio to a WAV file (`ao=null` is NOT used; instead
    /// `--o=<path>` drives mpv's encode path with a wav muxer + pcm codec). The
    /// resulting file contains REAL decoded PCM, which is what the play-probe
    /// checks (bytes grew / songrec) to prove playback actually happened.
    File(std::path::PathBuf),
    /// The real default device. Only reachable by explicitly asking for it;
    /// nothing in the test path constructs this.
    Device,
    /// `ao=pipewire` pinned to ONE named PipeWire remote, with no fallback driver. The
    /// transition listen harness points this at a private PipeWire whose only sink is
    /// a null sink it records, so two decks are summed exactly as the real graph sums
    /// them without a speaker anywhere. A remote that does not exist fails closed.
    Pipewire(String),
}

/// The real, libmpv-backed player actor. Lives behind the SAME [`PlayerHandle`]
/// boundary as [`NullPlayer`], so no layer above it changes.
///
/// libmpv2::Mpv is not freely Send/Sync and its event loop is a blocking pull,
/// so the Mpv handle is created ON a dedicated OS thread and never leaves it;
/// only channel ends cross the thread boundary.
pub struct MpvPlayer;

impl MpvPlayer {
    /// Spawn the mpv actor with the given audio-output policy. Returns the
    /// handle + the event stream, identical contract to `NullPlayer::spawn`.
    ///
    /// If the `Mpv` handle cannot even be constructed (no libmpv at runtime),
    /// we log and fall back to a `NullPlayer` actor so the daemon does not
    /// panic - a playback backend failure must degrade, not crash.
    pub fn spawn(out: AudioOut) -> (PlayerHandle, mpsc::Receiver<PlayerEvent>) {
        Self::spawn_decks(out, 1, system_ca_file())
    }

    /// Spawn a PAIR of mpv actors behind one handle, so the deck can crossfade (see
    /// [`PlayerHandle::crossfade_arm`]). Two contexts means two audio streams into
    /// PipeWire, which is precisely the point: one mpv has one gain and cannot overlap
    /// two sources however the property is driven.
    ///
    /// Degrades to a single deck, never to a panic: if the SECOND context cannot be
    /// built (a resource limit, a device that refuses a second stream) the handle comes
    /// back single and the handler's duck-swap skip is the floor.
    ///
    /// [`AudioOut::File`] is deliberately refused a second deck - both would encode to
    /// the same path and clobber each other, and the encode path exists for the probes,
    /// which never crossfade.
    pub fn spawn_pair(out: AudioOut) -> (PlayerHandle, mpsc::Receiver<PlayerEvent>) {
        if matches!(out, AudioOut::File(_)) {
            tracing::info!("encode output takes a single deck; crossfade is unavailable here");
            return Self::spawn_decks(out, 1, system_ca_file());
        }
        Self::spawn_decks(out, 2, system_ca_file())
    }

    /// A standalone deck for a PROBE binary: it loads a URL directly because no
    /// handler (and so no transition engine) owns it. A [`ProbeDeck`] cannot be turned
    /// into the [`PlayerHandle`] a handler is built from, so this is not a way around
    /// the engine's single path - it is a different, handler-less use of the actor.
    pub fn spawn_probe(out: AudioOut) -> (ProbeDeck, mpsc::Receiver<PlayerEvent>) {
        let (h, ev) = Self::spawn_decks(out, 1, system_ca_file());
        (ProbeDeck(h), ev)
    }

    /// One deck that trusts exactly the certificates in `ca_file`, for the TLS tests:
    /// the same build path as [`MpvPlayer::spawn`] with the CA bundle named rather
    /// than resolved from the system.
    #[cfg(test)]
    fn spawn_trusting(out: AudioOut, ca_file: PathBuf) -> (PlayerHandle, mpsc::Receiver<PlayerEvent>) {
        Self::spawn_decks(out, 1, Some(ca_file))
    }

    fn spawn_decks(
        out: AudioOut,
        want: usize,
        ca_file: Option<PathBuf>,
    ) -> (PlayerHandle, mpsc::Receiver<PlayerEvent>) {
        match &ca_file {
            Some(ca) => tracing::info!(ca_file = %ca.display(), "https streams verify against this CA bundle"),
            None => tracing::info!("https streams verify against the TLS library's system trust"),
        }
        let (evt_tx, evt_rx) = mpsc::channel::<PlayerEvent>(64);
        let mut links: Vec<DeckLink> = Vec::with_capacity(want);
        for i in 0..want {
            let (cmd_tx, cmd_rx) = mpsc::channel::<PlayerCommand>(32);
            let (state_tx, state_rx) = watch::channel(PlayState::Stopped);
            let (flow_tx, flow_rx) = watch::channel(DeckFlow::default());
            let mpv = match Self::build_mpv(&out, ca_file.as_deref()) {
                Ok(m) => m,
                Err(e) => {
                    if i == 0 {
                        tracing::error!(error = %e, "mpv init failed; falling back to NullPlayer");
                        return NullPlayer::spawn();
                    }
                    // Deck 0 is alive: come back single rather than half-built.
                    tracing::warn!(error = %e, "second mpv deck unavailable; crossfade is off");
                    break;
                }
            };
            let evt_tx = evt_tx.clone();
            let waker = MpvWaker::new(&mpv);
            let actor_waker = waker.clone();
            std::thread::Builder::new()
                .name(format!("mpv-player-{i}"))
                .spawn(move || mpv_actor(mpv, cmd_rx, state_tx, evt_tx, actor_waker, FeedTracker::new(i, flow_tx)))
                .expect("spawn mpv thread");
            links.push(DeckLink { cmd_tx, state_rx, flow_rx, waker: Some(waker) });
        }
        // The template sender is dropped here so the receiver closes when the last
        // ACTOR goes, not merely when this function returns.
        drop(evt_tx);
        let mut handle = PlayerHandle::pair(links);
        handle.settle = GAIN_SETTLE;
        (handle, evt_rx)
    }

    fn build_mpv(out: &AudioOut, ca_file: Option<&Path>) -> Result<libmpv2::Mpv, libmpv2::Error> {
        use libmpv2::Mpv;
        Mpv::with_initializer(|init| {
            // Audio-only, no window, no terminal control.
            init.set_property("vid", "no")?;
            init.set_property("video", "no")?;
            init.set_property("terminal", "no")?;
            // Every https stream is authenticated (see `require_verified_tls`).
            require_verified_tls(&init, ca_file)?;
            // WARM-SKIP PREFETCH: with prefetch-playlist=yes mpv opens + demuxes +
            // decodes an appended playlist entry in the BACKGROUND (its own demuxer
            // cache). Only the gapless CONTINUATION warm appends an entry now (the skip
            // warm is gone: the transition engine crossfades on a second deck instead),
            // and there the auto-advance into the appended entry at the current's
            // natural EOF IS the feature. The prefetched entry is decoded into its OWN
            // demuxer cache, NOT routed to the audio output.
            init.set_property("prefetch-playlist", "yes")?;
            // PIN THE RAM CEILING the tape reads from. This block previously set NO cache
            // options at all, so mpv's defaults were in force and the retained history had
            // no explicit bound. `demuxer-max-back-bytes` was measured NOT to govern what
            // the cache dump can read (the stream-level byte cache serves it), so the
            // ceiling that plausibly bites is this one - pinned at mpv's own 150 MiB
            // default, made explicit so it is a stated choice rather than an inherited
            // one, and so a future change to it is visible in this file.
            //
            // Stated honestly: the BITE of this knob was measured once and never
            // confirmed, and the relationship between the packet cache and the
            // stream-level byte cache is unestablished (a local probe read
            // `file-cache-bytes = 988082` with `cache-on-disk` off alongside
            // `total-bytes = 627104`, which the mpv 0.41.0 manual says is impossible).
            // Nobody should call the ring free about MEMORY until RSS has been watched
            // across a real multi-hour evening. `cache-on-disk=yes` stays rejected: it
            // writes continuously, forever, on a 91-percent-full disk and on battery, to
            // buy a bound obtainable by capping bytes.
            init.set_property("demuxer-max-bytes", "150MiB")?;
            // A BOUNDED STALL. A blackholed server (dead VPN, captive portal: packets
            // dropped, not refused) makes a stream connect or read HANG rather than
            // fail, and mpv's default 60 s timeout left the deck reporting "playing
            // 0:00" over silence for a minute. Past this many seconds with no bytes the
            // open fails, which surfaces as the ordinary errored end: the advance walks
            // on (an on-disk entry plays) and `status` says why in its `error` key.
            init.set_property("network-timeout", STREAM_STALL_SECS)?;
            match out {
                AudioOut::Null => {
                    init.set_property("ao", "null")?;
                }
                AudioOut::File(path) => {
                    // mpv's encode mode: write decoded audio to a WAV file
                    // instead of a device. Real PCM bytes land on disk.
                    init.set_property("o", path.to_string_lossy().as_ref())?;
                    init.set_property("of", "wav")?;
                    init.set_property("oac", "pcm_s16le")?;
                }
                AudioOut::Device => {}
                AudioOut::Pipewire(remote) => {
                    init.set_property("ao", "pipewire")?;
                    init.set_property("pipewire-remote", remote.as_str())?;
                }
            }
            Ok(())
        })
    }
}

/// Turn on certificate verification for every https stream this mpv handle opens.
///
/// mpv's own default is `tls-verify=no`, and FFmpeg's TLS backends honour it by
/// skipping the chain check altogether. A stream URL carries the Subsonic token and
/// salt in its query, so an unverified https stream hands both to anyone on the path
/// and lets them serve any audio. Verification is therefore unconditional: there is
/// no setting that turns it off.
///
/// `ca_file` names the PEM bundle to trust. mpv's `tls-ca-file` REPLACES the TLS
/// library's own anchors rather than adding to them, so it is only ever the system
/// bundle (or the bundle the person named through `SSL_CERT_FILE`), never a lone
/// private CA, which would break every public https station. `None` leaves the
/// library's own system trust in force: Secure Transport's anchors on macOS, GnuTLS's
/// configured trust store on Linux.
pub(crate) fn require_verified_tls(
    init: &libmpv2::MpvInitializer,
    ca_file: Option<&Path>,
) -> Result<(), libmpv2::Error> {
    init.set_property("tls-verify", "yes")?;
    if let Some(ca) = ca_file {
        init.set_property("tls-ca-file", ca.to_string_lossy().as_ref())?;
    }
    Ok(())
}

/// The CA bundle https streams are checked against: `SSL_CERT_FILE` when it names a
/// file, else the distribution's bundle, as `openssl-probe` finds it.
///
/// reqwest's rustls verifier loads its Linux roots through `rustls-native-certs`,
/// which asks `openssl-probe` the same question, so in the common case (no
/// variables, or `SSL_CERT_FILE` alone) both paths trust the same file. They part
/// where mpv cannot follow: `tls-ca-file` is one file, so `SSL_CERT_DIR` and the
/// hashed certificate directories the API client also reads are not used for
/// streams. The probe also covers a distribution whose bundle lives where the
/// bundled GnuTLS does not look (Fedora's `/etc/pki/tls/certs/ca-bundle.crt`).
/// When nothing is found the library's own default stays in force, still verifying:
/// a missing bundle fails closed, never open.
#[cfg(all(unix, not(target_vendor = "apple")))]
pub(crate) fn system_ca_file() -> Option<PathBuf> {
    openssl_probe::probe().cert_file
}

/// On macOS (and elsewhere) the TLS library's own system trust is the platform's:
/// Secure Transport evaluates against the keychain anchors when no CA file is set,
/// which is also what the API client's verifier uses.
#[cfg(not(all(unix, not(target_vendor = "apple"))))]
pub(crate) fn system_ca_file() -> Option<PathBuf> {
    None
}

/// The classified `EndFile` reason. mpv reports the raw code as a u32; we name
/// every value (see `end_reason`) so the EndFile arm reasons over intent, not a
/// bare integer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EndReason {
    /// Natural end of the current track.
    Eof,
    /// Our own `loadfile ... replace` (next/prev/play) or an explicit stop.
    Stop,
    /// mpv is quitting.
    Quit,
    /// Playback failed after a successful loadfile (expired token, 404, dropped).
    Error,
    /// The current URL was redirected to another.
    Redirect,
    /// Any other/unknown reason.
    Other,
}

// libmpv2 surfaces EndFile's reason as a raw u32 (the bindgen
// `mpv_end_file_reason` alias), so we name ALL reason codes here and classify
// them rather than matching a lone magic value.
const MPV_END_FILE_REASON_EOF: u32 = 0;
const MPV_END_FILE_REASON_STOP: u32 = 2;
const MPV_END_FILE_REASON_QUIT: u32 = 3;
const MPV_END_FILE_REASON_ERROR: u32 = 4;
const MPV_END_FILE_REASON_REDIRECT: u32 = 5;

/// How far (percentage points) a refill must move before clients are told again: enough
/// to see it progress, rare enough that a stall never becomes a stream of wake-ups.
const BUFFERING_STEP_PCT: u8 = 10;

/// One deck's network feed as its actor follows it: whether the current load has
/// sounded, whether mpv is paused on an empty cache, and where the playhead last was.
/// Free of mpv itself, so the rules are testable without one. Each step returns whether
/// clients should be told ([`PlayerEvent::Buffering`]).
///
/// mpv's property events are queued, so one raised by the OUTGOING file can be read after
/// the next load was issued. Everything is therefore ignored until the new file's own
/// `StartFile` and first playback restart have been seen.
struct FeedTracker {
    deck: usize,
    tx: watch::Sender<DeckFlow>,
    /// The current load's `StartFile` was seen: a playback restart is now its own.
    opened: bool,
    /// When the cache pause in progress began.
    stalled_at: Option<std::time::Instant>,
    /// The percentage clients were last told.
    told_pct: Option<u8>,
    /// Last playhead and duration of the current load, for the end-of-file log line:
    /// mpv has already dropped both properties by the time the end is reported.
    pos: f64,
    duration: Option<f64>,
}

impl FeedTracker {
    fn new(deck: usize, tx: watch::Sender<DeckFlow>) -> Self {
        FeedTracker { deck, tx, opened: false, stalled_at: None, told_pct: None, pos: 0.0, duration: None }
    }

    fn get(&self) -> DeckFlow {
        *self.tx.borrow()
    }

    fn set(&mut self, f: DeckFlow) -> bool {
        self.told_pct = f.buffering.and_then(|b| b.pct);
        self.tx.send_if_modified(|cur| std::mem::replace(cur, f) != f)
    }

    /// A load was queued. A remote one waits for its first audio; a local one has no
    /// network to wait for.
    fn load(&mut self, remote: bool, start: f64) {
        self.opened = false;
        self.stalled_at = None;
        self.pos = start;
        self.duration = None;
        self.set(DeckFlow { sounding: false, buffering: remote.then(Buffering::default) });
    }

    /// The deck holds nothing (a stop, an end).
    fn idle(&mut self) {
        self.opened = false;
        self.stalled_at = None;
        self.set(DeckFlow::default());
    }

    /// mpv advanced by itself into an entry it had already opened (the gapless handoff).
    fn handoff(&mut self) {
        self.load(false, 0.0);
        self.opened = true;
        self.set(DeckFlow { sounding: true, buffering: None });
    }

    fn start_file(&mut self) {
        self.opened = true;
    }

    /// mpv's playback (re)start: the first audio of a load, or of a seek within it.
    fn restarted(&mut self) -> bool {
        if !self.opened || self.stalled_at.is_some() {
            return false;
        }
        self.set(DeckFlow { sounding: true, buffering: None })
    }

    fn position(&mut self, pos: f64) {
        if self.get().sounding {
            self.pos = pos;
        }
    }

    /// `paused-for-cache` moved. `pct` is the refill at that moment, when known.
    fn cache_paused(&mut self, paused: bool, pct: Option<u8>) -> bool {
        if !self.get().sounding || paused == self.stalled_at.is_some() {
            return false;
        }
        self.stalled_at = paused.then(std::time::Instant::now);
        self.set(DeckFlow { sounding: true, buffering: paused.then_some(Buffering { pct }) })
    }

    /// `cache-buffering-state` moved. The published value is always current; the return
    /// is rate-limited to [`BUFFERING_STEP_PCT`].
    fn cache_pct(&mut self, pct: Option<u8>) -> bool {
        if self.stalled_at.is_none() || pct.is_none() {
            return false;
        }
        let told = self.told_pct;
        self.set(DeckFlow { sounding: true, buffering: Some(Buffering { pct }) });
        let due = match (told, pct) {
            (Some(a), Some(b)) => a.abs_diff(b) >= BUFFERING_STEP_PCT,
            _ => true,
        };
        if !due {
            self.told_pct = told;
        }
        due
    }
}

fn clamp_pct(v: i64) -> Option<u8> {
    u8::try_from(v).ok().filter(|p| *p <= 100)
}

/// Classify a raw mpv `EndFile` reason code. `Eof` (natural end) and `Error` (a
/// track that failed AFTER a successful loadfile - expired token, 404, dropped
/// stream) both advance the queue and scrobble the just-finished id.
/// `Stop`/`Quit`/`Redirect`/`Other` are ignored by the EndFile arm.
fn end_reason(raw: u32) -> EndReason {
    match raw {
        MPV_END_FILE_REASON_EOF => EndReason::Eof,
        MPV_END_FILE_REASON_STOP => EndReason::Stop,
        MPV_END_FILE_REASON_QUIT => EndReason::Quit,
        MPV_END_FILE_REASON_ERROR => EndReason::Error,
        MPV_END_FILE_REASON_REDIRECT => EndReason::Redirect,
        _ => EndReason::Other,
    }
}

/// Does this top-level mpv event error mean the CURRENTLY loading/active entry
/// failed to OPEN or PLAY? mpv's `loadfile` returns Ok the moment the load is
/// QUEUED (premature), not when the source connects, so a cold-loaded
/// dead/unreachable/404 URL never reaches us as an `EndFile(Error)`; its open
/// failure instead surfaces as a TOP-LEVEL error out of `wait_event` -
/// `Raw(LoadingFailed)` (connection refused / unreachable host),
/// `Raw(NothingToPlay)` / `Raw(UnknownFormat)` / `Raw(Unsupported)` (404, empty or
/// undecodable body), or a wrapping `Loadfile { .. }`. Those all mean the active
/// entry died and must drive the SAME honest stop / advance as an
/// `EndFile(Error)`. EVERY other event error - a transient property/command reply
/// failure (`Generic`, `PropertyError`, ...), `InvalidUtf8`, `Null` - is unrelated
/// to the active entry's playability and is only logged, never a stop.
fn is_active_load_failure(e: &libmpv2::Error) -> bool {
    use libmpv2::{Error, mpv_error};
    match e {
        Error::Loadfile { .. } => true,
        Error::Raw(code) => matches!(
            *code,
            mpv_error::LoadingFailed
                | mpv_error::NothingToPlay
                | mpv_error::UnknownFormat
                | mpv_error::Unsupported
        ),
        _ => false,
    }
}

/// A human reading of an [`is_active_load_failure`] error. libmpv renders the code
/// as a bare `Raw(-13)`, which reads like a demuxer or option problem; it is far more
/// often the SOURCE: a saved station whose host no longer resolves (RNE Radio 3's old
/// flumotion host is NXDOMAIN) surfaces as exactly that `-13`.
fn load_failure_cause(e: &libmpv2::Error) -> &'static str {
    use libmpv2::{Error, mpv_error};
    match e {
        Error::Raw(mpv_error::LoadingFailed) | Error::Loadfile { .. } => {
            "the source could not be opened: DNS failure, unreachable host, refused connection or an HTTP error"
        }
        Error::Raw(mpv_error::NothingToPlay) => "the source opened but held nothing playable",
        Error::Raw(mpv_error::UnknownFormat) => "the source opened but its format is not recognised",
        Error::Raw(mpv_error::Unsupported) => "the source opened but is not supported",
        _ => "unclassified mpv error",
    }
}

/// Does the actor currently HOLD an entry - i.e. is there something loaded that a
/// pause could freeze and a resume could un-freeze?
///
/// The pair of identity latches IS that fact: both are set together by the two load
/// commands and taken together by [`emit_honest_stop`] / `Stop`. Either alone would be
/// partial - a raw stream latches no [`SongId`], and the `play_probe` bin loads with no
/// [`QueueId`] - so the honest predicate is their disjunction. The same latch already
/// gates the top-level load-failure route (see [`is_active_load_failure`]'s call site),
/// so this is the actor's ONE notion of "something is loaded", not a second one.
///
/// It exists because mpv's `pause` property is a property of the CORE, not of a track:
/// setting it true/false over an idle core succeeds and reports nothing. Publishing a
/// play state off that success alone is how a resume with nothing loaded came to claim
/// Playing over silence.
fn holds_entry(current: &Option<SongId>, current_qid: &Option<QueueId>) -> bool {
    current.is_some() || current_qid.is_some()
}

/// Publish the LOSSLESS honest-stop signal for the currently latched entry and
/// clear the actor's play latches. Shared by the `EndFile(Eof|Error)` arm and the
/// top-level load-failure arm so a track that fails to OPEN converges on the exact
/// same drain path as a natural end: the latched entry's `Eof` flows to the
/// director + `advance_on_eof` (queue advance, scrobble, or the continuation
/// one-shot stop), and the cleared latch + `StateChanged(Stopped)` make MPD report
/// stop instead of a phantom Playing over silence. `Eof` is emitted only when
/// something was actually latched (`queue_id` present), mirroring the EndFile arm.
///
/// `errored` is the parameter that carries the offline store's SUSPECT signal out of
/// all THREE routes that reach here, and each derives it honestly:
///
/// - the `EndFile` arm: `EndReason::Error` (a track that died after a successful
///   loadfile) is an error, `EndReason::Eof` is not;
/// - the non-landed continuation arm: same derivation;
/// - the top-level `is_active_load_failure` arm: ALWAYS an error - and that is the
///   route where a local file replaced with garbage actually surfaces, because mpv's
///   loadfile Ok is premature (see [`is_active_load_failure`]).
///
/// The landed-continuation emit does NOT come through here at all: it is a natural-EOF
/// gapless handoff and must never carry an error.
///
/// `current_local` is TAKEN like the identity latches, so `was_local` describes the
/// entry that actually ended rather than whatever is loaded by the time the event is
/// processed downstream.
fn emit_honest_stop(
    state_tx: &watch::Sender<PlayState>,
    evt_tx: &mpsc::Sender<PlayerEvent>,
    current: &mut Option<SongId>,
    current_qid: &mut Option<QueueId>,
    current_local: &mut bool,
    playing: &mut bool,
    cur_vol: f64,
    errored: bool,
) {
    // A library track carries a SongId (drives scrobble); a raw stream carries
    // `song: None` but still `queue_id: Some`, so a mid-queue stream end advances
    // and yields a real TrackEnd instead of silently halting.
    let song = current.take();
    let qid = current_qid.take();
    let was_local = std::mem::take(current_local);
    *playing = false;
    // Trailing resting frame: the decode stopped, so the last live Viz would
    // otherwise stay lit at the pre-stop loudness forever.
    let _ = evt_tx.try_send(resting_viz(cur_vol));
    let _ = state_tx.send(PlayState::Stopped);
    if qid.is_some() {
        let _ = evt_tx.blocking_send(PlayerEvent::Eof {
            song,
            queue_id: qid,
            continuation_landed: false,
            errored,
            was_local,
            crossfaded: false,
        });
    }
    // Stamped with the row that ended, so the director can tell this deck's own end
    // from a head change: during an overlap the other deck already carries the head.
    let _ = evt_tx.blocking_send(PlayerEvent::StateChanged(PlayState::Stopped, None, qid));
}

/// The actor-local warm latch: what (if anything) sits prefetched at playlist index
/// 1 behind the current entry - a CONTINUATION warm, whose natural-EOF auto-advance IS
/// the gapless handoff (attributed by the `EndFile(Eof)` arm, never swallowed). It
/// suppresses the top-level load-failure honest-stop gate while parked
/// (a warm-target open failure must not stop the audible current track).
enum WarmKind {
    /// Nothing warmed: the current entry is the sole playlist entry (a fresh play
    /// cleared any leftover), so its natural EOF advances the queue normally.
    None,
    /// A prefetched CONTINUATION station appended behind a FINITE current track with
    /// keep-open=no, so mpv auto-advances into it at the current's natural EOF. Carries
    /// the station's queue identity + url so the `EndFile(Eof)` arm can attribute the
    /// landed advance and repoint the actor's own latches onto the station.
    Continuation { queue_id: QueueId, url: String, song: Option<SongId>, local: bool },
}

/// The mpv actor body, running on its own OS thread. Owns the `Mpv` handle and
/// drives it from the command channel, draining mpv events on every wakeup.
fn mpv_actor(
    mut mpv: libmpv2::Mpv,
    mut cmd_rx: mpsc::Receiver<PlayerCommand>,
    state_tx: watch::Sender<PlayState>,
    evt_tx: mpsc::Sender<PlayerEvent>,
    waker: MpvWaker,
    mut feed: FeedTracker,
) {
    use libmpv2::{Format, events::Event};

    // VIZ TAP (cosmetic HUD level meter). Add a LABELLED lavfi `astats` node to the
    // audio filter chain, POST-construction and NON-FATALLY: a filter error here
    // (stripped ffmpeg, no astats) must degrade to no-viz, NEVER silence the deck -
    // so `let _`, never `?`. The `@viz:` label binds the node we read metadata from
    // (`af-metadata/viz`); labelling the chain or asetnsamples yields a dead node.
    // No asetnsamples: mpv coalesces af-metadata dispatch to ~20 Hz regardless.
    // The gain filter rides the same chain (see [`GainLine`]).
    let _ = mpv.set_property("audio-buffer", AUDIO_BUFFER_SECS);
    let mut gain = GainLine::new();
    gain.install(&mpv);
    // The stall guard's own filter stage was installed in that same chain (see
    // [`StallGuard`]); this drives it.
    let mut guard = StallGuard::new();

    // Observe time-pos so we can push TimePos events (drives scrobble + UI).
    let ectx = mpv.event_context_mut();
    let _ = ectx.observe_property("time-pos", Format::Double, 0);
    let _ = ectx.observe_property("eof-reached", Format::Flag, 1);
    // Observe the labelled astats node as a whole Node (a map of string metadata);
    // read `lavfi.astats.Overall.RMS_level` / `Peak_level` off it. Do NOT observe the
    // sub-key path `af-metadata/viz/lavfi.astats...` - it fires no events (mpv regr).
    let _ = ectx.observe_property("af-metadata/viz", Format::Node, 2);
    // Observe the whole `metadata` property map (reply-userdata id 3). For an HTTP
    // ICY stream mpv surfaces the station under `icy-name` and the now-playing line
    // under `icy-title` here, firing on connect and on every mid-stream title change.
    // Read as a Node map exactly like af-metadata/viz above; a non-ICY source simply
    // carries no icy-* keys and decodes to nothing.
    let _ = ectx.observe_property("metadata", Format::Node, 3);
    // A deck starved of bytes: mpv pauses itself and reports the refill as a percentage.
    let _ = ectx.observe_property("paused-for-cache", Format::Flag, 4);
    let _ = ectx.observe_property("cache-buffering-state", Format::Int64, 5);

    let mut current: Option<SongId> = None;
    let mut current_qid: Option<QueueId> = None;
    // Whether the LATCHED entry is playing local offline-store bytes. It rides the load
    // in (PlayUrl carries it) and rides back out on the entry's own
    // [`PlayerEvent::Eof`], which is what makes suspect attribution race-free: nothing
    // downstream ever has to re-read mutable state that may already point elsewhere.
    let mut current_local = false;
    // The actor's current softvol volume (0..=100, fractional). The user af chain
    // runs BEFORE mpv's internal softvol, so astats measures PRE-gain; carrying the
    // live gain lets the emitted Viz recover the audible post-gain level. Seeded to
    // mpv's default volume (100 == 0 dB) and updated on every SetVolume(F64).
    let mut cur_vol: f64 = 100.0;
    // Whether the deck is currently playing, for the Viz `playing` flag.
    let mut playing = false;
    // What (if anything) sits prefetched at playlist index 1 behind the current entry
    // (see [`WarmKind`]): a CONTINUATION
    // station the current's natural EOF auto-advances into. None during plain playback.
    let mut warm = WarmKind::None;

    loop {
        // 1. Drain any pending commands without blocking.
        match cmd_rx.try_recv() {
            Ok(cmd) => {
                if handle_cmd(&mpv, &state_tx, &evt_tx, &mut current, &mut current_qid, &mut current_local, &mut cur_vol, &mut playing, &mut warm, &mut gain, &mut feed, &mut guard, cmd) {
                    // Stop requested with shutdown intent is not modeled;
                    // channel close is the only exit. Continue.
                }
                continue;
            }
            Err(mpsc::error::TryRecvError::Disconnected) => break,
            Err(mpsc::error::TryRecvError::Empty) => {}
        }

        gain.tick(&mpv, playing, matches!(warm, WarmKind::Continuation { .. }));
        if !holds_entry(&current, &current_qid) {
            guard.reset(&mpv);
        } else if gain.enabled && gain.seek_pending.is_none() {
            // Not while a load or a seek is still opening: `audio-pts` then belongs to
            // the old position and the cache to the new one.
            guard.tick(&mpv);
        }
        // 2. Pump mpv events with a short timeout so we stay responsive to
        //    commands. wait_event MUST be drained each wakeup.
        let ectx = mpv.event_context_mut();
        match ectx.wait_event(0.1) {
            Some(Ok(Event::PropertyChange { name: "time-pos", change, .. })) => {
                if let libmpv2::events::PropertyData::Double(t) = change {
                    feed.position(t);
                    // try_send (drop-on-Full): a stale position is harmless to
                    // lose, and blocking here on a full event ring would wedge the
                    // actor (and thus advance) while the spine is busy. Eof /
                    // StateChanged keep the guaranteed blocking_send (low-rate).
                    let _ = evt_tx.try_send(PlayerEvent::TimePos {
                        pos: t,
                        queue_id: current_qid,
                    });
                }
            }
            Some(Ok(Event::PropertyChange { name: "af-metadata/viz", change, .. })) => {
                // The labelled astats node fired: parse RMS/peak (dBFS) and emit a
                // best-effort Viz. try_send (drop-on-Full) mirrors the TimePos
                // discipline - a cosmetic level must never wedge the actor. A node
                // that carries no parseable levels (a transient empty dispatch) is
                // simply skipped; playback is untouched either way.
                if let libmpv2::events::PropertyData::Node(node) = change {
                    if let Some((rms_db, peak_db)) = parse_astats_levels(node) {
                        let gain_db = mpv_volume_to_db(cur_vol) as f32;
                        let _ = evt_tx.try_send(PlayerEvent::Viz {
                            rms_db,
                            peak_db,
                            gain_db,
                            playing,
                        });
                    }
                }
            }
            Some(Ok(Event::PropertyChange { name: "metadata", change, .. })) => {
                // The `metadata` map fired. For an HTTP ICY stream it carries the
                // now-playing under `icy-title` and the station under `icy-name`;
                // decode both (case-insensitively) and push a LOSSLESS StreamMetadata.
                // Unlike the cosmetic Viz / TimePos taps this is a low-rate, per-track
                // LABEL - a dropped now-playing line would leave a stale title - so it
                // rides blocking_send, never try_send. A node with neither icy key
                // decodes to None and is a no-op: a plain, tagless stream (or a library
                // track, whose tags are not icy-*) keeps the URL fallback untouched.
                // Stamped with the latched `current_qid` so the handler can only ever
                // decorate the entry the metadata belongs to.
                if let libmpv2::events::PropertyData::Node(node) = change {
                    if let Some((meta, genre, description)) = parse_icy_metadata(node) {
                        let _ = evt_tx.blocking_send(PlayerEvent::StreamMetadata {
                            queue_id: current_qid,
                            name: meta.name,
                            title: meta.title,
                            genre,
                            description,
                        });
                    }
                }
            }
            Some(Ok(Event::PropertyChange {
                name: "paused-for-cache",
                change: libmpv2::events::PropertyData::Flag(paused),
                ..
            })) => follow_cache_pause(&mpv, &evt_tx, &mut feed, &current, current_qid, paused),
            Some(Ok(Event::PropertyChange {
                name: "cache-buffering-state",
                change: libmpv2::events::PropertyData::Int64(v),
                ..
            })) => follow_cache_pct(&evt_tx, &mut feed, current_qid, v),
            Some(Ok(Event::StartFile)) => feed.start_file(),
            Some(Ok(Event::PlaybackRestart)) => {
                let first = !feed.get().sounding;
                if feed.restarted() {
                    tracing::debug!(deck = feed.deck, song = ?current.as_ref().map(|s| &s.0), qid = ?current_qid, "first audio");
                    let _ = evt_tx.blocking_send(PlayerEvent::Buffering {
                        queue_id: current_qid,
                        buffering: None,
                    });
                }
                if feed.duration.is_none() {
                    feed.duration = mpv.get_property::<f64>("duration").ok().filter(|d| d.is_finite());
                }
                if first && feed.get().sounding {
                    // A cache pause raised before the first audio was ignored above, and
                    // its event will not repeat: ask.
                    let paused = mpv.get_property("paused-for-cache").unwrap_or(false);
                    follow_cache_pause(&mpv, &evt_tx, &mut feed, &current, current_qid, paused);
                }
            }
            Some(Ok(Event::EndFile(reason))) => {
                let why = end_reason(reason);
                if matches!(why, EndReason::Eof | EndReason::Error) {
                    // `remaining` tells a truncated stream (cut short of its duration)
                    // from a track that played out; `buffering`, whether it was starved.
                    tracing::info!(
                        deck = feed.deck,
                        song = ?current.as_ref().map(|s| &s.0),
                        qid = ?current_qid,
                        reason = ?why,
                        pos = feed.pos,
                        duration = ?feed.duration,
                        remaining = ?feed.duration.map(|d| d - feed.pos),
                        buffering = feed.stalled_at.is_some(),
                        "end of file"
                    );
                    feed.idle();
                } else {
                    // A replaced or stopped entry: the latches may already name the next.
                    tracing::debug!(deck = feed.deck, reason = ?why, "end of file");
                }
                // Only a NATURAL end-of-file advances the queue / scrobbles. mpv
                // also fires EndFile with reason `Stop` when our own `loadfile`
                // REPLACES the current track (next/prev/play) and on an explicit
                // stop, plus `Redirect`/`Quit`/`Error`. Treating those as EOF
                // caused a phantom-advance cascade: a manual `next` loads the new
                // track (repointing `current` in handle_cmd), then the outgoing
                // track's EndFile(Stop) was read as an EOF, taking the NEW id and
                // emitting Eof -> advance_on_eof double-skipped and could leave
                // the queue index desynced to None while audio kept playing (the
                // ncmpcpp `>` freeze + empty currentsong/MPRIS notification).
                //
                // So act ONLY on `Eof` and `Error`. For `Stop` we must NOT
                // `current.take()`: by the time this event is pumped, handle_cmd
                // has already set `current` to the incoming track, so taking it
                // would clear the now-playing id. The explicit-stop path reports
                // Stopped itself.
                //
                // `Error` reuses the exact Eof body so a track that fails AFTER a
                // successful loadfile (expired token/404/dropped stream) advances
                // the queue and scrobbles the just-finished id like a natural EOF
                // - never wedging the player in a phantom Playing. (A hard
                // loadfile failure returns Err synchronously in handle_cmd and
                // does not repoint `current`, so this path only covers post-load
                // failures.)
                // Take the warm latch by value (leaving None): a landed continuation
                // consumes it.
                match std::mem::replace(&mut warm, WarmKind::None) {
                    // CONTINUATION warm parked: the current track's natural EOF
                    // AUTO-ADVANCES mpv into the warmed station (keep-open=no here; the
                    // auto-advance is the FEATURE, not a hazard). Attribute the landed
                    // handoff rather than swallow it. A structural re-check trusts the
                    // handoff ONLY if the warmed
                    // station url is still present in the playlist as the entry mpv
                    // advances into - a disarm (DropWarm / playlist-clear) removed it, so
                    // the re-check fails and we take the honest-stop body -> the handler's
                    // slice-1 cold-start is the belt-and-braces.
                    WarmKind::Continuation {
                        queue_id: station_qid,
                        url: station_url,
                        song: warm_song,
                        local: warm_local,
                    } => {
                        let is_eof = matches!(end_reason(reason), EndReason::Eof);
                        let landed = is_eof && {
                            let count: i64 = mpv.get_property("playlist-count").unwrap_or(0);
                            (0..count).any(|i| {
                                mpv.get_property::<String>(&format!("playlist/{i}/filename"))
                                    .map(|f| f == station_url)
                                    .unwrap_or(false)
                            })
                        };
                        if landed {
                            // ATTRIBUTE: emit the FINISHING track's ordinary Eof (its song
                            // id still drives TrackEnd + scrobble + last_finished, all
                            // unchanged) carrying continuation_landed=true, then repoint the
                            // actor's latches onto the already-playing station. `current`
                            // stays id-less (the station never scrobbles); `current_qid`
                            // becomes the station's so a LATER open failure of a dead
                            // station hits the is_active_load_failure gate (WarmKind is None
                            // again) and reaches the slice-1 honest loud stop.
                            let finishing_song = current.take();
                            let finishing_qid = current_qid.take();
                            // The latch moves onto whatever landed. A station carries no
                            // song and no locality (`None` / `false`, the old behaviour
                            // verbatim); a warmed QUEUE TRACK carries both, so it
                            // scrobbles and reports its bytes' origin exactly as it would
                            // have on a cold load.
                            let finishing_local = std::mem::replace(&mut current_local, warm_local);
                            current = warm_song;
                            current_qid = Some(station_qid);
                            // The new file runs on a fresh timeline.
                            gain.rebase(&mpv, true);
                            feed.handoff();
                            let remote = is_remote_stream(&station_url, warm_local);
                            set_cache_pause_wait(&mpv, remote);
                            guard.load(&mpv, remote);
                            // playing stays true: mpv never stopped across the gapless
                            // advance. The Eof rides the guaranteed blocking_send.
                            // `errored: false` ALWAYS: this arm is reached only on a
                            // natural EOF that a warmed station auto-advanced through -
                            // the gapless handoff is the healthiest end there is, and
                            // flagging it would de-offer perfectly good local bytes.
                            let _ = evt_tx.blocking_send(PlayerEvent::Eof {
                                song: finishing_song,
                                queue_id: finishing_qid,
                                continuation_landed: true,
                                errored: false,
                                was_local: finishing_local,
                                crossfaded: false,
                            });
                            // The station's own Playing edge: the director's on_playing
                            // surfaces its TrackStart AND clears any suppress_next_stopped
                            // (the on_playing fix) so this gapless handoff never swallows
                            // the user's next real stop. Ordered AFTER the Eof on the same
                            // lossless channel, so the spine commits the Stream row before
                            // the station's metadata can arrive.
                            let _ = state_tx.send(PlayState::Playing);
                            let _ = evt_tx.blocking_send(PlayerEvent::StateChanged(
                                PlayState::Playing,
                                None,
                                Some(station_qid),
                            ));
                        } else {
                            // Re-check failed (disarmed / removed) or a non-Eof reason:
                            // take the ordinary honest-stop body (landed=false) so
                            // advance_on_eof runs the slice-1 cold-start / honest stop. A
                            // Stop/Quit/Redirect must NOT take `current` (handle_cmd already
                            // repointed it), exactly like the None arm.
                            match end_reason(reason) {
                                r @ (EndReason::Eof | EndReason::Error) => emit_honest_stop(
                                    &state_tx,
                                    &evt_tx,
                                    &mut current,
                                    &mut current_qid,
                                    &mut current_local,
                                    &mut playing,
                                    cur_vol,
                                    r == EndReason::Error,
                                ),
                                _ => {}
                            }
                        }
                    }
                    // No warm: today's body unchanged.
                    WarmKind::None => match end_reason(reason) {
                        r @ (EndReason::Eof | EndReason::Error) => {
                            // Emit Eof for the LATCHED entry so the queue advances, then
                            // clear the play latch and publish Stopped. The top-level
                            // load-failure arm below routes a cold-load open failure onto
                            // this exact same path (one honest stop, one drain edge).
                            // `Error` here means the track died AFTER a successful
                            // loadfile, which for a local file is the store's suspect
                            // signal; `Eof` is a natural end and never is.
                            emit_honest_stop(
                                &state_tx,
                                &evt_tx,
                                &mut current,
                                &mut current_qid,
                                &mut current_local,
                                &mut playing,
                                cur_vol,
                                r == EndReason::Error,
                            );
                        }
                        // Stop/Quit/Redirect/Other: do NOTHING. Critically do NOT take
                        // `current` (handle_cmd already repointed it), which preserves
                        // the phantom-skip cascade fix.
                        _ => {}
                    },
                }
            }
            Some(Ok(_)) => {}
            Some(Err(e)) => {
                // A top-level mpv event error. mpv's loadfile Ok is PREMATURE (it
                // fires when the load is queued, not when the source connects), so a
                // cold-loaded DEAD/unreachable/404 URL never reaches us as an
                // EndFile(Error); its open failure surfaces HERE instead. When the
                // error means the currently latched/loading entry failed to open or
                // play (is_active_load_failure), route it onto the SAME honest-stop
                // path as EndFile(Error): emit the latched entry's Eof (director ->
                // advance_on_eof: queue advance, or the continuation one-shot stop)
                // and clear the play latch + publish Stopped so MPD reports stop, never
                // a phantom Playing over silence. Guard on a latched entry
                // (current_qid present) and NO warm parked (a warm-target open failure
                // must not stop the audible current track). Any OTHER event error is unrelated / transient - only logged.
                // This is ALSO the route on which local bytes replaced by garbage
                // surface: mpv cannot open/decode them, and because loadfile's Ok is
                // premature that failure never becomes an EndFile(Error). So the Eof it
                // emits carries `errored: true` - the offline store's suspect signal.
                if matches!(warm, WarmKind::None) && current_qid.is_some() && is_active_load_failure(&e) {
                    tracing::warn!(
                        error = %e,
                        cause = load_failure_cause(&e),
                        deck = feed.deck,
                        song = ?current.as_ref().map(|s| &s.0),
                        qid = ?current_qid,
                        reason = ?EndReason::Error,
                        pos = feed.pos,
                        sounded = feed.get().sounding,
                        "mpv load/open failed for the active entry; stopping honestly"
                    );
                    feed.idle();
                    emit_honest_stop(
                        &state_tx,
                        &evt_tx,
                        &mut current,
                        &mut current_qid,
                        &mut current_local,
                        &mut playing,
                        cur_vol,
                        true,
                    );
                } else {
                    tracing::warn!(error = %e, deck = feed.deck, qid = ?current_qid, pos = feed.pos, "mpv event error");
                }
            }
            None => {}
        }
    }
    waker.retire();
    tracing::debug!("mpv actor exiting (command channel closed)");
}

/// Follow mpv into or out of a cache pause: publish it, wake the clients and log it, so
/// a journal can tell a starved stream from a truncated or failed one.
fn follow_cache_pause(
    mpv: &libmpv2::Mpv,
    evt_tx: &mpsc::Sender<PlayerEvent>,
    feed: &mut FeedTracker,
    current: &Option<SongId>,
    current_qid: Option<QueueId>,
    paused: bool,
) {
    let pct = mpv.get_property::<i64>("cache-buffering-state").ok().and_then(clamp_pct);
    let since = feed.stalled_at;
    if !feed.cache_paused(paused, pct) {
        return;
    }
    let song = current.as_ref().map(|s| &s.0);
    if paused {
        tracing::info!(deck = feed.deck, ?song, qid = ?current_qid, ?pct, pos = feed.pos, "cache pause: buffering");
    } else {
        let waited_ms = since.map(|t| t.elapsed().as_millis() as u64);
        tracing::info!(deck = feed.deck, ?song, qid = ?current_qid, ?waited_ms, pos = feed.pos, "cache pause over: playing");
    }
    let _ = evt_tx.blocking_send(PlayerEvent::Buffering {
        queue_id: current_qid,
        buffering: feed.get().buffering,
    });
}

/// mpv's `cache-buffering-state` moved: publish it when it says something new.
fn follow_cache_pct(
    evt_tx: &mpsc::Sender<PlayerEvent>,
    feed: &mut FeedTracker,
    current_qid: Option<QueueId>,
    pct: i64,
) {
    if !feed.cache_pct(clamp_pct(pct)) {
        return;
    }
    tracing::debug!(deck = feed.deck, qid = ?current_qid, pct, "buffering");
    let _ = evt_tx.blocking_send(PlayerEvent::Buffering {
        queue_id: current_qid,
        buffering: feed.get().buffering,
    });
}

/// Apply one command to the mpv handle. Errors are logged (never panic): a
/// failed loadfile must reply Err to the caller and keep the actor alive.
fn handle_cmd(
    mpv: &libmpv2::Mpv,
    state_tx: &watch::Sender<PlayState>,
    evt_tx: &mpsc::Sender<PlayerEvent>,
    current: &mut Option<SongId>,
    current_qid: &mut Option<QueueId>,
    // Whether the latched entry plays LOCAL offline-store bytes. Set by the two load
    // commands from the value the handler resolved ONCE for the gesture, cleared by
    // Stop, and taken by `emit_honest_stop` onto the entry's own Eof.
    current_local: &mut bool,
    // Tracked softvol volume + play flag, so the Viz emit can report the audible
    // post-gain level and whether sound is flowing. Mutated here (the single place
    // volume + play-state actually change) and read by the af-metadata arm.
    cur_vol: &mut f64,
    playing: &mut bool,
    // What (if anything) sits prefetched at playlist index 1 (see [`WarmKind`]): a
    // CONTINUATION entry (PrefetchContinuation). Cleared / re-latched here so the
    // EndFile arm picks the right path.
    warm: &mut WarmKind,
    gain: &mut GainLine,
    feed: &mut FeedTracker,
    guard: &mut StallGuard,
    cmd: PlayerCommand,
) -> bool {
    match cmd {
        PlayerCommand::PlayUrl { song, queue_id, url, local, start, paused, reply } => {
            // A fresh play REPLACES the current entry; also drop any leftover warmed
            // entry (playlist-clear keeps only the current) so a stale prefetch can
            // never auto-advance behind this track, and restore keep-open=no (a prior
            // warm may have flipped it to always) so this track's natural EOF advances.
            // All best-effort in the chain.
            // mpv >= 0.38 syntax: `loadfile <url> <flags> <index> <options>`.
            if gain.enabled {
                gain.before_load(mpv, start.filter(|s| s.is_finite() && *s > 0.0).unwrap_or(0.0));
            }
            let remote = is_remote_stream(&url, local);
            set_cache_pause_wait(mpv, remote);
            let start_opt = start.filter(|s| s.is_finite() && *s > 0.0).map(|s| format!("start={s:.3}"));
            // A FROZEN load pauses BEFORE the file opens (mpv's `pause` persists across
            // `loadfile`), so not one buffer plays and the file cannot run to an EOF
            // whose advance would sound behind a reported pause.
            let frozen = if paused { mpv.set_property("pause", true) } else { Ok(()) };
            let loaded = frozen.and_then(|_| match &start_opt {
                Some(opt) => mpv.command("loadfile", &[&quote(&url), "replace", "-1", opt]),
                None => mpv.command("loadfile", &[&quote(&url), "replace"]),
            });
            let res = loaded
                .and_then(|_| mpv.command("playlist-clear", &[]))
                .and_then(|_| mpv.set_property("keep-open", "no"))
                .and_then(|_| mpv.set_property("pause", paused))
                .map_err(|e| PlayerError::Backend(e.to_string()));
            *warm = WarmKind::None;
            // After the load: the old file's audio is gone, so opening its guard is heard
            // by nobody, and the new file starts at unity whatever the last one did.
            guard.load(mpv, remote);
            match &res {
                Ok(()) => {
                    *current = song.clone();
                    *current_qid = queue_id;
                    *current_local = local;
                    *playing = !paused;
                    // Before the reply: whoever armed this deck reads it straight after.
                    feed.load(!local, start.filter(|s| s.is_finite() && *s > 0.0).unwrap_or(0.0));
                    let loaded_state = if paused { PlayState::Paused } else { PlayState::Playing };
                    let _ = state_tx.send(loaded_state);
                    // A load that starts INTO the file reports where its playhead is,
                    // exactly as a seek does, and BEFORE the reply so the caller's
                    // await already orders it. `try_send`, never a blocking send ahead
                    // of the reply (the deadlock note below): a full ring only drops
                    // this one position, which the next tick restates.
                    if let Some(pos) = start.filter(|s| s.is_finite() && *s > 0.0) {
                        let _ = evt_tx.try_send(PlayerEvent::TimePos { pos, queue_id });
                    }
                    // Reply BEFORE the StateChanged blocking_send: the spine's
                    // play_url().await must complete and return to draining before
                    // the state edge is pushed, or a full event ring would wedge
                    // advance (deadlock-avoidance).
                    let _ = reply.send(res);
                    let _ = evt_tx.blocking_send(PlayerEvent::StateChanged(
                        loaded_state,
                        song,
                        queue_id,
                    ));
                    return false;
                }
                Err(e) => tracing::error!(error = %e, "mpv loadfile failed"),
            }
            let _ = reply.send(res);
        }
        PlayerCommand::PrefetchContinuation { url, queue_id, song, local, reply } => {
            // The warm chain with keep-open `no`: the auto-advance
            // into the appended station at the current track's natural EOF IS the gapless
            // continuation handoff (attributed by the EndFile arm), not a hazard to guard.
            // playlist-clear drops any prior appended target (keeps the current entry),
            // keep-open=no is re-asserted (a prior skip warm may have flipped it), then the
            // station is appended; prefetch-playlist=yes warms it in the background. On ANY
            // failure leave NO warm so advance_on_eof's slice-1 cold-start is the floor.
            let res = mpv
                .command("playlist-clear", &[])
                .and_then(|_| mpv.set_property("keep-open", "no"))
                .and_then(|_| mpv.command("loadfile", &[&quote(&url), "append"]))
                .map_err(|e| PlayerError::Backend(e.to_string()));
            match &res {
                Ok(()) => {
                    *warm = WarmKind::Continuation {
                        queue_id,
                        url: url.clone(),
                        song: song.clone(),
                        local,
                    }
                }
                Err(e) => {
                    *warm = WarmKind::None;
                    tracing::warn!(error = %e, "mpv prefetch-continuation failed; continuation falls back to the cold-start");
                }
            }
            let _ = reply.send(res);
        }
        PlayerCommand::Reannounce { reply } => {
            // Reply BEFORE the (bounded) event send, as every load arm does.
            let _ = reply.send(Ok(()));
            if *playing && holds_entry(current, current_qid) {
                let _ = evt_tx.blocking_send(PlayerEvent::StateChanged(
                    PlayState::Playing,
                    current.clone(),
                    *current_qid,
                ));
            }
        }
        PlayerCommand::EmitCrossfadedEof { reply } => {
            // The crossfade is promoting the other deck, so THIS deck's entry is
            // finished. Report it before the stop that follows: a Stop yields
            // `EndFile(Stop)`, which is deliberately not an Eof, so without this the
            // track would end with no TrackEnd edge and no scrobble. `crossfaded: true`
            // tells the director to publish and scrobble WITHOUT advancing - the
            // crossfade's own commit already did that.
            let song = current.take();
            let qid = current_qid.take();
            let was_local = std::mem::take(current_local);
            if qid.is_some() {
                tracing::info!(
                    deck = feed.deck,
                    song = ?song.as_ref().map(|s| &s.0),
                    ?qid,
                    reason = "crossfaded",
                    pos = feed.pos,
                    duration = ?feed.duration,
                    "end of file"
                );
                let _ = evt_tx.blocking_send(PlayerEvent::Eof {
                    song,
                    queue_id: qid,
                    continuation_landed: false,
                    // A crossfade replaces a track that was playing fine; nothing here
                    // is evidence against the bytes, so local media is never made
                    // suspect by this path.
                    errored: false,
                    was_local,
                    crossfaded: true,
                });
            }
            let _ = reply.send(Ok(()));
        }
        PlayerCommand::DropWarm { reply } => {
            // A superseded skip dip: drop the parked warm target (playlist-clear keeps
            // only the current entry) and restore keep-open=no so the still-playing
            // current track's own natural EOF once again auto-advances the queue instead
            // of pausing behind a stale parked entry. Idempotent + best-effort: with no
            // warm entry this is a harmless playlist-clear on a single-entry playlist.
            let res = mpv
                .command("playlist-clear", &[])
                .and_then(|_| mpv.set_property("keep-open", "no"))
                .map_err(|e| PlayerError::Backend(e.to_string()));
            if let Err(e) = &res {
                tracing::warn!(error = %e, "mpv drop-warm failed");
            }
            *warm = WarmKind::None;
            let _ = reply.send(res);
        }
        PlayerCommand::Pause(reply) => {
            let res = mpv
                .set_property("pause", true)
                .map_err(|e| PlayerError::Backend(e.to_string()));
            // mpv's `pause` property flips happily over an IDLE core, so the property
            // write succeeding says nothing about whether anything is loaded (see
            // [`holds_entry`]). Publish the Paused edge only when an entry is actually
            // latched; over an empty core the honest state is the Stopped already
            // published, and claiming Paused would invent a track to un-pause.
            if res.is_ok() && holds_entry(current, current_qid) {
                *playing = false;
                // The af-metadata arm stops firing once decode halts, so without a
                // trailing resting frame the client's latest-wins viz slot would keep
                // the last playing=true level and freeze the level field lit. Emit one
                // silent, not-playing Viz so the bars settle to the resting hairline.
                let _ = evt_tx.try_send(resting_viz(*cur_vol));
                let _ = state_tx.send(PlayState::Paused);
                let _ = evt_tx.blocking_send(PlayerEvent::StateChanged(
                    PlayState::Paused,
                    current.clone(),
                    *current_qid,
                ));
            }
            let _ = reply.send(res);
        }
        PlayerCommand::Resume(reply) => {
            // The property write still runs unconditionally: clearing mpv's `pause`
            // flag over an idle core is what keeps a LATER load from starting frozen.
            let res = mpv
                .set_property("pause", false)
                .map_err(|e| PlayerError::Backend(e.to_string()));
            // But only a resume that has something to resume may publish Playing. An
            // idle core un-paused is still silent, and publishing Playing there is the
            // PHANTOM: `status`/MPRIS report playback over silence, and the handler's
            // whole nothing-loaded terminal (which keys off a raw Stopped under a
            // reported Paused) loses the very signal it reads.
            if res.is_ok() && holds_entry(current, current_qid) {
                *playing = true;
                let _ = state_tx.send(PlayState::Playing);
                let _ = evt_tx.blocking_send(PlayerEvent::StateChanged(
                    PlayState::Playing,
                    current.clone(),
                    *current_qid,
                ));
            }
            let _ = reply.send(res);
        }
        PlayerCommand::StopDrained(reply) => {
            let _ = reply.send(Ok(()));
            // The output latency, read from mpv rather than assumed: its own audio
            // buffer, plus a margin for the sound server's quantum behind it.
            let buffer = mpv.get_property::<f64>("audio-buffer").unwrap_or(0.2);
            let drain = Duration::try_from_secs_f64(buffer.clamp(0.0, 2.0) + STOP_DRAIN_MARGIN_SECS)
                .unwrap_or(Duration::from_millis(400));
            std::thread::sleep(drain);
            let (tx, _rx) = oneshot::channel();
            return handle_cmd(mpv, state_tx, evt_tx, current, current_qid, current_local, cur_vol, playing, warm, gain, feed, guard, PlayerCommand::Stop(tx));
        }
        PlayerCommand::Stop(reply) => {
            let res = mpv
                .command("stop", &[])
                .map_err(|e| PlayerError::Backend(e.to_string()));
            guard.load(mpv, false);
            // Restore keep-open=no (a live warm may have flipped it to always) so a
            // later play is never wedged paused at its own EOF. Best-effort.
            let _ = mpv.set_property("keep-open", "no");
            *current = None;
            let stopped_qid = current_qid.take();
            *current_local = false;
            *playing = false;
            feed.idle();
            // mpv `stop` empties the playlist, so any warmed entry is gone too.
            *warm = WarmKind::None;
            // Resting frame so the level field settles instead of freezing at the
            // pre-stop loudness (the af-metadata arm goes silent once decode stops).
            let _ = evt_tx.try_send(resting_viz(*cur_vol));
            let _ = state_tx.send(PlayState::Stopped);
            // Stamped with the row this deck held: the outgoing deck of a committed
            // crossfade stops while the other deck carries the head, and that is not
            // a transport stop.
            let _ = evt_tx.blocking_send(PlayerEvent::StateChanged(PlayState::Stopped, None, stopped_qid));
            let _ = reply.send(res);
        }
        PlayerCommand::Seek { secs, reply } => {
            // The level goes into the option string BEFORE the seek, so the graph
            // the seek's reset rebuilds is built from it (see `GainLine::seek`).
            if gain.enabled {
                gain.seek(mpv, secs, *playing);
            }
            let res = mpv
                .command("seek", &[&secs.to_string(), "absolute"])
                .map_err(|e| PlayerError::Backend(e.to_string()));
            // The seek rebuilds every filter from its option string: unity, here.
            guard.reset(mpv);
            if res.is_ok() {
                let _ = evt_tx.blocking_send(PlayerEvent::TimePos {
                    pos: secs,
                    queue_id: *current_qid,
                });
            }
            let _ = reply.send(res);
        }
        PlayerCommand::SetVolume { vol, reply } if gain.enabled => {
            gain.set_vol(mpv, vol as f64, *playing);
            *cur_vol = vol as f64;
            let _ = reply.send(Ok(()));
        }
        PlayerCommand::SetVolumeF64 { vol, reply } if gain.enabled => {
            gain.set_vol(mpv, vol, *playing);
            *cur_vol = vol;
            let _ = reply.send(Ok(()));
        }
        PlayerCommand::SetVolume { vol, reply } => {
            let res = mpv
                .set_property("volume", vol as i64)
                .map_err(|e| PlayerError::Backend(e.to_string()));
            if res.is_ok() {
                *cur_vol = vol as f64;
            }
            let _ = reply.send(res);
        }
        PlayerCommand::SetVolumeF64 { vol, reply } => {
            // The fractional fade seam: mpv's `volume` property accepts a double,
            // so a sub-integer envelope step lands without rounding to the u8
            // grid. The caller (the dB sink) has already inverted the cube.
            let res = mpv
                .set_property("volume", vol)
                .map_err(|e| PlayerError::Backend(e.to_string()));
            if res.is_ok() {
                *cur_vol = vol;
            }
            let _ = reply.send(res);
        }
        PlayerCommand::DumpCache { back, fwd, max_secs, min_secs, path, reply } => {
            // Everything below runs in ONE uninterrupted stretch on this thread, which is
            // the point: the position, the cache state, the dump and the byte count are
            // all sampled in the same instant, so no queue advance can interleave between
            // the command and the check that it produced anything.
            let pos = match mpv.get_property::<f64>("time-pos") {
                Ok(p) if p.is_finite() => p,
                _ => {
                    let _ = reply.send(Err(DumpFailure::NoEntry));
                    return false;
                }
            };
            let state = mpv
                .get_property::<libmpv2::mpv_node::MpvNode>("demuxer-cache-state")
                .map(parse_cache_state)
                .unwrap_or_default();
            let (start, end) = match crate::tape::plan_window(
                pos,
                back,
                fwd,
                &state.ranges,
                max_secs,
                min_secs,
            ) {
                Ok(w) => w,
                // Refused BEFORE any command is issued, so a press three seconds after a
                // load costs nothing at all.
                Err(crate::tape::WindowError::NoPosition) => {
                    let _ = reply.send(Err(DumpFailure::NoEntry));
                    return false;
                }
                Err(crate::tape::WindowError::TooThin { available }) => {
                    let _ = reply.send(Err(DumpFailure::TooThin { available }));
                    return false;
                }
            };
            // BOTH bounds are finite numbers formatted here. There is no code path that
            // can produce the continuous-append sentinel (see the variant's doc), and the
            // `raw` prefix disables mpv's property expansion, which otherwise runs on all
            // string arguments regardless of quoting.
            let (start_s, end_s) = (format!("{start:.3}"), format!("{end:.3}"));
            let res = mpv.command(
                "raw",
                &["dump-cache", &start_s, &end_s, &quote(&path.to_string_lossy())],
            );
            if let Err(e) = res {
                let _ = reply.send(Err(DumpFailure::Backend(e.to_string())));
                return false;
            }
            // LAYER 1 of the verify, and it belongs HERE rather than at the caller: one
            // stat costs microseconds, neither writes nor fsyncs, and it closes the window
            // in which a warm switch could land between the dump and the check.
            let bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            if bytes == 0 {
                // The measured case. Remove the empty file rather than leaving litter the
                // caller has to reason about.
                let _ = std::fs::remove_file(&path);
                let _ = reply.send(Err(DumpFailure::Empty));
                return false;
            }
            let pos_after = mpv.get_property::<f64>("time-pos").ok().filter(|p| p.is_finite());
            let _ = reply.send(Ok(DumpOutcome {
                bytes,
                start,
                end,
                pos_at_dump: pos,
                pos_after,
                bof_cached: state.bof_cached,
                entry: *current_qid,
            }));
        }
        // The mpv actor never receives TestEof (only NullPlayer does), but the
        // command enum carries it in test builds so this arm keeps the match total.
        #[cfg(test)]
        PlayerCommand::TestEof => {}
        #[cfg(test)]
        PlayerCommand::TestFlow { reply, .. } => {
            let _ = reply.send(Ok(()));
        }
        #[cfg(test)]
        PlayerCommand::WitnessProbe(reply) => {
            let path: Option<String> = mpv.get_property::<String>("path").ok();
            let core_idle: bool = mpv.get_property("core-idle").unwrap_or(true);
            let volume: f64 = if gain.enabled { *cur_vol } else { mpv.get_property("volume").unwrap_or(0.0) };
            let _ = reply.send(DeckProbe {
                path,
                core_idle,
                volume,
                pts: mpv.f64_prop("audio-pts"),
                cache: mpv
                    .get_property::<libmpv2::mpv_node::MpvNode>("demuxer-cache-state")
                    .map(parse_cache_state)
                    .unwrap_or_default(),
                buffering: mpv.bool_prop("paused-for-cache").unwrap_or(false),
                pause_wait: mpv.f64_prop("cache-pause-wait"),
                af: mpv.str_prop("af").unwrap_or_default(),
                heard: read_audibility(mpv, gain, guard, *cur_vol),
            });
        }
        PlayerCommand::Audibility(reply) => {
            let _ = reply.send(read_audibility(mpv, gain, guard, *cur_vol));
        }
    }
    false
}

/// TEST-ONLY: one deck's real mpv state at one instant (see
/// [`PlayerHandle::witness_probe`]). `core_idle = false` means mpv is actually
/// pushing decoded audio; `volume` is the softvol property (0..=100, cubic).
#[cfg(test)]
#[derive(Debug, Clone, Default)]
pub(crate) struct DeckProbe {
    pub path: Option<String>,
    pub core_idle: bool,
    pub volume: f64,
    pub pts: Option<f64>,
    pub cache: CacheState,
    /// `paused-for-cache`: mpv is waiting out an underrun.
    pub buffering: bool,
    /// `cache-pause-wait` as this deck holds it now.
    pub pause_wait: Option<f64>,
    /// The `af` option string, whole.
    pub af: String,
    pub heard: Audibility,
}

/// What one deck is AUDIBLY doing, read from mpv and the gain line at one instant: the
/// things that can each silence a deck the handler believes is playing. `out_db` is
/// the post-gain output meter, so a gain command the filter never received shows up
/// as `gain_db` high with `out_db` silent while `in_db` (the pre-gain tap) is not.
#[derive(Debug, Clone, Default)]
pub(crate) struct Audibility {
    pub pause: bool,
    pub core_idle: bool,
    pub mute: bool,
    /// mpv's softvol (parked at 100 while the gain filter owns the level).
    pub volume: f64,
    /// The level last commanded to the deck, dB (`-inf` silent).
    pub gain_db: f64,
    /// The level the filter's option string holds: what any rebuild starts at.
    pub opt_db: f64,
    /// Pre-gain and post-gain RMS of the last frame, dBFS; `None` with no reading.
    pub in_db: Option<f32>,
    pub out_db: Option<f32>,
    /// The stall guard's level at the playhead, linear (1 = open, 0 = holding a
    /// predicted stall silent on purpose, see [`StallGuard`]).
    pub guard: f64,
}

impl std::fmt::Display for Audibility {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let db = |v: Option<f32>| v.map_or("-".to_string(), |v| format!("{v:.1}"));
        write!(
            f,
            "pause={} idle={} mute={} volume={:.1} gain_db={:.1} opt_db={:.1} in_db={} out_db={} guard={:.2}",
            self.pause,
            self.core_idle,
            self.mute,
            self.volume,
            self.gain_db,
            self.opt_db,
            db(self.in_db),
            db(self.out_db),
            self.guard
        )
    }
}

fn read_audibility(mpv: &libmpv2::Mpv, gain: &GainLine, guard: &StallGuard, cur_vol: f64) -> Audibility {
    let rms = |label: &str| {
        mpv.get_property::<libmpv2::mpv_node::MpvNode>(&format!("af-metadata/{label}"))
            .ok()
            .and_then(parse_astats_levels)
            .map(|(rms, _)| rms)
    };
    Audibility {
        pause: mpv.get_property("pause").unwrap_or(false),
        core_idle: mpv.get_property("core-idle").unwrap_or(true),
        mute: mpv.get_property("mute").unwrap_or(false) || mpv.get_property("ao-mute").unwrap_or(false),
        volume: mpv.get_property("volume").unwrap_or(0.0),
        gain_db: if gain.enabled { gain.level_db } else { vol_to_gain_db(cur_vol) },
        opt_db: if gain.enabled { gain.opt_level_db } else { vol_to_gain_db(cur_vol) },
        in_db: rms("viz"),
        out_db: rms("out"),
        guard: mpv.f64_prop("audio-pts").map_or(1.0, |p| guard.level_at(p)),
    }
}

// ── the sample-accurate gain line ───────────────────────────────────────────

/// mpv's own `audio-buffer`, set explicitly so the gain lead below is a stated
/// number rather than an inherited default. The smallest that never underran on the
/// listen rig's 4096-frame (85 ms) quantum under a loaded machine (measured: 0.075
/// and 0.06 dropped audio constantly, 0.1 and up never did); every gain change waits
/// behind it, so smaller is more responsive.
const AUDIO_BUFFER_SECS: f64 = 0.1;

/// mpv `network-timeout`: how long a stream may deliver NO bytes (connect included)
/// before its load counts as failed. Long enough for a slow server's first byte,
/// short enough that a blocked one is named within a quarter minute, not a minute.
pub(crate) const STREAM_STALL_SECS: f64 = 15.0;

/// mpv `cache-pause-wait` for a REMOTE stream: how much must be buffered before audio
/// resumes after an underrun. mpv's own 1 s is spent again almost at once on a link
/// slower than the stream, so a thin link cycled play / stall every second or two;
/// fewer, longer waits are the kinder shape.
const REMOTE_CACHE_PAUSE_WAIT_SECS: f64 = 2.5;

/// mpv's own `cache-pause-wait`, put back for anything read off disk.
const LOCAL_CACHE_PAUSE_WAIT_SECS: f64 = 1.0;

/// Whether an entry's bytes come over HTTP(S) while it plays. A file on disk (the
/// offline store, or any other path) never waits on a network.
fn is_remote_stream(url: &str, local: bool) -> bool {
    let has = |scheme: &str| url.get(..scheme.len()).is_some_and(|p| p.eq_ignore_ascii_case(scheme));
    !local && (has("http://") || has("https://"))
}

/// Set `cache-pause-wait` for the entry this deck is about to play (or just advanced
/// into). Best-effort: a refusal leaves mpv's own wait, which still plays.
fn set_cache_pause_wait(mpv: &libmpv2::Mpv, remote: bool) {
    let secs = if remote { REMOTE_CACHE_PAUSE_WAIT_SECS } else { LOCAL_CACHE_PAUSE_WAIT_SECS };
    if let Err(e) = mpv.set_property("cache-pause-wait", secs) {
        tracing::warn!(error = %e, secs, "cache-pause-wait refused; keeping mpv's own");
    }
}

/// How far AHEAD of the playback position a gain change is anchored, in stream
/// seconds: past everything mpv has already decoded (its audio buffer plus up to one
/// sound-server quantum: a step sent to the filter was heard 102-178 ms later at a
/// 0.1 s buffer on a 4096-frame graph), so a new ramp never rewrites audio the
/// filter has already scaled. It is also the latency
/// between a commanded level and the room hearing it, which every terminal that
/// follows a fade (freeze, stop, load at the trough) waits out - see
/// [`GAIN_SETTLE`].
const GAIN_LEAD_SECS: f64 = AUDIO_BUFFER_SECS + 0.09;

/// [`GAIN_LEAD_SECS`] as a wait: the time from the last commanded gain to it being
/// what plays.
pub(crate) const GAIN_SETTLE: Duration = Duration::from_millis(240);

/// An isolated level change (no ramp in flight) still lands as a ramp this long,
/// never as a step: a step in gain is a click.
const GAIN_MIN_RAMP_SECS: f64 = 0.02;

/// A deck commanded up BEFORE its audio arrived (a stream that opened late) enters over
/// this long from the level its graph was built at, never at the commanded level at once:
/// every rise commanded in between reached no filter, so the whole of it is still owed.
const GAIN_ENTRY_SECS: f64 = 0.6;

/// A knot this long after the previous one is a new gesture, not the next tick of
/// the same ramp: hold the old level until just before it.
const GAIN_GAP_SECS: f64 = 0.1;

/// How far (dB) a knot may sit off the line through its neighbours and still be
/// merged away (see [`GainLine::set_vol`]).
const GAIN_MERGE_DB: f64 = 0.05;

/// The dB a zero gain is drawn toward inside a ramp (the end itself is exact 0).
const GAIN_SILENCE_DB: f64 = -120.0;

/// Within this many seconds of the file's end, while a gapless entry is appended
/// behind it, the filter's option string is kept in step with the live level: mpv
/// rebuilds the filter chain for the next file of a gapless advance FROM that string
/// (measured), so it must carry the level there.
const GAIN_EOF_SYNC_SECS: f64 = 1.5;

/// Rewriting the option string while audio flows is NOT seamless on a real sound
/// server: mpv drops the audio buffered in the chain it replaces (measured on the
/// private PipeWire graph, 2026-12-23: a phase splice every time, heard as a crackle;
/// mpv's encode mode buffers nothing there and hides it). So a flowing deck rewrites
/// it only where a rebuild is coming anyway (the gapless sync above), and then at most
/// this often, which bounds the staleness a fade can carry across a boundary.
const GAIN_OPT_MIN_INTERVAL: Duration = Duration::from_millis(250);

/// mpv's lavfi wrapper FREES the graph on a seek's reset and rebuilds it from the
/// option string when the new position's audio arrives (filters/f_lavfi.c
/// `lavfi_reset`), so an `af-command` sent in between lands on a graph that is
/// about to die. Once the playhead has run this far past the seek target (the rise,
/// plus the quantum `audio-pts` may run ahead of the room), the rebuilt graph is
/// playing and has finished its rise, and the live line is sent to it again. Sooner
/// and the command could replace the rise halfway (`audio-pts` reads the target the
/// moment the seek is issued), a step.
const GAIN_SEEK_SETTLED_SECS: f64 = 0.15;

/// The duck before a seek, seconds.
const GAIN_SEEK_DUCK_SECS: f64 = 0.05;

/// A seek waits until the playback clock is this far past its duck's end: mpv's
/// `audio-pts` runs up to one sound-server quantum AHEAD of what is heard (85 ms on
/// the listen rig's 4096-frame graph; at a 0.03 margin the seek still cut a
/// relative seek mid-duck, a click, in both strict runs)...
const GAIN_SEEK_DUCK_MARGIN_SECS: f64 = 0.1;
/// ...but never longer than this (a stalled clock must not hold the seek).
const GAIN_SEEK_DUCK_MAX: Duration = Duration::from_millis(500);

/// A seek whose audio never arrives (a stalled stream) stops waiting after this.
const GAIN_SEEK_GIVE_UP: Duration = Duration::from_secs(5);

/// The rebuilt filter after a seek rises from silence over this long instead of
/// starting at full level: the first post-seek sample otherwise lands as a step.
const GAIN_SEEK_RAMP_SECS: f64 = 0.03;

/// A filter instance that started this close to its stream's t = 0 is a rebuild
/// for a NEW file (a gapless advance), not one of ours mid-file.
const GAIN_NEW_FILE_SECS: f64 = 0.5;

/// The deck's gain, applied INSIDE the audio path by a labelled lavfi `volume`
/// filter evaluated per 64-sample frame against the stream time `t`, instead of
/// mpv's `volume` property.
///
/// WHY: mpv applies its softvol once per output chunk, and a chunk is a whole
/// sound-server quantum (85 ms on a 4096-frame graph, measured: a 0.5 s pause fade
/// arrived as 7-10 dB stairs 85 ms apart, each one a click). No tick rate can beat
/// that. Here the commanded levels become knots of a piecewise linear-in-dB line
/// over stream time, so the gain moves every 1.3 ms whatever the quantum is, and the
/// fade above keeps speaking plain levels at its own ticks.
///
/// Outside the knots: just before the first one (audio decoded ahead of the lead)
/// the line holds its STARTING level; well before it (a backward seek, a new file)
/// and after the last one it holds the LATEST commanded level. A filter rebuilt
/// from the option string for a new file always starts at the level the option
/// last recorded, and a running graph that mpv rebuilt on its own (a format change)
/// is detected from `audio-params` and ramped from that recorded level to the live one.
struct GainLine {
    /// Whether the filter exists; without it the deck falls back to softvol.
    enabled: bool,
    /// (stream t, dB) knots, strictly increasing in t.
    knots: Vec<(f64, f64)>,
    /// The latest commanded level, dB (`-inf` = silence).
    level_db: f64,
    /// The expression the running filter instance evaluates.
    live_expr: String,
    /// The level a rebuild from the option string starts a new file at.
    opt_level_db: f64,
    opt_written: Option<std::time::Instant>,
    /// Wall instant of the last knot: consecutive ticks of one ramp are spaced by
    /// the time between the commands, not by the playhead's jitter, so an
    /// equal-dB-per-tick fade stays collinear and collapses to two knots.
    last_at: Option<std::time::Instant>,
    /// A seek whose rebuilt graph has not yet been seen to play: (target, issued).
    /// Until it has, a sent command may have been lost (see [`GAIN_SEEK_SETTLED_SECS`]).
    seek_pending: Option<(f64, std::time::Instant)>,
    /// The decoder's output format the running graph was last seen fed with: a change
    /// mid-file reinitialises the lavfi graph from the option string (see
    /// [`GainLine::tick`]). `None` until audio is seen after a load or seek.
    params: Option<String>,
}

fn gain_lin(db: f64) -> f64 {
    if db.is_finite() { 10f64.powf(db / 20.0) } else { 0.0 }
}

fn vol_to_gain_db(vol: f64) -> f64 {
    if vol <= 0.0 { f64::NEG_INFINITY } else { 60.0 * (vol.min(100.0) / 100.0).log10() }
}

fn gain_filter_string(expr: &str) -> String {
    format!("@gain:lavfi=[asetnsamples=n=64:p=0,volume=volume='{expr}':eval=frame:precision=float]")
}

fn same_db(a: f64, b: f64) -> bool {
    (a.is_infinite() && b.is_infinite()) || (a - b).abs() < 0.05
}

/// The slice of mpv the [`GainLine`] drives, so its bookkeeping can be proven against
/// a model of the one thing that matters here: WHEN the filter graph exists and what
/// it is rebuilt from.
trait GainMpv {
    fn f64_prop(&self, name: &str) -> Option<f64>;
    fn bool_prop(&self, name: &str) -> Option<bool>;
    fn str_prop(&self, name: &str) -> Option<String>;
    /// Rewrite the `af` chain (the running graph is rebuilt from it). `false`: refused.
    fn set_af(&self, chain: &str) -> bool;
    /// Send the gain filter a new expression. Best-effort, as mpv's own is.
    fn af_command(&self, expr: &str);
}

impl GainMpv for libmpv2::Mpv {
    fn f64_prop(&self, name: &str) -> Option<f64> {
        self.get_property(name).ok()
    }
    fn bool_prop(&self, name: &str) -> Option<bool> {
        self.get_property(name).ok()
    }
    fn str_prop(&self, name: &str) -> Option<String> {
        self.get_property(name).ok()
    }
    fn set_af(&self, chain: &str) -> bool {
        self.set_property("af", chain).is_ok()
    }
    fn af_command(&self, expr: &str) {
        // The lavfi graph holds two filters and only `volume` takes the command, so
        // mpv reports an error even when it applied: not a failure signal.
        let _ = self.command("af-command", &["gain", "volume", &quote(expr)]);
    }
}

impl GainLine {
    fn new() -> Self {
        GainLine {
            enabled: false,
            knots: Vec::new(),
            level_db: 0.0,
            live_expr: Self::const_expr(0.0),
            opt_level_db: 0.0,
            opt_written: None,
            last_at: None,
            seek_pending: None,
            params: None,
        }
    }

    fn const_expr(db: f64) -> String {
        format!("{:.9}", gain_lin(db))
    }

    /// The expression for the current knots, in this file's timeline.
    fn expr(&self) -> String {
        let last = Self::const_expr(self.level_db);
        if self.knots.len() < 2 {
            return last;
        }
        let seg = |a: (f64, f64), b: (f64, f64)| {
            let da = if a.1.is_finite() { a.1 } else { GAIN_SILENCE_DB };
            let db = if b.1.is_finite() { b.1 } else { GAIN_SILENCE_DB };
            format!(
                "pow(10,({da:.4}+({:.4})*(t-{:.4})/{:.4})/20)",
                db - da,
                a.0,
                (b.0 - a.0).max(1e-6)
            )
        };
        let mut e = last.clone();
        for w in self.knots.windows(2).rev() {
            e = format!("if(lt(t,{:.4}),{},{e})", w[1].0, seg(w[0], w[1]));
        }
        let t0 = self.knots[0].0;
        let first = Self::const_expr(self.knots[0].1);
        format!(
            "if(isnan(t),{first},if(lt(t,{:.4}),{last},if(lt(t,{t0:.4}),{first},{e})))",
            t0 - GAIN_LEAD_SECS - 0.25
        )
    }

    /// The option string's expression: a rebuild that starts at the top of a stream
    /// (the next file of a gapless advance) holds the latest level; a rebuild mid-file
    /// runs the live line.
    fn option_expr(&self) -> String {
        format!(
            // `t - n*64/sample_rate` is the stream time this filter INSTANCE started
            // at (64-sample frames from asetnsamples). `nb_consumed_samples` and
            // `nb_samples` evaluate to NaN in this build (measured), `n` does not.
            "if(lt(t-n*64/sample_rate,{GAIN_NEW_FILE_SECS}),{},{})",
            Self::const_expr(self.level_db),
            self.expr()
        )
    }

    /// The whole `af` chain around a gain expression, richest first: the viz tap
    /// (pre-gain, the HUD meter), the gain, the stall guard's own stage (its option
    /// string never changes, see [`StallGuard`]), and the OUTPUT meter (post-gain, what
    /// the deck actually sends on - the one place a lost gain command is visible). Each
    /// fallback drops a meter, never the gain or the guard.
    fn chains(expr: &str) -> [String; 3] {
        let viz = "@viz:astats=metadata=1:reset=1";
        let out = "@out:astats=metadata=1:reset=1";
        let g = format!("{},{GUARD_FILTER}", gain_filter_string(expr));
        [format!("{viz},{g},{out}"), format!("{viz},{g}"), g]
    }

    /// Install the filter (plus the viz tap) on a fresh core; the softvol is then
    /// parked at unity.
    fn install(&mut self, mpv: &libmpv2::Mpv) {
        let viz = "@viz:astats=metadata=1:reset=1";
        let [full, no_out, bare] = Self::chains(&Self::const_expr(self.level_db));
        if mpv.set_property("af", full.as_str()).is_ok() || mpv.set_property("af", no_out.as_str()).is_ok() {
            self.enabled = true;
        } else if mpv.set_property("af", bare.as_str()).is_ok() {
            tracing::warn!("viz astats filter unavailable; playback continues without the HUD level meter");
            self.enabled = true;
        } else {
            tracing::warn!("gain filter unavailable; volume falls back to mpv softvol (stepped per output chunk)");
            if let Err(e) = mpv.set_property("af", viz) {
                tracing::warn!(error = %e, "viz astats filter unavailable; playback continues without the HUD level meter");
            }
        }
        if self.enabled {
            let _ = mpv.set_property("volume", 100.0f64);
        }
    }

    /// Rewrite the option string (the filter is rebuilt from it at once).
    fn write_option(&mut self, mpv: &impl GainMpv) {
        self.write_option_expr(mpv, self.option_expr());
    }

    fn write_option_expr(&mut self, mpv: &impl GainMpv, expr: String) {
        let ok = Self::chains(&expr).iter().any(|c| mpv.set_af(c));
        if ok {
            self.opt_level_db = self.level_db;
            self.opt_written = Some(std::time::Instant::now());
            self.live_expr = expr;
        } else {
            tracing::warn!("gain filter option rewrite refused; a rebuilt filter may start at a stale level");
        }
    }

    fn send(&mut self, mpv: &impl GainMpv, flowing: bool) {
        if !flowing {
            // Nothing is decoding (idle, paused): the option string IS what the
            // next audio meets, and a rebuild costs nothing audible.
            if !same_db(self.opt_level_db, self.level_db) || self.knots.len() >= 2 || self.opt_written.is_none() {
                self.write_option(mpv);
            }
            return;
        }
        let expr = self.expr();
        if expr == self.live_expr {
            return;
        }
        mpv.af_command(&expr);
        self.live_expr = expr;
    }

    /// Command a new level. A flowing deck ramps to it along stream time; a deck
    /// that is not decoding takes it at once (nothing audible to smooth).
    fn set_vol(&mut self, mpv: &impl GainMpv, vol: f64, flowing: bool) {
        let db = vol_to_gain_db(vol);
        let pts: Option<f64> = if flowing { mpv.f64_prop("audio-pts") } else { None };
        match pts.filter(|p| p.is_finite()) {
            None => {
                self.knots.clear();
                self.last_at = None;
                self.level_db = db;
            }
            Some(pos) => {
                // Drop knots that are wholly behind the playhead, keeping the one the
                // current segment starts from.
                while self.knots.len() >= 2 && self.knots[1].0 <= pos - 0.05 {
                    self.knots.remove(0);
                }
                let now = std::time::Instant::now();
                let anchor = pos + GAIN_LEAD_SECS;
                let since = self.last_at.map(|t| now.duration_since(t).as_secs_f64());
                let at = match (self.knots.last().copied(), since) {
                    // The next tick of a ramp in flight: spaced by wall time.
                    (Some((tl, _)), Some(dt)) if dt <= GAIN_GAP_SECS && tl + dt >= anchor - GAIN_GAP_SECS => {
                        tl + dt.max(0.001)
                    }
                    // A new gesture: hold the current line until just before the anchor.
                    (Some((tl, dl)), _) => {
                        let at = anchor.max(tl + GAIN_MIN_RAMP_SECS + 0.001);
                        self.knots.push((at - GAIN_MIN_RAMP_SECS, dl));
                        at
                    }
                    // The file just opened and its graph still plays the level it was
                    // built at: nothing commanded since the load has reached it.
                    (None, _) if self.seek_pending.is_some() && !same_db(self.opt_level_db, self.level_db) => {
                        self.enter(pos, db)
                    }
                    (None, _) => {
                        self.knots.push((anchor - GAIN_MIN_RAMP_SECS, self.level_db));
                        anchor
                    }
                };
                self.last_at = Some(now);
                self.knots.push((at, db));
                // Near-collinear runs (an equal-dB-per-tick fade, its ticks jittered by
                // a few ms) collapse to their ends, so the expression stays a handful of
                // segments. The middle knot goes when it sits within GAIN_MERGE_DB of the
                // straight line through its neighbours: smoothing the jitter, not the shape.
                let n = self.knots.len();
                if n >= 3 {
                    let (a, b, c) = (self.knots[n - 3], self.knots[n - 2], self.knots[n - 1]);
                    if a.1.is_finite() && b.1.is_finite() && c.1.is_finite() && c.0 > a.0 {
                        let on_line = a.1 + (c.1 - a.1) * (b.0 - a.0) / (c.0 - a.0);
                        if (b.1 - on_line).abs() <= GAIN_MERGE_DB {
                            self.knots.remove(n - 2);
                        }
                    }
                }
                self.level_db = db;
            }
        }
        self.send(mpv, flowing);
    }

    /// From the actor loop (every <= 100 ms): collapse a line whose ramp has fully
    /// played into its constant, catch a graph mpv rebuilt on its own, and, when a
    /// gapless entry is appended behind this file (`gapless_next`), keep the option
    /// string its rebuild starts from in step with the level near the end, rate-limited.
    ///
    /// AT REST the option string is NOT rewritten (it was, once per settled level
    /// change, and that rebuild was the crackle heard after every volume change and
    /// every track change: see [`GAIN_OPT_MIN_INTERVAL`]). The rebuilds it guarded
    /// against are all covered where they happen: a load and a seek write the option
    /// themselves, a pause writes it (nothing flows), the gapless advance is synced
    /// below, and a format change mid-file is seen in `audio-params` and ramped.
    fn tick(&mut self, mpv: &impl GainMpv, flowing: bool, gapless_next: bool) {
        if !self.enabled || !flowing {
            return;
        }
        let pos: Option<f64> = mpv.f64_prop("audio-pts").filter(|p: &f64| p.is_finite());
        let Some(pos) = pos else { return };
        if let Some((target, at)) = self.seek_pending {
            let idle: bool = mpv.bool_prop("core-idle").unwrap_or(true);
            if (!idle && pos > target + GAIN_SEEK_SETTLED_SECS) || at.elapsed() > GAIN_SEEK_GIVE_UP {
                // The rebuilt graph is playing: whatever was commanded while it did not
                // exist reaches it now.
                self.seek_pending = None;
                self.params = Self::audio_params(mpv);
                // Nothing commanded since the seek: the rebuilt graph already holds
                // the level, and touching it is a needless command.
                if self.knots.len() >= 2 || !same_db(self.opt_level_db, self.level_db) {
                    if self.knots.len() < 2 {
                        let at = self.enter(pos, self.level_db);
                        self.knots.push((at, self.level_db));
                    }
                    self.live_expr.clear();
                    self.send(mpv, flowing);
                }
            }
        }
        if self.seek_pending.is_none() {
            let now = Self::audio_params(mpv);
            if now.is_some() && self.params.is_some() && now != self.params {
                // The decoder's format changed under a running file: mpv reinitialised
                // the graph from the option string, so it now plays the level that
                // string recorded. Ramp from there to the live line.
                tracing::debug!(from = ?self.params, to = ?now, "audio format changed mid-file; gain graph rebuilt, re-asserting the level");
                self.reassert(mpv, pos);
            }
            if now.is_some() {
                self.params = now;
            }
        }
        if self.knots.last().is_some_and(|k| pos > k.0 + 0.1) {
            self.knots.clear();
            self.last_at = None;
            self.send(mpv, flowing);
        }
        let dur: f64 = mpv.f64_prop("duration").unwrap_or(f64::INFINITY);
        // The rebuild happens when the DECODER reaches the end, a lead ahead of `pos`.
        let near_end = dur.is_finite() && dur - pos < GAIN_EOF_SYNC_SECS + GAIN_LEAD_SECS;
        let due = self.opt_written.is_none_or(|w| w.elapsed() >= GAIN_OPT_MIN_INTERVAL);
        if gapless_next && near_end && due && !same_db(self.opt_level_db, self.level_db) {
            self.write_option(mpv);
        }
    }

    /// Lay the start of a late file's entry: from the level its graph was built at
    /// ([`Self::opt_level_db`]) toward `db`. Returns when it should be reached, for the
    /// caller to push that last knot. Silence is left at the perceptual floor, so the
    /// ramp is spent on levels that can be heard.
    fn enter(&mut self, pos: f64, db: f64) -> f64 {
        let from = self.opt_level_db;
        let at = pos + GAIN_LEAD_SECS;
        self.knots = vec![(at - GAIN_MIN_RAMP_SECS, from)];
        if from.is_finite() && db <= from || db <= SYNTH_FLOOR_DB {
            return at;
        }
        if from < SYNTH_FLOOR_DB {
            self.knots.push((at, SYNTH_FLOOR_DB));
        }
        at + GAIN_ENTRY_SECS
    }

    /// The decoder's output format, as one comparable string.
    fn audio_params(mpv: &impl GainMpv) -> Option<String> {
        let rate = mpv.f64_prop("audio-params/samplerate")?;
        let ch = mpv.f64_prop("audio-params/channel-count")?;
        let fmt = mpv.str_prop("audio-params/format").unwrap_or_default();
        Some(format!("{rate}/{ch}/{fmt}"))
    }

    /// A graph rebuilt from the option string plays the level that string recorded
    /// (`opt_level_db`); bring it to the live level as a ramp, never a step. A no-op
    /// when the two already agree and no line is in flight.
    fn reassert(&mut self, mpv: &impl GainMpv, pos: f64) {
        self.live_expr.clear();
        if self.knots.len() < 2 && !same_db(self.opt_level_db, self.level_db) {
            let anchor = pos + GAIN_LEAD_SECS;
            self.knots = vec![(anchor - GAIN_MIN_RAMP_SECS, self.opt_level_db), (anchor, self.level_db)];
            self.last_at = None;
        }
        self.send(mpv, true);
    }

    /// The stream timeline restarted (the next file of a gapless advance): the knots belong to the
    /// old one. Hold the latest level.
    /// The new file's graph was built from the option string, so it starts at the level
    /// that string recorded; a stale one is ramped to the live level, not stepped.
    fn rebase(&mut self, mpv: &impl GainMpv, flowing: bool) {
        self.knots.clear();
        self.last_at = None;
        self.params = None;
        match mpv.f64_prop("audio-pts").filter(|p| p.is_finite()) {
            Some(pos) if flowing => self.reassert(mpv, pos),
            _ => {
                self.live_expr.clear();
                self.send(mpv, flowing);
            }
        }
    }

    /// Before a load: the new file's chain is built from the option string, so it
    /// must hold exactly the latest level.
    /// A seek: mpv frees the filter graph and rebuilds it from the option string
    /// when the new position's audio arrives, so the level must be IN the option
    /// string - an `af-command` here reaches only the graph being thrown away (the
    /// silent-after-seek bug: a deck that had been ramped up by commands came back at
    /// whatever level its option string last held, e.g. the silence a crossfade's
    /// incoming deck was loaded at). A flowing deck ducks to silence on the live
    /// graph first and seeks once the duck is what plays; the rebuilt instance then
    /// holds the latest level, reached by a short rise from its own first sample.
    /// Blocks this deck's actor for the duck (about a quarter second).
    fn seek(&mut self, mpv: &impl GainMpv, secs: f64, flowing: bool) {
        self.knots.clear();
        self.last_at = None;
        self.params = None;
        if !flowing {
            // Paused / idle: the resume path ramps from silence anyway.
            self.seek_pending = None;
            self.write_option(mpv);
            return;
        }
        let lvl = Self::const_expr(self.level_db);
        // Duck first: mpv throws its buffered audio away at the seek, so a seek at
        // level is a splice from one waveform into another (a click every time, on
        // the listen rig). The duck runs on the live graph, anchored past what is
        // already decoded, and the seek waits until it is what plays.
        if let Some(pos) = mpv.f64_prop("audio-pts").filter(|p| p.is_finite()) {
            let a = pos + GAIN_LEAD_SECS;
            let b = a + GAIN_SEEK_DUCK_SECS;
            // Linear in AMPLITUDE: a linear-in-dB duck spends its length inaudible and
            // is heard as a cut (measured: clicks at the duck's edge).
            let duck = format!("if(lt(t,{a:.4}),{lvl},if(lt(t,{b:.4}),{lvl}*({b:.4}-t)/{GAIN_SEEK_DUCK_SECS},0))");
            mpv.af_command(&duck);
            // Wait on the PLAYBACK clock, not a fixed sleep: what has been heard is
            // the honest signal (a fixed 240 ms still cut some seeks mid-duck).
            let t0 = std::time::Instant::now();
            while t0.elapsed() < GAIN_SEEK_DUCK_MAX {
                let p: f64 = mpv.f64_prop("audio-pts").unwrap_or(f64::NAN);
                if !p.is_finite() || p >= b + GAIN_SEEK_DUCK_MARGIN_SECS {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        self.seek_pending = Some((secs, std::time::Instant::now()));
        // `n*64/sample_rate` is the time since this instance started (see option_expr).
        // A rebuild at the top of a stream (the next file of a gapless advance) takes
        // the plain level, exactly as `option_expr` does: only a seek's rise ramps.
        // The rise is anchored at the TARGET in stream time, not at the instance's
        // first sample: mpv decodes from the packet before the target and trims the
        // pre-roll after the filters, so a rise counted from the first sample was
        // spent on trimmed audio and the seek landed at full level (a click on every
        // seek to a mid-packet position, measured on `seekcur +2`).
        let expr = format!(
            "if(lt(t-n*64/sample_rate,{GAIN_NEW_FILE_SECS}),{lvl},{lvl}*min(1,max(0,(t-{secs:.4})/{GAIN_SEEK_RAMP_SECS})))"
        );
        self.write_option_expr(mpv, expr);
    }

    ///
    /// The new file's graph does not exist until its audio arrives, which on a cold
    /// stream is SECONDS after the load returns: every `af-command` sent meanwhile (a
    /// whole crossfade's rise on the incoming deck) reaches no filter, and the graph is
    /// then built from this option string - the silence that deck was armed at. So the
    /// load is a pending rebuild exactly like a seek: once the file is seen playing,
    /// [`Self::tick`] re-sends whatever was commanded in between.
    fn before_load(&mut self, mpv: &impl GainMpv, start: f64) {
        self.knots.clear();
        self.last_at = None;
        self.params = None;
        self.seek_pending = Some((start, std::time::Instant::now()));
        if !same_db(self.opt_level_db, self.level_db) || self.opt_written.is_none() {
            self.write_option(mpv);
        }
    }
}

// ── the stall guard ─────────────────────────────────────────────────────────

/// Buffered audio ahead of the playhead below which a stall is close enough to fade for.
/// It has to cover the lead every filter command is anchored at ([`GAIN_LEAD_SECS`]) and
/// one actor tick, and still leave a ramp worth calling smooth.
const GUARD_LOW_SECS: f64 = 0.6;

/// Buffered audio ahead of the playhead at which a predicted stall is called off, and
/// which a stream must have shown at least once before a drop below [`GUARD_LOW_SECS`]
/// means anything. Well apart from the low mark, so a trickle cannot flutter the level.
const GUARD_OPEN_SECS: f64 = 1.0;

/// The rise back to unity, seconds.
const GUARD_RISE_SECS: f64 = 0.3;

/// The shortest fall: a stall seen too late for the whole ramp still never steps.
const GUARD_MIN_FALL_SECS: f64 = 0.03;

/// How far `cache-end` must move before a fall in flight is re-aimed at it.
const GUARD_REAIM_SECS: f64 = 0.05;

/// How long the stream must play on below the open mark, with data arriving at least as
/// fast as it is spent, before it is taken for a stream that simply runs close to live.
const GUARD_STEADY_SECS: f64 = 1.0;

/// The guard's stage in the `af` chain. A CONSTANT: it is installed when the deck starts
/// and its option string is never rewritten, so whatever rebuilds the chain (a load, a
/// seek, a format change, the gain line's own rewrites) rebuilds this stage at unity.
/// It evaluates per frame, and the gain stage before it already cuts 64-sample frames.
const GUARD_FILTER: &str = "@guard:lavfi=[volume=volume='1':eval=frame:precision=float]";

/// Fades a remote stream out BEFORE it runs dry and back in after it, on a filter of its
/// own.
///
/// mpv reports `paused-for-cache` only once the demuxer has already underrun and the
/// device has run out, so an observer of it is always late: the audio is cut mid-wave.
/// The moment of the cut is known earlier, though. It is `cache-end`, in the same stream
/// time the filters run on, so the fall is drawn to END there while there is still audio
/// left to draw it on.
///
/// It shares nothing with [`GainLine`]: a pause, a skip or a wind-down keeps its own
/// knots while the playhead is frozen in a stall, and this stage multiplies on top.
///
/// Everything here is in STREAM time, never wall time: a stall freezes the playhead, and
/// the line freezes with it.
struct StallGuard {
    /// Whether the entry streams over HTTP(S). Nothing else can stall on a network.
    remote: bool,
    /// The buffer was seen healthy, so a low reading is a drop and not a stream that
    /// has only just opened or always runs close to live.
    armed: bool,
    /// Falling, or silent, ahead of a predicted stall.
    shut: bool,
    /// (stream t, linear level) knots, strictly increasing in t; the level holds before
    /// the first and after the last. Empty: unity.
    knots: Vec<(f64, f64)>,
    /// Where the current [`GUARD_STEADY_SECS`] window began: (playhead, `cache-end`).
    mark: (f64, f64),
}

impl StallGuard {
    fn new() -> Self {
        StallGuard { remote: false, armed: false, shut: false, knots: Vec::new(), mark: (0.0, 0.0) }
    }

    /// The level at stream time `t`.
    fn level_at(&self, t: f64) -> f64 {
        let (Some(first), Some(last)) = (self.knots.first(), self.knots.last()) else { return 1.0 };
        if t <= first.0 {
            return first.1;
        }
        self.knots
            .windows(2)
            .find(|w| t < w[1].0)
            .map_or(last.1, |w| w[0].1 + (w[1].1 - w[0].1) * (t - w[0].0) / (w[1].0 - w[0].0))
    }

    /// The same line as a filter expression.
    fn expr(&self) -> String {
        let Some(last) = self.knots.last() else { return "1".to_string() };
        let mut e = format!("{:.6}", last.1);
        for w in self.knots.windows(2).rev() {
            let ((ta, a), (tb, b)) = (w[0], w[1]);
            e = format!("if(lt(t,{tb:.4}),{a:.6}+({:.6})*(t-{ta:.4})/{:.4},{e})", b - a, tb - ta);
        }
        let first = self.knots[0];
        format!("if(lt(t,{:.4}),{:.6},{e})", first.0, first.1)
    }

    /// Re-aim the line from what is not yet decoded: up to the anchor it stays exactly
    /// as it is (that audio is scaled already), then it runs to `level` at `at`.
    fn aim(&mut self, anchor: f64, at: f64, level: f64) {
        let from = self.level_at(anchor);
        self.knots.retain(|k| k.0 < anchor - 1e-3);
        self.knots.push((anchor, from));
        self.knots.push((at, level));
    }

    /// Fall to silence at `end`, or as soon after the anchor as a ramp allows.
    fn fall(&mut self, pts: f64, end: f64) {
        let anchor = pts + GAIN_LEAD_SECS;
        self.aim(anchor, end.max(anchor + GUARD_MIN_FALL_SECS), 0.0);
    }

    /// One look at the buffer. PURE bookkeeping in stream time: no clock, no mpv.
    fn step(&mut self, pts: f64, cache: &CacheState) {
        if !self.remote || !pts.is_finite() {
            return;
        }
        // A line that has wholly played and rests at unity is no line at all.
        if !self.shut && self.knots.last().is_some_and(|k| pts > k.0 + 0.1) {
            self.knots.clear();
        }
        // Segments wholly behind the playhead are spent.
        while self.knots.len() > 2 && self.knots[1].0 < pts - 0.1 {
            self.knots.remove(0);
        }
        // Everything to the end of the entry is here: a low reading is the END of the
        // track, which plays out in full (and gapless) at unity.
        let complete = cache.eof || cache.eof_cached;
        let Some(end) = cache.end else {
            if complete {
                self.open(pts);
            }
            return;
        };
        let headroom = end - pts;
        if complete || headroom >= GUARD_OPEN_SECS {
            self.armed = !complete;
            self.open(pts);
        } else if !self.shut {
            if self.armed && headroom < GUARD_LOW_SECS {
                self.shut = true;
                self.mark = (pts, end);
                self.fall(pts, end);
            }
        } else if pts - self.mark.0 >= GUARD_STEADY_SECS {
            // It played on for a whole window with the stall always just ahead. Data
            // arriving as fast as it is spent is a stream that runs close to live, not
            // one running dry: let it sound, and do not judge it by the low mark again
            // until it has shown a healthy buffer.
            if end - self.mark.1 >= pts - self.mark.0 {
                self.armed = false;
                self.open(pts);
            } else {
                self.mark = (pts, end);
            }
        } else if self.knots.last().is_some_and(|k| end > k.0 + GUARD_REAIM_SECS)
            && self.level_at(pts + GAIN_LEAD_SECS) > 0.0
        {
            // A little more arrived: the stall moved out, and the fall's end with it.
            self.fall(pts, end);
        }
    }

    /// Rise back to unity from wherever the line stands. The rise is anchored in stream
    /// time, so one drawn while the playhead is frozen is heard when the audio resumes.
    fn open(&mut self, pts: f64) {
        if !std::mem::replace(&mut self.shut, false) {
            return;
        }
        let anchor = pts + GAIN_LEAD_SECS;
        self.aim(anchor, anchor + GUARD_RISE_SECS, 1.0);
    }

    /// From the actor loop, for the entry this deck holds.
    fn tick(&mut self, mpv: &libmpv2::Mpv) {
        if !self.remote {
            return;
        }
        let Some(pts) = mpv.f64_prop("audio-pts") else { return };
        let Ok(node) = mpv.get_property::<libmpv2::mpv_node::MpvNode>("demuxer-cache-state") else { return };
        let was = (self.shut, !self.knots.is_empty());
        self.step(pts, &parse_cache_state(node));
        if was.0 != self.shut {
            tracing::debug!(pts, shut = self.shut, "stall guard");
        }
        // While a line stands it is sent on every tick: anything that rebuilt the chain
        // since put this stage back at unity, and the expression is a pure function of
        // stream time, so saying it again changes nothing.
        if was.1 || !self.knots.is_empty() {
            self.send(mpv);
        }
    }

    fn send(&self, mpv: &libmpv2::Mpv) {
        let _ = mpv.command("af-command", &["guard", "volume", &quote(&self.expr())]);
    }

    /// Back to unity at once: a load, a stop or a seek threw the guarded audio away. A
    /// graph not built yet misses the command and is built at unity anyway.
    fn reset(&mut self, mpv: &libmpv2::Mpv) {
        self.armed = false;
        self.shut = false;
        if !self.knots.is_empty() {
            self.knots.clear();
            self.send(mpv);
        }
    }

    /// A new entry on this deck (or none): start open, and watch it only if it streams.
    fn load(&mut self, mpv: &libmpv2::Mpv, remote: bool) {
        self.remote = remote;
        self.reset(mpv);
    }
}

/// mpv's `command`/`loadfile` treats spaces as argument separators, so a URL
/// with special chars must be wrapped in `%N%<bytes>` percent-length quoting or
/// double quotes. We use double-quotes (URLs never contain a literal `"`).
fn quote(url: &str) -> String {
    format!("\"{url}\"")
}

/// A hard floor (dBFS) for a parsed astats level: astats reports silence as
/// `-inf`, which would poison the downstream normalize. Any non-finite / very low
/// value is clamped to this so the wire always carries a finite number.
pub(crate) const VIZ_FLOOR_DBFS: f32 = -120.0;

/// Extract `(rms_db, peak_db)` in dBFS from an `af-metadata/viz` node (a string
/// map). astats writes `lavfi.astats.Overall.RMS_level` / `Overall.Peak_level` as
/// stringified dBFS. Returns `None` when NEITHER level is present (a transient
/// empty dispatch), so a dead node never emits a bogus sample. `-inf` (true
/// silence) parses to `f32::NEG_INFINITY`, which we clamp to [`VIZ_FLOOR_DBFS`].
pub(crate) fn parse_astats_levels(node: libmpv2::mpv_node::MpvNode) -> Option<(f32, f32)> {
    let map = node.map()?;
    // The value nodes are strings; tolerate a stray numeric node just in case.
    // Decoding to `(key, Option<f32>)` keeps the pure key-selection logic in the
    // testable [`select_astats_levels`] (an MpvNodeMapIter cannot be built offline).
    select_astats_levels(map.map(|(key, value)| {
        let parsed = match value {
            libmpv2::mpv_node::MpvNode::String(s) => s.trim().parse::<f32>().ok(),
            libmpv2::mpv_node::MpvNode::Double(d) => Some(d as f32),
            _ => None,
        };
        (key, parsed)
    }))
}

/// Pure key-selection over decoded `(key, Option<f32> dBFS)` pairs: pick the
/// OVERALL RMS/Peak levels, clamp each to [`VIZ_FLOOR_DBFS`] (mapping non-finite
/// `-inf` silence to the floor), and mirror a lone level so a subscriber always
/// gets a usable pair. Returns `None` when NEITHER overall level is present.
///
/// Keys are pinned to `...Overall.RMS_level` / `...Overall.Peak_level`. A bare
/// `ends_with("RMS_level")` would ALSO match per-channel keys
/// (`lavfi.astats.1.RMS_level`, `...2.RMS_level`), letting a channel level clobber
/// the Overall one depending on map iteration order - the bug this pins shut.
fn select_astats_levels<I>(pairs: I) -> Option<(f32, f32)>
where
    I: IntoIterator<Item = (String, Option<f32>)>,
{
    let mut rms: Option<f32> = None;
    let mut peak: Option<f32> = None;
    for (key, parsed) in pairs {
        let Some(v) = parsed else { continue };
        let v = if v.is_finite() { v } else { VIZ_FLOOR_DBFS };
        let v = v.max(VIZ_FLOOR_DBFS);
        if key.ends_with("Overall.RMS_level") {
            rms = Some(v);
        } else if key.ends_with("Overall.Peak_level") {
            peak = Some(v);
        }
    }
    match (rms, peak) {
        (None, None) => None,
        (r, p) => Some((r.or(p).unwrap(), p.or(r).unwrap())),
    }
}

/// What the tape needs out of mpv's `demuxer-cache-state` node.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct CacheState {
    /// Seekable ranges on the entry's own timeline, `(start, end)` seconds. A range start
    /// can be NEGATIVE on a live stream (measured: `-0.025057`), so nothing floors at 0.
    pub ranges: Vec<(f64, f64)>,
    /// Whether mpv still holds the beginning of the entry.
    pub bof_cached: bool,
    /// Whether mpv holds everything from the playhead's range to the END of the entry:
    /// nothing more has to arrive, so it cannot stall.
    pub eof_cached: bool,
    /// Whether the demuxer has read to the end of the entry.
    pub eof: bool,
    /// The stream time up to which the entry is buffered (`cache-end`).
    pub end: Option<f64>,
}

/// One decoded field of a `demuxer-cache-state` map, flattened so the pure selector below
/// is testable offline (an `MpvNodeMapIter` cannot be constructed without a live mpv).
/// Same split as [`parse_astats_levels`] / [`select_astats_levels`].
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum CacheField {
    /// One entry of `seekable-ranges`, its `start`/`end` as decoded (either may be
    /// missing or unparseable).
    Range(Option<f64>, Option<f64>),
    /// `bof-cached`.
    BofCached(bool),
    /// `eof-cached`.
    EofCached(bool),
    /// `eof`.
    Eof(bool),
    /// `cache-end`.
    End(Option<f64>),
}

/// Read the seekable ranges, the end flags and `cache-end` off a `demuxer-cache-state` node.
pub(crate) fn parse_cache_state(node: libmpv2::mpv_node::MpvNode) -> CacheState {
    let Some(map) = node.map() else {
        return CacheState::default();
    };
    let mut fields: Vec<CacheField> = Vec::new();
    for (key, value) in map {
        match key.as_str() {
            "seekable-ranges" => {
                if let Some(arr) = value.array() {
                    for item in arr {
                        let Some(entry) = item.map() else { continue };
                        let (mut start, mut end) = (None, None);
                        for (k, v) in entry {
                            match k.as_str() {
                                "start" => start = node_f64(&v),
                                "end" => end = node_f64(&v),
                                _ => {}
                            }
                        }
                        fields.push(CacheField::Range(start, end));
                    }
                }
            }
            "bof-cached" => fields.push(CacheField::BofCached(value.bool().unwrap_or(false))),
            "eof-cached" => fields.push(CacheField::EofCached(value.bool().unwrap_or(false))),
            "eof" => fields.push(CacheField::Eof(value.bool().unwrap_or(false))),
            "cache-end" => fields.push(CacheField::End(node_f64(&value))),
            _ => {}
        }
    }
    select_cache_state(fields)
}

/// Decode one numeric node tolerantly: mpv reports these as doubles, but an integral
/// value arriving as an int (or, defensively, a string) must not silently drop a range.
fn node_f64(node: &libmpv2::mpv_node::MpvNode) -> Option<f64> {
    match node {
        libmpv2::mpv_node::MpvNode::Double(d) => Some(*d),
        libmpv2::mpv_node::MpvNode::Int64(i) => Some(*i as f64),
        libmpv2::mpv_node::MpvNode::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

/// Pure selection over decoded cache fields: keep only ranges with BOTH bounds finite and
/// ordered, because a half-decoded range handed to the window planner would silently
/// widen or void a cut.
pub(crate) fn select_cache_state<I>(fields: I) -> CacheState
where
    I: IntoIterator<Item = CacheField>,
{
    let mut out = CacheState::default();
    for field in fields {
        match field {
            CacheField::Range(Some(s), Some(e)) if s.is_finite() && e.is_finite() && e >= s => {
                out.ranges.push((s, e))
            }
            CacheField::Range(..) => {}
            CacheField::BofCached(b) => out.bof_cached = b,
            CacheField::EofCached(b) => out.eof_cached = b,
            CacheField::Eof(b) => out.eof = b,
            CacheField::End(e) => out.end = e.filter(|e| e.is_finite()),
        }
    }
    out
}

/// Extract the live ICY station / now-playing from mpv's `metadata` node (a string
/// map). An HTTP ICY stream advertises the station under `icy-name` and the current
/// now-playing line under `icy-title`; mpv exposes both as lowercase keys in this
/// map. Returns `None` when NEITHER icy key carries a non-empty value (a plain,
/// tagless stream or a library track whose tags are not icy-*), so a non-ICY
/// dispatch is a no-op and the URL fallback stays. The pure key-selection lives in
/// [`select_icy_metadata`] (an MpvNodeMapIter cannot be built offline), mirroring
/// [`parse_astats_levels`] / [`select_astats_levels`].
///
/// Also returns the station's `icy-genre` / `icy-description` (trimmed, blank as
/// absent) beside the meta, for the station-metadata cache (task wxpnbso). They ride
/// the same dispatch: a node with neither `icy-name` nor `icy-title` still yields
/// `None`, so a genre alone never fires an event.
pub(crate) fn parse_icy_metadata(
    node: libmpv2::mpv_node::MpvNode,
) -> Option<(StreamMeta, Option<String>, Option<String>)> {
    let map = node.map()?;
    let pairs: Vec<(String, Option<String>)> = map
        .map(|(key, value)| {
            let s = match value {
                libmpv2::mpv_node::MpvNode::String(s) => Some(s),
                _ => None,
            };
            (key, s)
        })
        .collect();
    let meta = select_icy_metadata(pairs.iter().cloned())?;
    let (genre, description) = select_icy_station_info(&pairs);
    Some((meta, genre, description))
}

/// Pure pick of `icy-genre` / `icy-description` (case-insensitive keys, trimmed, a
/// blank value as absent) from decoded metadata pairs.
fn select_icy_station_info(pairs: &[(String, Option<String>)]) -> (Option<String>, Option<String>) {
    let pick = |want: &str| {
        pairs.iter().find_map(|(k, v)| {
            let v = v.as_deref()?.trim();
            (k.eq_ignore_ascii_case(want) && !v.is_empty()).then(|| v.to_string())
        })
    };
    (pick("icy-genre"), pick("icy-description"))
}

/// Pure key-selection over decoded `(key, Option<String> value)` pairs: pick the
/// ICY station (`icy-name` -> `name`) and now-playing (`icy-title` -> `title`),
/// matching keys case-insensitively and trimming surrounding whitespace. A blank
/// value is treated as absent. Returns `None` when neither key yields a value, so a
/// dead / non-ICY node never fires a bogus StreamMetadata.
fn select_icy_metadata<I>(pairs: I) -> Option<StreamMeta>
where
    I: IntoIterator<Item = (String, Option<String>)>,
{
    let mut name: Option<String> = None;
    let mut title: Option<String> = None;
    for (key, value) in pairs {
        let Some(value) = value else { continue };
        let trimmed = value.trim();
        if trimmed.is_empty() {
            continue;
        }
        if key.eq_ignore_ascii_case("icy-name") {
            name = Some(trimmed.to_string());
        } else if key.eq_ignore_ascii_case("icy-title") {
            title = Some(trimmed.to_string());
        }
    }
    match (name, title) {
        (None, None) => None,
        (name, title) => Some(StreamMeta { name, title, ..Default::default() }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::SongId;

    // ── the gain line against a model of WHEN mpv's filter graph exists ──────

    /// mpv as the gain line meets it: the `af` option string, and the RUNNING graph,
    /// which exists only once a file's audio has arrived. Until then an `af-command`
    /// reaches nothing; when the audio arrives, or the chain reinitialises (a format
    /// change), the graph is built from the option string. That is the whole race.
    #[derive(Default)]
    struct GraphModel {
        opt: std::cell::RefCell<String>,
        graph: std::cell::RefCell<Option<String>>,
        pts: std::cell::Cell<Option<f64>>,
        /// The decoder's output sample rate (`audio-params/samplerate`).
        rate: std::cell::Cell<Option<f64>>,
        /// Every `af` rewrite that reached a RUNNING graph: each is a rebuild of the
        /// chain while audio flows, which drops its buffered audio (a splice).
        live_rebuilds: std::cell::Cell<usize>,
    }

    impl GraphModel {
        fn gain_expr(chain: &str) -> String {
            let i = chain.find("volume=volume='").expect("gain filter in chain") + "volume=volume='".len();
            chain[i..].split('\'').next().unwrap().to_string()
        }
        /// `loadfile`: the old graph goes, the new one waits for the audio.
        fn load(&self) {
            *self.graph.borrow_mut() = None;
            self.pts.set(None);
        }
        /// The file's audio arrives (or the chain reinitialises): build from the option.
        fn build(&self, pos: f64) {
            *self.graph.borrow_mut() = Some(Self::gain_expr(&self.opt.borrow()));
            self.pts.set(Some(pos));
            if self.rate.get().is_none() {
                self.rate.set(Some(44100.0));
            }
        }
        /// mpv reinitialises the running chain on its own: the decoder's format changed.
        fn reinit(&self, pos: f64, rate: f64) {
            self.rate.set(Some(rate));
            self.build(pos);
        }
        /// Every constant gain the running graph can evaluate to (the expressions here
        /// are piecewise, so a settled line is all-equal constants).
        fn levels(&self) -> Vec<f64> {
            let g = self.graph.borrow().clone().expect("a running graph");
            g.split(|c: char| !(c.is_ascii_digit() || c == '.'))
                .filter(|t| t.split('.').nth(1).is_some_and(|d| d.len() == 9))
                .map(|t| t.parse().unwrap())
                .collect()
        }
    }

    impl GainMpv for GraphModel {
        fn f64_prop(&self, name: &str) -> Option<f64> {
            match name {
                "audio-pts" => self.pts.get(),
                "duration" => Some(90.0),
                "audio-params/samplerate" => self.rate.get().filter(|_| self.graph.borrow().is_some()),
                "audio-params/channel-count" => self.graph.borrow().as_ref().map(|_| 2.0),
                _ => None,
            }
        }
        fn bool_prop(&self, name: &str) -> Option<bool> {
            (name == "core-idle").then(|| self.graph.borrow().is_none())
        }
        fn str_prop(&self, name: &str) -> Option<String> {
            (name == "audio-params/format" && self.graph.borrow().is_some()).then(|| "floatp".to_string())
        }
        fn set_af(&self, chain: &str) -> bool {
            *self.opt.borrow_mut() = chain.to_string();
            if self.graph.borrow().is_some() {
                *self.graph.borrow_mut() = Some(Self::gain_expr(chain));
                self.live_rebuilds.set(self.live_rebuilds.get() + 1);
            }
            true
        }
        fn af_command(&self, expr: &str) {
            if self.graph.borrow().is_some() {
                *self.graph.borrow_mut() = Some(expr.to_string());
            }
        }
    }

    fn enabled_line() -> GainLine {
        let mut g = GainLine::new();
        g.enabled = true;
        g
    }

    fn assert_unity(m: &GraphModel, what: &str) {
        let levels = m.levels();
        assert!(!levels.is_empty() && levels.iter().all(|l| (l - 1.0).abs() < 1e-6), "{what}: graph plays {levels:?}, not unity");
    }

    // THE SKIP SILENCE (live: "no sound after a skip until pause and resume"). A crossfade
    // arms the spare deck silent, loads the target, then rises it by commands. On a COLD
    // stream every one of those commands lands before the file's audio, so on no graph;
    // the graph is then built from the option string, still at the arming silence, and
    // nothing after the rise ever commands that deck again.
    #[test]
    fn a_rise_commanded_before_a_cold_file_opens_is_what_it_plays() {
        let m = GraphModel::default();
        let mut g = enabled_line();
        g.set_vol(&m, 0.0, false); // crossfade_arm: silent while the deck is idle
        g.before_load(&m, 0.0);
        m.load();
        for v in [5.0, 20.0, 50.0, 80.0, 100.0] {
            g.set_vol(&m, v, true); // the overlap's rise, then land_overlap's re-assert
        }
        m.build(0.0); // the stream's first bytes, seconds late
        for pos in [0.05, 0.1, 0.2, 0.3, 0.5, 0.9, 1.2] {
            m.pts.set(Some(pos));
            g.tick(&m, true, false);
        }
        assert_unity(&m, "after a cold open");
    }

    /// The level the line holds at stream time `t`, dB, floored where a listener is.
    fn line_db(g: &GainLine, t: f64) -> f64 {
        let v = match g.knots.iter().position(|k| t < k.0) {
            None => g.level_db,
            Some(0) => g.knots[0].1,
            Some(i) => {
                let (a, b) = (g.knots[i - 1], g.knots[i]);
                let (da, db) = (a.1.max(GAIN_SILENCE_DB), b.1.max(GAIN_SILENCE_DB));
                da + (db - da) * (t - a.0) / (b.0 - a.0)
            }
        };
        v.max(SYNTH_FLOOR_DB)
    }

    /// The largest rise of the line over any 10 ms of `[from, to]`.
    fn steepest(g: &GainLine, from: f64, to: f64) -> f64 {
        let n = ((to - from) / 0.01) as usize;
        (0..n).map(|i| from + i as f64 * 0.01).map(|t| line_db(g, t + 0.01) - line_db(g, t)).fold(0.0, f64::max)
    }

    // THE ABRUPT ENTRY. The commanded level of a deck that opened late used to reach its
    // graph as one expression: silence, then full level at the next sample. It is owed a
    // rise, and gets one.
    #[test]
    fn a_late_stream_rises_from_silence_instead_of_stepping_in() {
        let m = GraphModel::default();
        let mut g = enabled_line();
        g.set_vol(&m, 0.0, false);
        g.before_load(&m, 0.0);
        m.load();
        for v in [20.0, 60.0, 100.0] {
            g.set_vol(&m, v, true); // nothing flows: only the target is kept
        }
        m.build(0.0);
        m.pts.set(Some(0.2));
        g.tick(&m, true, false);
        assert_eq!(line_db(&g, 0.2), SYNTH_FLOOR_DB, "still silent where it already played");
        assert_eq!(line_db(&g, 2.0), 0.0, "and it lands on the commanded level");
        assert!(steepest(&g, 0.2, 2.0) < 1.5, "no step: {:?}", g.knots);
    }

    // The audio arrives in the MIDDLE of a rise: the ticks already spent are owed too, so
    // the next one must not jump the graph from silence to wherever the rise had got.
    #[test]
    fn audio_arriving_mid_rise_enters_from_silence() {
        let m = GraphModel::default();
        let mut g = enabled_line();
        g.set_vol(&m, 0.0, false);
        g.before_load(&m, 0.0);
        m.load();
        g.set_vol(&m, 60.0, true);
        m.build(0.0);
        m.pts.set(Some(0.02));
        g.set_vol(&m, 70.0, true);
        g.set_vol(&m, 80.0, true);
        g.set_vol(&m, 100.0, true);
        let from = g.knots[0].1;
        assert_eq!(from, f64::NEG_INFINITY, "from the level the graph was built at");
        let at = g.knots[0].0;
        assert!(steepest(&g, at, at + GAIN_ENTRY_SECS - 0.02) < 1.5, "no step: {:?}", g.knots);
        assert_eq!(line_db(&g, 3.0), 0.0);
    }

    // The ordinary case is untouched: a deck whose audio is flowing before its first rise
    // (a local file, or a stream the crossfade waited for) follows the commands exactly.
    #[test]
    fn a_rise_after_the_first_audio_is_followed_without_delay() {
        let m = GraphModel::default();
        let mut g = enabled_line();
        g.set_vol(&m, 0.0, false);
        g.before_load(&m, 0.0);
        m.load();
        m.build(0.0);
        m.pts.set(Some(0.02));
        g.set_vol(&m, 30.0, true);
        let last = g.knots.last().unwrap();
        assert!((last.0 - (0.02 + GAIN_LEAD_SECS)).abs() < 1e-9, "{:?}", g.knots);
        assert_eq!(last.1, vol_to_gain_db(30.0));
    }

    // ── the network feed ─────────────────────────────────────────────────────

    fn feed() -> (FeedTracker, watch::Receiver<DeckFlow>) {
        let (tx, rx) = watch::channel(DeckFlow::default());
        (FeedTracker::new(0, tx), rx)
    }

    fn waiting(pct: Option<u8>) -> Option<Buffering> {
        Some(Buffering { pct })
    }

    #[test]
    fn a_remote_load_waits_until_its_own_first_audio() {
        let (mut f, rx) = feed();
        f.load(true, 12.0);
        assert_eq!(*rx.borrow(), DeckFlow { sounding: false, buffering: waiting(None) });
        // Events still queued from the file this load replaced change nothing.
        assert!(!f.restarted(), "not opened yet: that restart was the old file's");
        assert!(!f.cache_paused(true, Some(3)));
        f.position(99.0);
        assert_eq!(f.pos, 12.0);
        f.start_file();
        assert!(f.restarted(), "clients are told the wait is over");
        assert_eq!(*rx.borrow(), DeckFlow { sounding: true, buffering: None });
        assert!(!f.restarted(), "a seek's restart is not news");
    }

    #[test]
    fn a_local_load_is_never_reported_as_waiting() {
        let (mut f, rx) = feed();
        f.load(false, 0.0);
        assert_eq!(rx.borrow().buffering, None);
        f.start_file();
        f.restarted();
        assert_eq!(*rx.borrow(), DeckFlow { sounding: true, buffering: None });
    }

    #[test]
    fn a_cache_pause_is_published_and_its_progress_told_in_steps() {
        let (mut f, rx) = feed();
        f.load(true, 0.0);
        f.start_file();
        f.restarted();
        assert!(!f.cache_pct(Some(50)), "a percentage with no pause means nothing");
        assert!(f.cache_paused(true, Some(0)));
        assert!(!f.cache_paused(true, Some(0)), "once");
        let told: Vec<u8> = (1..=100).filter(|p| f.cache_pct(Some(*p))).collect();
        assert_eq!(told, [10, 20, 30, 40, 50, 60, 70, 80, 90, 100]);
        assert!(!f.cache_pct(Some(95)));
        assert_eq!(rx.borrow().buffering, waiting(Some(95)), "the published value is current all the same");
        assert!(f.cache_paused(false, Some(100)));
        assert_eq!(*rx.borrow(), DeckFlow { sounding: true, buffering: None });
    }

    #[test]
    fn a_stall_never_outlives_its_track() {
        for end in [FeedTracker::idle as fn(&mut FeedTracker), |f| f.load(false, 0.0), FeedTracker::handoff] {
            let (mut f, rx) = feed();
            f.load(true, 0.0);
            f.start_file();
            f.restarted();
            f.cache_paused(true, Some(7));
            end(&mut f);
            assert_eq!(rx.borrow().buffering, None);
            assert!(!f.cache_pct(Some(40)), "nor does a late percentage bring it back");
            assert_eq!(rx.borrow().buffering, None);
        }
    }

    #[test]
    fn a_percentage_out_of_range_is_dropped() {
        assert_eq!(clamp_pct(0), Some(0));
        assert_eq!(clamp_pct(100), Some(100));
        assert_eq!((clamp_pct(-1), clamp_pct(101), clamp_pct(400)), (None, None, None));
    }

    // A server that sends six seconds of audio, stalls, then sends the rest: mpv pauses
    // on its empty cache, and the deck must say so, then recover.
    #[test]
    #[ignore = "needs a real libmpv runtime (ao=null, silent); a starved stream says it is buffering"]
    fn live_starved_stream_reports_buffering_and_recovers() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                let body = sine_wav(9.0);
                let cut = body.len() * 6 / 9;
                let _ = write!(
                    stream,
                    "HTTP/1.0 200 OK\r\nContent-Type: audio/wav\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(&body[..cut]);
                let _ = stream.flush();
                std::thread::sleep(Duration::from_secs(8));
                // The rest at about twice playback speed, so the refill is seen to grow.
                for part in body[cut..].chunks(17_640) {
                    let _ = stream.write_all(part);
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        });
        let rt = tokio::runtime::Runtime::new().expect("tokio rt");
        rt.block_on(async {
            let (player, mut events) = MpvPlayer::spawn(AudioOut::Null);
            let url = format!("http://127.0.0.1:{port}/stream");
            player
                .play_url(crate::handler::reconcile::test_key(), None, Some(QueueId(1)), &url, false)
                .await
                .expect("load queued");
            assert_eq!(player.flow().buffering, waiting(None), "connecting, from the reply on");
            let mut seen = Vec::new();
            let done = tokio::time::timeout(Duration::from_secs(20), async {
                while let Some(ev) = events.recv().await {
                    match ev {
                        PlayerEvent::Buffering { queue_id, buffering } => {
                            assert_eq!(queue_id, Some(QueueId(1)));
                            seen.push(buffering);
                        }
                        PlayerEvent::Eof { errored, .. } => {
                            assert!(!errored);
                            break;
                        }
                        _ => {}
                    }
                }
            })
            .await;
            assert!(done.is_ok(), "it played out: {seen:?}");
            assert_eq!(seen.first(), Some(&None), "first audio ends the connecting wait");
            assert!(seen.iter().flatten().any(|b| b.pct.is_some()), "the stall was measured: {seen:?}");
            assert_eq!(seen.last(), Some(&None), "and it ended: {seen:?}");
            assert_eq!(player.flow(), DeckFlow::default(), "nothing lingers past the end");
        });
    }

    // The same silence by another door: mpv rebuilds a RUNNING graph from the option
    // string (a format change reinitialises the chain). The line sees the format move
    // in `audio-params` and brings the rebuilt graph back to the commanded level.
    #[test]
    fn a_rebuilt_graph_comes_back_at_the_commanded_level() {
        let m = GraphModel::default();
        let mut g = enabled_line();
        g.set_vol(&m, 0.0, false);
        g.before_load(&m, 0.0);
        m.load();
        m.build(0.0);
        g.tick(&m, true, false);
        for (pos, v) in [(0.1, 30.0), (0.2, 70.0), (0.3, 100.0)] {
            m.pts.set(Some(pos));
            g.set_vol(&m, v, true);
        }
        assert!(m.levels().contains(&1.0), "the rise reached the running graph");
        // Long after the ramp: the line collapses to rest; the option-write rate limit
        // is a wall interval, so age it rather than sleep.
        m.pts.set(Some(2.0));
        g.opt_written = Some(std::time::Instant::now() - Duration::from_secs(1));
        g.tick(&m, true, false);
        m.reinit(2.1, 48000.0); // a format change: rebuilt from the option string
        for pos in [2.15, 2.6] {
            m.pts.set(Some(pos));
            g.tick(&m, true, false);
        }
        assert_unity(&m, "after a mid-file rebuild");
    }

    // THE CRACKLE (live, 2026-12-23: "after the volume stops changing the music
    // crackles a bit", and the same on a track change). Rewriting `af` under a running
    // graph rebuilds the chain, and on a real sound server mpv drops the audio buffered
    // in it: a splice. A glide that settles, and a long rest after it, must never
    // rewrite the running chain.
    #[test]
    fn a_settled_glide_never_rebuilds_the_running_graph() {
        let m = GraphModel::default();
        let mut g = enabled_line();
        g.before_load(&m, 0.0);
        m.load();
        m.build(0.0);
        let mut pos = 0.0;
        for v in [100.0, 90.0, 80.0, 70.0, 60.0] {
            pos += 0.025;
            m.pts.set(Some(pos));
            g.set_vol(&m, v, true);
        }
        g.opt_written = Some(std::time::Instant::now() - Duration::from_secs(10));
        for _ in 0..100 {
            pos += 0.1;
            m.pts.set(Some(pos));
            g.tick(&m, true, false);
        }
        assert!(g.knots.is_empty(), "the line came to rest");
        assert_eq!(m.live_rebuilds.get(), 0, "a settled level rebuilt the running chain");
        let want = gain_lin(vol_to_gain_db(60.0));
        let levels = m.levels();
        assert!(levels.iter().all(|l| (l - want).abs() < 1e-6), "the running graph plays {levels:?}, not {want}");
    }

    // ...and the same holds approaching the end of a file NOTHING is appended behind
    // (every queue track: the next one is a fresh load, which writes the option
    // itself). Only a gapless entry needs the option in step before the end.
    #[test]
    fn the_end_of_file_sync_rewrites_only_ahead_of_a_gapless_entry() {
        for gapless in [false, true] {
            let m = GraphModel::default();
            let mut g = enabled_line();
            g.before_load(&m, 0.0);
            m.load();
            m.build(80.0);
            g.tick(&m, true, gapless);
            m.pts.set(Some(80.1));
            g.set_vol(&m, 50.0, true);
            g.opt_written = Some(std::time::Instant::now() - Duration::from_secs(10));
            for pos in [85.0, 88.0, 89.0] {
                m.pts.set(Some(pos));
                g.tick(&m, true, gapless);
            }
            assert_eq!(m.live_rebuilds.get(), usize::from(gapless), "gapless={gapless}");
        }
    }

    // A format change while a level is held: the rebuilt graph starts at the level the
    // option recorded, so the line RAMPS to the live one (a step is a click) and the
    // ramp starts exactly where the rebuilt graph is.
    #[test]
    fn a_format_rebuild_ramps_from_the_recorded_level() {
        let m = GraphModel::default();
        let mut g = enabled_line();
        g.before_load(&m, 0.0); // option at unity
        m.load();
        m.build(0.0);
        g.tick(&m, true, false);
        m.pts.set(Some(1.0));
        g.set_vol(&m, 50.0, true);
        m.pts.set(Some(3.0));
        g.tick(&m, true, false); // at rest
        m.reinit(3.05, 48000.0);
        g.tick(&m, true, false);
        let first = g.knots.first().copied().expect("a ramp, not a step");
        assert!(same_db(first.1, 0.0), "the ramp starts at the recorded unity, got {first:?}");
        assert!(same_db(g.knots.last().unwrap().1, vol_to_gain_db(50.0)));
        assert_eq!(m.live_rebuilds.get(), 0);
    }

    // A deck that is never played cold keeps exactly today's behaviour: a warm load
    // whose commands land is untouched by the re-send (no extra graph churn).
    #[test]
    fn a_warm_load_needs_no_resend() {
        let m = GraphModel::default();
        let mut g = enabled_line();
        g.before_load(&m, 0.0);
        m.load();
        m.build(0.0);
        g.set_vol(&m, 100.0, false);
        for pos in [0.1, 0.2, 0.3] {
            m.pts.set(Some(pos));
            g.tick(&m, true, false);
        }
        assert_unity(&m, "warm load");
        assert!(g.seek_pending.is_none(), "the load's pending rebuild resolved once audio flowed");
    }

    // Locks the FOUNDATION contract: the NullPlayer actor is drivable purely
    // through the `&self` PlayerHandle, state is observable via the watch, and
    // play/pause/resume/stop transition as expected. This proves the actor
    // boundary is usable headless before the mpv backend exists.
    // The idle guard: with nothing loaded the reported state is always Stopped,
    // no matter what the raw backend claims; with a current song the raw state
    // passes through unchanged.
    #[test]
    fn select_astats_pins_to_overall_not_per_channel() {
        // A real astats metadata map carries BOTH per-channel keys
        // (lavfi.astats.1.RMS_level, ...2....) and the Overall aggregate. The
        // selector must read ONLY the Overall level; a per-channel value listed
        // AFTER Overall must not clobber it (the ends_with bug this pins shut).
        let pairs = vec![
            ("lavfi.astats.1.RMS_level".to_string(), Some(-3.0f32)),
            ("lavfi.astats.Overall.RMS_level".to_string(), Some(-20.0f32)),
            ("lavfi.astats.2.RMS_level".to_string(), Some(-99.0f32)),
            ("lavfi.astats.1.Peak_level".to_string(), Some(-1.0f32)),
            ("lavfi.astats.Overall.Peak_level".to_string(), Some(-12.0f32)),
            ("lavfi.astats.2.Peak_level".to_string(), Some(-2.0f32)),
        ];
        let (rms, peak) = select_astats_levels(pairs).expect("overall levels present");
        assert_eq!(rms, -20.0, "RMS must be the Overall value, not a per-channel one");
        assert_eq!(peak, -12.0, "Peak must be the Overall value, not a per-channel one");
    }

    #[tokio::test]
    async fn the_headless_actor_never_fabricates_a_successful_dump() {
        // A headless actor has no demuxer cache, so `Ok` would be a lie - and a
        // particularly dangerous one, because the certless nix sandbox runs
        // `-p hypodj-core` where `handler_with_null_player()` returns `None` and every
        // handler test skips. A fabricated `Ok(DumpOutcome { bytes: 0, .. })` would let a
        // caller mint a filename for a file that does not exist, which is the exact class
        // this feature exists to prevent. Asserted DIRECTLY at the actor rather than
        // through a handler test, because a handler test would still pass on a fabricated
        // Ok (the ffprobe layer would catch it later and record an honest outcome).
        let (player, _events) = NullPlayer::spawn();
        let path = std::env::temp_dir()
            .join(format!("hypodj-nulldump-{}.mkv", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let res = player.dump_cache(300.0, 0.0, 1200.0, 12.0, &path).await;
        assert!(
            matches!(res, Err(DumpFailure::NoEntry)),
            "the headless actor must answer an honest error, got {res:?}"
        );
        assert!(!path.exists(), "and it must write no file at all");
    }

    #[test]
    fn select_cache_state_keeps_only_whole_ordered_ranges() {
        // A half-decoded range handed to the window planner would silently widen or void a
        // cut, so a range missing a bound, carrying a non-finite one, or inverted is
        // DROPPED rather than repaired. A negative start is real and must survive
        // (measured on a live stream: `-0.025057`).
        let state = select_cache_state(vec![
            CacheField::Range(Some(-0.025_057), Some(97.31)),
            CacheField::Range(Some(100.0), None),
            CacheField::Range(None, Some(200.0)),
            CacheField::Range(Some(f64::NAN), Some(300.0)),
            CacheField::Range(Some(400.0), Some(390.0)),
            CacheField::BofCached(true),
        ]);
        assert_eq!(state.ranges, vec![(-0.025_057, 97.31)]);
        assert!(state.bof_cached);
        assert!(!state.eof_cached && !state.eof && state.end.is_none(), "absent keys claim nothing");
    }

    #[test]
    fn select_cache_state_reads_the_end_of_the_buffer() {
        let state = select_cache_state(vec![
            CacheField::End(Some(12.5)),
            CacheField::EofCached(true),
            CacheField::Eof(true),
        ]);
        assert_eq!(state.end, Some(12.5));
        assert!(state.eof_cached && state.eof);
        assert_eq!(select_cache_state([CacheField::End(Some(f64::NAN))]).end, None);
    }

    // ── the stall guard, in stream time (no clock anywhere) ──────────────────

    fn buffered(end: f64) -> CacheState {
        CacheState { end: Some(end), ..CacheState::default() }
    }

    fn held_to_the_end(end: f64) -> CacheState {
        CacheState { eof_cached: true, ..buffered(end) }
    }

    /// A guard on a remote stream whose buffer has been seen healthy.
    fn armed_guard() -> StallGuard {
        let mut g = StallGuard::new();
        g.remote = true;
        g.step(1.0, &buffered(10.0));
        assert!(g.armed && g.knots.is_empty());
        g
    }

    /// Play from `from` to `to` against a buffer that ends at `end`, ticking as the
    /// actor does; every tick checks the line never rewrites audio already decoded.
    fn play(g: &mut StallGuard, from: f64, to: f64, cache: &CacheState) {
        let mut pts = from;
        while pts < to {
            let decoded: Vec<(f64, f64)> =
                (0..10).map(|k| pts + GAIN_LEAD_SECS * f64::from(k) / 10.0).map(|t| (t, g.level_at(t))).collect();
            g.step(pts, cache);
            for (t, was) in decoded {
                assert!((g.level_at(t) - was).abs() < 1e-9, "pts {pts}: the level at {t} moved under decoded audio");
            }
            assert!(g.knots.windows(2).all(|w| w[1].0 > w[0].0), "knots strictly increase: {:?}", g.knots);
            assert!(g.knots.len() < 8, "the line stays short: {:?}", g.knots);
            pts += 0.05;
        }
    }

    #[test]
    fn a_draining_buffer_fades_to_silence_exactly_where_it_ends() {
        let mut g = armed_guard();
        play(&mut g, 1.0, 9.35, &buffered(10.0));
        assert!(!g.shut && g.level_at(9.9) == 1.0, "0.65 s ahead is not a stall yet");
        play(&mut g, 9.42, 9.45, &buffered(10.0));
        assert!(g.shut);
        assert_eq!(g.level_at(10.0), 0.0, "silent at the end of the buffer");
        assert!(g.level_at(9.95) > 0.0, "and not before it");
        // Smooth: monotone, and no 1.3 ms frame moves it by more than one percent.
        let line: Vec<f64> = (0..460).map(|k| g.level_at(9.42 + f64::from(k) * 0.00133)).collect();
        assert!(line.windows(2).all(|w| w[1] <= w[0] && w[0] - w[1] < 0.01));
        // Late to the very edge, it is still a ramp.
        let mut late = armed_guard();
        late.step(9.95, &buffered(10.0));
        assert!(late.shut && late.level_at(9.95 + GAIN_LEAD_SECS) == 1.0);
        assert_eq!(late.level_at(9.95 + GAIN_LEAD_SECS + GUARD_MIN_FALL_SECS), 0.0);
    }

    #[test]
    fn data_arriving_before_the_underrun_retracts_the_fall() {
        let mut g = armed_guard();
        play(&mut g, 9.42, 9.6, &buffered(10.0));
        // A trickle re-aims the fall but does not open it: the hysteresis band.
        play(&mut g, 9.6, 9.65, &buffered(10.3));
        assert!(g.shut && g.level_at(10.0) > 0.0, "the fall follows the buffer's end");
        assert_eq!(g.level_at(10.3), 0.0);
        // The buffer is healthy again: back up from wherever the line stood.
        play(&mut g, 9.65, 9.7, &buffered(14.0));
        assert!(!g.shut);
        let dip = (0..200).map(|k| g.level_at(9.6 + f64::from(k) * 0.01)).fold(1.0, f64::min);
        assert!(dip > 0.0, "it never reached silence: {dip}");
        assert_eq!(g.level_at(9.65 + GAIN_LEAD_SECS + GUARD_RISE_SECS + 0.01), 1.0);
        play(&mut g, 9.7, 10.6, &buffered(14.0));
        assert!(g.knots.is_empty(), "a line that has played out is dropped");
    }

    #[test]
    fn a_stall_stays_silent_until_the_refill_then_rises_when_audio_resumes() {
        let mut g = armed_guard();
        play(&mut g, 9.42, 10.0, &buffered(10.0));
        // Frozen at the end of the buffer for as long as it takes; a little data is not
        // a recovery.
        for _ in 0..500 {
            g.step(10.0, &buffered(10.4));
        }
        assert!(g.shut && g.level_at(10.0) == 0.0);
        g.step(10.0, &buffered(12.5));
        assert!(!g.shut);
        assert_eq!(g.level_at(10.0 + GAIN_LEAD_SECS), 0.0, "what is decoded already stays silent");
        let mid = g.level_at(10.0 + GAIN_LEAD_SECS + GUARD_RISE_SECS / 2.0);
        assert!((mid - 0.5).abs() < 1e-6, "a rise, not a step: {mid}");
        assert_eq!(g.level_at(10.0 + GAIN_LEAD_SECS + GUARD_RISE_SECS), 1.0);
        // The playhead does not move while mpv refills, so neither does the rise.
        g.step(10.0, &buffered(13.0));
        assert_eq!(g.level_at(10.0 + GAIN_LEAD_SECS + GUARD_RISE_SECS), 1.0);
        // And it is armed for the next one.
        play(&mut g, 10.0, 12.5, &buffered(13.0));
        assert!(g.shut);
    }

    #[test]
    fn a_track_held_to_its_end_and_a_local_file_never_dip() {
        // Every reading of a normal track end: the buffer runs to nothing because the
        // TRACK does. The gapless handoff follows at unity.
        for cache in [held_to_the_end(10.0), CacheState { eof: true, ..buffered(10.0) }] {
            let mut g = armed_guard();
            play(&mut g, 1.0, 10.0, &cache);
            assert!(!g.shut && g.knots.is_empty(), "{cache:?}");
        }
        // The last bytes land after a fall began: retracted, not held to the end.
        let mut g = armed_guard();
        g.step(9.45, &buffered(10.0));
        assert!(g.shut);
        g.step(9.5, &held_to_the_end(10.0));
        assert!(!g.shut && g.level_at(10.0) == 1.0);
        // A file on disk is not watched at all, whatever its demuxer reports.
        let mut g = StallGuard::new();
        play(&mut g, 1.0, 10.0, &buffered(10.0));
        assert!(!g.armed && g.knots.is_empty());
    }

    #[test]
    fn a_stream_that_runs_close_to_live_is_not_a_stall() {
        // Never healthy, never armed: 0.4 s ahead for good is how this station sends.
        let mut g = StallGuard::new();
        g.remote = true;
        for k in 0..200 {
            let pts = f64::from(k) * 0.05;
            g.step(pts, &buffered(pts + 0.4));
        }
        assert!(!g.shut && g.knots.is_empty());
        // One that fell to that from a healthy buffer dips once, then sounds again.
        let mut g = armed_guard();
        for k in 0..60 {
            let pts = 9.6 + f64::from(k) * 0.05;
            g.step(pts, &buffered(pts + 0.4));
        }
        assert!(!g.shut && g.level_at(12.6) == 1.0, "it must not stay muted: {:?}", g.knots);
    }

    #[test]
    fn a_new_load_or_a_stop_never_inherits_a_muted_guard() {
        let mpv = libmpv2::Mpv::with_initializer(|init| {
            init.set_property("vid", "no")?;
            init.set_property("ao", "null")
        });
        let Ok(mpv) = mpv else { return };
        for remote in [true, false] {
            let mut g = armed_guard();
            play(&mut g, 9.42, 10.0, &buffered(10.0));
            assert_eq!(g.level_at(10.0), 0.0);
            g.load(&mpv, remote);
            assert_eq!(g.level_at(0.0), 1.0);
            assert!(!g.shut && !g.armed && g.knots.is_empty() && g.remote == remote);
            assert_eq!(g.expr(), "1");
        }
    }

    #[test]
    fn only_http_streams_are_remote() {
        assert!(is_remote_stream("http://127.0.0.1/stream", false));
        assert!(is_remote_stream("HTTPS://music.example/rest/stream.view?id=1", false));
        assert!(!is_remote_stream("/var/lib/hypodj/store/a.flac", true));
        assert!(!is_remote_stream("/home/x/http://odd.flac", false));
        assert!(!is_remote_stream("http", false));
    }

    // The guard's stage is a constant of every chain, whatever level the gain line
    // writes, so no gain rewrite ever carries or disturbs a guard line.
    #[test]
    fn every_chain_carries_the_guard_stage_unchanged() {
        for expr in ["1.000000000", "if(lt(t,1.0),0.5,1)"] {
            for c in GainLine::chains(expr) {
                assert!(c.contains(GUARD_FILTER), "{c}");
                assert!(c.find("@gain:").unwrap() < c.find("@guard:").unwrap(), "{c}");
            }
        }
    }

    #[test]
    fn select_cache_state_defaults_to_nothing_dumpable() {
        // An empty or unreadable node must mean "no cache", which the window planner
        // turns into a refusal - never an unbounded or fabricated window.
        let state = select_cache_state(Vec::new());
        assert!(state.ranges.is_empty());
        assert!(!state.bof_cached);
        assert_eq!(
            crate::tape::plan_window(10.0, 300.0, 0.0, &state.ranges, 1200.0, 12.0),
            Err(crate::tape::WindowError::TooThin { available: 0.0 })
        );
    }

    #[test]
    fn the_unbounded_cache_dump_is_structurally_unreachable() {
        // THE one failure with no runtime recovery: the continuous-append form of the mpv
        // command returns only when playback stops, and libmpv2 4.1.0 wraps neither
        // mpv_command_async nor mpv_abort_async_command - so it would permanently wedge
        // the thread that drives EOF and queue advance. Made unrepresentable by the
        // variant's two plain f64, and pinned HERE because a guard that depends on the
        // next author remembering is not a guard.
        // Split at the tests MODULE rather than the first `#[cfg(test)]` attribute: this
        // file carries cfg(test) items (the TestEof command, the WarmProbe) well above the
        // module, and splitting on the attribute would silently truncate the production
        // half to almost nothing - a guard that passes by looking at no code at all.
        let whole = include_str!("player.rs");
        let src = whole
            .split("#[cfg(test)]\nmod tests {")
            .next()
            .expect("a production half");
        assert!(src.contains("fn handle_cmd"), "the guard must actually see the actor body");
        let issued: Vec<&str> = src.match_indices("\"dump-cache\"").map(|(_, s)| s).collect();
        assert_eq!(issued.len(), 1, "exactly one site may issue the cache dump");
        let call = src
            .split("\"dump-cache\"")
            .nth(1)
            .expect("the argument list")
            .split(')')
            .next()
            .expect("the end of the call");
        assert!(
            !call.contains("\"no\""),
            "a literal `no` end bound is the continuous-append form; it wedges the actor forever"
        );
        assert!(
            call.contains("&start_s") && call.contains("&end_s"),
            "both bounds must be the finite formatted numbers, never a sentinel"
        );
    }

    #[test]
    fn select_astats_floors_non_finite_and_mirrors_lone_level() {
        // -inf silence clamps to the floor; a lone Overall level mirrors into both.
        let (rms, peak) = select_astats_levels(vec![
            ("lavfi.astats.Overall.RMS_level".to_string(), Some(f32::NEG_INFINITY)),
        ])
        .unwrap();
        assert_eq!(rms, VIZ_FLOOR_DBFS);
        assert_eq!(peak, VIZ_FLOOR_DBFS);
        // No overall level at all -> None (only per-channel keys present).
        assert!(select_astats_levels(vec![
            ("lavfi.astats.1.RMS_level".to_string(), Some(-3.0f32)),
        ])
        .is_none());
    }

    // The ICY selector reads `icy-name` -> station and `icy-title` -> now-playing
    // out of a metadata map, case-insensitively, trims blanks, and returns None when
    // neither icy key is present (a plain / non-ICY node) so a dispatch is a no-op.
    #[test]
    fn icy_station_info_picks_genre_and_description() {
        let pairs = vec![
            ("icy-name".to_string(), Some("KFJC".to_string())),
            ("ICY-Genre".to_string(), Some(" Eclectic ".to_string())),
            ("icy-description".to_string(), Some("   ".to_string())),
        ];
        assert_eq!(select_icy_station_info(&pairs), (Some("Eclectic".to_string()), None));
        assert_eq!(select_icy_station_info(&[]), (None, None));
    }

    #[test]
    fn parse_icy_metadata_picks_station_and_title() {
        // A realistic mpv `metadata` map for an ICY stream also carries non-icy keys
        // (codec, etc.); the selector must ignore those and read only the icy-* pair.
        let pairs = vec![
            ("icy-br".to_string(), Some("128".to_string())),
            ("icy-name".to_string(), Some("NTS 1".to_string())),
            ("icy-title".to_string(), Some("Floating Points - Last Bloom".to_string())),
        ];
        let meta = select_icy_metadata(pairs).expect("icy keys present");
        assert_eq!(meta.name.as_deref(), Some("NTS 1"));
        assert_eq!(meta.title.as_deref(), Some("Floating Points - Last Bloom"));

        // Case-insensitive key match + whitespace trim (some servers pad values).
        let mixed = vec![
            ("ICY-Name".to_string(), Some("  Radio X  ".to_string())),
            ("Icy-Title".to_string(), Some("Artist - Track".to_string())),
        ];
        let meta = select_icy_metadata(mixed).expect("case-insensitive icy keys");
        assert_eq!(meta.name.as_deref(), Some("Radio X"));
        assert_eq!(meta.title.as_deref(), Some("Artist - Track"));

        // Only one of the two present -> the other stays None.
        let title_only = select_icy_metadata(vec![
            ("icy-title".to_string(), Some("Just A Track".to_string())),
        ])
        .expect("lone icy-title still yields metadata");
        assert_eq!(title_only.name, None);
        assert_eq!(title_only.title.as_deref(), Some("Just A Track"));

        // Neither icy key (or only blanks) -> None, so a non-ICY node is a no-op.
        assert!(select_icy_metadata(vec![
            ("title".to_string(), Some("an id3 title, not icy".to_string())),
            ("artist".to_string(), Some("an id3 artist".to_string())),
        ])
        .is_none());
        assert!(select_icy_metadata(vec![
            ("icy-name".to_string(), Some("   ".to_string())),
        ])
        .is_none());
    }

    #[test]
    fn effective_state_forces_stop_without_current() {
        assert_eq!(effective_play_state(PlayState::Playing, false), PlayState::Stopped);
        assert_eq!(effective_play_state(PlayState::Paused, false), PlayState::Stopped);
        assert_eq!(effective_play_state(PlayState::Stopped, false), PlayState::Stopped);
        assert_eq!(effective_play_state(PlayState::Playing, true), PlayState::Playing);
        assert_eq!(effective_play_state(PlayState::Paused, true), PlayState::Paused);
        assert_eq!(effective_play_state(PlayState::Stopped, true), PlayState::Stopped);
    }

    #[tokio::test]
    async fn null_player_transitions_via_handle() {
        let (player, _events) = NullPlayer::spawn();
        assert_eq!(player.state(), PlayState::Stopped);

        player
            .play_url(crate::handler::reconcile::test_key(), Some(SongId("42".into())), Some(QueueId(0)), "http://example/stream", false)
            .await
            .unwrap();
        assert_eq!(player.state(), PlayState::Playing);

        player.pause().await.unwrap();
        assert_eq!(player.state(), PlayState::Paused);

        player.resume().await.unwrap();
        assert_eq!(player.state(), PlayState::Playing);

        player.set_volume(80).await.unwrap();
        player.set_volume_f64(63.5).await.unwrap();
        player.seek(12.5).await.unwrap();

        player.stop().await.unwrap();
        assert_eq!(player.state(), PlayState::Stopped);
    }

    // A transport command over a deck that HOLDS NOTHING must publish no play state at
    // all. mpv's `pause` property belongs to the CORE, not to a track: setting it
    // true/false over an idle core SUCCEEDS, and publishing a state off that success is
    // how a resume with nothing loaded came to claim Playing over silence - a `status`
    // and an MPRIS widget both reporting playback that does not exist. The handler
    // additionally READS this raw state to recognise its nothing-loaded terminal (a raw
    // Stopped under a reported Paused), so the lie destroyed that signal too.
    #[tokio::test]
    async fn transport_over_an_empty_deck_never_publishes_a_play_state() {
        let (player, _events) = NullPlayer::spawn();
        assert_eq!(player.state(), PlayState::Stopped);

        // Nothing has ever been loaded: neither transport may invent a state.
        player.resume().await.unwrap();
        assert_eq!(player.state(), PlayState::Stopped, "an empty deck un-paused is still silent");
        player.pause().await.unwrap();
        assert_eq!(player.state(), PlayState::Stopped, "and pausing it freezes nothing");

        // With an entry latched, both transports publish exactly as before.
        player
            .play_url(crate::handler::reconcile::test_key(), Some(SongId("7".into())), Some(QueueId(3)), "http://example/s", false)
            .await
            .unwrap();
        player.pause().await.unwrap();
        assert_eq!(player.state(), PlayState::Paused, "a real pause still lands");
        player.resume().await.unwrap();
        assert_eq!(player.state(), PlayState::Playing, "and a real resume still plays");

        // Once the deck drops its entry, the pair goes quiet again.
        player.stop().await.unwrap();
        player.resume().await.unwrap();
        assert_eq!(player.state(), PlayState::Stopped, "a stopped deck stays honestly stopped");
    }

    // The `local` fact rides the LOAD into the actor and rides back out on the
    // entry's own Eof - the whole race-freeness of suspect attribution. Over the
    // headless actor this pins the wiring: a local load reports was_local, a remote
    // one does not, and a synthesized natural end is never `errored`.
    #[tokio::test]
    async fn eof_reports_the_local_fact_latched_at_load_time() {
        let (player, mut events) = NullPlayer::spawn();
        player
            .play_url(crate::handler::reconcile::test_key(), Some(SongId("cached".into())), Some(QueueId(1)), "/store/cached.flac", true)
            .await
            .unwrap();
        player.test_emit_eof().await.unwrap();
        let mut seen = None;
        while let Some(ev) = events.recv().await {
            if let PlayerEvent::Eof { song, errored, was_local, .. } = ev {
                seen = Some((song, errored, was_local));
                break;
            }
        }
        assert_eq!(
            seen,
            Some((Some(SongId("cached".into())), false, true)),
            "a local load ends as a NATURAL eof carrying was_local"
        );

        // And a remote load does not claim locality, so a failed stream can never
        // de-offer a stored file.
        player
            .play_url(crate::handler::reconcile::test_key(), Some(SongId("streamed".into())), Some(QueueId(2)), "http://x/stream", false)
            .await
            .unwrap();
        player.test_emit_eof().await.unwrap();
        let mut seen = None;
        while let Some(ev) = events.recv().await {
            if let PlayerEvent::Eof { was_local, .. } = ev {
                seen = Some(was_local);
                break;
            }
        }
        assert_eq!(seen, Some(false), "a remote load never reports was_local");
    }

    // The EndFile arm advances (take current + emit Eof) on exactly Eof AND
    // Error, and does NOTHING on Stop/Quit/Redirect - encoded here as: does this
    // reason classify into the advancing set? This locks the F1 fix (a
    // post-loadfile failure advances/scrobbles like EOF) without regressing the
    // phantom-skip cascade cure (our own loadfile-replace fires Stop, ignored).
    #[test]
    fn end_reason_advances_on_eof_and_error_only() {
        let advances = |raw: u32| matches!(end_reason(raw), EndReason::Eof | EndReason::Error);
        assert!(advances(MPV_END_FILE_REASON_EOF));
        assert!(advances(MPV_END_FILE_REASON_ERROR));
        assert!(!advances(MPV_END_FILE_REASON_STOP));
        assert!(!advances(MPV_END_FILE_REASON_QUIT));
        assert!(!advances(MPV_END_FILE_REASON_REDIRECT));
        assert!(!advances(999));
    }

    // The cubic softvol dB<->volume helpers round-trip and honor the boundaries
    // the fade math depends on: vol0 -> floor -> vol0, vol100 -> 0 dB -> vol100,
    // and the sanity points (vol50 ~ -18.06 dB, vol25 ~ -36.12 dB). A finite
    // floor (never -inf) is the invariant that keeps the schedule math finite.
    #[test]
    fn db_volume_round_trip_and_boundaries() {
        // Boundaries.
        assert_eq!(db_to_mpv_volume(0.0), 100.0);
        assert_eq!(db_to_mpv_volume(SYNTH_FLOOR_DB), 0.0);
        assert_eq!(db_to_mpv_volume(f64::NEG_INFINITY), 0.0);
        assert_eq!(mpv_volume_to_db(0.0), SYNTH_FLOOR_DB);
        assert_eq!(mpv_volume_to_db(100.0), 0.0);
        // Positive dB never boosts past 100.
        assert_eq!(db_to_mpv_volume(12.0), 100.0);

        // Sanity points from the design.
        assert!((mpv_volume_to_db(50.0) - (-18.061)).abs() < 0.01);
        assert!((mpv_volume_to_db(25.0) - (-36.123)).abs() < 0.01);

        // Round-trip holds for every volume ABOVE the -60 dB synth floor. The
        // cubic maps vol 10 -> exactly -60 dB (100*10^(-1)), so volumes 0..=10 sit
        // at or below the floor and collapse to 0 (the intended practical-silence
        // floor); 11..=100 round-trip losslessly.
        for v in 11..=100u8 {
            let back = db_to_mpv_volume(mpv_volume_to_db(v as f64));
            assert!((back - v as f64).abs() < 1e-6, "vol {v} round-trip -> {back}");
        }
        // At/below the floor (vol <= 10, i.e. <= -60 dB) collapses to silence.
        for v in 0..=10u8 {
            assert_eq!(db_to_mpv_volume(mpv_volume_to_db(v as f64)), 0.0, "vol {v}");
        }
    }

    // LIVE empirical confirmation (task 06nr729): on THIS libmpv2 build, the
    // `volume` property accepts and returns a fractional f64 set/get round-trip.
    // Ignored by default because it constructs a real Mpv (needs libmpv at
    // runtime, absent in the network/link-isolated build sandbox). Run manually
    // with `cargo test -p hypodj-core -- --ignored live_mpv_fractional_volume`
    // to lock the cubic-curve assumption before trusting the helpers in the wild.
    #[test]
    #[ignore = "needs a real libmpv runtime; run manually to confirm softvol"]
    fn live_mpv_fractional_volume_round_trip() {
        use libmpv2::Mpv;
        let mpv = Mpv::with_initializer(|init| {
            init.set_property("vid", "no")?;
            init.set_property("ao", "null")?;
            init.set_property("terminal", "no")?;
            Ok(())
        })
        .expect("construct mpv");
        for target in [50.0f64, 25.0] {
            mpv.set_property("volume", target).expect("set volume");
            let got: f64 = mpv.get_property("volume").expect("get volume");
            assert!((got - target).abs() < 1e-6, "vol {target} read back as {got}");
        }
    }

    /// Real libmpv as the gain line drives it, with an `arealtime` throttle in front of
    /// the chain so mpv's encode mode runs at wall speed (the line spaces knots by wall
    /// time, as it does live), and a log of every `af` rewrite's playhead.
    struct ThrottledMpv<'a> {
        mpv: &'a libmpv2::Mpv,
        rewrites: std::cell::RefCell<Vec<f64>>,
    }

    impl GainMpv for ThrottledMpv<'_> {
        fn f64_prop(&self, name: &str) -> Option<f64> {
            self.mpv.f64_prop(name)
        }
        fn bool_prop(&self, name: &str) -> Option<bool> {
            self.mpv.bool_prop(name)
        }
        fn str_prop(&self, name: &str) -> Option<String> {
            self.mpv.str_prop(name)
        }
        fn set_af(&self, chain: &str) -> bool {
            let pts = self.mpv.f64_prop("audio-pts").unwrap_or(f64::NAN);
            let ok = self.mpv.set_af(&format!("@rt:lavfi=[arealtime],{chain}"));
            if ok {
                self.rewrites.borrow_mut().push(pts);
            }
            ok
        }
        fn af_command(&self, expr: &str) {
            self.mpv.af_command(expr)
        }
    }

    /// Mono f32 samples of a WAV written by mpv's encode mode (pcm_f32le).
    fn read_f32_wav(path: &std::path::Path) -> (u32, u16, Vec<f32>) {
        let b = std::fs::read(path).expect("read rendered wav");
        let mut i = 12;
        let (mut rate, mut ch) = (0u32, 0u16);
        while i + 8 <= b.len() {
            let id = &b[i..i + 4];
            let len = u32::from_le_bytes(b[i + 4..i + 8].try_into().unwrap()) as usize;
            let body = i + 8;
            if id == b"fmt " {
                ch = u16::from_le_bytes(b[body + 2..body + 4].try_into().unwrap());
                rate = u32::from_le_bytes(b[body + 4..body + 8].try_into().unwrap());
            }
            if id == b"data" {
                let end = if len == 0 || len == u32::MAX as usize || body + len > b.len() { b.len() } else { body + len };
                let s = b[body..end].chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect();
                return (rate, ch, s);
            }
            i = body + len + (len & 1);
        }
        panic!("no data chunk in {}", path.display());
    }

    /// Render a steady 441 Hz sine through real libmpv, glide the gain line 100 -> 40
    /// exactly as the 0/9 knob does (`glide_fade_secs` 0.4 at the 25 ms tick), then run
    /// the actor's tick until well after the line settles. Returns the worst
    /// sine-predictor residual (a click / splice detector: a smooth gain on a pure sine
    /// predicts `x[n+1] = 2cos(w)x[n] - x[n-1]` to within a hair) over the whole settled
    /// region and around each rewrite, plus the rewrites issued after the glide.
    fn render_glide(tag: &str) -> (f64, Vec<(f64, f64)>) {
        let dir = std::env::temp_dir().join(format!("hypodj-crackle-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("out.wav");
        let mpv = libmpv2::Mpv::with_initializer(|init| {
            init.set_property("vid", "no")?;
            init.set_property("terminal", "no")?;
            init.set_property("o", out.to_string_lossy().as_ref())?;
            init.set_property("of", "wav")?;
            init.set_property("oac", "pcm_f32le")?;
            Ok(())
        })
        .expect("construct mpv");
        let m = ThrottledMpv { mpv: &mpv, rewrites: Default::default() };
        let mut g = GainLine::new();
        g.enabled = true;
        g.write_option(&m);
        let _ = mpv.set_property("volume", 100.0f64);
        // 441 Hz at 44.1 kHz: exactly 100 samples a period, amplitude 0.5.
        mpv.command("loadfile", &["av://lavfi:sine=f=441:r=44100:d=12,volume=4"]).expect("loadfile");
        let t0 = std::time::Instant::now();
        while mpv.f64_prop("audio-pts").is_none_or(|p| p < 1.0) {
            assert!(t0.elapsed() < Duration::from_secs(10), "audio never flowed");
            std::thread::sleep(Duration::from_millis(5));
            g.tick(&m, true, false);
        }
        // The format-change watch reads these on real libmpv (int properties as f64).
        let params = GainLine::audio_params(&m);
        assert!(params.as_deref().is_some_and(|p| p.starts_with("44100/1/")), "audio-params unreadable: {params:?}");
        m.rewrites.borrow_mut().clear();
        // The glide: 16 ticks of 25 ms, equal dB per tick, 100 -> 40.
        for k in 1..=16 {
            let v = 100.0 * (0.4f64).powf(k as f64 / 16.0);
            g.set_vol(&m, v, true);
            std::thread::sleep(Duration::from_millis(25));
        }
        let glide_end = mpv.f64_prop("audio-pts").unwrap() + GAIN_LEAD_SECS;
        // Settle on the PLAYBACK clock (a loaded machine runs the throttled render
        // late): well past the line's rest and the old rewrite's rate limit.
        let t1 = std::time::Instant::now();
        while mpv.f64_prop("audio-pts").is_none_or(|p| p < glide_end + 2.0) {
            assert!(t1.elapsed() < Duration::from_secs(20), "the render stalled");
            g.tick(&m, true, false);
            std::thread::sleep(Duration::from_millis(50));
        }
        let rewrites = m.rewrites.borrow().clone();
        drop(m);
        drop(mpv); // finalises the encode
        let (rate, ch, s) = read_f32_wav(&out);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!((rate, ch), (44100, 1), "rendered format");
        let fs = rate as f64;
        let w = 2.0 * std::f64::consts::PI * 441.0 / fs;
        let resid = |n: usize| (s[n + 1] as f64 - 2.0 * w.cos() * s[n] as f64 + s[n - 1] as f64).abs();
        // The settled region: from just after the glide's audio to the end of the render.
        let a = ((glide_end + 0.1) * fs) as usize;
        // The render ends where the core is torn down mid-stream: its last few hundred
        // ms are the encoder's flush, a cut by construction.
        let b = s.len().saturating_sub((0.3 * fs) as usize);
        assert!(b > a + rate as usize, "render too short: {} samples, settled from {a}", s.len());
        let worst = (a..b).map(resid).fold(0.0, f64::max);
        let near: Vec<(f64, f64)> = rewrites
            .iter()
            .filter(|p| p.is_finite())
            .map(|&p| {
                let c = (p * fs) as usize;
                let lo = c.saturating_sub(rate as usize / 10).max(a);
                let hi = (c + rate as usize).min(b);
                (p, (lo..hi).map(resid).fold(0.0, f64::max))
            })
            .collect();
        let mut peaks: Vec<(usize, f64)> = (a..b).map(|n| (n, resid(n))).filter(|x| x.1 > 1e-4).collect();
        peaks.sort_by(|x, y| y.1.total_cmp(&x.1));
        let mut shown: Vec<(usize, f64)> = Vec::new();
        for pk in peaks {
            if shown.len() < 12 && shown.iter().all(|q| q.0.abs_diff(pk.0) > 441) {
                shown.push(pk);
            }
        }
        shown.sort_by_key(|x| x.0);
        let shown: Vec<String> = shown.iter().map(|(n, r)| format!("{:.4}s:{r:.5}", *n as f64 / fs)).collect();
        eprintln!("[{tag}] glide_end~{glide_end:.3}s residual peaks > 1e-4 (stream s: value): {shown:?}");
        eprintln!("[{tag}] samples={} settled-from={:.3}s worst-settled-residual={worst:.6} rewrites(pts, worst within 1 s)={near:?}", s.len(), a as f64 / fs);
        (worst, near)
    }

    // THE CRACKLE AFTER A VOLUME CHANGE (live, 2026-12-23: "after the volume stops
    // changing the music crackles a bit"). A settled glide must leave the waveform as
    // smooth as a steady sine at the new level: no splice, gap or duplicate where the
    // line comes to rest. Run with:
    //   cargo test -p hypodj-core -- --ignored live_mpv_settled_glide_is_seamless
    #[test]
    #[ignore = "needs a real libmpv runtime (renders to a temp WAV, no device)"]
    fn live_mpv_settled_glide_is_seamless() {
        // The splice itself needs a real sound server to be heard (mpv's encode mode
        // buffers nothing in the chain it replaces; the private-PipeWire measurement is
        // `scripts/transition-listen` cause `volume-glide`). What this run proves on
        // real libmpv is its cause is gone: no `af` rewrite once the glide has begun,
        // and a waveform as smooth as a steady sine at the new level.
        let (worst, rewrites) = render_glide("settle");
        assert!(rewrites.is_empty(), "the settled glide rebuilt the running chain at {rewrites:?}");
        // A steady sine at 0.2 amplitude after a smooth gain: residual ~1e-5 (float
        // rounding). A splice of one 64-sample frame on a 0.2 sine is ~1e-2 or more.
        assert!(worst < 1e-3, "settled glide carries a discontinuity: residual {worst}");
    }

    // The guard's line on the real filter: a fall and a rise on a steady sine must leave
    // the waveform as smooth as the sine. Same measure as the settled glide above.
    //   cargo test -p hypodj-core -- --ignored live_mpv_guard_line_is_seamless
    #[test]
    #[ignore = "needs a real libmpv runtime (renders to a temp WAV, no device)"]
    fn live_mpv_guard_line_is_seamless() {
        let dir = std::env::temp_dir().join(format!("hypodj-guard-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("out.wav");
        let mpv = libmpv2::Mpv::with_initializer(|init| {
            init.set_property("vid", "no")?;
            init.set_property("terminal", "no")?;
            init.set_property("o", out.to_string_lossy().as_ref())?;
            init.set_property("of", "wav")?;
            init.set_property("oac", "pcm_f32le")?;
            Ok(())
        })
        .expect("construct mpv");
        let m = ThrottledMpv { mpv: &mpv, rewrites: Default::default() };
        let mut gain = GainLine::new();
        gain.enabled = true;
        gain.write_option(&m);
        let mut g = StallGuard::new();
        g.remote = true;
        mpv.command("loadfile", &["av://lavfi:sine=f=441:r=44100:d=8,volume=4"]).expect("loadfile");
        let t0 = std::time::Instant::now();
        let pts = || mpv.f64_prop("audio-pts").unwrap_or(0.0);
        // Healthy, then a buffer that ends at 2.0, then (at 1.9) data again.
        while pts() < 4.0 {
            assert!(t0.elapsed() < Duration::from_secs(20), "the render stalled");
            let p = pts();
            g.step(p, &buffered(if (1.0..2.6).contains(&p) { 2.0 } else { p + 5.0 }));
            g.send(&mpv);
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(m.rewrites.borrow().len(), 1, "the chain was written once, before the load");
        drop(m);
        drop(mpv); // finalises the encode
        let (rate, ch, s) = read_f32_wav(&out);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!((rate, ch), (44100, 1), "rendered format");
        let fs = f64::from(rate);
        let peak = |a: f64, b: f64| s[(a * fs) as usize..(b * fs) as usize].iter().fold(0.0f32, |m, v| m.max(v.abs()));
        assert!(peak(1.0, 1.3) > 0.4, "full level before the fall");
        assert!(peak(2.05, 2.5) < 1e-4, "silent from the end of the buffer: {}", peak(2.05, 2.5));
        assert!(peak(3.3, 3.6) > 0.4, "and back after the rise: {}", peak(3.3, 3.6));
        let w = 2.0 * std::f64::consts::PI * 441.0 / fs;
        let worst = ((1.0 * fs) as usize..(3.6 * fs) as usize)
            .map(|n| (f64::from(s[n + 1]) - 2.0 * w.cos() * f64::from(s[n]) + f64::from(s[n - 1])).abs())
            .fold(0.0, f64::max);
        eprintln!("guard line worst residual {worst:.6}");
        // The level moves once per 64-sample frame, so the steepest line steps by this much.
        let step = 0.5 * 64.0 / (fs * GUARD_RISE_SECS);
        assert!(worst < 2.2 * step, "the guard line carries a discontinuity: residual {worst}");
    }

    /// A loopback HTTP server that sends `burst` seconds of a tone, goes quiet for
    /// `hold`, then sends the rest: one stall, at a known stream time.
    fn serve_stalling_wav(secs: f64, burst: f64, hold: Duration) -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind stalling server");
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                std::thread::spawn(move || {
                    let mut buf = [0u8; 1024];
                    let _ = stream.read(&mut buf);
                    let body = sine_wav(secs);
                    let cut = (44 + (burst * 44100.0) as usize * 2).min(body.len());
                    let header = format!(
                        "HTTP/1.0 200 OK\r\nContent-Type: audio/wav\r\nContent-Length: {}\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(header.as_bytes());
                    let _ = stream.write_all(&body[..cut]);
                    std::thread::sleep(hold);
                    let _ = stream.write_all(&body[cut..]);
                });
            }
        });
        format!("http://127.0.0.1:{port}/stream")
    }

    // THE STALL, on real libmpv through the real actor: a stream that goes quiet
    // mid-track is silent BEFORE mpv runs dry, waits for 2.5 s of audio, comes back at
    // level, and plays its own end undipped; the filter chain is never rewritten for any
    // of it. A file on disk keeps mpv's own wait and never moves the guard. Both decks.
    //   cargo test -p hypodj-core -- --ignored live_mpv_a_stalling_stream
    #[test]
    #[ignore = "needs a real libmpv runtime + a loopback socket; run from the devshell"]
    fn live_mpv_a_stalling_stream_fades_out_before_it_runs_dry() {
        let key = crate::handler::reconcile::test_key();
        let file = std::env::temp_dir().join(format!("hypodj-guard-local-{}.wav", std::process::id()));
        write_tone_wav(&file, 440.0, 2.5);
        let rt = tokio::runtime::Runtime::new().expect("tokio rt");
        rt.block_on(async {
            let (player, mut events) = MpvPlayer::spawn_pair(AudioOut::Null);
            tokio::spawn(async move { while events.recv().await.is_some() {} });
            assert!(player.can_crossfade(), "both decks are needed here");
            let idle_af = player.witness_probe().await.0[0].af.clone();
            assert!(idle_af.contains("@guard"), "installed at startup: {idle_af}");

            // One stalling stream per deck, together: the burst outlasts mpv's own probe
            // of the file (about 5 s of audio), the hold outlasts the burst.
            let url = |burst, hold| serve_stalling_wav(10.0, burst, Duration::from_secs(hold));
            player.play_url(key, None, Some(QueueId(1)), &url(6.0, 8), false).await.expect("play");
            player.crossfade_arm(key, None, Some(QueueId(2)), &url(6.0, 8), false, None).await.expect("arm");
            player.set_deck_pair_db(key, 0.0, 0.0).await.expect("both at level");
            let mut decks: [Vec<(f64, DeckProbe)>; 2] = Default::default();
            let t0 = std::time::Instant::now();
            while t0.elapsed() < Duration::from_secs(25) {
                let on = player.deck_states();
                if on.iter().all(|s| *s == PlayState::Stopped) {
                    break;
                }
                for (deck, p) in player.witness_probe().await.0.into_iter().enumerate() {
                    if on[deck] != PlayState::Stopped && p.pts.is_some() {
                        decks[deck].push((t0.elapsed().as_secs_f64(), p));
                    }
                }
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
            for (deck, seen) in decks.iter().enumerate() {
                let mut last = -1.0;
                for (t, p) in seen {
                    if t - last > 0.1 {
                        last = *t;
                        eprintln!(
                            "deck {deck} t={t:.2} pts={:.3} end={:?} eof={}/{} buffering={} {}",
                            p.pts.unwrap(), p.cache.end, p.cache.eof, p.cache.eof_cached, p.buffering, p.heard
                        );
                    }
                }
            }
            for seen in &decks {
                assert!(seen.iter().all(|(_, p)| p.pause_wait == Some(REMOTE_CACHE_PAUSE_WAIT_SECS)));
                // From the first sound to the last, the option string never moves.
                let sounding = seen.iter().position(|(_, p)| p.pts.unwrap() > 0.3).expect("it played");
                let af = &seen[sounding].1.af;
                assert!(af.contains("@guard"));
                assert!(seen[sounding..].iter().all(|(_, p)| &p.af == af), "the chain was rewritten mid-play");

                let dry = seen.iter().position(|(_, p)| p.buffering).expect("the stream stalled");
                assert!(seen[..dry].iter().filter(|(_, p)| p.heard.guard == 1.0).count() > 20, "at level first");
                let (_, at_dry) = &seen[dry];
                assert!(at_dry.heard.guard < 0.05, "silent by the time mpv noticed: {}", at_dry.heard);
                assert!(at_dry.heard.out_db.is_some_and(|d| d < -35.0), "at the output meter: {}", at_dry.heard);
                assert!(at_dry.heard.in_db.is_some_and(|d| d > -20.0), "while the source was at level");
                let mid = seen[..dry].iter().filter(|(_, p)| p.heard.guard > 0.05 && p.heard.guard < 0.95);
                assert!(mid.count() >= 3, "a ramp, not a cut");

                let back = dry + seen[dry..].iter().position(|(_, p)| !p.buffering).expect("it came back");
                let ahead = seen[back].1.cache.end.unwrap() - seen[back].1.pts.unwrap();
                assert!(ahead >= REMOTE_CACHE_PAUSE_WAIT_SECS - 0.1, "it waited for {ahead:.2} s");
                assert!(!seen[back..].iter().any(|(_, p)| p.buffering), "one stall, one wait");
                let level = seen[back..].iter().position(|(_, p)| p.heard.guard == 1.0).expect("back at unity") + back;
                assert!(seen[level].0 - seen[back].0 < 1.5, "promptly");
                assert!(seen[level..].iter().all(|(_, p)| p.heard.guard == 1.0), "a track's end is not a stall");
                assert!(seen.last().unwrap().1.pts.unwrap() > 9.0, "it was watched to its end");
                let loud = seen[level + 5..].iter().find_map(|(_, p)| p.heard.out_db.zip(p.heard.in_db));
                // The output meter reads single 64-sample frames of the tone: it wobbles.
                assert!(loud.is_some_and(|(o, i)| (o - i).abs() < 2.0), "at the source's level: {loud:?}");
            }

            // A file on disk, straight after a stall on the same deck.
            player.play_url(key, None, Some(QueueId(3)), file.to_str().unwrap(), true).await.expect("local");
            let t0 = std::time::Instant::now();
            let mut played = false;
            while t0.elapsed() < Duration::from_secs(6) && player.state() != PlayState::Stopped {
                let p = player.witness_probe().await.0.swap_remove(0);
                assert_eq!(p.pause_wait, Some(LOCAL_CACHE_PAUSE_WAIT_SECS));
                assert!(p.heard.guard == 1.0 && !p.buffering, "{}", p.heard);
                played |= p.pts.is_some_and(|t| t > 1.5);
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
            assert!(played, "the file played");

            // Loaded over a stall still in force, the deck starts open.
            player.play_url(key, None, Some(QueueId(4)), &url(6.0, 30), false).await.expect("play");
            let t0 = std::time::Instant::now();
            while !player.witness_probe().await.0[0].buffering {
                assert!(t0.elapsed() < Duration::from_secs(10), "it never stalled");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            player.play_url(key, None, Some(QueueId(5)), file.to_str().unwrap(), true).await.expect("local");
            tokio::time::sleep(Duration::from_millis(800)).await;
            let p = player.witness_probe().await.0.swap_remove(0);
            assert_eq!(p.heard.guard, 1.0);
            assert!(p.heard.out_db.is_some_and(|d| d > -20.0), "a stall never mutes the next track: {}", p.heard);
        });
        let _ = std::fs::remove_file(&file);
    }

    // LIVE empirical proof of the viz data tap (the crux of the waveform feature):
    // on THIS installed mpv/libmpv, the labelled `@viz:astats` node surfaces
    // `lavfi.astats.Overall.RMS_level`/`Peak_level` via `af-metadata/viz` and the
    // observe pushes at ~20 Hz. We synthesize a tiny amplitude-RAMPED tone WAV so the
    // RMS is guaranteed to CHANGE over time, then assert we read real, finite,
    // VARYING levels. Ignored by default (needs a real libmpv runtime, absent in the
    // link-isolated Nix build sandbox); run with:
    //   cargo test -p hypodj-core -- --ignored live_astats_viz_levels_change
    #[test]
    #[ignore = "needs a real libmpv runtime; run manually to confirm the astats viz tap"]
    fn live_astats_viz_levels_change() {
        use libmpv2::{events::Event, events::PropertyData, Format, Mpv};
        use std::io::Write;

        // 1. Synthesize ~2s of 440 Hz sine, mono s16le @ 44100, whose amplitude
        //    ramps 0 -> full so the windowed RMS genuinely rises over time.
        let sample_rate = 44100u32;
        let secs = 2.0f64;
        let n = (sample_rate as f64 * secs) as usize;
        let mut pcm: Vec<u8> = Vec::with_capacity(n * 2);
        for i in 0..n {
            let t = i as f64 / sample_rate as f64;
            let amp = (t / secs).clamp(0.0, 1.0); // 0 -> 1 ramp
            let s = (2.0 * std::f64::consts::PI * 440.0 * t).sin() * amp;
            let v = (s * i16::MAX as f64) as i16;
            pcm.extend_from_slice(&v.to_le_bytes());
        }
        // Minimal 44-byte WAV header + PCM body.
        let data_len = pcm.len() as u32;
        let mut wav: Vec<u8> = Vec::with_capacity(44 + pcm.len());
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_len).to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes()); // PCM fmt chunk size
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&1u16.to_le_bytes()); // mono
        wav.extend_from_slice(&sample_rate.to_le_bytes());
        wav.extend_from_slice(&(sample_rate * 2).to_le_bytes()); // byte rate
        wav.extend_from_slice(&2u16.to_le_bytes()); // block align
        wav.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_len.to_le_bytes());
        wav.extend_from_slice(&pcm);

        let path = std::env::temp_dir().join("hypodj_viz_probe.wav");
        std::fs::File::create(&path)
            .and_then(|mut f| f.write_all(&wav))
            .expect("write probe wav");

        // 2. Headless mpv (ao=null) with the SAME labelled viz filter the actor sets.
        let mut mpv = Mpv::with_initializer(|init| {
            init.set_property("vid", "no")?;
            init.set_property("ao", "null")?;
            init.set_property("terminal", "no")?;
            Ok(())
        })
        .expect("construct mpv");
        mpv.set_property("af", "@viz:astats=metadata=1:reset=1")
            .expect("set viz astats filter");
        {
            let ectx = mpv.event_context_mut();
            ectx.observe_property("af-metadata/viz", Format::Node, 2)
                .expect("observe af-metadata/viz");
        }
        mpv.command("loadfile", &[&quote(&path.to_string_lossy()), "replace"])
            .expect("loadfile");
        mpv.set_property("pause", false).expect("unpause");

        // 3. Collect RMS samples for up to ~4s of wall time.
        let mut rms_samples: Vec<f32> = Vec::new();
        let start = std::time::Instant::now();
        while start.elapsed() < std::time::Duration::from_secs(4) && rms_samples.len() < 40 {
            let ectx = mpv.event_context_mut();
            match ectx.wait_event(0.2) {
                Some(Ok(Event::PropertyChange { name: "af-metadata/viz", change, .. })) => {
                    if let PropertyData::Node(node) = change {
                        if let Some((rms, _peak)) = parse_astats_levels(node) {
                            rms_samples.push(rms);
                        }
                    }
                }
                Some(Ok(Event::EndFile(_))) => break,
                _ => {}
            }
        }
        let _ = std::fs::remove_file(&path);

        // 4. Assert we got REAL, finite, non-silent, VARYING levels.
        assert!(
            rms_samples.len() >= 2,
            "expected multiple af-metadata/viz RMS samples, got {rms_samples:?}"
        );
        assert!(
            rms_samples.iter().all(|v| v.is_finite()),
            "every level is finite (no raw -inf leaked): {rms_samples:?}"
        );
        assert!(
            rms_samples.iter().any(|&v| v > VIZ_FLOOR_DBFS + 1.0),
            "at least one level is above the floor (real signal): {rms_samples:?}"
        );
        let lo = rms_samples.iter().cloned().fold(f32::INFINITY, f32::min);
        let hi = rms_samples.iter().cloned().fold(f32::NEG_INFINITY, f32::max);
        assert!(
            (hi - lo) > 1.0,
            "the ramped tone must make RMS CHANGE over time (lo={lo}, hi={hi}): {rms_samples:?}"
        );
    }

    // LIVE empirical proof of the radio ICY metadata tap (task jmrwr99): drive the
    // REAL MpvPlayer actor at the exact NTS mixtape5 URL Guilherme hit, with audio
    // forced to Null (the ICY now-playing arrives over the HTTP sidechannel, so
    // silence still populates it), and assert a PlayerEvent::StreamMetadata carrying a
    // non-empty station name AND/OR now-playing title arrives once mpv connects. This
    // pins that `observe_property("metadata")` + parse_icy_metadata actually surface a
    // live station's icy-name / icy-title end to end. Ignored by default (needs a real
    // libmpv runtime AND network, both absent in the link-isolated Nix build sandbox);
    // run with:
    //   cargo test -p hypodj-core -- --ignored live_mpv_icy_metadata_populates
    #[test]
    #[ignore = "needs a real libmpv runtime + network; run manually to confirm the ICY metadata tap"]
    fn live_mpv_icy_metadata_populates() {
        let url = "https://stream-mixtape-geo.ntslive.net/mixtape5";
        let rt = tokio::runtime::Runtime::new().expect("tokio rt");
        rt.block_on(async {
            let (player, mut events) = MpvPlayer::spawn(AudioOut::Null);
            player
                .play_url(crate::handler::reconcile::test_key(), None, Some(QueueId(1)), url, false)
                .await
                .expect("play NTS stream");

            // Give mpv time to connect + receive the first ICY metadata dispatch.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
            let mut got: Option<StreamMeta> = None;
            while std::time::Instant::now() < deadline {
                match tokio::time::timeout(std::time::Duration::from_secs(1), events.recv()).await {
                    Ok(Some(PlayerEvent::StreamMetadata { queue_id, name, title, .. })) => {
                        assert_eq!(queue_id, Some(QueueId(1)), "metadata is stamped with the latched qid");
                        if name.is_some() || title.is_some() {
                            got = Some(StreamMeta { name, title, ..Default::default() });
                            break;
                        }
                    }
                    Ok(Some(_)) => {}
                    Ok(None) => break,
                    Err(_) => {}
                }
            }
            let meta = got.expect("a StreamMetadata with a station name or now-playing title arrives");
            eprintln!("live NTS ICY metadata: name={:?} title={:?}", meta.name, meta.title);
            assert!(
                meta.name.as_deref().map(|s| !s.is_empty()).unwrap_or(false)
                    || meta.title.as_deref().map(|s| !s.is_empty()).unwrap_or(false),
                "at least one of station name / now-playing title is non-empty"
            );
        });
    }

    // LIVE empirical proof of the cold-load DEAD-URL honest stop (CASE 4, the actor
    // half the NullPlayer unit test cannot reach): drive the REAL MpvPlayer actor at
    // an unreachable URL with audio forced to Null, and assert the actor STOPS the
    // deck honestly instead of wedging in Playing over silence. The point mpv makes
    // real here: loadfile returns Ok immediately (premature), the open then fails NOT
    // as an EndFile(Error) but as a TOP-LEVEL wait_event error (Raw(LoadingFailed) for
    // a refused connection, Raw(NothingToPlay)/Raw(UnknownFormat) for a 404), which
    // the actor classifies (is_active_load_failure) and routes into emit_honest_stop.
    // We assert BOTH lossless surfaces of that stop arrive: an Eof for the latched
    // entry (drives director -> advance_on_eof, hence the continuation one-shot guard)
    // and a StateChanged(Stopped), and that the watch state settles to Stopped (so MPD
    // reports stop, not a phantom play). Uses port 1 (privileged, never bound) so the
    // connection is refused fast without any network round-trip. Ignored by default
    // (needs a real libmpv runtime, absent in the link-isolated Nix build sandbox);
    // run with:
    //   cargo test -p hypodj-core -- --ignored live_mpv_dead_url_stops_honestly
    #[test]
    #[ignore = "needs a real libmpv runtime; run manually to confirm the dead-url honest stop"]
    fn live_mpv_dead_url_stops_honestly() {
        let url = "http://127.0.0.1:1/dead-stream";
        let rt = tokio::runtime::Runtime::new().expect("tokio rt");
        rt.block_on(async {
            let (player, mut events) = MpvPlayer::spawn(AudioOut::Null);
            // loadfile Ok is premature: the play_url call itself SUCCEEDS even though
            // the URL is dead (the failure only surfaces later, over events).
            player
                .play_url(crate::handler::reconcile::test_key(), None, Some(QueueId(1)), url, false)
                .await
                .expect("play_url returns Ok (loadfile is premature) for a dead URL");

            // Within a generous window, the actor must surface the honest stop: an Eof
            // for the latched entry AND a StateChanged(Stopped). Never a silent wedge.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
            let mut saw_eof = false;
            let mut saw_stopped = false;
            while std::time::Instant::now() < deadline && !(saw_eof && saw_stopped) {
                match tokio::time::timeout(std::time::Duration::from_secs(1), events.recv()).await {
                    Ok(Some(PlayerEvent::Eof { queue_id, .. })) => {
                        assert_eq!(queue_id, Some(QueueId(1)), "Eof carries the latched dead entry id");
                        saw_eof = true;
                    }
                    Ok(Some(PlayerEvent::StateChanged(PlayState::Stopped, ..))) => {
                        saw_stopped = true;
                    }
                    Ok(Some(_)) => {}
                    Ok(None) => break,
                    Err(_) => {}
                }
            }
            assert!(saw_eof, "a dead cold-loaded URL emits Eof for the latched entry (drives advance)");
            assert!(saw_stopped, "a dead cold-loaded URL publishes StateChanged(Stopped), not a phantom play");
            assert_eq!(
                player.state(),
                PlayState::Stopped,
                "the watch state settles to Stopped so MPD reports stop, never silent Playing"
            );
        });
    }

    // LIVE empirical proof of the Tier-A warm-skip mechanism on THIS installed
    // mpv/libmpv (task feasibility gate): with prefetch-playlist=yes an appended
    // playlist entry is warmed in the BACKGROUND without bleeding to the audio output
    // (audio-pts stays on track A, playlist-pos stays 0 during the warm), and a
    // `playlist-play-index 1` + `playlist-remove 0` switches to it near-instant and
    // leaves it as the sole entry. Ignored by default (needs a real libmpv runtime,
    // absent in the link-isolated Nix build sandbox); run with:
    //   cargo test -p hypodj-core -- --ignored live_warm_skip_no_bleed_and_switches
    #[test]
    #[ignore = "needs a real libmpv runtime; run manually to confirm the gapless queue handoff"]
    fn live_warmed_queue_entry_auto_advances_gaplessly_at_natural_eof() {
        // THE CLAIM A NULL-PLAYER TEST CANNOT MAKE. Everything else about this change is
        // unit-testable, but the ONE fact the whole design rests on - that mpv, with a
        // second entry parked and keep-open=no, flows from the first entry's natural EOF
        // into the second WITHOUT going idle - is a property of libmpv, not of our code.
        // Asserting it against NullPlayer would be asserting our own mock.
        use libmpv2::Mpv;
        use std::io::Write;

        fn write_tone(path: &std::path::Path, freq: f64, secs: f64) {
            let sr = 44100u32;
            let n = (sr as f64 * secs) as usize;
            let mut pcm: Vec<u8> = Vec::with_capacity(n * 2);
            for i in 0..n {
                let t = i as f64 / sr as f64;
                let s = (2.0 * std::f64::consts::PI * freq * t).sin() * 0.5;
                pcm.extend_from_slice(&((s * i16::MAX as f64) as i16).to_le_bytes());
            }
            let data_len = pcm.len() as u32;
            let mut wav: Vec<u8> = Vec::with_capacity(44 + pcm.len());
            wav.extend_from_slice(b"RIFF");
            wav.extend_from_slice(&(36 + data_len).to_le_bytes());
            wav.extend_from_slice(b"WAVE");
            wav.extend_from_slice(b"fmt ");
            wav.extend_from_slice(&16u32.to_le_bytes());
            wav.extend_from_slice(&1u16.to_le_bytes());
            wav.extend_from_slice(&1u16.to_le_bytes());
            wav.extend_from_slice(&sr.to_le_bytes());
            wav.extend_from_slice(&(sr * 2).to_le_bytes());
            wav.extend_from_slice(&2u16.to_le_bytes());
            wav.extend_from_slice(&16u16.to_le_bytes());
            wav.extend_from_slice(b"data");
            wav.extend_from_slice(&data_len.to_le_bytes());
            wav.extend_from_slice(&pcm);
            std::fs::File::create(path)
                .and_then(|mut f| f.write_all(&wav))
                .expect("write tone wav");
        }

        let dir = std::env::temp_dir();
        let a = dir.join("hypodj_gapless_a.wav");
        let b = dir.join("hypodj_gapless_b.wav");
        write_tone(&a, 220.0, 2.0);
        write_tone(&b, 660.0, 3.0);

        let mpv = Mpv::with_initializer(|init| {
            init.set_property("vid", "no")?;
            init.set_property("ao", "null")?;
            init.set_property("terminal", "no")?;
            init.set_property("prefetch-playlist", "yes")?;
            Ok(())
        })
        .expect("construct mpv");

        // keep-open=no is the WHOLE difference from the skip warm, which sets
        // keep-open=always precisely to PREVENT this auto-advance. Here it is the feature.
        mpv.set_property("keep-open", "no").expect("keep-open=no");
        mpv.command("loadfile", &[&quote(&a.to_string_lossy()), "replace"])
            .expect("loadfile A");
        mpv.set_property("pause", false).expect("unpause");
        std::thread::sleep(std::time::Duration::from_millis(400));
        assert_eq!(
            mpv.get_property::<i64>("playlist-pos").unwrap_or(-1),
            0,
            "playing entry 0 before the warm"
        );

        // PARK the next entry, exactly as PrefetchContinuation does.
        mpv.command("loadfile", &[&quote(&b.to_string_lossy()), "append"])
            .expect("append B");

        // Sample across A's natural end. `core-idle` true would mean the audio pipeline
        // genuinely stalled - which is the ~440ms of silence this change exists to remove.
        let mut idle_samples = 0usize;
        let mut advanced_at: Option<std::time::Instant> = None;
        let start = std::time::Instant::now();
        while start.elapsed() < std::time::Duration::from_secs(4) {
            let pos: i64 = mpv.get_property("playlist-pos").unwrap_or(-1);
            let idle: bool = mpv.get_property("core-idle").unwrap_or(false);
            if idle {
                idle_samples += 1;
            }
            if pos == 1 && advanced_at.is_none() {
                advanced_at = Some(std::time::Instant::now());
            }
            if advanced_at.map(|t| t.elapsed() > std::time::Duration::from_millis(600)).unwrap_or(false)
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        assert!(
            advanced_at.is_some(),
            "mpv AUTO-ADVANCED into the parked entry at the natural EOF - if this fails the \
             whole gapless design is void and the cold load is the only correct path"
        );
        // A handful of idle samples can occur at the very first frame; a real cold load
        // would show tens of them (~440ms at a 10ms sample = ~44).
        assert!(
            idle_samples <= 5,
            "the handoff never stalled the pipeline, got {idle_samples} idle samples \
             (a cold loadfile shows roughly 44 at this sample rate)"
        );
        let _ = std::fs::remove_file(&a);
        let _ = std::fs::remove_file(&b);
    }


    // THE live proof, and the only one that can exist: two real mpv contexts decoding at
    // the SAME INSTANT. Every unit test above runs over headless actors that would report
    // exactly the same thing whether or not libmpv can actually hold two streams open, so
    // none of them can establish the premise the whole feature rests on. This one loads a
    // real tone on each deck, walks the real equal-power envelope, and checks that BOTH
    // decks are Playing in the middle of it - which is precisely what one mpv context
    // cannot do at any volume, and therefore precisely what the second deck bought.
    //
    // ao=null throughout: this decodes, it never reaches a device, so it leaves no sound
    // in the room. Ignored by default (needs a real libmpv runtime, absent in the
    // link-isolated Nix build sandbox); run with:
    //   cargo test -p hypodj-core -- --ignored live_two_decks_overlap
    #[test]
    #[ignore = "needs a real libmpv runtime; run manually to confirm two decks overlap"]
    fn live_two_decks_overlap_through_an_equal_power_crossfade() {
        use crate::fade::crossfade_gains;
        use std::time::Duration;
        let dir = std::env::temp_dir().join("hypodj-xfade-live");
        let _ = std::fs::create_dir_all(&dir);
        let a = dir.join("a.wav");
        let b = dir.join("b.wav");
        write_tone_wav(&a, 440.0, 6.0);
        write_tone_wav(&b, 660.0, 6.0);

        let rt = tokio::runtime::Runtime::new().expect("tokio rt");
        rt.block_on(async {
            let (player, mut events) = MpvPlayer::spawn_pair(AudioOut::Null);
            // DRAIN, always. Two decks feed one 64-slot event channel and the low-rate
            // events (StateChanged, Eof) ride a BLOCKING send, so a test that merely
            // holds the receiver wedges an actor thread the moment the cosmetic
            // TimePos/Viz traffic fills the buffer - which two playing decks do about
            // twice as fast as one. The daemon's spine drains continuously; a test that
            // does not is testing a condition the daemon never has.
            tokio::spawn(async move { while events.recv().await.is_some() {} });
            assert!(
                player.can_crossfade(),
                "libmpv refused a second context - the crossfade cannot exist here"
            );

            // Deck A alone, at the baseline.
            player
                .play_url(crate::handler::reconcile::test_key(), None, Some(QueueId(1)), a.to_str().unwrap(), true)
                .await
                .expect("deck A loads");
            tokio::time::sleep(Duration::from_millis(800)).await;
            assert_eq!(player.state(), PlayState::Playing, "deck A is playing");
            assert_eq!(
                player.deck_states().iter().filter(|s| **s == PlayState::Playing).count(),
                1,
                "and it is the ONLY one - the spare deck is genuinely idle until armed"
            );

            // Arm deck B silent and walk the envelope by hand, checking the overlap at
            // the midpoint rather than trusting the driver to have happened.
            player
                .crossfade_arm(crate::handler::reconcile::test_key(), None, Some(QueueId(2)), b.to_str().unwrap(), true, None)
                .await
                .expect("deck B arms");
            for k in 0..=20 {
                let (out_db, in_db) = crossfade_gains(k as f64 / 20.0, 0.0);
                player.set_deck_pair_db(crate::handler::reconcile::test_key(), out_db, in_db).await.expect("both gains take");
                if k == 10 {
                    let playing =
                        player.deck_states().iter().filter(|s| **s == PlayState::Playing).count();
                    assert_eq!(
                        playing, 2,
                        "MIDWAY BOTH DECKS MUST BE PLAYING - this is the overlap, and the \
                         single reason the pair exists"
                    );
                }
                tokio::time::sleep(Duration::from_millis(40)).await;
            }

            // Promote: the incoming deck keeps playing, the outgoing one goes.
            player.crossfade_commit(crate::handler::reconcile::test_key(), false).await.expect("promote");
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert_eq!(player.state(), PlayState::Playing, "the promoted deck plays on");
            assert_eq!(
                player.deck_states().iter().filter(|s| **s == PlayState::Playing).count(),
                1,
                "and exactly one deck is left - a crossfade that does not put the outgoing \
                 deck away is a leak the listener eventually hears"
            );
        });
        let _ = std::fs::remove_file(&a);
        let _ = std::fs::remove_file(&b);
    }

    fn write_tone_wav(path: &std::path::Path, freq: f64, secs: f64) {
        use std::io::Write;
        let sr = 44100u32;
        let n = (sr as f64 * secs) as usize;
        let mut pcm: Vec<u8> = Vec::with_capacity(n * 2);
        for i in 0..n {
            let t = i as f64 / sr as f64;
            let s = (2.0 * std::f64::consts::PI * freq * t).sin() * 0.5;
            pcm.extend_from_slice(&((s * i16::MAX as f64) as i16).to_le_bytes());
        }
        let data_len = pcm.len() as u32;
        let mut wav: Vec<u8> = Vec::with_capacity(44 + pcm.len());
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_len).to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&sr.to_le_bytes());
        wav.extend_from_slice(&(sr * 2).to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_len.to_le_bytes());
        wav.extend_from_slice(&pcm);
        std::fs::File::create(path)
            .and_then(|mut f| f.write_all(&wav))
            .expect("write tone wav");
    }


    // The handle is cloneable and shared: a second clone sees the same state,
    // which is what the (shared-across-connections) MPD handler relies on.
    #[tokio::test]
    async fn handle_clone_shares_state() {
        let (player, _events) = NullPlayer::spawn();
        let other = player.clone();
        player
            .play_url(crate::handler::reconcile::test_key(), Some(SongId("1".into())), Some(QueueId(1)), "http://x", false)
            .await
            .unwrap();
        assert_eq!(other.state(), PlayState::Playing);
    }

    // ── LIVE cache-dump proofs, #[ignore] (need real libmpv) ────────────────

    /// Resolve `ffprobe` / `ffmpeg`, which come from the DAEMON's own nix wrapper
    /// (`nix/package.nix`) and are deliberately NOT on the devshell PATH. `None` means the
    /// binary-dependent half of a live proof cannot run here; the caller says so out loud
    /// and skips that half rather than passing silently.
    fn find_ffbin(name: &str) -> Option<std::path::PathBuf> {
        if std::process::Command::new(name)
            .arg("-version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
        {
            return Some(std::path::PathBuf::from(name));
        }
        let rd = std::fs::read_dir("/nix/store").ok()?;
        let mut hits: Vec<std::path::PathBuf> = rd
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .map(|n| n.to_string_lossy().contains("ffmpeg"))
                    .unwrap_or(false)
            })
            .map(|p| p.join("bin").join(name))
            .filter(|p| p.exists())
            .collect();
        hits.sort();
        hits.pop()
    }

    /// A mono 16-bit 44.1 kHz WAV of a 440 Hz sine, `secs` long.
    fn sine_wav(secs: f64) -> Vec<u8> {
        let sr = 44100u32;
        let n = (sr as f64 * secs) as usize;
        let mut pcm: Vec<u8> = Vec::with_capacity(n * 2);
        for i in 0..n {
            let t = i as f64 / sr as f64;
            let s = (2.0 * std::f64::consts::PI * 440.0 * t).sin() * 0.4;
            pcm.extend_from_slice(&((s * i16::MAX as f64) as i16).to_le_bytes());
        }
        let data_len = pcm.len() as u32;
        let mut body: Vec<u8> = Vec::new();
        body.extend_from_slice(b"RIFF");
        body.extend_from_slice(&(36 + data_len).to_le_bytes());
        body.extend_from_slice(b"WAVE");
        body.extend_from_slice(b"fmt ");
        body.extend_from_slice(&16u32.to_le_bytes());
        body.extend_from_slice(&1u16.to_le_bytes());
        body.extend_from_slice(&1u16.to_le_bytes());
        body.extend_from_slice(&sr.to_le_bytes());
        body.extend_from_slice(&(sr * 2).to_le_bytes());
        body.extend_from_slice(&2u16.to_le_bytes());
        body.extend_from_slice(&16u16.to_le_bytes());
        body.extend_from_slice(b"data");
        body.extend_from_slice(&data_len.to_le_bytes());
        body.extend_from_slice(&pcm);
        body
    }

    /// A minimal HTTP/1.0 server that streams one WAV body. Returns the url; the listener
    /// thread exits when the process does. Local socket only - no network anywhere.
    fn serve_wav(secs: f64) -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind wav server");
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                let body = sine_wav(secs);
                let header = format!(
                    "HTTP/1.0 200 OK\r\nContent-Type: audio/wav\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&body);
                let _ = stream.flush();
            }
        });
        format!("http://127.0.0.1:{port}/stream")
    }

    /// A loopback HTTPS server for the TLS tests, its certificate made at test time.
    struct HttpsFake {
        /// `https://127.0.0.1:<port>/stream`.
        url: String,
        /// The PEM of the throwaway CA that signed the server's certificate.
        ca_file: PathBuf,
        /// Connections that ended before any request: a handshake the client broke
        /// off, or (GnuTLS checks the chain after the handshake) closed right after
        /// it. Proof the server was reached and the refusal was the client's.
        abandoned: Arc<AtomicUsize>,
        /// Requests answered with audio over a completed handshake.
        served: Arc<AtomicUsize>,
    }

    /// The per-test temp directory goes with the fake, so a failing assertion (which
    /// unwinds through this drop) leaves nothing behind in `/tmp` either.
    impl Drop for HttpsFake {
        fn drop(&mut self) {
            if let Some(dir) = self.ca_file.parent() {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    }

    /// Serve a WAV over TLS on `127.0.0.1` with a certificate for the names in `sans`
    /// signed by a fresh CA that no trust store holds. Nothing leaves the machine; the
    /// keys live in memory and the CA certificate (public) in a per-test temp file.
    fn serve_wav_https(secs: f64, tag: &str, sans: &[&str]) -> HttpsFake {
        use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair, KeyUsagePurpose};
        use std::io::{BufRead, BufReader, Write};

        let ca_key = KeyPair::generate().expect("ca key");
        let mut ca_params = CertificateParams::new(Vec::<String>::new()).expect("ca params");
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        ca_params.distinguished_name.push(DnType::CommonName, "hypodj test CA");
        ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let ca_cert = ca_params.self_signed(&ca_key).expect("self-sign the ca");
        let issuer = Issuer::new(ca_params, ca_key);

        let leaf_key = KeyPair::generate().expect("server key");
        let names: Vec<String> = sans.iter().map(|n| n.to_string()).collect();
        let mut leaf_params = CertificateParams::new(names).expect("server params");
        leaf_params.distinguished_name.push(DnType::CommonName, sans[0]);
        let leaf = leaf_params.signed_by(&leaf_key, &issuer).expect("sign the server certificate");

        let dir = std::env::temp_dir().join(format!("hypodj-tls-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("tls test dir");
        let ca_file = dir.join("ca.pem");
        if let Err(e) = std::fs::write(&ca_file, ca_cert.pem()) {
            let _ = std::fs::remove_dir_all(&dir);
            panic!("write the test ca: {e}");
        }

        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let key = rustls::pki_types::PrivateKeyDer::Pkcs8(leaf_key.serialize_der().into());
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("tls versions")
            .with_no_client_auth()
            .with_single_cert(vec![leaf.der().clone()], key)
            .expect("server tls config");
        let config = Arc::new(config);

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind https server");
        let port = listener.local_addr().unwrap().port();
        let abandoned = Arc::new(AtomicUsize::new(0));
        let served = Arc::new(AtomicUsize::new(0));
        let (abandoned_srv, served_srv) = (abandoned.clone(), served.clone());
        let body = Arc::new(sine_wav(secs));
        std::thread::spawn(move || {
            for tcp in listener.incoming() {
                let Ok(mut tcp) = tcp else { break };
                let config = config.clone();
                let (abandoned, served, body) = (abandoned_srv.clone(), served_srv.clone(), body.clone());
                std::thread::spawn(move || {
                    let mut conn = rustls::ServerConnection::new(config).expect("server conn");
                    while conn.is_handshaking() {
                        if conn.complete_io(&mut tcp).is_err() {
                            abandoned.fetch_add(1, Ordering::SeqCst);
                            return;
                        }
                    }
                    let mut tls = BufReader::new(rustls::StreamOwned::new(conn, tcp));
                    let mut line = String::new();
                    loop {
                        line.clear();
                        match tls.read_line(&mut line) {
                            Ok(0) | Err(_) => {
                                abandoned.fetch_add(1, Ordering::SeqCst);
                                return;
                            }
                            Ok(_) if line == "\r\n" => break,
                            Ok(_) => {}
                        }
                    }
                    served.fetch_add(1, Ordering::SeqCst);
                    let mut tls = tls.into_inner();
                    let header = format!(
                        "HTTP/1.0 200 OK\r\nContent-Type: audio/wav\r\nContent-Length: {}\r\n\r\n",
                        body.len()
                    );
                    let _ = tls.write_all(header.as_bytes());
                    let _ = tls.write_all(&body);
                    let _ = tls.flush();
                    tls.conn.send_close_notify();
                    let _ = tls.conn.complete_io(&mut tls.sock);
                });
            }
        });
        HttpsFake { url: format!("https://127.0.0.1:{port}/stream"), ca_file, abandoned, served }
    }

    /// Whether a deck loaded with `url` really plays it: `Some(true)` once playback is
    /// past half a second, `Some(false)` on the honest stop (an Eof and a Stopped)
    /// with no position ever past zero, `None` if neither arrives in time.
    async fn plays(player: &PlayerHandle, events: &mut mpsc::Receiver<PlayerEvent>, url: &str) -> Option<bool> {
        player
            .play_url(crate::handler::reconcile::test_key(), None, Some(QueueId(1)), url, false)
            .await
            .expect("play_url returns Ok (loadfile is premature)");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let (mut eof, mut stopped, mut heard) = (false, false, 0.0f64);
        while std::time::Instant::now() < deadline {
            match tokio::time::timeout(std::time::Duration::from_secs(1), events.recv()).await {
                Ok(Some(PlayerEvent::TimePos { pos, .. })) if pos > 0.5 => return Some(true),
                Ok(Some(PlayerEvent::TimePos { pos, .. })) => heard = heard.max(pos),
                Ok(Some(PlayerEvent::Eof { .. })) => eof = true,
                Ok(Some(PlayerEvent::StateChanged(PlayState::Stopped, ..))) => stopped = true,
                Ok(Some(_)) | Err(_) => {}
                Ok(None) => return None,
            }
            if eof && stopped {
                assert_eq!(heard, 0.0, "audio played ({heard}s) before the stop");
                return Some(false);
            }
        }
        None
    }

    // LIVE proof that https streams are authenticated. mpv's default is tls-verify=no,
    // under which FFmpeg skips the chain check and a stream URL's token and salt go to
    // whoever answers. A deck built exactly as the daemon builds it (system trust) must
    // REFUSE a certificate signed by a CA no trust store holds, and the server must see
    // the handshake abandoned (so the refusal was the certificate's, not a dead port).
    // Then, on the SAME server, a deck trusting that CA must play: the server was alive
    // and well-formed, and only trust differed. Silent: AudioOut::Null throughout.
    // Ignored by default (needs a real libmpv runtime, absent in the Nix sandbox); run:
    //   cargo test -p hypodj-core -- --ignored live_https
    #[test]
    #[ignore = "needs a real libmpv runtime; proves https certificate verification"]
    fn live_https_untrusted_certificate_is_refused_by_default() {
        let fake = serve_wav_https(5.0, "refused", &["127.0.0.1"]);
        let rt = tokio::runtime::Runtime::new().expect("tokio rt");
        rt.block_on(async {
            let (player, mut events) = MpvPlayer::spawn(AudioOut::Null);
            let outcome = plays(&player, &mut events, &fake.url).await;
            assert_eq!(outcome, Some(false), "an untrusted certificate ends the load honestly, never plays");
            assert_eq!(fake.served.load(Ordering::SeqCst), 0, "no request crossed an unverified handshake");
            // The server thread counts the hang-up a moment after the client's stop.
            let seen = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while fake.abandoned.load(Ordering::SeqCst) == 0 && std::time::Instant::now() < seen {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            assert!(fake.abandoned.load(Ordering::SeqCst) >= 1, "the server was reached and the client hung up");

            let (trusting, mut trusting_events) = MpvPlayer::spawn_trusting(AudioOut::Null, fake.ca_file.clone());
            let outcome = plays(&trusting, &mut trusting_events, &fake.url).await;
            assert_eq!(outcome, Some(true), "the same server plays once its CA is trusted");
        });
    }

    // LIVE proof of the positive path on its own: a deck whose CA bundle is the one
    // that signed the server's certificate (the role `SSL_CERT_FILE` or the system
    // bundle plays in the daemon) completes the handshake and plays real audio.
    #[test]
    #[ignore = "needs a real libmpv runtime; proves a trusted CA bundle is honoured"]
    fn live_https_certificate_from_trusted_ca_file_plays() {
        let fake = serve_wav_https(5.0, "trusted", &["127.0.0.1"]);
        let rt = tokio::runtime::Runtime::new().expect("tokio rt");
        rt.block_on(async {
            let (player, mut events) = MpvPlayer::spawn_trusting(AudioOut::Null, fake.ca_file.clone());
            let outcome = plays(&player, &mut events, &fake.url).await;
            assert_eq!(outcome, Some(true), "a certificate from the trusted CA plays");
            assert!(fake.served.load(Ordering::SeqCst) >= 1, "the request crossed a verified handshake");
            assert_eq!(fake.abandoned.load(Ordering::SeqCst), 0, "no connection was abandoned");
        });
    }

    // LIVE proof that the NAME is checked, not only the chain: a certificate from the
    // trusted CA that names `localhost` alone, served at `127.0.0.1`, must be refused by
    // a deck trusting that CA. A chain-only check would play it, and then any
    // certificate the CA ever issued would vouch for any server.
    #[test]
    #[ignore = "needs a real libmpv runtime; proves the certificate's name is checked"]
    fn live_https_trusted_certificate_for_another_name_is_refused() {
        let fake = serve_wav_https(5.0, "wrongname", &["localhost"]);
        let rt = tokio::runtime::Runtime::new().expect("tokio rt");
        rt.block_on(async {
            let (player, mut events) = MpvPlayer::spawn_trusting(AudioOut::Null, fake.ca_file.clone());
            let outcome = plays(&player, &mut events, &fake.url).await;
            assert_eq!(outcome, Some(false), "a trusted certificate for another name ends the load, never plays");
            assert_eq!(fake.served.load(Ordering::SeqCst), 0, "no request crossed a mismatched handshake");
            let seen = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while fake.abandoned.load(Ordering::SeqCst) == 0 && std::time::Instant::now() < seen {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            assert!(fake.abandoned.load(Ordering::SeqCst) >= 1, "the server was reached and the client hung up");
        });
    }

    /// THE proof no headless test can reach, and the one the whole design is built around:
    /// a real bounded dump returns real audio, and the instant the next load lands the same
    /// call must FAIL rather than hand back a named zero-byte file.
    ///
    /// A `let Some(..) = handler_with_null_player()` test provably cannot prove an mpv path
    /// - that class shipped a live-broken favorite route and an audible skip-EOF bleed - so
    /// this exists and the integrate gate runs it:
    ///   cargo test -p hypodj-core -- --ignored live_bounded_dump
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a real libmpv runtime + a local socket; run from the devshell"]
    async fn live_bounded_dump_returns_audio_and_refuses_after_a_reload() {
        let url = serve_wav(120.0);
        let dir = std::env::temp_dir().join(format!("hypodj-livedump-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create the live dump dir");

        // AudioOut::Null, always: a live proof must leave no sound in the human's room.
        let (player, mut events) = MpvPlayer::spawn(AudioOut::Null);
        player.play_url(crate::handler::reconcile::test_key(), None, Some(QueueId(1)), &url, false).await.expect("load");

        // Wait for real playback to pass the window we intend to ask for. Wall clock here
        // is not a scheduling decision, it is waiting for a physical process; the
        // fake-clock rule governs LOGIC, and there is none in this loop.
        let mut pos = 0.0f64;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while pos < 20.0 && std::time::Instant::now() < deadline {
            if let Some(PlayerEvent::TimePos { pos: p, .. }) = events.recv().await {
                pos = p;
            }
        }
        assert!(pos >= 20.0, "the live stream never reached 20s (got {pos})");

        let first = dir.join("first.mkv");
        let out = player
            .dump_cache(15.0, 0.0, 1200.0, crate::tape::TAPE_MIN_SECS, &first)
            .await
            .expect("a bounded dump off a filled cache must succeed");
        assert!(out.bytes > 0, "a dump that returns Ok must have written bytes");
        assert_eq!(std::fs::metadata(&first).unwrap().len(), out.bytes);
        assert!(out.end - out.start >= crate::tape::TAPE_MIN_SECS);
        assert!(out.pos_at_dump.is_finite());

        // LAYER 2, and the exact-12 constraint, when the daemon's own ffmpeg is reachable.
        // NOTE the binaries are invoked BY RESOLVED PATH here, not through
        // `tape::probe_secs`: in the daemon they arrive on the wrapper's PATH, but the
        // devshell has no ffmpeg at all, so a test calling the bare name would fail for an
        // environmental reason and look like a defect.
        match (find_ffbin("ffprobe"), find_ffbin("ffmpeg")) {
            (Some(ffprobe), Some(ffmpeg)) => {
                let probe_out = std::process::Command::new(&ffprobe)
                    .args(["-v", "error", "-show_entries", "format=duration", "-of", "default=nw=1:nk=1"])
                    .arg(&first)
                    .output()
                    .expect("run ffprobe");
                assert!(probe_out.status.success(), "the dump must probe as real audio");
                let probed: f64 = String::from_utf8_lossy(&probe_out.stdout)
                    .trim()
                    .parse()
                    .expect("a parseable duration");
                assert!(
                    (probed - (out.end - out.start)).abs() < 2.0,
                    "probed {probed} vs requested {}",
                    out.end - out.start
                );
                // EXACTLY 12.000s, enforced as a byte count. Anything else silently
                // re-anchors every future Shazam offset by (duration - 12) / 2.
                let wav = dir.join("exact.wav");
                let off = crate::recognize::sample_offset(probed);
                let ok = std::process::Command::new(&ffmpeg)
                    .args(["-nostdin", "-loglevel", "error", "-y", "-i"])
                    .arg(&first)
                    .args([
                        "-ss", &format!("{off:.3}"), "-t", "12.000", "-ac", "1", "-ar", "16000",
                        "-fflags", "+bitexact", "-flags", "+bitexact", "-f", "wav",
                    ])
                    .arg(&wav)
                    .status()
                    .map(|s| s.success())
                    .unwrap_or(false);
                assert!(ok, "the exact cut must succeed on a local dump");
                assert_eq!(
                    std::fs::metadata(&wav).unwrap().len(),
                    crate::recognize::SONGREC_WAV_BYTES,
                    "the sample must be byte-exactly 12.000s of mono 16k PCM"
                );
            }
            _ => eprintln!(
                "SKIPPING the ffprobe/ffmpeg half: they come from the daemon's nix wrapper and are not reachable here"
            ),
        }

        // THE MEASURED VOLATILITY. Loading the next entry replaces the deck's history,
        // which once destroyed 110s of it while the dump still returned success and wrote
        // a zero-byte file. The shipped path must FAIL here.
        let url2 = serve_wav(120.0);
        player.play_url(crate::handler::reconcile::test_key(), None, Some(QueueId(2)), &url2, false).await.expect("load next");
        let second = dir.join("second.mkv");
        let after = player
            .dump_cache(15.0, 0.0, 1200.0, crate::tape::TAPE_MIN_SECS, &second)
            .await;
        assert!(
            after.is_err(),
            "a dump straight after a warm switch must refuse, never hand back a named empty file: {after:?}"
        );
        assert!(
            !second.exists() || std::fs::metadata(&second).unwrap().len() > 0,
            "no zero-byte file may survive with a name"
        );

        let _ = player.stop().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── LIVE continuation-warm proofs (slice 2), #[ignore] (need real libmpv) ──

    // LOAD-BEARING EMPIRICAL PROBE: does mpv `prefetch-playlist=yes` actually PRE-CONNECT
    // an http stream at loadfile-append time, or merely QUEUE the URL and connect at the
    // advance? A tiny local HTTP server logs each accept() timestamp and injects an ~800ms
    // delay before responding. We play a short finite local WAV, then PrefetchContinuation
    // the http station well before the finite file's EOF. If an accept lands near the
    // prefetch, mpv PRE-CONNECTS (warming buys the gapless win); if the accept only lands
    // at the finite file's natural EOF, prefetch merely QUEUES and warming is a NON-
    // improvement -> the feature HONESTLY degrades to the slice-1 cold-start. The test
    // PRINTS the decisive timing; run and read it to record the finding:
    //   cargo test -p hypodj-core -- --ignored live_continuation_prefetch_preconnect_probe
    #[test]
    #[ignore = "needs a real libmpv runtime + a local socket; run manually to answer the pre-connect question"]
    fn live_continuation_prefetch_preconnect_probe() {
        use std::io::{Read, Write};
        use std::sync::{Arc, Mutex};
        use std::time::Instant;

        let dir = std::env::temp_dir();
        let cur = dir.join("hypodj_cont_probe_cur.wav");
        write_tone_wav(&cur, 220.0, 4.0);

        // A minimal HTTP/1.0 server streaming a long WAV, logging accept timestamps and
        // injecting a delay before the response so a pre-connect is temporally distinct.
        let accepts: Arc<Mutex<Vec<Instant>>> = Arc::new(Mutex::new(Vec::new()));
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind probe server");
        let port = listener.local_addr().unwrap().port();
        let accepts_srv = accepts.clone();
        let t_start = Instant::now();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                accepts_srv.lock().unwrap().push(Instant::now());
                // Drain the request line(s) so mpv's GET completes.
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                // Injected latency before we respond at all.
                std::thread::sleep(std::time::Duration::from_millis(800));
                // A big WAV body so mpv keeps reading (the station "plays").
                let mut body: Vec<u8> = Vec::new();
                {
                    let sr = 44100u32;
                    let n = (sr as f64 * 30.0) as usize;
                    let mut pcm: Vec<u8> = Vec::with_capacity(n * 2);
                    for i in 0..n {
                        let t = i as f64 / sr as f64;
                        let s = (2.0 * std::f64::consts::PI * 660.0 * t).sin() * 0.5;
                        pcm.extend_from_slice(&((s * i16::MAX as f64) as i16).to_le_bytes());
                    }
                    let data_len = pcm.len() as u32;
                    body.extend_from_slice(b"RIFF");
                    body.extend_from_slice(&(36 + data_len).to_le_bytes());
                    body.extend_from_slice(b"WAVE");
                    body.extend_from_slice(b"fmt ");
                    body.extend_from_slice(&16u32.to_le_bytes());
                    body.extend_from_slice(&1u16.to_le_bytes());
                    body.extend_from_slice(&1u16.to_le_bytes());
                    body.extend_from_slice(&sr.to_le_bytes());
                    body.extend_from_slice(&(sr * 2).to_le_bytes());
                    body.extend_from_slice(&2u16.to_le_bytes());
                    body.extend_from_slice(&16u16.to_le_bytes());
                    body.extend_from_slice(b"data");
                    body.extend_from_slice(&data_len.to_le_bytes());
                    body.extend_from_slice(&pcm);
                }
                let header = format!(
                    "HTTP/1.0 200 OK\r\nContent-Type: audio/wav\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&body);
                let _ = stream.flush();
            }
        });

        let station_url = format!("http://127.0.0.1:{port}/stream");
        let rt = tokio::runtime::Runtime::new().expect("tokio rt");
        rt.block_on(async {
            let (player, mut events) = MpvPlayer::spawn(AudioOut::Null);
            player
                .play_url(crate::handler::reconcile::test_key(), Some(SongId("cur".into())), Some(QueueId(1)), &cur.to_string_lossy(), false)
                .await
                .expect("play the finite current");
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;

            // WARM the station well before the finite file's ~4s EOF.
            let t_prefetch = t_start.elapsed();
            player
                .prefetch_continuation(&station_url, QueueId(2), None, false)
                .await
                .expect("prefetch the continuation station");

            // Observe until the finite file's natural EOF drives the auto-advance handoff.
            let mut landed = false;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(12);
            while std::time::Instant::now() < deadline && !landed {
                match tokio::time::timeout(std::time::Duration::from_millis(500), events.recv()).await {
                    Ok(Some(PlayerEvent::Eof { continuation_landed, .. })) if continuation_landed => {
                        landed = true;
                    }
                    Ok(Some(_)) => {}
                    Ok(None) => break,
                    Err(_) => {}
                }
            }

            let accepts = accepts.lock().unwrap().clone();
            eprintln!("prefetch issued at ~{t_prefetch:?} after start");
            for (i, a) in accepts.iter().enumerate() {
                eprintln!("  accept[{i}] at ~{:?} after start", a.duration_since(t_start));
            }
            // DECISIVE: an accept close to the prefetch time (well before the ~4s EOF) means
            // mpv PRE-CONNECTS -> warming is load-bearing-useful. An accept only near ~4s
            // means prefetch merely QUEUES -> warming is a NON-improvement (degrade to
            // slice-1). This assert only proves the handoff happened; READ the printed
            // timings to record which world we are in.
            assert!(landed, "the warmed station auto-advanced and was attributed (continuation_landed)");
            assert!(!accepts.is_empty(), "the station was connected at least once");
        });

        let _ = std::fs::remove_file(&cur);
    }

    // The gapless handoff over the REAL actor with two local files: the finite current
    // reaches its natural EOF, mpv auto-advances into the warmed "station", and the actor
    // ATTRIBUTES it - emitting the finishing track's Eof with continuation_landed=true and
    // repointing its latch onto the station qid, then StateChanged(Playing, None, station).
    //   cargo test -p hypodj-core -- --ignored live_continuation_warm_gapless_handoff_attributes
    #[test]
    #[ignore = "needs a real libmpv runtime; run manually to confirm the gapless attribution"]
    fn live_continuation_warm_gapless_handoff_attributes() {
        let dir = std::env::temp_dir();
        let cur = dir.join("hypodj_cont_cur.wav");
        let station = dir.join("hypodj_cont_station.wav");
        write_tone_wav(&cur, 220.0, 1.5); // short so it EOFs quickly
        write_tone_wav(&station, 660.0, 8.0);

        let rt = tokio::runtime::Runtime::new().expect("tokio rt");
        rt.block_on(async {
            let (player, mut events) = MpvPlayer::spawn(AudioOut::Null);
            player
                .play_url(crate::handler::reconcile::test_key(), Some(SongId("cur".into())), Some(QueueId(1)), &cur.to_string_lossy(), false)
                .await
                .expect("play the finite current");
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            // Warm the station behind it (keep-open=no, so mpv auto-advances at EOF).
            player
                .prefetch_continuation(&station.to_string_lossy(), QueueId(2), None, false)
                .await
                .expect("warm the station");

            // Within a window, the finite file EOFs and the actor attributes the handoff:
            // a landed Eof for the finishing entry AND a Playing edge for the station qid.
            let mut saw_landed = false;
            let mut saw_station_playing = false;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while std::time::Instant::now() < deadline && !(saw_landed && saw_station_playing) {
                match tokio::time::timeout(std::time::Duration::from_millis(500), events.recv()).await {
                    Ok(Some(PlayerEvent::Eof { queue_id, continuation_landed, .. })) => {
                        if continuation_landed {
                            assert_eq!(queue_id, Some(QueueId(1)), "the landed Eof names the FINISHING entry");
                            saw_landed = true;
                        }
                    }
                    Ok(Some(PlayerEvent::StateChanged(PlayState::Playing, song, qid))) => {
                        if qid == Some(QueueId(2)) {
                            assert_eq!(song, None, "the station is id-less (never scrobbled)");
                            saw_station_playing = true;
                        }
                    }
                    Ok(Some(_)) => {}
                    Ok(None) => break,
                    Err(_) => {}
                }
            }
            assert!(saw_landed, "the finishing track's Eof carried continuation_landed=true");
            assert!(saw_station_playing, "the station surfaced a Playing edge under its own qid");
            assert_eq!(player.state(), PlayState::Playing, "the deck keeps playing across the gapless handoff");
        });

        let _ = std::fs::remove_file(&cur);
        let _ = std::fs::remove_file(&station);
    }

    // A DEAD warmed station still reaches the honest LOUD stop: the finite current EOFs and
    // mpv auto-advances into the (dead) warmed url; the actor attributes the landed handoff
    // (WarmKind -> None, current_qid -> station), then the station's open failure hits the
    // unchanged is_active_load_failure gate -> a single honest stop. No phantom-play, no
    // retry loop. Port 1 (privileged) is refused fast.
    //   cargo test -p hypodj-core -- --ignored live_continuation_warm_dead_station_honest_stop
    #[test]
    #[ignore = "needs a real libmpv runtime; run manually to confirm the dead-station honest stop"]
    fn live_continuation_warm_dead_station_honest_stop() {
        let dir = std::env::temp_dir();
        let cur = dir.join("hypodj_cont_dead_cur.wav");
        write_tone_wav(&cur, 220.0, 1.5);
        let dead = "http://127.0.0.1:1/dead-station";

        let rt = tokio::runtime::Runtime::new().expect("tokio rt");
        rt.block_on(async {
            let (player, mut events) = MpvPlayer::spawn(AudioOut::Null);
            player
                .play_url(crate::handler::reconcile::test_key(), Some(SongId("cur".into())), Some(QueueId(1)), &cur.to_string_lossy(), false)
                .await
                .expect("play the finite current");
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            player
                .prefetch_continuation(dead, QueueId(2), None, false)
                .await
                .expect("warm the (dead) station");

            // The finite file EOFs, mpv auto-advances into the dead station, and its open
            // failure converges on the honest stop: a StateChanged(Stopped) and the watch
            // settling to Stopped. Never a wedge, never a retry loop.
            let mut saw_stopped = false;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
            while std::time::Instant::now() < deadline && !saw_stopped {
                match tokio::time::timeout(std::time::Duration::from_millis(500), events.recv()).await {
                    Ok(Some(PlayerEvent::StateChanged(PlayState::Stopped, ..))) => saw_stopped = true,
                    Ok(Some(_)) => {}
                    Ok(None) => break,
                    Err(_) => {}
                }
            }
            assert!(saw_stopped, "a dead warmed station reaches the honest StateChanged(Stopped)");
            assert_eq!(
                player.state(),
                PlayState::Stopped,
                "the watch settles to Stopped so MPD reports stop, never a phantom play over silence"
            );
        });

        let _ = std::fs::remove_file(&cur);
    }

    // ── LIVE offline-store proofs (the suspect signal), #[ignore] ────────────
    //
    // What no unit test can prove: that mpv really plays a STORED LOCAL PATH to a
    // natural end without flagging it, and that a local file replaced with garbage
    // surfaces where the design says it does. Both need a real libmpv runtime, absent
    // in the link-isolated Nix build sandbox - hence #[ignore].

    // A stored local file plays to its NATURAL EOF, and the Eof reports
    // `was_local: true, errored: false`. The negative half matters most: a healthy
    // local track must NEVER trip the suspect signal, or the reconciler would
    // re-download the whole mirror one track at a time.
    //   cargo test -p hypodj-core -- --ignored live_local_file_eof_is_never_errored
    #[test]
    #[ignore = "needs a real libmpv runtime; run manually to confirm a healthy local play"]
    fn live_local_file_eof_is_never_errored() {
        let dir = std::env::temp_dir();
        let good = dir.join("hypodj_store_good.wav");
        // Short: the point is reaching the natural end quickly.
        write_tone_wav(&good, 330.0, 1.0);

        let rt = tokio::runtime::Runtime::new().expect("tokio rt");
        rt.block_on(async {
            let (player, mut events) = MpvPlayer::spawn(AudioOut::Null);
            player
                .play_url(crate::handler::reconcile::test_key(), 
                    Some(SongId("good".into())),
                    Some(QueueId(1)),
                    &good.to_string_lossy(),
                    // Resolved from the offline store, exactly as `resolve_play` does.
                    true,
                )
                .await
                .expect("play the stored local path");

            let mut eof: Option<(bool, bool)> = None;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
            while std::time::Instant::now() < deadline && eof.is_none() {
                match tokio::time::timeout(std::time::Duration::from_millis(500), events.recv()).await {
                    Ok(Some(PlayerEvent::Eof { queue_id, errored, was_local, .. })) => {
                        assert_eq!(queue_id, Some(QueueId(1)), "the Eof names the latched entry");
                        eof = Some((errored, was_local));
                    }
                    Ok(Some(_)) => {}
                    Ok(None) => break,
                    Err(_) => {}
                }
            }
            assert_eq!(
                eof,
                Some((false, true)),
                "a healthy stored file ends naturally: local, NOT errored"
            );
        });

        let _ = std::fs::remove_file(&good);
    }

    // THE ROUTE THAT ACTUALLY CARRIES THE SUSPECT SIGNAL: a local file replaced with
    // garbage of the SAME LENGTH (so the store's stat still accepts it and playback is
    // still offered the path) cannot be opened by mpv - and because loadfile's Ok is
    // premature that failure never becomes an EndFile(Error); it surfaces as a
    // TOP-LEVEL wait_event error (is_active_load_failure). This pins that the
    // top-level route emits an Eof carrying BOTH errored and was_local, which is the
    // entire input to the handler's suspect hook.
    //   cargo test -p hypodj-core -- --ignored live_corrupt_local_file_emits_an_errored_eof
    #[test]
    #[ignore = "needs a real libmpv runtime; run manually to confirm the corrupt-local suspect signal"]
    fn live_corrupt_local_file_emits_an_errored_eof() {
        let dir = std::env::temp_dir();
        let rotten = dir.join("hypodj_store_rotten.wav");
        // Same-length garbage is the realistic case: the length gate cannot see it, so
        // only playback can.
        write_tone_wav(&rotten, 330.0, 1.0);
        let len = std::fs::metadata(&rotten).expect("size").len() as usize;
        std::fs::write(&rotten, vec![0xA5u8; len]).expect("overwrite with garbage");

        let rt = tokio::runtime::Runtime::new().expect("tokio rt");
        rt.block_on(async {
            let (player, mut events) = MpvPlayer::spawn(AudioOut::Null);
            // loadfile Ok is PREMATURE: this succeeds even though nothing is playable.
            player
                .play_url(crate::handler::reconcile::test_key(), 
                    Some(SongId("rotten".into())),
                    Some(QueueId(7)),
                    &rotten.to_string_lossy(),
                    true,
                )
                .await
                .expect("play_url returns Ok (loadfile is premature) for garbage bytes");

            let mut eof: Option<(Option<SongId>, bool, bool)> = None;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
            while std::time::Instant::now() < deadline && eof.is_none() {
                match tokio::time::timeout(std::time::Duration::from_millis(500), events.recv()).await {
                    Ok(Some(PlayerEvent::Eof { song, queue_id, errored, was_local, .. })) => {
                        assert_eq!(queue_id, Some(QueueId(7)), "the Eof names the latched entry");
                        eof = Some((song, errored, was_local));
                    }
                    Ok(Some(_)) => {}
                    Ok(None) => break,
                    Err(_) => {}
                }
            }
            assert_eq!(
                eof,
                Some((Some(SongId("rotten".into())), true, true)),
                "corrupt LOCAL bytes emit an ERRORED Eof keyed on the entry's own song id"
            );
            assert_eq!(
                player.state(),
                PlayState::Stopped,
                "and the deck stops honestly rather than wedging in a phantom play"
            );
        });

        let _ = std::fs::remove_file(&rotten);
    }

    // THE EMPIRICAL CLAIM the transport gate rests on, which only a real libmpv can
    // settle: mpv's `pause` property belongs to the CORE, so setting it over an IDLE
    // core (nothing loaded) SUCCEEDS. The actor therefore cannot read a play state off
    // that success - it published Playing and MPD/MPRIS reported playback over silence.
    // The positive half is here too, on the same real core: with a track loaded the
    // pause/resume pair still publishes exactly as before. Silent throughout
    // (AudioOut::Null).
    //   cargo test -p hypodj-core -- --ignored live_mpv_transport_over_an_idle_core
    #[test]
    #[ignore = "needs a real libmpv runtime; run manually to confirm the idle-core transport gate"]
    fn live_mpv_transport_over_an_idle_core_publishes_no_play_state() {
        let dir = std::env::temp_dir();
        let tone = dir.join("hypodj_idle_core_transport.wav");
        // Long enough that the pause/resume pair lands well before its natural end.
        write_tone_wav(&tone, 220.0, 10.0);

        let rt = tokio::runtime::Runtime::new().expect("tokio rt");
        rt.block_on(async {
            let (player, _events) = MpvPlayer::spawn(AudioOut::Null);
            assert_eq!(player.state(), PlayState::Stopped, "a fresh core holds nothing");

            // THE PREMISE: both property writes SUCCEED over an idle core...
            player.resume().await.expect("mpv accepts pause=false with nothing loaded");
            assert_eq!(
                player.state(),
                PlayState::Stopped,
                "...and an un-paused idle core is still silence, so no Playing is published"
            );
            player.pause().await.expect("mpv accepts pause=true with nothing loaded");
            assert_eq!(player.state(), PlayState::Stopped, "nor any Paused");

            // With a real track loaded, the pair publishes exactly as before.
            player
                .play_url(crate::handler::reconcile::test_key(), Some(SongId("tone".into())), Some(QueueId(1)), &tone.to_string_lossy(), true)
                .await
                .expect("play the local tone");
            assert_eq!(player.state(), PlayState::Playing);
            player.pause().await.expect("pause a loaded track");
            assert_eq!(player.state(), PlayState::Paused, "a real pause still lands");
            player.resume().await.expect("resume a loaded track");
            assert_eq!(player.state(), PlayState::Playing, "and a real resume still plays");

            // And once the core drops the entry, the pair goes quiet again - the exact
            // state the handler's nothing-loaded terminal reads.
            player.stop().await.expect("stop");
            player.resume().await.expect("resume over the emptied core");
            assert_eq!(player.state(), PlayState::Stopped, "no phantom Playing over silence");
        });

        let _ = std::fs::remove_file(&tone);
    }
}
