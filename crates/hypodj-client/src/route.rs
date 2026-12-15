//! Pure verb-vs-NL routing. A control-verb shortcut fires ONLY when the input is
//! EXACTLY the bare verb (a single token) or the verb plus its one expected
//! scalar. Everything else - a multi-word phrase, an unknown first word, a verb
//! with trailing words ("play something calmer", "next 3 songs") - goes to NL.
//! This is the silent-wrong-action trap: bare `play <n>` would start the queue
//! and drop intent, so "play something calmer" MUST route to NL.

use crate::model::Mode;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Render the now-playing card (status + currentsong). Also the no-args case.
    NowPlaying,
    /// Render the queue list (playlistinfo).
    Queue,
    /// A single MPD command line to run, then auto-print the card.
    Command(String),
    /// `clear`: ANNOUNCED (`plan announce ... clear all`), so it acts after its
    /// countdown unless someone says no; journaled and undoable.
    Clear,
    /// `remove`: the PLAYING song's file into the library trash, ANNOUNCED through
    /// the daemon's library sentence, which names the song and the file and acts
    /// on exactly that song at the deadline (15 s) unless someone says no.
    RemoveFromLibrary,
    /// Print help (reuses the NotUnderstood supported-shapes hint).
    Help,
    /// Favorite (star) the CURRENTLY playing track. Not a static command line -
    /// the CLI must resolve the current song's uri at runtime and issue
    /// `playlistadd Starred <uri>`, so it carries no argument here.
    FavoriteCurrent,
    /// Unfavorite (unstar) the current track, or with `previous` the queue entry
    /// just before it. Resolved by the client like [`Action::FavoriteCurrent`], then
    /// sent as `playlistdelete Starred song/<id>` (see [`unfavorite_line`]).
    Unfavorite { previous: bool },
    /// Flip one playback mode. A bare `random` carries no target value, so the client
    /// resolves it against the mode's CURRENT state (`PlaybackModes::toggle_command`).
    /// `random on|off` is explicit and routes straight to a `Command` instead.
    ToggleMode(Mode),
    /// Send the whole phrase to the NL handshake.
    Nl(String),
}

/// Is `w` one of the favorite/star bare verbs.
fn is_favorite_verb(w: &str) -> bool {
    matches!(w, "fav" | "favorite" | "favourite" | "star")
}

/// Is `w` one of the unfavorite/unstar bare verbs.
fn is_unfavorite_verb(w: &str) -> bool {
    matches!(w, "unfav" | "unfavorite" | "unfavourite" | "unstar")
}

/// A bare unfavorite: an unfavorite verb followed only by filler words ("unstar
/// this", "unfavorite the current song") or naming the previous entry ("unfav
/// previous", "unstar the last track"). Any other word is a real target and the
/// phrase is not ours.
fn bare_unfavorite(args: &[String]) -> Option<Action> {
    let (verb, rest) = args.split_first()?;
    if !is_unfavorite_verb(verb) {
        return None;
    }
    let mut previous = false;
    for w in rest {
        if matches!(w.as_str(), "previous" | "prev" | "last") {
            previous = true;
        } else if !is_filler_word(w) {
            return None;
        }
    }
    Some(Action::Unfavorite { previous })
}

/// The one daemon line that unstars `uri`, or `None` when it is not a library song
/// (a stream has no star of its own to take back).
pub fn unfavorite_line(uri: &str) -> Option<String> {
    uri.starts_with("song/").then(|| format!("playlistdelete Starred {}", crate::nl::quote_arg(uri)))
}

/// Filler words allowed in the tail of a bare-favorite phrase ("favorite THIS
/// SONG", "star THE CURRENT track", "fav CURRENT MUSIC", "star THIS TUNE PLEASE").
/// A superset of `is_filler_noun` plus the articles/determiners and the soft
/// nouns/adverbs a human sprinkles after a favorite verb. ANY token outside this
/// set in the tail means a real target ("favorite jazz", "favorite miles davis",
/// "star rating 5") and disqualifies the shortcut - a genre/artist/number is a
/// real argument, never filler.
fn is_filler_word(w: &str) -> bool {
    is_filler_noun(w)
        || matches!(
            w,
            "the" | "a"
                | "that"
                | "my"
                | "music"
                | "tune"
                | "playing"
                | "now"
                | "please"
        )
}

/// A bare-favorite is a favorite verb followed only by filler words, at any
/// length: "favorite this song", "star the current track", "fav this one". This
/// runs BEFORE the length match so the natural phrasing (used by the ":" NL path
/// and the DJ/Claude path alike) never reaches a translator that cannot express
/// favorite and would degrade it to enqueue.
fn is_bare_favorite(args: &[String]) -> bool {
    match args.split_first() {
        Some((verb, rest)) => {
            is_favorite_verb(verb) && rest.iter().all(|w| is_filler_word(w))
        }
        None => false,
    }
}

/// Is `w` one of the resume/unpause bare verbs.
fn is_resume_verb(w: &str) -> bool {
    matches!(w, "resume" | "unpause" | "continue")
}

/// Filler words allowed in the tail of a bare-resume phrase ("resume PLAYBACK",
/// "continue PLAYING", "resume THE TRACK", "unpause IT", "resume THIS"). A
/// superset of `is_filler_word` plus the resume-specific soft nouns/adverbs
/// ("playback", "again"). ANY token outside this set means a real target
/// ("resume jazz", "continue at 30") and disqualifies the shortcut.
fn is_resume_filler(w: &str) -> bool {
    is_filler_word(w) || matches!(w, "playback" | "again")
}

