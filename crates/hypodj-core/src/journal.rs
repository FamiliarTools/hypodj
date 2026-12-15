//! The UNDO JOURNAL: what an [`Action`] did, in the daemon's own words, and the
//! world it did it to.
//!
//! ## Why this exists
//!
//! The agent surface (`plan add ... origin mcp:<sess>`) is NOT bounded by
//! permission - the MPD socket is unauthenticated, so a pre-act gate on it is
//! theatre. What IS buyable is RETRACTABILITY: every [`Action`] execution records
//! the world it replaced plus the REAL [`PlanOutcome::render`] text, so the
//! human's decision moves from "may it?" (before, in a box, mid-turn) to "keep
//! it?" (after, in the app he is already looking at, one keypress from undo).
//!
//! This module holds the DATA and the ring; the restoration primitive itself
//! (`HypodjHandler::install_snapshot`) lives with the state it puts back.
//!
//! ## What a no-op must never do
//!
//! The ring of 32 is small on purpose (it is a scrollback, not a database), so an
//! action that changed NOTHING must not consume a slot - and, more importantly,
//! must never become the TOP undoable entry, because `undo` with no argument
//! retracts the top and a no-op sitting there would answer "nothing happened" to a
//! human asking for his queue back. [`changed_anything`] is that test, and it
//! reads the REAL outcome (`added 0` is a no-op no matter what was asked for),
//! backstopped at the call site by a world-key comparison so a PARTIALLY applied
//! failure - a multi-track enqueue that errored after the third append - is still
//! journaled.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::Mutex;

use tokio::time::Instant;

use crate::handler::{PlanOutcome, QueueItem, EFFECT_ALLOW_NONE, EFFECT_MODE_ALREADY, EFFECT_NOTHING};
use crate::plan::Action;
use crate::player::PlayState;

/// How many entries the ring keeps. A scrollback, not a database: the natural
/// lifetime of an undo is "until something else touches the world" (see
/// [`WorldKey`]), so entries go stale long before they are evicted. Small also
/// bounds the cost of the honest part - each undoable entry owns a CLONE of the
/// whole queue.
pub(crate) const RING_CAP: usize = 32;

/// The four MPD playback mode flags, as one comparable value. Captured in the
/// [`Snapshot`] so an [`Action::SetMode`] is retractable like any other edit, and
/// carried in the [`WorldKey`] so a human mode toggle between act and undo is
/// drift (it bumps no version, so nothing else would see it).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Modes {
    pub(crate) random: bool,
    pub(crate) repeat: bool,
    pub(crate) single: bool,
    pub(crate) consume: bool,
}

impl Modes {
    /// These flags with `action`'s own mode write applied - what the action ALONE
    /// leaves behind. Every other action leaves the flags exactly as found.
    pub(crate) fn after(self, action: &Action) -> Self {
        use crate::plan::PlayMode;
        let mut m = self;
        if let Action::SetMode { mode, on } = action {
            match mode {
                PlayMode::Random => m.random = *on,
                PlayMode::Repeat => m.repeat = *on,
                PlayMode::Single => m.single = *on,
                PlayMode::Consume => m.consume = *on,
            }
        }
        m
    }
}

/// The world an [`Action`] replaced: enough to put it back row for row.
///
/// The queue is cloned WHOLE (rows carry their stable qids, so a restore is
/// identity-preserving - the ids ncmpcpp and dj-gui hold stay valid) rather than
/// stored as a diff: a diff would have to be INVERTED per action variant, and
/// every new variant would silently get a wrong inverse. A clone cannot be wrong.
#[derive(Clone)]
pub(crate) struct Snapshot {
    /// The queue rows, in order, with their ids.
    pub(crate) queue: Vec<QueueItem>,
    /// `State::next_id` at capture. Restored as a MAX (never rolled back), so an id
    /// minted after the snapshot can never be re-issued to a different song.
    pub(crate) next_qid: u64,
    /// The index of the current row, if any.
    pub(crate) current: Option<usize>,
    /// The playhead position of the current row, off the live elapsed atomic.
    pub(crate) elapsed_ms: u64,
    /// The REPORTED play state (pending-pause aware), not mpv's raw state.
    pub(crate) state: PlayState,
    /// The user-facing baseline volume - what a manual `setvol` sets, not the live
    /// mid-fade gain.
    pub(crate) target_volume: u8,
    /// May the retraction reach for the KNOB?
    ///
    /// True only for an action that moved the level itself (a fade, a setvol, a
    /// wake). An undo is a REPAIR, not a reset: a queue edit never touched the
    /// volume, so putting "the volume as it was" back would revert whatever the
    /// human did to the knob in between - and would have to cancel the envelope
    /// driving it, killing (say) a sleep fade whose terminal is the thing that
    /// stops the music.
    pub(crate) restores_volume: bool,
    /// The mode flags. Always put back: the [`WorldKey`] carries them, so on any
    /// live undo they equal the post-action flags, and only a `SetMode` makes the
    /// two differ.
    pub(crate) modes: Modes,
    /// The held curation exclusions (see [`crate::plan::CurateFilter::is_sticky`]).
    /// Always put back, for the same reason as `modes`: the [`WorldKey`] carries
    /// their generation, so on any live undo they equal the post-action set, and
    /// only an action that armed or lifted a filter makes the two differ.
    pub(crate) excludes: Vec<crate::plan::CurateFilter>,
}

