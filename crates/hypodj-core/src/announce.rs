//! Announce, then act: the announcement desk (`docs/design/announce-then-act.md`).
//!
//! The daemon says what it will do and when, then does it at that time without
//! being asked again. A cancel from any connection wins until the act starts; a
//! `go` may skip the wait, but only from the announcing connection or a listening
//! surface (dj-gui, djg, djq).
//!
//! This module is the pure part: the records, the state machine and the desk that
//! decides each transition atomically. The handler owns the payloads, the timer
//! that fires the deadline and the act itself.
//!
//! ## One terminal state, decided under one lock
//!
//! A live announcement sits in `live`. Whoever REMOVES it from there under the
//! desk's one std mutex decides what happens: the deadline fire and an allowed
//! `go` move it to `done` as [`State::Acting`]; a cancel moves it to `done` as
//! [`State::Cancelled`]. The loser finds it gone and reads the record in `done`.
//! `acting` then ends in exactly one of `acted`, `stale` or `refused` through
//! [`Desk::settle`]. The lock is never held across an `.await`.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};
use tokio::time::Instant;

use crate::event::TimerId;
use crate::mpd::PairsBuilder;
use crate::timer::TimerGuard;

/// The shortest countdown any announcement runs: long enough that a human who
/// sees or hears it can still say no.
pub const ANNOUNCE_MIN: Duration = Duration::from_secs(3);
/// The longest countdown, and the furthest `later` may push one.
pub const ANNOUNCE_MAX: Duration = Duration::from_secs(300);
/// How long a settled record stays readable by `nl status` and `--wait`.
pub const SETTLED_KEEP: Duration = Duration::from_secs(600);
/// A deadline fire this far past the civil `at` means the machine slept through
/// the countdown: nobody was there to say no, so it does not act.
pub const SLEPT_GRACE: chrono::Duration = chrono::Duration::seconds(2);

/// What a connection says it is (`hypodj_client <kind>`). A CONVENTION, not a
/// security boundary: the MPD socket has no authentication, so any client can
/// claim any kind. It stops accidents and keeps the journal legible.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ClientKind {
    Djc,
    DjGui,
    Djg,
    Djq,
    DjMcp,
    #[default]
    Unknown,
}

impl ClientKind {
    /// Parse a declared kind; `None` for anything outside the fixed set.
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "djc" => Self::Djc,
            "dj-gui" => Self::DjGui,
            "djg" => Self::Djg,
            "djq" => Self::Djq,
            "dj-mcp" => Self::DjMcp,
            "unknown" => Self::Unknown,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Djc => "djc",
            Self::DjGui => "dj-gui",
            Self::Djg => "djg",
            Self::Djq => "djq",
            Self::DjMcp => "dj-mcp",
            Self::Unknown => "unknown",
        }
    }

    /// A surface a person listens through, which may cut any countdown short.
    pub fn is_listening_surface(self) -> bool {
        matches!(self, Self::DjGui | Self::Djg | Self::Djq)
    }
}

/// Who sent a command: the per-connection owner key and its declared kind. The
/// serve loop stamps it after parsing; the wire text never carries it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Caller {
    pub owner: u64,
    pub kind: ClientKind,
}

/// The class of an announced act; it picks the countdown (`[announce]`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Playback,
    Queue,
    Timer,
    Station,
    Library,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Playback => "playback",
            Self::Queue => "queue",
            Self::Timer => "timer",
            Self::Station => "station",
            Self::Library => "library",
        }
    }
}

/// Where one announcement is. `Announced` is the only live state; `Acting` is the
/// claimed, running act; the other five are terminal. `Partial` is a batch in
/// which some steps acted and some did not ([`batch_state`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Announced,
    Acting,
    Acted,
    Partial,
    Cancelled,
    Stale,
    Refused,
}

