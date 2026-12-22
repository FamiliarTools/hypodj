//! Support: everything HypoDJ remembers about asking this person, and the copy
//! every front end renders. Design: `docs/design/support-and-feedback.md`.
//!
//! Support is a relationship with a PERSON, not with the daemon, so the state is
//! client-owned: one file, `$XDG_STATE_HOME/hypodj/support.toml`, read and written
//! only here. The MPD surface does not change and no agent can reach it.
//!
//! The mention is a state machine, `NotYet -> Due -> Retired`, with no path back:
//! a supporter forces `Retired`, and the on-disk merge is monotone (the later
//! mention, the earlier `first_seen`, any supporter), so two front ends racing on
//! the file can never resurrect a retired mention. Every function here takes
//! `today` as an argument; only a binary's `main` reads the wall clock.

use std::path::{Path, PathBuf};

use crate::config::Env;

/// Every user-facing string of support and feedback, in ONE place.
///
/// Approved 2026-12-22 (decided by adversarial review on Guilherme's delegation).
/// Any later change edits this module only.
pub mod copy {
    /// The Support page, for a person who has not said they support.
    pub const PAGE: &str = "\
I build HypoDJ in the open.
Every feature works whether you pay or not.
Paying funds the work: updates, research, the next idea.

  pay once, what you want       hypodj.familiartools.tech/#get
  EUR 4 a month, stop any time  hypodj.familiartools.tech/#support
  send feedback                 djc feedback
  already support it            djc support done

(Made by Familiar Tools and Abicoca Labs. Polar handles VAT and invoices.)";

    /// The Support page, for a supporter.
    pub const PAGE_SUPPORTER: &str = "\
Thank you for supporting HypoDJ.
  send feedback                 djc feedback
  change or stop monthly        Polar customer portal (sign in with your email)
  forget that I support it      djc support undo";

    /// The single unasked line (front ends with a resting moment only, never djc).
    pub const MENTION: &str = "Liking HypoDJ?  f tell me   s support it   (asked once, never again)";

    /// `support done`.
    pub const THANKS: &str = "Thank you. HypoDJ will not ask again.";
    /// `support undo`.
    pub const FORGOTTEN: &str = "Forgotten. HypoDJ still will not ask again.";

    /// The draft header the person edits (lines starting with # are removed).
    pub const DRAFT_HEADER: &str = "\
# Lines starting with # are left out. Change or delete anything.
# HypoDJ sends nothing. It opens your mail app or browser; you send it there.
#";
    pub const DRAFT_JOURNAL_BOX: &str = "\
#
# [ ] attach the DJ's last 5 actions (what it did and why)
#     put an x in the brackets to include them
";
    pub const DRAFT_PROMPT: &str = "What happened, or what you'd like:";
    /// The send chooser after the editor closes.
    pub const SEND_CHOOSER: &str = "m mail   g GitHub issue (public)   anything else: discard";
    /// Over-cap marker appended to a shortened URL body.
    pub const CUT: &str = "(cut here, paste the rest)";
    /// Offered only when a hand-off URL had to cut the text: the full text goes
    /// to the clipboard on this key, never silently.
    pub const COPY_CHOOSER: &str = "c copy the full text (the link had to cut it)";
    /// djc: the link had to cut the text; the full draft is printed above it.
    pub const CUT_IN_TERMINAL: &str =
        "The link cuts the text short. The full text is above: paste the rest from there.";
    pub const COPIED: &str = "Full text copied. Paste the rest where the link cut off.";
    /// The terminal's word for the same moment: OSC 52 is write-and-forget, so the
    /// copy is offered to the terminal, never known to have landed.
    pub const SENT_TO_TERMINAL: &str = "Full text offered to your terminal's clipboard \
(not every terminal accepts it). Paste the rest where the link cut off.";
    /// dj-gui with no `$EDITOR`: the draft is typed on the input line instead.
    pub const LINE_PROMPT: &str = "feedback> ";
    pub const MAIL_TO: &str = "hello@familiartools.tech";
    pub const MAIL_SUBJECT: &str = "HypoDJ feedback";
    pub const ISSUE_REPO: &str = "FamiliarTools/hypodj";
    pub const ISSUE_TITLE: &str = "Feedback";