/// A bare-resume is a resume verb followed only by filler words, at any length:
/// "continue playing", "resume playback", "resume the track", "unpause it". This
/// runs BEFORE the length match so the natural multi-word phrasings resolve to the
/// DETERMINISTIC `pause 0` (startle-safe resume-from-position) instead of falling
/// to the AI, which plans a jump-to-current Play that restarts the track at 0.
fn is_bare_resume(args: &[String]) -> bool {
    match args.split_first() {
        Some((verb, rest)) => {
            is_resume_verb(verb) && rest.iter().all(|w| is_resume_filler(w))
        }
        None => false,
    }
}

/// The natural phrasings a human uses to ask "what is this track?": the bare verb
/// `identify` and the common questions ("what is this", "what's playing", "what
/// song is this"). Mapped deterministically to the raw `identify` command at the
/// CLIENT router - the NL Plan-IR path has no identify action, so keeping it out of
/// the model surface (task f7vnd3i) is both correct and cheap. Punctuation-tolerant:
/// a trailing `?` is stripped before matching.
fn is_identify_phrase(args: &[String]) -> bool {
    let norm: Vec<String> = args
        .iter()
        .map(|w| w.trim_end_matches('?').to_lowercase())
        .filter(|w| !w.is_empty())
        .collect();
    let joined = norm.join(" ");
    matches!(
        joined.as_str(),
        "identify"
            | "what is this"
            | "whats this"
            | "what's this"
            | "what is playing"
            | "whats playing"
            | "what's playing"
            | "what is this song"
            | "what song is this"
            | "what is this track"
            | "what track is this"
            | "what is this playing"
            | "identify this"
            | "identify this song"
            | "identify this track"
    )
}

/// One routed first word, for the shell completions. `args` are the literal second
/// tokens the router recognizes after it (empty when it takes none or a free scalar).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerbSpec {
    pub word: &'static str,
    pub args: &'static [&'static str],
    pub help: &'static str,
}

/// The routed verb set: every first word `route_one` / `route_two` / `route_three`
/// match on. The single source the `dj` fish completions are generated from, pinned
/// both ways by tests (each entry routes to a non-NL action, and every literal verb
/// in the router bodies is listed here), so a new verb cannot ship uncompleted.
pub const ROUTED_VERBS: &[VerbSpec] = &[
    VerbSpec { word: "now", args: &[], help: "now-playing card" },
    VerbSpec { word: "status", args: &[], help: "now-playing card" },
    VerbSpec { word: "queue", args: &[], help: "list the queue" },
    VerbSpec { word: "play", args: &[], help: "start playback" },
    VerbSpec { word: "pause", args: &[], help: "pause (startle-safe fade)" },
    VerbSpec { word: "resume", args: &[], help: "resume at the paused position" },
    VerbSpec { word: "unpause", args: &[], help: "resume at the paused position" },
    VerbSpec { word: "continue", args: &[], help: "resume at the paused position" },
    VerbSpec { word: "stop", args: &[], help: "stop playback" },
    VerbSpec { word: "next", args: &[], help: "skip to the next track" },
    VerbSpec { word: "skip", args: &[], help: "skip to the next track" },
    VerbSpec { word: "prev", args: &[], help: "previous track" },
    VerbSpec { word: "previous", args: &[], help: "previous track" },
    VerbSpec { word: "back", args: &[], help: "previous track" },
    VerbSpec { word: "fav", args: &[], help: "favorite the current track" },
    VerbSpec { word: "favorite", args: &[], help: "favorite the current track" },
    VerbSpec { word: "favourite", args: &[], help: "favorite the current track" },
    VerbSpec { word: "star", args: &[], help: "favorite the current track" },
    VerbSpec { word: "unfav", args: &["previous"], help: "unfavorite the current (or previous) track" },
    VerbSpec { word: "unfavorite", args: &["previous"], help: "unfavorite the current (or previous) track" },
    VerbSpec { word: "unstar", args: &["previous"], help: "unfavorite the current (or previous) track" },
    VerbSpec { word: "radio", args: &["on", "off", "random", "status", "this", "beyond"], help: "endless radio from what is playing" },
    VerbSpec { word: "mark", args: &["this", "current", "previous", "prev", "last"], help: "mark what is playing" },
    VerbSpec { word: "heard", args: &["all", "marks", "report", "keep", "drop"], help: "what played tonight" },
    // `save <n> <name>` routes too, but is not listed: a completion of `arc save` alone
    // is not yet a command, and this table promises every listed word routes.
    VerbSpec { word: "arc", args: &["all", "limit", "saved", "play", "forget"], help: "listening sessions as arcs: name, save, replay" },
    VerbSpec { word: "clear", args: &[], help: "clear the queue (asks first)" },
    VerbSpec { word: "remove", args: &[], help: "remove the playing song from the library (asks first; to the trash)" },
    VerbSpec { word: "restore", args: &["list"], help: "put the last removed song back (restore list: the trash)" },
    VerbSpec { word: "help", args: &[], help: "show help" },
    VerbSpec { word: "sleep", args: &["off", "cancel", "status", "list"], help: "sleep timer status" },
    VerbSpec { word: "wake", args: &["off", "cancel", "status", "list"], help: "wake alarm status" },
    VerbSpec { word: "alarm", args: &["off", "cancel", "status", "list"], help: "wake alarm status" },
    VerbSpec { word: "vol", args: &[], help: "set volume 0-100" },
    VerbSpec { word: "volume", args: &[], help: "set volume 0-100" },
    VerbSpec { word: "random", args: &["on", "off"], help: "toggle random" },
    VerbSpec { word: "repeat", args: &["on", "off"], help: "toggle repeat" },
    VerbSpec { word: "single", args: &["on", "off"], help: "toggle single" },
    VerbSpec { word: "consume", args: &["on", "off"], help: "toggle consume" },
    VerbSpec { word: "store", args: &["limit"], help: "offline store" },
    VerbSpec { word: "identify", args: &[], help: "identify what is playing" },
];