/// How one step of an act ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepState {
    /// It did what it was announced to do (a deferred plan: it already fired).
    Acted,
    /// A deferred plan, armed and still waiting for its own trigger when the act
    /// settled (lead decision, 2026-12-15).
    Armed,
    /// It did not run, or no longer fitted the queue: nothing of it happened.
    Stale,
    /// It ran and its path refused or failed: nothing of it happened.
    Refused,
}

impl StepState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Acted => "acted",
            Self::Armed => "armed",
            Self::Stale => "stale",
            Self::Refused => "refused",
        }
    }
}

/// One step of an act, in announcement order, with its one line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub state: StepState,
    pub text: String,
    /// A deferred plan (armed by the act, acting on its own trigger). Deferred
    /// steps do not count towards the batch state ([`batch_state`]).
    pub deferred: bool,
}

/// The one terminal state of an act from its steps, counting only the
/// IMMEDIATE (non-deferred) steps (lead decision, 2026-12-15):
/// - `acted` when every immediate step acted, including a batch with no
///   immediate step at all (only deferred plans, armed or fired);
/// - when no immediate step acted: `refused` if every immediate step was
///   refused, else `stale`;
/// - `partial` otherwise (some immediate steps acted, some did not).
///
/// A deferred step never changes the outcome, whatever its state: `armed`,
/// `acted` (it already fired) or `stale` (cancelled because an earlier step went
/// stale). Its own line says where it stands.
pub fn batch_state(steps: &[Step]) -> State {
    let immediate: Vec<&Step> = steps.iter().filter(|s| !s.deferred).collect();
    let acted = immediate.iter().filter(|s| s.state == StepState::Acted).count();
    if acted == immediate.len() {
        State::Acted
    } else if acted > 0 {
        State::Partial
    } else if immediate.iter().all(|s| s.state == StepState::Refused) {
        State::Refused
    } else {
        State::Stale
    }
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Announced => "announced",
            Self::Acting => "acting",
            Self::Acted => "acted",
            Self::Partial => "partial",
            Self::Cancelled => "cancelled",
            Self::Stale => "stale",
            Self::Refused => "refused",
        }
    }

    pub fn is_terminal(self) -> bool {
        !matches!(self, Self::Announced | Self::Acting)
    }
}

/// What ended the countdown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By {
    Deadline,
    Go,
    Cancel,
    Daemon,
}

impl By {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Deadline => "deadline",
            Self::Go => "go",
            Self::Cancel => "cancel",
            Self::Daemon => "daemon",
        }
    }
}

/// One announcement as every surface reads it.
#[derive(Clone, Debug)]
pub struct Record {
    pub id: String,
    pub state: State,
    pub kind: Kind,
    /// The one human sentence, without time words.
    pub say: String,
    /// One line per step, in order.
    pub will: Vec<String>,
    /// The deadline in civil time (what a surface shows).
    pub at: DateTime<Utc>,
    /// The deadline on the monotonic clock (what the timer sleeps on).
    pub deadline: Instant,
    pub origin: String,
    pub via: String,
    /// The connection that announced it (the only one, besides a listening
    /// surface, whose `go` counts).
    pub owner: u64,
    pub by: Option<By>,
    pub result: Vec<String>,
    pub reason: Option<String>,
    /// Each step of the act, in announcement order, once it has run.
    pub steps: Vec<Step>,
    settled: Option<Instant>,
}

