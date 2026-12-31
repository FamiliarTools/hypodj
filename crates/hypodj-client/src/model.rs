//! Pure parsing of `status` + `currentsong` + `playlistinfo` pairs into structured
//! values. Model-free: just the parse half, no text formatting (the CLI card and
//! queue text formatters live in hypodj-cli/render.rs on top of this). The server
//! emits only a known subset of keys; `elapsed` is present only while a track is
//! loaded (an older daemon never sends it).

/// The now-playing state assembled from `status` + `currentsong` pairs. Fully
/// Option-typed - the server may omit any field.
#[derive(Debug, Default, PartialEq)]
pub struct NowPlaying {
    pub state: Option<String>, // "play" / "pause" / "stop"
    pub volume: Option<i32>,   // -1 or absent => unknown, hidden
    pub playlistlength: Option<usize>,
    pub song: Option<usize>,   // 0-based index of current
    pub duration: Option<f64>, // library songs only
    /// The playhead in seconds at the moment `status` was read; `None` when stopped
    /// or from an older daemon. A client extrapolates it while playing.
    pub elapsed: Option<f64>,
    /// The track is waiting on the network, from the daemon's `X-Buffering` pair. `state`
    /// still reads `play`, so a surface words the transport with [`Self::state_words`],
    /// never from `state` alone.
    pub buffering: Option<Buffering>,
    pub title: Option<String>,
    /// The station / show NAME for a raw stream, from the `currentsong` `Name` pair
    /// (real MPD radio convention: `Name:` = station, `Title:` = now-playing). Present
    /// for a stream the daemon named - via live ICY icy-name, or a resolved station
    /// identity such as an NTS mixtape title (task lq54isr) - and `None` for a library
    /// song or an unnamed stream. Lets the dj-gui show the station name instead of the
    /// bare URL.
    pub name: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    /// The playing track's album as a BROWSE uri (`album/<id>`), from the `currentsong`
    /// `X-AlbumUri` pair the daemon already emits via `push_song_tags` - the same pair
    /// `playlistinfo` carries per queue row. `album` above is the album's NAME, which is
    /// a display string; this is the handle a client can navigate with. `None` for a raw
    /// stream (no library album).
    pub album_uri: Option<String>,
    /// The playing track's artist as a BROWSE uri (`artist/<id>`), from the
    /// `currentsong` `X-ArtistUri` pair. `artist` is the display NAME; this is the
    /// navigable handle. `None` for a raw stream or a server without artist ids.
    pub artist_uri: Option<String>,
    /// The current song's uri from `currentsong` `file` (`song/<id>` for a library
    /// track, an `http(s)://...` URL for a raw stream). Needed to favorite the
    /// current track (`playlistadd Starred <uri>`); a stream has no star surface.
    pub file: Option<String>,
    /// True when the current track is a Subsonic favorite (the daemon emits the
    /// non-standard `X-Starred` pair on `currentsong`), so the clients can show a
    /// heart. Parsed from `currentsong`, coexisting with the `armed` status pairs.
    pub starred: bool,
    /// A RECOGNIZED remote cover URL for the current raw stream, surfaced by the
    /// daemon as the non-standard `X-CoverArt` pair on `currentsong` (task
    /// kmrhj8m). Present ONLY for a stream whose songrec identify yielded a cover;
    /// a library song and a coverless stream leave it `None`. The tui uses it as
    /// the second half of the art-request key so a stream lights the now-playing
    /// art pane and a re-identify refetches, while the bytes still arrive over the
    /// plain MPD albumart protocol (the client gains no HTTP dependency).
    pub cover: Option<String>,
    /// The library counterpart of a RECOGNIZED radio track, as a `song/<id>` uri, from
    /// the `currentsong` `X-MatchUri` extension (task g96g064). Present only for a raw
    /// stream whose songrec identify matched a song the user actually owns. `file:` stays
    /// the stream url - this is a SEPARATE field precisely because the playing entry is
    /// never rewritten - so it is the one handle a client has for starring what the radio
    /// is playing.
    pub match_uri: Option<String>,
    /// The armed human-features, surfaced by the daemon as X- status pairs and
    /// present ONLY when armed. Startle-safe equals trust only if the machine's
    /// hold on the night is VISIBLE - these back that render.
    pub armed: ArmedFeatures,
    /// The active latent-field pulls, surfaced by the daemon as X- status pairs and
    /// present ONLY while a pull is active. Backs the passive "see the field" HUD:
    /// an inspectable, decaying magnetism map is what makes the nondeterministic
    /// field trustworthy.
    pub field: FieldState,
    /// The single most-pertinent ambient context hint - the "btw, DJ knows" surface.
    /// Present ONLY when the daemon emits a just-finished or up-next hint pair; the
    /// currently-playing case is suppressed at the daemon (the pane already shows it),
    /// so `Some` here always names something the pane does NOT, and a lean status
    /// leaves it `None`.
    pub hint: Option<AmbientHint>,
    /// The end-of-queue CONTINUATION station, present ONLY when continuation is ARMED
    /// (the daemon emits `X-hypodj-continuation: on` + `X-hypodj-continuation-station`).
    /// `Some(station)` warrants a standing "then: <station>" queue-tail hint - the
    /// future made visible BEFORE the drain handoff; `None` (disarmed / unconfigured)
    /// renders nothing, keeping a lean status silent exactly like the armed/hint HUD.
    pub continuation: Option<String>,
    /// The OFFLINE STORE in one already-rendered sentence, from the daemon's `X-Store`
    /// status pair - e.g. `318 of 347 songs, 12.1 of 16.0 GiB, paused while streaming`
    /// or `all 347 songs, 9.8 GiB`.
    ///
    /// Rendered daemon-side on purpose: the numbers and the reasons live there, and one
    /// formatter means `dj status` and the dj-gui badge can never disagree about the
    /// same mirror. This is the ONLY passive window a client has into a backfill that
    /// runs for days - without it "is it running, stuck, or done?" is answerable only by
    /// opening a socket and typing `store` by hand, because `store` is deliberately
    /// absent from the `commands` advertisement.
    ///
    /// `None` with no store configured, and also until the reconciler has completed one
    /// full pass with an authoritative pin set - a row of zeros would read as "the
    /// mirror is empty", which is a different claim from "nobody has looked yet".
    pub store: Option<String>,
    /// The music server's reachability as the daemon last observed it, from the
    /// `X-Server` status pair (`online`, `unreachable`, `no-network`, `error`,
    /// `unknown`). `None` from a daemon that does not report it. See
    /// [`server_words`] for how it reads.
    pub server: Option<String>,
    /// Why the last entry did not play, from the standard MPD `error` status key
    /// (e.g. "could not play X: not on disk and the server is unreachable").
    /// Also names the rows stepped over because the server is away ("skipped X and 2
    /// more: ..."), and that stands while the row it landed on plays.
    /// `None` while nothing has failed since the last sound.
    pub error: Option<String>,
    /// How many times the SERVER records this user playing the current track, from the
    /// daemon's non-standard `X-Plays` pair on `currentsong`.
    ///
    /// `None` means the server has NO play record, which is a different claim from zero
    /// and stays different here: the daemon omits the pair rather than sending a `0`,
    /// so an un-played track and an old daemon both read as `None` and neither invents
    /// a count.
    pub plays: Option<u32>,
    /// Whole days since the server last recorded this user playing the current track,
    /// from the daemon's `X-LastPlayed` pair. Rendered daemon-side in DAYS rather than
    /// as a stamp, so one formatter serves every client and the date arithmetic has one
    /// implementation. `None` when there is no play record.
    pub last_played_days: Option<u32>,
    /// The four MPD playback-mode flags from `status` (`random`/`repeat`/`single`/
    /// `consume`). The daemon has always emitted them; a client that never read them
    /// could neither show nor sensibly toggle them.
    pub modes: PlaybackModes,
}

/// A stream short of bytes. `pct` is how far the refill has come (0..=100), from
/// `X-BufferingPct`; `None` while the stream is still connecting.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Buffering {
    pub pct: Option<u8>,
}

impl Buffering {
    fn parse(status: &[(String, String)]) -> Option<Self> {
        (find(status, "X-Buffering") == Some("1")).then(|| Buffering {
            pct: find(status, "X-BufferingPct").and_then(|v| v.parse().ok()).filter(|p| *p <= 100),
        })
    }

    /// `buffering` or `buffering 43%`: the one wording every surface shows.
    pub fn words(&self) -> String {
        match self.pct {
            Some(p) => format!("buffering {p}%"),
            None => "buffering".to_string(),
        }
    }
}

impl NowPlaying {
    /// The transport in words: `playing`, `buffering 43%`, `paused`, `stopped`. An
    /// unrecognised state is shown as sent; `None` when the daemon named none.
    pub fn state_words(&self) -> Option<String> {
        Some(match (self.state.as_deref()?, &self.buffering) {
            ("play", Some(b)) => b.words(),
            ("play", None) => "playing".to_string(),
            ("pause", _) => "paused".to_string(),
            ("stop", _) => "stopped".to_string(),
            (other, _) => other.to_string(),
        })
    }
}