/// Route the argument vector (already split into tokens) to an Action.
pub fn route(args: &[String]) -> Action {
    if is_identify_phrase(args) {
        return Action::Command("identify".into());
    }
    if is_bare_favorite(args) {
        return Action::FavoriteCurrent;
    }
    if let Some(a) = bare_unfavorite(args) {
        return a;
    }
    if is_bare_resume(args) {
        return Action::Command("pause 0".into());
    }
    // The arc verbs take a free multi-word NAME, so they are routed by prefix rather
    // than by arity. A tail that is not an arc form stays NL.
    if args.first().is_some_and(|w| w == "arc") {
        if let Some(line) = arc_line(&args[1..]) {
            return Action::Command(line);
        }
    }
    match args.len() {
        0 => Action::NowPlaying,
        1 => route_one(&args[0], args),
        2 => route_two(&args[0], &args[1], args),
        3 => route_three(&args[0], &args[1], &args[2], args),
        _ => Action::Nl(args.join(" ")),
    }
}

/// Map the words AFTER a leading `arc` to the one daemon verb line, quoting a name,
/// or `None` when they are not an arc form. Pure; shared by `djc arc` and every
/// command bar that goes through [`route`].
pub fn arc_line(words: &[String]) -> Option<String> {
    use crate::nl::quote_arg;
    let (first, rest) = match words.split_first() {
        None => return Some("arc".to_string()),
        Some((f, r)) => (f.as_str(), r),
    };
    let name = rest.join(" ");
    let name = name.trim();
    match first {
        "limit" | "-n" if rest.len() == 1 => {
            rest[0].parse::<usize>().ok().filter(|n| *n > 0).map(|n| format!("arc limit {n}"))
        }
        "saved" if rest.is_empty() => Some("arc saved".to_string()),
        "all" if rest.is_empty() => Some("arc all".to_string()),
        "play" if !name.is_empty() => Some(format!("arc play {}", quote_arg(name))),
        "forget" if !name.is_empty() => Some(format!("arc forget {}", quote_arg(name))),
        "save" if rest.len() >= 2 => {
            let n = rest[0].parse::<usize>().ok().filter(|n| *n > 0)?;
            Some(format!("arc save {n} {}", quote_arg(rest[1..].join(" ").trim())))
        }
        _ => None,
    }
}

fn route_one(verb: &str, args: &[String]) -> Action {
    match verb {
        "now" | "status" => Action::NowPlaying,
        "queue" => Action::Queue,
        "play" => Action::Command("play".into()),
        "pause" => Action::Command("pause".into()),
        // `resume` is NOT `play`. `play` reloads the current track and restarts it
        // at 0; the startle-safe resume-from-position is `pause 0`
        // (Pause(Some(false)) -> the resume_with_fade arm). Route it through the
        // DETERMINISTIC verb layer here so resume never falls to the AI (which
        // planned a jump-to-current Play that restarted at 0).
        "resume" | "unpause" | "continue" => Action::Command("pause 0".into()),
        "stop" => Action::Command("stop".into()),
        "next" | "skip" => Action::Command("next".into()),
        "prev" | "previous" | "back" => Action::Command("previous".into()),
        // Favoriting is a first-class server feature (Subsonic Starred); expose the
        // natural bare verbs. Resolved against the current track by the CLI.
        "fav" | "favorite" | "favourite" | "star" => Action::FavoriteCurrent,
        // Endless radio from what is playing. A TRANSPORT verb whose bare form ACTS
        // (like `identify`, unlike the state verbs), and the DAEMON resolves the seed
        // from what is playing / just finished - so the client needs no `currentsong`
        // round trip and `radio` means the same thing here, on the TUI `:` line, and
        // in raw ncmpcpp.
        "radio" => Action::Command("radio".into()),
        // The MARK gesture, same shape as `radio`: the bare form ACTS and the DAEMON
        // resolves the subject, because only it holds the previous ICY title, the
        // subject ages and the provenance-stamped library match. Routed here so `:mark`
        // on the TUI command line means exactly what Ctrl-s means, instead of being
        // handed to a translator that has no mark action at all.
        "mark" => Action::Command("mark".into()),
        // Reading the heard ledger back. Rendered DAEMON-side because only the daemon
        // knows the state dir AND can join a ledger row to the tape segment still on
        // disk beside it, so the client only forwards the verb. `dj heard` is
        // intercepted BEFORE route() for its flag forms; this arm is what makes
        // `:heard` work on the TUI command line.
        "heard" => Action::Command("heard".into()),
        "clear" => Action::Clear,
        // The library remove. Bare only: "remove the 2nd track" stays an NL queue
        // edit, and "remove this from the library" reaches the daemon's held verb.
        "remove" => Action::RemoveFromLibrary,
        "restore" => Action::Command("restore".into()),
        "help" => Action::Help,
        // The bare scheduling verbs REPORT: the daemon answers `sleep`/`wake` with
        // what is armed. Arming stays NL ("sleep in 30 minutes", "wake me at 7").
        "sleep" => Action::Command("sleep".into()),
        "wake" | "alarm" => Action::Command("wake".into()),
        // vol/volume alone (no scalar) is under-specified -> NL. A bare playback-mode
        // word toggles it. `shuffle` is deliberately NOT a mode: in MPD it reorders
        // the queue once, a different act from the `random` play order.
        w => match Mode::from_word(w) {
            Some(m) => Action::ToggleMode(m),
            None => Action::Nl(args.join(" ")),
        },
    }
}

