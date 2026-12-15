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

    /// `HH:MM:SS UTC` from `at`, or `at` itself when it is not the expected shape.
    pub fn at_clock(&self) -> String {
        match self.at.split_once('T') {
            Some((_, t)) if t.len() >= 8 => format!("{} UTC", &t[..8]),
            _ => self.at.clone(),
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
        assert_eq!(a[0].countdown_line(), "pause playback now in 5 s (at 23:00:30 UTC)");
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
    fn ids_have_one_shape() {
        assert!(is_id("nl-0c5531bd491ac2b5"));
        assert!(!is_id("nl-") && !is_id("nl-xyz") && !is_id("0c55"));
    }
}