impl Record {
    /// A fresh `announced` record due `countdown` from now.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: String,
        kind: Kind,
        say: String,
        will: Vec<String>,
        origin: String,
        via: String,
        owner: u64,
        countdown: Duration,
    ) -> Self {
        let now = Instant::now();
        let at = crate::clock::civil_now() + chrono::Duration::from_std(countdown).unwrap_or_default();
        Self {
            id,
            state: State::Announced,
            kind,
            say,
            will,
            at,
            deadline: now + countdown,
            origin,
            via,
            owner,
            by: None,
            result: Vec::new(),
            reason: None,
            steps: Vec::new(),
            settled: None,
        }
    }

    /// Whole seconds left (ceil), 0 once the countdown is over.
    pub fn in_secs(&self, now: Instant) -> u64 {
        if self.state != State::Announced {
            return 0;
        }
        let left = self.deadline.saturating_duration_since(now);
        let whole = left.as_secs();
        if left.subsec_nanos() > 0 { whole.saturating_add(1) } else { whole }
    }

    /// The record's wire pairs; `nl_id` first so a list frames one record each.
    pub fn pairs(&self, mut b: PairsBuilder, now: Instant) -> PairsBuilder {
        b = b
            .pair("nl_id", self.id.clone())
            .pair("nl_state", self.state.as_str())
            .pair("nl_kind", self.kind.as_str())
            .pair("nl_say", self.say.clone());
        for w in &self.will {
            b = b.pair("nl_will", w.clone());
        }
        b = b
            .pair("nl_at", self.at.to_rfc3339_opts(SecondsFormat::Secs, true))
            .pair("nl_in_secs", self.in_secs(now).to_string())
            .pair("nl_origin", self.origin.clone())
            .pair("nl_via", self.via.clone());
        if let Some(by) = self.by {
            b = b.pair("nl_by", by.as_str());
        }
        for r in &self.result {
            b = b.pair("nl_result", r.clone());
        }
        if let Some(r) = &self.reason {
            b = b.pair("nl_reason", r.clone());
        }
        // One `nl_step` per step, in order, each followed by its `nl_step_text`.
        for s in &self.steps {
            b = b.pair("nl_step", s.state.as_str()).pair("nl_step_text", s.text.clone());
        }
        b
    }

    fn close(&mut self, state: State, by: Option<By>) {
        self.state = state;
        if by.is_some() {
            self.by = by;
        }
        self.settled = Some(Instant::now());
    }
}

/// The answer to a `go`.
#[derive(Debug)]
pub enum Claim<P> {
    /// Claimed: the caller now runs the act, then [`Desk::settle`]s it.
    Claimed(Record, P),
    /// The go rule said no; nothing changed and the countdown continues.
    NotYours(Record),
    /// Already acting or settled; this is where it is.
    Settled(Record),
    Unknown,
}

/// The answer to a cancel.
#[derive(Debug)]
pub enum Cancelled {
    /// This cancel decided it.
    Now(Record),
    /// Already acting or settled (acting or acted is "too late").
    Settled(Record),
    Unknown,
}

/// The answer to a `later`.
#[derive(Debug)]
pub enum Later {
    Moved(Record),
    /// The new deadline is not later than the current one.
    NotLater(Record),
    Settled(Record),
    Unknown,
}

struct Live<P> {
    rec: Record,
    payload: P,
    timer: Option<(TimerId, TimerGuard)>,
}

struct Inner<P> {
    live: HashMap<String, Live<P>>,
    done: HashMap<String, Record>,
    /// Set when the daemon begins to stop: nothing new is put on the desk and
    /// nothing is claimed after it.
    closed: bool,
}

/// The desk: every live and recently settled announcement.
pub struct Desk<P> {
    inner: Mutex<Inner<P>>,
    /// Wakes `idle announce` on every create, lengthen and settle.
    pub changed: tokio::sync::Notify,
}

impl<P> Default for Desk<P> {
    fn default() -> Self {
        Self {
            inner: Mutex::new(Inner { live: HashMap::new(), done: HashMap::new(), closed: false }),
            changed: tokio::sync::Notify::new(),
        }
    }
}

impl<P> Desk<P> {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner<P>> {
        // A poisoned lock is recovered, never unwrapped: the act's drop guard
        // settles through here while a panic unwinds, and a second panic there
        // would abort the daemon.
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        g.done.retain(|_, r| r.settled.is_none_or(|s| now.saturating_duration_since(s) < SETTLED_KEEP));
        g
    }

    fn wake(&self) {
        self.changed.notify_waiters();
    }

