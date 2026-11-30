//! The deterministic RULES fast-path: a hand-rolled tokenizer + keyword matcher
//! that turns the common corpus phrasings into a bounded [`RawPlan`]. ZERO model,
//! fully deterministic, table-tested (utterance -> exact RawPlan / exact NlError).
//!
//! Every emitted plan carries `origin: ""`: the adapter (handler) stamps
//! `nl:rules`, never this grammar. WallClock and Immediate ARE allowed here (they
//! are Rules-only; the LLM subset omits them).

use chrono::{TimeZone, Utc};

use hypodj_core::config::{DEFAULT_SLEEP_FADE_SECS, DEFAULT_WINDDOWN_FADE_SECS};
use hypodj_core::intelligence::Mood;
use hypodj_core::nl::{NlContext, NlError, NlHit, NlQuery, NlSession, NlSource, Translator};
use hypodj_core::plan::{
    Action, CurateFilter, DaySet, FadeIntentIr, MoveDest, PlayMode, PosBase, QueueSelector, RawPlan,
    RawTrigger, Selector, TrackSel,
};

/// The default fade duration a bare "fade out"/"fade in" emits. 30s matches the
/// P2 executor fixture (`fixture_track3_fade_out_on_track_start`), so the worked
/// example RawPlan is byte-identical to the fixture's.
pub const DEFAULT_FADE_SECS: f64 = 30.0;
/// The default track count a bare Enqueue selector ("something calmer", "wake me
/// with jazz") emits. Append-only + count-clamped keeps this a bounded hole.
pub const DEFAULT_ENQUEUE_COUNT: u32 = 5;
/// The default track count for a bare "play my favorites". Larger than a mood
/// enqueue (favorites are a session, not a nudge); still clamped by `max_enqueue`.
pub const DEFAULT_FAVORITES_COUNT: u32 = 20;

/// The closed genre lexicon: "with <X>" maps to [`Selector::Genre`] only when X is
/// one of these; anything else is the safe free-text [`Selector::Query`].
const GENRES: &[&str] = &[
    "jazz", "ambient", "techno", "classical", "house", "drum and bass", "dnb",
    "hip hop", "hip-hop", "rock", "pop", "electronic", "soul", "funk", "reggae",
    "blues", "metal", "disco", "folk",
];

/// The deterministic, stateless rules translator.
pub struct RulesTranslator;

impl Translator for RulesTranslator {
    fn translate(&self, utterance: &str, ctx: &NlContext) -> Result<NlHit, NlError> {
        let mut session = None;
        let plans = rules_body(utterance, ctx, &mut session)?;
        Ok(NlHit { plans, source: NlSource::Rules, session })
    }

    fn query(&self, utterance: &str) -> Option<NlQuery> {
        query_rules(utterance)
            .or_else(|| offline_rules(utterance))
            .or_else(|| cancel_rules(utterance))
    }
}

/// Lowercased words with surrounding punctuation stripped ("favorited?" ->
/// "favorited"), so questions and trailing punctuation match the lexicon.
fn words(utterance: &str) -> Vec<String> {
    utterance
        .to_lowercase()
        .split_whitespace()
        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'' && c != '-').to_string())
        .filter(|w| !w.is_empty())
        .collect()
}

/// A favorites word: favorite(s)/favourite(s), favorited/favourited, starred, faves.
fn is_fav_word(w: &str) -> bool {
    matches!(
        w,
        "favorite" | "favorites" | "favourite" | "favourites" | "favorited" | "favourited"
            | "starred" | "faves" | "fave"
    )
}

/// The READ-side grammar: a QUESTION about favorites returns an [`NlQuery`] (an
/// immediate answer, no plan). Only clearly interrogative shapes match, so an
/// imperative ("play my favorites") stays on the action path.
pub fn query_rules(utterance: &str) -> Option<NlQuery> {
    let w = words(utterance);
    let wv: Vec<&str> = w.iter().map(String::as_str).collect();
    if !wv.iter().any(|t| is_fav_word(t)) {
        return None;
    }
    let first = *wv.first()?;
    let about_current = wv
        .iter()
        .any(|t| matches!(*t, "this" | "current" | "it" | "playing" | "song" | "track"));
    // "is this favorited?", "is the current song starred?", "did i favorite this?"
    if matches!(first, "is" | "isn't" | "did" | "have" | "was") && about_current {
        return Some(NlQuery::IsCurrentFavorited);
    }
    // "what is favorited?", "list my favorites", "show favorites", "my favorites?",
    // a bare "favorites".
    let listing = matches!(first, "what" | "what's" | "whats" | "which" | "list" | "show")
        || (wv.len() <= 2 && (first == "my" || is_fav_word(first)));
    if listing && !about_current {
        return Some(NlQuery::Favorites);
    }
    None
}

/// A word that names the offline mirror: what is held on disk and plays without
/// the server.
fn is_offline_word(w: &str) -> bool {
    matches!(
        w,
        "offline" | "downloaded" | "downloads" | "download" | "cached" | "mirrored" | "on-disk"
    )
}

/// The READ-side question about the offline mirror: "what's offline (available)?",
/// "what can I play offline?", "what is downloaded?", "show offline albums", a bare
/// "offline". An offline word plus a question or listing opener - so an imperative
/// ("download this album") never matches and stays on the action path.
pub fn offline_rules(utterance: &str) -> Option<NlQuery> {
    let w = words(utterance);
    let wv: Vec<&str> = w.iter().map(String::as_str).collect();
    if !wv.iter().any(|t| is_offline_word(t)) {
        return None;
    }
    let first = *wv.first()?;
    let asks = matches!(
        first,
        "what" | "what's" | "whats" | "which" | "list" | "show" | "is" | "are" | "do" | "does"
            | "anything" | "any" | "how" | "can" | "where"
    );
    let bare = wv.len() <= 2 && (is_offline_word(first) || first == "my");
    // An action verb makes it a REQUEST ("can you play something offline", "do
    // download the new album", "any downloaded jazz? play it"), which belongs to
    // the action path. Only a wh-object question keeps the verb as its object
    // ("what can I play offline", "which albums can I play offline").
    let acts = wv.iter().any(|t| {
        matches!(
            *t,
            "play" | "download" | "queue" | "enqueue" | "add" | "put" | "start" | "shuffle"
                | "load" | "fetch" | "save" | "mirror" | "cache"
        )
    });
    let wh = matches!(first, "what" | "what's" | "whats" | "which");
    if acts && !wh {
        return None;
    }
    (asks || bare).then_some(NlQuery::Offline)
}

/// A feature-cancel ask ("cancel the sleep timer", "turn off the wind-down"):
/// a cancel word plus exactly one feature, and NO time in it - "cancel the sleep
/// timer in 30 minutes" is a timed cancel hypodj cannot schedule, so it falls to
/// the action path, where the negation guard makes it ambiguous.
pub fn cancel_rules(utterance: &str) -> Option<NlQuery> {
    let w = words(utterance);
    let wv: Vec<&str> = w.iter().map(String::as_str).collect();
    let low = utterance.to_lowercase();
    let cancel = wv.iter().any(|t| matches!(*t, "cancel" | "abort" | "disable" | "kill" | "off" | "stop" | "clear" | "remove"));
    if !cancel || wv.iter().any(|t| t.chars().any(|c| c.is_ascii_digit())) {
        return None;
    }
    let sleep = wv.contains(&"sleep");
    let wind = low.contains("wind down") || low.contains("wind-down") || low.contains("winddown");
    match (sleep, wind) {
        (true, false) => Some(NlQuery::CancelSession(NlSession::Sleep)),
        (false, true) => Some(NlQuery::CancelSession(NlSession::WindDown)),
        _ => None,
    }
}

/// The shared NEGATION / CONTRAST guard. A word that negates or inverts the ask
/// ("don't go to sleep", "anything but my favorites", "never allow remixes",
/// "cancel ... in 30 minutes") makes every positive rule below read the opposite
/// of what was meant, so rather than teach each rule to parse it, the action path
/// refuses the whole utterance as ambiguous. `Some(word)` names the trigger.
///
/// Deliberately NOT here: "no" / "without" / "skip" / "drop" (the subtractive
/// curation grammar IS a negation and owns them), and the mode grammar's own
/// off-words, which [`rules_body`] lets through before applying this guard.
fn negation(wv: &[&str]) -> Option<String> {
    const NEGATORS: &[&str] = &[
        "don't", "dont", "never", "not", "isn't", "won't", "wont", "shouldn't", "doesn't",
        "except", "besides", "excluding", "instead", "rather", "cancel", "abort",
    ];
    for (i, w) in wv.iter().enumerate() {
        if NEGATORS.contains(w) {
            return Some((*w).to_string());
        }
        let prev = if i > 0 { wv[i - 1] } else { "" };
        // "anything but X" / "everything but X", and "other than X".
        if *w == "but" && matches!(prev, "anything" | "everything" | "something" | "all" | "nothing") {
            return Some(format!("{prev} but"));
        }
        if *w == "than" && prev == "other" {
            return Some("other than".into());
        }
    }
    None
}

/// The utterance split into clauses at `,` / `;` / a spaced dash, trimmed, empty
/// clauses dropped. Always at least one entry (the whole text when unsplit).
fn clauses(text: &str) -> Vec<&str> {
    let v: Vec<&str> = text
        .split([',', ';'])
        .flat_map(|c| c.split(" - "))
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .collect();
    if v.is_empty() { vec![text.trim()] } else { v }
}

/// The ONE negation shape the guard lets through: the head clause is a mood ask
/// (calmer / like this) carrying no negation of its own, and every negation sits
/// in a LATER clause that is only a degree qualifier ("not too loud", "but
/// nothing too fast", "not so heavy"). Such a clause cannot negate the verb or the
/// object, and a soft mood selector already leans the way it asks. Anything else
/// (a negated head, a tail that names a thing - "not my favorites", "except Daft
/// Punk" - or a hard action like a fade or stop) stays refused.
fn tolerated_degree_tail(text: &str) -> bool {
    let cs = clauses(text);
    if cs.len() < 2 {
        return false;
    }
    let head = words(cs[0]);
    let hv: Vec<&str> = head.iter().map(String::as_str).collect();
    if negation(&hv).is_some() {
        return false;
    }
    let hl = cs[0].to_lowercase();
    if !(hl.contains("calmer") || hl.contains("more like this") || hl.contains("something like this")) {
        return false;
    }
    cs[1..].iter().all(|c| {
        let w = words(c);
        let wv: Vec<&str> = w.iter().map(String::as_str).collect();
        let wv: Vec<&str> = match wv.first() {
            Some(&"but") | Some(&"and") => wv[1..].to_vec(),
            _ => wv,
        };
        matches!(wv.as_slice(), [neg, deg, _] | [neg, deg, _, "please"]
            if matches!(*neg, "not" | "nothing")
                && matches!(*deg, "too" | "so" | "very" | "overly"))
    })
}

