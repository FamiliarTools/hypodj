//! Announce, then act: the one reading of the daemon's announcement records
//! (`docs/design/announce-then-act.md` section 6) that every surface uses, so no
//! surface parses or words an announcement twice.
//!
//! A record is a run of `nl_*` pairs that starts at `nl_id`. A reply may hold
//! several (`nl status`, `nl cancel` with no id).

/// One announcement as the daemon described it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Announcement {
    pub id: String,
    /// `announced`, `acting`, `acted`, `partial`, `cancelled`, `stale` or `refused`.
    pub state: String,
    /// `playback`, `queue`, `timer`, `station` or `library`.
    pub kind: String,
    /// The one human sentence, without time words.
    pub say: String,
    /// One line per step.
    pub will: Vec<String>,
    /// The deadline, RFC 3339 UTC to the second.
    pub at: String,
    /// Whole seconds left when the reply was built.
    pub in_secs: u64,
    pub origin: String,
    pub via: String,
    /// What ended the countdown, once settled.
    pub by: Option<String>,
    /// What the act did, once acted.
    pub result: Vec<String>,
    /// Why it was stale, refused or cancelled by the daemon.
    pub reason: Option<String>,
    /// Each step of the act once it ran, in order: (`acted` | `armed` | `stale` |
    /// `refused`, its line). `armed` is a deferred plan still waiting for its own
    /// trigger.
    pub steps: Vec<(String, String)>,
}

impl Announcement {
    /// Still counting down.
    pub fn is_live(&self) -> bool {
        self.state == "announced"
    }

    /// In one of the four terminal states.
    pub fn is_terminal(&self) -> bool {
        matches!(self.state.as_str(), "acted" | "partial" | "cancelled" | "stale" | "refused")
    }

    /// The act started or ran, so a no comes too late.
    pub fn too_late(&self) -> bool {
        matches!(self.state.as_str(), "acting" | "acted" | "partial")
    }

    /// The deadline for the human line: this machine's local time with its
    /// explicit UTC offset (`19:44:15 +00:00`, `20:44:15 +01:00`), so a reader,
    /// person or agent, cannot mistake the zone. `at` itself stays RFC 3339 UTC for
    /// machines. `at` unchanged when it is not the expected shape.
    pub fn at_clock(&self) -> String {
        match epoch_of(&self.at) {
            Some(e) => zoned(e, local_offset(e).unwrap_or(0)),
            None => self.at.clone(),
        }
    }

    /// The line a person reads while it counts down.
    pub fn countdown_line(&self) -> String {
        format!("{} in {} s (at {})", self.say, self.in_secs, self.at_clock())
    }

    /// The line a person reads once it has settled (or where it stands now).
    pub fn state_line(&self) -> String {
        match self.state.as_str() {
            "announced" => self.countdown_line(),
            "acting" => format!("acting now: {}", self.say),
            "acted" if self.result.is_empty() => format!("done: {}", self.say),
            "acted" => self.result.join("; "),
            "partial" => {
                // Acted (including a deferred plan that fired) and armed both did
                // something, the same count the daemon's batch rule uses.
                let did = self.steps.iter().filter(|(s, _)| s == "acted" || s == "armed").count();
                format!(
                    "partly done ({did} of {} steps): {}",
                    self.steps.len(),
                    self.reason.as_deref().unwrap_or(&self.say)
                )
            }
            "cancelled" => match &self.reason {
                Some(r) => format!("cancelled ({r}): {}", self.say),
                None => format!("cancelled: {}", self.say),
            },
            "stale" => format!("stale, nothing was done: {}", self.reason.as_deref().unwrap_or(&self.say)),
            "refused" => format!("refused, nothing was done: {}", self.reason.as_deref().unwrap_or(&self.say)),
            other => format!("{other}: {}", self.say),
        }
    }
}