/// The DRIFT DETECTOR: the coarse shape of the world, compared before an undo is
/// allowed to overwrite it. `undo` REFUSES (loudly, with an ACK) when the live key
/// no longer equals the one recorded just after the action, because anything else
/// would clobber whatever moved in between.
///
/// Each component earns its place by naming a drift the others cannot see:
///
/// - `playlist_version` - bumped by EVERY queue mutation (add, delete, clear,
///   move, the spent-row trim), so it catches a human `add` from ncmpcpp, an
///   autofill top-up and a consume eviction. It is the only component that moves
///   on a pure queue edit.
/// - `current_qid` - the stable id of the current row. An EOF advance moves the
///   playhead to the next row WITHOUT touching the queue, so a version-only key
///   would let an undo yank playback back to a track already finished. A qid, not
///   an index, because `State::trim_spent` shifts every index.
/// - `state` - the reported (pending-pause aware) transport. A human pause or stop
///   between act and undo changes neither the version nor the current row.
/// - `target_volume` - assigned by `setvol`, the knob, MPRIS and every fade
///   terminal with NO version bump, so a version-only key would let an undo
///   silently revert the human's own volume drag.
/// - `modes` - the random/repeat/single/consume flags, flipped by the MPD mode
///   verbs with NO version bump; without them an undo would silently revert a
///   human's `random` toggle.
///
/// Deliberately NOT in the key: the ELAPSED position. It drifts every tick while
/// music plays, so including it would expire every undo within milliseconds. The
/// cost is named rather than hidden - undo cannot un-hear the seconds between the
/// act and the retraction, and does not pretend to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WorldKey {
    pub(crate) playlist_version: u64,
    pub(crate) current_qid: Option<u64>,
    pub(crate) state: PlayState,
    pub(crate) target_volume: u8,
    pub(crate) modes: Modes,
    /// Bumped on every change to the held curation exclusions, with NO version
    /// bump, so a human `clear filters` between act and undo is drift.
    pub(crate) excludes_gen: u64,
}

/// What the action ITSELF is allowed to have done, so that a CONCURRENT writer's
/// edit cannot be mistaken for it.
///
/// ## The window
///
/// An [`Action`] is not atomic. `plan_enqueue` awaits a `search3` over the
/// network, a jump awaits an mpv load, and the daemon keeps serving every other
/// connection meanwhile (a task per connection; the executor fires each action as
/// its own detached task). So the world read AFTER the action contains whatever
/// the HUMAN did DURING it - his `add` from ncmpcpp, his knob - and a key read
/// there would swear that world was ours. An undo would then restore the
/// pre-action queue OVER his row: undo would be doing the exact thing it exists to
/// protect him from.
///
/// The window cannot be closed - holding the state lock across a network fetch
/// would freeze ncmpcpp for seconds - so it is DETECTED instead: the post-world
/// must be exactly what THIS action alone would have produced from the pre-world.
/// When it is not, the entry is still recorded (attributable, in the daemon's own
/// words) but carries NO snapshot, so `undo` never offers to put back a world that
/// was not only ours.
///
/// Fail-closed by construction: an effect nobody can model is [`Opaque`], which
/// holds for nothing.
///
/// [`Opaque`]: QueueEffect::Opaque
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QueueEffect {
    /// Not one row added, removed or reordered.
    Untouched,
    /// Exactly `n` rows appended at the END, everything before them untouched. The
    /// count is the REAL one off the outcome, which is what catches a concurrent
    /// human `add`: it also lands at the end, so only the COUNT tells the two
    /// apart.
    Appended(usize),
    /// Exactly `n` rows dropped; every surviving row keeps its order.
    Removed(usize),
    /// The same rows in a different order.
    Reordered,
    /// Not knowable. A failure that may have applied part of itself is the whole
    /// membership: after an error the daemon cannot say which of the new rows were
    /// its own, so the entry is recorded and NOT undoable.
    Opaque,
}

/// The full shape of one action's own effect, against which the post-world is
/// checked. Every field is a claim about what the action DOES, and every claim it
/// declines to make (`moves_deck`) is a drift class it cannot detect - named here
/// rather than left implicit.
pub(crate) struct ActionShape {
    pub(crate) queue: QueueEffect,
    /// The action passes the current-commit choke, where `State::trim_spent`
    /// retires a prefix of SPENT rows underneath it. Only the deck-moving actions
    /// do, and only for them is a missing prefix accepted.
    pub(crate) trims: bool,
    /// The action moves the deck itself (current row / transport), so a foreign
    /// move inside its window is INDISTINGUISHABLE from its own and is not
    /// checked. False for the long-running append, which is where an EOF advance
    /// or a human pause is most likely to land.
    pub(crate) moves_deck: bool,
    /// The baseline volume this action COMMITS synchronously (the `setvol` glide
    /// commits at install, within one of the ask because of the sub-JND dither).
    /// `None` means the action must leave the baseline exactly where it found it -
    /// a plan fade included, which commits only at its terminal.
    pub(crate) commits_volume: Option<u8>,
}

impl ActionShape {
    fn queue_only(queue: QueueEffect) -> Self {
        Self { queue, trims: false, moves_deck: false, commits_volume: None }
    }

    fn deck(queue: QueueEffect) -> Self {
        Self { queue, trims: true, moves_deck: true, commits_volume: None }
    }
}

