//! What leaves the machine, and the one consent that lets it.
//!
//! The catalogue ([`CATALOGUE`]) lists every outbound path the daemon and the clients
//! have, in four classes (see [`Class`]). Only [`Class::ThirdParty`] paths are gated:
//! each is OFF until the person turns it on, through any surface (djc, dj-gui, djg,
//! djq), and every surface reads and writes the same file through this module. The
//! inventory behind it is `docs/design/egress.md`.
//!
//! Enforcement is [`gate`]: the one check a third-party call passes first. It reads
//! the consent file on every call (a few hundred bytes), so a switch reaches a running
//! daemon at once, without a restart. A path that is off makes no connection and
//! yields a [`Refusal`] whose sentence names the path and the command that turns it on.
//!
//! Presentation-agnostic: every word a surface shows (the echo, the armed line, the
//! status rows, the refusal) comes from here as [`Spoken`] or plain strings. A surface
//! paints them; it never writes its own.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use hypodj_style::{Spoken, State};

/// The `schema` of the consent file and of every `egress` JSON object. Bumped only
/// when a field changes meaning or disappears; adding a field keeps it.
pub const SCHEMA: &str = "hypodj.egress.v1";

/// The consent file's name, next to `config.toml`.
pub const FILE: &str = "egress.toml";

/// Overrides the directory the consent file lives in (tests, live proofs).
pub const DIR_ENV: &str = "HYPODJ_EGRESS_DIR";

/// The catalogue id of each third-party path, for the gate call sites.
pub const LISTENBRAINZ: &str = "listenbrainz";
pub const IDENTIFY: &str = "identify";
pub const CLAUDE: &str = "claude";
/// The disclosure shown wherever the `claude` path is offered (licence
/// decision, 17 Dec 2026; packaging/README.md).
pub const CLAUDE_TERMS: &str = "Optional. It uses your own unmodified Claude Code install and your own account, billed by Anthropic under its terms (https://code.claude.com/docs/en/legal-and-compliance); an API key is the recommended route. HypoDJ is not affiliated with Anthropic.";
pub const STATIONS: &str = "stations";
pub const STATION_IDENTITY: &str = "station-identity";

/// The catalogue id of the NAS trash door (`[acquire.door]`): your own machine, not
/// gated, but it exists only when configured, so its row says whether it is.
pub const TRASH_DOOR: &str = "trash-door";

/// Who a destination belongs to, relative to the person listening.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    /// The OpenSubsonic server the person configured: the product itself. Never gated.
    YourServer,
    /// The person typed or clicked the destination. Listed, not gated.
    UserDirected,
    /// HypoDJ picks the destination on the person's behalf. Gated, off by default.
    ThirdParty,
    /// Loopback, Unix sockets, D-Bus, local tools. Not egress.
    Local,
}

impl Class {
    pub fn as_str(self) -> &'static str {
        match self {
            Class::YourServer => "your-server",
            Class::UserDirected => "user-directed",
            Class::ThirdParty => "third-party",
            Class::Local => "local",
        }
    }
}

/// Which process makes the call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunsIn {
    Daemon,
    Client,
    Tool,
}

impl RunsIn {
    pub fn as_str(self) -> &'static str {
        match self {
            RunsIn::Daemon => "daemon",
            RunsIn::Client => "client",
            RunsIn::Tool => "tool",
        }
    }
}

/// One outbound path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PathInfo {
    pub id: &'static str,
    pub class: Class,
    /// A short name for a list row.
    pub name: &'static str,
    /// What makes it happen, as a clause ("when ...").
    pub trigger: &'static str,
    /// Host names (or a description where the host is the person's own choice).
    pub destinations: &'static [&'static str],
    /// Who owns the destinations.
    pub owner: &'static str,
    /// Exactly what leaves.
    pub data: &'static str,
    pub runs_in: RunsIn,
    /// The config that makes the path exist at all (`None`: it always exists). Only
    /// the daemon reads that config, so a row for such a path says "configured" or
    /// "not configured" from the daemon's view, and "unknown" from a file alone.
    pub needs: Option<&'static str>,
    /// Whose terms the path runs under, shown with the consent echo (`None`: no
    /// note beyond the owner).
    pub terms: Option<&'static str>,
}

impl PathInfo {
    pub fn gated(&self) -> bool {
        self.class == Class::ThirdParty
    }

    /// When a switch reaches the running daemon: `now` (at the next call) or
    /// `next-stream` (station identity is decided when a stream starts).
    pub fn applies(&self) -> &'static str {
        if self.id == STATION_IDENTITY {
            "next-stream"
        } else {
            "now"
        }
    }

    /// The destinations joined for a sentence.
    pub fn to_whom(&self) -> String {
        format!("{} ({})", self.destinations.join(", "), self.owner)
    }
}

/// Every outbound path, in the order a status lists them: the gated ones first.
pub const CATALOGUE: &[PathInfo] = &[
    PathInfo {
        id: LISTENBRAINZ,
        class: Class::ThirdParty,
        name: "similar picks from ListenBrainz",
        trigger: "when radio or \"more like this\" finds nothing similar in your library or its sound",
        destinations: &["labs.api.listenbrainz.org"],
        owner: "MetaBrainz Foundation",
        data: "the MusicBrainz ids of the seed song and its artist, and your IP address",
        runs_in: RunsIn::Daemon,
        needs: None,
        terms: None,
    },
    PathInfo {
        id: IDENTIFY,
        class: Class::ThirdParty,
        name: "naming what a stream plays",
        trigger: "when you ask to identify or mark a stream, and automatically every 5 minutes on a stream with no title",
        destinations: &["amp.shazam.com", "mzstatic.com"],
        owner: "Apple, through the songrec tool",
        data: "an audio fingerprint of 12 seconds of the playing stream, a random request id, the time and a time zone, and your IP address; after a match, a request for the cover image",
        runs_in: RunsIn::Daemon,
        needs: None,
        terms: None,
    },
    PathInfo {
        id: CLAUDE,
        class: Class::ThirdParty,
        name: "the Claude Code planner",
        trigger: "when the built-in rules do not understand what you asked in plain words",
        destinations: &["api.anthropic.com, through the claude command"],
        owner: "Anthropic",
        data: "your words, the queue length, whether something is playing, up to 20 matching artist, album and track names from your library, your genre list, and whatever the claude command sends under your Anthropic login for that request (usage data and error reports are switched off for it)",
        runs_in: RunsIn::Client,
        needs: None,
        terms: Some(CLAUDE_TERMS),
    },
    PathInfo {
        id: STATIONS,
        class: Class::ThirdParty,
        name: "station suggestions",
        trigger: "when you ask for station suggestions",
        destinations: &["all.api.radio-browser.info", "www.nts.live", "musicbrainz.org", "each suggested station's stream host"],
        owner: "Radio Browser, NTS Radio, MetaBrainz Foundation and the stations",
        data: "the genre words of the lane, an artist name for the genre lookup, and your IP address",
        runs_in: RunsIn::Daemon,
        needs: None,
        terms: None,
    },
    PathInfo {
        id: STATION_IDENTITY,
        class: Class::ThirdParty,
        name: "station names and pictures",
        trigger: "when a radio stream starts (a switch applies from the next stream) and your config does not already name and picture it",
        destinations: &["www.nts.live", "media.ntslive.co.uk", "the saved station's homepage"],
        owner: "NTS Radio and the station",
        data: "which NTS channel or mixtape is playing, the station homepage you saved, and your IP address",
        runs_in: RunsIn::Daemon,
        needs: None,
        terms: None,
    },
    PathInfo {
        id: "server",
        class: Class::YourServer,
        name: "your music server",
        trigger: "whenever you browse, search, play, star or scrobble, and for the offline store",
        destinations: &["your [server] url"],
        owner: "you",
        data: "your username, a salted token, and requests for your own library",
        runs_in: RunsIn::Daemon,
        needs: None,
        terms: None,
    },
    PathInfo {
        id: TRASH_DOOR,
        class: Class::YourServer,
        name: "the NAS trash door",
        trigger: "when you ask to remove a song from your library or restore one from its trash, and only when [acquire.door] sets both ssh and key",
        destinations: &["the host you set in [acquire.door] ssh"],
        owner: "you",
        data: "one JSON line with the remove or restore request, the song's path in your library, its id, title and artist, whether it is starred, who asked and when, and the date of its trash folder, over ssh with the key you configured",
        runs_in: RunsIn::Daemon,
        needs: Some("[acquire.door] ssh and key"),
        terms: None,
    },
    PathInfo {
        id: "streams",
        class: Class::UserDirected,
        name: "radio streams you play",
        trigger: "when you play a stream you added or chose",
        destinations: &["that stream's host"],
        owner: "the station",
        data: "an ordinary stream request and your IP address",
        runs_in: RunsIn::Daemon,
        needs: None,
        terms: None,
    },
    PathInfo {
        id: "pasted-url",
        class: Class::UserDirected,
        name: "a URL you paste",
        trigger: "when you paste a URL into a sentence to play or save it",
        destinations: &["the host you pasted, and at most 3 redirects"],
        owner: "that site",
        data: "an ordinary page or stream request and your IP address",
        runs_in: RunsIn::Daemon,
        needs: None,
        terms: None,
    },
    PathInfo {
        id: "stream-logo",
        class: Class::UserDirected,
        name: "stream logos you configured",
        trigger: "when a [[stream]] entry in your config names an https logo",
        destinations: &["the host you wrote"],
        owner: "that site",
        data: "an image request and your IP address",
        runs_in: RunsIn::Daemon,
        needs: None,
        terms: None,
    },
    PathInfo {
        id: "mir-pull",
        class: Class::UserDirected,
        name: "hypodj-mir --from",
        trigger: "when you run hypodj-mir --from <url> by hand",
        destinations: &["the listing host you named"],
        owner: "that site",
        data: "a listing request, file downloads and your IP address",
        runs_in: RunsIn::Tool,
        needs: None,
        terms: None,
    },
    PathInfo {
        id: "links",
        class: Class::UserDirected,
        name: "support and feedback links",
        trigger: "when you choose a support or feedback link",
        destinations: &["your browser or mail client"],
        owner: "you",
        data: "nothing from HypoDJ; your browser or mail client sends what you choose",
        runs_in: RunsIn::Client,
        needs: None,
        terms: None,
    },
];

