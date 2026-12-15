//! Pure NL seams: request quoting/escaping, the answer of a read-side question,
//! ACK-reason mapping, and plan_id -> "armed" rendering. All tested with canned
//! strings; no network. Announcement records are read by `crate::announce`.

use std::time::Duration;

/// How long a client waits for the reply to an `nl` translate. The daemon
/// bounds it: up to 1.5 s grounding (`NL_GROUNDING_BUDGET`) plus at most 25 s
/// for the local model (`hypodj_nl::gpud::DEADLINE`), after which it answers
/// itself - a plan, a refusal, or "the language model is waking up". A warm
/// model takes 3.5 to 8 s, past the 5 s every other command waits, so with the
/// default bound a client gave up on an ask the daemon was still answering and
/// printed `io error: Resource temporarily unavailable`. This covers the
/// daemon's bound with slack; raise it in lockstep if that bound grows.
pub const NL_TIMEOUT: Duration = Duration::from_secs(40);

/// Send one `nl "<phrase>"` translate on `conn` and wait up to [`NL_TIMEOUT`]
/// for its reply. Every client sends a translate through here.
pub fn ask(
    conn: &mut crate::mpd::MpdConn,
    phrase: &str,
) -> Result<Vec<(String, String)>, crate::mpd::MpdError> {
    conn.command_waiting(&nl_request(phrase), NL_TIMEOUT)
}

/// Escape a phrase to mirror the daemon tokenizer: FIRST every '\' -> '\\', THEN
/// every '"' -> '\"'. The result is wrapped as a SINGLE quoted argument so the
/// 1-arg `nl "<phrase>"` translate can never be mistaken for the 2-arg
/// keyword_form.
pub fn nl_request(phrase: &str) -> String {
    // Collapse newlines/CR to spaces first (MPD is line-based, no newline
    // escape), then escape backslash + quote.
    let escaped = phrase
        .replace(['\n', '\r'], " ")
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    format!("nl \"{escaped}\"")
}

/// Quote an arbitrary value as a SINGLE MPD command argument, mirroring the
/// daemon tokenizer (`crates/hypodj-core/src/mpd.rs`): FIRST every '\' -> '\\',
/// THEN every '"' -> '\"', wrapped in double quotes. Without this a value with a
/// space (an album/song uri, a playlist name like `Chill Vibes`) is split by the
/// tokenizer into several args and the server acts on the wrong/truncated value.
/// Newlines/CR collapse to spaces (MPD is line-based, no newline escape).
pub fn quote_arg(value: &str) -> String {
    let escaped = value
        .replace(['\n', '\r'], " ")
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    format!("\"{escaped}\"")
}

/// Extract the immediate answer to a READ-side question (the daemon's
/// `nl_answer` pair). A query changes nothing, so it is never announced.
pub fn answer_from_pairs(pairs: &[(String, String)]) -> Option<String> {
    pairs.iter().find(|(k, _)| k == "nl_answer").map(|(_, v)| v.clone())
}

/// Extract the `result` pair (the REAL execute-time outcome of a `plan add`'s
/// immediate action - "added N", "added 0 - no matches for X", "played X", ...) from
/// a `plan add` response, if the daemon supplied one. Preferred over [`armed_line`]:
/// it reports what ACTUALLY happened, not the plan-asked count.
pub fn result_line_from_pairs(pairs: &[(String, String)]) -> Option<String> {
    pairs.iter().find(|(k, _)| k == "result").map(|(_, v)| v.clone())
}

/// Map a plan_id value to a short human "armed" line (never a raw "plan_id: 3").
pub fn armed_line(plan_id: &str) -> String {
    format!("armed (plan {plan_id})")
}