    /// Put a new announcement on the desk with its armed deadline timer. `false`
    /// (and nothing kept, the timer disarmed) once the desk is closed.
    pub fn insert(&self, rec: Record, payload: P, timer: Option<(TimerId, TimerGuard)>) -> bool {
        let mut g = self.lock();
        if g.closed {
            return false;
        }
        g.live.insert(rec.id.clone(), Live { rec, payload, timer });
        drop(g);
        self.wake();
        true
    }

    /// The daemon is stopping: refuse every new announcement and every claim from
    /// now on, and cancel what is live, by the daemon, with `reason`. Idempotent:
    /// a second call cancels anything that slipped in (nothing can, once closed).
    pub fn close(&self, reason: &str) -> Vec<Record> {
        self.lock().closed = true;
        self.cancel_all(By::Daemon, Some(reason.to_string()))
    }

    /// Closed by [`Desk::close`].
    pub fn is_closed(&self) -> bool {
        self.lock().closed
    }

    /// The deadline fired for `tid`: claim it if it is still live AND still on
    /// that timer (a lengthened announcement fires on its new timer only).
    pub fn claim_fired(&self, tid: TimerId) -> Option<(Record, P)> {
        let mut g = self.lock();
        if g.closed {
            return None;
        }
        let id = g.live.iter().find(|(_, l)| l.timer.as_ref().is_some_and(|(t, _)| *t == tid))?.0.clone();
        let out = Self::claim_locked(&mut g, &id, By::Deadline);
        drop(g);
        self.wake();
        out
    }

    fn claim_locked(g: &mut Inner<P>, id: &str, by: By) -> Option<(Record, P)> {
        let Live { mut rec, payload, timer } = g.live.remove(id)?;
        drop(timer);
        rec.close(State::Acting, Some(by));
        rec.settled = None;
        g.done.insert(rec.id.clone(), rec.clone());
        Some((rec, payload))
    }

    /// `go`: claim now, if `caller` announced it or is a listening surface.
    pub fn claim_go(&self, id: &str, caller: Caller) -> Claim<P> {
        let mut g = self.lock();
        if g.closed {
            return match g.done.get(id) {
                Some(r) => Claim::Settled(r.clone()),
                None => Claim::Unknown,
            };
        }
        match g.live.get(id) {
            Some(l) if l.rec.owner != caller.owner && !caller.kind.is_listening_surface() => {
                return Claim::NotYours(l.rec.clone());
            }
            Some(_) => {}
            None => {
                return match g.done.get(id) {
                    Some(r) => Claim::Settled(r.clone()),
                    None => Claim::Unknown,
                }
            }
        }
        let out = Self::claim_locked(&mut g, id, By::Go);
        drop(g);
        self.wake();
        match out {
            Some((r, p)) => Claim::Claimed(r, p),
            None => Claim::Unknown,
        }
    }

    /// Cancel one announcement. Open to every connection.
    pub fn cancel(&self, id: &str) -> Cancelled {
        let mut g = self.lock();
        if let Some(Live { mut rec, timer, .. }) = g.live.remove(id) {
            drop(timer);
            rec.close(State::Cancelled, Some(By::Cancel));
            g.done.insert(rec.id.clone(), rec.clone());
            drop(g);
            self.wake();
            return Cancelled::Now(rec);
        }
        match g.done.get(id) {
            Some(r) => Cancelled::Settled(r.clone()),
            None => Cancelled::Unknown,
        }
    }

    /// Cancel every live announcement (`nl cancel` with no id, or the daemon
    /// stopping with `by = Daemon` and a reason).
    pub fn cancel_all(&self, by: By, reason: Option<String>) -> Vec<Record> {
        let mut g = self.lock();
        let ids: Vec<String> = g.live.keys().cloned().collect();
        let mut out = Vec::new();
        for id in ids {
            if let Some(Live { mut rec, timer, .. }) = g.live.remove(&id) {
                drop(timer);
                rec.close(State::Cancelled, Some(by));
                rec.reason = reason.clone();
                g.done.insert(rec.id.clone(), rec.clone());
                out.push(rec);
            }
        }
        drop(g);
        if !out.is_empty() {
            self.wake();
        }
        out.sort_by_key(|r| r.deadline);
        out
    }