/// Emit a raw plan with `origin` left empty (the adapter stamps it) and `once`.
fn plan(trigger: RawTrigger, action: Action, once: bool) -> RawPlan {
    RawPlan { version: 1, trigger, action, once, origin: String::new() }
}

/// The single entry point: match the utterance to one of the closed corpus
/// patterns, or fail with a SPECIFIC [`NlError`] (NotUnderstood falls through).
pub fn translate_rules(utterance: &str, ctx: &NlContext) -> Result<Vec<RawPlan>, NlError> {
    rules_body(utterance, ctx, &mut None)
}

/// [`translate_rules`], also reporting through `session` when the match was one of
/// the daemon's single-instance features (see [`NlHit::session`]).
fn rules_body(
    utterance: &str,
    ctx: &NlContext,
    session: &mut Option<NlSession>,
) -> Result<Vec<RawPlan>, NlError> {
    let text = utterance.trim();
    if text.is_empty() {
        return Err(NlError::NotUnderstood);
    }
    let low = text.to_lowercase();
    let toks: Vec<String> = low.split_whitespace().map(String::from).collect();
    let tv: Vec<&str> = toks.iter().map(String::as_str).collect();

    // 0a. a NAMED listening need ("waking up music", "end of day", "calm not
    // eerie"). Before the negation guard because "not eerie" is part of the need,
    // not a negation of the ask; any OTHER negation still falls through to it.
    if let Some(res) = mood(text) {
        return res;
    }
    // 0a'. his USUAL ("something I like", "my usual"): the daemon's taste lanes.
    if let Some(plans) = taste(text) {
        return Ok(plans);
    }

    // 0. the negation / contrast guard: only the mode grammar parses its own
    // negation ("don't shuffle"); every other rule would read the inverse.
    {
        let wd = words(text);
        let wdv: Vec<&str> = wd.iter().map(String::as_str).collect();
        if let Some(neg) = negation(&wdv) {
            if tolerated_degree_tail(text) {
                // The negation is scoped to a trailing degree qualifier of a mood
                // ask ("something calmer, not too loud"): it governs neither the
                // verb nor the object, so the head clause is read alone.
                let head = clauses(text)[0];
                return rules_body(head, ctx, session);
            }
            if let Some(plans) = modes(&wdv)? {
                return Ok(plans);
            }
            return Err(NlError::Ambiguous(format!(
                "\"{neg}\" negates the ask; say what to do rather than what not to (e.g. \"sleep off\", \"clear filters\")"
            )));
        }
    }

    // 1. wake ("wake me at 7 with jazz") - an ordered same-instant batch.
    if tv.contains(&"wake") && tv.contains(&"at") {
        return wake(&tv, &low, text, ctx);
    }

    // 1b. favorites actions ("play my favorites", "queue my favorites", "shuffle
    // my favorites"). Questions about favorites never reach here (query path).
    let wd = words(text);
    let wdv: Vec<&str> = wd.iter().map(String::as_str).collect();
    if wdv.iter().any(|t| is_fav_word(t)) {
        return favorites(&wdv);
    }

    // 1c. playback modes ("shuffle on", "turn off random", "repeat this").
    // Before stop/pause so "stop shuffling" is a mode change, not a stop.
    if let Some(plans) = modes(&wdv)? {
        return Ok(plans);
    }

    // 1c'. subtractive curation over the UPCOMING queue ("no remixes", "no Daft
    // Punk as lead", "drop the rest of this album"), queue intents ("dedupe", "jump
    // to X", "play X next"), and the honest not-yet for refinements the measured
    // features do not cover yet ("faster", "more vocals").
    // Its inverse first: "allow remixes again" / "clear filters" lifts a HELD
    // exclusion, and must not be read as a curation by the "no X" rule.
    if let Some(res) = queue_intent(text, &|name| queued_in(ctx, name), true) {
        return res;
    }
    if let Some(plans) = allow_again(text) {
        return Ok(plans);
    }
    if let Some(plans) = instrumental(&wdv) {
        return Ok(plans);
    }
    if let Some(plans) = curate(text, ctx)? {
        return Ok(plans);
    }

    // 1d. sessions: wind-down ("start a wind-down", "wind down in 10 minutes") and
    // the sleep timer ("sleep in 30 minutes").
    if low.contains("wind down") || low.contains("wind-down") || low.contains("winddown") {
        let trigger = boundary_or_time(&tv, &low, text, ctx)?;
        let secs = DEFAULT_WINDDOWN_FADE_SECS as f64;
        *session = Some(NlSession::WindDown);
        return one(plan(trigger, Action::Fade(FadeIntentIr::ToFloor { secs }), true));
    }
    if tv.first() == Some(&"sleep") || low.contains("sleep timer") || low.contains("go to sleep")
    {
        let p = sleep(&tv)?;
        *session = Some(NlSession::Sleep);
        return one(p);
    }

    // 2. calmer / similar ("something calmer", "more like this").
    if low.contains("calmer") {
        return one(calmer_similar(&tv, true, ctx)?);
    }
    if ["more like this", "something like this", "more like these", "like these last", "like the last ones", "like these ones"]
        .iter()
        .any(|p| low.contains(p))
    {
        return one(calmer_similar(&tv, false, ctx)?);
    }

    // 3. "fade the Nth track [counting current as 1st]". A positional fade names a
    // "track"/"song"; if the ordinal is outside the closed set, fade_track returns
    // NotUnderstood (it must NOT silently downgrade to a plain immediate fade).
    if tv.contains(&"fade") && (tv.contains(&"track") || tv.contains(&"song")) {
        return one(fade_track(&tv, &low)?);
    }

    // 4. stop / pause (with an optional boundary/time trigger).
    if tv.first() == Some(&"stop") || tv.first() == Some(&"pause") {
        return one(stop_pause(&tv, &low, text, ctx)?);
    }

    // 5. immediate / timed fade ("fade out [over|in] ...").
    if tv.contains(&"fade") {
        return one(fade_immediate(&tv, &low, text, ctx)?);
    }

    Err(NlError::NotUnderstood)
}

fn one(p: RawPlan) -> Result<Vec<RawPlan>, NlError> {
    Ok(vec![p])
}

// ── favorites / modes / sleep ────────────────────────────────────────────────

/// Vocal-family content words: "no <one of these>" asks for instrumental music.
const VOICE_WORDS: &[&str] =
    &["vocals", "vocal", "voices", "voice", "singing", "singer", "singers", "lyrics"];

/// Every word an instrumental ask may carry. A CLOSED set on purpose: "play the
/// instrumental version of so what" names a title, and "no vocals, more energy"
/// mixes in an axis hypodj cannot select on yet, so anything outside it falls
/// through to the other rules (and to the honest not-yet in [`curate`]).
const INSTRUMENTAL_FRAME: &[&str] = &[
    "play", "put", "on", "queue", "add", "enqueue", "append", "start", "give", "me", "some",
    "something", "only", "just", "no", "without", "instrumental", "instrumentals", "music",
    "tracks", "track", "songs", "song", "stuff", "please", "a", "few", "couple", "of", "up",
];

/// "no vocals" / "instrumental only" / "queue 3 instrumentals" -> one immediate
/// [`Selector::Instrumental`] selection, which the daemon fills from MEASURED
/// P(voice) only. A queue verb appends; anything else (a bare "no vocals" included)
/// is a request to HEAR it, so it plays now. `None` when the utterance is not one.
/// Does the instrumental rule own this utterance? For [`crate::daemon_first`].
pub fn is_instrumental_ask(utterance: &str) -> bool {
    let wd = words(utterance);
    let wdv: Vec<&str> = wd.iter().map(String::as_str).collect();
    instrumental(&wdv).is_some()
}

fn instrumental(wv: &[&str]) -> Option<Vec<RawPlan>> {
    let instr = wv.iter().any(|w| matches!(*w, "instrumental" | "instrumentals"));
    let no_voice = wv.windows(2).any(|p| matches!(p[0], "no" | "without") && VOICE_WORDS.contains(&p[1]));
    if !(instr || no_voice) {
        return None;
    }
    let framed = wv.iter().all(|w| {
        INSTRUMENTAL_FRAME.contains(w) || VOICE_WORDS.contains(w) || w.parse::<u32>().is_ok()
    });
    // A voice word that is not negated ("instrumental with vocals") contradicts the ask.
    let stray_voice = wv
        .iter()
        .enumerate()
        .any(|(i, w)| VOICE_WORDS.contains(w) && !(i > 0 && matches!(wv[i - 1], "no" | "without")));
    if !framed || stray_voice {
        return None;
    }
    let count = leading_count(wv).unwrap_or(DEFAULT_ENQUEUE_COUNT);
    let selector = Selector::Instrumental;
    let action = match wv.first().copied() {
        Some("queue" | "add" | "enqueue" | "append") => Action::Enqueue { selector, count },
        _ => Action::PlayNow { selector, count },
    };
    Some(vec![plan(RawTrigger::Immediate, action, true)])
}

/// Darkness words a calm ask may rule out ("calm not eerie"): negated, they turn a
/// plain calm into [`Mood::CalmWarm`].
const DARK_WORDS: &[&str] = &[
    "eerie", "creepy", "spooky", "dark", "haunting", "unsettling", "sinister", "scary",
    "ominous", "sad", "gloomy", "depressing",
];

/// Every word a mood ask may carry besides its need phrase and its "not <dark>"
/// qualifiers. A CLOSED frame on purpose, like [`INSTRUMENTAL_FRAME`]: the mood
/// rule owns an utterance only when NOTHING is left over once the need is read, so
/// a title ("play Waking Up by OneRepublic", "play the song Late Night"), a genre
/// ("upbeat jazz"), an artist, a second clause ("clear the queue, then focus
/// music"), a timer or a fade all fall through to the rules that can express them.
/// "the" is deliberately absent: "play the album Unwind" names a thing, so the
/// phrases that need it ("end of the day") carry it themselves.
const MOOD_FRAME: &[&str] = &[
    "play", "put", "on", "queue", "add", "enqueue", "append", "start", "give", "me", "some",
    "something", "music", "tracks", "track", "songs", "song", "stuff", "please", "a", "few",
    "couple", "of", "for", "to", "i", "i'd", "want", "like", "need", "just", "with", "beats",
];