    /// The window front ends (djg, djq) lay the same page out as a dialog: the
    /// same words as [`PAGE`] / [`PAGE_SUPPORTER`], in pieces (a test keeps them
    /// in step).
    pub mod gui {
        pub const MENU_SUPPORT: &str = "Support HypoDJ";
        pub const MENU_FEEDBACK: &str = "Send Feedback";
        pub const PAGE_INTRO: &str = "\
I build HypoDJ in the open.
Every feature works whether you pay or not.
Paying funds the work: updates, research, the next idea.";
        pub const PAY_ONCE: &str = "pay once, what you want";
        pub const PAY_ONCE_URL: &str = "https://hypodj.familiartools.tech/#get";
        pub const MONTHLY: &str = "EUR 4 a month, stop any time";
        pub const MONTHLY_URL: &str = "https://hypodj.familiartools.tech/#support";
        pub const VENDOR_NOTE: &str =
            "(Made by Familiar Tools and Abicoca Labs. Polar handles VAT and invoices.)";
        pub const SUPPORTER_INTRO: &str = "Thank you for supporting HypoDJ.";
        pub const PORTAL: &str = "change or stop monthly";
        pub const PORTAL_WHERE: &str = "Polar customer portal (sign in with your email)";
        /// The honour-system button (`djc support done`).
        pub const I_SUPPORT: &str = "I already support it";
        /// Its undo (`djc support undo`).
        pub const FORGET: &str = "Forget that I support it";
        /// dj-gui's Support page rows: the feedback row and what each key does.
        pub const FEEDBACK: &str = "send feedback";
        pub const OPENS_DRAFT: &str = "opens a draft";
        pub const OPENS_BROWSER: &str = "opens the browser";
        /// The one unasked mention, as a banner title and its two actions.
        pub const MENTION_TITLE: &str = "Liking HypoDJ?";
        pub const MENTION_TELL: &str = "Tell me";
        pub const MENTION_SUPPORT: &str = "Support it";
        /// The feedback dialog.
        pub const DRAFT_NOTE: &str = "Change anything. HypoDJ sends nothing: it opens your mail app \
or browser, and you send it there.";
        pub const CONTEXT_LABEL: &str = "Included with your note";
        pub const JOURNAL_BOX: &str = "Attach the DJ's last 5 actions (what it did and why)";
        pub const JOURNAL_NONE: &str = "No DJ actions to attach yet.";
        pub const SEND_MAIL: &str = "Open in Mail";
        pub const SEND_ISSUE: &str = "Open GitHub Issue";
        /// The explicit confirm before the hand-off.
        pub const CONFIRM_MAIL: &str = "Open this draft in your mail app?";
        pub const CONFIRM_ISSUE: &str = "Open this draft as a public GitHub issue in your browser?";
        pub const CONFIRM_BODY: &str = "Nothing is sent until you send it from there.";
        pub const HANDED: &str = "Handed over. Send it from there.";
        pub const NO_HANDLER: &str = "No mail app or browser opened it. Open this yourself:";
        pub const OPEN: &str = "Open";
        /// Shown beside Open only when the link had to cut the text.
        pub const COPY_FULL: &str = "Copy Full Text";
        pub const CUT_NOTE: &str = "The link is too long for some apps, so it is cut. Copy the full text and paste the rest.";
        pub const CANCEL: &str = "Cancel";
        pub const CLOSE: &str = "Close";
    }
}