/// Seconds since the Unix epoch for an RFC 3339 UTC second (`2026-12-15T21:04:13Z`),
/// or `None` when `at` is not that shape.
fn epoch_of(at: &str) -> Option<i64> {
    let (date, time) = at.split_once('T')?;
    let day = crate::support::Day::parse(date)?;
    let t = time.strip_suffix('Z').unwrap_or(time);
    let mut it = t.get(..8)?.splitn(3, ':');
    let h: i64 = it.next()?.parse().ok()?;
    let m: i64 = it.next()?.parse().ok()?;
    let s: i64 = it.next()?.parse().ok()?;
    Some(day.0 * 86_400 + h * 3600 + m * 60 + s)
}

/// `HH:MM:SS +HH:MM`: the wall clock at `offset` seconds east of UTC for an epoch
/// second, with that offset written out.
pub fn zoned(epoch: i64, offset: i64) -> String {
    let t = (epoch + offset).rem_euclid(86_400);
    let sign = if offset < 0 { '-' } else { '+' };
    let o = offset.abs();
    format!(
        "{:02}:{:02}:{:02} {sign}{:02}:{:02}",
        t / 3600,
        t / 60 % 60,
        t % 60,
        o / 3600,
        o / 60 % 60
    )
}

/// This machine's UTC offset, in seconds east, at an epoch second.
fn local_offset(epoch: i64) -> Option<i64> {
    let t: libc::time_t = epoch.try_into().ok()?;
    // SAFETY: `localtime_r` writes only into the `tm` we own and reads `t`.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let ok = unsafe { !libc::localtime_r(&t, &mut tm).is_null() };
    ok.then_some(tm.tm_gmtoff as i64)
}

/// `HH:MM:SS` in this machine's local time for an epoch second.
fn local_clock(epoch: i64) -> Option<String> {
    let t: libc::time_t = epoch.try_into().ok()?;
    // SAFETY: `localtime_r` writes only into the `tm` we own and reads `t`.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let ok = unsafe { !libc::localtime_r(&t, &mut tm).is_null() };
    ok.then(|| format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec))
}

impl Announcement {
    /// `at` as `HH:MM:SS` in local time (the countdown beside it is the surface's
    /// own, so the zone is the reader's), falling back to `at` itself when it
    /// cannot be read.
    pub fn at_local(&self) -> String {
        epoch_of(&self.at).and_then(local_clock).unwrap_or_else(|| self.at_clock())
    }

    /// The countdown a surface shows beside the sentence: "in 4 s, at 21:04:13"
    /// (`left` from the surface's own clock, `at` in local time).
    pub fn countdown(&self, left: u64) -> String {
        format!("in {left} s, at {}", self.at_local())
    }
}

/// How long a settled announcement stays on a surface after it settles, so the
/// terminal line is read before it goes.
pub const LINGER: std::time::Duration = std::time::Duration::from_secs(8);

/// One announcement as a surface shows it: the record and the moment its reply
/// arrived, so the countdown ticks against the surface's own monotonic clock
/// (immune to clock skew between hosts, design section 8).
#[derive(Debug, Clone)]
pub struct Shown {
    pub a: Announcement,
    /// When the reply carrying `a.in_secs` arrived.
    pub seen: std::time::Instant,
    /// When this surface first saw it settled.
    pub settled: Option<std::time::Instant>,
}

impl Shown {
    /// Whole seconds left on this surface's clock (ceil, never below 0).
    pub fn left(&self, now: std::time::Instant) -> u64 {
        let gone = now.saturating_duration_since(self.seen);
        let total = std::time::Duration::from_secs(self.a.in_secs);
        let rest = total.saturating_sub(gone);
        rest.as_secs() + u64::from(rest.subsec_nanos() > 0)
    }

    /// The one line a surface shows for it now: the sentence and the countdown
    /// while live, else the terminal line.
    pub fn line(&self, now: std::time::Instant) -> String {
        if self.a.is_live() {
            format!("{}, {}", self.a.say, self.a.countdown(self.left(now)))
        } else {
            self.a.state_line()
        }
    }

