//! `djc` and announce-then-act (`docs/design/announce-then-act.md` section 7).
//!
//! An action asked in plain words (or `clear`, `remove`, `restore`) is ANNOUNCED
//! by the daemon: djc prints what will happen and when, and exits 0 at once. The
//! daemon acts at the deadline unless someone says no. Nothing here reads stdin,
//! so no agent ever hangs on a prompt.
//!
//! ## Go, and why only within one invocation
//!
//! djc declares itself (`hypodj_client djc`) on its one connection. The daemon
//! counts a `go` only from the connection that made the announcement or from a
//! listening surface (dj-gui, djg, djq). djc's connection closes when it exits, so
//! `djc "<request>" --go` (announce, then go, on one connection) is how djc cuts its
//! own countdown short. `djc go <id>` from a later invocation is a new connection:
//! the daemon refuses it, the countdown continues, and djc exits
//! [`EXIT_GO_REFUSED`]. The declared kind is a convention, not a security boundary.
//!
//! ## JSON (`--json`), schema `hypodj.announce.v1`
//!
//! One object per call, every key always present (null when it does not apply):
//!
//! ```text
//! schema         "hypodj.announce.v1"
//! ok             bool, true when exit is 0
//! exit           the process exit code
//! error          null | "usage" | "io" | "refused" | "cancelled" | "too-late"
//!                | "unknown-id" | "stale" | "refused-at-act" | "lost" | "go-refused"
//!                | "partial"
//! message        the human sentence
//! announcements  [{id, state, kind, say, will, at, in_secs, origin, via, by,
//!                  result, reason, steps}], empty for an answered question;
//!                `state` is acted (every step did something: acted, fired or
//!                armed; a step that changed nothing, zero rows or an
//!                allow with no held filter, reads stale), partial
//!                (some did, some did not), stale (no step did anything:
//!                nothing happened and nothing will), refused,
//!                cancelled, announced or acting; `steps` is [{state: acted | armed | stale | refused,
//!                text}], one per step in order once the act ran, else []; `armed`
//!                is a deferred plan still waiting for its own trigger
//! ```
//!
//! ## Exit codes (stable)
//!
//! 0 ok, 1 io, 2 usage, 3 not announced (the daemon refused the request), 10
//! cancelled, 11 too late, 12 unknown id, 13 stale, 14 refused at act time, 15
//! lost (the daemon went away before a terminal state), 16 go refused, 17
//! partial (some steps acted, some did not: see `steps`).

use std::time::Duration;

use hypodj_client::announce::{self, Announcement};
use hypodj_client::mpd::{MpdConn, MpdError};
use hypodj_client::nl;
use serde_json::{json, Value};

pub const SCHEMA: &str = "hypodj.announce.v1";

pub const EXIT_OK: i32 = 0;
pub const EXIT_IO: i32 = 1;
pub const EXIT_USAGE: i32 = 2;
pub const EXIT_NOT_ANNOUNCED: i32 = 3;
pub const EXIT_CANCELLED: i32 = 10;
pub const EXIT_TOO_LATE: i32 = 11;
pub const EXIT_UNKNOWN_ID: i32 = 12;
pub const EXIT_STALE: i32 = 13;
pub const EXIT_REFUSED_AT_ACT: i32 = 14;
pub const EXIT_LOST: i32 = 15;
pub const EXIT_GO_REFUSED: i32 = 16;
pub const EXIT_PARTIAL: i32 = 17;

/// The longest `--in` (the daemon's own maximum countdown).
pub const MAX_IN_SECS: u64 = 300;
/// How often `--wait` asks where an announcement stands.
pub const WAIT_TICK: Duration = Duration::from_millis(200);

/// The announce flags, wherever they appear on the command line.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Opts {
    pub json: bool,
    pub wait: bool,
    pub go: bool,
    /// `--in <secs>`, raw until [`Opts::in_secs`] checks it.
    pub in_raw: Option<String>,
}