/// Distinct listening days before the mention is due (Guilherme's to tune).
pub const THRESHOLD_LISTENED_DAYS: u32 = 14;
/// Calendar days since `first_seen` before the mention is due.
pub const THRESHOLD_SPAN_DAYS: i64 = 21;
/// A client must have been open this long before the mention may show.
pub const MIN_OPEN_SECS: u64 = 60;
/// A resting moment must have held this long before the mention may show. A
/// daemon that restarts (a deploy, a smooth restart) answers stopped with an
/// empty queue for the seconds before its resume restores the deck; that is a
/// resume, not a resting moment, and it never lasts this long.
pub const RESUME_SETTLE_SECS: u64 = 20;

/// A calendar day, as days since 1970-01-01 (UTC). Stored as `YYYY-MM-DD`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Day(pub i64);

impl Day {
    /// Today from a unix timestamp in seconds. Only `main` passes the real clock.
    pub fn from_unix_secs(secs: u64) -> Day {
        Day((secs / 86_400) as i64)
    }

    pub fn ymd(self) -> String {
        // Howard Hinnant's civil_from_days.
        let z = self.0 + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        let y = yoe + era * 400 + i64::from(m <= 2);
        format!("{y:04}-{m:02}-{d:02}")
    }

    pub fn parse(s: &str) -> Option<Day> {
        let mut it = s.trim().splitn(3, '-');
        let y: i64 = it.next()?.parse().ok()?;
        let m: i64 = it.next()?.parse().ok()?;
        let d: i64 = it.next()?.parse().ok()?;
        if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
            return None;
        }
        // days_from_civil.
        let y = if m <= 2 { y - 1 } else { y };
        let era = y.div_euclid(400);
        let yoe = y.rem_euclid(400);
        let mp = if m > 2 { m - 3 } else { m + 9 };
        let doy = (153 * mp + 2) / 5 + d - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        Some(Day(era * 146_097 + doe - 719_468))
    }
}

/// Where the one unasked mention stands. Ordered: a merge takes the later one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Mention {
    /// Threshold not met, or met but no stopped moment yet.
    NotYet,
    /// Threshold met; show at the next stopped moment.
    Due,
    /// Shown once (any outcome); never again.
    Retired,
}

impl Mention {
    fn as_str(self) -> &'static str {
        match self {
            Mention::NotYet => "not-yet",
            Mention::Due => "due",
            Mention::Retired => "retired",
        }
    }
    fn parse(s: &str) -> Option<Mention> {
        match s {
            "not-yet" => Some(Mention::NotYet),
            "due" => Some(Mention::Due),
            "retired" => Some(Mention::Retired),
            _ => None,
        }
    }
}

/// Everything HypoDJ remembers about asking this person. One file, per user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupportState {
    pub first_seen: Day,
    /// Distinct days with any playback seen by a client.
    pub listened_days: u32,
    /// The last day counted into `listened_days`, so a day counts once.
    pub last_listened: Option<Day>,
    pub mention: Mention,
    /// Honour system: when they said so.
    pub supporter: Option<Day>,
}

impl SupportState {
    /// The state of a person on their first client run.
    pub fn new(today: Day) -> Self {
        SupportState {
            first_seen: today,
            listened_days: 0,
            last_listened: None,
            mention: Mention::NotYet,
            supporter: None,
        }
    }

    fn threshold_met(&self, today: Day) -> bool {
        self.listened_days >= THRESHOLD_LISTENED_DAYS
            && today.0 - self.first_seen.0 >= THRESHOLD_SPAN_DAYS
    }

    /// A client saw `state: play` today. Counts each calendar day once, then lets
    /// `NotYet` become `Due` when the threshold is met.
    pub fn observe_listening(&mut self, today: Day) {
        if self.last_listened.is_none_or(|d| today > d) {
            self.listened_days = self.listened_days.saturating_add(1);
            self.last_listened = Some(today);
        }
        self.advance(today);
    }

    /// `NotYet -> Due` once the threshold holds. Never moves any other edge.
    pub fn advance(&mut self, today: Day) {
        if self.supporter.is_some() {
            self.mention = Mention::Retired;
        } else if self.mention == Mention::NotYet && self.threshold_met(today) {
            self.mention = Mention::Due;
        }
    }