/// The trailing noun in a natural transport/favorite phrase ("next SONG",
/// "favorite THIS") - a filler word that does not change the meaning. A DIFFERENT
/// trailing word (e.g. "next 3", "favorite jazz") is a real argument and belongs
/// in NL, so only these exact fillers collapse to the bare gesture.
fn is_filler_noun(w: &str) -> bool {
    matches!(w, "song" | "track" | "this" | "current" | "one" | "it")
}

fn route_two(verb: &str, arg: &str, args: &[String]) -> Action {
    match verb {
        "restore" if arg == "list" => Action::Command("restore list".into()),
        "vol" | "volume" => match arg.parse::<u32>() {
            Ok(n) if n <= 100 => Action::Command(format!("setvol {n}")),
            // Out-of-range / non-numeric -> the whole phrase is natural language.
            _ => Action::Nl(args.join(" ")),
        },
        // Natural transport phrasing: "next song", "skip this", "previous track".
        // The tool bills itself NL-first, so the phrasing a human actually uses must
        // work - the bare token `next` is not what anyone says. A non-filler second
        // word ("next 3 songs") still falls through to NL.
        "next" | "skip" if is_filler_noun(arg) => Action::Command("next".into()),
        "prev" | "previous" | "back" if is_filler_noun(arg) => {
            Action::Command("previous".into())
        }
        // "favorite current", "fav this", "star song".
        "fav" | "favorite" | "favourite" | "star" if is_filler_noun(arg) => {
            Action::FavoriteCurrent
        }
        // The radio keywords the daemon's parser accepts, passed through verbatim.
        // A seed URI is deliberately NOT routed here: `radio song/<id>` is a machine
        // gesture the TUI emits as a raw command line, not something typed at the CLI.
        "radio" if matches!(arg, "on" | "off" | "random" | "status" | "beyond") => {
            Action::Command(format!("radio {arg}"))
        }
        // "radio this", "radio it", "radio current" - the natural phrasings of the
        // bare gesture, which the daemon spells `radio this`.
        "radio" if is_filler_noun(arg) => Action::Command("radio this".into()),
        // The two EXPLICIT words that resolve a mark the daemon refused to guess at,
        // passed through verbatim. Anything else after `mark` is NOT forwarded: on this
        // verb a wrong subject means a wrong row and possibly a wrong star, so an
        // unrecognized tail stays NL rather than silently becoming the bare gesture.
        "mark" if matches!(arg, "this" | "current" | "previous" | "prev" | "last") => {
            Action::Command(format!("mark {arg}"))
        }
        // "mark it", "mark song", "mark track" - the natural phrasings of the bare
        // gesture, which the daemon spells `mark this`.
        "mark" if is_filler_noun(arg) => Action::Command("mark this".into()),
        // The heard views the daemon's parser accepts, passed through verbatim.
        "heard" if matches!(arg, "all" | "marks" | "report") => Action::Command(format!("heard {arg}")),
        // Explicit mode values: `random on`, `repeat off`, `single 1`.
        m if Mode::from_word(m).is_some() => match arg {
            "on" | "1" => Action::Command(format!("{m} 1")),
            "off" | "0" => Action::Command(format!("{m} 0")),
            _ => Action::Nl(args.join(" ")),
        },
        "sleep" | "wake" | "alarm" => {
            let verb = if verb == "sleep" { "sleep" } else { "wake" };
            match arg {
                "off" | "cancel" => Action::Command(format!("{verb} off")),
                "status" | "list" => Action::Command(verb.into()),
                _ => Action::Nl(args.join(" ")),
            }
        }
        // Any other two-token phrase (including "play something") is NL.
        _ => Action::Nl(args.join(" ")),
    }
}

/// The ONLY three-token verb shape: the tape's two pins, `heard keep <n>` and
/// `heard drop <n>`.
///
/// They ride the `heard` verb rather than a new one (the daemon's parser grew two arms
/// and `MpdCommand` gained no variant), so the client grows one arm here rather than a
/// new Action. `<n>` is the number the daemon's own render prints beside a taped row.
///
/// A bad index stays NL rather than being forwarded blind: a zero would ACK, and
/// forwarding `heard keep x` would spend a round trip to be told what this can see for
/// free. Everything else three tokens long is unchanged - still NL.
fn route_three(verb: &str, word: &str, arg: &str, args: &[String]) -> Action {
    match (verb, word) {
        ("heard", "keep" | "drop") => match arg.parse::<usize>() {
            Ok(n) if n > 0 => Action::Command(format!("heard {word} {n}")),
            _ => Action::Nl(args.join(" ")),
        },
        // `store limit <size>` is the ONE store gesture the shared router knows, and
        // it is here so dj-gui's command bar can reach it: every other `store` word is
        // intercepted by the `dj` CLI before `route()` and is therefore CLI-only, which
        // is fine for read-only views but not for the single setting a user is told to
        // change. Without this the TUI hands "store limit 24G" to the NL translator,
        // which has no store action and would answer with a shrug.
        ("store", "limit") => match arg.to_ascii_lowercase().as_str() {
            "default" => Action::Command("store limit default".into()),
            s => match parse_size(s) {
                Some(n) => Action::Command(format!("store limit {n}")),
                // Unparseable goes to NL rather than ACKing, matching `heard` above:
                // in a command bar a typo should get a sentence back, not an error code.
                None => Action::Nl(args.join(" ")),
            },
        },
        _ => Action::Nl(args.join(" ")),
    }
}