    /// End an `acting` announcement in its one terminal state, with its steps.
    pub fn settle(
        &self,
        id: &str,
        state: State,
        result: Vec<String>,
        reason: Option<String>,
        steps: Vec<Step>,
    ) -> Option<Record> {
        debug_assert!(matches!(state, State::Acted | State::Partial | State::Stale | State::Refused));
        let mut g = self.lock();
        let rec = g.done.get_mut(id)?;
        if rec.state != State::Acting {
            return Some(rec.clone());
        }
        rec.close(state, None);
        rec.result = result;
        rec.reason = reason;
        rec.steps = steps;
        let out = rec.clone();
        drop(g);
        self.wake();
        Some(out)
    }

    /// Lengthen: move the deadline to `deadline` if that is later. `arm` arms the
    /// replacement timer (called under the lock; arming only sends on an
    /// unbounded channel). Open to every connection.
    pub fn later(
        &self,
        id: &str,
        deadline: Instant,
        arm: impl FnOnce(Instant) -> Option<(TimerId, TimerGuard)>,
    ) -> Later {
        let mut g = self.lock();
        let Some(l) = g.live.get_mut(id) else {
            return match g.done.get(id) {
                Some(r) => Later::Settled(r.clone()),
                None => Later::Unknown,
            };
        };
        if deadline <= l.rec.deadline {
            return Later::NotLater(l.rec.clone());
        }
        let shift = deadline.saturating_duration_since(l.rec.deadline);
        l.rec.at += chrono::Duration::from_std(shift).unwrap_or_default();
        l.rec.deadline = deadline;
        // The old guard drops here: its timer can no longer fire this record.
        l.timer = arm(deadline);
        let out = l.rec.clone();
        drop(g);
        self.wake();
        Later::Moved(out)
    }

    /// One record, live or settled.
    pub fn get(&self, id: &str) -> Option<Record> {
        let g = self.lock();
        g.live.get(id).map(|l| l.rec.clone()).or_else(|| g.done.get(id).cloned())
    }

    /// Every live record, then every settled one still kept, each by deadline.
    pub fn list(&self) -> Vec<Record> {
        let g = self.lock();
        let mut live: Vec<Record> = g.live.values().map(|l| l.rec.clone()).collect();
        let mut done: Vec<Record> = g.done.values().cloned().collect();
        live.sort_by_key(|r| r.deadline);
        done.sort_by_key(|r| r.deadline);
        live.extend(done);
        live
    }

    /// How many are still counting down.
    pub fn live_count(&self) -> usize {
        self.lock().live.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn rec(id: &str, owner: u64) -> Record {
        Record::new(
            id.into(),
            Kind::Playback,
            "pause".into(),
            vec!["pause".into()],
            "nl:rules".into(),
            "rules".into(),
            owner,
            Duration::from_secs(5),
        )
    }

    fn caller(owner: u64, kind: ClientKind) -> Caller {
        Caller { owner, kind }
    }

    #[tokio::test(start_paused = true)]
    async fn fields_and_countdown() {
        let d: Desk<()> = Desk::default();
        d.insert(rec("nl-1", 1), (), None);
        let r = d.get("nl-1").unwrap();
        assert_eq!(r.state, State::Announced);
        assert_eq!(r.in_secs(Instant::now()), 5);
        tokio::time::advance(Duration::from_millis(1500)).await;
        assert_eq!(r.in_secs(Instant::now()), 4, "ceil of 3.5");
        let pairs = match r.pairs(crate::mpd::MpdResponse::pairs(), Instant::now()).build() {
            crate::mpd::MpdResponse::Pairs(p) => p,
            _ => unreachable!(),
        };
        let keys: Vec<&str> = pairs.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["nl_id", "nl_state", "nl_kind", "nl_say", "nl_will", "nl_at", "nl_in_secs", "nl_origin", "nl_via"]);
        assert!(pairs[5].1.ends_with('Z') && pairs[5].1.len() == 20, "{}", pairs[5].1);
    }