    /// The mention was shown, whatever the person did next.
    pub fn retire(&mut self) {
        self.mention = Mention::Retired;
    }

    /// `support done`: the person says they support. Forces `Retired`.
    pub fn mark_supporter(&mut self, today: Day) {
        if self.supporter.is_none() {
            self.supporter = Some(today);
        }
        self.mention = Mention::Retired;
    }

    /// `support undo`: forget the claim. The mention stays retired: there is no
    /// path back to `Due`.
    pub fn forget_supporter(&mut self) {
        self.supporter = None;
    }

    /// Monotone merge of two views of the same person: the earlier `first_seen`,
    /// the larger count, the later mention, any supporter. Commutative, so the
    /// order two racing writers land in cannot matter, and a retired mention on
    /// either side stays retired.
    pub fn merge(&self, other: &SupportState) -> SupportState {
        SupportState {
            first_seen: self.first_seen.min(other.first_seen),
            listened_days: self.listened_days.max(other.listened_days),
            last_listened: self.last_listened.max(other.last_listened),
            mention: self.mention.max(other.mention),
            supporter: match (self.supporter, other.supporter) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            },
        }
    }

    pub fn to_toml(&self) -> String {
        let mut s = String::from("# hypodj support state - written by the HypoDJ front ends\n");
        s.push_str(&format!("first_seen = \"{}\"\n", self.first_seen.ymd()));
        s.push_str(&format!("listened_days = {}\n", self.listened_days));
        if let Some(d) = self.last_listened {
            s.push_str(&format!("last_listened = \"{}\"\n", d.ymd()));
        }
        s.push_str(&format!("mention = \"{}\"\n", self.mention.as_str()));
        if let Some(d) = self.supporter {
            s.push_str(&format!("supporter = \"{}\"\n", d.ymd()));
        }
        s
    }

    /// Parse the file. `None` when `first_seen` is missing or unreadable; unknown
    /// keys are ignored so a newer front end's file still reads.
    pub fn from_toml(text: &str) -> Option<SupportState> {
        let mut first_seen = None;
        let mut st = SupportState::new(Day(0));
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('#') || line.is_empty() {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else { continue };
            let v = v.trim().trim_matches('"');
            match k.trim() {
                "first_seen" => first_seen = Day::parse(v),
                "listened_days" => st.listened_days = v.parse().unwrap_or(0),
                "last_listened" => st.last_listened = Day::parse(v),
                "mention" => st.mention = Mention::parse(v).unwrap_or(Mention::NotYet),
                "supporter" => st.supporter = Day::parse(v),
                _ => {}
            }
        }
        st.first_seen = first_seen?;
        if st.supporter.is_some() {
            st.mention = Mention::Retired;
        }
        Some(st)
    }
}

/// What a front end knows at the moment it might show the mention.
#[derive(Debug, Clone, Copy)]
pub struct Moment {
    /// Player is `stop` and the queue is empty or finished.
    pub stopped_and_done: bool,
    /// A resume may be in progress: the resting moment is younger than
    /// [`RESUME_SETTLE_SECS`] (or the connection was just regained).
    pub resuming: bool,
    /// Seconds this client has been open.
    pub open_secs: u64,
    /// A text input has focus.
    pub input_focused: bool,
}

/// Pure: show the one mention now?
pub fn should_mention(state: &SupportState, m: Moment) -> bool {
    state.mention == Mention::Due
        && state.supporter.is_none()
        && m.stopped_and_done
        && !m.resuming
        && m.open_secs >= MIN_OPEN_SECS
        && !m.input_focused
}

/// The page to render for this person.
pub fn page(state: Option<&SupportState>) -> &'static str {
    match state.and_then(|s| s.supporter) {
        Some(_) => copy::PAGE_SUPPORTER,
        None => copy::PAGE,
    }
}