impl Opts {
    /// The checked `--in`: whole seconds in `1..=300`.
    pub fn in_secs(&self) -> Result<Option<u64>, String> {
        match &self.in_raw {
            None => Ok(None),
            Some(v) => match v.parse::<u64>() {
                Ok(n) if (1..=MAX_IN_SECS).contains(&n) => Ok(Some(n)),
                _ => Err(format!("--in needs whole seconds from 1 to {MAX_IN_SECS}, got {v:?}")),
            },
        }
    }
}

/// What one djc call did: its exit code, the human text, and the records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub exit: i32,
    pub error: Option<&'static str>,
    pub message: String,
    pub announcements: Vec<Announcement>,
}

impl Report {
    fn new(exit: i32, error: Option<&'static str>, message: impl Into<String>, announcements: Vec<Announcement>) -> Self {
        Self { exit, error, message: message.into(), announcements }
    }

    pub fn usage(msg: impl Into<String>) -> Self {
        Self::new(EXIT_USAGE, Some("usage"), msg, Vec::new())
    }

    pub fn io(e: &MpdError) -> Self {
        Self::new(EXIT_IO, Some("io"), e.to_string(), Vec::new())
    }

    /// The daemon refused the request: nothing was announced.
    pub fn refused(ack: &str) -> Self {
        Self::new(EXIT_NOT_ANNOUNCED, Some("refused"), nl::map_ack_reason(ack), Vec::new())
    }

    /// A question answered at once: nothing to announce.
    pub fn answered(text: impl Into<String>) -> Self {
        Self::new(EXIT_OK, None, text, Vec::new())
    }

    /// The `hypodj.announce.v1` object.
    pub fn json(&self) -> Value {
        json!({
            "schema": SCHEMA,
            "ok": self.exit == EXIT_OK,
            "exit": self.exit,
            "error": self.error,
            "message": self.message,
            "announcements": self.announcements.iter().map(record_json).collect::<Vec<_>>(),
        })
    }

    /// The text a person reads: the message, each step of a batch that has more
    /// than one (acted, armed, stale or refused, with its line), then how to say
    /// no to anything live.
    pub fn text(&self) -> String {
        let mut out = self.message.clone();
        for a in &self.announcements {
            if a.steps.len() > 1 {
                for (i, (state, text)) in a.steps.iter().enumerate() {
                    out.push_str(&format!("\n  step {}: {state}: {text}", i + 1));
                }
            }
        }
        for a in self.announcements.iter().filter(|a| a.is_live()) {
            out.push_str(&format!("\n  id {}  (say no: djc cancel {})", a.id, a.id));
        }
        out
    }
}

fn record_json(a: &Announcement) -> Value {
    json!({
        "id": a.id,
        "state": a.state,
        "kind": a.kind,
        "say": a.say,
        "will": a.will,
        "at": a.at,
        "in_secs": a.in_secs,
        "origin": a.origin,
        "via": a.via,
        "by": a.by,
        "result": a.result,
        "reason": a.reason,
        "steps": a.steps.iter().map(|(state, text)| json!({"state": state, "text": text})).collect::<Vec<_>>(),
    })
}

/// The exit code and error for where one announcement stands.
pub fn outcome(a: &Announcement) -> (i32, Option<&'static str>) {
    match a.state.as_str() {
        "cancelled" => (EXIT_CANCELLED, Some("cancelled")),
        "stale" => (EXIT_STALE, Some("stale")),
        "refused" => (EXIT_REFUSED_AT_ACT, Some("refused-at-act")),
        "partial" => (EXIT_PARTIAL, Some("partial")),
        _ => (EXIT_OK, None),
    }
}

fn settled(a: Announcement) -> Report {
    let (exit, error) = outcome(&a);
    Report::new(exit, error, a.state_line(), vec![a])
}

/// The daemon side of a djc call, so tests can stand in for the socket.
pub trait Wire {
    /// One command line and its reply.
    fn send(&mut self, line: &str) -> Result<Vec<(String, String)>, MpdError>;
    /// Wait one `--wait` tick.
    fn tick(&mut self);
}