/// Parse a human size into bytes: `24G`, `1.5g`, `500M`, `64MiB`, or plain bytes.
///
/// BINARY units, because every other size hypodj prints is GiB and a `24G` that set
/// 24_000_000_000 would quietly disagree with the `22.4 GiB` the badge then showed.
/// Returns `None` for anything unparseable so the caller can print usage rather than
/// send a number the user did not mean.
pub fn parse_size(s: &str) -> Option<u64> {
    // CASE-FOLDED HERE, not by the callers. Both of them happened to lowercase first,
    // which hid that this function matched lowercase suffixes against a raw string:
    // `parse_size("24G")` returned None while `dj store limit 24G` worked, so the bug
    // was invisible until something called it directly. A parser owns its own grammar.
    let s = s.trim().to_ascii_lowercase();
    let s = s.as_str();
    // Longest suffix first: `mib` must win over `m`, or `64mib` parses as `64mi` bytes.
    const UNITS: [(&str, u64); 9] = [
        ("tib", 1 << 40),
        ("gib", 1 << 30),
        ("mib", 1 << 20),
        ("kib", 1 << 10),
        ("t", 1 << 40),
        ("g", 1 << 30),
        ("m", 1 << 20),
        ("k", 1 << 10),
        ("b", 1),
    ];
    for (suffix, mult) in UNITS {
        if let Some(head) = s.strip_suffix(suffix) {
            let head = head.trim();
            let n: f64 = head.parse().ok()?;
            if !n.is_finite() || n <= 0.0 {
                return None;
            }
            // Via f64 so `1.5G` works, then back to an integer: the daemon's contract
            // is bytes and a fractional byte is not a thing.
            let bytes = n * mult as f64;
            if bytes >= u64::MAX as f64 {
                return None;
            }
            return Some(bytes as u64);
        }
    }
    // No suffix at all: plain bytes, integers only. `24` meaning 24 bytes is useless
    // but honest, and the daemon clamps it up to the 64 MiB floor rather than
    // refusing - so a user who meant 24G and typed 24 gets the floor and can see it
    // in the very next line of output.
    s.parse::<u64>().ok().filter(|n| *n > 0)
}
#[cfg(test)]
mod tests {
    use super::*;

    fn r(s: &str) -> Action {
        let args: Vec<String> = s.split_whitespace().map(str::to_string).collect();
        route(&args)
    }

    /// The TUI's only path to the one store setting a user is told to change.
    #[test]
    fn store_limit_routes_to_a_command_so_the_tui_can_set_the_cache_size() {
        assert_eq!(r("store limit 24G"), Action::Command(format!("store limit {}", 24u64 << 30)));
        assert_eq!(r("store limit default"), Action::Command("store limit default".into()));
        // Bytes on the wire, always: the client owns the spelling so two clients
        // cannot set two different caches from the same words.
        assert_eq!(r("store limit 500M"), Action::Command(format!("store limit {}", 500u64 << 20)));
        // A typo in a command bar deserves a sentence back, not an ACK.
        assert!(matches!(r("store limit plenty"), Action::Nl(_)));
    }

    #[test]
    fn route_bare_verb_alone() {
        assert_eq!(r(""), Action::NowPlaying);
        assert_eq!(r("now"), Action::NowPlaying);
        assert_eq!(r("status"), Action::NowPlaying);
        assert_eq!(r("queue"), Action::Queue);
        assert_eq!(r("play"), Action::Command("play".into()));
        assert_eq!(r("pause"), Action::Command("pause".into()));
        assert_eq!(r("stop"), Action::Command("stop".into()));
        assert_eq!(r("next"), Action::Command("next".into()));
        assert_eq!(r("prev"), Action::Command("previous".into()));
        assert_eq!(r("previous"), Action::Command("previous".into()));
        assert_eq!(r("clear"), Action::Clear);
        assert_eq!(r("remove"), Action::RemoveFromLibrary);
        assert_eq!(r("restore"), Action::Command("restore".into()));
        assert_eq!(r("restore list"), Action::Command("restore list".into()));
        assert!(matches!(r("remove the 2nd track"), Action::Nl(_)));
        assert_eq!(r("help"), Action::Help);
    }

    #[test]
    fn route_resume_is_deterministic_pause_zero() {
        // `resume` must go through the VERB layer (never the AI) and map to
        // `pause 0` - the startle-safe resume AT the paused position, NOT `play`
        // (which reloads the current track and restarts it at 0).
        assert_eq!(r("resume"), Action::Command("pause 0".into()));
        assert_eq!(r("unpause"), Action::Command("pause 0".into()));
        assert_eq!(r("continue"), Action::Command("pause 0".into()));
        // No regression: play/pause stay their own deterministic verbs.
        assert_eq!(r("play"), Action::Command("play".into()));
        assert_eq!(r("pause"), Action::Command("pause".into()));
    }

    #[test]
    fn route_resume_natural_multiword_phrases() {
        // Natural multi-word resume phrasings must resolve to the DETERMINISTIC
        // `pause 0` (resume-from-position), never fall to the AI (which restarts
        // the track at 0 via a jump-to-current Play).
        assert_eq!(r("continue playing"), Action::Command("pause 0".into()));
        assert_eq!(r("resume playback"), Action::Command("pause 0".into()));
        assert_eq!(r("resume the track"), Action::Command("pause 0".into()));
        assert_eq!(r("resume this"), Action::Command("pause 0".into()));
        assert_eq!(r("unpause it"), Action::Command("pause 0".into()));
        assert_eq!(r("resume the current song"), Action::Command("pause 0".into()));
        assert_eq!(r("continue playing now"), Action::Command("pause 0".into()));
        assert_eq!(r("resume playback please"), Action::Command("pause 0".into()));
        // Regression guards: a real target is NOT a bare resume -> NL.
        assert_eq!(r("resume jazz"), Action::Nl("resume jazz".into()));
        assert_eq!(r("continue at 30"), Action::Nl("continue at 30".into()));
    }