/// Map an ACK message (extracted after the '}') from an `nl` command to a
/// friendly, actionable string. Keyed on the daemon's NlError Display strings.
pub fn map_ack_reason(msg: &str) -> String {
    let m = msg.trim();
    // An id the desk no longer holds.
    if m == "no such announcement" {
        return "that announcement is gone (it acted, was cancelled or expired)".to_string();
    }
    if let Some(rest) = m.strip_prefix("plan no longer valid") {
        // Queue changed since the echo. Surface the reason plainly.
        let reason = rest.trim_start_matches(':').trim();
        if reason.is_empty() {
            return "that plan is no longer valid (the queue changed) - run the phrase again"
                .to_string();
        }
        return format!("that plan is no longer valid: {reason} - run the phrase again");
    }
    // Translate-time NlError reasons (daemon sends the NlError Display string).
    if m == "nl translator not available" {
        return "natural language is not enabled on this server (configure a translator in the daemon)"
            .to_string();
    }
    if m == "not understood" {
        return not_understood_hint();
    }
    if let Some(rest) = m.strip_prefix("ambiguous:") {
        return format!("that request is ambiguous:{rest}");
    }
    if let Some(rest) = m.strip_prefix("nothing to act on:") {
        return format!("nothing to act on:{rest}");
    }
    // Any other ACK: surface plainly.
    m.to_string()
}

/// The friendly miss + supported-shapes hint, also reused by `hjq help`.
pub fn not_understood_hint() -> String {
    let mut s = String::from("I did not understand that. Try things like:\n");
    s.push_str("  - fade out / fade in\n");
    s.push_str("  - fade to a volume (e.g. fade to 30%)\n");
    s.push_str("  - sleep / winddown\n");
    s.push_str("  - stop after this track / stop after this album\n");
    s.push_str("  - wake me at a time with a selector (e.g. wake me at 7 with jazz)\n");
    s.push_str("Or use a control verb: play, pause, stop, next, prev, vol <0-100>, clear, queue, now.\n");
    // The READ side, so a question that missed still lands on something that answers.
    s.push_str("Or ask: what's offline, what is favorited - or read: store, store albums, heard, queue.");
    s
}

/// The tail a client-side translator appends to its `plan add <dsl>`: its own name
/// as the origin, and the words he typed as an explicitly CLAIMED ask
/// (`asked "<text>" via <who>`), which the daemon records and `why` renders as the
/// client's claim, never as witnessed. Quoted through [`hypodj_dsl::dsl_value`],
/// the one quoting rule; a phrase it refuses (a control character) is simply not
/// claimed rather than sent half-quoted.
pub fn claimed_plan_tail(phrase: &str, via: &str) -> String {
    match hypodj_dsl::dsl_value(phrase) {
        Some(q) => format!("origin {via} asked {q} via {via}"),
        None => format!("origin {via}"),
    }
}

/// Is this `nl` ACK a rules MISS - the daemon did not recognise the phrase at all
/// (or has no translator) - as opposed to a real, specific refusal ("nothing
/// playing to match", "ambiguous: ...")? Only a miss may be handed to another
/// translator: a refusal is the daemon's answer, and re-asking elsewhere would
/// override it.
///
/// The signal is STRUCTURAL: the whole ACK message (see
/// [`crate::mpd::ack_message`]) must EQUAL one of the daemon's two fixed miss
/// sentences (`NlError::NotUnderstood` / `NlError::NotAvailable`). Every other nl
/// ACK carries a prefix (`ambiguous: `, `nothing to act on: `, `plan invalid`) and
/// often his own words, so a substring test would let a refusal that merely
/// echoes "not understood" pass as a miss and be re-asked elsewhere.
pub fn is_rules_miss(ack: &str) -> bool {
    matches!(ack.trim(), "not understood" | "nl translator not available")
}