/// The need phrases, as word sequences, longest first within each need so the
/// longer reading consumes its words. Verb-like single words ("unwind",
/// "concentrate") need a "to" in front: bare, they read as a title ("play
/// Concentrate").
const MOOD_PHRASES: &[(&[&str], Mood)] = &[
    (&["music", "for", "the", "morning"], Mood::Wake),
    (&["morning", "music"], Mood::Wake),
    (&["wake", "up", "music"], Mood::Wake),
    (&["wake-up", "music"], Mood::Wake),
    (&["to", "wake", "up"], Mood::Wake),
    (&["waking", "up"], Mood::Wake),
    (&["for", "waking"], Mood::Wake),
    (&["the", "end", "of", "the", "day"], Mood::Unwind),
    (&["end", "of", "the", "day"], Mood::Unwind),
    (&["end", "of", "day"], Mood::Unwind),
    (&["end-of-day"], Mood::Unwind),
    (&["after", "work"], Mood::Unwind),
    (&["help", "me", "unwind"], Mood::Unwind),
    (&["to", "unwind"], Mood::Unwind),
    (&["to", "decompress"], Mood::Unwind),
    (&["music", "for", "working"], Mood::Focus),
    (&["for", "working"], Mood::Focus),
    (&["work", "music"], Mood::Focus),
    (&["working", "music"], Mood::Focus),
    (&["to", "work", "to"], Mood::Focus),
    (&["focus", "music"], Mood::Focus),
    (&["to", "focus"], Mood::Focus),
    (&["coding", "music"], Mood::Focus),
    (&["coding", "beats"], Mood::Focus),
    (&["for", "coding"], Mood::Focus),
    (&["to", "code", "to"], Mood::Focus),
    (&["to", "concentrate"], Mood::Focus),
    (&["the", "middle", "of", "the", "night"], Mood::Night),
    (&["middle", "of", "the", "night"], Mood::Night),
    (&["late", "night"], Mood::Night),
    (&["late-night"], Mood::Night),
    (&["night", "music"], Mood::Night),
    (&["pick", "me", "up"], Mood::Lift),
    (&["pick-me-up"], Mood::Lift),
    (&["cheer", "me", "up"], Mood::Lift),
    (&["upbeat"], Mood::Lift),
    (&["more", "motion"], Mood::Motion),
    (&["more", "movement"], Mood::Motion),
    (&["more", "energy"], Mood::Motion),
    (&["more", "groove"], Mood::Motion),
    (&["more", "energetic"], Mood::Motion),
    (&["more", "danceable"], Mood::Motion),
];

/// Words that negate (rather than qualify) when they are not the "not <dark>"
/// shape. Left over in a mood frame they make the ask a negation of the need
/// ("I want no upbeat music"), which is refused, never played.
const MOOD_NEGATORS: &[&str] = &["not", "no", "nothing", "never", "without"];

/// Read the need off `wv` and return it with the words it did not account for:
/// the need phrase and every "[but] not <dark word>" qualifier are consumed. The
/// calm-not-dark shape wins over a phrase so "calm, not eerie" stays CalmWarm.
fn mood_need<'a>(wv: &[&'a str]) -> Option<(Mood, Vec<&'a str>)> {
    let mut used = vec![false; wv.len()];
    let mut negated_dark = false;
    for i in 0..wv.len().saturating_sub(1) {
        if MOOD_NEGATORS.contains(&wv[i]) && DARK_WORDS.contains(&wv[i + 1]) {
            negated_dark = true;
            used[i] = true;
            used[i + 1] = true;
            if i > 0 && wv[i - 1] == "but" {
                used[i - 1] = true;
            }
        }
    }
    let calm = wv.iter().position(|w| *w == "calm");
    let warm = wv.iter().position(|w| matches!(*w, "warm" | "cozy" | "cosy"));
    let need = if let (Some(c), true) = (calm, negated_dark || warm.is_some()) {
        used[c] = true;
        if let Some(w) = warm {
            used[w] = true;
        }
        Mood::CalmWarm
    } else {
        let (phrase, need, at) = MOOD_PHRASES.iter().find_map(|(p, m)| {
            wv.windows(p.len())
                .enumerate()
                .find(|(i, win)| win == p && !used[*i..*i + p.len()].iter().any(|u| *u))
                .map(|(i, _)| (*p, *m, i))
        })?;
        used[at..at + phrase.len()].iter_mut().for_each(|u| *u = true);
        need
    };
    let rest = wv.iter().zip(&used).filter(|(_, u)| !**u).map(|(w, _)| *w).collect();
    Some((need, rest))
}

/// Does the mood rule own this utterance? For [`crate::daemon_first`]. A refused
/// negated need ("no upbeat music") is not owned: the daemon would refuse it too.
pub fn is_mood_ask(utterance: &str) -> bool {
    matches!(mood(utterance), Some(Ok(_)))
}

/// "waking up music" / "end of day" / "calm not eerie" / "queue 3 tracks for
/// working" -> one immediate [`Selector::Mood`] selection. A queue verb appends;
/// anything else is a request to HEAR it, so it plays now. The WHOLE utterance must
/// be the mood ask: once the need phrase and its "not <dark>" qualifiers are read,
/// every remaining word must sit in [`MOOD_FRAME`], else `None` and the other rules
/// see it. A leftover negator over an otherwise clean frame ("I want no upbeat
/// music") is `Some(Err)`: it negates the need and is refused, not played.
fn mood(text: &str) -> Option<Result<Vec<RawPlan>, NlError>> {
    let wd = words(text);
    let wv: Vec<&str> = wd.iter().map(String::as_str).collect();
    let (need, rest) = mood_need(&wv)?;
    // "coding beats no voices" / "instrumental focus music": a voice ruled out (or
    // "instrumental" named) narrows the need to songs MEASURED instrumental. Read
    // before the frame so the negation is not mistaken for one of the need.
    let mut voiceless = false;
    let mut kept = Vec::with_capacity(rest.len());
    let mut i = 0;
    while i < rest.len() {
        let w = rest[i];
        if matches!(w, "no" | "without") && rest.get(i + 1).is_some_and(|n| VOICE_WORDS.contains(n)) {
            voiceless = true;
            i += 2;
            continue;
        }
        if matches!(w, "instrumental" | "instrumentals") {
            voiceless = true;
        } else {
            kept.push(w);
        }
        i += 1;
    }
    // A voice word left over is not negated ("focus music with vocals"): not ours.
    if kept.iter().any(|w| VOICE_WORDS.contains(w)) {
        return None;
    }
    let rest = kept;
    // "more motion" right under a play/queue verb ("play More Motion") names an
    // artist or album, so it is not ours - UNLESS the frame marks it as the need: a
    // count, a quantifier or a kind-of-music noun ("queue 2 more motion tracks",
    // "play some more motion music") cannot be read as a bare name.
    let verbed = rest
        .iter()
        .any(|w| matches!(*w, "play" | "put" | "queue" | "add" | "enqueue" | "append" | "start" | "on"));
    let marked = rest.iter().any(|w| {
        w.parse::<u32>().is_ok()
            || matches!(
                *w,
                "some" | "few" | "couple" | "something" | "with" | "music" | "tracks" | "track" | "songs"
                    | "song" | "stuff" | "beats"
            )
    });
    if need == Mood::Motion && verbed && !marked {
        return None;
    }
    let framed = |w: &&str| MOOD_FRAME.contains(w) || w.parse::<u32>().is_ok();
    if !rest.iter().all(|w| framed(w) || MOOD_NEGATORS.contains(w)) {
        return None;
    }
    if let Some(neg) = rest.iter().find(|w| MOOD_NEGATORS.contains(w)) {
        return Some(Err(NlError::Ambiguous(format!(
            "\"{neg}\" negates the ask; say what to do rather than what not to (e.g. \"sleep off\", \"clear filters\")"
        ))));
    }
    let count = leading_count(&wv).unwrap_or(DEFAULT_ENQUEUE_COUNT);
    let selector = if voiceless { Selector::MoodInstrumental(need) } else { Selector::Mood(need) };
    let action = match wv.first().copied() {
        Some("queue" | "add" | "enqueue" | "append") => Action::Enqueue { selector, count },
        _ => Action::PlayNow { selector, count },
    };
    Some(Ok(vec![plan(RawTrigger::Immediate, action, true)]))
}

/// Every word a taste ask may carry besides its marker. Closed, like
/// [`MOOD_FRAME`]: "play something I like by Tosca" is not ours.
const TASTE_FRAME: &[&str] = &[
    "play", "put", "on", "queue", "add", "enqueue", "append", "start", "give", "me", "some",
    "something", "music", "songs", "song", "tracks", "track", "stuff", "please", "a", "few",
    "couple", "of", "up", "the", "my", "usual", "i", "i'd", "id", "d", "would", "like", "love",
    "kind", "sort", "just", "that", "what",
];

/// Does the taste rule own this utterance? For [`crate::daemon_first`].
pub fn is_taste_ask(utterance: &str) -> bool {
    taste(utterance).is_some()
}

/// "something I like" / "my usual" / "queue 3 songs I love" -> one immediate
/// [`Selector::Taste`] selection, which the daemon fills from his implicit taste
/// lanes. The marker is "usual", or "like"/"love" said by "I"; every other word
/// must sit in [`TASTE_FRAME`]. A queue verb appends; anything else plays now.
fn taste(text: &str) -> Option<Vec<RawPlan>> {
    let wd = words(text);
    let wv: Vec<&str> = wd.iter().map(String::as_str).collect();
    let usual = wv.contains(&"usual");
    let liked = wv.windows(2).any(|p| matches!(p[0], "i" | "i'd" | "id") && matches!(p[1], "like" | "love"))
        || wv.windows(3).any(|p| p[0] == "i" && matches!(p[1], "d" | "would") && matches!(p[2], "like" | "love"));
    if !(usual || liked) {
        return None;
    }
    if !wv.iter().all(|w| TASTE_FRAME.contains(w) || w.parse::<u32>().is_ok()) {
        return None;
    }
    let count = leading_count(&wv).unwrap_or(DEFAULT_ENQUEUE_COUNT);
    let selector = Selector::Taste;
    let action = match wv.first().copied() {
        Some("queue" | "add" | "enqueue" | "append") => Action::Enqueue { selector, count },
        _ => Action::PlayNow { selector, count },
    };
    Some(vec![plan(RawTrigger::Immediate, action, true)])
}