    #[test]
    fn route_vol() {
        assert_eq!(r("vol 40"), Action::Command("setvol 40".into()));
        assert_eq!(r("volume 40"), Action::Command("setvol 40".into()));
        assert_eq!(r("vol 0"), Action::Command("setvol 0".into()));
        assert_eq!(r("vol 100"), Action::Command("setvol 100".into()));
        // Under-specified / out-of-range / non-numeric -> NL.
        assert_eq!(r("vol"), Action::Nl("vol".into()));
        assert_eq!(r("vol loud"), Action::Nl("vol loud".into()));
        assert_eq!(r("vol 200"), Action::Nl("vol 200".into()));
    }

    #[test]
    fn route_play_something_calmer_goes_to_nl() {
        // THE trap: must NOT become bare `play`.
        assert_eq!(r("play something calmer"), Action::Nl("play something calmer".into()));
        assert_eq!(r("play jazz"), Action::Nl("play jazz".into()));
    }

    #[test]
    fn route_natural_transport_phrasing() {
        // The human-native phrasings must resolve to the bare gesture, not NL.
        assert_eq!(r("skip"), Action::Command("next".into()));
        assert_eq!(r("back"), Action::Command("previous".into()));
        assert_eq!(r("next song"), Action::Command("next".into()));
        assert_eq!(r("next track"), Action::Command("next".into()));
        assert_eq!(r("skip this"), Action::Command("next".into()));
        assert_eq!(r("previous song"), Action::Command("previous".into()));
        assert_eq!(r("prev track"), Action::Command("previous".into()));
        // A real argument (a count) is NOT a filler noun -> stays NL.
        assert_eq!(r("next 3 songs"), Action::Nl("next 3 songs".into()));
        assert_eq!(r("skip 2"), Action::Nl("skip 2".into()));
    }

    #[test]
    fn route_favorite() {
        assert_eq!(r("fav"), Action::FavoriteCurrent);
        assert_eq!(r("unfav"), Action::Unfavorite { previous: false });
        assert_eq!(r("unfavorite this"), Action::Unfavorite { previous: false });
        assert_eq!(r("unstar this song"), Action::Unfavorite { previous: false });
        assert_eq!(r("unfav previous"), Action::Unfavorite { previous: true });
        assert_eq!(r("unstar the last track"), Action::Unfavorite { previous: true });
        assert!(matches!(r("unstar miles davis"), Action::Nl(_)));
        assert_eq!(unfavorite_line("song/a b").as_deref(), Some("playlistdelete Starred \"song/a b\""));
        assert_eq!(unfavorite_line("https://x/live"), None);
        assert_eq!(r("favorite"), Action::FavoriteCurrent);
        assert_eq!(r("favourite"), Action::FavoriteCurrent);
        assert_eq!(r("star"), Action::FavoriteCurrent);
        assert_eq!(r("fav current"), Action::FavoriteCurrent);
        assert_eq!(r("favorite current"), Action::FavoriteCurrent);
        assert_eq!(r("favorite this"), Action::FavoriteCurrent);
        assert_eq!(r("star song"), Action::FavoriteCurrent);
        // A named target is not "the current track" -> NL (may resolve later).
        assert_eq!(r("favorite miles davis"), Action::Nl("favorite miles davis".into()));
    }

    #[test]
    fn route_bare_favorite_natural_phrases() {
        // Multi-word bare-favorite phrasing (the ":"/DJ NL trap) must resolve to
        // the verb, never degrade to enqueue.
        assert_eq!(r("favorite this song"), Action::FavoriteCurrent);
        assert_eq!(r("star the current track"), Action::FavoriteCurrent);
        assert_eq!(r("fav this one"), Action::FavoriteCurrent);
        assert_eq!(r("favourite this"), Action::FavoriteCurrent);
        assert_eq!(r("star this song"), Action::FavoriteCurrent);
        // Regression guards: a real target in the tail is NOT a bare favorite.
        assert_eq!(r("favorite jazz"), Action::Nl("favorite jazz".into()));
        assert_eq!(r("star rating 5"), Action::Nl("star rating 5".into()));
        // Unrelated intent untouched.
        assert_eq!(r("queue jazz"), Action::Nl("queue jazz".into()));
    }

    #[test]
    fn route_bare_favorite_widened_filler_vocab() {
        // The natural words a human sprinkles after a favorite verb must all still
        // resolve to the bare gesture ("fav current music" was the live miss).
        assert_eq!(r("fav current music"), Action::FavoriteCurrent);
        assert_eq!(r("favorite this tune"), Action::FavoriteCurrent);
        assert_eq!(r("favorite the tune playing now"), Action::FavoriteCurrent);
        assert_eq!(r("star this one please"), Action::FavoriteCurrent);
        assert_eq!(r("favorite the music playing"), Action::FavoriteCurrent);
        assert_eq!(r("fav this now"), Action::FavoriteCurrent);
        // Regression guards MUST hold: a genre/artist/number is a real argument.
        assert_eq!(r("favorite jazz"), Action::Nl("favorite jazz".into()));
        assert_eq!(
            r("favorite miles davis"),
            Action::Nl("favorite miles davis".into())
        );
        assert_eq!(r("star rating 5"), Action::Nl("star rating 5".into()));
        assert_eq!(r("queue jazz"), Action::Nl("queue jazz".into()));
    }