/// The shape of an action's own effect, read off the action AND its REAL outcome
/// (the resolved count, never the asked-for one).
pub(crate) fn action_shape(action: &Action, outcome: &PlanOutcome) -> ActionShape {
    use QueueEffect::*;
    match action {
        // The level, never the rows. A plan fade is non-committing (its terminal
        // assigns the baseline later), so it commits nothing HERE.
        Action::Fade(_) => ActionShape::queue_only(Untouched),
        Action::SetVolume(v) => {
            ActionShape { commits_volume: Some(*v), ..ActionShape::queue_only(Untouched) }
        }
        // Transport only: the rows stand, the deck moves.
        Action::Stop | Action::Pause => {
            ActionShape { trims: false, ..ActionShape::deck(Untouched) }
        }
        // Append-only, and the ONLY action that runs a network fetch with the deck
        // untouched - so its window is both the longest and the strictest.
        Action::Enqueue { .. } => match outcome {
            PlanOutcome::Added { n, .. } => ActionShape::queue_only(Appended(*n)),
            _ => ActionShape::queue_only(Opaque),
        },
        Action::PlayNow { .. } => match outcome {
            PlanOutcome::Played { n, .. } => ActionShape::deck(Appended(*n)),
            _ => ActionShape::deck(Opaque),
        },
        // A wake enqueues and then ramps, and `wake_now` reports no count, so the
        // append is unknowable here. Recorded, never undoable: an alarm is not an
        // agent-reachable action and nothing retracts the morning.
        Action::Wake { .. } => ActionShape::deck(Opaque),
        Action::Remove { .. } => match outcome {
            PlanOutcome::Removed(n) => ActionShape::deck(Removed(*n)),
            PlanOutcome::Curated { removed, .. } => ActionShape::deck(Removed(*removed)),
            _ => ActionShape::deck(Opaque),
        },
        Action::Clear { .. } => match outcome {
            PlanOutcome::Cleared(n) => ActionShape::deck(Removed(*n)),
            _ => ActionShape::deck(Opaque),
        },
        Action::Move { .. } => match outcome {
            PlanOutcome::Moved(_) => ActionShape::queue_only(Reordered),
            _ => ActionShape::queue_only(Opaque),
        },
        Action::Play { .. } => match outcome {
            PlanOutcome::Jumped(_) => ActionShape::deck(Untouched),
            _ => ActionShape::deck(Opaque),
        },
        Action::Noop => ActionShape::queue_only(Untouched),
        // A flag, never the rows, the deck or the level. Trivially retractable: the
        // snapshot carries the flags and the window check holds the post flags to
        // exactly this one write (see `Modes::after`).
        Action::SetMode { .. } => ActionShape::queue_only(Untouched),
        // The held exclusion set only, the same shape as a mode flag.
        Action::Allow { .. } => ActionShape::queue_only(Untouched),
        // EXHAUSTIVE on purpose, like `action_verb`: a new variant must fail to
        // compile HERE rather than default to a shape that lets an undo clobber.
    }
}

/// Is `post` exactly `pre` plus this action's own queue effect?
pub(crate) fn queue_effect_holds(shape: &ActionShape, pre: &[u64], post: &[u64]) -> bool {
    if shape.trims {
        // The current-commit choke may have retired a prefix of spent rows under
        // the action. Any prefix is accepted for those actions, which is the one
        // place a human `delete` off the FRONT could pass as the trim - a resurrect
        // (his deleted row comes back) rather than a destroy, and the alternative
        // is refusing every jump undo on a queue longer than SPENT_KEEP.
        (0..=pre.len()).any(|k| effect_holds(shape.queue, &pre[k..], post))
    } else {
        effect_holds(shape.queue, pre, post)
    }
}

fn effect_holds(effect: QueueEffect, pre: &[u64], post: &[u64]) -> bool {
    match effect {
        QueueEffect::Untouched => post == pre,
        QueueEffect::Appended(n) => {
            post.len() == pre.len() + n && &post[..pre.len()] == pre
        }
        QueueEffect::Removed(n) => pre.len() == post.len() + n && is_subsequence(post, pre),
        QueueEffect::Reordered => {
            let (mut a, mut b) = (pre.to_vec(), post.to_vec());
            a.sort_unstable();
            b.sort_unstable();
            a == b
        }
        QueueEffect::Opaque => false,
    }
}

/// Does `small` appear inside `big` in order (not necessarily contiguously)? A
/// removal leaves the survivors in their original order, so this is what "only rows
/// were dropped" means; a row that appeared from somewhere else breaks it.
fn is_subsequence(small: &[u64], big: &[u64]) -> bool {
    let mut it = big.iter();
    small.iter().all(|want| it.any(|have| have == want))
}

/// Does this action move the level itself, and therefore may its retraction?
/// See [`Snapshot::restores_volume`].
pub(crate) fn restores_volume(action: &Action) -> bool {
    matches!(action, Action::Fade(_) | Action::SetVolume(_) | Action::Wake { .. })
}