/// "play my favorites" -> PlayNow{Starred}; "queue|add my favorites" ->
/// Enqueue{Starred} (append-only); "shuffle my favorites" -> random ON, then
/// PlayNow{Starred}. Anything else naming favorites is not understood here (a
/// "star this" write has no Action yet - punt rather than guess).
fn favorites(wv: &[&str]) -> Result<Vec<RawPlan>, NlError> {
    let count = leading_count(wv).unwrap_or(DEFAULT_FAVORITES_COUNT);
    let first = wv.first().copied().unwrap_or("");
    let play_now = || plan(RawTrigger::Immediate, Action::PlayNow { selector: Selector::Starred, count }, true);
    match first {
        "play" | "put" | "throw" | "start" => Ok(vec![play_now()]),
        "shuffle" => Ok(vec![
            plan(RawTrigger::Immediate, Action::SetMode { mode: PlayMode::Random, on: true }, true),
            play_now(),
        ]),
        "queue" | "add" | "enqueue" | "append" => Ok(vec![plan(
            RawTrigger::Immediate,
            Action::Enqueue { selector: Selector::Starred, count },
            true,
        )]),
        _ => Err(NlError::NotUnderstood),
    }
}

/// Map a word to the playback mode it names, if any.
fn mode_word(w: &str) -> Option<PlayMode> {
    Some(match w {
        "shuffle" | "shuffling" | "shuffled" | "random" | "randomize" | "unshuffle" => {
            PlayMode::Random
        }
        "repeat" | "repeating" | "loop" | "looping" => PlayMode::Repeat,
        "single" => PlayMode::Single,
        "consume" | "consuming" => PlayMode::Consume,
        _ => return None,
    })
}

/// Playback modes. Exactly one mode word must appear (two is ambiguous, e.g.
/// "repeat and shuffle"); the default direction is ON, flipped by an off-word.
/// "repeat this [song|track]" means repeat-ONE: repeat ON + single ON (the MPD
/// spelling of looping the current track). `Ok(None)` means no mode word.
fn modes(wv: &[&str]) -> Result<Option<Vec<RawPlan>>, NlError> {
    let mut found: Vec<PlayMode> = wv.iter().filter_map(|w| mode_word(w)).collect();
    found.dedup();
    let mode = match found.as_slice() {
        [] => return Ok(None),
        [m] => *m,
        _ => return Err(NlError::Ambiguous("more than one playback mode named".into())),
    };
    // Utterances that only MENTION a mode word inside a longer content request
    // ("play some random jazz") are not mode toggles: keep this to short commands
    // whose other words are all from the closed mode-phrase vocabulary.
    const FILLER: &[&str] = &[
        "turn", "set", "switch", "put", "enable", "disable", "on", "off", "mode", "the",
        "please", "playback", "this", "song", "track", "current", "one", "no", "stop",
        "don't", "dont", "it", "now", "again", "queue", "and", "to",
    ];
    if wv.iter().any(|w| mode_word(w).is_none() && !FILLER.contains(w)) {
        return Ok(None);
    }
    let off = wv
        .iter()
        .any(|w| matches!(*w, "off" | "disable" | "no" | "stop" | "don't" | "dont" | "unshuffle"));
    let set = |mode| plan(RawTrigger::Immediate, Action::SetMode { mode, on: !off }, true);
    let this = wv.iter().any(|w| matches!(*w, "this" | "song" | "track" | "current" | "one"));
    if mode == PlayMode::Repeat && this && !off {
        return Ok(Some(vec![set(PlayMode::Repeat), set(PlayMode::Single)]));
    }
    Ok(Some(vec![set(mode)]))
}

// ── queue intents ───────────────────────────────────────────────────────────

/// Whole utterances that ask to drop repeated rows.
const DEDUPE_ASKS: &[&str] = &[
    "dedupe", "dedup", "dedupe the queue", "dedupe queue", "remove duplicates", "remove the duplicates",
    "drop duplicates", "drop the duplicates", "no duplicates", "remove dupes", "remove the dupes",
    "no dupes", "remove repeats", "remove the repeats", "get rid of the duplicates",
];

/// Whole utterances that ask for a station rather than library songs.
const STATION_ASKS: &[&str] = &[
    "play a station", "play a radio station", "put on a station", "put on a radio station",
    "tune in a station", "tune into a station", "tune in to a station", "play some radio",
    "find me a station", "play a station like this", "a station like this",
];

/// Queue edits and named destinations as intents. `None` when the utterance is not
/// one. "dedupe" removes repeated rows (the first copy and the playing row stay);
/// "jump to X" plays the queued row matching X; "play X next" / "put X next" moves
/// it right after the current track; "play a station" tunes a station for the lane
/// he is in. A named row must be IN the queue, checked against the same text the
/// edit will match, so a title that is not queued is an honest refusal rather than
/// a silent no-op. "save this as X" is answered with the verb that does it.
fn queue_intent(
    text: &str,
    queued: &dyn Fn(&str) -> Vec<String>,
    named: bool,
) -> Option<Result<Vec<RawPlan>, NlError>> {
    let t = text.trim().trim_end_matches(['.', '!', '?']).trim();
    let low = t.to_lowercase();
    let low = low.strip_suffix(" please").unwrap_or(&low).trim();
    if DEDUPE_ASKS.contains(&low) {
        return Some(one(plan(RawTrigger::Immediate, Action::Remove { sel: QueueSelector::Duplicates }, true)));
    }
    if STATION_ASKS.contains(&low) {
        return Some(one(plan(
            RawTrigger::Immediate,
            Action::PlayNow { selector: Selector::Station(None), count: 1 },
            true,
        )));
    }
    for p in ["save this as ", "save this session as ", "save the session as ", "save these as ", "save it as ", "name this "] {
        if strip_prefix_ci(t, p).is_some() {
            return Some(Err(NlError::Unresolvable(
                "a session is named with `arc` (list) then `arc save <n> <name>`, kept locally; saving it as a server playlist is not supported".into(),
            )));
        }
    }
    if !named {
        return None;
    }
    // A named row must be exactly ONE queued row. None queued: not ours ("play some
    // jazz next", "skip to the chorus" fall through to the translators that can
    // enqueue or refuse). Several: name them rather than pick the first.
    let one_row = |name: &str| -> Option<Result<(), NlError>> {
        let hits = queued(name);
        match hits.len() {
            0 => None,
            1 => Some(Ok(())),
            _ => Some(Err(NlError::Ambiguous(format!(
                "\"{name}\" matches {} queued tracks: {}; say which",
                hits.len(),
                hits.join("; ")
            )))),
        }
    };
    for p in ["jump to ", "skip to ", "play from "] {
        if let Some(name) = strip_prefix_ci(t, p) {
            let name = name.trim();
            let nl = name.to_lowercase();
            // A position ("track 4", "the 3rd song", "5") is the positional grammar's,
            // not a title.
            let positional = nl.split_whitespace().any(|w| {
                w.parse::<u32>().is_ok() || parse_ordinal(w).is_some() || matches!(w, "next" | "end" | "last" | "start")
            });
            if positional {
                return None;
            }
            match one_row(name)? {
                Ok(()) => {}
                Err(e) => return Some(Err(e)),
            }
            return Some(one(plan(
                RawTrigger::Immediate,
                Action::Play { sel: QueueSelector::QueryMatch(name.to_string()) },
                true,
            )));
        }
    }
    for p in ["play ", "put ", "move ", "queue "] {
        let Some(rest) = strip_prefix_ci(t, p) else { continue };
        let Some(name) = [" next", " after this", " up next"].iter().find_map(|s| strip_suffix_ci(rest, s)) else {
            continue;
        };
        let name = name.trim();
        if name.is_empty() || ["the", "it", "this", "song", "track", "the song", "the track"].contains(&name.to_lowercase().as_str()) {
            return None;
        }
        match one_row(name)? {
            Ok(()) => {}
            Err(e) => return Some(Err(e)),
        }
        return Some(one(plan(
            RawTrigger::Immediate,
            Action::Move { sel: QueueSelector::QueryMatch(name.to_string()), dest: MoveDest::Relative(1) },
            true,
        )));
    }
    None
}

/// The queued rows carrying `name` in their text, title or artist credit, as
/// "title - artist" labels.
fn queued_in(ctx: &NlContext, name: &str) -> Vec<String> {
    let n = name.trim().to_lowercase();
    if n.is_empty() {
        return Vec::new();
    }
    ctx.queue_rows
        .iter()
        .filter(|r| {
            [Some(r.text.as_str()), Some(r.title.as_str()), r.artist.as_deref()]
                .into_iter()
                .flatten()
                .any(|f| f.to_lowercase().contains(&n))
        })
        .map(|r| match r.artist.as_deref() {
            Some(a) => format!("{} - {a}", r.title),
            None => r.title.clone(),
        })
        .collect()
}

/// Does the queue-intent rule own this utterance whatever the queue holds? For
/// [`crate::daemon_first`]: "dedupe", "play a station", "save this as X". A NAMED
/// row ("jump to X") is not routed here: when X is not queued the rules give it up
/// so a translator that can enqueue X still runs.
pub fn is_queue_intent(utterance: &str) -> bool {
    queue_intent(utterance, &|_| Vec::new(), false).is_some()
}

// ── curation ────────────────────────────────────────────────────────────────

/// Case-insensitive ASCII prefix strip that keeps the ORIGINAL casing of the rest
/// (an artist name is echoed as he typed it).
fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then(|| &s[prefix.len()..])
}

/// Case-insensitive ASCII suffix strip, keeping the original casing.
fn strip_suffix_ci<'a>(s: &'a str, suffix: &str) -> Option<&'a str> {
    let cut = s.len().checked_sub(suffix.len())?;
    let tail = s.get(cut..)?;
    tail.eq_ignore_ascii_case(suffix).then(|| &s[..cut])
}