    #[test]
    fn route_identify_phrases_map_to_identify_command() {
        // The bare verb and the natural "what is this" family map deterministically
        // to the raw `identify` command (task f7vnd3i), never to the AI (the NL
        // Plan-IR path has no identify action).
        assert_eq!(r("identify"), Action::Command("identify".into()));
        assert_eq!(r("what is this"), Action::Command("identify".into()));
        assert_eq!(r("what's this"), Action::Command("identify".into()));
        assert_eq!(r("whats playing"), Action::Command("identify".into()));
        assert_eq!(r("what is playing"), Action::Command("identify".into()));
        assert_eq!(r("what song is this"), Action::Command("identify".into()));
        assert_eq!(r("what is this track"), Action::Command("identify".into()));
        assert_eq!(r("identify this song"), Action::Command("identify".into()));
        // Punctuation-tolerant.
        assert_eq!(r("what is this?"), Action::Command("identify".into()));
        // A real target is NOT an identify phrase -> stays NL.
        assert_eq!(r("what is this jazz"), Action::Nl("what is this jazz".into()));
        assert_eq!(r("identify miles davis"), Action::Nl("identify miles davis".into()));
    }

    #[test]
    fn route_radio_bare_acts_and_keywords_pass_through() {
        // The bare verb ACTS: the daemon resolves the seed from what is playing / just
        // finished, so the CLI needs no currentsong round trip and no new Action.
        assert_eq!(r("radio"), Action::Command("radio".into()));
        // The keywords the daemon's parser accepts.
        assert_eq!(r("radio random"), Action::Command("radio random".into()));
        assert_eq!(r("radio on"), Action::Command("radio on".into()));
        assert_eq!(r("radio off"), Action::Command("radio off".into()));
        assert_eq!(r("radio status"), Action::Command("radio status".into()));
        assert_eq!(r("radio beyond"), Action::Command("radio beyond".into()));
        // The natural phrasings of the bare gesture collapse to `radio this`.
        assert_eq!(r("radio this"), Action::Command("radio this".into()));
        assert_eq!(r("radio it"), Action::Command("radio this".into()));
        assert_eq!(r("radio current"), Action::Command("radio this".into()));
        assert_eq!(r("radio song"), Action::Command("radio this".into()));
        // A real target is NOT the bare gesture - it stays NL rather than silently
        // starting a radio from the wrong thing (the play-something-calmer trap).
        assert_eq!(r("radio jazz"), Action::Nl("radio jazz".into()));
        assert_eq!(
            r("radio something jazzy"),
            Action::Nl("radio something jazzy".into())
        );
        // Nothing else regressed into the radio arm.
        assert_eq!(r("next"), Action::Command("next".into()));
    }

    #[test]
    fn route_mark_bare_acts_and_the_two_resolutions_pass_through() {
        // The bare gesture ACTS and the DAEMON resolves the subject, exactly like
        // `radio`: the client holds none of what the decision needs.
        assert_eq!(r("mark"), Action::Command("mark".into()));
        // The two explicit words that resolve an ambiguous press.
        assert_eq!(r("mark this"), Action::Command("mark this".into()));
        assert_eq!(r("mark current"), Action::Command("mark current".into()));
        assert_eq!(r("mark previous"), Action::Command("mark previous".into()));
        assert_eq!(r("mark prev"), Action::Command("mark prev".into()));
        assert_eq!(r("mark last"), Action::Command("mark last".into()));
        // Natural phrasings of the bare gesture collapse to `mark this`.
        assert_eq!(r("mark it"), Action::Command("mark this".into()));
        assert_eq!(r("mark song"), Action::Command("mark this".into()));
        // A real target is NOT the bare gesture. On THIS verb a wrong subject means a
        // wrong row and possibly a wrong star, so it stays NL rather than marking
        // whatever happens to be on air.
        assert_eq!(r("mark miles davis"), Action::Nl("mark miles davis".into()));
        assert_eq!(r("mark the whole album"), Action::Nl("mark the whole album".into()));
    }

    #[test]
    fn route_arc_forms_keep_a_multi_word_name_whole() {
        assert_eq!(r("arc"), Action::Command("arc".into()));
        assert_eq!(r("arc all"), Action::Command("arc all".into()));
        assert_eq!(r("arc play Warm Room"), Action::Command("arc play \"Warm Room\"".into()));
        assert_eq!(r("arc forget Warm Room"), Action::Command("arc forget \"Warm Room\"".into()));
        assert_eq!(r("arc save 2 Bright Morning"), Action::Command("arc save 2 \"Bright Morning\"".into()));
        // Not an arc form: the words are his, and they go to the translator.
        assert_eq!(r("arc of the evening"), Action::Nl("arc of the evening".into()));
    }

    #[test]
    fn route_heard_and_its_views() {
        // `:heard` on the TUI command line must reach the daemon verb, never the NL
        // translator (which has no heard action and would answer with a hint).
        assert_eq!(r("heard"), Action::Command("heard".into()));
        assert_eq!(r("heard all"), Action::Command("heard all".into()));
        assert_eq!(r("heard marks"), Action::Command("heard marks".into()));
        // An unknown view is NOT forwarded blind - it stays NL.
        assert_eq!(r("heard everything"), Action::Nl("heard everything".into()));
    }

    #[test]
    fn route_heard_keep_and_drop_reach_the_tape_pins() {
        // The tape's ONLY mutation surface. Without this arm `:heard keep 3` on the TUI
        // command line is three tokens, falls to the default, and is handed to the NL
        // translator - which has no heard action at all, so a pin the daemon fully
        // supports would answer with a hint and pin nothing.
        assert_eq!(r("heard keep 3"), Action::Command("heard keep 3".into()));
        assert_eq!(r("heard drop 3"), Action::Command("heard drop 3".into()));
        assert_eq!(r("heard keep 12"), Action::Command("heard keep 12".into()));
        // A bad index is seen HERE rather than spending a round trip to be ACKed: the
        // numbering is 1-based, so a zero names nothing.
        assert_eq!(r("heard keep 0"), Action::Nl("heard keep 0".into()));
        assert_eq!(r("heard keep x"), Action::Nl("heard keep x".into()));
        assert_eq!(r("heard drop -1"), Action::Nl("heard drop -1".into()));
        // An unknown third-token verb is untouched: still NL, exactly as before.
        assert_eq!(r("heard pin 3"), Action::Nl("heard pin 3".into()));
        assert_eq!(r("play something calmer"), Action::Nl("play something calmer".into()));
        assert_eq!(r("wake me at 7"), Action::Nl("wake me at 7".into()));
    }