    #[tokio::test(start_paused = true)]
    async fn go_rule_owner_and_listening_surfaces_only() {
        let d: Desk<u8> = Desk::default();
        d.insert(rec("nl-a", 1), 7, None);
        for k in [ClientKind::Djc, ClientKind::DjMcp, ClientKind::Unknown] {
            assert!(matches!(d.claim_go("nl-a", caller(2, k)), Claim::NotYours(_)), "{k:?}");
        }
        assert_eq!(d.get("nl-a").unwrap().state, State::Announced, "a refused go changes nothing");
        assert!(matches!(d.claim_go("nl-a", caller(1, ClientKind::Djc)), Claim::Claimed(_, 7)));
        d.insert(rec("nl-b", 1), 8, None);
        match d.claim_go("nl-b", caller(9, ClientKind::DjGui)) {
            Claim::Claimed(r, 8) => assert_eq!((r.state, r.by), (State::Acting, Some(By::Go))),
            other => panic!("{other:?}"),
        }
        assert!(matches!(d.claim_go("nl-b", caller(1, ClientKind::Djc)), Claim::Settled(_)));
        assert!(matches!(d.claim_go("nl-zz", caller(1, ClientKind::Djc)), Claim::Unknown));
    }

    #[tokio::test(start_paused = true)]
    async fn cancel_is_open_to_all_and_too_late_after_the_claim() {
        let d: Desk<()> = Desk::default();
        d.insert(rec("nl-c", 1), (), None);
        match d.cancel("nl-c") {
            Cancelled::Now(r) => assert_eq!((r.state, r.by), (State::Cancelled, Some(By::Cancel))),
            other => panic!("{other:?}"),
        }
        assert!(matches!(d.cancel("nl-c"), Cancelled::Settled(r) if r.state == State::Cancelled));
        d.insert(rec("nl-d", 1), (), None);
        let Claim::Claimed(..) = d.claim_go("nl-d", caller(1, ClientKind::Unknown)) else { panic!() };
        assert!(matches!(d.cancel("nl-d"), Cancelled::Settled(r) if r.state == State::Acting), "too late");
        d.settle("nl-d", State::Acted, vec!["paused".into()], None, Vec::new());
        assert!(matches!(d.cancel("nl-d"), Cancelled::Settled(r) if r.state == State::Acted));
        assert!(matches!(d.cancel("nl-x"), Cancelled::Unknown));
    }