    /// The step lines, where a surface has room: what each step will do while
    /// live, what each did once the act ran.
    pub fn detail(&self) -> Vec<String> {
        if !self.a.steps.is_empty() {
            self.a.steps.iter().map(|(st, t)| format!("{st}: {t}")).collect()
        } else if self.a.will.len() > 1 {
            self.a.will.clone()
        } else {
            Vec::new()
        }
    }
}

/// Every announcement a surface is showing, newest first: its own and every
/// other connection's (learned from `idle announce` plus `nl status`). The one
/// place a surface keeps announcements, so the TUI and both GUIs stack, cancel
/// and settle them the same way.
#[derive(Debug, Clone, Default)]
pub struct Board {
    items: Vec<Shown>,
}

impl Board {
    /// Fold records from any reply into the board. A record already shown is
    /// updated in place (its countdown restarts from the new `in_secs`); a new
    /// LIVE record goes on top. A settled record this surface never saw live is
    /// shown only when `own` (the reply to this surface's own cancel or go), so an
    /// old settled record from `nl status` does not pop up out of nowhere.
    pub fn absorb(&mut self, recs: Vec<Announcement>, now: std::time::Instant, own: bool) {
        for a in recs {
            match self.items.iter_mut().find(|s| s.a.id == a.id) {
                Some(s) => {
                    if !a.is_live() && s.settled.is_none() {
                        s.settled = Some(now);
                    }
                    s.a = a;
                    s.seen = now;
                }
                None if a.is_live() || own || a.state == "acting" => {
                    let settled = (!a.is_live() && a.state != "acting").then_some(now);
                    self.items.insert(0, Shown { a, seen: now, settled });
                }
                None => {}
            }
        }
    }

    /// Fold a FULL `nl status` listing: as [`Board::absorb`], and a live record
    /// that the listing no longer holds (the daemon restarted, or it settled more
    /// than 10 minutes ago) leaves the board.
    pub fn sync(&mut self, recs: Vec<Announcement>, now: std::time::Instant) {
        let ids: Vec<String> = recs.iter().map(|a| a.id.clone()).collect();
        self.items.retain(|s| s.settled.is_some() || ids.contains(&s.a.id));
        self.absorb(recs, now, false);
    }

    /// Drop settled announcements whose terminal line has been shown for
    /// [`LINGER`].
    pub fn prune(&mut self, now: std::time::Instant) {
        self.items.retain(|s| s.settled.is_none_or(|t| now.saturating_duration_since(t) < LINGER));
    }

    /// Everything shown, newest first.
    pub fn items(&self) -> &[Shown] {
        &self.items
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Any announcement still counting down.
    pub fn any_live(&self) -> bool {
        self.items.iter().any(|s| s.a.is_live())
    }

    /// The newest announcement still counting down: what Esc cancels and Enter
    /// sends now.
    pub fn newest_live(&self) -> Option<&Shown> {
        self.items.iter().find(|s| s.a.is_live())
    }

    /// Forget everything (the connection dropped; the next `nl status` refills).
    pub fn clear(&mut self) {
        self.items.clear();
    }
}

/// The idle subsystem the daemon wakes on when an announcement is created,
/// lengthened or settled.
pub const IDLE_SUBSYSTEM: &str = "announce";

/// What a listening surface sends to declare itself (design section 5), so its
/// go counts on any announcement.
pub fn declare_line(kind: &str) -> String {
    format!("hypodj_client {kind}")
}

/// Every announcement record in a reply, in order.
pub fn from_pairs(pairs: &[(String, String)]) -> Vec<Announcement> {
    let mut out: Vec<Announcement> = Vec::new();
    for (k, v) in pairs {
        if k == "nl_id" {
            out.push(Announcement { id: v.clone(), ..Announcement::default() });
            continue;
        }
        let Some(a) = out.last_mut() else { continue };
        match k.as_str() {
            "nl_state" => a.state = v.clone(),
            "nl_kind" => a.kind = v.clone(),
            "nl_say" => a.say = v.clone(),
            "nl_will" => a.will.push(v.clone()),
            "nl_at" => a.at = v.clone(),
            "nl_in_secs" => a.in_secs = v.parse().unwrap_or(0),
            "nl_origin" => a.origin = v.clone(),
            "nl_via" => a.via = v.clone(),
            "nl_by" => a.by = Some(v.clone()),
            "nl_result" => a.result.push(v.clone()),
            "nl_reason" => a.reason = Some(v.clone()),
            "nl_step" => a.steps.push((v.clone(), String::new())),
            "nl_step_text" => {
                if let Some(s) = a.steps.last_mut() {
                    s.1 = v.clone();
                }
            }
            _ => {}
        }
    }
    out
}

/// True when `s` has the shape of an announcement id (`nl-<hex>`), the same test
/// the daemon's parser applies.
pub fn is_id(s: &str) -> bool {
    match s.strip_prefix("nl-") {
        Some(rest) => !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_hexdigit()),
        None => false,
    }
}