/// The catalogue entry for `id`.
pub fn info(id: &str) -> Option<&'static PathInfo> {
    CATALOGUE.iter().find(|p| p.id == id)
}

/// The gated ids, in catalogue order.
pub fn gated_ids() -> impl Iterator<Item = &'static str> {
    CATALOGUE.iter().filter(|p| p.gated()).map(|p| p.id)
}

// ---------------------------------------------------------------------------
// Where the file lives

/// The consent directory from an environment lookup: `HYPODJ_EGRESS_DIR`, else the
/// directory of the default `config.toml` ([`crate::paths::default_config_path`]).
pub fn dir_for(env: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    if let Some(d) = env(DIR_ENV).filter(|v| !v.trim().is_empty()) {
        return Some(PathBuf::from(d));
    }
    crate::paths::default_config_path(env).and_then(|p| p.parent().map(Path::to_path_buf))
}

/// The consent file path from the real process environment.
pub fn file_from_env() -> Option<PathBuf> {
    dir_for(&|k| std::env::var(k).ok()).map(|d| d.join(FILE))
}

// ---------------------------------------------------------------------------
// The file

/// One recorded switch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub enabled: bool,
    pub at: String,
    pub by: String,
}

/// The consent file, parsed. Unknown ids are kept so a newer HypoDJ's entries survive
/// an older one's write.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Consent {
    pub entries: BTreeMap<String, Entry>,
}

#[derive(serde::Deserialize)]
struct RawFile {
    #[serde(default)]
    path: BTreeMap<String, RawEntry>,
}

#[derive(serde::Deserialize)]
struct RawEntry {
    enabled: bool,
    #[serde(default)]
    at: String,
    #[serde(default)]
    by: String,
}

impl Consent {
    /// Parse the file's text.
    pub fn parse(text: &str) -> Result<Consent, String> {
        let raw: RawFile = toml::from_str(text).map_err(|e| e.message().to_string())?;
        Ok(Consent {
            entries: raw
                .path
                .into_iter()
                .map(|(k, v)| (k, Entry { enabled: v.enabled, at: v.at, by: v.by }))
                .collect(),
        })
    }

    /// The file's text. Deterministic: same entries, same bytes.
    pub fn render(&self) -> String {
        let mut s = String::from(
            "# What HypoDJ may send off this machine. Written by djc egress, dj-gui, djg and djq;\n\
             # see `djc egress`. Your own servers (the music server, the NAS trash door) are\n\
             # never listed here: they are always allowed.\n",
        );
        s.push_str(&format!("schema = \"{SCHEMA}\"\n"));
        for (id, e) in &self.entries {
            s.push_str(&format!(
                "\n[path.{}]\nenabled = {}\nat = {}\nby = {}\n",
                toml_key(id),
                e.enabled,
                toml_str(&e.at),
                toml_str(&e.by)
            ));
        }
        s
    }
}

fn toml_str(s: &str) -> String {
    toml::Value::String(s.to_string()).to_string()
}

fn toml_key(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        s.to_string()
    } else {
        toml_str(s)
    }
}

/// What reading the file found. A missing file is an empty consent (everything off);
/// an unreadable one is `Err`, and counts as everything off.
pub fn load(file: &Path) -> Result<Consent, String> {
    match std::fs::read_to_string(file) {
        Ok(t) => Consent::parse(&t).map_err(|e| {
            format!(
                "{} is not readable as consent ({e}); fix it, or delete it to start again with every third-party path off",
                file.display()
            )
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Consent::default()),
        Err(e) => Err(format!("{} could not be read ({e})", file.display())),
    }
}

/// Write the consent file atomically (temp file in the same directory, synced, renamed
/// over the target), mode 0600 in a directory created 0700 if missing.
pub fn store(file: &Path, consent: &Consent) -> std::io::Result<()> {
    crate::secret::write_private(file, consent.render().as_bytes())
}

// ---------------------------------------------------------------------------
// Old opt-ins, and the decision

/// Where a decision came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// Nobody chose: third-party is off.
    Default,
    /// The consent file.
    File,
    /// An explicit setting in `config.toml` (e.g. `[recognize] auto = true`).
    Config,
    /// An environment variable of the running process.
    Environment,
    /// Not gated: your server, user-directed and local paths are always on.
    Always,
    /// The consent file could not be read, so the path is off.
    Unreadable,
    /// A path that exists only when configured ([`PathInfo::needs`]), and the running
    /// daemon's config has it: it goes when its trigger happens.
    Configured,
    /// The same kind of path, and the daemon's config does not have it: it cannot go.
    NotConfigured,
    /// The same kind of path, seen without the daemon (it alone reads the config).
    Unknown,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Source::Default => "default",
            Source::File => "file",
            Source::Config => "config",
            Source::Environment => "environment",
            Source::Always => "always",
            Source::Unreadable => "unreadable",
            Source::Configured => "configured",
            Source::NotConfigured => "not-configured",
            Source::Unknown => "unknown",
        }
    }
}