/// One MPD playback mode. The verb is the MPD command that sets it (`random 1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Random,
    Repeat,
    Single,
    Consume,
}

impl Mode {
    pub const ALL: [Mode; 4] = [Mode::Random, Mode::Repeat, Mode::Single, Mode::Consume];

    /// The MPD verb, which is also the status key and the human word.
    pub fn verb(self) -> &'static str {
        match self {
            Mode::Random => "random",
            Mode::Repeat => "repeat",
            Mode::Single => "single",
            Mode::Consume => "consume",
        }
    }

    pub fn from_word(w: &str) -> Option<Mode> {
        Mode::ALL.into_iter().find(|m| m.verb() == w)
    }
}

/// The playback-mode flags parsed from `status`. Absent or unparseable reads as off,
/// which is what MPD means by a missing flag.
#[derive(Debug, Default, PartialEq, Clone, Copy)]
pub struct PlaybackModes {
    pub random: bool,
    pub repeat: bool,
    pub single: bool,
    pub consume: bool,
}

impl PlaybackModes {
    fn parse(status: &[(String, String)]) -> Self {
        let on = |k: &str| find(status, k) == Some("1");
        PlaybackModes {
            random: on("random"),
            repeat: on("repeat"),
            single: on("single"),
            consume: on("consume"),
        }
    }

    pub fn get(&self, m: Mode) -> bool {
        match m {
            Mode::Random => self.random,
            Mode::Repeat => self.repeat,
            Mode::Single => self.single,
            Mode::Consume => self.consume,
        }
    }

    /// The command line that FLIPS `m` from what this snapshot says, e.g. `random 1`.
    pub fn toggle_command(&self, m: Mode) -> String {
        format!("{} {}", m.verb(), if self.get(m) { 0 } else { 1 })
    }

    /// The modes that are ON as words, e.g. `random repeat`. `None` when all are off,
    /// so the default deck renders nothing.
    pub fn label(&self) -> Option<String> {
        let on: Vec<&str> = Mode::ALL
            .into_iter()
            .filter(|m| self.get(*m))
            .map(Mode::verb)
            .collect();
        (!on.is_empty()).then(|| on.join(" "))
    }
}

/// One active pull, reconstructed from the daemon's `X-hypodj-field-{i}-*` pairs.
/// `strength` is a basis-of-100 integer (the wire value); render as `strength/100`.
#[derive(Debug, Default, PartialEq, Clone)]
pub struct FieldPull {
    /// The pull label - the matched lexicon token(s), e.g. `calmer` or `less energy`.
    pub label: String,
    /// Decayed strength as an integer 0..=100 (the wire basis-of-100 value).
    pub strength: u8,
    /// Whole minutes since the pull was born/reinforced.
    pub age_mins: u64,
}

/// The active latent-field, parsed from the daemon's `X-hypodj-field-*` status
/// pairs. Empty when no pull is active, so a lean status leaves this empty and the
/// clients render nothing.
#[derive(Debug, Default, PartialEq, Clone)]
pub struct FieldState {
    /// The live pulls in insertion order (most recent last).
    pub pulls: Vec<FieldPull>,
}

impl FieldState {
    /// `true` when at least one pull is active - the HUD render gate.
    pub fn active(&self) -> bool {
        !self.pulls.is_empty()
    }

    fn parse(status: &[(String, String)]) -> Self {
        let count = find(status, "X-hypodj-field-count")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(0);
        let mut pulls = Vec::new();
        for i in 0..count {
            // Skip any index missing a key (defensive against a torn snapshot).
            let label = match find(status, &format!("X-hypodj-field-{i}-label")) {
                Some(l) => l.to_string(),
                None => continue,
            };
            let strength = match find(status, &format!("X-hypodj-field-{i}-strength"))
                .and_then(|v| v.parse::<u8>().ok())
            {
                Some(s) => s,
                None => continue,
            };
            let age_mins = match find(status, &format!("X-hypodj-field-{i}-age"))
                .and_then(|v| v.parse::<u64>().ok())
            {
                Some(a) => a,
                None => continue,
            };
            pulls.push(FieldPull {
                label,
                strength,
                age_mins,
            });
        }
        FieldState { pulls }
    }
}

/// Which pertinence branch the daemon's ambient hint resolved to. Mirrors the
/// daemon-side seed ordering; the currently-playing branch is never on the wire (it
/// is suppressed at the daemon so the pane is not duplicated). The enum is the future
/// extension point (a selected / time-of-day / ask variant).
#[derive(Debug, PartialEq, Clone)]
pub enum HintKind {
    /// The track that just finished - the recency seed, the most in-the-face string.
    JustFinished,
    /// The first queued song when nothing has played yet.
    UpNext,
}

/// The single most-pertinent context string, parsed from the daemon's
/// `X-hypodj-hint-*` status pairs. Both `kind` and `title` are required - a torn
/// snapshot missing either yields `None`, never a half-guessed hint.
#[derive(Debug, PartialEq, Clone)]
pub struct AmbientHint {
    pub kind: HintKind,
    pub title: String,
}

impl AmbientHint {
    fn parse(status: &[(String, String)]) -> Option<Self> {
        let kind = match find(status, "X-hypodj-hint-kind")? {
            "just-finished" => HintKind::JustFinished,
            "up-next" => HintKind::UpNext,
            // An unknown or torn kind token yields nothing, never a guess.
            _ => return None,
        };
        // Both keys required: a snapshot with a kind but no title is torn -> None.
        Some(AmbientHint {
            kind,
            title: find(status, "X-hypodj-hint-title")?.to_string(),
        })
    }

    /// The bare phrase for the terse card HUD (no "btw" prefix), matching the
    /// `sleep 12m` / `toward calmer 0.58 3m` register.
    pub fn phrase(&self) -> String {
        match self.kind {
            HintKind::JustFinished => format!("just finished {}", self.title),
            HintKind::UpNext => format!("up next {}", self.title),
        }
    }
}

/// The armed sleep / wind-down / wake state parsed from the daemon's X- status
/// pairs. Every field is `None`/`false` when nothing is armed, so a lean status
/// leaves this empty and the clients render nothing.
#[derive(Debug, Default, PartialEq, Clone)]
pub struct ArmedFeatures {
    /// Seconds until the sleep fade-to-stop fires (`X-hypodj-sleep-remaining`).
    pub sleep_remaining: Option<u64>,
    /// A wind-down plan is present (`X-hypodj-winddown-active`).
    pub winddown_active: bool,
    /// `armed` or `running` (`X-hypodj-winddown`). Absent on an old daemon.
    pub winddown_phase: Option<String>,
    /// `album`, `track`, or `deadline` (`X-hypodj-winddown-when`).
    pub winddown_when: Option<String>,
    /// Seconds until a deadline wind-down fires (`X-hypodj-winddown-remaining`).
    pub winddown_remaining: Option<u64>,
    /// Seconds until the scheduled wake alarm (`X-hypodj-wake-remaining`).
    pub wake_remaining: Option<u64>,
    /// The wake alarm as a unix epoch second (`X-hypodj-wake-at`).
    pub wake_at: Option<u64>,
}

impl ArmedFeatures {
    /// `true` if any feature is armed - the render gate.
    pub fn any(&self) -> bool {
        self.sleep_remaining.is_some()
            || self.winddown_active
            || self.winddown_phase.is_some()
            || self.wake_remaining.is_some()
    }

    fn parse(status: &[(String, String)]) -> Self {
        let num = |k: &str| find(status, k).and_then(|v| v.parse::<u64>().ok());
        ArmedFeatures {
            sleep_remaining: num("X-hypodj-sleep-remaining"),
            winddown_active: find(status, "X-hypodj-winddown-active").is_some()
                || find(status, hypodj_dsl::WINDDOWN_KEY).is_some(),
            winddown_phase: find(status, hypodj_dsl::WINDDOWN_KEY).map(str::to_string),
            winddown_when: find(status, hypodj_dsl::WINDDOWN_WHEN_KEY).map(str::to_string),
            winddown_remaining: num("X-hypodj-winddown-remaining"),
            wake_remaining: num("X-hypodj-wake-remaining"),
            wake_at: num("X-hypodj-wake-at"),
        }
    }
}

/// The armed continuation station, parsed from the daemon's `X-hypodj-continuation`
/// pairs. `Some(station)` ONLY when the toggle pair reads `on` AND a non-empty station
/// accompanies it - a torn/half snapshot (toggle without a station, or vice versa)
/// yields `None`, never a guessed station.
fn parse_continuation(status: &[(String, String)]) -> Option<String> {
    if find(status, "X-hypodj-continuation") != Some("on") {
        return None;
    }
    match find(status, "X-hypodj-continuation-station") {
        Some(s) if !s.trim().is_empty() => Some(s.to_string()),
        _ => None,
    }
}