/// WHY one thing happened, in what the daemon actually WITNESSED and nothing else.
///
/// The seed (Memoria m:01m8bjb): the player "shows its reasons the moment it is
/// asked", and the lens is whether the honest answer to "why did you do that?"
/// would be recognisably true about the listener. So every field is a RECORD, never
/// a paraphrase: `ask` is his words verbatim as the daemon received them, `via` is
/// the translator that read them, `evidence` is what the action itself consulted
/// while it ran (the seed it walked from, the need it leaned toward and when he
/// named it, the time band and how many plays informed it). A field the daemon did
/// not witness stays EMPTY and the render says so; nothing here is inferred from an
/// origin string a client chose (that is quoted as a claim, see [`Why::claimed`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Why {
    /// What set it in motion: "you asked", "plan 7 fired: in 20m", "the queue ran
    /// dry with continuation on". Always present.
    pub(crate) cause: String,
    /// His words, verbatim, when the daemon itself received them (an `nl` ask).
    pub(crate) ask: Option<String>,
    /// The translator that read `ask` ("rules", "local model").
    pub(crate) via: Option<String>,
    /// True when `ask` and `via` are a CLIENT's claim (a client-side translator sent
    /// the plan along with the words it says he used) rather than words the daemon
    /// itself received. Rendered as a claim, never as witnessed.
    pub(crate) ask_claimed: bool,
    /// What the action consulted while it ran, one witnessed fact per line, in the
    /// order it consulted them.
    pub(crate) evidence: Vec<String>,
}

impl Why {
    /// A cause with nothing else witnessed.
    pub(crate) fn cause(cause: impl Into<String>) -> Self {
        Self { cause: cause.into(), ..Self::default() }
    }

    /// A plan that reached the daemon as DSL (`plan add ... origin X`): the origin is
    /// the CLIENT's word, so it is quoted as a claim rather than believed. No ask was
    /// witnessed - a plan carries no words of his.
    pub(crate) fn claimed(origin: &str) -> Self {
        let who = if origin.trim().is_empty() { "no origin given".to_string() } else { format!("origin {}", hypodj_dsl::quote_display(origin)) };
        Self::cause(format!("a plan sent over the wire ({who}, as the client stated it)"))
    }

    /// The reason as one human line: the cause, then the ask and its reader, then
    /// the evidence - each absent part said, never silently dropped.
    pub(crate) fn render(&self) -> String {
        let mut out = self.cause.clone();
        // Every piece of text from outside the daemon (his words, a client's
        // translator name) goes through `quote_display`, so it can never close its
        // quote and forge a "(read by ...)" or an evidence line after it.
        let q = hypodj_dsl::quote_display;
        match (&self.ask, &self.via, self.ask_claimed) {
            (Some(a), Some(v), true) => out.push_str(&format!(
                "; the client says you asked {} (read by {}, not witnessed by the daemon)",
                q(a),
                q(v)
            )),
            (Some(a), None, true) => {
                out.push_str(&format!("; the client says you asked {} (not witnessed by the daemon)", q(a)))
            }
            (Some(a), Some(v), false) => out.push_str(&format!("; asked {} (read by {v})", q(a))),
            (Some(a), None, false) => out.push_str(&format!("; asked {}", q(a))),
            _ => {}
        }
        if self.evidence.is_empty() {
            out.push_str("; no further evidence recorded");
        } else {
            out.push_str("; ");
            out.push_str(&self.evidence.join("; "));
        }
        out
    }
}

tokio::task_local! {
    /// The evidence sink for the action running on THIS task: set by
    /// `run_action_why` around exactly one action, so concurrent actions on other
    /// connections can never write into each other's reason.
    static EVIDENCE: RefCell<Vec<String>>;
}

/// Record one witnessed fact for the action running on this task. A no-op outside
/// an action scope (an autonomous loop builds its own [`Why`] directly), so the
/// selection code can call it unconditionally.
pub(crate) fn witness(fact: impl Into<String>) {
    let _ = EVIDENCE.try_with(|e| e.borrow_mut().push(fact.into()));
}

/// Run `fut` with a fresh evidence sink, returning its output and everything it
/// witnessed.
pub(crate) async fn witnessing<F: std::future::Future>(fut: F) -> (F::Output, Vec<String>) {
    EVIDENCE
        .scope(RefCell::new(Vec::new()), async move {
            let out = fut.await;
            (out, EVIDENCE.with(|e| e.take()))
        })
        .await
}

/// One thing that happened: attributable, and (while its key holds) retractable.
pub(crate) struct JournalEntry {
    /// Monotonic id, minted per push and never reused. `undo <jid>` names it.
    pub(crate) id: u64,
    /// When it happened, on the shared tokio clock - so ages are deterministic
    /// under `#[tokio::test(start_paused)]`, never wall-clock.
    pub(crate) at: Instant,
    /// The plan `origin` string, RECORDED and never tested: a spoofed or missing
    /// origin can never switch journaling off. `mcp:<sess>` for the agent.
    pub(crate) origin: String,
    /// The action's verb, for a compact human line.
    pub(crate) act: &'static str,
    /// The daemon's OWN words: [`PlanOutcome::render`], never `echo::render_dsl`
    /// (a partial, non-injective renderer) and never a caller's claim.
    pub(crate) did: String,
    /// Why it happened, in what the daemon witnessed (see [`Why`]).
    pub(crate) why: Why,
    /// The world to put back, or `None` when this entry is not undoable (a claimed
    /// entry, or the record of an undo).
    pub(crate) snap: Option<Snapshot>,
    /// The world key as it stood immediately AFTER the action, with one deliberate
    /// adjustment: for a fade that commits its baseline only at its terminal, the
    /// volume slot holds the level the envelope is DRIVING to rather than the one
    /// it has not reached yet (see [`JournalEntry::is_live`]).
    pub(crate) post_key: WorldKey,
}

