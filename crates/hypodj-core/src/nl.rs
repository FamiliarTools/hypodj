//! PURE, model-free natural-language translator SEAM (P3).
//!
//! TRUST BOUNDARY (mirrors [`crate::plan`]'s "identities, not indices"): this
//! module defines ONLY the injected trait + its context/error/outcome types. It
//! holds ZERO model dependency and references only [`RawPlan`] / [`SongId`]. The
//! concrete translators live in the OPTIONAL `hypodj-nl` crate; the daemon injects
//! one into the handler. A translator can NEVER arm a plan: it only EMITS a
//! [`RawPlan`], which the existing P2 [`crate::plan::validate`] gates, and which
//! the handler echoes back for an explicit human confirm before `plan_add`.
//!
//! The model never touches a `QueueId`/`AlbumId`/`Instant`: those stay symbolic in
//! [`RawPlan`]'s raw trigger and are resolved by `validate()` at confirm time
//! against the LIVE snapshot.

use crate::model::SongId;
use crate::plan::RawPlan;

/// The disambiguation context a translator needs to turn a relative utterance
/// ("the 3rd track", "more like this", "at 7") into a raw plan. Built from the
/// LIVE queue snapshot by the handler at translate time; carries owned data only
/// (no borrow of handler state), so a translator can run under `spawn_blocking`.
pub struct NlContext {
    /// The current track's library song id, for `Selector::Calmer`/`Similar`.
    /// `None` when stopped or on a raw stream.
    pub current: Option<SongId>,
    /// The monotonic base (unused by the rules grammar today; carried for parity
    /// with the P2 clock discipline so a future translator never invents a clock).
    pub now: tokio::time::Instant,
    /// The civil (wall-clock) instant, for `WallClock` resolution in the rules.
    pub now_civil: chrono::DateTime<chrono::Utc>,
    /// The daemon-configured local zone offset: "at 7" -> next local 07:00 -> UTC.
    ///
    /// ADAPTATION: a fixed offset (from `chrono`, already a dep) rather than a
    /// `chrono_tz::Tz`, so the default build pulls no extra crate and stays
    /// offline-buildable. A fixed offset is exactly what the wake civil->UTC
    /// reduction needs; a full IANA zone (DST transitions) is a P4 refinement.
    pub tz: chrono::FixedOffset,
    /// The live queue length, for "the last track" and bounds echoes.
    pub queue_len: usize,
    /// The live queue's rows (title + artist credit), so an artist named in a
    /// curation ("no Daft Punk") is checked against the credits the queue actually
    /// carries, with the SAME predicate the remove will run
    /// ([`crate::plan::curate_matches`]), instead of reading any token as a name.
    pub queue_rows: Vec<crate::plan::RowMeta>,
    /// The library's artist names (Subsonic `getArtists`, served from the
    /// handler's artist cache), so "no Daft Punk" holds an exclusion even when no
    /// queued row credits them yet. Empty when the library is unreachable; then
    /// only the queue credits qualify.
    pub library_artists: Vec<String>,
}

/// A cheap trust signal surfaced in the echo ("via rules" / "via local model").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NlSource {
    Rules,
    Llm,
}

/// A successful translation. `> 1` plan is an ORDERED same-instant batch (e.g. a
/// wake: enqueue then fade-in sharing one resolved deadline), armed in order.
#[derive(Clone, Debug)]
pub struct NlHit {
    pub plans: Vec<RawPlan>,
    pub source: NlSource,
    /// Set when the utterance names one of the daemon's single-instance FEATURES
    /// rather than a one-off plan. The handler then ignores the plan's action and
    /// arms the feature itself through its own singleton path (the one the direct
    /// `sleep` / `winddown` commands use), keeping only the plan's trigger - so an
    /// NL sleep supersedes the armed one and `sleep` status sees it.
    pub session: Option<NlSession>,
}

/// A single-instance daemon feature an utterance can name (see [`NlHit::session`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NlSession {
    /// The sleep timer: fade out and stop.
    Sleep,
    /// The wind-down: a long fade to the non-silence floor.
    WindDown,
}

/// Why a translation failed. Distinguishes a fall-through miss from a real,
/// specific fail so the hybrid orchestrator knows whether to try the next stage.
#[derive(Clone, Debug, thiserror::Error, PartialEq)]
pub enum NlError {
    /// Not recognized at all: fall through Rules -> Llm -> loud ACK.
    #[error("not understood")]
    NotUnderstood,
    /// Parsed but under-determined; a real, specific fail (do NOT fall through).
    #[error("ambiguous: {0}")]
    Ambiguous(String),
    /// Parsed but nothing to act on (e.g. "more like this" with nothing playing).
    #[error("nothing to act on: {0}")]
    Unresolvable(String),
    /// No translator injected / model file missing.
    #[error("nl translator not available")]
    NotAvailable,
    /// The rules missed and the model that would answer is still loading (an
    /// idle eviction or a first-ever pack takes longer than one ask may wait).
    /// The load carries on after the ask gives up, so asking again shortly is
    /// answered by the model. Not a miss: the honest answer is "later", and
    /// folding it into NotUnderstood would tell him his words were the problem.
    #[error("the language model is waking up; ask again in a minute")]
    Warming,
}

/// A READ-side request: a question that returns information NOW instead of a
/// plan to arm. A query has no side effect, so it skips echo-before-arm entirely
/// (there is nothing to confirm); the handler answers it immediately with an
/// `nl_answer` pair and NO `nl_token`. Anything that mutates stays a [`RawPlan`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NlQuery {
    /// "what is favorited?" / "list my favorites": the starred songs.
    Favorites,
    /// "is this favorited?" / "is the current song starred?": yes/no for current.
    IsCurrentFavorited,
    /// "what's offline?" / "what can I play offline?" / "what is downloaded?": the
    /// albums the offline mirror holds right now, the same rows as `store albums`.
    Offline,
    /// "cancel the sleep timer" / "cancel wind down": disarm that feature through
    /// the same path as `sleep off` / `winddown off`. Answered immediately like a
    /// question (no plan, no token): it can only take away a pending timer, never
    /// arm one.
    CancelSession(NlSession),
}

/// The injected NL seam. SYNC + `Send + Sync` so the daemon can run it under
/// `spawn_blocking` (a local model can take hundreds of ms): hypodj-core needs no
/// model dep and no `std` Mutex is ever held across an await.
pub trait Translator: Send + Sync {
    fn translate(&self, utterance: &str, ctx: &NlContext) -> Result<NlHit, NlError>;

    /// Recognize a READ-side question (see [`NlQuery`]). Checked BEFORE
    /// [`Translator::translate`]; `None` (the default) means "not a question I
    /// know", and the utterance proceeds to the action path.
    fn query(&self, _utterance: &str) -> Option<NlQuery> {
        None
    }
}