/// The FIRST value for `key` in a flat pair list. Public because every client that
/// reads an MPD frame needs exactly this and nothing more - a second copy in another
/// crate is a second place a key name can drift.
pub fn find<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    pairs
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

pub fn now_playing(status: &[(String, String)], current: &[(String, String)]) -> NowPlaying {
    NowPlaying {
        state: find(status, "state").map(str::to_string),
        volume: find(status, "volume").and_then(|v| v.parse::<i32>().ok()),
        playlistlength: find(status, "playlistlength").and_then(|v| v.parse().ok()),
        song: find(status, "song").and_then(|v| v.parse().ok()),
        duration: find(status, "duration").and_then(|v| v.parse().ok()),
        elapsed: find(status, "elapsed")
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|e| e.is_finite() && *e >= 0.0),
        buffering: Buffering::parse(status),
        title: find(current, "Title").map(str::to_string),
        name: find(current, "Name").map(str::to_string),
        artist: find(current, "Artist").map(str::to_string),
        album: find(current, "Album").map(str::to_string),
        album_uri: find(current, "X-AlbumUri").map(str::to_string),
        artist_uri: find(current, "X-ArtistUri").map(str::to_string),
        file: find(current, "file").map(str::to_string),
        starred: find(current, "X-Starred").is_some(),
        cover: find(current, "X-CoverArt").map(str::to_string),
        match_uri: find(current, "X-MatchUri").map(str::to_string),
        armed: ArmedFeatures::parse(status),
        field: FieldState::parse(status),
        hint: AmbientHint::parse(status),
        continuation: parse_continuation(status),
        store: find(status, "X-Store").map(str::to_string),
        server: find(status, "X-Server").map(str::to_string),
        error: find(status, "error").map(str::to_string),
        // Absent pair -> None, never a fabricated zero: the daemon emits these only
        // when the server actually has a record.
        plays: find(current, "X-Plays").and_then(|v| v.parse().ok()),
        last_played_days: find(current, "X-LastPlayed").and_then(|v| v.parse().ok()),
        modes: PlaybackModes::parse(status),
    }
}

/// The daemon's `X-Server` word as a listener reads it, plus whether it is a
/// problem (drawn louder). Short on purpose: it has to fit beside the tab row on an
/// 80-column terminal. An unrecognised word is shown as-is rather than hidden.
pub fn server_words(label: &str) -> (String, bool) {
    match label {
        "online" => ("server online".to_string(), false),
        "unreachable" => ("server unreachable".to_string(), true),
        "no-network" => ("no network".to_string(), true),
        "error" => ("server error".to_string(), true),
        "unknown" => ("checking server".to_string(), false),
        other => (format!("server {other}"), true),
    }
}

/// The offline-store line as a COMPACT badge: the daemon's sentence minus the SIZE
/// clause. So a healthy mirror reads `318 of 347 songs`, a held one
/// `318 of 347 songs, paused while streaming`, and a finished one `all 347 songs` -
/// while the bytes-against-budget figures, which only matter when he is actually
/// asking, stay in the full `dj status` line.
///
/// Subtractive on purpose. The old version kept an ALLOWLIST of clause shapes
/// ("waiting", "deferred", "given up"), so rewording any of them - or adding a fourth
/// reason the store is held - silently dropped it from the one surface that is always
/// on screen. Dropping the single clause that is known to be noise instead means a new
/// clause arrives in the badge by default, which is the safe direction: a badge that
/// says too much is read, a badge that quietly omits the reason is trusted and wrong.
///
/// Positional, not a pattern match on "GiB". The size clause is ALWAYS the second one:
/// the daemon builds the head as a count clause followed by an optional size clause and
/// only then appends its reasons. Filtering every clause containing "GiB" was the same
/// allowlist mistake in negative: it dropped whatever a later clause said in bytes, and
/// the moment the shortfall clause learned to say how much music is waiting, the one
/// number worth reading vanished from the always-on-screen surface. Only the size clause
/// is noise; a reason that happens to quantify itself is not.
///
/// `None` when there is no store line at all.
pub fn store_badge(line: &str) -> Option<String> {
    let kept: Vec<&str> = line
        .split(", ")
        .map(str::trim)
        .enumerate()
        .filter(|(i, p)| !p.is_empty() && !(*i == 1 && p.contains("GiB")))
        .map(|(_, p)| p)
        .collect();
    if kept.is_empty() {
        return None;
    }
    Some(kept.join(", "))
}

/// The store line as a SHORT badge for a bar too narrow for [`store_badge`]: the
/// headline clause, plus `(held)` when the daemon gave any reason at all.
///
/// The narrow terminal used to drop the badge entirely, which is the one outcome that
/// misleads: a mirror held for days and a mirror finished last week both rendered as an
/// empty bar. This keeps the count and the single bit that matters - is something
/// stopping it - and defers the reason itself to `dj status`, which always carries the
/// full sentence.
///
/// Derived from the same split as [`store_badge`], so "there is a reason" here can
/// never disagree with the reason shown there.
pub fn store_badge_short(line: &str) -> Option<String> {
    let full = store_badge(line)?;
    let mut clauses = full.split(", ");
    let head = clauses.next()?.to_string();
    Some(if clauses.next().is_some() {
        format!("{head} (held)")
    } else {
        head
    })
}

/// The store line at a GLANCE, for the always-on footer: `395/404` while the mirror
/// fills, `395/404 held` when something is stopping it, and NOTHING once every song is
/// on disk. The footer is looked at all day; the breakdown (`+ 24 more on disk`, what is
/// still coming, the progress strip, the reason) only matters when he asks, and
/// `dj status` always carries it.
///
/// A head this does not recognise falls back to [`store_badge_short`] rather than to
/// silence: a new shape of line arriving verbatim is the safe direction.
pub fn store_badge_glance(line: &str) -> Option<String> {
    let short = store_badge_short(line)?;
    let held = short.ends_with(" (held)");
    let head = short.trim_end_matches(" (held)");
    let nums: Vec<&str> = head.split(|c: char| !c.is_ascii_digit()).filter(|t| !t.is_empty()).collect();
    // A finished mirror says nothing, whatever follows: on a finished mirror the extra
    // clauses are bookkeeping (songs the size budget left out), not something stopping
    // it, and reading them as `held` told him a full mirror was stuck.
    if head.starts_with("all ") {
        return None;
    }
    let tail = if held { " held" } else { "" };
    match (head.split_once(" of "), nums.as_slice()) {
        (Some((have, _)), [_, total, ..]) if have.chars().all(|c| c.is_ascii_digit()) => {
            Some(format!("{have}/{total}{tail}"))
        }
        _ => Some(short),
    }
}

/// Format a `secs` remaining as a compact human-readable string: `Hh MMm`, `MMm`,
/// or `Ss`. Used by both clients so the armed-feature render reads consistently.
pub fn fmt_remaining(secs: u64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h}h {m:02}m")
    } else if m > 0 {
        format!("{m}m")
    } else {
        format!("{s}s")
    }
}

/// One entry in the queue parsed from a `playlistinfo` block. `pos` is the 0-based
/// MPD `Pos` (fall back to the block index if absent).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueItem {
    pub pos: usize,
    pub title: String,
    pub artist: Option<String>,
    /// The row's uri from the block `file` key (`song/<id>` for a library track,
    /// an `http(s)://...` URL for a raw stream). Needed to favorite the SELECTED
    /// row (`playlistadd Starred <uri>`); a stream has no star surface.
    pub uri: Option<String>,
    /// The album browse uri (`album/<id>`) from the non-standard `X-AlbumUri` pair
    /// the daemon emits per library song, so the TUI can group the queue by album
    /// for the browse queue markers. `None` for a raw stream (no album).
    pub album_uri: Option<String>,
    /// The artist browse uri (`artist/<id>`) from the non-standard `X-ArtistUri`
    /// pair, so "go to artist" can navigate rather than search by name.
    pub artist_uri: Option<String>,
    /// EVERY OTHER PAIR the daemon sent for this row, in wire order, minus the ones
    /// already structured above.
    ///
    /// The daemon emits far more per song than this struct models - rating, composer,
    /// size, format, when it was added, the cover reference - and all of it was parsed
    /// and dropped on the floor. Keeping it lets the detail card render from what
    /// already arrived rather than asking again, and a pair the daemon learns to send
    /// tomorrow appears with no change on this side.
    ///
    /// Bounded and small: a handful of short strings per row, on a queue already
    /// holding a title and an artist for each one.
    pub details: Vec<(String, String)>,
}