/// Refinements that need to HEAR the music (vocal presence, energy, motion).
/// hypodj has no such metadata yet; answering them from titles would be a guess.
const CONTENT_WORDS: &[&str] = &[
    "voices", "voice", "vocals", "vocal", "singing", "singer", "lyrics", "words",
    "instrumental", "instrumentals", "motion", "movement", "energy", "energetic",
    "groove", "tempo", "faster", "slower", "brighter", "darker", "heavier",
];

/// Generic nouns that a bare "no X" must not read as an artist name.
const NOT_ARTISTS: &[&str] = &[
    "thanks", "thank you", "music", "songs", "tracks", "song", "track", "sound", "volume",
    "more", "way", "problem", "idea", "", "this", "that", "it",
];

/// Function words that are never an artist name on their own ("no the", "no a").
const STOP_WORDS: &[&str] = &[
    "the", "a", "an", "i", "me", "my", "you", "we", "he", "she", "they", "them", "of", "to", "and",
    "or", "but", "so", "is", "it's", "its", "this", "that", "these", "those", "some", "any",
];

/// Lift a HELD curation exclusion. `None` when the utterance is not one.
/// "clear filters" / "reset the filters" lifts every one; "allow remixes again" /
/// "bring Daft Punk back" / "remixes are fine again" lifts one. An unprefixed
/// phrase (or the loose "bring X") must carry an again/back/fine marker, so a
/// bare "remixes" or "bring me something" never reads as a lift.
fn allow_again(text: &str) -> Option<Vec<RawPlan>> {
    let t = text.trim().trim_end_matches(['.', '!', '?']).trim();
    let low = t.to_lowercase();
    let allow = |filter: Option<CurateFilter>| {
        Some(vec![plan(RawTrigger::Immediate, Action::Allow { filter }, true)])
    };
    const ALL: &[&str] = &[
        "clear filters", "clear the filters", "clear all filters", "clear filter", "clear the filter",
        "reset filters", "reset the filters", "remove filters", "remove the filters", "drop the filters",
        "drop filters", "no filters", "allow everything again", "allow anything again", "unfilter",
        "stop filtering", "lift the filters", "lift filters", "clear exclusions", "clear the exclusions",
    ];
    if ALL.contains(&low.as_str()) {
        return allow(None);
    }
    let marked = |b: &str| {
        let mut b = b;
        let mut hit = false;
        for s in [" again", " back in", " back", " are fine", " is fine", " are ok", " is ok"] {
            if let Some(x) = strip_suffix_ci(b, s) {
                b = x.trim_end();
                hit = true;
            }
        }
        (b.to_string(), hit)
    };
    let mut body = None;
    for (p, need) in [
        ("allow ", false),
        ("bring back ", false),
        ("unblock ", false),
        ("unfilter ", false),
        ("stop filtering ", false),
        ("stop excluding ", false),
        ("bring ", true),
    ] {
        if let Some(rest) = strip_prefix_ci(t, p) {
            body = Some((rest.trim(), need));
            break;
        }
    }
    let (name, hit) = match body {
        Some((b, need)) => {
            let (b, hit) = marked(b);
            (b, hit || !need)
        }
        None => marked(t),
    };
    if !hit {
        return None;
    }
    let mut name = name.as_str();
    for lead in ["the ", "some ", "any "] {
        if let Some(b) = strip_prefix_ci(name, lead) {
            name = b;
        }
    }
    let nl = name.to_lowercase();
    if matches!(nl.as_str(), "remixes" | "remix" | "rmx" | "remixed tracks") {
        return allow(Some(CurateFilter::Remixes));
    }
    if matches!(nl.as_str(), "live" | "live versions" | "live tracks" | "live recordings" | "live songs") {
        return allow(Some(CurateFilter::Live));
    }
    if matches!(nl.as_str(), "everything" | "anything" | "it all" | "all") {
        return allow(None);
    }
    if NOT_ARTISTS.contains(&nl.as_str()) || nl.split_whitespace().count() > 5 {
        return None;
    }
    allow(Some(CurateFilter::Artist(name.to_string())))
}

/// Subtractive curation over the UPCOMING queue. `Ok(None)` when the utterance is
/// not a curation request (the caller falls through to the other rules). Every
/// hit is one immediate `Remove { Upcoming(filter) }`, which the daemon journals,
/// so `undo` restores the rows.
fn curate(text: &str, ctx: &NlContext) -> Result<Option<Vec<RawPlan>>, NlError> {
    let t = text.trim().trim_end_matches(['.', '!', '?']).trim();
    let low = t.to_lowercase();
    let lw = words(t);
    let content = lw.iter().any(|w| CONTENT_WORDS.contains(&w.as_str()));
    let refining = ["no ", "less ", "more ", "fewer ", "without ", "drop ", "skip ", "only "]
        .iter()
        .any(|p| low.starts_with(p));
    if content && refining {
        return Err(NlError::Unresolvable(
            "hypodj selects on measured audio for \"no vocals\" and \"more motion\" (energy), not yet on tempo, brightness or more vocals".into(),
        ));
    }
    let mut body = None;
    let mut by_artist_only = false;
    for p in ["no more ", "no ", "without ", "none of ", "lose the ", "drop ", "skip ", "remove ", "cut "] {
        if let Some(rest) = strip_prefix_ci(t, p) {
            by_artist_only = !matches!(p, "no more " | "no " | "without " | "none of ");
            body = Some(rest.trim());
            break;
        }
    }
    let Some(mut body) = body else { return Ok(None) };
    for tail in [" please", " anymore", " from the queue", " in the queue", " from the list"] {
        if let Some(b) = strip_suffix_ci(body, tail) {
            body = b.trim_end();
        }
    }
    for lead in ["the ", "any ", "all "] {
        if let Some(b) = strip_prefix_ci(body, lead) {
            body = b;
        }
    }
    let bl = body.to_lowercase();
    let remove = |f: CurateFilter| {
        Ok(Some(vec![plan(
            RawTrigger::Immediate,
            Action::Remove { sel: QueueSelector::Upcoming(f) },
            true,
        )]))
    };
    if matches!(bl.as_str(), "remixes" | "remix" | "remixed tracks" | "remixed stuff" | "rmx") {
        return remove(CurateFilter::Remixes);
    }
    if matches!(
        bl.as_str(),
        "live" | "live versions" | "live tracks" | "live stuff" | "live recordings" | "live songs"
    ) {
        return remove(CurateFilter::Live);
    }
    if matches!(
        bl.as_str(),
        "rest of this album" | "rest of the album" | "rest of album" | "this album" | "more of this album"
    ) || bl == "of this album"
    {
        return remove(CurateFilter::RestOfAlbum);
    }
    // "drop everything by X" / "skip anything by X": a verb-led removal must name
    // its artist with "by", so a bare "skip this" never reads as an artist.
    let mut name = body;
    if by_artist_only {
        let mut found = None;
        for p in ["everything by ", "anything by ", "songs by ", "tracks by ", "stuff by ", "by "] {
            if let Some(n) = strip_prefix_ci(body, p) {
                found = Some(n.trim());
                break;
            }
        }
        match found {
            Some(n) => name = n,
            None => return Ok(None),
        }
    } else {
        for p in ["more ", "songs by ", "tracks by ", "stuff by "] {
            if let Some(n) = strip_prefix_ci(name, p) {
                name = n.trim();
            }
        }
    }
    let mut lead_only = false;
    for s in [" as the lead artist", " as lead artist", " as the main artist", " as main artist", " as the lead", " as lead", " leading"] {
        if let Some(n) = strip_suffix_ci(name, s) {
            name = n.trim_end();
            lead_only = true;
            break;
        }
    }
    let nl = name.to_lowercase();
    if NOT_ARTISTS.contains(&nl.as_str()) || STOP_WORDS.contains(&nl.as_str()) {
        return Ok(None);
    }
    let name = name.to_string();
    let filter = if lead_only { CurateFilter::LeadArtist(name.clone()) } else { CurateFilter::Artist(name.clone()) };
    // An artist is only an artist if the queue credits one by that name, judged by
    // the very predicate the remove runs - otherwise "no jazz" or "no i mean the
    // other one" would arm an exclusion for a name nobody has.
    // The library artist index qualifies a name too (an exact, case-insensitive
    // artist name), so an exclusion can be held BEFORE the artist is queued.
    let in_library = ctx.library_artists.iter().any(|a| a.trim().to_lowercase() == nl.trim());
    if !in_library && !ctx.queue_rows.iter().any(|r| hypodj_core::plan::curate_matches(&filter, r, None)) {
        return Err(NlError::Ambiguous(format!("no artist \"{name}\" in the queue or library")));
    }
    remove(filter)
}

/// "sleep in 30 minutes" / "sleep timer 45 minutes" / "go to sleep in an hour"
/// -> after the span, fade OUT over the default sleep fade (the `sleep` command's
/// shape). A sleep with no readable duration is Ambiguous: guessing a span would
/// arm a timer the user never set.
fn sleep(tv: &[&str]) -> Result<RawPlan, NlError> {
    let secs = (0..tv.len())
        .find_map(|i| {
            parse_dur(tv, i)
                .filter(|_| tv[i].starts_with(|c: char| c.is_ascii_digit()) || word_qty(tv, i).is_some())
        })
        .map(|(s, _)| s)
        .ok_or_else(|| NlError::Ambiguous("sleep for how long?".into()))?;
    Ok(plan(
        RawTrigger::SpanElapsed { secs },
        Action::Fade(FadeIntentIr::Out { secs: DEFAULT_SLEEP_FADE_SECS as f64 }),
        true,
    ))
}

// ── ordinals ────────────────────────────────────────────────────────────────

/// Closed ordinal lexicon first..tenth (+ the "1st".."10th"/"3rd" digit forms).
/// Anything outside the closed set ("last", roman numerals, "twenty-third") is
/// NOT an ordinal here (the caller returns NotUnderstood so the model may punt).
fn parse_ordinal(w: &str) -> Option<usize> {
    let n = match w {
        "first" => 1, "second" => 2, "third" => 3, "fourth" => 4, "fifth" => 5,
        "sixth" => 6, "seventh" => 7, "eighth" => 8, "ninth" => 9, "tenth" => 10,
        _ => {
            let digits = w
                .trim_end_matches("st")
                .trim_end_matches("nd")
                .trim_end_matches("rd")
                .trim_end_matches("th");
            let v: usize = digits.parse().ok()?;
            if w == digits {
                // A bare number ("3") is NOT an ordinal ("the 3 track" is not a
                // phrasing we accept); require an ordinal suffix or word.
                return None;
            }
            v
        }
    };
    (1..=10).contains(&n).then_some(n)
}