/// The opt-ins and opt-outs that predate the consent file, as the running process
/// knows them. The daemon fills this at startup (its [`Gatekeeper`]); a client has none.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Legacy {
    /// An explicit old opt-in: honoured, reported with its source.
    pub on: BTreeMap<&'static str, Source>,
    /// An explicit old opt-out (`HYPODJ_SIMILAR_OFF`): wins over everything.
    pub off: BTreeMap<&'static str, Source>,
}

/// One path's decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub path: &'static PathInfo,
    pub on: bool,
    pub source: Source,
    pub at: Option<String>,
    pub by: Option<String>,
}

impl Decision {
    /// "on", "off", "on (from config)", "off (from environment)", "configured", ...
    pub fn state_word(&self) -> String {
        state_word_of(self.on, self.source.as_str())
    }
}

/// Decide every catalogued path. `consent` is the file (or why it could not be read);
/// `configured` is what the process knows of the paths that need config
/// ([`Gatekeeper::configured`]).
pub fn decide(consent: &Result<Consent, String>, legacy: &Legacy, configured: &BTreeMap<&'static str, bool>) -> Vec<Decision> {
    CATALOGUE.iter().map(|p| decide_one(p, consent, legacy, configured)).collect()
}

fn decide_one(
    p: &'static PathInfo,
    consent: &Result<Consent, String>,
    legacy: &Legacy,
    configured: &BTreeMap<&'static str, bool>,
) -> Decision {
    let d = |on, source, at: Option<String>, by: Option<String>| Decision { path: p, on, source, at, by };
    if !p.gated() {
        if p.needs.is_some() {
            return match configured.get(p.id) {
                Some(true) => d(true, Source::Configured, None, None),
                Some(false) => d(false, Source::NotConfigured, None, None),
                None => d(false, Source::Unknown, None, None),
            };
        }
        return d(true, Source::Always, None, None);
    }
    if let Some(src) = legacy.off.get(p.id) {
        return d(false, *src, None, None);
    }
    match consent {
        Err(_) => d(false, Source::Unreadable, None, None),
        Ok(c) => {
            if let Some(e) = c.entries.get(p.id) {
                return d(e.enabled, Source::File, Some(e.at.clone()), Some(e.by.clone()));
            }
            if let Some(src) = legacy.on.get(p.id) {
                return d(true, *src, None, None);
            }
            d(false, Source::Default, None, None)
        }
    }
}

// ---------------------------------------------------------------------------
// The gate

/// What a process checks against: the consent file it reads and the old opt-ins it
/// started with. The daemon builds one at startup (with its environment and config
/// opt-ins); a client uses [`Gatekeeper::from_env`] (no old opt-ins). Cheap to clone.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Gatekeeper {
    pub file: Option<PathBuf>,
    pub legacy: Legacy,
    /// For each path that exists only when configured ([`PathInfo::needs`]), whether
    /// this process's config has it. Only the daemon reads that config, so it alone
    /// fills this; a client leaves it empty and such a row reads "unknown".
    pub configured: BTreeMap<&'static str, bool>,
}

impl Gatekeeper {
    /// The consent file the environment names, no old opt-ins.
    pub fn from_env() -> Self {
        Gatekeeper { file: file_from_env(), ..Default::default() }
    }

    /// A gatekeeper on an explicit file.
    pub fn at(file: impl Into<PathBuf>) -> Self {
        Gatekeeper { file: Some(file.into()), ..Default::default() }
    }

    /// Whether third-party path `id` may make a connection right now. Reads the
    /// consent file on every call, so a switch applies at once. Not-gated classes
    /// always pass; an unknown id is refused (a typo must never leak).
    pub fn gate(&self, id: &str) -> Result<(), Refusal> {
        let refuse = || Err(Refusal { id: id.to_string(), sentence: refusal_sentence(id) });
        let Some(p) = info(id) else { return refuse() };
        if !p.gated() {
            return Ok(());
        }
        if decide_one(p, &self.load(), &self.legacy, &self.configured).on {
            Ok(())
        } else {
            refuse()
        }
    }

    /// The status this gatekeeper would enforce.
    pub fn status(&self, origin: &str) -> Status {
        let consent = self.load();
        let rows = decide(&consent, &self.legacy, &self.configured).iter().map(Row::from_decision).collect();
        Status { origin: origin.to_string(), file: self.file.clone(), error: consent.err(), rows }
    }

    fn load(&self) -> Result<Consent, String> {
        match &self.file {
            Some(f) => load(f),
            None => Err("no config directory (set HOME or HYPODJ_EGRESS_DIR)".to_string()),
        }
    }
}

/// A third-party path that is off. Its [`Display`](std::fmt::Display) is the one
/// stable refusal sentence every surface shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub id: String,
    pub sentence: String,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.sentence)
    }
}

impl std::error::Error for Refusal {}

/// The refusal sentence for `id`.
pub fn refusal_sentence(id: &str) -> String {
    match info(id) {
        Some(p) => format!(
            "{} ({}) is off, so nothing was sent to {}. To turn it on: djc egress enable {}",
            p.id,
            p.name,
            p.owner,
            p.id
        ),
        None => format!("{id} is not a known path, so nothing was sent"),
    }
}

/// [`Gatekeeper::gate`] on an explicit file, no old opt-ins.
pub fn gate_at(file: Option<&Path>, id: &str) -> Result<(), Refusal> {
    Gatekeeper { file: file.map(Path::to_path_buf), ..Default::default() }.gate(id)
}

/// THE check a client's third-party call passes first: [`Gatekeeper::from_env`].
/// The daemon checks through its own [`Gatekeeper`], which carries its old opt-ins.
pub fn gate(id: &str) -> Result<(), Refusal> {
    Gatekeeper::from_env().gate(id)
}

// ---------------------------------------------------------------------------
// Switching

/// Why a switch could not happen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwitchError {
    /// Not a catalogued id.
    Unknown(String),
    /// A path that is never gated.
    NotGated(&'static PathInfo),
    /// The consent file could not be read or written.
    Io(String),
}

impl SwitchError {
    pub fn sentence(&self) -> String {
        match self {
            SwitchError::Unknown(id) => {
                let ids: Vec<&str> = gated_ids().collect();
                format!("{id} is not a path HypoDJ can switch; the ones that can be switched are: {}", ids.join(", "))
            }
            SwitchError::NotGated(p) => match p.class {
                // Worded from the path, not the class alone: the music server is the
                // product, and the trash door is a machine of yours you configured.
                Class::YourServer if p.needs.is_none() => {
                    format!("{} is your music server: it is the product, and is never switched off here", p.id)
                }
                Class::YourServer => {
                    format!("{} ({}) is yours, configured by you: it is never switched off here", p.id, p.name)
                }
                _ => format!("{} ({}) goes only where you send it, so there is nothing to switch", p.id, p.name),
            },
            SwitchError::Io(e) => format!("the consent file could not be saved: {e}"),
        }
    }
}

/// The catalogue entry for a switchable `id`, or why not.
pub fn switchable(id: &str) -> Result<&'static PathInfo, SwitchError> {
    let p = info(id).ok_or_else(|| SwitchError::Unknown(id.to_string()))?;
    if p.gated() {
        Ok(p)
    } else {
        Err(SwitchError::NotGated(p))
    }
}