/// `$XDG_STATE_HOME/hypodj/support.toml`, else `$HOME/.local/state/...`.
pub fn state_path(env: &Env) -> Option<PathBuf> {
    let get = |k: &str| (env.get)(k).filter(|v| !v.trim().is_empty());
    let base = get("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| get("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(base.join("hypodj").join("support.toml"))
}

pub fn load(path: &Path) -> Option<SupportState> {
    SupportState::from_toml(&std::fs::read_to_string(path).ok()?)
}

/// Load (or start) the state, apply `f`, merge with whatever is on disk at write
/// time, and write it back atomically (temp file, then rename). Returns the
/// state as written.
pub fn update(
    path: &Path,
    today: Day,
    f: impl FnOnce(&mut SupportState),
) -> std::io::Result<SupportState> {
    let dir = path.parent().ok_or_else(|| std::io::Error::other("no parent dir"))?;
    std::fs::create_dir_all(dir)?;
    // One writer at a time across threads and processes: an exclusive advisory
    // lock on the state directory spans the whole read-merge-write, released when
    // `_lock` drops (closing the fd). Locking the directory leaves no file behind.
    let _lock = lock(dir)?;
    let mut st = load(path).unwrap_or_else(|| SupportState::new(today));
    let had_supporter = st.supporter.is_some();
    f(&mut st);
    let forgot = had_supporter && st.supporter.is_none();
    let merged = match load(path) {
        Some(disk) => merge_after(&st, &disk, forgot),
        None => st,
    };
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tid = format!("{:?}", std::thread::current().id());
    let tid: String = tid.chars().filter(char::is_ascii_digit).collect();
    let tmp = dir.join(format!(".support.toml.{}.{tid}.{seq}", std::process::id()));
    std::fs::write(&tmp, merged.to_toml())?;
    std::fs::rename(&tmp, path)?;
    Ok(merged)
}

/// Open `path` (a directory) and take an exclusive `flock` on it, blocking.
fn lock(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::io::AsRawFd;
    let f = std::fs::File::open(path)?;
    loop {
        // SAFETY: a valid open fd owned by `f` for the duration of the call.
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) } == 0 {
            return Ok(f);
        }
        let e = std::io::Error::last_os_error();
        if e.kind() != std::io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

/// Merge for a write: monotone, EXCEPT that this writer's own `forget_supporter`
/// must survive (the person asked for it here, now). A writer that merely never
/// saw the supporter cannot erase it, and nothing else may go back.
fn merge_after(mine: &SupportState, disk: &SupportState, forgot: bool) -> SupportState {
    let mut m = mine.merge(disk);
    if forgot {
        m.supporter = None;
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(n: i64) -> Day {
        Day(20_000 + n)
    }

    fn listened(days: i64) -> SupportState {
        let mut s = SupportState::new(day(0));
        for d in 0..days {
            s.observe_listening(day(d));
        }
        s
    }

    const RESTING: Moment =
        Moment { stopped_and_done: true, resuming: false, open_secs: 61, input_focused: false };

    #[test]
    fn day_round_trips_through_ymd() {
        assert_eq!(Day(0).ymd(), "1970-01-01");
        assert_eq!(Day::parse("2026-11-30").unwrap().ymd(), "2026-11-30");
        for n in [-1, 0, 59, 60, 20_000, 30_000] {
            assert_eq!(Day::parse(&Day(n).ymd()), Some(Day(n)));
        }
        assert_eq!(Day::parse("2026-13-01"), None);
    }

    #[test]
    fn a_day_counts_once() {
        let mut s = SupportState::new(day(0));
        s.observe_listening(day(1));
        s.observe_listening(day(1));
        s.observe_listening(day(0)); // an older day never counts
        assert_eq!(s.listened_days, 1);
    }

    #[test]
    fn not_yet_until_both_thresholds_hold() {
        // 14 listening days but only 13 days of span.
        let s = listened(14);
        assert_eq!(s.mention, Mention::NotYet);
        // Span met but too few listening days.
        let mut s = SupportState::new(day(0));
        s.observe_listening(day(30));
        assert_eq!(s.mention, Mention::NotYet);
    }

    #[test]
    fn not_yet_becomes_due() {
        let mut s = listened(14);
        s.advance(day(21));
        assert_eq!(s.mention, Mention::Due);
    }

    #[test]
    fn due_becomes_retired_and_never_due_again() {
        let mut s = listened(14);
        s.advance(day(21));
        s.retire();
        assert_eq!(s.mention, Mention::Retired);
        for d in 22..60 {
            s.observe_listening(day(d));
        }
        assert_eq!(s.mention, Mention::Retired);
    }

    #[test]
    fn supporter_forces_retired_from_every_state() {
        for start in [Mention::NotYet, Mention::Due, Mention::Retired] {
            let mut s = SupportState::new(day(0));
            s.mention = start;
            s.mark_supporter(day(3));
            assert_eq!(s.mention, Mention::Retired);
            assert_eq!(s.supporter, Some(day(3)));
        }
    }

    #[test]
    fn forgetting_support_does_not_bring_the_mention_back() {
        let mut s = listened(30);
        s.mark_supporter(day(30));
        s.forget_supporter();
        s.observe_listening(day(40));
        assert_eq!(s.mention, Mention::Retired);
        assert_eq!(s.supporter, None);
    }

    #[test]
    fn merge_never_resurrects_and_is_commutative() {
        let mut retired = listened(14);
        retired.advance(day(21));
        retired.retire();
        let mut due = listened(20);
        due.advance(day(21));
        assert_eq!(due.mention, Mention::Due);
        let a = retired.merge(&due);
        let b = due.merge(&retired);
        assert_eq!(a, b);
        assert_eq!(a.mention, Mention::Retired);
        assert_eq!(a.listened_days, 20);
        let mut later = SupportState::new(day(5));
        later.mark_supporter(day(9));
        let m = due.merge(&later);
        assert_eq!(m.first_seen, day(0));
        assert_eq!(m.supporter, Some(day(9)));
        assert_eq!(m.mention, Mention::Retired);
    }

    #[test]
    fn should_mention_only_at_a_resting_due_moment() {
        let mut s = listened(14);
        assert!(!should_mention(&s, RESTING), "not yet");
        s.advance(day(21));
        assert!(should_mention(&s, RESTING));
        assert!(!should_mention(&s, Moment { stopped_and_done: false, ..RESTING }));
        assert!(!should_mention(&s, Moment { resuming: true, ..RESTING }));
        assert!(!should_mention(&s, Moment { open_secs: 59, ..RESTING }));
        assert!(!should_mention(&s, Moment { input_focused: true, ..RESTING }));
        s.retire();
        assert!(!should_mention(&s, RESTING), "retired");
    }

    #[test]
    fn toml_round_trips_and_supporter_reads_retired() {
        let mut s = listened(3);
        assert_eq!(SupportState::from_toml(&s.to_toml()), Some(s.clone()));
        s.mark_supporter(day(2));
        assert_eq!(SupportState::from_toml(&s.to_toml()), Some(s.clone()));
        let hand = "first_seen = \"2026-01-01\"\nmention = \"due\"\nsupporter = \"2026-02-01\"\n";
        assert_eq!(SupportState::from_toml(hand).unwrap().mention, Mention::Retired);
        assert_eq!(SupportState::from_toml("mention = \"due\"\n"), None);
    }

    #[test]
    fn a_writer_that_never_saw_the_supporter_cannot_erase_it() {
        let mut disk = SupportState::new(day(0));
        disk.mark_supporter(day(4));
        let unaware = SupportState::new(day(0));
        assert_eq!(merge_after(&unaware, &disk, false).supporter, Some(day(4)));
        assert_eq!(merge_after(&unaware, &disk, true).supporter, None);
    }

    #[test]
    fn page_switches_on_supporter() {
        let mut s = SupportState::new(day(0));
        assert_eq!(page(Some(&s)), copy::PAGE);
        assert_eq!(page(None), copy::PAGE);
        s.mark_supporter(day(0));
        assert_eq!(page(Some(&s)), copy::PAGE_SUPPORTER);
    }

    /// The window copy is the text copy in pieces: approving one approves both.
    #[test]
    fn gui_pieces_match_the_page() {
        use copy::gui;
        for piece in [gui::PAGE_INTRO, gui::PAY_ONCE, gui::MONTHLY, gui::VENDOR_NOTE] {
            assert!(copy::PAGE.contains(piece), "{piece}");
        }
        for url in [gui::PAY_ONCE_URL, gui::MONTHLY_URL] {
            assert!(copy::PAGE.contains(url.trim_start_matches("https://")), "{url}");
        }
        assert!(copy::PAGE_SUPPORTER.contains(gui::SUPPORTER_INTRO));
        assert!(copy::PAGE_SUPPORTER.contains(gui::PORTAL));
        assert!(copy::PAGE_SUPPORTER.contains(gui::PORTAL_WHERE));
    }

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("hypodj-support-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn state_path_prefers_xdg_state_home() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| pairs.iter().find(|(a, _)| *a == k).map(|(_, v)| v.to_string())
        };
        let g = env(&[("XDG_STATE_HOME", "/x/state"), ("HOME", "/h")]);
        assert_eq!(
            state_path(&Env { get: &g }),
            Some(PathBuf::from("/x/state/hypodj/support.toml"))
        );
        let g = env(&[("XDG_STATE_HOME", " "), ("HOME", "/h")]);
        assert_eq!(
            state_path(&Env { get: &g }),
            Some(PathBuf::from("/h/.local/state/hypodj/support.toml"))
        );
        let g = env(&[]);
        assert_eq!(state_path(&Env { get: &g }), None);
    }

    #[test]
    fn update_persists_and_a_stale_writer_cannot_resurrect() {
        let dir = tmpdir("update");
        let path = dir.join("hypodj/support.toml");
        // Front end A loads a Due view of the person.
        let mut stale = listened(14);
        stale.advance(day(21));
        update(&path, day(21), |s| *s = stale.clone()).unwrap();
        // Front end B retires the mention.
        update(&path, day(22), |s| s.retire()).unwrap();
        // A, still holding its Due view, writes over the file.
        let written = update(&path, day(22), |s| *s = stale.clone()).unwrap();
        assert_eq!(written.mention, Mention::Retired);
        assert_eq!(load(&path).unwrap().mention, Mention::Retired);
        // support done, then undo, both land on disk.
        update(&path, day(23), |s| s.mark_supporter(day(23))).unwrap();
        assert_eq!(load(&path).unwrap().supporter, Some(day(23)));
        update(&path, day(24), |s| s.forget_supporter()).unwrap();
        let back = load(&path).unwrap();
        assert_eq!((back.supporter, back.mention), (None, Mention::Retired));

        assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), 1, "no temp left");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(test)]
mod rev51 { use super::*;
 #[test] fn rev51_retired_mention_survives_a_concurrent_writer(){
  let dir=std::env::temp_dir().join(format!("rev51-support-{}",std::process::id())); let _=std::fs::remove_dir_all(&dir); std::fs::create_dir_all(&dir).unwrap();
  let mut lost=0; let mut errors=0;
  for trial in 0..200 { let p=dir.join(format!("support-{trial}.toml")); update(&p,Day(20_000),|_|{}).unwrap();
   let pa=p.clone(); let a=std::thread::spawn(move||{ let mut e=0; for d in 0..50 { if update(&pa,Day(20_000+d),|s|s.observe_listening(Day(20_000+d))).is_err(){e+=1;} } e });
   std::thread::yield_now(); let b=update(&p,Day(20_000),|s|s.retire());
   errors+=a.join().unwrap()+usize::from(b.is_err()); if load(&p).map(|s|s.mention)!=Some(Mention::Retired){lost+=1;} }
  let _=std::fs::remove_dir_all(&dir); assert_eq!((lost,errors),(0,0),"retire lost in {lost}/200 trials, {errors} write errors"); } }