/// Parse the flat `playlistinfo` pair list into structured queue items. Each entry
/// begins at a `file` key; group by that boundary and pull Pos/Title/Artist.
pub fn parse_queue(pairs: &[(String, String)]) -> Vec<QueueItem> {
    group_blocks_on(pairs, "file")
        .iter()
        .enumerate()
        .map(|(i, b)| QueueItem {
            pos: find(b, "Pos")
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(i),
            title: find(b, "Title").unwrap_or("(unknown)").to_string(),
            artist: find(b, "Artist").map(str::to_string),
            uri: find(b, "file").map(str::to_string),
            album_uri: find(b, "X-AlbumUri").map(str::to_string),
            artist_uri: find(b, "X-ArtistUri").map(str::to_string),
            // Everything not already promoted to a field above. Filtered rather than
            // cloned wholesale, so the card cannot show the same fact twice.
            details: b
                .iter()
                .filter(|(k, _)| {
                    !matches!(
                        k.as_str(),
                        "file" | "Pos" | "Id" | "Title" | "Artist" | "X-AlbumUri" | "X-ArtistUri"
                    )
                })
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        })
        .collect()
}

/// Split a flat pair list into records, each beginning at the `start` key. The MPD
/// wire carries no record separator; the first key of a record IS the separator.
/// `file` for a song list, `jid` for the journal.
pub fn group_blocks_on(pairs: &[(String, String)], start: &str) -> Vec<Vec<(String, String)>> {
    let mut blocks: Vec<Vec<(String, String)>> = Vec::new();
    for (k, v) in pairs {
        if k == start {
            blocks.push(Vec::new());
        }
        if let Some(cur) = blocks.last_mut() {
            cur.push((k.clone(), v.clone()));
        }
    }
    blocks
}

/// One plan the daemon is holding, from `plan list`. `what` is absent on a daemon
/// older than the pair; `next_fire` is set for a deadline plan only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldPlan {
    pub id: u64,
    pub origin: String,
    pub what: Option<String>,
    pub when: String,
    pub next_fire: Option<u64>,
}

impl HeldPlan {
    /// A daemon feature (sleep, wind-down, wake) that `status` already reports in
    /// its own words; saying it again from the plan list would say it twice.
    pub fn is_feature(&self) -> bool {
        matches!(self.origin.as_str(), "sleep" | "winddown" | "wake")
    }

    /// `stop playback in 39 min` / `stop playback after the current album ends`: the
    /// hold in words, with a deadline counted down from `now_unix` rather than the
    /// span it was armed with.
    pub fn sentence(&self, now_unix: u64) -> String {
        let when = match self.next_fire {
            Some(at) if at >= now_unix => {
                let left = at - now_unix;
                if left >= 3600 {
                    format!("in {}h {:02}m", left / 3600, (left % 3600) / 60)
                } else if left >= 60 {
                    format!("in {} min", left.div_ceil(60))
                } else {
                    format!("in {left}s")
                }
            }
            _ => self.when.clone(),
        };
        match &self.what {
            Some(w) => format!("{w} {when}"),
            None => format!("a plan, {when}"),
        }
    }
}

/// Parse a `plan list` response. A record starts at `plan_id`; one with an id that
/// does not parse is dropped.
pub fn parse_plan_list(pairs: &[(String, String)]) -> Vec<HeldPlan> {
    group_blocks_on(pairs, "plan_id")
        .iter()
        .filter_map(|b| {
            Some(HeldPlan {
                id: find(b, "plan_id")?.parse().ok()?,
                origin: find(b, "origin").unwrap_or("").to_string(),
                what: find(b, "what").map(str::to_string),
                when: find(b, "when").unwrap_or("").to_string(),
                next_fire: find(b, "next_fire").and_then(|v| v.parse().ok()),
            })
        })
        .collect()
}

/// One `journal` entry as the daemon reported it, newest first on the wire.
///
/// `did` is the daemon's own `PlanOutcome::render()`. It is the ONLY string any
/// surface may show as what happened - never a DSL echo (which is a partial,
/// non-injective renderer and not an inverse of the parser) and never a caller's
/// claim about its own action.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JournalEntry {
    pub id: u64,
    pub age_s: u64,
    /// Who armed the plan: `mpd` for a hand-typed one, `mcp:sess-<hex>` for an
    /// agent, a feature name for a daemon singleton.
    pub origin: String,
    pub act: String,
    pub did: String,
    /// The daemon's own one-line rendering of WHY it happened (`jwhy`): only what it
    /// witnessed - the ask and its reader, the trigger, the evidence consulted. Empty
    /// from a daemon that records no reasons.
    pub why: String,
    /// The parts of `why`, for a surface that lays them out.
    pub cause: String,
    pub ask: Option<String>,
    pub via: Option<String>,
    /// True when `ask`/`via` are a client's claim the daemon did not witness.
    pub ask_claimed: bool,
    pub evidence: Vec<String>,
    /// Computed by the daemon against the LIVE world at read time, so a surface
    /// that offers "u to undo" is only ever offering one that would be accepted.
    pub undoable: bool,
}

impl JournalEntry {
    /// True when this entry was caused by an agent (any session), which is what a
    /// badge means by "agent". Derived from the origin string alone.
    pub fn from_agent(&self) -> bool {
        self.origin.starts_with("mcp:")
    }
}

/// Parse a `journal` response. A record starts at `jid`; a record with a missing or
/// unparseable id is DROPPED rather than defaulted, because a defaulted id is what
/// `undo <jid>` would then aim at.
pub fn parse_journal(pairs: &[(String, String)]) -> Vec<JournalEntry> {
    group_blocks_on(pairs, "jid")
        .iter()
        .filter_map(|b| {
            Some(JournalEntry {
                id: find(b, "jid")?.parse().ok()?,
                age_s: find(b, "jage").and_then(|v| v.parse().ok()).unwrap_or(0),
                origin: find(b, "jorigin").unwrap_or("").to_string(),
                act: find(b, "jact").unwrap_or("").to_string(),
                did: find(b, "jdid").unwrap_or("").to_string(),
                why: find(b, "jwhy").unwrap_or("").to_string(),
                cause: find(b, "jcause").unwrap_or("").to_string(),
                ask: find(b, "jask").map(str::to_string),
                via: find(b, "jvia").map(str::to_string),
                ask_claimed: find(b, "jaskclaimed") == Some("1"),
                evidence: b.iter().filter(|(k, _)| k == "jevidence").map(|(_, v)| v.clone()).collect(),
                undoable: find(b, "jundoable") == Some("1"),
            })
        })
        .collect()
}

/// Who caused a journal entry, from the origin string alone.
///
/// An agent session is named as one; every other origin is shown VERBATIM rather
/// than translated into "you", because `mpd`, `sleep` and `winddown` are three
/// different things and guessing which of them was a human is exactly the drift
/// this surface exists to remove.
pub fn journal_who(e: &JournalEntry) -> String {
    match e.origin.strip_prefix("mcp:") {
        Some(sess) => format!("agent {sess}"),
        None if e.origin.trim().is_empty() => "(no origin)".to_string(),
        None => e.origin.clone(),
    }
}

/// The journal as listing rows, newest first, one line per entry.
///
/// Exactly ONE row is marked retractable, and it is the newest whose `undoable` is
/// live: the ring is a stack, so `undo` takes the top and refuses anything under it.
/// A listing that offered the mark on four rows would be advertising three refusals.
/// `mark` is the suffix the caller's own surface uses to say how ("<- dj undo",
/// "<- u").
pub fn journal_lines(entries: &[JournalEntry], mark: &str) -> Vec<String> {
    let top = entries.iter().position(|e| e.undoable);
    entries
        .iter()
        .enumerate()
        .map(|(i, e)| {
            let suffix = if Some(i) == top { mark } else { "" };
            format!(
                "[{:>3}] {:>5}  {:<22}  {}{}",
                e.id,
                fmt_remaining(e.age_s),
                journal_who(e),
                e.did,
                suffix
            )
        })
        .collect()
}

/// One journal entry's reason laid out for reading, one line per part: what it did,
/// why (the cause), his words and their reader, then each piece of evidence. The
/// daemon's words only - nothing here is composed client-side beyond the labels -
/// and an absent part is SAID ("no words of yours were witnessed"), because a
/// reason with a silent hole reads as a complete one.
pub fn why_lines(e: &JournalEntry) -> Vec<String> {
    let mut out = vec![format!("[{}] {} ({} ago, {})", e.id, e.did, fmt_remaining(e.age_s), journal_who(e))];
    if e.cause.is_empty() && e.why.is_empty() {
        out.push("  why: this daemon records no reasons".to_string());
        return out;
    }
    out.push(format!("  why: {}", if e.cause.is_empty() { &e.why } else { &e.cause }));
    // His words (and a client's translator name) are outside text: quoted by the
    // one display rule so they cannot close their quote and forge a reader.
    let q = hypodj_dsl::quote_display;
    match (&e.ask, &e.via, e.ask_claimed) {
        (Some(a), Some(v), true) => out.push(format!(
            "  the client says you asked: {} (read by {}, not witnessed by the daemon)",
            q(a),
            q(v)
        )),
        (Some(a), None, true) => {
            out.push(format!("  the client says you asked: {} (not witnessed by the daemon)", q(a)))
        }
        (Some(a), Some(v), false) => out.push(format!("  you asked: {} (read by {v})", q(a))),
        (Some(a), None, false) => out.push(format!("  you asked: {}", q(a))),
        _ => out.push("  you asked: no words of yours were witnessed for this".to_string()),
    }
    if e.evidence.is_empty() {
        out.push("  evidence: none recorded".to_string());
    }
    for ev in &e.evidence {
        out.push(format!("  evidence: {ev}"));
    }
    out
}