    #[tokio::test(start_paused = true)]
    async fn settle_is_once_and_settled_records_expire() {
        let d: Desk<()> = Desk::default();
        d.insert(rec("nl-e", 1), (), None);
        let Claim::Claimed(..) = d.claim_go("nl-e", caller(1, ClientKind::Unknown)) else { panic!() };
        assert_eq!(d.settle("nl-e", State::Stale, vec![], Some("gone".into()), Vec::new()).unwrap().state, State::Stale);
        assert_eq!(d.settle("nl-e", State::Acted, vec![], None, Vec::new()).unwrap().state, State::Stale, "first terminal wins");
        tokio::time::advance(SETTLED_KEEP + Duration::from_secs(1)).await;
        assert!(d.get("nl-e").is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn later_only_lengthens() {
        let d: Desk<()> = Desk::default();
        d.insert(rec("nl-f", 1), (), None);
        let r = d.get("nl-f").unwrap();
        assert!(matches!(d.later("nl-f", r.deadline - Duration::from_secs(1), |_| None), Later::NotLater(_)));
        assert!(matches!(d.later("nl-f", r.deadline, |_| None), Later::NotLater(_)));
        match d.later("nl-f", r.deadline + Duration::from_secs(10), |_| None) {
            Later::Moved(m) => {
                assert_eq!(m.in_secs(Instant::now()), 15);
                assert_eq!((m.at - r.at).num_seconds(), 10);
            }
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn cancel_all_names_the_daemon() {
        let d: Desk<()> = Desk::default();
        d.insert(rec("nl-g", 1), (), None);
        d.insert(rec("nl-h", 2), (), None);
        let out = d.cancel_all(By::Daemon, Some("the daemon stopped before acting".into()));
        assert_eq!(out.len(), 2);
        assert!(out.iter().all(|r| r.state == State::Cancelled && r.by == Some(By::Daemon) && r.reason.is_some()));
        assert_eq!(d.live_count(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_closed_desk_takes_nothing_new_and_claims_nothing() {
        let d: Desk<u8> = Desk::default();
        d.insert(rec("nl-c1", 1), 1, None);
        let gone = d.close("the daemon is stopping");
        assert_eq!(gone.len(), 1);
        assert_eq!((gone[0].state, gone[0].by), (State::Cancelled, Some(By::Daemon)));
        assert!(d.is_closed());
        assert!(!d.insert(rec("nl-c2", 1), 2, None), "nothing new once closed");
        assert!(d.get("nl-c2").is_none());
        assert!(matches!(d.claim_go("nl-c1", caller(1, ClientKind::Djc)), Claim::Settled(r) if r.state == State::Cancelled));
        assert!(d.close("again").is_empty(), "idempotent");
    }

    #[test]
    fn a_batch_counts_its_immediate_steps_only() {
        let s = |state: StepState| Step { state, text: String::new(), deferred: false };
        let d = |state: StepState| Step { state, text: String::new(), deferred: true };
        use StepState::{Acted as A, Armed as M, Refused as R, Stale as S};
        assert_eq!(batch_state(&[s(A), s(A)]), State::Acted);
        assert_eq!(batch_state(&[s(A), d(M)]), State::Acted, "an armed deferred step does not stop acted");
        assert_eq!(batch_state(&[d(M)]), State::Acted, "only deferred plans, all armed");
        assert_eq!(batch_state(&[d(A), d(M)]), State::Acted);
        assert_eq!(batch_state(&[s(A), s(S)]), State::Partial);
        assert_eq!(batch_state(&[s(A), s(R)]), State::Partial);
        assert_eq!(batch_state(&[d(M), s(S)]), State::Stale, "no immediate step acted, though one is armed");
        assert_eq!(batch_state(&[s(S), d(S)]), State::Stale);
        assert_eq!(batch_state(&[s(S), s(S)]), State::Stale);
        assert_eq!(batch_state(&[s(R), s(S)]), State::Stale);
        assert_eq!(batch_state(&[s(R)]), State::Refused);
        assert_eq!(batch_state(&[s(R), d(M)]), State::Refused, "every immediate step refused");
        assert_eq!(StepState::Armed.as_str(), "armed");
    }

    /// The deadline and a cancel race on many threads: exactly one terminal state
    /// every time, and the payload is handed out at most once.
    #[test]
    fn cancel_and_claim_race_has_one_winner() {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_time().build().unwrap();
        rt.block_on(async {
            for i in 0..1000 {
                let d: Arc<Desk<u32>> = Arc::new(Desk::default());
                let id = format!("nl-{i}");
                d.insert(rec(&id, 1), i, None);
                let (d1, d2, id1, id2) = (d.clone(), d.clone(), id.clone(), id.clone());
                let go = tokio::spawn(async move { d1.claim_go(&id1, Caller { owner: 1, kind: ClientKind::Unknown }) });
                let no = tokio::spawn(async move { d2.cancel(&id2) });
                let (go, no) = (go.await.unwrap(), no.await.unwrap());
                let claimed = matches!(go, Claim::Claimed(..));
                let cancelled = matches!(no, Cancelled::Now(_));
                assert!(claimed ^ cancelled, "iteration {i}: exactly one decides");
                if claimed {
                    d.settle(&id, State::Acted, vec![], None, Vec::new());
                }
                let fin = d.get(&id).unwrap().state;
                assert_eq!(fin, if claimed { State::Acted } else { State::Cancelled });
            }
        });
    }
}