impl JournalEntry {
    /// Is this entry still an honest description of the live world - i.e. may an
    /// undo overwrite it?
    ///
    /// Exact match on version / current row / transport. The VOLUME slot accepts
    /// TWO values, the post level and the snapshot's pre level, because those are
    /// exactly the states in which nobody else touched the knob: a non-committing
    /// fade (`fade to 40 10`) leaves `target_volume` at the PRE level for the whole
    /// ramp and commits the POST level only at its terminal, so a single-value rule
    /// would have to call one of the two halves of the action's own lifetime
    /// "drift". The admitted coincidence is named: a human who happens to set
    /// exactly one of those two levels is INDISTINGUISHABLE from the fade landing
    /// (or from nothing having happened), and undo will restore the pre level over
    /// it - one keypress to put back, against refusing every volume retraction for
    /// the length of its own envelope.
    pub(crate) fn is_live(&self, live: &WorldKey) -> bool {
        let Some(snap) = self.snap.as_ref() else { return false };
        live.playlist_version == self.post_key.playlist_version
            && live.current_qid == self.post_key.current_qid
            && live.state == self.post_key.state
            && live.modes == self.post_key.modes
            && live.excludes_gen == self.post_key.excludes_gen
            && (live.target_volume == self.post_key.target_volume
                || live.target_volume == snap.target_volume)
    }
}

/// One journal row as the wire renders it (`jid` / `jage` / `jorigin` / `jact` /
/// `jdid` / `jundoable`). `undoable` is computed against the LIVE key at read
/// time, so a client badge that says "u to undo" is telling the truth NOW rather
/// than at record time.
pub(crate) struct JournalView {
    pub(crate) id: u64,
    pub(crate) age_secs: u64,
    pub(crate) origin: String,
    pub(crate) act: &'static str,
    pub(crate) did: String,
    pub(crate) why: Why,
    pub(crate) undoable: bool,
}

/// Why an `undo` refused. Every arm is a LOUD refusal (an ACK), never a silent
/// no-op: a human who pressed undo and saw nothing happen would press it again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UndoRefusal {
    /// Nothing in the ring carries a snapshot, or the named id is gone (evicted,
    /// already claimed, or never existed).
    Nothing,
    /// The named id is there and undoable, but it is not the TOP undoable entry.
    /// Undo is a stack, not a random-access editor - retracting an older entry
    /// would silently discard everything stacked on top of it.
    NotTop,
    /// The world moved under it (see [`WorldKey`]).
    Stale,
}

/// What a successful [`Journal::take_undoable`] hands back.
pub(crate) struct Taken {
    pub(crate) id: u64,
    pub(crate) did: String,
    pub(crate) snap: Snapshot,
}

/// The ring. Guarded by a `std::sync::Mutex` that is NEVER held across an
/// `.await`: every method here is synchronous and short, and the restoration it
/// feeds runs after the lock is released.
pub(crate) struct Journal {
    inner: Mutex<Inner>,
}

struct Inner {
    ring: VecDeque<JournalEntry>,
    next_id: u64,
}

impl Journal {
    pub(crate) fn new() -> Self {
        Self {
            inner: Mutex::new(Inner { ring: VecDeque::with_capacity(RING_CAP), next_id: 1 }),
        }
    }

    /// Record one thing that happened, evicting the oldest entry when full.
    /// Returns the minted id.
    pub(crate) fn push(
        &self,
        at: Instant,
        origin: &str,
        act: &'static str,
        did: String,
        why: Why,
        snap: Option<Snapshot>,
        post_key: WorldKey,
    ) -> u64 {
        let mut g = self.inner.lock().unwrap();
        let id = g.next_id;
        g.next_id += 1;
        if g.ring.len() == RING_CAP {
            g.ring.pop_front();
        }
        g.ring.push_back(JournalEntry {
            id,
            at,
            origin: origin.to_string(),
            act,
            did,
            why,
            snap,
            post_key,
        });
        id
    }

    /// The ring NEWEST FIRST, so a client reading only the first block is reading
    /// the entry `undo` would retract.
    pub(crate) fn views(&self, now: Instant, live: &WorldKey) -> Vec<JournalView> {
        let g = self.inner.lock().unwrap();
        // The top undoable entry is the ONLY one `undo` will act on, so no other
        // row may advertise itself as undoable - a badge drawn from a lower row
        // would promise a retraction the stack refuses.
        let top = g.ring.iter().rposition(|e| e.snap.is_some());
        g.ring
            .iter()
            .enumerate()
            .rev()
            .map(|(i, e)| JournalView {
                id: e.id,
                age_secs: now.saturating_duration_since(e.at).as_secs(),
                origin: e.origin.clone(),
                act: e.act,
                did: e.did.clone(),
                why: e.why.clone(),
                undoable: top == Some(i) && e.is_live(live),
            })
            .collect()
    }

    /// Claim the snapshot of the TOP undoable entry (or of `want`, which must BE
    /// the top), leaving the entry in the ring but no longer undoable.
    ///
    /// The snapshot is taken OUT under this lock rather than after a successful
    /// restore, so two concurrent undos can never both install the same world. The
    /// cost is that a restore failing mid-way leaves no retryable entry behind -
    /// deliberate: a half-applied restore is exactly the state one must not blindly
    /// re-drive.
    pub(crate) fn take_undoable(
        &self,
        want: Option<u64>,
        live: &WorldKey,
    ) -> Result<Taken, UndoRefusal> {
        let mut g = self.inner.lock().unwrap();
        let Some(idx) = g.ring.iter().rposition(|e| e.snap.is_some()) else {
            return Err(UndoRefusal::Nothing);
        };
        if let Some(want) = want {
            if g.ring[idx].id != want {
                // Distinguish "gone" (evicted / already claimed / never existed)
                // from "there, but not the top".
                return Err(if g.ring.iter().any(|e| e.id == want) {
                    UndoRefusal::NotTop
                } else {
                    UndoRefusal::Nothing
                });
            }
        }
        if !g.ring[idx].is_live(live) {
            return Err(UndoRefusal::Stale);
        }
        let e = &mut g.ring[idx];
        let snap = e.snap.take().expect("rposition only finds entries carrying a snapshot");
        Ok(Taken { id: e.id, did: e.did.clone(), snap })
    }