/// The ACK body the daemon sends for a `go` the go rule refuses.
pub const GO_REFUSED_PREFIX: &str = "go refused";
/// The ACK body for an id the desk does not hold.
pub const NO_ANNOUNCEMENT: &str = "no such announcement";

#[cfg(test)]
mod zone_tests {
    use super::zoned;

    /// The human line's clock: local wall time with the offset spelled out, for
    /// any offset, including negative and part-hour ones.
    #[test]
    fn the_clock_carries_its_offset() {
        let e = super::epoch_of("2026-12-14T23:00:30Z").unwrap();
        assert_eq!(zoned(e, 0), "23:00:30 +00:00");
        assert_eq!(zoned(e, 3600), "00:00:30 +01:00");
        assert_eq!(zoned(e, -3 * 3600 - 1800), "19:30:30 -03:30");
        assert_eq!(zoned(e, 5 * 3600 + 2700), "04:45:30 +05:45");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(k: &str, v: &str) -> (String, String) {
        (k.into(), v.into())
    }

    #[test]
    fn records_split_on_the_id() {
        let pairs = vec![
            p("nl_id", "nl-aa"),
            p("nl_state", "announced"),
            p("nl_kind", "playback"),
            p("nl_say", "pause playback now"),
            p("nl_will", "pause playback now"),
            p("nl_at", "2026-12-14T23:00:30Z"),
            p("nl_in_secs", "5"),
            p("nl_origin", "nl:rules"),
            p("nl_via", "rules"),
            p("nl_id", "nl-bb"),
            p("nl_state", "acted"),
            p("nl_say", "stop"),
            p("nl_by", "deadline"),
            p("nl_result", "stopped"),
        ];
        let a = from_pairs(&pairs);
        assert_eq!(a.len(), 2);
        assert!(a[0].is_live() && !a[0].is_terminal());
        let e = epoch_of("2026-12-14T23:00:30Z").unwrap();
        let line = a[0].countdown_line();
        assert_eq!(line, format!("pause playback now in 5 s (at {})", zoned(e, local_offset(e).unwrap())));
        assert!(!line.contains("UTC"), "local time with an offset, never a bare zone name: {line}");
        assert!(a[1].is_terminal() && a[1].too_late());
        assert_eq!(a[1].state_line(), "stopped");
        assert_eq!(a[1].by.as_deref(), Some("deadline"));
    }

    #[test]
    fn steps_and_partial() {
        let pairs = vec![
            p("nl_id", "nl-cc"),
            p("nl_state", "partial"),
            p("nl_say", "x, then y"),
            p("nl_reason", "step 2 of 2: gone"),
            // A shape the daemon produces: an immediate step that acted, a deferred
            // plan armed before the stale step, and the stale step.
            p("nl_step", "acted"),
            p("nl_step_text", "removed 1 track"),
            p("nl_step", "armed"),
            p("nl_step_text", "armed (plan 4): it acts on its own trigger; plan cancel 4 stops it"),
            p("nl_step", "stale"),
            p("nl_step_text", "a row it named left the queue before it ran"),
        ];
        let a = from_pairs(&pairs).remove(0);
        assert!(a.is_terminal() && a.too_late());
        assert_eq!(a.steps.len(), 3);
        assert_eq!(a.steps[1].0, "armed");
        assert_eq!(a.steps[2].0, "stale");
        assert_eq!(a.state_line(), "partly done (2 of 3 steps): step 2 of 2: gone", "acted and armed both count");
    }

    #[test]
    fn the_countdown_ticks_on_the_surface_clock_and_shows_local_time() {
        let t0 = std::time::Instant::now();
        let a = Announcement {
            id: "nl-aa".into(),
            state: "announced".into(),
            say: "pause".into(),
            at: "2026-12-15T21:04:13Z".into(),
            in_secs: 5,
            ..Default::default()
        };
        let s = Shown { a: a.clone(), seen: t0, settled: None };
        assert_eq!(s.left(t0), 5);
        assert_eq!(s.left(t0 + std::time::Duration::from_millis(1500)), 4, "ceil");
        assert_eq!(s.left(t0 + std::time::Duration::from_secs(9)), 0, "never below 0");
        let line = s.line(t0 + std::time::Duration::from_secs(1));
        assert!(line.starts_with("pause, in 4 s, at "), "{line}");
        assert_eq!(epoch_of(&a.at), Some(1_797_368_653));
        assert_eq!(epoch_of("nonsense"), None);
        let bad = Announcement { at: "x".into(), ..a };
        assert_eq!(bad.at_local(), "x", "an unreadable at falls back, never panics");
    }

    #[test]
    fn the_board_stacks_newest_first_and_settles_and_lingers() {
        let t0 = std::time::Instant::now();
        let rec = |id: &str, state: &str| Announcement { id: id.into(), state: state.into(), say: id.into(), in_secs: 5, ..Default::default() };
        let mut b = Board::default();
        b.absorb(vec![rec("nl-a1", "announced")], t0, false);
        b.absorb(vec![rec("nl-b2", "announced")], t0, false);
        assert_eq!(b.newest_live().unwrap().a.id, "nl-b2", "newest first");
        // An old settled record nobody saw live does not appear from a status read.
        b.absorb(vec![rec("nl-c3", "acted")], t0, false);
        assert_eq!(b.items().len(), 2);
        // The reply to this surface's own cancel does.
        b.absorb(vec![rec("nl-c3", "cancelled")], t0, true);
        assert_eq!(b.items().len(), 3);
        // b2 settles: it stays with its terminal line, a1 is now the newest live.
        b.absorb(vec![rec("nl-b2", "cancelled")], t0, false);
        assert_eq!(b.newest_live().unwrap().a.id, "nl-a1");
        assert!(b.items().iter().any(|s| s.a.id == "nl-b2" && s.line(t0).starts_with("cancelled")));
        b.prune(t0 + LINGER);
        assert_eq!(b.items().iter().map(|s| s.a.id.as_str()).collect::<Vec<_>>(), ["nl-a1"]);
        // A full listing without a1 (the daemon restarted): it goes.
        b.sync(vec![], t0);
        assert!(b.is_empty());
    }

    #[test]
    fn a_surface_declares_its_kind() {
        assert_eq!(declare_line("dj-gui"), "hypodj_client dj-gui");
    }

    #[test]
    fn ids_have_one_shape() {
        assert!(is_id("nl-0c5531bd491ac2b5"));
        assert!(!is_id("nl-") && !is_id("nl-xyz") && !is_id("0c55"));
    }
}
