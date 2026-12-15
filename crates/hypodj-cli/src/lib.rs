//! djc - the hypodj jukebox CLI. Human-native + natural-language-first: say what
//! you want. A bare control verb (play/pause/stop/next/prev/vol/clear/queue/now)
//! runs directly; anything else is sent to the daemon as `nl "<phrase>"`, which
//! ANNOUNCES what it will do and when, then does it unless someone says no (see
//! [`announce`]). Nothing reads stdin. Blocking, one-shot, ONE persistent socket per
//! invocation.

mod announce;
mod arc;
mod completions;
pub mod egress;
mod heard;
mod journal;
mod pls;
mod render;
mod service;
pub mod setup;
mod stations;
mod store;
mod support;

use std::io::Write;

use hypodj_client::config::{self, Env};
use hypodj_client::mpd::{MpdConn, MpdError};
use hypodj_client::route::{self, Action};
use hypodj_client::{model, nl};

const HELP: &str = "\
djc - hypodj jukebox

USAGE:
  djc                     show the now-playing card
  djc now | status        show the now-playing card
  djc setup               connect hypodj to your music server (first run;
                           djc setup --help for the flags an agent uses)
  djc queue               list the queue
  djc play | pause | stop playback control
  djc next | prev         skip / go back (also \"next song\", \"skip this\")
  djc fav | favorite      favorite the current track (also \"fav current\")
  djc mark                mark what is playing: star it if you own it, note it if
                           not, keeping the audio when that is the only thing that
                           can still help. On a stream whose title just changed,
                           say \"mark this\" or \"mark previous\"
  djc heard [all|marks|limit <n>]
                          read the heard ledger back: last session, marks first,
                           unowned only. The first line is the coverage line; a
                           marked row that kept audio carries [tape <n>: ...]
  djc heard keep <n> | drop <n>
                          pin that tape segment against the sweep, or release it
  djc radio               endless radio from what is playing; it keeps going
                           (\"radio random\" to start cold, \"radio off\" to stop)
  djc vol <0-100>         set volume
  djc random | repeat | single | consume [on|off]
                          flip a playback mode (or set it); the card shows
                           which are on
  djc sleep | wake        what is armed: the sleep timer / the wake alarm
                           (\"sleep off\", \"wake off\" cancel; arm one in words,
                           e.g. \"sleep in 30 minutes\", \"wake me at 7\")
  djc clear               clear the queue (announced, like every action below)
  djc remove | restore    move the playing song into the NAS trash for 30 days /
                           bring the last one back (announced, 15 s)
  djc stations import [PATH ...] [--dry-run]
                          save every .pls under PATH as an internet radio
                           station (idempotent: a second run writes nothing).
                           With no PATH, reads $HYPODJ_STATIONS_DIR
  djc stations list | rm <name>
                          list / remove saved stations
  djc store               the offline mirror: what is held, what is still coming,
                           and every favourite that did not fit
  djc store limit <size>  how much disk the mirror may use (24G, 500M; \"default\"
                           restores the configured cap)
  djc store frontier      the whole ranked order, best to worst, with why
  djc store now | pause | resume
                          reconcile now / suspend bulk mirroring / resume it
  djc store albums        what plays offline right now, by album
  djc store play <name>   play a held album (works with the server unreachable)
  djc say <line> [--lang en|pt|auto] [--voice <id>]
                          the DJ says <line> over the music (rendered by gpud;
                           \"djc say stop\" cuts it). Nothing plays if gpud cannot
  djc journal             what the daemon did, newest first - each line is the
                           daemon's OWN words for what happened, not a guess
  djc undo                retract the newest thing that can still be retracted
                           (it expires the moment anything else touches the world)
  djc why [<id>]          why the daemon did the newest thing (or entry <id>): the
                           cause, your words and who read them, the evidence used
  djc service install [--yes] [--no-start] [--daemon <path>] [--json]
                          run the daemon as your user service (systemd on
                           Linux, launchd on macOS); without --yes it only shows
                           what it would write and run. On Nix, use the module
  djc service status | uninstall [--yes] [--json]
                          inspect it / stop and remove it (only a service djc
                           wrote; \"djc service --help\" lists the exit codes)
  djc egress [--json]     what may leave this machine: every path, on or off,
                           and where it goes. Third-party paths are off until
                           you turn one on
  djc egress enable <id> [--yes] | disable <id>
                          show what would leave, to whom and when; --yes turns
                           it on (\"djc egress --help\" lists ids and exit codes)
  djc support [done|undo] what supporting HypoDJ pays for; \"done\" if you already
                           do (it stops asking), \"undo\" forgets that
  djc feedback            write feedback in $EDITOR; your own mail client or
                           browser sends it, nothing leaves until you choose
  djc <anything else>     natural language: e.g. \"fade out\", \"stop after this
                           album\", \"wake me at 7 with jazz\". The daemon ANNOUNCES
                           what it will do and when, and does it then unless
                           someone says no. djc prints that and exits 0 at once;
                           it never asks and never reads stdin
  djc cancel [<id>]       say no to one announcement, or to every one still
                           counting down (any surface may cancel any of them)
  djc go <id>             act now. The daemon takes a go only from the
                           connection that announced it or a listening surface
                           (dj-gui, djg, djq); djc's connection ends when it exits,
                           so for djc this works only in the same invocation:
                           djc \"<request>\" --go. A later djc go is refused, exit 16
  djc status <id>         where one announcement stands (djc status alone is the
                           card)
  djc pending             every announcement still counting down

ANNOUNCE OPTIONS (for a request, clear, remove, restore, go, cancel, status, pending):
  --json        one JSON object, schema hypodj.announce.v1: schema, ok, exit,
                error, message, announcements [{id, state, kind, say, will, at,
                in_secs, origin, via, by, result, reason, steps [{state,
                text}]}]
  --wait        block until it acted (every step), acted in part, was
                cancelled, went stale or was refused, and exit with the code
                that says which
  --go          act now, on this invocation's own announcement
  --in <secs>   a longer countdown (1 to 300); never a shorter one: a value
                below the kind's countdown cancels it and exits 2

OPTIONS:
  --host <h>    daemon host (default 127.0.0.1)
  --port <p>    daemon port (default 6600, the daemon's default bind; a dev
                daemon on another port: HYPODJ_PORT)
  --nl-translator <auto|rules|daemon|claude|cc>
                pin the NL path (default auto = the daemon's rules first, then
                Claude Code when it is installed AND turned on with
                `djc egress enable claude`; rules/daemon force daemon nl,
                claude/cc prefer Claude Code). Probes: rules. Also
                HYPODJ_NL_TRANSLATOR.
                May appear before or after the phrase.
  -h, --help    this help
  -V, --version print version and exit
  --completions fish
                print the fish completion script

CONFIG precedence: flags > HYPODJ_HOST/HYPODJ_PORT > MPD_HOST/MPD_PORT
                   > 127.0.0.1:6600

EXIT CODES (announce verbs; stable):
  0 ok (announced; with --wait or --go: acted; cancel: it will not happen;
  status, pending: read)   1 io   2 usage   3 not announced (the daemon refused
  the request)   10 cancelled   11 too late (it already acted)   12 unknown id
  13 stale (the queue moved, or nothing matched or changed; nothing was
  done)
  14 refused when it came to act
  15 lost (the daemon went away first; nothing acts after a restart)
  16 go refused (not this invocation's announcement)
  17 partial (some steps of the request acted and some did not; --json lists
  each step)
";

/// The workspace version the `dj` -> `djc` rename ships in. While the crate version
/// equals it, `dj` invoked with arguments (the old CLI usage) prints a one-line
/// notice that the CLI is now `djc`; any later release (0.3.1, 0.4.0) drops it
/// without anyone having to remember to delete it.
pub const RENAME_NOTICE_VERSION: &str = "0.3.0";

/// The one-line rename notice for `version`, or `None` once the rename release
/// has passed. Pure so the version gate is testable without a process.
pub fn rename_notice(version: &str) -> Option<&'static str> {
    (version == RENAME_NOTICE_VERSION).then_some(
        "dj: the jukebox CLI is now `djc` (`dj` alone opens the listening shell); \
         running this as `djc`",
    )
}

/// The jukebox CLI entry point for the `djc` bin.
pub fn main() {
    main_as("djc");
}

/// The jukebox CLI run under the name `prog` (`djc`, or `dj` falling back to it):
/// the name only shapes `--version` and the generated completions.
pub fn main_as(prog: &str) {
    hypodj_client::quiet_on_broken_pipe();
    let raw: Vec<String> = std::env::args().skip(1).collect();
    // --version short-circuits before any socket work. Enriched display version:
    // base semver + commits-since-tag + git short hash on source builds.
    if raw.iter().any(|a| a == "-V" || a == "--version") {
        println!(
            "{prog} {}",
            hypodj_build_info::version(env!("CARGO_PKG_VERSION"), option_env!("HYPODJ_BUILD_INFO"),)
        );
        return;
    }
    // `--completions fish` is generated from the verb tables, before any socket work.
    if let Some(i) = raw.iter().position(|a| a == "--completions") {
        match raw.get(i + 1).map(String::as_str) {
            Some("fish") => print!("{}", completions::fish_for(prog)),
            _ => {
                eprintln!("djc: --completions needs a shell (fish)");
                std::process::exit(2);
            }
        }
        return;
    }
    // `setup` owns its own flags (--url, --user, ...), its JSON and its exit codes,
    // and must work with no daemon at all: it is how the first daemon gets a config.
    if raw.first().is_some_and(|a| a == "setup") {
        std::process::exit(setup::main(&raw[1..]));
    }
    // `egress` owns its flags, JSON and exit codes too, and works with no daemon: the
    // switches are a file every surface shares (`hypodj_setup::egress`).
    if raw.first().is_some_and(|a| a == "egress") {
        std::process::exit(egress::main(&raw[1..]));
    }
    match run(raw) {
        Ok(()) => {}
        Err(e) => {
            eprintln!("djc: {e}");
            std::process::exit(1);
        }
    }
}

/// Parse leading --host/--port/--help flags, leaving the phrase words.
struct Parsed {
    host: Option<String>,
    port: Option<u16>,
    /// Optional `--nl-translator` pin (auto / rules / claude).
    nl_translator: Option<String>,
    help: bool,
    /// `--json`, `--wait`, `--go`, `--in <secs>`: the announce flags.
    opts: announce::Opts,
    words: Vec<String>,
}

fn parse_args(raw: Vec<String>) -> Result<Parsed, String> {
    let mut host = None;
    let mut port = None;
    let mut nl_translator = None;
    let mut help = false;
    let mut opts = announce::Opts::default();
    let mut words = Vec::new();
    let mut it = raw.into_iter();
    while let Some(a) = it.next() {
        if let Some(v) = a.strip_prefix("--in=") {
            opts.in_raw = Some(v.to_string());
            continue;
        }
        // `--flag=value` spellings, accepted anywhere like the space-separated form.
        if let Some(v) = a.strip_prefix("--nl-translator=") {
            nl_translator = Some(v.to_string());
            continue;
        }
        if let Some(v) = a.strip_prefix("--host=") {
            host = Some(v.to_string());
            continue;
        }
        if let Some(v) = a.strip_prefix("--port=") {
            port = Some(v.parse::<u16>().map_err(|_| format!("bad port: {v}"))?);
            continue;
        }
        match a.as_str() {
            "--host" => host = Some(it.next().ok_or("--host needs a value")?),
            "--port" => {
                let v = it.next().ok_or("--port needs a value")?;
                port = Some(v.parse::<u16>().map_err(|_| format!("bad port: {v}"))?);
            }
            "--nl-translator" => {
                nl_translator = Some(it.next().ok_or("--nl-translator needs a value")?);
            }
            "-h" | "--help" => help = true,
            "--json" if !matches!(words.first().map(String::as_str), Some("stations" | "service")) => opts.json = true,
            "--wait" => opts.wait = true,
            "--go" => opts.go = true,
            "--in" => opts.in_raw = Some(it.next().ok_or("--in needs a value")?),
            // `stations` is a FILESYSTEM gesture, not a phrase: its arguments are
            // PATHS, and several of the real .pls files carry spaces in their names.
            // So keep the argv boundaries the shell already established, verbatim,
            // instead of re-splitting a path into fragments that name nothing.
            // Claimed only as the FIRST phrase word; a later "stations" is NL text.
            "stations" | "service" if words.is_empty() => {
                words.push(a);
                words.extend(it.by_ref());
                break;
            }
            _ => {
                // Known global flags are recognized ANYWHERE on the command line, so a
                // trailing `djc "play something calmer" --nl-translator rules` still pins
                // Rules instead of polluting the phrase and silently taking Auto.
                // Unknown --words (e.g. `heard --all`) stay phrase text. Flatten each
                // argv element on whitespace so a single quoted arg ("favorite this
                // song") and the unquoted form both yield the same WORD tokens.
                words.extend(a.split_whitespace().map(str::to_string));
            }
        }
    }
    Ok(Parsed {
        host,
        port,
        nl_translator,
        help,
        opts,
        words,
    })
}

fn run(raw: Vec<String>) -> Result<(), MpdError> {
    let parsed = match parse_args(raw) {
        Ok(p) => p,
        Err(e) => return Err(MpdError::Io(e)),
    };
    if parsed.help {
        print!("{HELP}");
        return Ok(());
    }

    // `stations` is intercepted BEFORE route(): route is deliberately a pure
    // verb-vs-NL split and is SHARED with dj-gui, so a filesystem gesture does not
    // belong in it - and left to the fallthrough, "stations import" would be sent to
    // the NL translator.
    if parsed.words.first().is_some_and(|w| w == "stations") {
        let env = Env {
            get: &|k| std::env::var(k).ok(),
        };
        let (host, port) = config::resolve(parsed.host, parsed.port, &env);
        let mut conn = MpdConn::connect(&host, port)?;
        // A partial import is reported in full and THEN exits non-zero, so a script
        // sees the failure while the files that did land stay landed.
        if !stations::run(&mut conn, &parsed.words[1..])? {
            std::process::exit(1);
        }
        return Ok(());
    }

    // `heard` is intercepted BEFORE route() for the same stated reason as `stations`:
    // route is deliberately a pure verb-vs-NL split and is SHARED with dj-gui, so it
    // knows only the bare views (`heard`, `heard all`, `heard marks`) plus the two tape
    // pins - and left to the fallthrough, `heard limit 5` and `heard --all` would be
    // handed to the NL translator, which has no heard action at all.
    if parsed.words.first().is_some_and(|w| w == "heard") {
        let env = Env {
            get: &|k| std::env::var(k).ok(),
        };
        let (host, port) = config::resolve(parsed.host, parsed.port, &env);
        let mut conn = MpdConn::connect(&host, port)?;
        if !heard::run(&mut conn, &parsed.words[1..])? {
            std::process::exit(1);
        }
        return Ok(());
    }

    // `arc` is intercepted for the same reason as `heard`: route knows no arc verb.
    if parsed.words.first().is_some_and(|w| w == "arc") {
        let env = Env {
            get: &|k| std::env::var(k).ok(),
        };
        let (host, port) = config::resolve(parsed.host, parsed.port, &env);
        let mut conn = MpdConn::connect(&host, port)?;
        if !arc::run(&mut conn, &parsed.words[1..])? {
            std::process::exit(1);
        }
        return Ok(());
    }

    // `features` (measured audio-feature coverage + the current track's) is
    // intercepted for the same reason as `heard`: route knows no such verb, so it
    // would reach the NL translator, which has no features action.
    if parsed.words.first().is_some_and(|w| w == "features") && parsed.words.len() == 1 {
        let env = Env {
            get: &|k| std::env::var(k).ok(),
        };
        let (host, port) = config::resolve(parsed.host, parsed.port, &env);
        let mut conn = MpdConn::connect(&host, port)?;
        let pairs = conn.command("features")?;
        println!("{}", render::render_features(&pairs));
        return Ok(());
    }

    // `store` is intercepted BEFORE route() for the third time and the same stated
    // reason: route knows no store verb at all, so every form of this - including the
    // bare one - would be handed to the NL translator, which has no store action.
    if parsed.words.first().is_some_and(|w| w == "store") {
        let env = Env {
            get: &|k| std::env::var(k).ok(),
        };
        let (host, port) = config::resolve(parsed.host, parsed.port, &env);
        let mut conn = MpdConn::connect(&host, port)?;
        if !store::run(&mut conn, &parsed.words[1..])? {
            std::process::exit(1);
        }
        return Ok(());
    }

    // `service` manages the daemon as a user service. It needs no daemon, and its
    // arguments are flags and a path, kept verbatim by parse_args. Route knows no
    // such verb, so left to the fallthrough it would reach the NL translator.
    if parsed.words.first().is_some_and(|w| w == "service") {
        let code = service::run(&parsed.words[1..], parsed.host, parsed.port);
        if code != 0 {
            std::process::exit(code);
        }
        return Ok(());
    }

    // `support` / `feedback` are intercepted BEFORE route(): route knows neither,
    // and a request for money or a message must never reach the NL translator.
    // `support` needs no daemon; `feedback` works with it unreachable.
    if parsed.words.first().is_some_and(|w| w == "support") {
        if !support::run(&parsed.words[1..]) {
            std::process::exit(1);
        }
        return Ok(());
    }
    if parsed.words.first().is_some_and(|w| w == "feedback") {
        let env = Env {
            get: &|k| std::env::var(k).ok(),
        };
        let (host, port) = config::resolve(parsed.host, parsed.port, &env);
        let conn = MpdConn::connect(&host, port).ok();
        if !support::feedback(conn, &parsed.words[1..]) {
            std::process::exit(1);
        }
        return Ok(());
    }

    // The announce verbs (`cancel`, `go <id>`, `status <id>`, `pending`) are
    // intercepted BEFORE route(): only their exact shapes, so "cancel the sleep
    // timer" and "go dancing" stay natural language.
    if let Some(verb) = announce_verb(&parsed.words) {
        let opts = parsed.opts.clone();
        if let Err(e) = opts.in_secs() {
            std::process::exit(announce::print(&announce::Report::usage(e), opts.json));
        }
        let env = Env {
            get: &|k| std::env::var(k).ok(),
        };
        let (host, port) = config::resolve(parsed.host, parsed.port, &env);
        let report = match MpdConn::connect(&host, port) {
            Err(e) => announce::Report::io(&e),
            Ok(mut conn) => match announce::declare(&mut conn) {
                Err(e) => announce::Report::io(&e),
                Ok(()) => match verb {
                    AnnounceVerb::Cancel(id) => announce::cancel(&mut conn, id.as_deref()),
                    AnnounceVerb::Go(id) => announce::go(&mut conn, &id, &opts),
                    AnnounceVerb::Status(id) => announce::status(&mut conn, &id, &opts),
                    AnnounceVerb::Pending => announce::pending(&mut conn),
                },
            },
        };
        let code = announce::print(&report, opts.json);
        if code != 0 {
            std::process::exit(code);
        }
        return Ok(());
    }

    // `say` is intercepted BEFORE route() for the same reason: route knows no such
    // verb, and a line meant to be SPOKEN must never be read as a request.
    if parsed.words.first().is_some_and(|w| w == "say") {
        let env = Env {
            get: &|k| std::env::var(k).ok(),
        };
        let (host, port) = config::resolve(parsed.host, parsed.port, &env);
        let mut conn = MpdConn::connect(&host, port)?;
        if !say(&mut conn, &parsed.words[1..])? {
            std::process::exit(1);
        }
        return Ok(());
    }

    // `journal` / `undo` are intercepted BEFORE route() for the fourth time and the
    // same stated reason: route knows neither verb, so both would be handed to the
    // NL translator, which has no journal action - and "undo" is the last phrase
    // that should reach a model.
    if parsed
        .words
        .first()
        .is_some_and(|w| w == "journal" || w == "undo" || is_why_verb(&parsed.words))
    {
        let env = Env {
            get: &|k| std::env::var(k).ok(),
        };
        let (host, port) = config::resolve(parsed.host, parsed.port, &env);
        let mut conn = MpdConn::connect(&host, port)?;
        let ok = if parsed.words[0] == "journal" {
            journal::run(&mut conn, &parsed.words[1..])?
        } else if parsed.words[0] == "why" {
            journal::why(&mut conn, parsed.words.get(1).map(String::as_str))?
        } else if parsed.words.len() == 1 {
            journal::undo(&mut conn)?
        } else {
            // `undo` takes no argument here on purpose: naming an entry that is not
            // the top is a refusal, and the CLI has no listing open to name from.
            println!("usage: djc undo (no arguments - it retracts the newest one)");
            false
        };
        if !ok {
            std::process::exit(1);
        }
        return Ok(());
    }

    let action = explicit_nl(&parsed.words).unwrap_or_else(|| route::route(&parsed.words));
    if let Action::Help = action {
        print!("{HELP}");
        println!("\n{}", nl::not_understood_hint());
        return Ok(());
    }

    let env = Env {
        get: &|k| std::env::var(k).ok(),
    };
    let (host, port) = config::resolve(parsed.host, parsed.port, &env);
    let pin = match nl::NlTranslatorPin::resolve(
        parsed.nl_translator.as_deref(),
        std::env::var("HYPODJ_NL_TRANSLATOR").ok().as_deref(),
    ) {
        Ok(p) => p,
        Err(e) => return Err(MpdError::Io(e)),
    };
    // Everything that ANNOUNCES runs through one path with its own exit codes and
    // JSON, including a connection failure.
    let announced = match &action {
        Action::Nl(phrase) => Some(Request::Phrase(phrase.clone())),
        Action::ClearConfirm => Some(Request::Line("plan announce trigger immediate action clear all origin djc".into())),
        Action::RemoveConfirm => Some(Request::Phrase("remove this from the library".into())),
        Action::Command(line) if line == "restore" => Some(Request::Phrase("restore the last removed song".into())),
        _ => None,
    };
    if let Some(req) = announced {
        let opts = parsed.opts.clone();
        let report = match opts.in_secs() {
            Err(e) => announce::Report::usage(e),
            Ok(_) => match MpdConn::connect(&host, port) {
                Err(e) => announce::Report::io(&e),
                Ok(mut conn) => request(&mut conn, req, pin, &opts),
            },
        };
        let code = announce::print(&report, opts.json);
        if code != 0 {
            std::process::exit(code);
        }
        return Ok(());
    }

    let mut conn = MpdConn::connect(&host, port)?;

    match action {
        Action::NowPlaying => print_card(&mut conn)?,
        Action::Queue => {
            let pairs = conn.command("playlistinfo")?;
            println!("{}", render::render_queue(&pairs));
        }
        Action::Command(line) => run_verb(&mut conn, &line)?,
        Action::ClearConfirm | Action::RemoveConfirm | Action::Nl(_) => unreachable!("announced above"),
        Action::FavoriteCurrent => favorite_current(&mut conn)?,
        Action::Unfavorite { previous } => unfavorite(&mut conn, previous)?,
        Action::ToggleMode(m) => {
            // Resolve the flip against the daemon's CURRENT flag on this same socket.
            let status = conn.command("status")?;
            let line = model::now_playing(&status, &[]).modes.toggle_command(m);
            run_verb(&mut conn, &line)?
        }
        Action::Help => unreachable!(),
    }
    Ok(())
}

/// Star the currently playing track. The server exposes only
/// `playlistadd Starred <uri>` (no favorite-current shorthand), so resolve the
/// current song's uri from `currentsong` first.
///
/// A raw stream is not a library song and has no star surface of its own, so the
/// gesture goes to the daemon's `mark` verb, which holds everything the decision needs
/// (the previous ICY title, the subject ages, the provenance-stamped library match, the
/// ledger) and answers with the one sentence a human reads: it stars the local copy
/// when the subject is owned and unambiguous, notes a pointer row when it is not, and
/// refuses to pick between two plausible subjects rather than guessing one.
fn favorite_current(conn: &mut MpdConn) -> Result<(), MpdError> {
    let current = conn.command("currentsong")?;
    let np = model::now_playing(&[], &current);
    let uri = match np.file.as_deref() {
        Some(u) => u,
        None => {
            println!("nothing is playing to favorite");
            return Ok(());
        }
    };
    if !uri.starts_with("song/") {
        return run_verb(conn, "mark");
    }
    let uri = uri.to_string();
    let uri = uri.as_str();
    match conn.command(&format!("playlistadd Starred {uri}")) {
        Ok(_) => {
            let label = np.title.as_deref().unwrap_or(uri);
            println!(
                "{}",
                stdout_ansi().render(&hypodj_client::spoken::live_text(format!("favorited: {label}")))
            );
            print_card(conn)?;
        }
        Err(MpdError::Ack(msg)) => {
            println!(
                "{}",
                render::render_refusal(&format!("could not favorite: {msg}"), stdout_ansi())
            );
        }
        Err(e) => return Err(e),
    }
    Ok(())
}

/// Unstar the current track, or the queue entry before it. The daemon refuses a song
/// that is not starred, and a stream has no star of its own to take back.
fn unfavorite(conn: &mut MpdConn, previous: bool) -> Result<(), MpdError> {
    let which = if previous { "previous" } else { "playing" };
    let Some((uri, title)) = hypodj_client::unfavorite_target(conn, previous)? else {
        println!("nothing {which} to unfavorite");
        return Ok(());
    };
    let Some(line) = route::unfavorite_line(&uri) else {
        println!("{}", render::render_refusal("a stream has no favorite to take back", stdout_ansi()));
        return Ok(());
    };
    match conn.command(&line) {
        Ok(_) => {
            let label = title.as_deref().unwrap_or(&uri);
            println!(
                "{}",
                stdout_ansi().render(&hypodj_client::spoken::live_text(format!("unfavorited: {label}")))
            );
            print_card(conn)?;
        }
        Err(MpdError::Ack(msg)) => {
            println!("{}", render::render_refusal(&format!("could not unfavorite: {msg}"), stdout_ansi()));
        }
        Err(e) => return Err(e),
    }
    Ok(())
}

/// `djc nl <phrase>`: the phrase, explicitly as natural language. Without this the
/// word `nl` itself rode along into the translator ("nl what is offline"), which no
/// grammar reads as a question.
fn explicit_nl(words: &[String]) -> Option<Action> {
    match words.split_first() {
        Some((w, rest)) if w == "nl" && !rest.is_empty() => Some(Action::Nl(rest.join(" "))),
        _ => None,
    }
}

/// Run one command line and print the card - plus, first, whatever the verb ANSWERED.
/// Most MPD verbs answer with a bare OK and the card is the whole feedback, but `mark`
/// returns `mark_result`, the one sentence a human reads. Dropping it would make
/// `djc mark` succeed in silence, which is the precise bug the gesture exists to end.
fn run_verb(conn: &mut MpdConn, line: &str) -> Result<(), MpdError> {
    // `radio beyond` asks two station indexes and probes the picks before it answers:
    // seconds, not the instant the default read timeout is sized for.
    if line.starts_with("radio beyond") {
        let _ = conn.set_read_timeout(Some(std::time::Duration::from_secs(60)));
    }
    let pairs = conn.command(line)?;
    if line.starts_with("radio beyond") {
        // The outcome the journal recorded ("played \"NTS Low Key\""), verbatim.
        if let Some((_, v)) = pairs.iter().find(|(k, _)| k == "radio") {
            println!("{v}");
        }
    }
    if let Some(spoken) = render::render_command(line, &pairs, stdout_ansi()) {
        println!("{spoken}");
    }
    print_card(conn)
}

/// The `voice` line `djc say` sends, or `None` for a usage error. `stop` alone cuts
/// the voice; otherwise the words are the line, with `--lang` / `--voice` taken out.
fn say_line(words: &[String]) -> Option<String> {
    if words.len() == 1 && words[0] == "stop" {
        return Some("voice stop".to_string());
    }
    let (mut lang, mut voice, mut said) = (None, None, Vec::new());
    let mut it = words.iter();
    while let Some(w) = it.next() {
        match w.as_str() {
            "--lang" => lang = Some(it.next()?.clone()),
            "--voice" => voice = Some(it.next()?.clone()),
            _ => said.push(w.as_str()),
        }
    }
    let text = said.join(" ");
    if text.trim().is_empty() {
        return None;
    }
    let mut line = format!("voice say text {} origin djc", nl::quote_arg(&text));
    if let Some(l) = lang {
        line.push_str(&format!(" lang {}", nl::quote_arg(&l)));
    }
    if let Some(v) = voice {
        line.push_str(&format!(" voice {}", nl::quote_arg(&v)));
    }
    Some(line)
}

/// `djc say <line>`: the DJ speaks it. The daemon answers once the first audio plays
/// (or with why nothing will), so the wait is sized for a model that must load.
fn say(conn: &mut MpdConn, words: &[String]) -> Result<bool, MpdError> {
    let Some(line) = say_line(words) else {
        println!("usage: djc say <line> [--lang en|pt|auto] [--voice <id>] | djc say stop");
        return Ok(false);
    };
    let _ = conn.set_read_timeout(Some(std::time::Duration::from_secs(45)));
    match conn.command(&line) {
        Ok(pairs) => {
            let get = |k: &str| pairs.iter().find(|(kk, _)| kk == k).map(|(_, v)| v.clone());
            match get("first_audio_ms") {
                Some(ms) => println!("speaking (first audio after {ms} ms)"),
                None => println!("voice cut"),
            }
            Ok(true)
        }
        Err(MpdError::Ack(msg)) => {
            println!("{}", render::render_refusal(&format!("not said: {msg}"), stdout_ansi()));
            Ok(false)
        }
        Err(e) => Err(e),
    }
}

/// Fetch status + currentsong on the SAME connection and print the card.
fn print_card(conn: &mut MpdConn) -> Result<(), MpdError> {
    let status = conn.command("status")?;
    let current = conn.command("currentsong")?;
    let np = model::now_playing(&status, &current);
    let ansi = stdout_ansi();
    println!("{}", render::render_card_with(&np, ansi));
    Ok(())
}

/// What one announcing djc call asks the daemon for.
enum Request {
    /// Plain words, sent as `nl "<phrase>"` (or, on a rules miss, to Claude Code).
    Phrase(String),
    /// A plan line sent as is (`plan announce ...`).
    Line(String),
}

/// The announce verbs djc intercepts, in their exact shapes only.
enum AnnounceVerb {
    Cancel(Option<String>),
    Go(String),
    Status(String),
    Pending,
}

fn announce_verb(words: &[String]) -> Option<AnnounceVerb> {
    let id = |s: &String| hypodj_client::announce::is_id(s).then(|| s.clone());
    match words {
        [w] if w == "cancel" => Some(AnnounceVerb::Cancel(None)),
        [w] if w == "pending" => Some(AnnounceVerb::Pending),
        [w, i] if w == "cancel" => id(i).map(|i| AnnounceVerb::Cancel(Some(i))),
        [w, i] if w == "go" => id(i).map(AnnounceVerb::Go),
        [w, i] if w == "status" => id(i).map(AnnounceVerb::Status),
        _ => None,
    }
}

/// One announcing call, all on the one open socket: declare the client kind, send
/// the request, then lengthen, go or wait as the flags say ([`announce::follow`]).
///
/// RULES FIRST under the default `auto` pin: the daemon's `nl` reads the phrase,
/// and only its rules MISS falls back to Claude Code, whose plan is then
/// ANNOUNCED through `plan announce <dsl>` carrying the phrase as a CLAIMED ask
/// (re-clamped and dry-run validated daemon-side). Pin `rules` (env
/// `HYPODJ_NL_TRANSLATOR` or `--nl-translator`) skips Claude Code so probes share
/// one translator path. A read-side question is answered at once, exit 0.
fn request(conn: &mut MpdConn, req: Request, pin: nl::NlTranslatorPin, opts: &announce::Opts) -> announce::Report {
    if let Err(e) = announce::declare(conn) {
        return announce::Report::io(&e);
    }
    let reply = match req {
        Request::Line(line) => conn.command(&line),
        Request::Phrase(phrase) => match phrase_reply(conn, &phrase, pin, opts.json) {
            Ok(Some(r)) => r,
            Ok(None) => return announce::Report::refused("not understood"),
            Err(e) => return announce::Report::io(&e),
        },
    };
    let pairs = match reply {
        Ok(p) => p,
        Err(MpdError::Ack(msg)) => {
            let mut r = announce::Report::refused(&msg);
            if !opts.json {
                r.message = render::render_refusal(&msg, stdout_ansi());
            }
            return r;
        }
        Err(e) => return announce::Report::io(&e),
    };
    // A READ-side question is answered immediately (no plan, nothing announced).
    if hypodj_client::announce::from_pairs(&pairs).is_empty() {
        if let Some(line) = render::render_command("nl", &pairs, if opts.json { hypodj_style::Ansi::off() } else { stdout_ansi() }) {
            let mut text = line;
            // A list of held albums is only useful if you can play one.
            if store::held_albums(&pairs).iter().any(|a| a.uri.is_some()) {
                text.push_str("\nplay one: djc store play <album name>");
            }
            return announce::Report::answered(text);
        }
    }
    announce::follow(conn, &pairs, opts)
}

/// The daemon's (or Claude Code's) reply to a phrase. `Ok(None)` = nobody could
/// read it and there is no daemon refusal to show.
fn phrase_reply(
    conn: &mut MpdConn,
    phrase: &str,
    pin: nl::NlTranslatorPin,
    json: bool,
) -> Result<Option<Result<Vec<(String, String)>, MpdError>>, MpdError> {
    // NOTE: the latent-field pull is set DAEMON-SIDE at the enqueue the act runs
    // (`plan_enqueue`), never speculatively primed here.
    let _ = json;
    #[cfg(feature = "cc")]
    {
        // An explicit `claude` pin goes to Claude Code FIRST (bar questions, which
        // the daemon answers from live state). Off at the egress gate, it falls
        // back to the daemon and says why, once.
        if pin == nl::NlTranslatorPin::Claude && !hypodj_nl::daemon_first(phrase) && hypodj_nl::cc::cc_available() {
            match hypodj_setup::egress::gate(hypodj_setup::egress::CLAUDE) {
                Err(r) => print_refusal_note(&r.sentence, json),
                Ok(()) => {
                    if let Some(r) = cc_announce(conn, phrase)? {
                        return Ok(Some(r));
                    }
                }
            }
        }
    }
    let reply = nl::ask(conn, phrase);
    #[cfg(feature = "cc")]
    if let Err(MpdError::Ack(msg)) = &reply {
        // RULES FIRST (Auto): only a rules MISS goes on to Claude Code; a specific
        // refusal is the daemon's answer and is shown, not overridden.
        if pin == nl::NlTranslatorPin::Auto && nl::is_rules_miss(msg) && hypodj_nl::cc::cc_available() {
            if let Err(r) = hypodj_setup::egress::gate(hypodj_setup::egress::CLAUDE) {
                print_refusal_note(&r.sentence, json);
                return Ok(Some(reply));
            }
            if let Some(r) = cc_announce(conn, phrase)? {
                return Ok(Some(r));
            }
        }
    }
    let _ = pin;
    Ok(Some(reply))
}

/// The Claude Code client-side translator. Reads the small context the client
/// already has (queue length, is-playing) from `status`, makes ONE non-streamed
/// `claude` call (a "thinking..." indicator on stderr keeps it from looking frozen;
/// stdout stays clean for the announcement), and ANNOUNCES the settled, validated
/// plan through `plan announce <dsl>` with the phrase as a claimed ask. `Ok(None)` =
/// fall through to the daemon `nl` path (spawn or parse failure, "do nothing", or a
/// plan the DSL cannot express).
#[cfg(feature = "cc")]
fn cc_announce(
    conn: &mut MpdConn,
    phrase: &str,
) -> Result<Option<Result<Vec<(String, String)>, MpdError>>, MpdError> {
    let status = conn.command("status")?;
    let queue_len = status
        .iter()
        .find(|(k, _)| k == "playlistlength")
        .and_then(|(_, v)| v.parse::<usize>().ok())
        .unwrap_or(0);
    let is_playing = status.iter().find(|(k, _)| k == "state").map(|(_, v)| v == "play").unwrap_or(false);
    // GROUND the prompt with REAL library candidates so Claude picks a genre/artist/
    // query that exists. Both reads DEGRADE CLEANLY (empty on any MPD error).
    let ctx = hypodj_nl::cc::LibraryContext {
        genres: hypodj_client::grounding::list_genres(conn),
        candidates: hypodj_client::grounding::search_labels(conn, phrase, 20),
        notes: Vec::new(),
    };
    eprint!("Claude Code: thinking...");
    let _ = std::io::stderr().flush();
    let result = hypodj_nl::cc::run_claude(phrase, queue_len, is_playing, &ctx);
    eprint!("\r\x1b[2K");
    let _ = std::io::stderr().flush();
    let raw = match result {
        // "Do nothing" is Claude saying it did not understand: the daemon's miss
        // names what WOULD work.
        Ok(raw) if hypodj_nl::is_noop(&raw) => return Ok(None),
        Ok(raw) => raw,
        Err(e) => {
            eprintln!("Claude Code could not translate that: {e}. Trying the built-in translator.");
            return Ok(None);
        }
    };
    let Some(dsl) = hypodj_nl::render_dsl(&raw) else { return Ok(None) };
    let cmd = format!("plan announce {dsl} {}", nl::claimed_plan_tail(phrase, "cli:claude-code"));
    Ok(Some(conn.command(&cmd)))
}

/// `why` alone or `why <number>` is the reason verb; anything longer ("why is it
/// so loud") is a sentence and stays natural language.
fn is_why_verb(words: &[String]) -> bool {
    match words {
        [w] => w == "why",
        [w, n] => w == "why" && n.parse::<u64>().is_ok(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn say_builds_the_voice_line() {
        let w = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
        assert_eq!(say_line(&w("stop")).as_deref(), Some("voice stop"));
        assert_eq!(
            say_line(&w("Keeping it slow, for a while.")).as_deref(),
            Some("voice say text \"Keeping it slow, for a while.\" origin djc")
        );
        assert_eq!(
            say_line(&w("Boa noite. --lang pt --voice porto-u")).as_deref(),
            Some("voice say text \"Boa noite.\" origin djc lang \"pt\" voice \"porto-u\"")
        );
        assert_eq!(say_line(&w("--lang")), None);
        assert_eq!(say_line(&[]), None);
    }

    #[test]
    fn a_leading_nl_marks_the_rest_as_natural_language() {
        let w = |s: &str| s.split_whitespace().map(str::to_string).collect::<Vec<_>>();
        assert_eq!(explicit_nl(&w("nl what is offline")), Some(Action::Nl("what is offline".into())));
        assert_eq!(explicit_nl(&w("nl")), None);
        assert_eq!(explicit_nl(&w("what is offline")), None);
    }

    #[test]
    fn rename_notice_shows_only_in_the_rename_release() {
        assert!(rename_notice(RENAME_NOTICE_VERSION).is_some());
        assert!(rename_notice("0.3.0").is_some(), "the rename ships in 0.3.0");
        for later in ["0.3.1", "0.3.10", "0.4.0", "1.0.0", "0.2.0"] {
            assert_eq!(rename_notice(later), None, "{later} must not warn");
        }
    }

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parse_args_splits_single_quoted_phrase_into_word_tokens() {
        // `djc "favorite this song"` arrives as ONE argv element; it must flatten to
        // per-word tokens so route() sees the bare-favorite phrase (the live miss).
        let p = parse_args(v(&["favorite this song"])).unwrap();
        assert_eq!(p.words, v(&["favorite", "this", "song"]));
        assert_eq!(route::route(&p.words), Action::FavoriteCurrent);
    }

    #[test]
    fn parse_args_keeps_station_paths_whole() {
        // `stations` takes PATHS, not phrase words. Several of the real .pls files carry
        // spaces and a comma in their names, so re-splitting an argv element on
        // whitespace would turn one real path into fragments that name nothing.
        let p = parse_args(v(&[
            "stations",
            "import",
            "/home/u/radio streams/Moon Mission Recordings, Tokyo Deep and Electronic.pls",
            "--dry-run",
        ]))
        .unwrap();
        assert_eq!(
            p.words,
            v(&[
                "stations",
                "import",
                "/home/u/radio streams/Moon Mission Recordings, Tokyo Deep and Electronic.pls",
                "--dry-run",
            ])
        );
        // The leading flags still parse, and `stations` still reaches the gesture.
        let p = parse_args(v(&["--port", "6612", "stations", "import", "/a b/c"])).unwrap();
        assert_eq!(p.port, Some(6612));
        assert_eq!(p.words, v(&["stations", "import", "/a b/c"]));
    }

    #[test]
    fn parse_args_unquoted_words_match_quoted_form() {
        // Quoted and unquoted phrasings produce IDENTICAL tokens on both surfaces.
        let quoted = parse_args(v(&["fav current music"])).unwrap();
        let unquoted = parse_args(v(&["fav", "current", "music"])).unwrap();
        assert_eq!(quoted.words, unquoted.words);
        assert_eq!(quoted.words, v(&["fav", "current", "music"]));
        assert_eq!(route::route(&quoted.words), Action::FavoriteCurrent);
    }

    #[test]
    fn parse_args_collapses_internal_whitespace_for_nl() {
        // Repeated internal whitespace collapses; NL reconstruction stays clean.
        let p = parse_args(v(&["wake me   at 7  with jazz"])).unwrap();
        assert_eq!(
            route::route(&p.words),
            Action::Nl("wake me at 7 with jazz".into())
        );
    }

    #[test]
    fn heard_must_be_intercepted_because_route_would_send_it_to_the_translator() {
        // This is WHY `heard` is claimed before route(), exactly as `stations` is:
        // route is a pure verb-vs-NL split SHARED with dj-gui, so it knows only the
        // bare views. Every argument-carrying form falls through to NL, where the
        // question about last night's listening would come back as a phrasing hint.
        assert_eq!(
            route::route(&v(&["heard", "limit", "5"])),
            Action::Nl("heard limit 5".into())
        );
        assert_eq!(
            route::route(&v(&["heard", "--all"])),
            Action::Nl("heard --all".into())
        );
        // And the tokens survive parse_args intact, so the interception sees them.
        let p = parse_args(v(&["heard", "--all"])).unwrap();
        assert_eq!(p.words, v(&["heard", "--all"]));
        assert_eq!(p.words.first().map(String::as_str), Some("heard"));
        let p = parse_args(v(&["--port", "6699", "heard", "limit", "5"])).unwrap();
        assert_eq!(p.port, Some(6699));
        assert_eq!(p.words, v(&["heard", "limit", "5"]));
        // The bare views DO route, which is what makes `:heard` work in the TUI.
        assert_eq!(
            route::route(&v(&["heard"])),
            Action::Command("heard".into())
        );
        assert_eq!(
            route::route(&v(&["heard", "all"])),
            Action::Command("heard all".into())
        );
    }

    #[test]
    fn why_is_the_reason_verb_only_bare_or_with_an_id() {
        assert!(is_why_verb(&v(&["why"])));
        assert!(is_why_verb(&v(&["why", "12"])));
        // A sentence is a sentence: it stays natural language.
        assert!(!is_why_verb(&v(&["why", "is", "it", "loud"])));
        assert!(!is_why_verb(&v(&["why", "this"])));
    }

    #[test]
    fn undo_must_be_intercepted_because_route_would_hand_it_to_a_model() {
        // WHY `journal`/`undo` are claimed before route(): route knows neither verb,
        // so both fall through to the NL translator. "undo" is the single last
        // phrase that should reach a model - a retraction that got re-interpreted as
        // an intent is worse than no retraction at all.
        assert_eq!(route::route(&v(&["undo"])), Action::Nl("undo".into()));
        assert_eq!(route::route(&v(&["journal"])), Action::Nl("journal".into()));
        // And the tokens survive parse_args intact, so the interception sees them.
        let p = parse_args(v(&["--port", "6699", "undo"])).unwrap();
        assert_eq!(p.port, Some(6699));
        assert_eq!(p.words, v(&["undo"]));
        assert_eq!(p.words.first().map(String::as_str), Some("undo"));
    }

    #[test]
    fn store_must_be_intercepted_because_route_knows_no_store_verb_at_all() {
        // WHY `store` is claimed before route(), and it is a stronger case than
        // `heard`: route knows the bare `heard` views, but it knows NO store form -
        // so even `djc store` would be handed to the NL translator, which has no store
        // action, and the answer to "what did not fit and why" would come back as a
        // phrasing hint.
        assert_eq!(route::route(&v(&["store"])), Action::Nl("store".into()));
        assert_eq!(
            route::route(&v(&["store", "frontier"])),
            Action::Nl("store frontier".into())
        );
        // And the tokens survive parse_args intact, so the interception sees them.
        let p = parse_args(v(&["store", "frontier"])).unwrap();
        assert_eq!(p.words, v(&["store", "frontier"]));
        assert_eq!(p.words.first().map(String::as_str), Some("store"));
        let p = parse_args(v(&["--port", "6699", "store"])).unwrap();
        assert_eq!(p.port, Some(6699));
        assert_eq!(p.words, v(&["store"]));
    }

    #[test]
    fn parse_args_nl_translator_flag() {
        let p = parse_args(v(&[
            "--nl-translator",
            "rules",
            "--port",
            "6610",
            "play something calmer",
        ]))
        .unwrap();
        assert_eq!(p.nl_translator.as_deref(), Some("rules"));
        assert_eq!(p.port, Some(6610));
        assert_eq!(p.words, v(&["play", "something", "calmer"]));
        assert_eq!(
            nl::NlTranslatorPin::resolve(p.nl_translator.as_deref(), Some("claude")).unwrap(),
            nl::NlTranslatorPin::Rules
        );
    }

    #[test]
    fn parse_args_flags_still_parse_before_phrase() {
        let p = parse_args(v(&["--host", "example", "--port", "6601", "next song"])).unwrap();
        assert_eq!(p.host.as_deref(), Some("example"));
        assert_eq!(p.port, Some(6601));
        assert_eq!(p.words, v(&["next", "song"]));
    }

    #[test]
    fn parse_args_trailing_nl_translator_after_phrase_still_pins() {
        // The merged-review blocking bug: parse_args stopped at the first non-flag
        // word, so `djc "play something calmer" --nl-translator rules` swallowed the
        // flag into the phrase and silently took Auto. Trailing globals must still
        // pin (or fail loud on a bad value), never pollute the phrase.
        let p = parse_args(v(&["play something calmer", "--nl-translator", "rules"])).unwrap();
        assert_eq!(p.nl_translator.as_deref(), Some("rules"));
        assert_eq!(p.words, v(&["play", "something", "calmer"]));
        assert_eq!(
            nl::NlTranslatorPin::resolve(p.nl_translator.as_deref(), None).unwrap(),
            nl::NlTranslatorPin::Rules
        );
        // Unquoted phrase words plus trailing pin behave the same.
        let p = parse_args(v(&[
            "play",
            "something",
            "calmer",
            "--nl-translator",
            "rules",
        ]))
        .unwrap();
        assert_eq!(p.nl_translator.as_deref(), Some("rules"));
        assert_eq!(p.words, v(&["play", "something", "calmer"]));
        // `--flag=value` spelling after the phrase also pins.
        let p = parse_args(v(&["play something calmer", "--nl-translator=rules"])).unwrap();
        assert_eq!(p.nl_translator.as_deref(), Some("rules"));
        assert_eq!(p.words, v(&["play", "something", "calmer"]));
        // A trailing flag with no value fails loud, never silent Auto.
        assert!(parse_args(v(&["play something calmer", "--nl-translator"])).is_err());
    }

    #[test]
    fn announce_flags_anywhere_and_verbs_only_in_their_exact_shape() {
        let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let p = parse_args(v(&["--json", "fade out", "--wait", "--in", "30", "--go"])).unwrap();
        assert_eq!(p.words, v(&["fade", "out"]));
        assert_eq!(p.opts, announce::Opts { json: true, wait: true, go: true, in_raw: Some("30".into()) });
        assert_eq!(parse_args(v(&["pause", "--in=40"])).unwrap().opts.in_raw.as_deref(), Some("40"));
        assert!(parse_args(v(&["pause", "--in"])).is_err());

        let id = "nl-3f9c2a61d0b8e47a";
        assert!(matches!(announce_verb(&v(&["cancel"])), Some(AnnounceVerb::Cancel(None))));
        assert!(matches!(announce_verb(&v(&["cancel", id])), Some(AnnounceVerb::Cancel(Some(_)))));
        assert!(matches!(announce_verb(&v(&["go", id])), Some(AnnounceVerb::Go(_))));
        assert!(matches!(announce_verb(&v(&["status", id])), Some(AnnounceVerb::Status(_))));
        assert!(matches!(announce_verb(&v(&["pending"])), Some(AnnounceVerb::Pending)));
        // Natural language keeps its words.
        for words in [&["cancel", "the", "sleep", "timer"][..], &["go", "dancing"], &["status"], &["cancel", "that"]] {
            assert!(announce_verb(&v(words)).is_none(), "{words:?}");
        }
    }
}

/// The ANSI adapter for stdout: colour only on a terminal, never under NO_COLOR.
fn stdout_ansi() -> hypodj_style::Ansi {
    let no = std::env::var("NO_COLOR").ok();
    let ct = std::env::var("COLORTERM").ok();
    hypodj_style::Ansi::from_env(
        std::io::IsTerminal::is_terminal(&std::io::stdout()),
        no.as_deref(),
        ct.as_deref(),
    )
}

/// Print an egress refusal sentence as a note line (on stderr under `--json`, so
/// stdout stays one JSON object).
#[cfg(feature = "cc")]
fn print_refusal_note(sentence: &str, json: bool) {
    let note = hypodj_style::Spoken::new(hypodj_style::State::Note, vec![sentence.to_string()]);
    if json {
        eprintln!("{sentence}");
    } else {
        println!("{}", stdout_ansi().render(&note));
    }
}