/// The echo shown before a switch: what leaves, to whom, when. `enable` true echoes
/// turning on; false echoes turning off. Changes nothing.
pub fn echo(p: &PathInfo, enable: bool) -> Spoken {
    if enable {
        Spoken::new(
            State::Echo,
            vec![
                format!("Turn on {} ({})?", p.id, p.name),
                format!("What leaves: {}.", p.data),
                format!("To: {}.", p.to_whom()),
                format!("When: {}.", p.trigger),
            ]
            .into_iter()
            .chain(p.terms.map(str::to_string))
            .collect(),
        )
    } else {
        Spoken::new(
            State::Echo,
            vec![
                format!("Turn off {} ({}).", p.id, p.name),
                format!("Nothing more goes to {}.", p.to_whom()),
            ],
        )
    }
}

/// The CLI's one line under an enable echo when `--yes` was not given.
pub fn not_armed_line(id: &str) -> String {
    format!("Nothing changed. To turn it on: djc egress enable {id} --yes")
}

/// The line after a switch landed.
pub fn armed(p: &PathInfo, enabled: bool) -> Spoken {
    if enabled {
        Spoken::new(State::Armed, vec![format!("{} is on: it sends to {} {}.", p.id, p.to_whom(), p.trigger)])
    } else {
        Spoken::new(State::Armed, vec![format!("{} is off. Nothing goes to {}.", p.id, p.owner)])
    }
}

/// The current time, RFC 3339 UTC to the second.
pub fn now_rfc3339() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    rfc3339(secs)
}

/// Seconds since the epoch as `YYYY-MM-DDTHH:MM:SSZ`.
pub fn rfc3339(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// What [`switch`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Switched {
    pub path: &'static PathInfo,
    pub enabled: bool,
    /// False when the file already said so (it is rewritten anyway, with the new time
    /// and surface, so "who decided last" stays true).
    pub changed: bool,
}

/// Record `enabled` for `id` in the consent file at `file`, by surface `by`. The one
/// write every surface calls. Turning on must be preceded by the [`echo`] and a yes;
/// that is the surface's job, and `djc` enforces it with `--yes`.
pub fn switch_at(file: &Path, id: &str, enabled: bool, by: &str) -> Result<Switched, SwitchError> {
    switch_at_time(file, id, enabled, by, &now_rfc3339())
}

/// [`switch_at`] with the timestamp given (RFC 3339): a surface with a pinned clock
/// (a test comparing two surfaces byte for byte) passes its own.
pub fn switch_at_time(file: &Path, id: &str, enabled: bool, by: &str, at: &str) -> Result<Switched, SwitchError> {
    let p = switchable(id)?;
    // Two surfaces switching different paths at once must keep both: the read, the
    // change and the write happen under one exclusive lock on the directory.
    let dir = file.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let _lock = DirLock::exclusive(dir).map_err(|e| SwitchError::Io(format!("{} could not be locked ({e})", dir.display())))?;
    let mut c = load(file).map_err(SwitchError::Io)?;
    let before = c.entries.get(id).map(|e| e.enabled);
    c.entries.insert(id.to_string(), Entry { enabled, at: at.to_string(), by: by.to_string() });
    store(file, &c).map_err(|e| SwitchError::Io(format!("{} ({e})", file.display())))?;
    Ok(Switched { path: p, enabled, changed: before != Some(enabled) })
}

/// An advisory exclusive `flock(2)` on the consent DIRECTORY, held until dropped.
/// Locking the directory (not a lock file beside the consent file) leaves nothing on
/// disk, and the kernel releases the lock when the descriptor closes, so a crash
/// cannot leave it stale. Linux and macOS both lock a directory descriptor.
struct DirLock {
    #[cfg(unix)]
    _dir: std::fs::File,
}

impl DirLock {
    fn exclusive(dir: &Path) -> std::io::Result<DirLock> {
        crate::secret::ensure_private_dir(dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            let f = std::fs::File::open(dir)?;
            loop {
                // SAFETY: a valid open descriptor, owned by `f` for the call.
                if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) } == 0 {
                    break;
                }
                let e = std::io::Error::last_os_error();
                if e.kind() != std::io::ErrorKind::Interrupted {
                    return Err(e);
                }
            }
            Ok(DirLock { _dir: f })
        }
        #[cfg(not(unix))]
        {
            Ok(DirLock {})
        }
    }
}

/// True when the consent file at `file` holds an explicit entry for `id` (on or
/// off): someone decided, on the Egress page, with `djc egress`, or by answering
/// the ask. An unreadable file counts as decided (nothing is asked).
pub fn decided_at(file: &Path, id: &str) -> bool {
    match load(file) {
        Ok(c) => c.entries.contains_key(id),
        Err(_) => true,
    }
}

/// [`switch_at`] on the consent file the environment names.
pub fn switch(id: &str, enabled: bool, by: &str) -> Result<Switched, SwitchError> {
    let file = file_from_env().ok_or_else(|| SwitchError::Io("no config directory (set HOME or HYPODJ_EGRESS_DIR)".into()))?;
    switch_at(&file, id, enabled, by)
}

// ---------------------------------------------------------------------------
// Status

/// The status of every path: what a surface lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    /// "daemon" when the rows are the running daemon's view, "file" otherwise.
    pub origin: String,
    pub file: Option<PathBuf>,
    /// Why the consent file could not be read, when it could not.
    pub error: Option<String>,
    pub rows: Vec<Row>,
}

/// One status row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub id: String,
    pub class: String,
    pub name: String,
    pub on: bool,
    pub gated: bool,
    pub source: String,
    pub state: String,
    pub at: Option<String>,
    pub by: Option<String>,
    pub destinations: Vec<String>,
    pub owner: String,
    pub data: String,
    pub trigger: String,
    pub runs_in: String,
    /// Whose terms the path runs under, when the catalogue says.
    pub terms: Option<String>,
    /// When a switch applies to the running daemon: `now` or `next-stream`.
    pub applies: String,
}

impl Row {
    fn from_decision(d: &Decision) -> Row {
        let p = d.path;
        Row {
            id: p.id.to_string(),
            class: p.class.as_str().to_string(),
            name: p.name.to_string(),
            on: d.on,
            gated: p.gated(),
            source: d.source.as_str().to_string(),
            state: d.state_word(),
            at: d.at.clone(),
            by: d.by.clone(),
            destinations: p.destinations.iter().map(|s| s.to_string()).collect(),
            owner: p.owner.to_string(),
            data: p.data.to_string(),
            trigger: p.trigger.to_string(),
            runs_in: p.runs_in.as_str().to_string(),
            terms: p.terms.map(str::to_string),
            applies: p.applies().to_string(),
        }
    }
}

/// The status from the file at `file` and the given legacy opt-ins.
pub fn status_at(file: Option<&Path>, legacy: &Legacy, origin: &str) -> Status {
    Gatekeeper { file: file.map(Path::to_path_buf), legacy: legacy.clone(), ..Default::default() }.status(origin)
}

/// The status a client computes alone (no daemon): the file, no legacy.
pub fn status_from_file() -> Status {
    Gatekeeper::from_env().status("file")
}

impl Status {
    /// The status as MPD key/value pairs: a header, then one block per path, each
    /// starting at `id`. Values never contain a newline.
    pub fn to_pairs(&self) -> Vec<(String, String)> {
        let mut v = vec![("schema".to_string(), SCHEMA.to_string()), ("origin".to_string(), self.origin.clone())];
        if let Some(f) = &self.file {
            v.push(("file".into(), f.display().to_string()));
        }
        if let Some(e) = &self.error {
            v.push(("error".into(), e.clone()));
        }
        for r in &self.rows {
            v.push(("id".into(), r.id.clone()));
            v.push(("class".into(), r.class.clone()));
            v.push(("applies".into(), r.applies.clone()));
            v.push(("on".into(), if r.on { "1" } else { "0" }.into()));
            v.push(("source".into(), r.source.clone()));
            if let Some(a) = &r.at {
                v.push(("at".into(), a.clone()));
            }
            if let Some(b) = &r.by {
                v.push(("by".into(), b.clone()));
            }
        }
        v
    }