impl Wire for MpdConn {
    fn send(&mut self, line: &str) -> Result<Vec<(String, String)>, MpdError> {
        // A translate may wait on the local model; every other line keeps the
        // short bound.
        if line.starts_with("nl \"") {
            self.command_waiting(line, nl::NL_TIMEOUT)
        } else {
            self.command(line)
        }
    }

    fn tick(&mut self) {
        std::thread::sleep(WAIT_TICK);
    }
}

/// Say what this connection is. An older daemon that does not know the verb
/// answers an ACK, which changes nothing here.
pub fn declare(w: &mut dyn Wire) -> Result<(), MpdError> {
    match w.send("hypodj_client djc") {
        Ok(_) | Err(MpdError::Ack(_)) => Ok(()),
        Err(e) => Err(e),
    }
}

/// After the request (`nl "<phrase>"` or `plan announce ...`) came back as an
/// announcement: lengthen (`--in`), go (`--go`) or wait (`--wait`) on the same
/// connection, and report.
pub fn follow(w: &mut dyn Wire, reply: &[(String, String)], opts: &Opts) -> Report {
    let Some(mut a) = announce::from_pairs(reply).into_iter().next() else {
        return Report::new(EXIT_NOT_ANNOUNCED, Some("refused"), "the daemon announced nothing", Vec::new());
    };
    if let Ok(Some(secs)) = opts.in_secs() {
        if secs < a.in_secs {
            // Never a quiet shortening: say no to it and say why.
            let _ = w.send(&format!("nl cancel {}", a.id));
            return Report::usage(format!(
                "--in {secs} is shorter than this kind's countdown ({} s); only --go cuts it short. Nothing will happen.",
                a.in_secs
            ));
        }
        if secs > a.in_secs {
            match w.send(&format!("nl later {} {secs}", a.id)) {
                Ok(p) => {
                    if let Some(l) = announce::from_pairs(&p).into_iter().next() {
                        a = l;
                    }
                }
                Err(MpdError::Ack(m)) => return Report::new(EXIT_USAGE, Some("usage"), m, vec![a]),
                Err(e) => return lost(&e, a),
            }
        }
    }
    if opts.go {
        return go_on(w, &a.id, opts.wait);
    }
    if opts.wait {
        return wait(w, a);
    }
    Report::new(EXIT_OK, None, a.countdown_line(), vec![a])
}

fn lost(e: &MpdError, a: Announcement) -> Report {
    match e {
        MpdError::Ack(m) => Report::new(EXIT_IO, Some("io"), m.clone(), vec![a]),
        _ => Report::new(
            EXIT_LOST,
            Some("lost"),
            format!("the daemon went away before it settled ({e}); nothing acts after a restart"),
            vec![a],
        ),
    }
}

/// Block (no stdin) until `a` reaches a terminal state.
pub fn wait(w: &mut dyn Wire, mut a: Announcement) -> Report {
    loop {
        if a.is_terminal() {
            return settled(a);
        }
        w.tick();
        match w.send(&format!("nl status {}", a.id)) {
            Ok(p) => match announce::from_pairs(&p).into_iter().next() {
                Some(next) => a = next,
                None => return lost(&MpdError::Io("an empty status".into()), a),
            },
            Err(MpdError::Ack(m)) if m == announce::NO_ANNOUNCEMENT => {
                return lost(&MpdError::Io("the daemon no longer knows it (restarted?)".into()), a)
            }
            Err(e) => return lost(&e, a),
        }
    }
}