    /// TEST-ONLY: how many entries the ring holds.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.inner.lock().unwrap().ring.len()
    }
}

/// The verb for an [`Action`], for the compact `jact` field. Short and stable -
/// the human-readable half is `jdid`, which is the daemon's real outcome text.
pub(crate) fn action_verb(action: &Action) -> &'static str {
    match action {
        Action::Fade(_) => "fade",
        Action::Stop => "stop",
        Action::Pause => "pause",
        Action::SetVolume(_) => "setvol",
        Action::Enqueue { .. } => "enqueue",
        Action::Wake { .. } => "wake",
        Action::Remove { .. } => "remove",
        Action::Move { .. } => "move",
        Action::Clear { .. } => "clear",
        Action::Play { .. } => "play",
        Action::PlayNow { .. } => "playnow",
        Action::Noop => "noop",
        Action::SetMode { .. } => "setmode",
        Action::Allow { .. } => "allow",
        // EXHAUSTIVE on purpose (`Action` is #[non_exhaustive] only outside this
        // crate): a new variant must fail to compile HERE, so nobody adds an action
        // the journal cannot name.
    }
}

/// Did this action change ANYTHING? Read off the REAL outcome, so a selector that
/// resolved to nothing (`added 0`, `removed 0`) is honestly a no-op regardless of
/// what was asked for.
///
/// [`PlanOutcome::Failed`] reads as "changed nothing" HERE and is backstopped at
/// the call site by a world-key comparison: an enqueue that appended three tracks
/// and then errored moved the key, so it is journaled anyway. That split keeps the
/// common case (a fetch that failed before touching anything) out of the ring
/// without ever losing a partially-applied edit.
pub(crate) fn changed_anything(outcome: &PlanOutcome) -> bool {
    match outcome {
        PlanOutcome::Added { n, .. } => *n > 0,
        PlanOutcome::Played { n, .. } => *n > 0,
        PlanOutcome::Removed(n) => *n > 0,
        // A held exclusion was armed even when no queued row matched.
        PlanOutcome::Curated { .. } => true,
        PlanOutcome::Moved(n) => *n > 0,
        PlanOutcome::Cleared(n) => *n > 0,
        PlanOutcome::Jumped(n) => *n > 0,
        // Every immediate effect (fade / stop / pause / setvol / wake) moved the
        // transport or the level, even when the world key cannot see it yet (a
        // fade commits its baseline only at its terminal). A noop, an allow
        // that found no held filter, and a mode already set that way changed
        // nothing.
        PlanOutcome::Effect(e) => e != EFFECT_NOTHING && e != EFFECT_ALLOW_NONE && e != EFFECT_MODE_ALREADY,
        PlanOutcome::Failed(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::QueueEntry;
    use crate::plan::{ClearScope, QueueSelector, Selector};

    fn key(version: u64, qid: Option<u64>, state: PlayState, vol: u8) -> WorldKey {
        WorldKey {
            playlist_version: version,
            current_qid: qid,
            state,
            target_volume: vol,
            modes: Modes::default(),
            excludes_gen: 0,
        }
    }

    fn snap(vol: u8) -> Snapshot {
        Snapshot {
            queue: vec![QueueItem::queued(
                7,
                QueueEntry::Stream { url: "http://x/1".into(), title: "one".into() },
            )],
            next_qid: 8,
            current: Some(0),
            elapsed_ms: 1_000,
            state: PlayState::Playing,
            target_volume: vol,
            restores_volume: true,
            modes: Modes::default(),
            excludes: Vec::new(),
        }
    }

    // The ring is a scrollback: at 32 the OLDEST entry falls off, ids keep
    // climbing (never reused), and an evicted id is no longer undoable.
    #[tokio::test(start_paused = true)]
    async fn ring_evicts_the_oldest_at_thirty_two() {
        let j = Journal::new();
        let k = key(1, None, PlayState::Stopped, 50);
        for _ in 0..(RING_CAP + 5) {
            j.push(Instant::now(), "mcp:t", "clear", "cleared 1".into(), Why::default(), Some(snap(50)), k);
        }
        assert_eq!(j.len(), RING_CAP, "the ring never grows past its cap");
        let views = j.views(Instant::now(), &k);
        assert_eq!(views.len(), RING_CAP);
        // Newest first; ids 1..=5 were evicted, so the tail is id 6.
        assert_eq!(views[0].id, (RING_CAP + 5) as u64);
        assert_eq!(views[RING_CAP - 1].id, 6);
        // An evicted id cannot be undone: it is GONE, not merely not-top.
        assert_eq!(j.take_undoable(Some(3), &k).err(), Some(UndoRefusal::Nothing));
    }

    // Only the TOP undoable entry may be retracted, and only once.
    #[tokio::test(start_paused = true)]
    async fn undo_is_a_stack_and_each_entry_is_claimed_once() {
        let j = Journal::new();
        let k = key(1, None, PlayState::Stopped, 50);
        let older =
            j.push(Instant::now(), "mcp:t", "remove", "removed 1".into(), Why::default(), Some(snap(50)), k);
        let newer =
            j.push(Instant::now(), "mcp:t", "clear", "cleared 3".into(), Why::default(), Some(snap(50)), k);

        // Naming an older entry refuses rather than silently discarding the newer.
        assert_eq!(j.take_undoable(Some(older), &k).err(), Some(UndoRefusal::NotTop));
        // The top goes back.
        let t = j.take_undoable(None, &k).expect("the top is undoable");
        assert_eq!(t.id, newer);
        assert_eq!(t.did, "cleared 3");
        // Claimed: it is no longer undoable, and the older entry is now the top.
        let t2 = j.take_undoable(None, &k).expect("the older entry is now the top");
        assert_eq!(t2.id, older);
        assert_eq!(j.take_undoable(None, &k).err(), Some(UndoRefusal::Nothing));
    }

    // Every drift class the key claims to detect, refused one at a time.
    #[tokio::test(start_paused = true)]
    async fn each_drift_class_refuses() {
        let post = key(9, Some(4), PlayState::Playing, 40);
        // Pre-volume 55, post 40: the two halves of a fade's own lifetime.
        let mk = || {
            let j = Journal::new();
            j.push(Instant::now(), "mcp:t", "fade", "fading".into(), Why::default(), Some(snap(55)), post);
            j
        };
        // A human `add` (or an autofill top-up): the version moved.
        assert_eq!(
            mk().take_undoable(None, &key(10, Some(4), PlayState::Playing, 40)).err(),
            Some(UndoRefusal::Stale)
        );
        // An EOF advance: the current row moved with the queue untouched.
        assert_eq!(
            mk().take_undoable(None, &key(9, Some(5), PlayState::Playing, 40)).err(),
            Some(UndoRefusal::Stale)
        );
        // A human pause.
        assert_eq!(
            mk().take_undoable(None, &key(9, Some(4), PlayState::Paused, 40)).err(),
            Some(UndoRefusal::Stale)
        );
        // A human volume drag to a THIRD level (neither pre nor post).
        assert_eq!(
            mk().take_undoable(None, &key(9, Some(4), PlayState::Playing, 30)).err(),
            Some(UndoRefusal::Stale)
        );
        // But the fade's own lifetime is not drift: mid-ramp (still at the PRE
        // level) and settled (at the POST level) both undo.
        assert!(mk().take_undoable(None, &key(9, Some(4), PlayState::Playing, 55)).is_ok());
        assert!(mk().take_undoable(None, &key(9, Some(4), PlayState::Playing, 40)).is_ok());
    }

    // A view says "undoable" only for the one entry `undo` would act on, and only
    // while its key holds.
    #[tokio::test(start_paused = true)]
    async fn only_the_live_top_advertises_itself_as_undoable() {
        let j = Journal::new();
        let k = key(1, None, PlayState::Stopped, 50);
        j.push(Instant::now(), "mcp:t", "remove", "removed 1".into(), Why::default(), Some(snap(50)), k);
        j.push(Instant::now(), "mcp:t", "clear", "cleared 3".into(), Why::default(), Some(snap(50)), k);
        let v = j.views(Instant::now(), &k);
        assert!(v[0].undoable, "the top is undoable");
        assert!(!v[1].undoable, "an entry buried under a newer one is not");
        // Drift: nothing advertises itself.
        let drifted = key(2, None, PlayState::Stopped, 50);
        assert!(j.views(Instant::now(), &drifted).iter().all(|v| !v.undoable));
    }

    // The age comes off the shared tokio clock, so it is deterministic under
    // paused time (never wall-clock).
    #[tokio::test(start_paused = true)]
    async fn the_age_comes_off_the_fake_clock() {
        let j = Journal::new();
        let k = key(1, None, PlayState::Stopped, 50);
        j.push(Instant::now(), "mcp:t", "clear", "cleared 3".into(), Why::default(), Some(snap(50)), k);
        tokio::time::advance(std::time::Duration::from_secs(12)).await;
        assert_eq!(j.views(Instant::now(), &k)[0].age_secs, 12);
    }

    // A no-op outcome is a no-op no matter what was ASKED for.
    #[test]
    fn changed_anything_reads_the_real_count() {
        assert!(!changed_anything(&PlanOutcome::Added { n: 0, selector: "\"x\"".into() }));
        assert!(changed_anything(&PlanOutcome::Added { n: 3, selector: "\"x\"".into() }));
        assert!(!changed_anything(&PlanOutcome::Removed(0)));
        assert!(changed_anything(&PlanOutcome::Removed(2)));
        assert!(!changed_anything(&PlanOutcome::Cleared(0)));
        assert!(!changed_anything(&PlanOutcome::Jumped(0)));
        assert!(!changed_anything(&PlanOutcome::Played {
            n: 0,
            title: None,
            selector: "\"x\"".into()
        }));
        assert!(changed_anything(&PlanOutcome::Effect("fading".into())));
        assert!(!changed_anything(&PlanOutcome::Effect(EFFECT_NOTHING.into())));
        assert!(!changed_anything(&PlanOutcome::Effect(EFFECT_ALLOW_NONE.into())));
        assert!(!changed_anything(&PlanOutcome::Effect(EFFECT_MODE_ALREADY.into())));
        assert!(!changed_anything(&PlanOutcome::Failed("boom".into())));
    }

    #[test]
    fn verbs_name_the_destructive_actions() {
        assert_eq!(action_verb(&Action::Clear { scope: ClearScope::All }), "clear");
        assert_eq!(action_verb(&Action::Remove { sel: QueueSelector::Qid(3) }), "remove");
        assert_eq!(action_verb(&Action::Noop), "noop");
    }

    fn enqueued(n: usize) -> ActionShape {
        action_shape(
            &Action::Enqueue { selector: Selector::Query("x".into()), count: n as u32 },
            &PlanOutcome::Added { n, selector: "\"x\"".into() },
        )
    }

    // THE WINDOW. An enqueue that appended 3 while the human added 1 of his own
    // leaves 4 new rows at the end - and the count, not the shape, is what tells
    // them apart. Accepting it would mean an undo deletes HIS row.
    #[test]
    fn a_concurrent_append_inside_the_window_is_not_our_effect() {
        let pre = [1u64, 2, 3];
        assert!(
            queue_effect_holds(&enqueued(3), &pre, &[1, 2, 3, 4, 5, 6]),
            "our own three appends ARE our effect"
        );
        assert!(
            !queue_effect_holds(&enqueued(3), &pre, &[1, 2, 3, 4, 5, 6, 7]),
            "a fourth row appeared: somebody else appended inside our window"
        );
        // And his row need not be last - an interleaved append is caught by the
        // same count.
        assert!(!queue_effect_holds(&enqueued(3), &pre, &[1, 2, 3, 9, 4, 5, 6]));
        // A human DELETE inside the window is the mirror case.
        assert!(!queue_effect_holds(&enqueued(3), &pre, &[1, 3, 4, 5, 6]));
    }

    // A removal may only DROP rows. Anything that appeared, or a second row that
    // vanished, is not ours.
    #[test]
    fn a_removal_admits_only_the_rows_it_removed() {
        let shape = action_shape(
            &Action::Remove { sel: QueueSelector::Qid(2) },
            &PlanOutcome::Removed(1),
        );
        let pre = [1u64, 2, 3, 4];
        assert!(queue_effect_holds(&shape, &pre, &[1, 3, 4]));
        assert!(!queue_effect_holds(&shape, &pre, &[1, 3, 4, 9]), "a row appeared");
        assert!(!queue_effect_holds(&shape, &pre, &[1, 4]), "a second row vanished");
        assert!(!queue_effect_holds(&shape, &pre, &[3, 1, 4]), "the survivors were reordered");
    }

    // A clear of everything, with a human `add` landing inside the window: the
    // queue is not empty afterwards, so the snapshot is not ours to put back.
    #[test]
    fn a_clear_that_did_not_end_empty_is_not_our_effect() {
        let shape =
            action_shape(&Action::Clear { scope: ClearScope::All }, &PlanOutcome::Cleared(3));
        assert!(queue_effect_holds(&shape, &[1, 2, 3], &[]));
        assert!(!queue_effect_holds(&shape, &[1, 2, 3], &[9]));
    }

    // A jump leaves the rows alone - except for the spent-row trim it passes
    // through, which retires a PREFIX. Both are its own effect; a new row is not.
    #[test]
    fn a_jump_admits_the_spent_trim_and_nothing_else() {
        let shape =
            action_shape(&Action::Play { sel: QueueSelector::Qid(3) }, &PlanOutcome::Jumped(1));
        assert!(queue_effect_holds(&shape, &[1, 2, 3, 4], &[1, 2, 3, 4]));
        assert!(queue_effect_holds(&shape, &[1, 2, 3, 4], &[3, 4]), "the trim retired a prefix");
        assert!(!queue_effect_holds(&shape, &[1, 2, 3, 4], &[1, 2, 3, 4, 5]));
        assert!(!queue_effect_holds(&shape, &[1, 2, 3, 4], &[1, 2, 4]), "a middle row vanished");
    }

    // A move is a permutation: same rows, any order. And a FAILURE is opaque -
    // after an error nothing can say which rows were ours, so nothing is undoable.
    #[test]
    fn a_move_is_a_permutation_and_a_failure_is_opaque() {
        let shape = action_shape(
            &Action::Move { sel: QueueSelector::Qid(4), dest: crate::plan::MoveDest::Position(0) },
            &PlanOutcome::Moved(1),
        );
        assert!(queue_effect_holds(&shape, &[1, 2, 3, 4], &[4, 1, 2, 3]));
        assert!(!queue_effect_holds(&shape, &[1, 2, 3, 4], &[4, 1, 2, 3, 5]));

        let failed = action_shape(
            &Action::Enqueue { selector: Selector::Query("x".into()), count: 3 },
            &PlanOutcome::Failed("the server went away".into()),
        );
        assert!(
            !queue_effect_holds(&failed, &[1, 2], &[1, 2, 3]),
            "a partly-applied failure is recorded, never undoable"
        );
    }

    // Only the actions that move the LEVEL may have their level put back.
    #[test]
    fn only_a_level_action_restores_the_level() {
        assert!(restores_volume(&Action::SetVolume(30)));
        assert!(restores_volume(&Action::Fade(crate::plan::FadeIntentIr::Out { secs: 10.0 })));
        assert!(!restores_volume(&Action::Clear { scope: ClearScope::All }));
        assert!(!restores_volume(&Action::Remove { sel: QueueSelector::Qid(1) }));
        assert!(!restores_volume(&Action::Pause));
    }
}