    /// Rebuild a status from [`Self::to_pairs`] (a client reading the daemon's view).
    /// Descriptive fields come from this build's catalogue; an id this build does not
    /// know is kept with its id as its name.
    pub fn from_pairs(pairs: &[(String, String)]) -> Option<Status> {
        let mut st = Status { origin: "daemon".into(), file: None, error: None, rows: Vec::new() };
        let mut saw_schema = false;
        for (k, v) in pairs {
            match k.as_str() {
                "schema" => saw_schema = v == SCHEMA,
                "origin" => st.origin = v.clone(),
                "file" => st.file = Some(PathBuf::from(v)),
                "error" => st.error = Some(v.clone()),
                "id" => {
                    let p = info(v);
                    st.rows.push(Row {
                        id: v.clone(),
                        class: p.map(|p| p.class.as_str()).unwrap_or("third-party").to_string(),
                        name: p.map(|p| p.name).unwrap_or(v).to_string(),
                        on: false,
                        gated: p.map(|p| p.gated()).unwrap_or(true),
                        source: String::new(),
                        state: String::new(),
                        at: None,
                        by: None,
                        destinations: p.map(|p| p.destinations.iter().map(|s| s.to_string()).collect()).unwrap_or_default(),
                        owner: p.map(|p| p.owner).unwrap_or("").to_string(),
                        data: p.map(|p| p.data).unwrap_or("").to_string(),
                        trigger: p.map(|p| p.trigger).unwrap_or("").to_string(),
                        runs_in: p.map(|p| p.runs_in.as_str()).unwrap_or("daemon").to_string(),
                        terms: p.and_then(|p| p.terms).map(str::to_string),
                        applies: p.map(|p| p.applies()).unwrap_or("now").to_string(),
                    });
                }
                _ => {
                    let Some(r) = st.rows.last_mut() else { continue };
                    match k.as_str() {
                        "class" => {
                            r.gated = v == Class::ThirdParty.as_str();
                            r.class = v.clone();
                        }
                        "on" => r.on = v == "1",
                        "applies" => r.applies = v.clone(),
                        "source" => r.source = v.clone(),
                        "at" => r.at = Some(v.clone()),
                        "by" => r.by = Some(v.clone()),
                        _ => {}
                    }
                }
            }
        }
        for r in &mut st.rows {
            r.state = state_word_of(r.on, &r.source);
        }
        saw_schema.then_some(st)
    }

    /// The status as the `egress --json` object (one line, stable field names).
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "schema": SCHEMA,
            "origin": self.origin,
            "file": self.file.as_ref().map(|f| f.display().to_string()),
            "error": self.error,
            "paths": self.rows.iter().map(|r| serde_json::json!({
                "id": r.id,
                "class": r.class,
                "name": r.name,
                "on": r.on,
                "gated": r.gated,
                "source": r.source,
                "state": r.state,
                "at": r.at,
                "by": r.by,
                "destinations": r.destinations,
                "owner": r.owner,
                "data": r.data,
                "trigger": r.trigger,
                "runs_in": r.runs_in,
                "terms": r.terms,
                "applies": r.applies,
            })).collect::<Vec<_>>(),
        })
    }

    /// The status as words: the head, each path's lines ([`row_lines`]), and the
    /// hint. Every surface shows exactly these lines.
    pub fn lines(&self) -> Vec<String> {
        let mut out = self.head_lines();
        out.extend(self.rows.iter().flat_map(row_lines));
        out.push(HINT.to_string());
        out
    }

    /// The lines above the rows: the headline and, when the consent file is
    /// unreadable, the line that says so.
    pub fn head_lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        let on: Vec<&Row> = self.rows.iter().filter(|r| r.gated && r.on).collect();
        out.push(if on.is_empty() {
            "Nothing leaves your machine except to your own servers and the places you choose.".to_string()
        } else {
            format!(
                "Besides your own servers and the places you choose, {} {} turned on.",
                on.iter().map(|r| r.id.as_str()).collect::<Vec<_>>().join(", "),
                if on.len() == 1 { "is" } else { "are" }
            )
        });
        if let Some(e) = &self.error {
            out.push(format!("The consent file is unreadable, so every third-party path is off: {e}"));
        }
        out
    }
}

/// The line under every status listing.
pub const HINT: &str = "Turn one on: djc egress enable <id> (it shows what leaves first).";

/// One path as words in a listing: its row line, then its terms line when the
/// catalogue gives it terms. A path already on (migrated, or switched long ago)
/// still shows whose terms it runs under, not only the enable echo.
pub fn row_lines(r: &Row) -> Vec<String> {
    std::iter::once(row_line(r)).chain(terms_line(r)).collect()
}

/// The line under a row that carries terms, indented to the class column.
pub fn terms_line(r: &Row) -> Option<String> {
    r.terms.as_ref().map(|t| format!("{:<17} {t}", ""))
}

/// One status row as words.
pub fn row_line(r: &Row) -> String {
    let state = match (r.gated, r.applies.as_str()) {
        // A path that needs config says whether it has it (the daemon's view).
        (false, _) if ["configured", "not-configured", "unknown"].contains(&r.source.as_str()) => r.state.clone(),
        (false, _) => "always".to_string(),
        (true, "next-stream") => format!("{}, next stream", r.state),
        (true, _) => r.state.clone(),
    };
    format!("{:<17} {:<14} {:<26} {}", r.id, r.class, state, r.destinations.join(", "))
}

fn state_word_of(on: bool, source: &str) -> String {
    let base = if on { "on" } else { "off" };
    match source {
        "config" => format!("{base} (from config)"),
        "environment" => format!("{base} (from environment)"),
        "unreadable" => format!("{base} (consent file unreadable)"),
        "configured" => "configured".to_string(),
        "not-configured" => "not configured".to_string(),
        "unknown" => "unknown without the daemon".to_string(),
        _ => base.to_string(),
    }
}

/// The status a front shows: the running daemon's own view when it answered the
/// `egress` command (it includes the opt-ins it started with), else the file alone.
pub fn status_preferring(daemon: Option<Vec<(String, String)>>, gk: &Gatekeeper) -> Status {
    let Some(mut st) = daemon.and_then(|p| Status::from_pairs(&p)) else {
        return gk.status("file");
    };
    // The daemon's view is right for the paths the daemon enforces. A path the
    // client enforces (`claude`) is decided by the client's own consent file, so its
    // row comes from the local gatekeeper; otherwise a daemon reading another file
    // would report `claude` off while the client sends words to Anthropic.
    let local = gk.status("file");
    for row in st.rows.iter_mut() {
        let client_side = CATALOGUE.iter().any(|p| p.id == row.id && p.runs_in == RunsIn::Client);
        if client_side {
            if let Some(l) = local.rows.iter().find(|l| l.id == row.id) {
                row.on = l.on;
                row.source = l.source.clone();
                row.state = l.state.clone();
                row.at = l.at.clone();
                row.by = l.by.clone();
            }
        }
    }
    st
}