/// Which NL translator path a shell should use for an announced request.
///
/// Shared by CLI and TUI so a probe can pin the SAME path on every surface
/// (the egui entry-gate parity rule). Default [`NlTranslatorPin::Auto`] keeps
/// today's human behavior: Claude Code when available, else daemon `nl`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NlTranslatorPin {
    /// Current human behavior: try client-side Claude Code when present, else
    /// fall through to daemon `nl` (rules / hybrid on the server).
    #[default]
    Auto,
    /// Force daemon `nl`. Skip the client-side Claude Code door entirely.
    /// Probes use this so "play something calmer" cannot be rewritten by CC.
    Rules,
    /// Prefer client-side Claude Code. If `claude` is absent or the call fails,
    /// fall through to daemon `nl` the same way Auto does when CC cannot run.
    Claude,
}

impl NlTranslatorPin {
    /// Parse a pin spelling. Accepted: `auto`, `rules` / `daemon`, `claude` / `cc`
    /// (case-insensitive). Anything else is an error so a mistyped probe env fails
    /// loud instead of silently taking Auto.
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "rules" | "daemon" => Ok(Self::Rules),
            "claude" | "cc" => Ok(Self::Claude),
            other => Err(format!(
                "unknown NL translator pin {other:?} (want auto, rules, or claude)"
            )),
        }
    }

    /// Resolve flag over env over Auto. A blank env value is treated as unset
    /// (same posture as `HYPODJ_STATIONS_DIR`). Flag wins when present.
    pub fn resolve(flag: Option<&str>, env: Option<&str>) -> Result<Self, String> {
        if let Some(f) = flag {
            return Self::parse(f);
        }
        match env.map(str::trim).filter(|s| !s.is_empty()) {
            Some(v) => Self::parse(v),
            None => Ok(Self::Auto),
        }
    }

    /// Read `HYPODJ_NL_TRANSLATOR` from the real process environment (no flag).
    /// TUI and other shells with no argv pin use this.
    pub fn from_process_env() -> Result<Self, String> {
        Self::resolve(None, std::env::var("HYPODJ_NL_TRANSLATOR").ok().as_deref())
    }

    /// Should this shell attempt the client-side Claude Code door before daemon `nl`?
    /// False only for [`NlTranslatorPin::Rules`].
    pub fn prefer_claude(self) -> bool {
        !matches!(self, Self::Rules)
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nl_request_escapes_backslash_then_quote() {
        // A phrase with an embedded quote and backslash.
        // input:  a\b"c   -> escape \ first (a\\b"c), then " (a\\b\"c)
        let got = nl_request("a\\b\"c");
        assert_eq!(got, "nl \"a\\\\b\\\"c\"");
    }

    #[test]
    fn quote_arg_wraps_spaces_and_escapes() {
        // A uri/playlist name with a space stays a single tokenizer argument.
        assert_eq!(quote_arg("song/al 1/track 2"), "\"song/al 1/track 2\"");
        assert_eq!(quote_arg("Chill Vibes"), "\"Chill Vibes\"");
        // Backslash escaped before quote, mirroring the daemon tokenizer.
        assert_eq!(quote_arg("a\\b\"c"), "\"a\\\\b\\\"c\"");
    }

    #[test]
    fn a_claimed_ask_is_quoted_by_the_one_dsl_rule_and_round_trips() {
        let tail = claimed_plan_tail("play \"x\" calmer", "cli:claude-code");
        assert_eq!(
            hypodj_dsl::tokenize(&tail),
            vec!["origin", "cli:claude-code", "asked", "play \"x\" calmer", "via", "cli:claude-code"]
        );
        assert_eq!(claimed_plan_tail("a\nb", "cli:claude-code"), "origin cli:claude-code");
    }

    #[test]
    fn only_a_rules_miss_may_go_on_to_another_translator() {
        use crate::mpd::ack_message;
        let m = |line: &str| is_rules_miss(&ack_message(line));
        assert!(m("ACK [5@0] {nl} not understood"));
        assert!(m("ACK [5@0] {nl} nl translator not available"));
        assert!(!m("ACK [5@0] {nl} nothing to act on: nothing playing to match"));
        assert!(!m("ACK [5@0] {nl} ambiguous: which one"));
        // A refusal that ECHOES his words is not a miss, however they read - even
        // when the words carry a brace that could fool a parse from the end.
        assert!(!m(r#"ACK [5@0] {nl} ambiguous: no artist "cannot understood" in your library"#));
        assert!(!m(r#"ACK [5@0] {nl} ambiguous: no artist "x} not understood""#));
        assert!(!m(r#"ACK [5@0] {nl} ambiguous: no artist "x} not understood"#));
    }

    #[test]
    fn nl_request_plain() {
        assert_eq!(nl_request("stop after this album"), "nl \"stop after this album\"");
    }

    #[test]
    fn confirm_plan_id_map() {
        assert_eq!(armed_line("3"), "armed (plan 3)");
    }

    #[test]
    fn result_line_extracted_when_present() {
        // A `plan add` immediate response carries the REAL outcome as `result`.
        let pairs = vec![
            ("plan_id".to_string(), "7".to_string()),
            ("result".to_string(), "added 0 - no matches for \"active but not head bumping\"".to_string()),
        ];
        assert_eq!(
            result_line_from_pairs(&pairs).as_deref(),
            Some("added 0 - no matches for \"active but not head bumping\"")
        );
        // A deferred (armed) plan has no result pair.
        let armed_only = vec![("plan_id".to_string(), "8".to_string())];
        assert_eq!(result_line_from_pairs(&armed_only), None);
    }

    #[test]
    fn ack_reason_map() {
        assert_eq!(
            map_ack_reason("nl translator not available"),
            "natural language is not enabled on this server (configure a translator in the daemon)"
        );
        assert!(map_ack_reason("not understood").contains("fade out"));
        assert!(map_ack_reason("ambiguous: which track").contains("ambiguous"));
        assert!(map_ack_reason("nothing to act on: nothing playing to match")
            .contains("nothing playing to match"));
        assert_eq!(
            map_ack_reason("no such announcement"),
            "that announcement is gone (it acted, was cancelled or expired)"
        );
        assert!(map_ack_reason("plan no longer valid: queue changed").contains("queue changed"));
    }

    #[test]
    fn translator_pin_parse_spellings() {
        assert_eq!(NlTranslatorPin::parse("auto").unwrap(), NlTranslatorPin::Auto);
        assert_eq!(NlTranslatorPin::parse("RULES").unwrap(), NlTranslatorPin::Rules);
        assert_eq!(NlTranslatorPin::parse("daemon").unwrap(), NlTranslatorPin::Rules);
        assert_eq!(NlTranslatorPin::parse("claude").unwrap(), NlTranslatorPin::Claude);
        assert_eq!(NlTranslatorPin::parse("cc").unwrap(), NlTranslatorPin::Claude);
        assert!(NlTranslatorPin::parse("llama").is_err());
    }

    #[test]
    fn translator_pin_resolve_flag_beats_env_blank_is_unset() {
        assert_eq!(
            NlTranslatorPin::resolve(Some("rules"), Some("claude")).unwrap(),
            NlTranslatorPin::Rules
        );
        assert_eq!(
            NlTranslatorPin::resolve(None, Some("claude")).unwrap(),
            NlTranslatorPin::Claude
        );
        assert_eq!(
            NlTranslatorPin::resolve(None, Some("  ")).unwrap(),
            NlTranslatorPin::Auto
        );
        assert_eq!(NlTranslatorPin::resolve(None, None).unwrap(), NlTranslatorPin::Auto);
    }

    #[test]
    fn translator_pin_prefer_claude_only_rules_skips() {
        assert!(NlTranslatorPin::Auto.prefer_claude());
        assert!(NlTranslatorPin::Claude.prefer_claude());
        assert!(!NlTranslatorPin::Rules.prefer_claude());
    }
}