fn go_on(w: &mut dyn Wire, id: &str, then_wait: bool) -> Report {
    match w.send(&format!("nl go {id}")) {
        Ok(p) => match announce::from_pairs(&p).into_iter().next() {
            Some(a) if then_wait => wait(w, a),
            Some(a) if a.is_terminal() => settled(a),
            Some(a) => Report::new(EXIT_OK, None, a.state_line(), vec![a]),
            None => Report::new(EXIT_UNKNOWN_ID, Some("unknown-id"), announce::NO_ANNOUNCEMENT, Vec::new()),
        },
        Err(MpdError::Ack(m)) if m.starts_with(announce::GO_REFUSED_PREFIX) => Report::new(
            EXIT_GO_REFUSED,
            Some("go-refused"),
            format!(
                "{m}. djc goes only on an announcement made in the same invocation \
                 (djc \"<request>\" --go); the countdown continues"
            ),
            Vec::new(),
        ),
        Err(MpdError::Ack(m)) if m == announce::NO_ANNOUNCEMENT => unknown(id),
        Err(MpdError::Ack(m)) => Report::new(EXIT_IO, Some("io"), m, Vec::new()),
        Err(e) => Report::io(&e),
    }
}

fn unknown(id: &str) -> Report {
    Report::new(
        EXIT_UNKNOWN_ID,
        Some("unknown-id"),
        format!("no such announcement: {id} (it acted, was cancelled more than 10 minutes ago, or never existed)"),
        Vec::new(),
    )
}

/// `djc go <id>` from its own invocation: almost always someone else's
/// announcement, which the daemon refuses (exit 16).
pub fn go(w: &mut dyn Wire, id: &str, opts: &Opts) -> Report {
    go_on(w, id, opts.wait)
}

/// `djc cancel <id>` or, with no id, every live announcement.
pub fn cancel(w: &mut dyn Wire, id: Option<&str>) -> Report {
    let Some(id) = id else {
        return match w.send("nl cancel") {
            Ok(p) => {
                let all = announce::from_pairs(&p);
                let msg = match all.len() {
                    0 => "nothing was announced; nothing to cancel".to_string(),
                    1 => format!("cancelled 1: {}", all[0].say),
                    n => format!("cancelled {n}"),
                };
                Report::new(EXIT_OK, None, msg, all)
            }
            Err(e) => Report::io(&e),
        };
    };
    match w.send(&format!("nl cancel {id}")) {
        Ok(p) => match announce::from_pairs(&p).into_iter().next() {
            Some(a) if a.too_late() => Report::new(
                EXIT_TOO_LATE,
                Some("too-late"),
                format!("too late, it already acted: {}", a.state_line()),
                vec![a],
            ),
            // Cancelled now, or it settled without acting: either way it will not
            // happen, which is what a cancel asks.
            Some(a) => Report::new(EXIT_OK, None, a.state_line(), vec![a]),
            None => unknown(id),
        },
        Err(MpdError::Ack(m)) if m == announce::NO_ANNOUNCEMENT => unknown(id),
        Err(e) => Report::io(&e),
    }
}

/// `djc status <id> [--wait]`.
pub fn status(w: &mut dyn Wire, id: &str, opts: &Opts) -> Report {
    match w.send(&format!("nl status {id}")) {
        Ok(p) => match announce::from_pairs(&p).into_iter().next() {
            Some(a) if opts.wait => wait(w, a),
            Some(a) if a.is_terminal() => {
                // Reading a record is a success; its state is in the JSON.
                Report::new(EXIT_OK, None, a.state_line(), vec![a])
            }
            Some(a) => Report::new(EXIT_OK, None, a.state_line(), vec![a]),
            None => unknown(id),
        },
        Err(MpdError::Ack(m)) if m == announce::NO_ANNOUNCEMENT => unknown(id),
        Err(e) => Report::io(&e),
    }
}

/// `djc pending`: every announcement still counting down.
pub fn pending(w: &mut dyn Wire) -> Report {
    match w.send("nl status") {
        Ok(p) => {
            let live: Vec<Announcement> = announce::from_pairs(&p).into_iter().filter(|a| a.is_live()).collect();
            let msg = if live.is_empty() {
                "nothing is announced".to_string()
            } else {
                live.iter().map(|a| a.countdown_line()).collect::<Vec<_>>().join("\n")
            };
            Report::new(EXIT_OK, None, msg, live)
        }
        Err(e) => Report::io(&e),
    }
}