/// Whether a switch just written reaches the running daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// The daemon reads this file and now reports the path as switched.
    Agrees,
    /// No daemon answered (it will read the file when it starts).
    NoDaemon,
    /// The path runs in the client (`claude`): the daemon does not enforce it.
    NotDaemon,
    /// The daemon reads a different consent file: the switch does not reach it.
    Elsewhere,
    /// The daemon reads this file but still reports the path otherwise (an
    /// environment opt-out such as `HYPODJ_SIMILAR_OFF` wins over the file).
    Refuses,
}

impl Verdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Verdict::Agrees => "agrees",
            Verdict::NoDaemon => "no-daemon",
            Verdict::NotDaemon => "not-daemon",
            Verdict::Elsewhere => "elsewhere",
            Verdict::Refuses => "refuses",
        }
    }
}

/// What the running daemon says about one path after a switch: its own decision for
/// the path, the consent file it reads, the note lines every surface shows, and the
/// verdict. The one check djc, dj-gui, djg and djq make after a switch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonCheck {
    pub verdict: Verdict,
    /// The daemon's own on/off for the path (`None` with no daemon or no row).
    pub on: Option<bool>,
    pub source: Option<String>,
    pub state: Option<String>,
    /// The consent file the daemon reads.
    pub file: Option<PathBuf>,
    /// The words to show (empty when there is nothing to say).
    pub notes: Vec<String>,
}

impl DaemonCheck {
    /// The `daemon` object of a switch's JSON.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "verdict": self.verdict.as_str(),
            "on": self.on,
            "source": self.source,
            "state": self.state,
            "file": self.file.as_ref().map(|f| f.display().to_string()),
            "notes": self.notes,
        })
    }
}

/// Check a switch of `id` to `enabled`, written to `ours`, against the daemon's view
/// (`daemon`: its `egress` status, when one answered with `origin` "daemon").
pub fn check_daemon(daemon: Option<&Status>, ours: Option<&Path>, id: &str, enabled: bool) -> DaemonCheck {
    let mut c = DaemonCheck { verdict: Verdict::NoDaemon, on: None, source: None, state: None, file: None, notes: Vec::new() };
    let Some(st) = daemon.filter(|s| s.origin == "daemon") else { return c };
    c.file = st.file.clone();
    if let Some(r) = st.rows.iter().find(|r| r.id == id) {
        c.on = Some(r.on);
        c.source = Some(r.source.clone());
        c.state = Some(r.state.clone());
    }
    if info(id).is_some_and(|p| p.runs_in == RunsIn::Client) {
        c.verdict = Verdict::NotDaemon;
        return c;
    }
    if st.file.is_some() && st.file.as_deref() != ours {
        c.verdict = Verdict::Elsewhere;
        c.notes.push(format!(
            "The running daemon reads {}, not this file: the switch does not reach it. \
             Run with the daemon's HYPODJ_EGRESS_DIR, or give the daemon this one.",
            st.file.as_ref().map(|f| f.display().to_string()).unwrap_or_default()
        ));
    } else if c.on.is_some_and(|on| on != enabled) {
        c.verdict = Verdict::Refuses;
        c.notes.push(format!(
            "The running daemon still reports {id} {}: a setting it started with wins over this file.",
            c.state.clone().unwrap_or_default()
        ));
    } else {
        c.verdict = Verdict::Agrees;
    }
    c
}

/// The words of the two choices under an enable echo, for a surface with buttons or
/// keys. Shared so djg, djq and dj-gui say the same thing.
pub const CHOICE_ON: &str = "Turn it on";
pub const CHOICE_OFF: &str = "Keep it off";
/// The third answer to the one-time ask (dj-gui's DJ View): neither yes nor no.
/// Nothing is written, the path stays off, and the next launch asks again.
pub const CHOICE_LATER: &str = "Not now: ask again next time";

/// The heading every surface gives the egress list.
pub const TITLE: &str = "What leaves this machine";

/// The surface names written into the consent file's `by`.
pub const BY_DJC: &str = "djc";
pub const BY_DJ_GUI: &str = "dj-gui";
pub const BY_DJG: &str = "djg";
pub const BY_DJQ: &str = "djq";