/// The one-line footer badge for the retraction currently on offer, or `None` when
/// there is none. Drawn from the daemon's own `did` and its own live undoability, so
/// no surface can offer an undo that would be refused, and nothing an agent said
/// reaches a character of it.
pub fn undo_badge(entries: &[JournalEntry], key: char) -> Option<String> {
    let e = entries.iter().find(|e| e.undoable)?;
    let who = if e.from_agent() {
        "agent"
    } else {
        e.origin.as_str()
    };
    let who = if who.trim().is_empty() { "" } else { who };
    let lead = if who.is_empty() {
        String::new()
    } else {
        format!("{who} ")
    };
    Some(format!(
        "{lead}{} - {key} to undo ({})",
        e.did,
        fmt_remaining(e.age_s)
    ))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_plan_list_parses_into_held_sentences() {
        let pairs: Vec<(String, String)> = [
            ("plan_id", "1"), ("origin", "mpd"), ("when", "in 40m"), ("next_fire", "10000"), ("what", "stop playback"),
            ("plan_id", "2"), ("origin", "mpd"), ("when", "after the current album ends"),
            ("plan_id", "3"), ("origin", "sleep"), ("when", "in 30m"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let plans = parse_plan_list(&pairs);
        assert_eq!(plans.len(), 3);
        assert_eq!(plans[0].sentence(10000 - 39 * 60 - 1), "stop playback in 40 min");
        assert_eq!(plans[0].sentence(9990), "stop playback in 10s");
        assert_eq!(plans[1].sentence(0), "a plan, after the current album ends", "an older daemon sends no what");
        assert!(plans[2].is_feature() && !plans[0].is_feature());
    }

    use super::*;

    fn p(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn server_reachability_is_parsed_and_worded() {
        let np = now_playing(&p(&[("X-Server", "no-network")]), &[]);
        assert_eq!(np.buffering, None);
        assert_eq!(np.server.as_deref(), Some("no-network"));
        assert_eq!(server_words("online"), ("server online".to_string(), false));
        assert_eq!(server_words("unreachable").0, "server unreachable");
        assert!(server_words("no-network").1);
        assert_eq!(now_playing(&[], &[]).server, None);
    }

    #[test]
    fn buffering_is_read_off_status_and_replaces_playing() {
        let read = |extra: &[(&str, &str)]| {
            let mut v = vec![("state", "play"), ("elapsed", "0.000")];
            v.extend_from_slice(extra);
            now_playing(&p(&v), &[])
        };
        let words = |np: &NowPlaying| np.state_words().unwrap();
        // An older daemon, or a track that plays.
        let np = read(&[]);
        assert_eq!((np.buffering, words(&np).as_str()), (None, "playing"));
        let np = read(&[("X-Buffering", "0")]);
        assert_eq!((np.buffering, words(&np).as_str()), (None, "playing"));
        // Connecting: nothing to measure yet.
        let np = read(&[("X-Buffering", "1")]);
        assert_eq!((np.buffering, words(&np).as_str()), (Some(Buffering { pct: None }), "buffering"));
        let np = read(&[("X-Buffering", "1"), ("X-BufferingPct", "43")]);
        assert_eq!((np.buffering, words(&np).as_str()), (Some(Buffering { pct: Some(43) }), "buffering 43%"));
        // A torn percentage is dropped, never shown.
        for bad in ["", "abc", "101", "-1"] {
            assert_eq!(read(&[("X-Buffering", "1"), ("X-BufferingPct", bad)]).buffering, Some(Buffering { pct: None }));
        }
        // Only a playing deck waits.
        let paused = now_playing(&p(&[("state", "pause"), ("X-Buffering", "1")]), &[]);
        assert_eq!(words(&paused), "paused");
        assert_eq!(now_playing(&[], &[]).state_words(), None);
    }

    #[test]
    fn nowplaying_parses_elapsed_and_rejects_garbage() {
        let np = now_playing(&p(&[("state", "play"), ("elapsed", "83.500")]), &[]);
        assert_eq!(np.elapsed, Some(83.5));
        for bad in ["nan", "inf", "-1.0", "x"] {
            let np = now_playing(&p(&[("elapsed", bad)]), &[]);
            assert_eq!(np.elapsed, None, "{bad}");
        }
    }

    #[test]
    fn nowplaying_playing() {
        // Canned status WITHOUT elapsed (an older daemon never emits it).
        let status = p(&[
            ("volume", "70"),
            ("playlistlength", "12"),
            ("state", "play"),
            ("song", "2"),
            ("duration", "215.000"),
        ]);
        let current = p(&[
            ("file", "song/42"),
            ("Title", "Blue in Green"),
            ("Artist", "Miles Davis"),
            ("Album", "Kind of Blue"),
            ("Pos", "2"),
            ("Id", "42"),
        ]);
        let np = now_playing(&status, &current);
        assert_eq!(np.state.as_deref(), Some("play"));
        assert_eq!(np.volume, Some(70));
        assert_eq!(np.playlistlength, Some(12));
        assert_eq!(np.song, Some(2));
        assert_eq!(np.duration, Some(215.0));
        assert_eq!(np.elapsed, None);
        assert_eq!(np.title.as_deref(), Some("Blue in Green"));
        assert_eq!(np.artist.as_deref(), Some("Miles Davis"));
        assert_eq!(np.album.as_deref(), Some("Kind of Blue"));
        assert_eq!(np.file.as_deref(), Some("song/42"));
        // No armed X- pairs -> nothing armed.
        assert!(!np.armed.any());
        // No X-Starred pair -> not a favorite.
        assert!(!np.starred);
    }

    #[test]
    fn nowplaying_parses_stream_name_pair() {
        // A raw stream renders with `Name` (station/show) alongside `Title` (real MPD
        // radio convention). The client must parse `Name` into `np.name` so the dj-gui
        // can show the station name instead of the bare URL (task lq54isr).
        let status = p(&[("state", "play"), ("playlistlength", "1"), ("song", "0")]);
        let current = p(&[
            ("file", "https://stream-mixtape-geo.ntslive.net/mixtape5"),
            ("Title", "https://stream-mixtape-geo.ntslive.net/mixtape5"),
            ("Name", "4 To The Floor"),
            (
                "X-CoverArt",
                "https://media.ntslive.co.uk/resize/400x400/ftf.jpeg",
            ),
            ("Pos", "0"),
            ("Id", "1"),
        ]);
        let np = now_playing(&status, &current);
        assert_eq!(
            np.name.as_deref(),
            Some("4 To The Floor"),
            "the station Name is parsed"
        );
        assert_eq!(
            np.cover.as_deref(),
            Some("https://media.ntslive.co.uk/resize/400x400/ftf.jpeg"),
            "the stream cover still parses alongside Name"
        );
        // A library song (no Name pair) leaves np.name None.
        let lib = now_playing(&status, &p(&[("file", "song/1"), ("Title", "T")]));
        assert!(lib.name.is_none(), "a library song carries no station Name");
    }

    #[test]
    fn nowplaying_parses_the_servers_play_history_and_never_invents_it() {
        // The daemon emits these ONLY when the server has a record, so an absent pair
        // must stay `None` here rather than becoming a zero. "Never played" and
        // "played zero times just now" are different claims, and an old daemon that
        // sends neither must not be reported as a library nobody has ever listened to.
        let current = p(&[
            ("file", "song/42"),
            ("Title", "Blue in Green"),
            ("X-Plays", "23"),
            ("X-LastPlayed", "3"),
        ]);
        let np = now_playing(&[], &current);
        assert_eq!(np.plays, Some(23));
        assert_eq!(
            np.last_played_days,
            Some(3),
            "whole days, rendered daemon-side"
        );

        let bare = now_playing(&[], &p(&[("file", "song/42"), ("Title", "T")]));
        assert_eq!(bare.plays, None, "an absent pair is NOT zero plays");
        assert_eq!(bare.last_played_days, None);

        // Independently optional, and a malformed value degrades to None rather than
        // to a fabricated number.
        let partial = now_playing(&[], &p(&[("file", "song/42"), ("X-Plays", "1")]));
        assert_eq!((partial.plays, partial.last_played_days), (Some(1), None));
        let junk = now_playing(&[], &p(&[("X-Plays", "lots"), ("X-LastPlayed", "-4")]));
        assert_eq!((junk.plays, junk.last_played_days), (None, None));
    }

    #[test]
    fn nowplaying_parses_x_starred_coexisting_with_armed() {
        // A starred current track WHILE a sleep timer is armed: the two X- sources
        // (currentsong X-Starred + status X-hypodj-*) must parse independently.
        let status = p(&[("state", "play"), ("X-hypodj-sleep-remaining", "600")]);
        let current = p(&[
            ("file", "song/42"),
            ("Title", "Blue in Green"),
            ("X-Starred", "1"),
        ]);
        let np = now_playing(&status, &current);
        assert!(np.starred);
        assert!(np.armed.any());
        assert_eq!(np.armed.sleep_remaining, Some(600));
        // Absent pair -> not starred, armed untouched.
        let np2 = now_playing(&status, &p(&[("file", "song/7"), ("Title", "X")]));
        assert!(!np2.starred);
        assert!(np2.armed.any());
    }

    #[test]
    fn nowplaying_parses_x_coverart() {
        // A recognized stream cover surfaces as the currentsong X-CoverArt pair
        // (task kmrhj8m); its absence leaves cover None.
        let status = p(&[("state", "play")]);
        let current = p(&[
            ("file", "https://stream.example/live"),
            ("Title", "Some Artist - Some Track"),
            ("X-CoverArt", "https://is1.example/hq.jpg"),
        ]);
        let np = now_playing(&status, &current);
        assert_eq!(np.cover.as_deref(), Some("https://is1.example/hq.jpg"));
        // Absent pair -> no cover (a library song or a coverless stream).
        let np2 = now_playing(&status, &p(&[("file", "song/7"), ("Title", "X")]));
        assert_eq!(np2.cover, None);
    }

    #[test]
    fn store_badge_glance_is_a_ratio_or_nothing() {
        let line = "395 of 404 songs + 24 more on disk - 9 still coming [xx], 12.1 of 20 GiB, waiting for wifi";
        assert_eq!(store_badge_glance(line).as_deref(), Some("395/404 held"));
        assert_eq!(store_badge_glance("318 of 347 songs, 3 of 9 GiB").as_deref(), Some("318/347"));
        assert_eq!(store_badge_glance("all 347 songs, 9 of 9 GiB"), None);
        assert_eq!(store_badge_glance("all 347 songs, 9 of 9 GiB, paused"), None);
        // The live line on the dev workstation, 2026-12-05: complete, budget-capped, not held.
        assert_eq!(store_badge_glance("all 410 songs + 8 more on disk, 15.8 GiB, 353 songs left out"), None);
        assert_eq!(store_badge_glance("syncing soon").as_deref(), Some("syncing soon"));
        assert_eq!(store_badge_glance(""), None);
    }

    #[test]
    fn nowplaying_parses_x_match_uri() {
        // A recognized stream that matched the library surfaces its counterpart as
        // X-MatchUri (task g96g064 phase 2), while `file` stays the stream url.
        let status = p(&[("state", "play")]);
        let current = p(&[
            ("file", "https://stream.example/live"),
            ("Title", "Some Track"),
            ("X-MatchUri", "song/s7"),
        ]);
        let np = now_playing(&status, &current);
        assert_eq!(np.match_uri.as_deref(), Some("song/s7"));
        assert_eq!(np.file.as_deref(), Some("https://stream.example/live"));
        // Absent pair -> no match uri (an unmatched stream or a library song).
        let np2 = now_playing(&status, &p(&[("file", "song/7"), ("Title", "X")]));
        assert_eq!(np2.match_uri, None);
    }

    #[test]
    fn nowplaying_parses_continuation_only_when_armed() {
        // Armed: on + a station name -> Some(station).
        let status = p(&[
            ("state", "stop"),
            ("X-hypodj-continuation", "on"),
            ("X-hypodj-continuation-station", "NTS 1"),
        ]);
        let np = now_playing(&status, &[]);
        assert_eq!(np.continuation.as_deref(), Some("NTS 1"));
        // No continuation pairs -> None (lean status, render nothing).
        let np = now_playing(&p(&[("state", "stop")]), &[]);
        assert_eq!(np.continuation, None);
        // Torn snapshot (toggle without a station) -> None, never a guess.
        let np = now_playing(&p(&[("X-hypodj-continuation", "on")]), &[]);
        assert_eq!(np.continuation, None);
        // A station name without an `on` toggle -> None.
        let np = now_playing(&p(&[("X-hypodj-continuation-station", "NTS 1")]), &[]);
        assert_eq!(np.continuation, None);
    }

    #[test]
    fn nowplaying_parses_armed_feature_pairs() {
        let status = p(&[
            ("volume", "70"),
            ("state", "play"),
            ("X-hypodj-sleep-remaining", "720"),
            ("X-hypodj-winddown-active", "1"),
            ("X-hypodj-wake-remaining", "25200"),
            ("X-hypodj-wake-at", "1750000000"),
        ]);
        let np = now_playing(&status, &[]);
        assert!(np.armed.any());
        assert_eq!(np.armed.sleep_remaining, Some(720));
        assert!(np.armed.winddown_active);
        assert_eq!(np.armed.winddown_remaining, None);
        assert_eq!(np.armed.wake_remaining, Some(25200));
        assert_eq!(np.armed.wake_at, Some(1750000000));
    }

    #[test]
    fn armed_absent_when_no_pairs() {
        let np = now_playing(&p(&[("state", "play")]), &[]);
        assert_eq!(np.armed, ArmedFeatures::default());
    }

    #[test]
    fn nowplaying_parses_field_pull_pairs() {
        let status = p(&[
            ("state", "play"),
            ("X-hypodj-field-count", "2"),
            ("X-hypodj-field-0-label", "calmer"),
            ("X-hypodj-field-0-strength", "58"),
            ("X-hypodj-field-0-age", "3"),
            ("X-hypodj-field-1-label", "warmer"),
            ("X-hypodj-field-1-strength", "41"),
            ("X-hypodj-field-1-age", "1"),
        ]);
        let np = now_playing(&status, &[]);
        assert!(np.field.active());
        assert_eq!(np.field.pulls.len(), 2);
        assert_eq!(
            np.field.pulls[0],
            FieldPull {
                label: "calmer".into(),
                strength: 58,
                age_mins: 3
            }
        );
        assert_eq!(
            np.field.pulls[1],
            FieldPull {
                label: "warmer".into(),
                strength: 41,
                age_mins: 1
            }
        );
    }

    #[test]
    fn field_absent_when_no_pairs() {
        let np = now_playing(&p(&[("state", "play")]), &[]);
        assert!(!np.field.active());
        assert_eq!(np.field, FieldState::default());
    }

    #[test]
    fn field_skips_torn_index_missing_key() {
        // A count of 2 but the second pull's strength pair is missing (a torn
        // snapshot): the incomplete index is skipped, never a garbage pull.
        let status = p(&[
            ("X-hypodj-field-count", "2"),
            ("X-hypodj-field-0-label", "calmer"),
            ("X-hypodj-field-0-strength", "58"),
            ("X-hypodj-field-0-age", "3"),
            ("X-hypodj-field-1-label", "warmer"),
            ("X-hypodj-field-1-age", "1"),
        ]);
        let np = now_playing(&status, &[]);
        assert_eq!(np.field.pulls.len(), 1);
        assert_eq!(np.field.pulls[0].label, "calmer");
    }

    #[test]
    fn nowplaying_parses_just_finished_hint() {
        let status = p(&[
            ("state", "stop"),
            ("X-hypodj-hint-kind", "just-finished"),
            ("X-hypodj-hint-title", "303 (Ninajirachi Remix)"),
        ]);
        let np = now_playing(&status, &[]);
        let hint = np.hint.expect("a just-finished hint");
        assert_eq!(hint.kind, HintKind::JustFinished);
        assert_eq!(hint.title, "303 (Ninajirachi Remix)");
        assert_eq!(hint.phrase(), "just finished 303 (Ninajirachi Remix)");
    }

    #[test]
    fn nowplaying_parses_up_next_hint() {
        let status = p(&[
            ("X-hypodj-hint-kind", "up-next"),
            ("X-hypodj-hint-title", "Blue in Green"),
        ]);
        let hint = now_playing(&status, &[]).hint.expect("an up-next hint");
        assert_eq!(hint.kind, HintKind::UpNext);
        assert_eq!(hint.phrase(), "up next Blue in Green");
    }

    #[test]
    fn hint_absent_when_no_pairs() {
        // A lean status (no hint pairs) leaves the hint None - the clients draw nothing.
        let np = now_playing(&p(&[("state", "play")]), &[]);
        assert_eq!(np.hint, None);
    }

    #[test]
    fn hint_skips_torn_snapshot_missing_title() {
        // A kind pair present but the title pair missing (a torn snapshot): parse
        // yields None, never a half-guessed hint (mirrors field_skips_torn_index).
        let status = p(&[("X-hypodj-hint-kind", "just-finished")]);
        assert_eq!(now_playing(&status, &[]).hint, None);
    }

    #[test]
    fn hint_rejects_unknown_kind_token() {
        // An unknown/future kind token yields nothing rather than a guess.
        let status = p(&[
            ("X-hypodj-hint-kind", "time-of-day"),
            ("X-hypodj-hint-title", "evening"),
        ]);
        assert_eq!(now_playing(&status, &[]).hint, None);
    }

    #[test]
    fn fmt_remaining_reads_human() {
        assert_eq!(fmt_remaining(45), "45s");
        assert_eq!(fmt_remaining(720), "12m");
        assert_eq!(fmt_remaining(25200), "7h 00m");
    }

    #[test]
    fn nowplaying_stopped_empty_current() {
        let status = p(&[("volume", "50"), ("playlistlength", "3"), ("state", "stop")]);
        let np = now_playing(&status, &[]);
        assert_eq!(np.state.as_deref(), Some("stop"));
        assert_eq!(np.title, None);
    }

    #[test]
    fn nowplaying_unknown_volume() {
        let status = p(&[
            ("volume", "-1"),
            ("playlistlength", "1"),
            ("state", "play"),
            ("song", "0"),
        ]);
        let np = now_playing(&status, &[]);
        assert_eq!(np.volume, Some(-1));
    }

    #[test]
    fn parse_queue_pos_title_artist() {
        let pairs = p(&[
            ("file", "song/1"),
            ("Title", "One"),
            ("Artist", "A"),
            ("Pos", "0"),
            ("Id", "1"),
            ("file", "song/2"),
            ("Title", "Two"),
            ("Pos", "1"),
            ("Id", "2"),
        ]);
        let q = parse_queue(&pairs);
        assert_eq!(q.len(), 2);
        assert_eq!(
            q[0],
            QueueItem {
                pos: 0,
                title: "One".into(),
                artist: Some("A".into()),
                uri: Some("song/1".into()),
                album_uri: None,
                artist_uri: None,
                details: Vec::new(),
            }
        );
        // Second block has no Artist -> None.
        assert_eq!(
            q[1],
            QueueItem {
                pos: 1,
                title: "Two".into(),
                artist: None,
                uri: Some("song/2".into()),
                album_uri: None,
                artist_uri: None,
                details: Vec::new(),
            }
        );
    }

    #[test]
    fn parse_queue_reads_album_uri() {
        // The daemon's non-standard X-AlbumUri pair groups a queued song by album.
        let pairs = p(&[
            ("file", "song/1"),
            ("Title", "One"),
            ("X-AlbumUri", "album/al-9"),
            ("X-ArtistUri", "artist/ar-3"),
            ("Pos", "0"),
            ("Id", "1"),
            // A stream row carries no X-AlbumUri -> None.
            ("file", "http://stream.example/live"),
            ("Title", "Live"),
            ("Pos", "1"),
            ("Id", "2"),
        ]);
        let q = parse_queue(&pairs);
        assert_eq!(q[0].album_uri.as_deref(), Some("album/al-9"));
        assert_eq!(q[1].album_uri, None);
        assert_eq!(q[0].artist_uri.as_deref(), Some("artist/ar-3"));
        assert_eq!(q[1].artist_uri, None);
        // Promoted to a field, so it is not repeated in the detail pairs.
        assert!(!q[0].details.iter().any(|(k, _)| k == "X-ArtistUri"));
    }

    #[test]
    fn now_playing_reads_the_current_songs_album_uri() {
        // The SAME pair `playlistinfo` carries per row: `push_song_tags` emits it on
        // `currentsong` too, and the client simply never read it. `Album` is the album's
        // NAME (a display string); this is the handle a client can navigate with.
        let current = p(&[
            ("file", "song/1"),
            ("Title", "Sweden"),
            ("Album", "Volume Alpha"),
            ("X-AlbumUri", "album/al-9"),
            ("X-ArtistUri", "artist/ar-3"),
        ]);
        let np = now_playing(&[], &current);
        assert_eq!(np.artist_uri.as_deref(), Some("artist/ar-3"));
        assert_eq!(np.album.as_deref(), Some("Volume Alpha"), "still the name");
        assert_eq!(
            np.album_uri.as_deref(),
            Some("album/al-9"),
            "and now the uri"
        );
        // A raw stream carries no album at all -> None, never a guessed one.
        let stream = p(&[("file", "http://stream.example/live"), ("Title", "Live")]);
        assert_eq!(now_playing(&[], &stream).album_uri, None);
        assert_eq!(now_playing(&[], &stream).artist_uri, None);
    }

    #[test]
    fn parse_queue_empty() {
        assert!(parse_queue(&[]).is_empty());
    }

    #[test]
    fn now_playing_carries_the_offline_store_line() {
        // The daemon has emitted `X-Store` on `status` all along and no client read it,
        // so a multi-day starred backfill was invisible from `dj` and `dj-gui` alike -
        // reachable only by opening a socket and typing `store`, which is deliberately
        // not in the `commands` advertisement. This is that wire, and a status without
        // the pair (no store, or no full pass yet) must stay None rather than invent a
        // row of zeros.
        let np = now_playing(
            &p(&[("X-Store", "318 of 347 tracks, 12.1 of 16.0 GiB")]),
            &[],
        );
        assert_eq!(
            np.store.as_deref(),
            Some("318 of 347 tracks, 12.1 of 16.0 GiB")
        );
        assert_eq!(now_playing(&[], &[]).store, None);
    }

    #[test]
    fn the_store_badge_keeps_the_headline_and_every_reason_it_is_held() {
        // The badge is the compact half of the same sentence: the headline count always,
        // plus anything that says the mirror is HELD - because "stuck" and "slow" looking
        // identical is the exact failure the status surface exists to eliminate. The size
        // and budget figures only matter when he is asking, so they stay in `dj status`.
        assert_eq!(
            store_badge("318 of 347 tracks, 12.1 of 16.0 GiB").as_deref(),
            Some("318 of 347 tracks"),
        );
        assert_eq!(
            store_badge("all 347 tracks, 9.8 GiB").as_deref(),
            Some("all 347 tracks"),
        );
        assert_eq!(
            store_badge(
                "318 of 347 tracks, 12.1 of 16.0 GiB, paused while streaming, \
                 3 albums would not fit, 2 tracks failed to download"
            )
            .as_deref(),
            Some(
                "318 of 347 tracks, paused while streaming, 3 albums would not fit, \
                 2 tracks failed to download"
            ),
        );
        // SUBTRACTIVE, so a clause the daemon grows later reaches the badge without a
        // matching edit here - only the size clause is ever dropped.
        assert_eq!(
            store_badge("318 of 347 tracks, 12.1 of 16.0 GiB, some new reason it is held")
                .as_deref(),
            Some("318 of 347 tracks, some new reason it is held"),
        );
        // POSITIONAL, not "contains GiB". A reason that quantifies ITSELF must survive:
        // matching on the unit dropped the shortfall's size and the reserve's shortfall
        // the moment those clauses learned to say how much, which is the single number
        // worth reading on a bar that is always on screen.
        assert_eq!(
            store_badge(
                "318 of 347 songs, 12.1 of 16.0 GiB, stopped - the disk is almost full \
                 (6.8 GiB short), 380 songs (13.9 GiB) would not fit"
            )
            .as_deref(),
            Some(
                "318 of 347 songs, stopped - the disk is almost full (6.8 GiB short), \
                 380 songs (13.9 GiB) would not fit"
            ),
        );
        // And a head with NO size clause (nothing admitted at all) keeps everything.
        assert_eq!(
            store_badge("nothing being mirrored, 0.9 GiB held, 380 songs (13.9 GiB) would not fit")
                .as_deref(),
            Some("nothing being mirrored, 380 songs (13.9 GiB) would not fit"),
        );
        // DEPLOY LAG IS REAL: the running daemon can be several merges behind these
        // clients, so an OLD line must still yield a correct badge - not the reworded
        // one, but every clause of what that daemon actually said. Verbatim from the
        // live daemon on 127.0.0.1:6600 while this was written.
        assert_eq!(
            store_badge("80/360 tracks, 3.5/16.0 GiB, waiting (playback-remote), 4 given up")
                .as_deref(),
            Some("80/360 tracks, waiting (playback-remote), 4 given up"),
        );
        // Total over anything the daemon might say, including nothing.
        assert_eq!(store_badge(""), None);
        assert_eq!(store_badge("starting").as_deref(), Some("starting"));
    }

    #[test]
    fn playback_modes_parse_toggle_and_label() {
        let np = now_playing(
            &p(&[
                ("state", "play"),
                ("random", "1"),
                ("repeat", "0"),
                ("consume", "1"),
            ]),
            &[],
        );
        assert!(np.modes.random && np.modes.consume);
        assert!(!np.modes.repeat && !np.modes.single);
        assert_eq!(np.modes.label().as_deref(), Some("random consume"));
        assert_eq!(np.modes.toggle_command(Mode::Random), "random 0");
        assert_eq!(np.modes.toggle_command(Mode::Single), "single 1");
        // A lean status (no flags) is all off and renders nothing.
        assert_eq!(
            now_playing(&p(&[("state", "stop")]), &[]).modes.label(),
            None
        );
        assert_eq!(Mode::from_word("repeat"), Some(Mode::Repeat));
        assert_eq!(Mode::from_word("shuffle"), None);
    }

    #[test]
    fn a_countdown_is_armed_in_the_same_words_as_the_hold() {
        use crate::spoken::{armed_hold, command_spoken, State};
        let sleep = p(&[("sleep_remaining", "720")]);
        let spoken = command_spoken("sleep", &sleep).unwrap();
        let hold = armed_hold(&ArmedFeatures {
            sleep_remaining: Some(720),
            ..ArmedFeatures::default()
        });
        assert_eq!(spoken.state, State::Armed);
        assert_eq!(hold[0].state, spoken.state);
        assert_eq!(spoken.text(), "sleep in 12m");
        assert!(hold[0].text().contains("sleep in 12m"));
        let none = command_spoken("wake", &p(&[("wake", "none")])).unwrap();
        assert_eq!(none.state, State::Note);
        assert!(armed_hold(&ArmedFeatures::default()).is_empty());
    }

    #[test]
    fn the_journal_parses_newest_first_and_keeps_the_daemons_own_words() {
        let pairs = p(&[
            ("jid", "9"),
            ("jage", "4"),
            ("jorigin", "mcp:sess-aabbccdd"),
            ("jact", "clear"),
            ("jdid", "cleared 7"),
            ("jundoable", "1"),
            ("jid", "8"),
            ("jage", "61"),
            ("jorigin", "mpd"),
            ("jact", "enqueue"),
            ("jdid", "added 3"),
            ("jundoable", "0"),
        ]);
        let js = parse_journal(&pairs);
        assert_eq!(js.len(), 2);
        assert_eq!(js[0].id, 9);
        assert_eq!(js[0].did, "cleared 7");
        assert!(js[0].undoable);
        assert!(js[0].from_agent(), "an mcp: origin is an agent");
        assert_eq!(js[1].origin, "mpd");
        // `jundoable` is 1-or-nothing on the wire, never truthy-ish.
        assert!(!js[1].undoable);
        assert!(!js[1].from_agent(), "a hand-typed plan is not an agent");
    }

    #[test]
    fn a_journal_record_without_a_usable_id_is_dropped_not_defaulted() {
        // A defaulted 0 would make `undo 0` a plausible-looking aim at nothing.
        let pairs = p(&[
            ("jid", "x"),
            ("jdid", "who knows"),
            ("jid", "3"),
            ("jdid", "removed 1"),
        ]);
        let js = parse_journal(&pairs);
        assert_eq!(js.len(), 1);
        assert_eq!(js[0].id, 3);
        // The absent pairs read as empty/false rather than as a phantom claim.
        assert_eq!(js[0].origin, "");
        assert!(!js[0].undoable);
    }

    #[test]
    fn an_empty_journal_is_an_empty_vec() {
        assert!(parse_journal(&[]).is_empty());
        assert!(parse_journal(&p(&[("OK", "")])).is_empty());
    }

    fn jentry(id: u64, age: u64, origin: &str, did: &str, undoable: bool) -> JournalEntry {
        JournalEntry {
            id,
            age_s: age,
            origin: origin.to_string(),
            act: "clear".to_string(),
            did: did.to_string(),
            undoable,
            ..Default::default()
        }
    }

    #[test]
    fn a_journal_record_carries_its_witnessed_reason_and_why_lines_lays_it_out() {
        let pairs = p(&[
            ("jid", "4"),
            ("jage", "30"),
            ("jorigin", "nl:rules"),
            ("jact", "playnow"),
            ("jdid", "playing \"Teardrop\""),
            ("jwhy", "you asked; asked \"play something calmer\" (read by the rules translator); seed: x"),
            ("jcause", "you asked"),
            ("jask", "play something calmer"),
            ("jvia", "the rules translator"),
            ("jevidence", "seed: \"Angel\" by Massive Attack (what was playing when asked)"),
            ("jevidence", "candidates from the server's similar tracks for the seed"),
            ("jundoable", "1"),
            ("jid", "3"),
            ("jdid", "cleared 2"),
            ("jundoable", "0"),
        ]);
        let js = parse_journal(&pairs);
        assert_eq!(js[0].ask.as_deref(), Some("play something calmer"));
        assert_eq!(js[0].evidence.len(), 2, "repeated evidence stays per record, in order");
        assert!(js[1].evidence.is_empty(), "the next record's evidence does not bleed in");
        let lines = why_lines(&js[0]);
        assert!(lines[1].ends_with("why: you asked"), "{lines:?}");
        assert!(lines[2].contains("\"play something calmer\" (read by the rules translator)"), "{lines:?}");
        assert!(lines[3].contains("Massive Attack"), "{lines:?}");
        // An old daemon (no reason pairs) says so instead of an empty reason.
        assert!(why_lines(&js[1])[1].contains("records no reasons"));
        // A cause with no ask says the absence out loud.
        let bare = JournalEntry { cause: "plan 2 fired (in 20m)".into(), ..js[1].clone() };
        let l = why_lines(&bare);
        assert!(l[2].contains("no words of yours were witnessed"), "{l:?}");
        assert_eq!(l[3], "  evidence: none recorded");
        // A claimed ask is labelled as the client's word, never as witnessed.
        let claimed = JournalEntry {
            ask: Some("play something calm".into()),
            via: Some("cli:claude-code".into()),
            ask_claimed: true,
            ..bare
        };
        let l = why_lines(&claimed);
        assert_eq!(
            l[2],
            "  the client says you asked: \"play something calm\" (read by \"cli:claude-code\", not witnessed by the daemon)"
        );
    }

    #[test]
    fn exactly_one_row_is_marked_retractable_because_undo_is_a_stack() {
        let rows = [
            jentry(12, 4, "mcp:sess-3f2a19bc", "cleared 7", true),
            jentry(11, 130, "mpd", "added 3", true),
            jentry(10, 400, "sleep", "faded out", false),
        ];
        let lines = journal_lines(&rows, " <- undo");
        assert_eq!(lines.len(), 3);
        assert_eq!(lines.iter().filter(|l| l.contains("<- undo")).count(), 1);
        assert!(
            lines[0].contains("<- undo"),
            "the NEWEST undoable one: {lines:?}"
        );
        // A stale top hands the mark to the newest one that is not stale.
        let rows = [
            jentry(12, 4, "mcp:sess-1", "cleared 7", false),
            jentry(11, 130, "mpd", "added 3", true),
        ];
        let lines = journal_lines(&rows, " <- undo");
        assert!(!lines[0].contains("<- undo"));
        assert!(lines[1].contains("<- undo"), "{lines:?}");
        // Nothing undoable offers nothing.
        assert!(
            journal_lines(&[jentry(1, 1, "mpd", "x", false)], " <- undo")
                .iter()
                .all(|l| !l.contains("<- undo"))
        );
    }

    #[test]
    fn the_origin_is_never_relabelled_into_a_guess_about_who() {
        assert_eq!(
            journal_who(&jentry(1, 0, "mcp:sess-ab", "x", false)),
            "agent sess-ab"
        );
        // `sleep` is a daemon feature, not "you" - and an absent origin says so.
        assert_eq!(journal_who(&jentry(1, 0, "sleep", "x", false)), "sleep");
        assert_eq!(journal_who(&jentry(1, 0, "", "x", false)), "(no origin)");
    }

    #[test]
    fn the_badge_offers_only_what_the_daemon_says_is_still_live() {
        // Nothing undoable -> no badge at all, rather than a dead offer.
        assert_eq!(undo_badge(&[], 'u'), None);
        assert_eq!(
            undo_badge(&[jentry(1, 3, "mcp:sess-1", "cleared 7", false)], 'u'),
            None
        );
        // The badge carries the daemon's OWN sentence and its age, and names the key.
        let b = undo_badge(&[jentry(9, 12, "mcp:sess-1", "removed 3", true)], 'u').unwrap();
        assert_eq!(b, "agent removed 3 - u to undo (12s)");
        // A stale top still lets the live one under it be offered - that is the entry
        // `undo` would actually take.
        let rows = [
            jentry(9, 3, "mcp:sess-1", "cleared 7", false),
            jentry(8, 130, "winddown", "faded out", true),
        ];
        assert_eq!(
            undo_badge(&rows, 'u').unwrap(),
            "winddown faded out - u to undo (2m)"
        );
    }
}