/// Print a report the way the flags ask, and return its exit code.
pub fn print(r: &Report, json: bool) -> i32 {
    if json {
        println!("{}", r.json());
    } else {
        println!("{}", r.text());
    }
    r.exit
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    /// A scripted daemon: each `send` pops the next canned reply and records the line.
    #[derive(Default)]
    struct Fake {
        replies: VecDeque<Result<Vec<(String, String)>, MpdError>>,
        sent: Vec<String>,
        ticks: usize,
    }

    impl Wire for Fake {
        fn send(&mut self, line: &str) -> Result<Vec<(String, String)>, MpdError> {
            self.sent.push(line.to_string());
            self.replies.pop_front().unwrap_or_else(|| Err(MpdError::Io("no reply scripted".into())))
        }
        fn tick(&mut self) {
            self.ticks += 1;
        }
    }

    fn rec(id: &str, state: &str, extra: &[(&str, &str)]) -> Vec<(String, String)> {
        let mut p: Vec<(String, String)> = [
            ("nl_id", id),
            ("nl_state", state),
            ("nl_kind", "playback"),
            ("nl_say", "pause playback now"),
            ("nl_will", "pause playback now"),
            ("nl_at", "2026-12-14T23:00:30Z"),
            ("nl_in_secs", if state == "announced" { "5" } else { "0" }),
            ("nl_origin", "nl:rules"),
            ("nl_via", "rules"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        p.extend(extra.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        p
    }

    fn fake(replies: Vec<Result<Vec<(String, String)>, MpdError>>) -> Fake {
        Fake { replies: replies.into(), ..Fake::default() }
    }

    const ID: &str = "nl-3f9c2a61d0b8e47a";

    /// THE GOLDEN: the v1 object, key for key. A change here is a contract change.
    #[test]
    fn golden_announced_json() {
        let mut w = fake(vec![]);
        let r = follow(&mut w, &rec(ID, "announced", &[]), &Opts::default());
        let want: Value = serde_json::from_str(
            r#"{
              "schema": "hypodj.announce.v1",
              "ok": true,
              "exit": 0,
              "error": null,
              "message": "LOCAL",
              "announcements": [{
                "id": "nl-3f9c2a61d0b8e47a",
                "state": "announced",
                "kind": "playback",
                "say": "pause playback now",
                "will": ["pause playback now"],
                "at": "2026-12-14T23:00:30Z",
                "in_secs": 5,
                "origin": "nl:rules",
                "via": "rules",
                "by": null,
                "result": [],
                "reason": null,
                "steps": []
              }]
            }"#,
        )
        .unwrap();
        // The human message carries the deadline in this machine's local time with
        // its offset ("23:00:30 +00:00"); the machine key `at` stays UTC.
        let mut want = want;
        let local = announce::from_pairs(&rec(ID, "announced", &[])).remove(0).at_clock();
        want["message"] = Value::String(format!("pause playback now in 5 s (at {local})"));
        assert!(local.starts_with(|c: char| c.is_ascii_digit()) && (local.contains(" +") || local.contains(" -")), "{local}");
        assert_eq!(r.json(), want);
        assert!(w.sent.is_empty(), "announcing returns at once");
    }

    #[test]
    fn golden_cancelled_json() {
        let mut w = fake(vec![Ok(rec(ID, "cancelled", &[("nl_by", "cancel")]))]);
        let r = wait(&mut w, announce::from_pairs(&rec(ID, "announced", &[])).remove(0));
        let want: Value = serde_json::from_str(
            r#"{
              "schema": "hypodj.announce.v1",
              "ok": false,
              "exit": 10,
              "error": "cancelled",
              "message": "cancelled: pause playback now",
              "announcements": [{
                "id": "nl-3f9c2a61d0b8e47a",
                "state": "cancelled",
                "kind": "playback",
                "say": "pause playback now",
                "will": ["pause playback now"],
                "at": "2026-12-14T23:00:30Z",
                "in_secs": 0,
                "origin": "nl:rules",
                "via": "rules",
                "by": "cancel",
                "result": [],
                "reason": null,
                "steps": []
              }]
            }"#,
        )
        .unwrap();
        assert_eq!(r.json(), want);
    }

    #[test]
    fn every_key_is_always_present() {
        for r in [Report::usage("x"), Report::refused("not understood"), Report::answered("3 favorites")] {
            let j = r.json();
            for k in ["schema", "ok", "exit", "error", "message", "announcements"] {
                assert!(j.get(k).is_some(), "{k} in {j}");
            }
        }
    }

    #[test]
    fn wait_exits_with_the_terminal_state() {
        let cases = [
            ("acted", &[("nl_by", "deadline"), ("nl_result", "paused")][..], EXIT_OK, None),
            ("cancelled", &[("nl_by", "cancel")][..], EXIT_CANCELLED, Some("cancelled")),
            ("stale", &[("nl_reason", "plan no longer valid: the queue changed")][..], EXIT_STALE, Some("stale")),
            ("refused", &[("nl_reason", "door not configured")][..], EXIT_REFUSED_AT_ACT, Some("refused-at-act")),
        ];
        for (state, extra, code, err) in cases {
            let mut w = fake(vec![Ok(rec(ID, "announced", &[])), Ok(rec(ID, "acting", &[])), Ok(rec(ID, state, extra))]);
            let opts = Opts { wait: true, ..Opts::default() };
            let r = follow(&mut w, &rec(ID, "announced", &[]), &opts);
            assert_eq!((r.exit, r.error), (code, err), "{state}");
            assert_eq!(w.ticks, 3, "polled until terminal, without reading stdin");
        }
    }

    /// A batch some of whose steps acted and some did not: `--wait` exits 17, the
    /// JSON carries every step, and a cancel afterwards is too late.
    #[test]
    fn a_partial_batch_is_exit_17_with_its_steps() {
        let partial = rec(
            ID,
            "partial",
            &[
                ("nl_by", "deadline"),
                ("nl_result", "removed 1 track"),
                ("nl_reason", "plan no longer valid: step 2 of 2: a row it named left the queue before it ran; the steps after it did not run"),
                ("nl_step", "acted"),
                ("nl_step_text", "removed 1 track"),
                ("nl_step", "stale"),
                ("nl_step_text", "a row it named left the queue before it ran"),
            ],
        );
        let mut w = fake(vec![Ok(partial.clone())]);
        let r = follow(&mut w, &rec(ID, "announced", &[]), &Opts { wait: true, ..Opts::default() });
        assert_eq!((r.exit, r.error), (EXIT_PARTIAL, Some("partial")));
        let j = r.json();
        assert_eq!(j["exit"], 17);
        assert_eq!(j["announcements"][0]["state"], "partial");
        assert_eq!(
            j["announcements"][0]["steps"],
            json!([
                {"state": "acted", "text": "removed 1 track"},
                {"state": "stale", "text": "a row it named left the queue before it ran"}
            ])
        );
        assert!(r.message.starts_with("partly done (1 of 2 steps)"), "{}", r.message);
        let mut w = fake(vec![Ok(partial)]);
        assert_eq!(cancel(&mut w, Some(ID)).exit, EXIT_TOO_LATE, "it acted in part: too late to say no");
    }

    /// A step that ran but changed nothing (the daemon records `removed 0 tracks` as
    /// `stale`, pinned in hypodj-core `a_step_that_changed_nothing_reads_stale`): alone
    /// it is `stale` and `--wait` exits 13; beside a step that acted it is `partial`
    /// and exits 17.
    #[test]
    fn a_zero_row_step_is_stale_or_partial_by_exit_code() {
        let stale = rec(
            ID,
            "stale",
            &[
                ("nl_by", "deadline"),
                ("nl_reason", "plan no longer valid: step 1 of 1: removed 0 tracks"),
                ("nl_step", "stale"),
                ("nl_step_text", "removed 0 tracks"),
            ],
        );
        let mut w = fake(vec![Ok(stale)]);
        let r = follow(&mut w, &rec(ID, "announced", &[]), &Opts { wait: true, ..Opts::default() });
        assert_eq!((r.exit, r.error), (EXIT_STALE, Some("stale")));
        let j = r.json();
        assert_eq!(j["exit"], 13);
        assert_eq!(j["announcements"][0]["steps"], json!([{"state": "stale", "text": "removed 0 tracks"}]));

        let partial = rec(
            ID,
            "partial",
            &[
                ("nl_by", "deadline"),
                ("nl_result", "removed 1 track"),
                ("nl_reason", "plan no longer valid: step 2 of 2: removed 0 tracks"),
                ("nl_step", "acted"),
                ("nl_step_text", "removed 1 track"),
                ("nl_step", "stale"),
                ("nl_step_text", "removed 0 tracks"),
            ],
        );
        let mut w = fake(vec![Ok(partial)]);
        let r = follow(&mut w, &rec(ID, "announced", &[]), &Opts { wait: true, ..Opts::default() });
        assert_eq!((r.exit, r.error), (EXIT_PARTIAL, Some("partial")));
        let j = r.json();
        assert_eq!(j["exit"], 17);
        assert_eq!(
            j["announcements"][0]["steps"],
            json!([
                {"state": "acted", "text": "removed 1 track"},
                {"state": "stale", "text": "removed 0 tracks"}
            ])
        );
    }

    /// An immediate step that acted and a deferred plan still armed: exit 0, the
    /// JSON says `armed`, and the text lists both steps.
    #[test]
    fn an_armed_deferred_step_is_listed_and_does_not_stop_acted() {
        let acted = rec(
            ID,
            "acted",
            &[
                ("nl_by", "deadline"),
                ("nl_step", "acted"),
                ("nl_step_text", "removed 1 track"),
                ("nl_step", "armed"),
                ("nl_step_text", "armed (plan 4): it acts on its own trigger; plan cancel 4 stops it"),
            ],
        );
        let mut w = fake(vec![Ok(acted)]);
        let r = follow(&mut w, &rec(ID, "announced", &[]), &Opts { wait: true, ..Opts::default() });
        assert_eq!(r.exit, EXIT_OK);
        assert_eq!(r.json()["announcements"][0]["steps"][1]["state"], "armed");
        let text = r.text();
        assert!(text.contains("step 1: acted: removed 1 track"), "{text}");
        assert!(text.contains("step 2: armed: armed (plan 4)"), "{text}");
    }

    #[test]
    fn a_lost_daemon_is_exit_15() {
        let mut w = fake(vec![Err(MpdError::Io("connection closed by server".into()))]);
        let r = follow(&mut w, &rec(ID, "announced", &[]), &Opts { wait: true, ..Opts::default() });
        assert_eq!((r.exit, r.error), (EXIT_LOST, Some("lost")));
        let mut w = fake(vec![Err(MpdError::Ack(announce::NO_ANNOUNCEMENT.into()))]);
        let r = follow(&mut w, &rec(ID, "announced", &[]), &Opts { wait: true, ..Opts::default() });
        assert_eq!(r.exit, EXIT_LOST);
    }

    #[test]
    fn go_in_the_same_invocation_and_refused_from_another() {
        let mut w = fake(vec![Ok(rec(ID, "acted", &[("nl_by", "go"), ("nl_result", "paused")]))]);
        let r = follow(&mut w, &rec(ID, "announced", &[]), &Opts { go: true, ..Opts::default() });
        assert_eq!((r.exit, r.message.as_str()), (EXIT_OK, "paused"));
        assert_eq!(w.sent, [format!("nl go {ID}")]);

        let refused = "go refused: only the connection that announced it or a listening surface (dj-gui, djg, djq) may cut its countdown short; it continues";
        let mut w = fake(vec![Err(MpdError::Ack(refused.into()))]);
        let r = go(&mut w, ID, &Opts::default());
        assert_eq!((r.exit, r.error), (EXIT_GO_REFUSED, Some("go-refused")));
        assert!(r.message.contains("same invocation"), "{}", r.message);

        let mut w = fake(vec![Err(MpdError::Ack(announce::NO_ANNOUNCEMENT.into()))]);
        assert_eq!(go(&mut w, ID, &Opts::default()).exit, EXIT_UNKNOWN_ID);
    }

    #[test]
    fn cancel_codes() {
        let mut w = fake(vec![Ok(rec(ID, "cancelled", &[("nl_by", "cancel")]))]);
        assert_eq!(cancel(&mut w, Some(ID)).exit, EXIT_OK);
        let mut w = fake(vec![Ok(rec(ID, "acted", &[("nl_by", "deadline")]))]);
        assert_eq!(cancel(&mut w, Some(ID)).error, Some("too-late"));
        let mut w = fake(vec![Ok(rec(ID, "acting", &[("nl_by", "deadline")]))]);
        assert_eq!(cancel(&mut w, Some(ID)).exit, EXIT_TOO_LATE);
        let mut w = fake(vec![Ok(rec(ID, "stale", &[]))]);
        assert_eq!(cancel(&mut w, Some(ID)).exit, EXIT_OK, "it will not happen");
        let mut w = fake(vec![Err(MpdError::Ack(announce::NO_ANNOUNCEMENT.into()))]);
        assert_eq!(cancel(&mut w, Some(ID)).exit, EXIT_UNKNOWN_ID);
        let mut both = rec(ID, "cancelled", &[]);
        both.extend(rec("nl-bb", "cancelled", &[]));
        let mut w = fake(vec![Ok(both)]);
        let r = cancel(&mut w, None);
        assert_eq!((r.exit, r.announcements.len(), r.message.as_str()), (EXIT_OK, 2, "cancelled 2"));
        assert_eq!(w.sent, ["nl cancel"]);
    }

    #[test]
    fn in_lengthens_and_never_shortens() {
        let mut w = fake(vec![Ok(rec(ID, "announced", &[("nl_in_secs", "60")]))]);
        let opts = Opts { in_raw: Some("60".into()), ..Opts::default() };
        let r = follow(&mut w, &rec(ID, "announced", &[]), &opts);
        assert_eq!(w.sent, [format!("nl later {ID} 60")]);
        assert_eq!(r.exit, EXIT_OK);

        let mut w = fake(vec![Ok(rec(ID, "cancelled", &[]))]);
        let opts = Opts { in_raw: Some("2".into()), ..Opts::default() };
        let r = follow(&mut w, &rec(ID, "announced", &[]), &opts);
        assert_eq!(r.exit, EXIT_USAGE);
        assert_eq!(w.sent, [format!("nl cancel {ID}")], "a refused --in leaves nothing behind");

        for bad in ["0", "301", "soon", "-4"] {
            assert!(Opts { in_raw: Some(bad.into()), ..Opts::default() }.in_secs().is_err(), "{bad}");
        }
    }

    #[test]
    fn status_and_pending() {
        let mut w = fake(vec![Ok(rec(ID, "stale", &[("nl_reason", "the queue changed")]))]);
        let r = status(&mut w, ID, &Opts::default());
        assert_eq!(r.exit, EXIT_OK, "reading a record succeeds; its state is in the JSON");
        assert_eq!(r.json()["announcements"][0]["state"], "stale");
        let mut both = rec(ID, "announced", &[]);
        both.extend(rec("nl-bb", "acted", &[]));
        let mut w = fake(vec![Ok(both)]);
        let r = pending(&mut w);
        assert_eq!(r.announcements.len(), 1, "only what is still counting down");
        let mut w = fake(vec![Err(MpdError::Ack(announce::NO_ANNOUNCEMENT.into()))]);
        assert_eq!(status(&mut w, ID, &Opts::default()).exit, EXIT_UNKNOWN_ID);
    }

    #[test]
    fn a_refused_request_is_exit_3() {
        let r = Report::refused("not understood");
        assert_eq!((r.exit, r.error), (EXIT_NOT_ANNOUNCED, Some("refused")));
    }
}