// ── fades ─────────────────────────────────────────────────────────────────────

fn fade_dir(tv: &[&str]) -> FadeIntentIr {
    // Explicit "fade in" -> In; everything else defaults to Out (colloquial
    // "fade [out]"); the echo spells the guessed direction out.
    let fi = tv.iter().position(|t| *t == "fade");
    match fi.and_then(|i| tv.get(i + 1)) {
        Some(&"in") => FadeIntentIr::In { secs: DEFAULT_FADE_SECS },
        _ => FadeIntentIr::Out { secs: DEFAULT_FADE_SECS },
    }
}

fn set_fade_secs(dir: FadeIntentIr, secs: f64) -> FadeIntentIr {
    match dir {
        FadeIntentIr::In { .. } => FadeIntentIr::In { secs },
        FadeIntentIr::Out { .. } => FadeIntentIr::Out { secs },
        other => other,
    }
}

/// "fade the Nth track [counting current as 1st]" -> QueuePosition + Fade.
fn fade_track(tv: &[&str], low: &str) -> Result<RawPlan, NlError> {
    // "fade out soon after this track": a vague deferral, not an ordinal.
    vague_time(tv, low, "fade out")?;
    // The ordinal right before "track"/"song".
    let n = tv
        .windows(2)
        .find_map(|w| {
            if w[1] == "track" || w[1] == "song" {
                parse_ordinal(w[0])
            } else {
                None
            }
        })
        .ok_or(NlError::NotUnderstood)?;
    let base = if low.contains("counting current")
        || low.contains("including this")
        || low.contains("from here")
    {
        PosBase::CurrentIsOne
    } else {
        PosBase::Absolute
    };
    let dir = fade_dir(tv);
    Ok(plan(
        RawTrigger::QueuePosition { n, base },
        Action::Fade(dir),
        true,
    ))
}

/// "fade out [in <dur>|at <time>|over <dur>|<dur>]" - the TRIGGER-vs-FADE-DURATION
/// preposition gate. "in/at" bind the TRIGGER; "over/for/across" or a bare trailing
/// duration bind the FADE secs.
fn fade_immediate(
    tv: &[&str],
    low: &str,
    text: &str,
    ctx: &NlContext,
) -> Result<RawPlan, NlError> {
    let fi = tv.iter().position(|t| *t == "fade").ok_or(NlError::NotUnderstood)?;
    vague_time(tv, low, if tv.get(fi + 1) == Some(&"in") { "fade in" } else { "fade out" })?;
    // Skip the explicit direction word so "fade in 20 minutes" reads "in" as the
    // DIRECTION, not a trigger preposition.
    let mut rest_start = fi + 1;
    if matches!(tv.get(rest_start), Some(&"out") | Some(&"in")) {
        rest_start += 1;
    }
    let rest = &tv[rest_start.min(tv.len())..];

    let mut dir = fade_dir(tv);
    let mut trigger = RawTrigger::Immediate;
    let mut i = 0;
    while i < rest.len() {
        match rest[i] {
            "over" | "for" | "across" => {
                let (secs, c) = parse_dur(rest, i + 1).ok_or(NlError::NotUnderstood)?;
                dir = set_fade_secs(dir, secs);
                i += 1 + c;
            }
            "in" => {
                let (secs, c) = parse_dur(rest, i + 1).ok_or(NlError::NotUnderstood)?;
                trigger = RawTrigger::SpanElapsed { secs };
                i += 1 + c;
            }
            "at" => {
                let (_, _, c) = parse_clock(rest, i + 1, low).ok_or(NlError::NotUnderstood)?;
                trigger = at_trigger(rest, i, low, ctx).ok_or(NlError::NotUnderstood)?;
                i += 1 + c;
            }
            _ => {
                // A bare trailing duration after "fade out" binds the FADE secs.
                if let Some((secs, c)) = parse_dur(rest, i) {
                    dir = set_fade_secs(dir, secs);
                    i += c;
                } else {
                    i += 1;
                }
            }
        }
    }
    let _ = text;
    Ok(plan(trigger, Action::Fade(dir), true))
}

/// A VAGUE time ("stop sometime later", "fade out soon", "pause in a bit") names
/// a deferral without saying when. Dropping the vague word would arm the action
/// NOW, the opposite of what was asked, and guessing a span would invent one; so it
/// refuses as Ambiguous (a specific answer that does NOT fall through to the model,
/// which could guess too) with a hint that says how to say when.
///
/// Tokens are NORMALISED first (edge punctuation off, hyphen parts split, an "-ish"
/// suffix dropped) so "soon-ish", "soonish" and "soon." cannot slip past as unknown
/// filler and arm NOW. "bit" and "while" are vague only as "a bit" / "a while" (so
/// "the while loop" is not a deferral). A vague word beside a PRECISE anchor this
/// verb can honour ("at 5", "in 20 minutes", "after this track" for stop/pause)
/// does not refuse: the precise anchor is what gets armed. "later than <time>" is
/// a bound, not a time, so it gets a hint naming the exact form instead.
fn vague_time(tv: &[&str], low: &str, verb: &str) -> Result<(), NlError> {
    const VAGUE: &[&str] = &[
        "later", "soon", "sometime", "eventually", "shortly", "awhile", "whenever",
        "momentarily", "presently", "someday",
    ];
    let norm: Vec<String> = tv
        .iter()
        .flat_map(|t| t.split(['-', '\u{2010}', '\u{2011}', '\u{2012}']))
        .map(|t| t.trim_matches(|c: char| !c.is_alphanumeric()))
        .filter(|t| !t.is_empty())
        .map(|t| match t.strip_suffix("ish") {
            Some(stem) if stem.len() >= 3 => stem.to_string(),
            _ => t.to_string(),
        })
        .collect();
    let nv: Vec<&str> = norm.iter().map(String::as_str).collect();
    let vague = nv.windows(2).any(|w| {
        w == ["some", "point"] || (matches!(w[0], "a" | "little") && matches!(w[1], "bit" | "while"))
    }) || nv.iter().any(|t| VAGUE.contains(t));
    if !vague {
        return Ok(());
    }
    // A bound ("later than 11pm", "no later than 23:00") is not a moment.
    if let Some(p) = nv.windows(2).position(|w| w == ["later", "than"]) {
        if parse_clock(&nv, p + 2, low).is_some() {
            return Err(NlError::Ambiguous(format!(
                "say the exact time, e.g. {verb} at 23:00"
            )));
        }
    }
    let precise = tv.iter().enumerate().any(|(i, t)| match *t {
        "at" => parse_clock(tv, i + 1, low).is_some(),
        "in" => parse_dur(tv, i + 1).is_some(),
        _ => false,
    }) || (verb != "fade out" && verb != "fade in" && low.contains("after this"));
    if precise {
        return Ok(());
    }
    Err(NlError::Ambiguous(format!(
        "say when, e.g. {verb} in 20 minutes or {verb} at 23:30"
    )))
}

// ── stop / pause ──────────────────────────────────────────────────────────────

fn stop_pause(
    tv: &[&str],
    low: &str,
    text: &str,
    ctx: &NlContext,
) -> Result<RawPlan, NlError> {
    let action = if tv.first() == Some(&"pause") { Action::Pause } else { Action::Stop };
    let trigger = boundary_or_time(tv, low, text, ctx)?;
    Ok(plan(trigger, action, true))
}

/// Resolve a trailing "after this album|track", "in <dur>", or "at <time>" into a
/// trigger; a bare command with no such tail is Immediate. A missed "album"
/// keyword must NEVER silently downgrade to a track boundary.
fn boundary_or_time(
    tv: &[&str],
    low: &str,
    text: &str,
    ctx: &NlContext,
) -> Result<RawTrigger, NlError> {
    let verb = match tv.first() {
        Some(&"pause") => "pause",
        Some(&"stop") => "stop",
        _ => "wind down",
    };
    vague_time(tv, low, verb)?;
    if low.contains("after this album") {
        return Ok(RawTrigger::AlbumBoundary { track: TrackSel::Current });
    }
    if low.contains("after this track")
        || low.contains("after this song")
        || low.contains("after this")
    {
        return Ok(RawTrigger::TrackAfterCurrent);
    }
    // An explicit "in"/"at" clause MUST parse: a misheard duration/time is a
    // NotUnderstood (punt to the model / loud ACK), NEVER a silent Immediate.
    if recurrence(tv).is_some() {
        let p = tv
            .iter()
            .position(|t| *t == "at")
            .ok_or_else(|| NlError::Ambiguous("a repeating plan needs a time of day (at HH:MM)".into()))?;
        return at_trigger(tv, p, low, ctx).ok_or(NlError::NotUnderstood);
    }
    let at = tv.iter().position(|t| *t == "at");
    if let Some(p) = tv.iter().position(|t| *t == "in") {
        match parse_dur(tv, p + 1) {
            Some((secs, _)) => return Ok(RawTrigger::SpanElapsed { secs }),
            // "in a while" beside "at 5": vague_time let it through because the
            // clock is the precise anchor, so arm that, not a guessed span.
            None if at.is_some() => {}
            // "in a few minutes": a span whose count was left vague.
            // Only with a unit after it: a bare "in a couple" is no span at all.
            None if (matches!(tv.get(p + 1..p + 3), Some(["a", "few" | "couple"]))
                && tv.get(p + 3).is_some_and(|u| unit_secs(u).is_some()))
                || (matches!(tv.get(p + 1), Some(&"few" | &"several" | &"some"))
                    && tv.get(p + 2).is_some_and(|u| unit_secs(u).is_some())) =>
            {
                return Err(NlError::Ambiguous(format!(
                    "say how many, e.g. {verb} in 5 minutes"
                )));
            }
            None => return Err(NlError::NotUnderstood),
        }
    }
    // A recurrence ("every day", "on weekdays") names a time-of-day schedule: it
    // needs an "at <time>", and must never degrade to a one-shot "in"/Immediate.
    if recurrence(tv).is_some() && at.is_none() {
        return Err(NlError::Ambiguous("a repeating plan needs a time of day (at HH:MM)".into()));
    }
    if let Some(p) = at {
        return at_trigger(tv, p, low, ctx).ok_or(NlError::NotUnderstood);
    }
    // A DEFERRAL conjunction we did not resolve above ("stop after the album ends",
    // "pause once this song finishes") is a deferred intent we could not parse -
    // punt (NotUnderstood), NEVER silently downgrade to stopping NOW. A bare
    // "stop"/"pause" or only filler words ("stop now") still falls through to
    // Immediate.
    const DEFER_WORDS: &[&str] = &["after", "when", "once", "until", "before"];
    if tv.iter().any(|t| DEFER_WORDS.contains(t)) {
        return Err(NlError::NotUnderstood);
    }
    let _ = text;
    Ok(RawTrigger::Immediate)
}