/// The one line `djc setup` and the first-run surfaces print about egress.
pub const SETUP_LINE: &str =
    "Nothing leaves your machine except to your own servers until you turn something on: djc egress.";

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("hypodj-egress-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.join(FILE)
    }

    #[test]
    fn catalogue_ids_are_unique_and_gated_means_third_party() {
        let mut ids: Vec<&str> = CATALOGUE.iter().map(|p| p.id).collect();
        ids.sort();
        let n = ids.len();
        ids.dedup();
        assert_eq!(ids.len(), n, "duplicate catalogue id");
        for p in CATALOGUE {
            assert_eq!(p.gated(), p.class == Class::ThirdParty);
            assert!(!p.destinations.is_empty() && !p.data.is_empty() && !p.trigger.is_empty(), "{}", p.id);
        }
        let gated: Vec<&str> = gated_ids().collect();
        assert_eq!(gated, [LISTENBRAINZ, IDENTIFY, CLAUDE, STATIONS, STATION_IDENTITY]);
    }

    /// The echo a person reads before arming a path and the inventory in
    /// `docs/design/egress.md` say the same thing: each catalogue entry's `data`
    /// appears verbatim in the "what leaves" cell of its own inventory row (the
    /// doc may add detail after it, never different words).
    #[test]
    fn every_catalogue_data_string_is_in_its_egress_md_row() {
        let doc = include_str!("../../../docs/design/egress.md");
        for p in CATALOGUE {
            let head = format!("| `{}` |", p.id);
            let rows: Vec<&str> = doc.lines().filter(|l| l.starts_with(&head)).collect();
            assert_eq!(rows.len(), 1, "{}: expected one inventory row in egress.md", p.id);
            let cells: Vec<&str> = rows[0].split('|').map(str::trim).collect();
            assert_eq!(cells.len(), 11, "{}: the row has a `|` inside a cell", p.id);
            assert!(cells[5].contains(p.data), "{}: egress.md says {:?}, the catalogue {:?}", p.id, cells[5], p.data);
        }
    }

    /// The `claude` disclosure (licence decision, 17 Dec 2026) is in the consent
    /// echo every surface shows, in the JSON row, and verbatim in egress.md.
    #[test]
    fn claude_terms_are_shown_wherever_the_path_is_offered() {
        let p = info(CLAUDE).unwrap();
        assert_eq!(p.terms, Some(CLAUDE_TERMS));
        let lines = echo(p, true).lines;
        assert_eq!(lines.last().map(String::as_str), Some(CLAUDE_TERMS));
        for needle in ["your own unmodified Claude Code install", "your own account", "billed by Anthropic",
            "API key is the recommended route", "not affiliated with Anthropic", "https://code.claude.com/docs/en/legal-and-compliance"] {
            assert!(CLAUDE_TERMS.contains(needle), "{needle}");
        }
        let doc = include_str!("../../../docs/design/egress.md");
        assert!(doc.contains(CLAUDE_TERMS), "egress.md lacks the claude disclosure");
        let row = doc.lines().find(|l| l.starts_with("| `claude` |")).unwrap();
        assert!(row.contains(CLAUDE_TERMS), "the claude inventory row lacks the disclosure");
        let readme = include_str!("../../../README.md");
        let row = readme.lines().find(|l| l.starts_with("| `claude` |")).expect("README claude row");
        assert!(row.contains(CLAUDE_TERMS), "the README claude row lacks the disclosure");
        // Only claude carries terms today; the others echo as before.
        for q in CATALOGUE.iter().filter(|q| q.id != CLAUDE) {
            assert_eq!(q.terms, None, "{}", q.id);
        }
    }

    #[test]
    fn every_listing_shows_the_terms_under_their_row_on_or_off() {
        // Someone migrated with claude already on never sees the enable echo, so
        // the plain listing carries the terms under the row whatever its state.
        let f = tmp("terms-listing");
        for on in [false, true] {
            let mut legacy = Legacy::default();
            if on {
                legacy.on.insert(CLAUDE, Source::Config);
            }
            let st = status_at(Some(&f), &legacy, "file");
            let lines = st.lines();
            let row = st.rows.iter().find(|r| r.id == CLAUDE).unwrap();
            assert_eq!(row.on, on);
            let at = lines.iter().position(|l| *l == row_line(row)).unwrap();
            assert_eq!(lines[at + 1].trim_start(), CLAUDE_TERMS, "on={on}");
            assert_eq!(lines.iter().filter(|l| l.contains(CLAUDE_TERMS)).count(), 1);
            // Rebuilt from the daemon's pairs, the row still carries them.
            let back = Status::from_pairs(&st.to_pairs()).unwrap();
            assert_eq!(back.lines().iter().filter(|l| l.trim_start() == CLAUDE_TERMS).count(), 1);
        }
        // The flattening is exactly head, each row's lines, hint.
        let st = status_at(Some(&f), &Legacy::default(), "file");
        let mut want = st.head_lines();
        want.extend(st.rows.iter().flat_map(row_lines));
        want.push(HINT.to_string());
        assert_eq!(st.lines(), want);
    }

    #[test]
    fn every_third_party_path_is_off_in_a_fresh_dir() {
        let f = tmp("fresh");
        for id in gated_ids() {
            let r = gate_at(Some(&f), id).unwrap_err();
            assert_eq!(r.sentence, refusal_sentence(id));
        }
        let st = status_at(Some(&f), &Legacy::default(), "file");
        for r in st.rows.iter().filter(|r| r.id != TRASH_DOOR) {
            assert_eq!(r.on, !r.gated, "{}", r.id);
            assert_eq!(r.source, if r.gated { "default" } else { "always" });
        }
        // A path that needs the daemon's config is not claimed on from a file alone.
        let door = st.rows.iter().find(|r| r.id == TRASH_DOOR).unwrap();
        assert_eq!((door.on, door.source.as_str()), (false, "unknown"));
        assert!(!f.exists(), "reading must never create the file");
    }

    #[test]
    fn not_gated_paths_always_pass_and_unknown_ids_are_refused() {
        let f = tmp("ungated");
        assert!(gate_at(Some(&f), "server").is_ok());
        assert!(gate_at(Some(&f), "streams").is_ok());
        assert!(gate_at(Some(&f), "no-such-path").is_err());
        assert!(matches!(switchable("server"), Err(SwitchError::NotGated(_))));
        assert!(matches!(switchable("nope"), Err(SwitchError::Unknown(_))));
    }

    #[test]
    fn refusal_sentence_names_the_path_and_the_command() {
        assert_eq!(
            refusal_sentence(IDENTIFY),
            "identify (naming what a stream plays) is off, so nothing was sent to Apple, through the songrec tool. \
             To turn it on: djc egress enable identify"
        );
    }

    #[test]
    fn switch_round_trips_and_the_file_is_private_and_deterministic() {
        let f = tmp("switch");
        let s = switch_at(&f, LISTENBRAINZ, true, "djc").unwrap();
        assert!(s.changed && s.enabled);
        assert!(gate_at(Some(&f), LISTENBRAINZ).is_ok());
        assert!(gate_at(Some(&f), IDENTIFY).is_err());
        let again = switch_at(&f, LISTENBRAINZ, true, "djc").unwrap();
        assert!(!again.changed);
        switch_at(&f, LISTENBRAINZ, false, "dj-gui").unwrap();
        assert!(gate_at(Some(&f), LISTENBRAINZ).is_err());
        let c = load(&f).unwrap();
        assert_eq!(c.entries[LISTENBRAINZ].by, "dj-gui");
        assert_eq!(Consent::parse(&c.render()).unwrap(), c);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600);
        }
        // No temp file left behind.
        let left: Vec<_> = std::fs::read_dir(f.parent().unwrap()).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(left, [std::ffi::OsString::from(FILE)]);
    }

    #[test]
    fn check_daemon_names_every_verdict() {
        let f = tmp("check");
        let other = tmp("check-other");
        switch_at(&f, LISTENBRAINZ, true, "djc").unwrap();
        let view = |file: &Path, legacy: &Legacy| status_at(Some(file), legacy, "daemon");
        let none = Legacy::default();
        let c = check_daemon(Some(&view(&f, &none)), Some(&f), LISTENBRAINZ, true);
        assert_eq!((c.verdict, c.on, c.notes.len()), (Verdict::Agrees, Some(true), 0));
        let c = check_daemon(Some(&view(&other, &none)), Some(&f), LISTENBRAINZ, true);
        assert_eq!(c.verdict, Verdict::Elsewhere);
        assert!(c.notes[0].contains("does not reach it"));
        let mut off = Legacy::default();
        off.off.insert(LISTENBRAINZ, Source::Environment);
        let c = check_daemon(Some(&view(&f, &off)), Some(&f), LISTENBRAINZ, true);
        assert_eq!((c.verdict, c.on, c.source.as_deref()), (Verdict::Refuses, Some(false), Some("environment")));
        assert!(c.notes[0].contains("still reports listenbrainz off (from environment)"), "{:?}", c.notes);
        assert_eq!(check_daemon(None, Some(&f), LISTENBRAINZ, true).verdict, Verdict::NoDaemon);
        assert_eq!(check_daemon(Some(&view(&other, &none)), Some(&f), CLAUDE, true).verdict, Verdict::NotDaemon);
        let j = check_daemon(Some(&view(&f, &off)), Some(&f), LISTENBRAINZ, true).to_json();
        assert_eq!(j["verdict"], "refuses");
        assert_eq!(j["on"], false);
    }

    #[test]
    fn concurrent_switches_of_different_paths_keep_both() {
        for round in 0..20 {
            let f = tmp(&format!("race{round}"));
            let ids = [LISTENBRAINZ, IDENTIFY, CLAUDE, STATIONS, STATION_IDENTITY];
            let threads: Vec<_> = ids
                .iter()
                .map(|id| {
                    let f = f.clone();
                    let id = id.to_string();
                    std::thread::spawn(move || switch_at_time(&f, &id, true, "test", "2026-12-08T00:00:00Z").unwrap())
                })
                .collect();
            for t in threads {
                t.join().unwrap();
            }
            let c = load(&f).unwrap();
            for id in ids {
                assert!(c.entries.get(id).is_some_and(|e| e.enabled), "round {round}: lost the switch of {id}");
            }
            let left: Vec<_> = std::fs::read_dir(f.parent().unwrap()).unwrap().flatten().map(|e| e.file_name()).collect();
            assert_eq!(left, [std::ffi::OsString::from(FILE)], "no lock or temp file may be left");
        }
    }

    #[test]
    fn an_unreadable_file_is_everything_off_and_says_so() {
        let f = tmp("bad");
        std::fs::write(&f, "this is = = not toml").unwrap();
        assert!(gate_at(Some(&f), LISTENBRAINZ).is_err());
        let st = status_at(Some(&f), &Legacy::default(), "file");
        assert!(st.error.is_some());
        assert!(st.rows.iter().filter(|r| r.gated).all(|r| !r.on && r.source == "unreadable"));
        assert!(matches!(switch_at(&f, LISTENBRAINZ, true, "djc"), Err(SwitchError::Io(_))));
    }

    #[test]
    fn old_opt_ins_are_honoured_and_the_file_and_env_off_win() {
        let f = tmp("legacy");
        let mut legacy = Legacy::default();
        legacy.on.insert(IDENTIFY, Source::Config);
        legacy.on.insert(LISTENBRAINZ, Source::Environment);
        let st = status_at(Some(&f), &legacy, "daemon");
        let row = |st: &Status, id: &str| st.rows.iter().find(|r| r.id == id).unwrap().clone();
        assert_eq!(row(&st, IDENTIFY).state, "on (from config)");
        assert_eq!(row(&st, LISTENBRAINZ).state, "on (from environment)");
        assert_eq!(row(&st, CLAUDE).state, "off");
        // The file's later decision wins over an old opt-in.
        switch_at(&f, IDENTIFY, false, "djc").unwrap();
        assert!(!row(&status_at(Some(&f), &legacy, "daemon"), IDENTIFY).on);
        // An explicit environment off wins over the file.
        switch_at(&f, LISTENBRAINZ, true, "djc").unwrap();
        legacy.off.insert(LISTENBRAINZ, Source::Environment);
        assert_eq!(row(&status_at(Some(&f), &legacy, "daemon"), LISTENBRAINZ).state, "off (from environment)");
    }

    #[test]
    fn a_path_that_cannot_be_switched_is_refused_in_its_own_words() {
        let say = |id: &str| switchable(id).unwrap_err().sentence();
        assert_eq!(say("server"), "server is your music server: it is the product, and is never switched off here");
        assert_eq!(
            say(TRASH_DOOR),
            "trash-door (the NAS trash door) is yours, configured by you: it is never switched off here"
        );
        assert!(!say(TRASH_DOOR).contains("music server"));
        assert!(say("streams").contains("goes only where you send it"));
        // The switch itself refuses with the same sentence and writes nothing.
        let f = tmp("noswitch");
        for on in [true, false] {
            let e = switch_at(&f, TRASH_DOOR, on, "djc").unwrap_err();
            assert_eq!(e.sentence(), say(TRASH_DOOR));
        }
        assert!(!f.exists());
    }

    #[test]
    fn the_trash_door_row_says_whether_the_daemon_has_it() {
        let f = tmp("door");
        let row = |gk: &Gatekeeper| gk.status("daemon").rows.into_iter().find(|r| r.id == TRASH_DOOR).unwrap();
        let p = info(TRASH_DOOR).unwrap();
        assert_eq!((p.class, p.gated(), p.needs.is_some()), (Class::YourServer, false, true));
        // Without the daemon's config: unknown, never a guess.
        let mut gk = Gatekeeper::at(&f);
        let r = row(&gk);
        assert_eq!((r.on, r.source.as_str(), r.state.as_str()), (false, "unknown", "unknown without the daemon"));
        // The daemon's view, both ways, survives the MPD pairs and reads the same words.
        for (has, source, state) in [(false, "not-configured", "not configured"), (true, "configured", "configured")] {
            gk.configured.insert(TRASH_DOOR, has);
            let r = row(&gk);
            assert_eq!((r.on, r.source.as_str(), r.state.as_str()), (has, source, state));
            assert!(row_line(&r).contains(state) && !row_line(&r).contains("always"), "{}", row_line(&r));
            let st = gk.status("daemon");
            let back = Status::from_pairs(&st.to_pairs()).unwrap();
            assert_eq!(back.to_json(), st.to_json());
            assert_eq!(back.lines(), st.lines());
            // A client merging the daemon's view keeps the daemon's word for it.
            let merged = status_preferring(Some(st.to_pairs()), &Gatekeeper::at(&f));
            assert_eq!(merged.rows.iter().find(|r| r.id == TRASH_DOOR).unwrap().state, state);
        }
        // Not switchable: it is yours, never gated.
        assert!(matches!(switchable(TRASH_DOOR), Err(SwitchError::NotGated(_))));
        assert!(gate_at(Some(&f), TRASH_DOOR).is_ok());
    }

    #[test]
    fn pairs_round_trip_to_the_same_json() {
        let f = tmp("pairs");
        switch_at(&f, STATIONS, true, "djq").unwrap();
        let mut legacy = Legacy::default();
        legacy.on.insert(IDENTIFY, Source::Config);
        let st = status_at(Some(&f), &legacy, "daemon");
        let back = Status::from_pairs(&st.to_pairs()).unwrap();
        assert_eq!(back.to_json(), st.to_json());
        // `applies` is per path, in the pairs, the JSON and the words alike.
        let row = |id: &str| back.rows.iter().find(|r| r.id == id).unwrap().clone();
        assert_eq!(row(STATION_IDENTITY).applies, "next-stream");
        assert_eq!(row(LISTENBRAINZ).applies, "now");
        assert!(st.to_pairs().iter().any(|(k, v)| k == "applies" && v == "next-stream"));
        assert!(row_line(&row(STATION_IDENTITY)).contains("off, next stream"));
        assert!(Status::from_pairs(&[("schema".into(), "other".into())]).is_none());
    }

    #[test]
    fn json_has_the_documented_fields() {
        let st = status_at(Some(&tmp("json")), &Legacy::default(), "file");
        let j = st.to_json();
        assert_eq!(j["schema"], SCHEMA);
        let row = &j["paths"][0];
        for k in ["id", "class", "name", "on", "gated", "source", "state", "at", "by", "destinations", "owner", "data", "trigger", "runs_in", "applies"] {
            assert!(row.get(k).is_some(), "missing {k}");
        }
    }

    #[test]
    fn echo_says_what_where_and_when() {
        let p = info(CLAUDE).unwrap();
        let e = echo(p, true);
        assert_eq!(e.state, State::Echo);
        assert!(e.lines[1].contains("your words"));
        assert!(e.lines[2].contains("Anthropic"));
        assert!(echo(p, false).lines[0].starts_with("Turn off"));
    }

    #[test]
    fn rfc3339_is_right() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(1_796_650_245), "2026-12-07T13:30:45Z");
        assert_eq!(rfc3339(951_782_400), "2000-02-29T00:00:00Z");
    }

    #[test]
    fn dir_follows_the_override_then_the_config_dir() {
        let e = |k: &str| match k {
            "HYPODJ_EGRESS_DIR" => Some("/t/egress".to_string()),
            "HOME" => Some("/home/u".to_string()),
            _ => None,
        };
        assert_eq!(dir_for(&e), Some(PathBuf::from("/t/egress")));
        let e = |k: &str| (k == "HOME").then(|| "/home/u".to_string());
        assert_eq!(dir_for(&e), Some(PathBuf::from("/home/u/.config/hypodj")));
    }

    #[test]
    fn client_run_rows_come_from_the_local_file_even_when_a_daemon_answers() {
        let daemon_file = tmp("pref-daemon");
        let local_file = tmp("pref-local");
        switch_at_time(&local_file, CLAUDE, true, BY_DJC, "2026-12-07T12:00:00Z").unwrap();
        let daemon = status_at(Some(&daemon_file), &Legacy::default(), "daemon").to_pairs();
        let st = status_preferring(Some(daemon), &Gatekeeper::at(&local_file));
        let claude = st.rows.iter().find(|r| r.id == CLAUDE).unwrap();
        assert!(claude.on, "the client decides claude from its own file");
        let lb = st.rows.iter().find(|r| r.id == LISTENBRAINZ).unwrap();
        assert!(!lb.on, "daemon-run paths keep the daemon's view");
    }
}