    #[test]
    fn route_multiword_and_unknown_first_word() {
        assert_eq!(r("stop after this album"), Action::Nl("stop after this album".into()));
        assert_eq!(r("wake me at 7 with jazz"), Action::Nl("wake me at 7 with jazz".into()));
        assert_eq!(r("fade the 3rd track"), Action::Nl("fade the 3rd track".into()));
        assert_eq!(r("next 3 songs"), Action::Nl("next 3 songs".into()));
        assert_eq!(r("queue jazz"), Action::Nl("queue jazz".into()));
        // Unknown lone first word.
        assert_eq!(r("shuffle"), Action::Nl("shuffle".into()));
    }

    #[test]
    fn route_playback_modes() {
        assert_eq!(r("random"), Action::ToggleMode(Mode::Random));
        assert_eq!(r("repeat"), Action::ToggleMode(Mode::Repeat));
        assert_eq!(r("single"), Action::ToggleMode(Mode::Single));
        assert_eq!(r("consume"), Action::ToggleMode(Mode::Consume));
        assert_eq!(r("random on"), Action::Command("random 1".into()));
        assert_eq!(r("repeat off"), Action::Command("repeat 0".into()));
        assert_eq!(r("single 1"), Action::Command("single 1".into()));
        assert_eq!(r("consume 0"), Action::Command("consume 0".into()));
        // Anything else after a mode word is a phrase, not a value.
        assert_eq!(r("repeat this album"), Action::Nl("repeat this album".into()));
        assert_eq!(r("random jazz"), Action::Nl("random jazz".into()));
        // `shuffle` is a queue reorder, not the random mode.
        assert_eq!(r("shuffle"), Action::Nl("shuffle".into()));
    }

    #[test]
    fn route_sleep_and_wake_report_and_cancel() {
        assert_eq!(r("sleep"), Action::Command("sleep".into()));
        assert_eq!(r("wake"), Action::Command("wake".into()));
        assert_eq!(r("alarm"), Action::Command("wake".into()));
        assert_eq!(r("sleep status"), Action::Command("sleep".into()));
        assert_eq!(r("wake list"), Action::Command("wake".into()));
        assert_eq!(r("sleep off"), Action::Command("sleep off".into()));
        assert_eq!(r("wake cancel"), Action::Command("wake off".into()));
        assert_eq!(r("alarm off"), Action::Command("wake off".into()));
        // Arming is a phrase and stays NL.
        assert_eq!(r("sleep 30m"), Action::Nl("sleep 30m".into()));
        assert_eq!(r("wake me at 7"), Action::Nl("wake me at 7".into()));
    }

    /// The body of `fn name(` up to its closing brace at column 0.
    fn fn_body<'a>(src: &'a str, name: &str) -> &'a str {
        let start = src.find(&format!("fn {name}(")).expect(name);
        let rest = &src[start..];
        &rest[..rest.find("\n}\n").expect("fn end")]
    }

    /// Every quoted literal on a top-level match-arm line (8-space indent) of a
    /// router body, before its guard or `=>`.
    fn arm_literals(body: &str) -> Vec<String> {
        let mut out = Vec::new();
        for line in body.lines() {
            let Some(t) = line.strip_prefix("        ") else { continue };
            if !(t.starts_with('"') || t.starts_with("(\"")) {
                continue;
            }
            let head = t.split(" if ").next().unwrap().split("=>").next().unwrap();
            // route_three arms are (verb, word) tuples: only the verb is a first word.
            let head = if t.starts_with('(') { head.split(',').next().unwrap() } else { head };
            out.extend(head.split('"').skip(1).step_by(2).map(str::to_string));
        }
        out
    }

    #[test]
    fn every_routed_verb_is_in_the_completion_table() {
        let src = include_str!("route.rs");
        let listed: Vec<&str> = ROUTED_VERBS.iter().map(|v| v.word).collect();
        let mut found = Vec::new();
        for f in ["route_one", "route_two", "route_three"] {
            found.extend(arm_literals(fn_body(src, f)));
        }
        found.extend(Mode::ALL.iter().map(|m| m.verb().to_string()));
        found.push("identify".into());
        assert!(found.len() > 20, "scanner found too little: {found:?}");
        for w in &found {
            assert!(listed.contains(&w.as_str()), "routed verb `{w}` missing from ROUTED_VERBS");
        }
    }

    #[test]
    fn every_table_verb_routes_to_a_non_nl_action() {
        for v in ROUTED_VERBS {
            let ok = std::iter::once(r(v.word))
                .chain(v.args.iter().map(|a| r(&format!("{} {a}", v.word))))
                .chain([r(&format!("{} 50", v.word)), r(&format!("{} limit 1G", v.word))])
                .any(|a| !matches!(a, Action::Nl(_)));
            assert!(ok, "`{}` never routes off NL", v.word);
            for a in v.args {
                let two = r(&format!("{} {a}", v.word));
                let three = r(&format!("{} {a} 1", v.word));
                assert!(
                    !matches!(two, Action::Nl(_)) || !matches!(three, Action::Nl(_)),
                    "`{} {a}` is listed but routes to NL",
                    v.word
                );
            }
        }
    }
}