// ── calmer / similar ──────────────────────────────────────────────────────────

fn calmer_similar(tv: &[&str], calmer: bool, ctx: &NlContext) -> Result<RawPlan, NlError> {
    let id = ctx
        .current
        .clone()
        .ok_or_else(|| NlError::Unresolvable("nothing playing to match".into()))?;
    let count = leading_count(tv).unwrap_or(DEFAULT_ENQUEUE_COUNT);
    let selector = if calmer { Selector::Calmer(id) } else { Selector::Similar(id) };
    // A "play" ask must START playback, never silently append (the play_now
    // correction): "play something calmer" enqueue-then-starts NOW, matching
    // "play something calm" (no -er, which reaches the model and play_now-starts).
    // A bare "something calmer" / "more like this" stays append-only.
    if leads_with_play(tv) {
        return Ok(plan(
            RawTrigger::Immediate,
            Action::PlayNow { selector, count },
            true,
        ));
    }
    // Immediate, not TrackAfterCurrent: Enqueue is APPEND-ONLY, so firing now lands
    // the tracks exactly where firing at the next track start would, and it needs no
    // next track to exist (a one-track queue has none: "position out of range").
    Ok(plan(RawTrigger::Immediate, Action::Enqueue { selector, count }, true))
}

/// A leading start-playback verb ("play"/"put on"/"throw on"/"start"). Present ->
/// the ask STARTS playback (Action::PlayNow) rather than appending after current.
fn leads_with_play(tv: &[&str]) -> bool {
    matches!(tv.first(), Some(&"play") | Some(&"put") | Some(&"throw") | Some(&"start"))
}

/// A leading small count in "play 3 calmer tracks"; None -> use the default.
fn leading_count(tv: &[&str]) -> Option<u32> {
    tv.iter().find_map(|t| t.parse::<u32>().ok())
}

// ── wake ──────────────────────────────────────────────────────────────────────

/// "wake me at 7 with jazz" -> ONE [`Action::Wake`] at the resolved WallClock
/// instant. A single atomic Wake (enqueue -> start-from-silence -> play -> ramp IN)
/// is what actually STARTS playback from a stopped / wound-down deck; a plain
/// Enqueue + Fade(In) pair is append-only + volume-only and would be a silent no-op
/// from silence. Matches the direct `wake` command (`HypodjHandler::wake_set`).
fn wake(tv: &[&str], low: &str, text: &str, ctx: &NlContext) -> Result<Vec<RawPlan>, NlError> {
    let at_pos = tv.iter().position(|t| *t == "at").ok_or(NlError::NotUnderstood)?;
    // "wake me every weekday at 7" is a RECURRING wake; a bare "at 7" is one-shot.
    let trigger = at_trigger(tv, at_pos, low, ctx)
        .ok_or_else(|| NlError::Ambiguous("could not read the wake time".into()))?;
    // Optional "with <X>" selector; None means wake into the existing queue.
    let selector = with_selector(text);
    Ok(vec![plan(trigger, Action::Wake { selector, count: DEFAULT_ENQUEUE_COUNT }, true)])
}

/// The "with <X>" selector class: Genre only for the closed lexicon, else Query
/// (safe free-text). Uses the ORIGINAL-case text so a Query keeps "Bon Iver".
fn with_selector(text: &str) -> Option<Selector> {
    // Locate " with " in the ORIGINAL text via a case-insensitive ASCII byte-window
    // match. Searching the lowercased copy and slicing the original desyncs when a
    // preceding char changes byte length under lowercasing (garbled selector, or a
    // mid-codepoint slice panic). The needle is pure ASCII, so the match position
    // is a valid char boundary in `text`.
    let needle = b" with ";
    let idx = text
        .as_bytes()
        .windows(needle.len())
        .position(|w| w.eq_ignore_ascii_case(needle))?;
    let raw = text[idx + needle.len()..].trim();
    // Trim trailing punctuation AND a small set of politeness filler words
    // ("please", "thanks", "thank you") so "with jazz please" resolves the closed
    // genre "jazz", not the free-text Query "jazz please".
    let raw = strip_trailing_filler(raw);
    if raw.is_empty() {
        return None;
    }
    let key = raw.to_lowercase();
    if GENRES.contains(&key.as_str()) {
        Some(Selector::Genre(raw.to_string()))
    } else {
        Some(Selector::Query(raw.to_string()))
    }
}

/// Strip trailing punctuation and politeness filler ("please", "thanks", "thank
/// you") from a selector phrase, iterating so "with jazz please." reduces to
/// "jazz". Borrows from the input (no allocation); case-insensitive match on a
/// whole trailing word (never a mid-word suffix).
fn strip_trailing_filler(s: &str) -> &str {
    const FILLER: &[&str] = &["thank you", "thanks", "please"];
    let mut cur = s.trim().trim_end_matches(['.', '!', '?', ',']).trim();
    loop {
        let mut stripped = false;
        for f in FILLER {
            if cur.len() > f.len() && cur.is_char_boundary(cur.len() - f.len()) {
                let split = cur.len() - f.len();
                let head = &cur[..split];
                let tail = &cur[split..];
                // Whole-word boundary: the filler must be preceded by a space so
                // "increase" is never truncated by the "please"... (it is not a
                // suffix here, but the space guard keeps the match honest).
                if tail.eq_ignore_ascii_case(f) && head.ends_with(' ') {
                    cur = head.trim_end().trim_end_matches(['.', '!', '?', ',']).trim_end();
                    stripped = true;
                    break;
                }
            }
        }
        if !stripped {
            return cur;
        }
    }
}

// ── duration / time parsing ───────────────────────────────────────────────────

/// Parse a duration starting at `toks[i]`: a bare number (seconds), a number +
/// unit word ("20 minutes"), or an `s`-suffixed token ("20s"). Returns the
/// seconds and how many tokens were consumed.
fn parse_dur(toks: &[&str], i: usize) -> Option<(f64, usize)> {
    let t = toks.get(i)?;
    if let Some(v) = t.strip_suffix('s') {
        if let Ok(n) = v.parse::<f64>() {
            if n.is_finite() && n >= 0.0 {
                return Some((n, 1));
            }
        }
    }
    let Ok(n) = t.parse::<f64>() else {
        return word_dur(toks, i);
    };
    if !n.is_finite() || n < 0.0 {
        return None;
    }
    match toks.get(i + 1).and_then(|u| unit_secs(u)) {
        Some(mult) => Some((n * mult, 2)),
        // A recognized-but-unsupported time unit ("days", "weeks", ...) must NOT
        // collapse to bare seconds - that would emit a confident wrong plan
        // ("in 2 days" -> 2s). Punt so the request falls through to NotUnderstood.
        None if toks.get(i + 1).is_some_and(|u| is_unsupported_time_unit(u)) => None,
        None => Some((n, 1)),
    }
}

/// A SPOKEN duration at `toks[i]`: a word quantity ([`word_qty`]) that MUST be
/// followed by a time unit, plus an optional "and a half" ("an hour and a half").
/// Unlike digits, a word with no unit is never read as bare seconds: "in a bit" or
/// "in a couple" is not a span, and guessing one would arm a timer nobody set.
fn word_dur(toks: &[&str], i: usize) -> Option<(f64, usize)> {
    let (n, used) = word_qty(toks, i)?;
    let mult = unit_secs(toks.get(i + used)?)?;
    let mut consumed = used + 1;
    let mut secs = n * mult;
    if toks.get(i + consumed..i + consumed + 3) == Some(&["and", "a", "half"][..]) {
        secs += mult / 2.0;
        consumed += 3;
    }
    Some((secs, consumed))
}

/// A spoken quantity at `toks[i]` as `(value, tokens consumed)`: "a"/"an"/"one",
/// "half a"/"half an", "a couple of", and the cardinals zero to ninety-nine, written
/// as one word, hyphenated ("twenty-five") or as two ("twenty five").
fn word_qty(toks: &[&str], i: usize) -> Option<(f64, usize)> {
    let t = *toks.get(i)?;
    let next = toks.get(i + 1).copied();
    match t {
        "a" | "an" if next == Some("couple") => {
            Some((2.0, if toks.get(i + 2) == Some(&"of") { 3 } else { 2 }))
        }
        "couple" => Some((2.0, if next == Some("of") { 2 } else { 1 })),
        "half" => Some((0.5, if matches!(next, Some("a" | "an")) { 2 } else { 1 })),
        "a" | "an" => Some((1.0, 1)),
        _ => {
            if let Some((tens, ones)) = t.split_once('-') {
                return Some((tens_word(tens)? + unit_word(ones).filter(|&n| n > 0.0 && n < 10.0)?, 1));
            }
            if let Some(tens) = tens_word(t) {
                if let Some(ones) = next.and_then(unit_word).filter(|&n| n > 0.0 && n < 10.0) {
                    return Some((tens + ones, 2));
                }
                return Some((tens, 1));
            }
            unit_word(t).map(|n| (n, 1))
        }
    }
}

fn unit_word(w: &str) -> Option<f64> {
    const WORDS: [&str; 20] = [
        "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
        "eleven", "twelve", "thirteen", "fourteen", "fifteen", "sixteen", "seventeen",
        "eighteen", "nineteen",
    ];
    WORDS.iter().position(|x| *x == w).map(|n| n as f64)
}

fn tens_word(w: &str) -> Option<f64> {
    const WORDS: [&str; 8] = ["twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety"];
    WORDS.iter().position(|x| *x == w).map(|n| (n as f64 + 2.0) * 10.0)
}

fn unit_secs(w: &str) -> Option<f64> {
    match w {
        "second" | "seconds" | "sec" | "secs" | "s" => Some(1.0),
        "minute" | "minutes" | "min" | "mins" | "m" => Some(60.0),
        "hour" | "hours" | "hr" | "hrs" | "h" => Some(3600.0),
        _ => None,
    }
}

/// Time-unit words we deliberately do NOT support. A number followed by one of
/// these is an out-of-range duration request, not a bare-seconds count, so
/// `parse_dur` punts rather than silently dropping the unit.
fn is_unsupported_time_unit(w: &str) -> bool {
    matches!(
        w,
        "day" | "days"
            | "week" | "weeks"
            | "month" | "months"
            | "year" | "years"
            | "millisecond" | "milliseconds" | "ms"
    )
}

/// Parse a clock time at `toks[i]` ("7", "7:30", "7pm", "7:30am") into the NEXT
/// matching absolute UTC instant via `ctx.tz`. A bare hour with no meridian
/// defaults to AM (a wake implies morning); "pm"/"night"/"evening" force PM.
///
/// Read a clock time ("7", "7:30", "7pm", "7 pm", "23:00") at `toks[i]` as a
/// 24h `(hour, minute, tokens consumed)`.
fn parse_clock(toks: &[&str], i: usize, low: &str) -> Option<(u32, u32, usize)> {
    let mut raw = toks.get(i)?.to_string();
    let mut consumed = 1;
    let mut meridian: Option<bool> = None; // Some(true) = pm
    if let Some(v) = raw.strip_suffix("pm") {
        meridian = Some(true);
        raw = v.to_string();
    } else if let Some(v) = raw.strip_suffix("am") {
        meridian = Some(false);
        raw = v.to_string();
    }
    let (h, m) = parse_hm(&raw)?;
    if meridian.is_none() {
        match toks.get(i + 1).map(|s| *s) {
            Some("pm") => {
                meridian = Some(true);
                consumed = 2;
            }
            Some("am") => {
                meridian = Some(false);
                consumed = 2;
            }
            _ => {}
        }
    }
    if meridian.is_none() && (low.contains("night") || low.contains("evening") || low.contains("pm")) {
        meridian = Some(true);
    }
    let hour24 = apply_meridian(h, meridian.unwrap_or(false))?;
    if m > 59 {
        return None;
    }
    Some((hour24, m, consumed))
}

/// Read a clock time at `toks[i]` and resolve it to the next local occurrence.
fn parse_time(
    toks: &[&str],
    i: usize,
    low: &str,
    ctx: &NlContext,
) -> Option<(chrono::DateTime<Utc>, usize)> {
    let (h, m, consumed) = parse_clock(toks, i, low)?;
    Some((resolve_next_local(ctx, h, m)?, consumed))
}

/// The trigger for an "at <time>" clause whose "at" sits at `toks[at]`: a
/// RECURRING [`RawTrigger::Daily`] when the utterance names a recurrence, else
/// the one-shot next local occurrence. The recurrence is read from the WHOLE
/// utterance (`low`), so it may come before or after the time.
fn at_trigger(toks: &[&str], at: usize, low: &str, ctx: &NlContext) -> Option<RawTrigger> {
    let all: Vec<&str> = low.split_whitespace().collect();
    match recurrence(&all) {
        Some(days) => {
            let (h, m, _) = parse_clock(toks, at + 1, low)?;
            Some(RawTrigger::Daily { hour: h as u8, minute: m as u8, days })
        }
        None => parse_time(toks, at + 1, low, ctx).map(|(at, _)| RawTrigger::WallClock { at }),
    }
}

/// The recurrence an utterance names, if any: "every day"/"daily"/"every
/// morning|night|evening"/"nightly" -> every day; "weekday(s)" -> Mon..Fri;
/// "weekend(s)" -> Sat+Sun; "every monday" / "on mondays and fridays" -> those
/// days. `None` means one-shot. A day NAME alone ("at 7 on monday") is not a
/// recurrence - it needs "every" or the plural.
fn recurrence(tv: &[&str]) -> Option<DaySet> {
    let w: Vec<&str> = tv
        .iter()
        .map(|t| t.trim_matches(|c: char| !c.is_alphanumeric()))
        .collect();
    let has = |x: &str| w.contains(&x);
    if has("weekday") || has("weekdays") {
        return Some(DaySet::WEEKDAYS);
    }
    if has("weekend") || has("weekends") {
        return Some(DaySet::WEEKENDS);
    }
    const DAYS: [&str; 7] = ["monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday"];
    let every = has("every") || has("each");
    let mut bits = 0u8;
    for t in &w {
        for (i, d) in DAYS.iter().enumerate() {
            let plural = t.strip_suffix('s') == Some(*d);
            if plural || (every && *t == *d) {
                bits |= 1 << i;
            }
        }
    }
    if bits != 0 {
        return Some(DaySet(bits));
    }
    if has("daily") || has("everyday") || has("nightly") {
        return Some(DaySet::EVERY);
    }
    if every
        && w.windows(2).any(|p| {
            matches!(p[0], "every" | "each")
                && matches!(p[1], "day" | "morning" | "night" | "evening" | "afternoon")
        })
    {
        return Some(DaySet::EVERY);
    }
    None
}

fn parse_hm(raw: &str) -> Option<(u32, u32)> {
    match raw.split_once(':') {
        Some((h, m)) => Some((h.parse().ok()?, m.parse().ok()?)),
        None => Some((raw.parse().ok()?, 0)),
    }
}

/// Map a 12-hour clock hour + meridian to a 24-hour hour. `h` must be 1..=12 for a
/// meridian form, but a bare 0..=23 (24h input) is passed through when no meridian
/// was supplied and the hour is already > 12.
fn apply_meridian(h: u32, pm: bool) -> Option<u32> {
    if h > 23 {
        return None;
    }
    if h == 12 {
        return Some(if pm { 12 } else { 0 });
    }
    if h > 12 {
        // Already 24h (e.g. "at 19"); meridian is irrelevant.
        return Some(h);
    }
    Some(if pm { h + 12 } else { h })
}

/// The next local `h:m` (today if still ahead, else tomorrow) as an absolute UTC
/// instant, via the fixed-offset zone. Deterministic under a fixed `ctx.now_civil`.
fn resolve_next_local(ctx: &NlContext, h: u32, m: u32) -> Option<chrono::DateTime<Utc>> {
    let tz = ctx.tz;
    let local_now = ctx.now_civil.with_timezone(&tz);
    let today = local_now.date_naive();
    let naive_today = today.and_hms_opt(h, m, 0)?;
    let dt = match tz.from_local_datetime(&naive_today).single() {
        Some(d) if d > local_now => d,
        _ => {
            let tomorrow = today.succ_opt()?;
            tz.from_local_datetime(&tomorrow.and_hms_opt(h, m, 0)?).single()?
        }
    };
    Some(dt.with_timezone(&Utc))
}

/// Every quantity `utterance` SAYS, for the model-output grounding check
/// ([`crate::llm::grounded`]): `(values, spans)`. `values` holds each bare
/// number, written ("70", "2nd", "1.5") or spoken ("ten", "a", "half", "second"
/// as an ordinal); `spans` holds each duration in seconds: a spoken one only WITH
/// its unit ("five minutes", "an hour and a half", "a quarter of an hour" - never
/// the "a" of "in a bit"), and a written one only WITH its unit too ("20 minutes",
/// "30min") - a bare "3" in "play 3 songs" or "70" in "set volume to 70" is a
/// count or a level, never a time the model may invent. Over-collecting is harmless (a model number that matches a stray
/// "a" is still a number the human could have meant); under-collecting refuses a
/// good plan, which only costs a rules-style NotUnderstood.
pub(crate) fn spoken_quantities(utterance: &str) -> (Vec<f64>, Vec<f64>) {
    let ws = words(utterance);
    let toks: Vec<&str> = ws.iter().map(String::as_str).collect();
    let (mut values, mut spans) = (Vec::new(), Vec::new());
    for (i, t) in toks.iter().enumerate() {
        let bare = t.trim_end_matches('%');
        if let Ok(v) = bare.parse::<f64>() {
            values.push(v);
            // "20 minutes" is 1200 s only; a bare "20" is no duration at all.
            if let Some(u) = toks.get(i + 1).and_then(|u| unit_secs(u)) {
                spans.push(v * u);
            }
        } else if let Some(split) = bare.find(|c: char| !(c.is_ascii_digit() || c == '.')) {
            // A unit glued to its number: "30min", "45m", "2h".
            if let (Ok(v), Some(u)) = (bare[..split].parse::<f64>(), unit_secs(&bare[split..])) {
                values.push(v);
                spans.push(v * u);
            }
        }
        if let Some(n) = parse_ordinal(t) {
            values.push(n as f64);
        }
        if *t == "quarter" && toks[i + 1..].iter().take(3).any(|w| unit_secs(w) == Some(3600.0)) {
            spans.push(900.0);
        }
        if let Some((v, _)) = word_qty(&toks, i) {
            values.push(v);
        }
        if let Some((secs, _)) = word_dur(&toks, i) {
            spans.push(secs);
        }
    }
    (values, spans)
}

#[cfg(test)]
mod quantity_tests {
    use super::spoken_quantities;

    /// Regression: a bare count or level used to ground ANY duration ("play 3
    /// songs of jazz" grounded "stop in 3 min"), so the model could invent a timer.
    #[test]
    fn a_duration_grounds_only_against_a_number_with_its_unit() {
        for (u, secs) in [("play 3 songs of jazz", [3.0, 180.0, 10800.0]), ("set volume to 70", [70.0, 4200.0, 252000.0])] {
            let (values, spans) = spoken_quantities(u);
            assert!(values.contains(&secs[0]), "{u}: the count/level is still a value");
            assert!(spans.is_empty(), "{u}: no span may come from a bare number, got {spans:?}");
        }
        for (u, want) in [
            ("stop in 20 minutes", 1200.0),
            ("stop in 2.5 mins", 150.0),
            ("stop in 30min", 1800.0),
            ("stop in 45m", 2700.0),
            ("stop in 90 seconds", 90.0),
            ("stop in half an hour", 1800.0),
        ] {
            assert!(spoken_quantities(u).1.contains(&want), "{u}: {:?}", spoken_quantities(u));
        }
        assert!(spoken_quantities("stop in 2 days").1.is_empty());
    }
}
