//! Daemon configuration, loaded from TOML.
//!
//! FOUNDATION: real, used by the vertical slice.

use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    pub server: ServerConfig,
    #[serde(default)]
    pub mpd: MpdConfig,
    #[serde(default)]
    pub mpris: MprisConfig,
    /// Per-user fade/envelope tunables. The whole `[fade]` section is optional
    /// and every knob defaults from the evidence-based fade research, so a config
    /// with no `[fade]` block still yields a fully startle-safe primitive.
    #[serde(default)]
    pub fade: FadeConfig,
    /// How long an announcement counts down before the daemon acts, per class
    /// (`docs/design/announce-then-act.md` section 3). Optional; normalised TOTAL.
    #[serde(default)]
    pub announce: AnnounceConfig,
    /// Smooth-restart (resume) tunables. Optional; when the state dir cannot be
    /// resolved (neither this section's `state_dir` nor `$STATE_DIRECTORY` set),
    /// resume is disabled and the daemon simply cold-starts.
    #[serde(default)]
    pub restart: RestartConfig,
    /// End-of-queue continuation-radio config. Optional; with no `[continuation]`
    /// section (or no `station`) the feature is entirely off and the deck ends
    /// stopped at the end of the queue exactly as it does today.
    #[serde(default)]
    pub continuation: ContinuationConfig,
    /// Auto-identify (songrec) config for no-ICY streams. Optional; with no
    /// `[recognize]` section the defaults apply (auto follows the `identify` egress
    /// consent, which is OFF until turned on; interval 300s).
    #[serde(default)]
    pub recognize: RecognizeConfig,
    /// Offline audio store config. Optional; with no `[store]` section the store
    /// is ON with an 8 GiB budget, because the offline path is meant to be the
    /// EVERYDAY path (an untested branch is how offline support rots). The safety
    /// bound is `max_bytes`, not the flag.
    #[serde(default)]
    pub store: StoreConfig,
    /// The HEARD LEDGER: the append-only, session-scoped record of what the radio
    /// played and what was marked. Optional; with no `[heard]` section the ledger is
    /// ON (it costs one append per title change and nothing else) and lives under the
    /// state dir. With no state dir it simply never opens.
    #[serde(default)]
    pub heard: HeardConfig,
    /// MEASURED audio features ([`crate::features`]), written by the offline
    /// `hypodj-mir` batch and only READ here. Optional; with no `[features]` section
    /// the daemon reads `<state_dir>/features` when it exists and otherwise serves
    /// the metadata heuristic exactly as before.
    #[serde(default)]
    pub features: FeaturesConfig,
    /// THE TAPE: retroactive audio capture off mpv's own demuxer cache ([`crate::tape`]),
    /// taken by the `mark` gesture. Optional; with no `[tape]` section it is ON with a
    /// 2 GiB rolling budget and lives beside `heard/` under the state dir. With no state
    /// dir it simply never opens and `mark` behaves exactly as it did without it.
    #[serde(default)]
    pub tape: TapeConfig,
    /// `[[stream]]` entries: the user's own name and logo for a raw internet-radio
    /// stream, the HIGHEST-priority station-identity tier (see
    /// [`crate::station_identity`] for the full tier order). Optional; none declared
    /// means the tier is simply empty.
    #[serde(default, rename = "stream")]
    pub streams: Vec<StreamConfig>,
    /// `[discovery]`: where `stations suggest` asks. Both default to the real services;
    /// they exist so an isolated daemon can point a source at a dead address and prove
    /// the verb degrades instead of hanging (`docs/design/discovery/design.md`).
    #[serde(default)]
    pub discovery: DiscoveryConfig,
    /// `[mood_volume]`: the level follows a named need (calm ~50, motion ~70) as a
    /// bounded-rate ramp through the one fade slot. Optional; ON by default.
    #[serde(default)]
    pub mood_volume: MoodVolumeConfig,
    /// `[voice]`: the DJ voice mixed over the music on its own mpv deck, and the
    /// duck the music takes under it. Optional; ON by default (nothing speaks until
    /// something calls `voice say`).
    #[serde(default)]
    pub voice: VoiceConfig,
    /// `[acquire]`: where the music library lives on disk (`docs/design/acquire.md`).
    /// `library_dir`, where the human `remove` / `restore` verbs find files, and
    /// `door`, the NAS door that moves them. Optional; without it those verbs answer that it is not set.
    #[serde(default)]
    pub acquire: AcquireConfig,
}

/// `[acquire]`. `library_dir` is the library root as THIS host sees it
/// (`/mnt/nas/Music` on bubble-gum, a soft NFS mount). It must be disjoint from
/// `[store].dir`; `remove` re-checks that on every call against the live store.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct AcquireConfig {
    #[serde(default)]
    pub library_dir: Option<PathBuf>,
    /// `[acquire.door]`: the NAS's ssh door that does every move.
    #[serde(default)]
    pub door: DoorConfig,
}

/// `[acquire.door]`: the NAS's `music-trash-door`, an ssh forced command that
/// performs the file moves `remove` / `restore` cannot do over NFS
/// ([`crate::trash::Door`]). Both `ssh` and `key` are needed; without them remove
/// answers that the door is not configured. On bubble-gum:
///
/// ```toml
/// [acquire.door]
/// ssh = "music-door@canned-ideapad"
/// key = "/home/guibaeta/.local/state/hypodj/door_ed25519"
/// ```
///
/// It runs `ssh -i <key> -o IdentitiesOnly=yes -o IdentityAgent=none -o
/// BatchMode=yes <ssh> music-trash-door`; host key checking stays on (the NAS
/// key is pinned in the system known_hosts).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct DoorConfig {
    /// `user@host` the door is reached at.
    #[serde(default)]
    pub ssh: Option<String>,
    /// The private key file the door's `authorized_keys` line names.
    #[serde(default)]
    pub key: Option<PathBuf>,
    /// What to run instead of `ssh` (same arguments). Default `ssh` on PATH.
    #[serde(default)]
    pub program: Option<PathBuf>,
    /// Seconds a call may take. Default 20.
    #[serde(default)]
    pub timeout_secs: Option<f64>,
}

/// THE VOICE LAYER's tunables. The voice plays on its own mpv context with its own
/// gain; the music dips under it as a RAMP through the one fade slot and comes back
/// only to the level it had. Every knob is made total by [`VoiceConfig::normalize`].
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct VoiceConfig {
    /// Whether a voice deck is spawned at all.
    #[serde(default = "d_voice_enable")]
    pub enable: bool,
    /// How far the music dips under the voice, dB (positive). `0` speaks without a dip.
    #[serde(default = "d_voice_duck_db")]
    pub duck_db: f64,
    /// The dip's length, seconds. The fade primitive never moves a level faster than
    /// `[fade].min_slew_ms` (the startle floor), so a shorter value lands at that floor.
    #[serde(default = "d_voice_duck_down_s")]
    pub duck_down_secs: f64,
    /// The rise back after the voice ends, seconds.
    #[serde(default = "d_voice_duck_up_s")]
    pub duck_up_secs: f64,
    /// The music is never ducked below this level, dB: a duck is a dip, never
    /// silence. A level already at or below it is not ducked at all.
    #[serde(default = "d_voice_duck_floor_db")]
    pub duck_floor_db: f64,
    /// The voice deck's own gain, dB (0 = unity, never above).
    #[serde(default = "d_voice_gain_db")]
    pub gain_db: f64,
    /// gpud's socket for `voice say text` (the rendered line). Absent: the
    /// `$HYPODJ_GPU_SOCKET` the service sets, else `$XDG_RUNTIME_DIR/gpud/gpud.sock`.
    #[serde(default)]
    pub gpud_socket: Option<std::path::PathBuf>,
    /// The voice a text line is spoken in when it names none: a voice of the model
    /// (`p231` English, `porto-u` Portuguese) or `auto` (by the line's language).
    #[serde(default = "d_voice_default_voice")]
    pub default_voice: String,
}

pub const DEFAULT_VOICE_DUCK_DB: f64 = 10.0;
pub const DEFAULT_VOICE_DUCK_DOWN_SECS: f64 = 0.15;
pub const DEFAULT_VOICE_DUCK_UP_SECS: f64 = 0.8;
pub const DEFAULT_VOICE_DUCK_FLOOR_DB: f64 = -50.0;
pub const DEFAULT_VOICE_GAIN_DB: f64 = 0.0;
/// The deepest dip a config may ask for: past this a duck is a mute in all but name.
pub const VOICE_DUCK_DB_MAX: f64 = 30.0;
/// The longest a duck ramp may take either way, seconds.
pub const VOICE_DUCK_SECS_MAX: f64 = 10.0;

fn d_voice_enable() -> bool { true }
fn d_voice_duck_db() -> f64 { DEFAULT_VOICE_DUCK_DB }
fn d_voice_duck_down_s() -> f64 { DEFAULT_VOICE_DUCK_DOWN_SECS }
fn d_voice_duck_up_s() -> f64 { DEFAULT_VOICE_DUCK_UP_SECS }
fn d_voice_duck_floor_db() -> f64 { DEFAULT_VOICE_DUCK_FLOOR_DB }
fn d_voice_gain_db() -> f64 { DEFAULT_VOICE_GAIN_DB }
fn d_voice_default_voice() -> String { "auto".to_string() }

impl Default for VoiceConfig {
    fn default() -> Self {
        Self {
            enable: true,
            duck_db: DEFAULT_VOICE_DUCK_DB,
            duck_down_secs: DEFAULT_VOICE_DUCK_DOWN_SECS,
            duck_up_secs: DEFAULT_VOICE_DUCK_UP_SECS,
            duck_floor_db: DEFAULT_VOICE_DUCK_FLOOR_DB,
            gain_db: DEFAULT_VOICE_GAIN_DB,
            gpud_socket: None,
            default_voice: d_voice_default_voice(),
        }
    }
}

impl VoiceConfig {
    /// TOTAL: every knob lands finite and in range whatever the TOML said, and no
    /// clamp below is ever called with `lo > hi` (all bounds are constants).
    pub fn normalize(&mut self) {
        let fix = |v: &mut f64, default: f64, lo: f64, hi: f64| {
            if !v.is_finite() {
                *v = default;
            }
            *v = v.clamp(lo, hi);
        };
        fix(&mut self.duck_db, DEFAULT_VOICE_DUCK_DB, 0.0, VOICE_DUCK_DB_MAX);
        fix(&mut self.duck_down_secs, DEFAULT_VOICE_DUCK_DOWN_SECS, 0.0, VOICE_DUCK_SECS_MAX);
        fix(&mut self.duck_up_secs, DEFAULT_VOICE_DUCK_UP_SECS, 0.0, VOICE_DUCK_SECS_MAX);
        // Strictly above the synth floor, so a ducked level is always audible.
        let lo = crate::player::SYNTH_FLOOR_DB + 1.0;
        fix(&mut self.duck_floor_db, DEFAULT_VOICE_DUCK_FLOOR_DB, lo, 0.0);
        fix(&mut self.gain_db, DEFAULT_VOICE_GAIN_DB, crate::player::SYNTH_FLOOR_DB, 0.0);
        if self.default_voice.trim().is_empty() {
            self.default_voice = d_voice_default_voice();
        }
    }

    /// The level the music dips to from `live_db`, or `None` when there is nothing to
    /// dip (no duck configured, or the music is already at or under the floor). Never
    /// below the floor, never above where it started.
    pub fn duck_target(&self, live_db: f64) -> Option<f64> {
        if !live_db.is_finite() || self.duck_db <= 0.0 || live_db <= self.duck_floor_db {
            return None;
        }
        let t = (live_db - self.duck_db).max(self.duck_floor_db);
        (t < live_db).then_some(t)
    }
}

/// VOLUME FOLLOWS MOOD. When a named need starts ("calm not eerie", "more motion"),
/// the level ramps toward that need's target through the single fade slot, journaled
/// with the action so `undo` ramps it back. A manual `setvol` always wins: it cancels
/// the ramp (the manual-volume invariant) and SUSPENDS mood-volume until the next
/// explicit mood request. Targets are on the 0..=100 `setvol` scale; the defaults are
/// the levels he chose by hand when he listened that way.
#[derive(Debug, Clone, Deserialize)]
pub struct MoodVolumeConfig {
    /// Master switch. Default TRUE.
    #[serde(default = "d_true_mv")]
    pub enable: bool,
    /// Ramp rate bound in `setvol` units per second. The ramp's length is the level
    /// change divided by this, so a 20-point move at the default 0.5 takes 40 s.
    /// Clamped to `[0.1, 2.0]`: never a step.
    #[serde(default = "d_mv_rate")]
    pub rate_per_sec: f64,
    #[serde(default = "d_mv_50")]
    pub calm_warm: u8,
    #[serde(default = "d_mv_50")]
    pub night: u8,
    #[serde(default = "d_mv_50")]
    pub unwind: u8,
    #[serde(default = "d_mv_60")]
    pub focus: u8,
    #[serde(default = "d_mv_68")]
    pub wake: u8,
    #[serde(default = "d_mv_70")]
    pub lift: u8,
    #[serde(default = "d_mv_70")]
    pub motion: u8,
}

fn d_true_mv() -> bool { true }
fn d_mv_rate() -> f64 { 0.5 }
fn d_mv_50() -> u8 { 50 }
fn d_mv_60() -> u8 { 60 }
fn d_mv_68() -> u8 { 68 }
fn d_mv_70() -> u8 { 70 }

/// Bounds of [`MoodVolumeConfig::rate_per_sec`].
pub const MOOD_VOLUME_RATE_MIN: f64 = 0.1;
pub const MOOD_VOLUME_RATE_MAX: f64 = 2.0;

impl Default for MoodVolumeConfig {
    fn default() -> Self {
        Self {
            enable: true,
            rate_per_sec: d_mv_rate(),
            calm_warm: 50,
            night: 50,
            unwind: 50,
            focus: 60,
            wake: 68,
            lift: 70,
            motion: 70,
        }
    }
}

impl MoodVolumeConfig {
    /// TOTAL: a non-finite rate takes the default, a finite one is clamped into
    /// its bounds, and every target is capped at 100.
    pub fn normalize(&mut self) {
        if !self.rate_per_sec.is_finite() {
            self.rate_per_sec = d_mv_rate();
        }
        self.rate_per_sec = self.rate_per_sec.clamp(MOOD_VOLUME_RATE_MIN, MOOD_VOLUME_RATE_MAX);
        for t in [
            &mut self.calm_warm,
            &mut self.night,
            &mut self.unwind,
            &mut self.focus,
            &mut self.wake,
            &mut self.lift,
            &mut self.motion,
        ] {
            *t = (*t).min(100);
        }
    }

    /// The target level for a need.
    pub fn target(&self, mood: crate::intelligence::Mood) -> u8 {
        use crate::intelligence::Mood;
        match mood {
            Mood::CalmWarm => self.calm_warm,
            Mood::Night => self.night,
            Mood::Unwind => self.unwind,
            Mood::Focus => self.focus,
            Mood::Wake => self.wake,
            Mood::Lift => self.lift,
            Mood::Motion => self.motion,
        }
    }

    /// The ramp length for a move of `delta` setvol points at the bounded rate.
    pub fn ramp(&self, delta: u8) -> std::time::Duration {
        let rate = self.rate_per_sec.clamp(MOOD_VOLUME_RATE_MIN, MOOD_VOLUME_RATE_MAX);
        std::time::Duration::try_from_secs_f64(f64::from(delta) / rate).unwrap_or(std::time::Duration::ZERO)
    }
}

/// The two outbound sources of [`crate::beyond`].
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct DiscoveryConfig {
    #[serde(default = "d_radio_browser_base")]
    pub radio_browser: String,
    #[serde(default = "d_nts_mixtapes")]
    pub nts_mixtapes: String,
}

impl Default for DiscoveryConfig {
    fn default() -> Self {
        DiscoveryConfig { radio_browser: d_radio_browser_base(), nts_mixtapes: d_nts_mixtapes() }
    }
}

fn d_radio_browser_base() -> String {
    crate::beyond::RADIO_BROWSER_BASE.to_string()
}

fn d_nts_mixtapes() -> String {
    crate::beyond::NTS_MIXTAPES_URL.to_string()
}

/// One `[[stream]]` entry: how to NAME and DRAW a raw stream the outside catalogues
/// cannot (or name badly). Matched against the playing url by `url` (exact, else the
/// longest url prefix at a path boundary) or, failing that, by `host` (exact host
/// equality). An entry with neither selector, or with neither `name` nor `logo`,
/// matches nothing and is dropped at load.
///
/// `logo` is either an `https://` image url (fetched through the bounded remote cover
/// path) or an ABSOLUTE local file path. A local path is the only file the cover
/// serving will ever read off disk, so it is validated here once: absolute, no `..`
/// component, a raster image extension. A logo that fails validation is dropped with a
/// warning and the entry keeps its name.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct StreamConfig {
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub logo: Option<String>,
}

/// What a validated `logo` value is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamLogo {
    /// A remote image url (https, or http loopback for tests).
    Url(String),
    /// A local image file, validated by [`validate_logo_path`].
    File(PathBuf),
}

/// The image extensions a local logo may carry: the raster formats an MPD art client
/// and the GNOME MPRIS widget can both decode. An allowlist, so a config typo can never
/// turn the cover path into a reader of an arbitrary file.
pub const LOGO_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp", "gif"];

/// Validate a local logo path: absolute, free of `..` (and `.`) components, ending in
/// an allowed image extension. Pure and lexical (no filesystem access), so the read
/// path can re-run it as a cheap second gate.
pub fn validate_logo_path(raw: &str) -> Option<PathBuf> {
    use std::path::Component;
    let p = PathBuf::from(raw.trim());
    if !p.is_absolute() {
        return None;
    }
    if p.components().any(|c| matches!(c, Component::ParentDir | Component::CurDir)) {
        return None;
    }
    let ext = p.extension()?.to_str()?.to_ascii_lowercase();
    LOGO_EXTENSIONS.contains(&ext.as_str()).then_some(p)
}

impl StreamConfig {
    /// Classify `logo`: an `http(s)://` value is a url, anything else must pass
    /// [`validate_logo_path`]. `None` for an absent or invalid logo.
    pub fn parsed_logo(&self) -> Option<StreamLogo> {
        let raw = self.logo.as_deref()?.trim();
        if raw.starts_with("https://") || raw.starts_with("http://") {
            return Some(StreamLogo::Url(raw.to_string()));
        }
        validate_logo_path(raw).map(StreamLogo::File)
    }

    fn normalize_list(list: &mut Vec<StreamConfig>) {
        let blank = |s: &Option<String>| s.as_deref().map_or(true, |v| v.trim().is_empty());
        for e in list.iter_mut() {
            if !blank(&e.logo) && e.parsed_logo().is_none() {
                tracing::warn!("[[stream]] logo is neither an http(s) url nor a valid absolute image path; ignoring it");
                e.logo = None;
            }
        }
        list.retain(|e| {
            let keep = !(blank(&e.url) && blank(&e.host)) && !(blank(&e.name) && blank(&e.logo));
            if !keep {
                tracing::warn!("[[stream]] entry needs a url or host and a name or logo; ignoring it");
            }
            keep
        });
    }
}

/// `[tape]` config for THE TAPE ([`crate::tape`]): the rolling cache of retroactively
/// captured stream audio a `mark` press keeps when audio is the only thing that can still
/// help.
///
/// A ROLLING CACHE, NOT AN ARCHIVE, and that framing is what makes the budget honest: he
/// acts on a segment the next morning or he does not, and if he has not acted in ten
/// weeks the ledger row is still there and the sound is gone. A row outliving its audio is
/// designed for, not a defect.
#[derive(Debug, Clone, Deserialize)]
pub struct TapeConfig {
    /// Master switch. Default TRUE: this is substrate, and an untested branch is how a
    /// feature rots. The safety bound is `max_bytes`, not the flag.
    #[serde(default = "d_tape_enable")]
    pub enable: bool,
    /// Where segments live. `None` resolves to `<state_dir>/tape`, the same shape
    /// `[heard].dir` uses.
    ///
    /// It must be a DEDICATED directory, and the tape enforces that rather than trusting
    /// it: `tape::sweep` deletes every `.mkv` without a matching `.toml` and every `.toml`
    /// without a matching `.mkv`, because that is what an interrupted commit looks like.
    /// Pointed at, say, a videos folder it would take the lot on the first press. So the
    /// daemon claims the root with a `.hypodj-tape` marker at startup and REFUSES a
    /// non-empty directory that carries none, running without the tape instead - the same
    /// guard `[store].dir` has.
    ///
    /// It MUST NOT be inside the offline store's directory, for the reason `[heard].dir`
    /// records: the store owns its root EXCLUSIVELY and its reconciler deletes everything
    /// in it that is not a valid cached song. Its `scan_dir` is also non-recursive and
    /// skips subdirectories, so a nested tape directory would be invisible to the index
    /// while sitting in a root that deletes strangers. A SIBLING, always.
    ///
    /// It must additionally contain no `"`, `\` or newline: mpv's flat command syntax
    /// C-unescapes inside double quotes, so such a path is mangled rather than merely
    /// risky. `main.rs` validates that once at resolution and disables the tape rather
    /// than handing mpv an ambiguous string.
    #[serde(default)]
    pub dir: Option<PathBuf>,
    /// Hard byte budget for captured AUDIO. Oldest-first eviction by press time runs
    /// BEFORE each dump as well as after each commit, so the budget is enforced by making
    /// room rather than by observing the disk. Pinned segments (`heard keep <n>`) still
    /// COUNT against it - a budget that excludes pins lies - but are never deleted; if
    /// pins alone exceed it, the sweep warns and the next press is refused honestly.
    ///
    /// The default arithmetic, stated so it can be checked rather than trusted: at NTS
    /// mp3's 32.2 KB/s a 300 s window is 9.66 MB, so 2 GiB is about 222 segments. At five
    /// presses an evening with roughly two discarded on a successful star, that is about
    /// seventy evenings - call it ten weeks, NOT four months. It is also 2.3% of the
    /// ~85 GiB free on a 91%-full disk the offline store still intends to eat 5.77 GiB of.
    #[serde(default = "d_tape_max_bytes")]
    pub max_bytes: u64,
    /// How many seconds of PAST a press asks for. Generous on purpose (Rule 0: dump wide,
    /// refine on disk); the actual span is clamped to what mpv's cache really holds.
    #[serde(default = "d_tape_back_secs")]
    pub back_secs: u64,
    /// The hard span cap per dump, seconds. Bounds BOTH disk per press and the actor's
    /// blocking time per dump: 1200 s of NTS mp3 is about 47 MB, roughly 135 ms of
    /// non-pumped event loop at the measured ~350 MB/s. Applied ON the actor after the
    /// cache-state read, so neither a config typo nor a caller can widen it.
    #[serde(default = "d_tape_max_secs")]
    pub max_secs: u64,
}

pub const DEFAULT_TAPE_ENABLE: bool = true;
/// 2 GiB - about 222 segments at NTS mp3's 300 s window, roughly ten weeks of use.
pub const DEFAULT_TAPE_MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;
pub const DEFAULT_TAPE_BACK_SECS: u64 = 300;
pub const DEFAULT_TAPE_MAX_SECS: u64 = 1200;

/// Hard floor on `tape.max_bytes`, 64 MiB (mirroring [`STORE_MIN_MAX_BYTES`]). Below one
/// segment plus slack the sweep would evict every press immediately after taking it, so
/// the feature could not function at all. Clamp up, never reject.
pub const TAPE_MIN_MAX_BYTES: u64 = 64 * 1024 * 1024;

/// Hard floor on `tape.back_secs`, 30 s. Shorter than this and a press would routinely
/// resolve below `tape::TAPE_MIN_SECS` and be refused for a reason the human did not
/// choose.
pub const TAPE_MIN_BACK_SECS: u64 = 30;

/// Hard floor on `tape.max_secs`, 60 s. It must never sit BELOW `back_secs`' own floor,
/// or the cap would silently void every window the back-ask produced.
pub const TAPE_MIN_MAX_SECS: u64 = 60;

fn d_tape_enable() -> bool {
    DEFAULT_TAPE_ENABLE
}
fn d_tape_max_bytes() -> u64 {
    DEFAULT_TAPE_MAX_BYTES
}
fn d_tape_back_secs() -> u64 {
    DEFAULT_TAPE_BACK_SECS
}
fn d_tape_max_secs() -> u64 {
    DEFAULT_TAPE_MAX_SECS
}

/// MANUAL (not derived), the [`StoreConfig`] / [`HeardConfig`] rule: a derived `Default`
/// would give `enable = false, max_bytes = 0, back_secs = 0` to everyone who never wrote
/// the section - the tape silently off and, worse, silently zero-budget. The parity test
/// below is what keeps this true.
impl Default for TapeConfig {
    fn default() -> Self {
        Self {
            enable: DEFAULT_TAPE_ENABLE,
            dir: None,
            max_bytes: DEFAULT_TAPE_MAX_BYTES,
            back_secs: DEFAULT_TAPE_BACK_SECS,
            max_secs: DEFAULT_TAPE_MAX_SECS,
        }
    }
}

impl TapeConfig {
    /// Floor-clamp at LOAD time, logging every correction. TOTAL - there is no input for
    /// which this can fail or panic, including `0` and `u64::MAX` on every knob.
    pub fn normalize(&mut self) {
        if self.max_bytes < TAPE_MIN_MAX_BYTES {
            tracing::warn!(
                configured = self.max_bytes,
                floor = TAPE_MIN_MAX_BYTES,
                "tape.max_bytes below the 64 MiB floor; clamping up (below one segment the sweep would evict every press)"
            );
            self.max_bytes = TAPE_MIN_MAX_BYTES;
        }
        if self.back_secs < TAPE_MIN_BACK_SECS {
            tracing::warn!(
                configured = self.back_secs,
                floor = TAPE_MIN_BACK_SECS,
                "tape.back_secs below the floor; clamping up"
            );
            self.back_secs = TAPE_MIN_BACK_SECS;
        }
        if self.max_secs < TAPE_MIN_MAX_SECS {
            tracing::warn!(
                configured = self.max_secs,
                floor = TAPE_MIN_MAX_SECS,
                "tape.max_secs below the floor; clamping up (a cap under the back-ask would void every window)"
            );
            self.max_secs = TAPE_MIN_MAX_SECS;
        }
    }
}

/// `[heard]` config for the HEARD LEDGER ([`crate::heard`]): the append-only record of
/// ICY titles, recognition outcomes and MARK presses, plus its `heard` read-back.
///
/// The write path is an unbounded mpsc to a dedicated `O_APPEND` task, so the ledger
/// can never touch the director spine and there is no sync/fsync knob to expose here.
#[derive(Debug, Clone, Deserialize)]
pub struct HeardConfig {
    /// Master switch. Default TRUE: this is substrate, and an untested branch is how
    /// a feature rots.
    #[serde(default = "d_heard_enable")]
    pub enable: bool,
    /// Where session files live. `None` resolves to `<state_dir>/heard`, mirroring how
    /// `store.dir` is resolved.
    ///
    /// It MUST NOT be inside the offline store's directory: the store owns its root
    /// EXCLUSIVELY and its reconciler deletes everything in it that is not a valid
    /// cached song, so a ledger file there would be swept as an orphan. The default
    /// sits beside `resume.toml` at the state-dir root for exactly that reason.
    #[serde(default)]
    pub dir: Option<PathBuf>,
    /// How many past session files to keep. The oldest are removed by the ledger task
    /// on its first blocking hop, before the first write, so the record cannot grow
    /// without bound in the user's home. Floored to [`HEARD_MIN_KEEP_SESSIONS`] so a
    /// `0` can never empty the directory.
    #[serde(default = "d_heard_keep_sessions")]
    pub keep_sessions: u32,
    /// The window over which the RENDER collapses repeated titles, seconds. The FILE
    /// logs every occurrence faithfully; only the view curates. A window rather than
    /// adjacency because real duplicates are interleaved A,B,A,B, which
    /// consecutive-dedupe suppresses none of.
    #[serde(default = "d_heard_dedupe_window_secs")]
    pub dedupe_window_secs: u64,
}

pub const DEFAULT_HEARD_ENABLE: bool = true;
pub const DEFAULT_HEARD_KEEP_SESSIONS: u32 = 30;
pub const DEFAULT_HEARD_DEDUPE_WINDOW_SECS: u64 = 1800;

/// Hard floor on `heard.keep_sessions`. Zero would mean the sweep deletes the session
/// it just opened, so the ledger would silently record nothing - clamp up, never
/// reject (the [`FadeConfig::normalize`] posture).
pub const HEARD_MIN_KEEP_SESSIONS: u32 = 1;

fn d_heard_enable() -> bool {
    DEFAULT_HEARD_ENABLE
}
fn d_heard_keep_sessions() -> u32 {
    DEFAULT_HEARD_KEEP_SESSIONS
}
fn d_heard_dedupe_window_secs() -> u64 {
    DEFAULT_HEARD_DEDUPE_WINDOW_SECS
}

/// MANUAL (not derived), the [`StoreConfig`] rule: a derived `Default` would give
/// `enable = false, keep_sessions = 0` to everyone who never wrote the section, which
/// is the exact opposite of the intent. The parity test below keeps this true.
/// `[features]`: where the measured per-song feature files live.
#[derive(Debug, Clone, Deserialize)]
pub struct FeaturesConfig {
    /// Master switch. Default TRUE; an absent directory is simply an empty store.
    #[serde(default = "d_heard_enable")]
    pub enable: bool,
    /// `None` resolves to `<state_dir>/features`. Like `heard.dir`, it MUST NOT be
    /// inside the offline store's directory (the reconciler sweeps unknown files).
    #[serde(default)]
    pub dir: Option<PathBuf>,
}

impl Default for FeaturesConfig {
    fn default() -> Self {
        FeaturesConfig { enable: true, dir: None }
    }
}

impl Default for HeardConfig {
    fn default() -> Self {
        Self {
            enable: DEFAULT_HEARD_ENABLE,
            dir: None,
            keep_sessions: DEFAULT_HEARD_KEEP_SESSIONS,
            dedupe_window_secs: DEFAULT_HEARD_DEDUPE_WINDOW_SECS,
        }
    }
}

impl HeardConfig {
    /// Floor-clamp at LOAD time, logging the correction. TOTAL - there is no input for
    /// which this can fail or panic.
    pub fn normalize(&mut self) {
        if self.keep_sessions < HEARD_MIN_KEEP_SESSIONS {
            tracing::warn!(
                configured = self.keep_sessions,
                floor = HEARD_MIN_KEEP_SESSIONS,
                "heard.keep_sessions below the floor; clamping up (0 would delete the session it just opened)"
            );
            self.keep_sessions = HEARD_MIN_KEEP_SESSIONS;
        }
    }
}

/// `[store]` config for the OFFLINE AUDIO STORE ([`crate::store`]): the on-disk
/// mirror that lets starred songs and the upcoming queue window play from local
/// bytes when the server is slow, flaky, or gone.
///
/// Only `/rest/download` ORIGINALS are ever stored, which is why there is no
/// format/bitrate knob here: the store mirrors exactly what the server holds, so
/// a server-side transcoding change cannot invalidate a cached file. The
/// metadata-client timeouts that bound "transient failure" are hardcoded consts
/// in `subsonic.rs`, not config.
#[derive(Debug, Clone, Deserialize)]
pub struct StoreConfig {
    /// Master switch. Additionally disabled when no state dir resolves (neither
    /// `store.dir` nor `restart.state_dir` nor `$STATE_DIRECTORY`) - resume's
    /// posture: warn and run without it, never fail to start.
    #[serde(default = "d_store_enable")]
    pub enable: bool,
    /// Where the store lives. `None` resolves to `<state_dir>/store`, mirroring
    /// how `restart.state_dir` is resolved. An override MUST sit on the same
    /// filesystem as its own temp files (they are siblings), because the atomic
    /// rename that commits a download is not atomic across filesystems.
    ///
    /// THE DIRECTORY IS OWNED EXCLUSIVELY: the store converges it by DELETING
    /// everything in it that is not a valid cached song, so it must be a dedicated
    /// directory and never the state dir, a music library, or a home directory.
    /// That is enforced, not merely documented - the store adopts only an EMPTY
    /// directory (marking it) or one it already marked, and refuses any other,
    /// running without a store rather than deleting a byte of it.
    #[serde(default)]
    pub dir: Option<PathBuf>,
    /// SOFT byte budget for stored AUDIO (originals, so FLACs count full) - the
    /// absolute cap, never the whole rule.
    ///
    /// The EFFECTIVE budget each pass is
    /// `min(max_bytes, (free + own) - reserve)`, measured from the store
    /// filesystem itself (see [`crate::store::derive_budget`]). So this knob can
    /// only ever LOWER what the store uses: when the disk fills, the effective
    /// budget falls below it and the store hands space back. That is what makes
    /// "hypodj cannot fill the disk" a property rather than a hope, and it is why
    /// the number here could be raised without a new knob.
    ///
    /// Over budget, the store evicts in ONE order: opportunistic entries by oldest
    /// `last_played`, then whole pin groups from the tail of the pin frontier
    /// backwards. Nothing is exempt any more - a pin set that alone exceeds the
    /// budget is DEFERRED by name (the `store` verb lists which albums), rather
    /// than silently halting forever.
    ///
    /// Floored to [`STORE_MIN_MAX_BYTES`] at load: below that the budget cannot
    /// hold even a couple of FLAC originals, so eviction would thrash against
    /// every download instead of bounding anything. The DERIVED budget is
    /// deliberately allowed below that floor, including to zero - "the disk is
    /// nearly full" must beat "the store would like at least 64 MiB".
    #[serde(default = "d_store_max_bytes")]
    pub max_bytes: u64,
    /// How many UPCOMING queue Song entries beyond the current one join the
    /// desired set, so an ordinary end-of-track advance is a disk open rather than
    /// a network fetch. `0` disables queue-ahead downloads (pins still apply).
    ///
    /// UNSET (the default) follows `continuation.lookahead`, so every row autofill
    /// keeps ahead is mirrored before playback reaches it - see
    /// [`StoreConfig::effective_queue_ahead`]. A value written here wins as written.
    #[serde(default)]
    pub queue_ahead: Option<u32>,
    /// Cadence of the FULL reconcile pass (directory scan + one `getStarred2` +
    /// fingerprint verdicts), seconds. Floored to
    /// [`STORE_MIN_SYNC_INTERVAL_SECS`] so no config typo can turn the reconciler
    /// into a busy loop against the server. Star flips kick a full pass; window
    /// changes, suspect marks, and skip pins kick a LIGHT pass immediately, so
    /// this cadence is not the latency of anything the user is waiting for.
    #[serde(default = "d_store_sync_interval_secs")]
    pub sync_interval_secs: u64,
    /// Whether the `getStarred2` song set is the authoritative PIN set - the
    /// hearted-songs-work-offline promise. With this false the store still mirrors
    /// the queue window opportunistically, but nothing is protected from eviction
    /// beyond the window itself.
    #[serde(default = "d_store_pin_starred")]
    pub pin_starred: bool,
}

pub const DEFAULT_STORE_ENABLE: bool = true;
/// 16 GiB, and the sizing is MEASURED rather than guessed.
///
/// The union of one real user's three starred kinds (47 songs, 36 albums, 1
/// artist) is 347 unique tracks. Per stored original the live store gives a
/// median of 31 MiB and a mean of 37 MiB - not the ~22 MB this constant used to
/// claim - so that union is about 12.3 GiB. 16 GiB covers it plus roughly 25 %
/// for stars added before anyone looks at this number again.
///
/// It is a CAP, not an allocation: nothing is written until it is wanted, and the
/// free-space clamp above ([`StoreConfig::max_bytes`]) can pull the effective
/// budget below it at any moment.
pub const DEFAULT_STORE_MAX_BYTES: u64 = 17_179_869_184;
/// The shortest window an UNSET `store.queue_ahead` follows the lookahead down to: a
/// hand-built queue deserves prefetching even with autofill's lookahead at 0.
pub const STORE_QUEUE_AHEAD_FLOOR: u32 = 3;
/// The longest window an UNSET `store.queue_ahead` follows the lookahead up to. Window
/// downloads are not budget-gated and window rows are never evicted, so a long lookahead
/// (a number about what the queue SHOWS) must not silently become that many originals.
pub const STORE_QUEUE_AHEAD_CEILING: u32 = 10;
pub const DEFAULT_STORE_SYNC_INTERVAL_SECS: u64 = 900;
pub const DEFAULT_STORE_PIN_STARRED: bool = true;

/// Hard floor on `store.max_bytes`, 64 MiB. A budget smaller than a couple of
/// originals makes every download immediately over-cap, so the store would
/// download-then-evict forever instead of bounding disk use. Clamp up, never
/// reject (the [`FadeConfig::normalize`] posture).
pub const STORE_MIN_MAX_BYTES: u64 = 64 * 1024 * 1024;

/// Hard floor on `store.sync_interval_secs`, 60s. The full pass costs a directory
/// scan plus a `getStarred2` round trip; below a minute a typo (`= 1`) would hammer
/// the server and starve the runtime for no gain, since every latency-sensitive
/// trigger is already a kick, not a tick.
pub const STORE_MIN_SYNC_INTERVAL_SECS: u64 = 60;

fn d_store_enable() -> bool {
    DEFAULT_STORE_ENABLE
}
fn d_store_max_bytes() -> u64 {
    DEFAULT_STORE_MAX_BYTES
}
fn d_store_sync_interval_secs() -> u64 {
    DEFAULT_STORE_SYNC_INTERVAL_SECS
}
fn d_store_pin_starred() -> bool {
    DEFAULT_STORE_PIN_STARRED
}

/// MANUAL (not derived) so a MISSING `[store]` section - which the top-level
/// `#[serde(default)]` fills from `Default` - is byte-identical to an EMPTY
/// `[store]` section. A derived `Default` would give `enable = false`,
/// `max_bytes = 0`: the store silently off for everyone who
/// never wrote the section, which is the exact opposite of the intent. This is the
/// [`ContinuationConfig`] rule; the parity test below is what keeps it true.
impl Default for StoreConfig {
    fn default() -> Self {
        Self {
            enable: DEFAULT_STORE_ENABLE,
            dir: None,
            max_bytes: DEFAULT_STORE_MAX_BYTES,
            queue_ahead: None,
            sync_interval_secs: DEFAULT_STORE_SYNC_INTERVAL_SECS,
            pin_starred: DEFAULT_STORE_PIN_STARRED,
        }
    }
}

impl StoreConfig {
    /// How many upcoming rows the store window covers, given the autofill `lookahead` in
    /// force: the configured `queue_ahead` verbatim, else the lookahead within
    /// [`STORE_QUEUE_AHEAD_FLOOR`] and [`STORE_QUEUE_AHEAD_CEILING`].
    pub fn effective_queue_ahead(&self, lookahead: u32) -> u32 {
        self.queue_ahead
            .unwrap_or_else(|| lookahead.clamp(STORE_QUEUE_AHEAD_FLOOR, STORE_QUEUE_AHEAD_CEILING))
    }

    /// Floor-clamp the two knobs whose out-of-range values are pathological rather
    /// than merely odd, at LOAD time, logging any correction (the
    /// [`FadeConfig::normalize`] posture: clamp up, never reject, never panic).
    /// TOTAL - there is no input for which this can fail.
    pub fn normalize(&mut self) {
        if self.max_bytes < STORE_MIN_MAX_BYTES {
            tracing::warn!(
                configured = self.max_bytes,
                floor = STORE_MIN_MAX_BYTES,
                "store.max_bytes below the 64 MiB floor; clamping up"
            );
            self.max_bytes = STORE_MIN_MAX_BYTES;
        }
        if self.sync_interval_secs < STORE_MIN_SYNC_INTERVAL_SECS {
            tracing::warn!(
                configured = self.sync_interval_secs,
                floor = STORE_MIN_SYNC_INTERVAL_SECS,
                "store.sync_interval_secs below the 60s floor; clamping up"
            );
            self.sync_interval_secs = STORE_MIN_SYNC_INTERVAL_SECS;
        }
    }
}

/// `[recognize]` config for AUTO now-playing recognition of no-ICY streams (task
/// bspk8v5). When a raw stream becomes current and no usable ICY metadata arrives
/// within a short grace window, the daemon auto-fires the same songrec identify path
/// the manual `identify` verb uses, so a Shazam-matchable stream names itself in the
/// now-playing surfaces without a manual verb. ICY still WINS when present; this is
/// the no-ICY fallback. Rate-limited (min interval + no-match backoff + single-flight)
/// so it never hammers the Shazam endpoint.
#[derive(Debug, Clone, Deserialize)]
pub struct RecognizeConfig {
    /// Auto-identify. Recognition sends an audio fingerprint to Shazam, so it runs
    /// only while the third-party path `identify` is turned on (`djc egress enable
    /// identify`; docs/design/egress.md). Unset (the default): auto-identify runs
    /// whenever `identify` is on. `false`: never automatically, only on an ask.
    /// `true` written out loud is an OLD explicit opt-in, honoured as "on (from
    /// config)" until the consent file says otherwise.
    #[serde(default)]
    pub auto: Option<bool>,
    /// The re-identify cadence, seconds: on a long-running stream the airing track
    /// changes with no boundary signal, so a hit schedules the next attempt this far
    /// out. Floor-clamped to `RECOGNIZE_MIN_INTERVAL_SECS` at load so no config typo
    /// can produce a tight loop. A miss backs off over this, and the two miss KINDS
    /// back off differently: a CONTENT miss (Shazam reached, no match) caps at ONE
    /// doubling (interval * 2 flat), while a TRANSPORT failure keeps the full
    /// exponential up to interval * 8. The split exists because an all-miss mixtape
    /// evening on the fused curve produced 40 minutes of deafness, and a content miss
    /// says nothing about whether the NEXT track is recognizable.
    #[serde(default = "d_recognize_interval_secs")]
    pub interval_secs: u64,
}

pub const DEFAULT_RECOGNIZE_INTERVAL_SECS: u64 = 300;

/// The hard floor on the auto-identify interval, seconds. Comfortably above the 40s
/// per-attempt ceiling (`recognize::RECOGNIZE_TIMEOUT`) so even a config typo of
/// `interval_secs = 1` cannot make the cadence collide with an in-flight attempt.
pub const RECOGNIZE_MIN_INTERVAL_SECS: u64 = 60;

fn d_recognize_interval_secs() -> u64 {
    DEFAULT_RECOGNIZE_INTERVAL_SECS
}

impl Default for RecognizeConfig {
    fn default() -> Self {
        Self {
            auto: None,
            interval_secs: DEFAULT_RECOGNIZE_INTERVAL_SECS,
        }
    }
}

impl RecognizeConfig {
    /// Floor-clamp the interval at LOAD time so an out-of-range TOML value can never
    /// produce a Shazam-hammering cadence downstream (mirrors [`FadeConfig::normalize`]).
    pub fn normalize(&mut self) {
        if self.interval_secs < RECOGNIZE_MIN_INTERVAL_SECS {
            self.interval_secs = RECOGNIZE_MIN_INTERVAL_SECS;
        }
    }
}

/// The end-of-queue CONTINUATION behavior when the play queue drains and the
/// runtime `continuation on|off` toggle is armed. Two disjoint mechanisms share
/// the ONE arming toggle; this config field selects which one fires.
///
/// - `Radio` (the default, back-compat): flow into a configured online radio
///   station (a raw stream) - the original slice-1/slice-2 behavior.
/// - `Autofill`: append real LIBRARY tracks similar to the recency seed so the
///   music keeps going from the user's own library (they scrobble, seek, carry
///   full metadata, and re-autofill on each subsequent true-drain).
///
/// `#[serde(rename_all = "lowercase")]` so the TOML value is `mode = "radio"` /
/// `mode = "autofill"`. Every existing config (station-only or no `[continuation]`
/// section at all) deserializes to `Radio`, so the radio path is byte-identical to
/// today; `mode = "autofill"` is the only way to switch.
#[derive(Debug, Clone, Copy, PartialEq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ContinuationMode {
    /// Flow into the configured radio station (the back-compat default).
    #[default]
    Radio,
    /// Append similar LIBRARY songs from the user's own library.
    Autofill,
}

/// `[continuation]` config for the end-of-queue continuation feature: when the
/// play queue drains, either flow into a configured online radio station (`mode =
/// "radio"`, the default) OR append similar library tracks (`mode = "autofill"`)
/// instead of stopping silent. This holds the station identity and the mode
/// selector; the runtime on/off arming is a persisted toggle (`continuation
/// on|off`), default OFF, so the feature is never surprising - it does nothing
/// until it is explicitly armed.
#[derive(Debug, Clone, Deserialize)]
pub struct ContinuationConfig {
    /// The continuation station: either a saved Navidrome internet-radio station
    /// NAME (resolved to its stream URL via `getInternetRadioStations`) or an
    /// absolute `http(s)://` stream URL used directly. `None` (unset) means the
    /// radio path is off - the deck ends stopped at end-of-queue as it does today.
    /// Ignored when `mode = "autofill"` (autofill seeds from the library, not a
    /// station).
    #[serde(default)]
    pub station: Option<String>,
    /// Which continuation mechanism fires at the drain edge (radio | autofill).
    /// Defaults to `Radio` so every pre-existing config keeps its exact behavior.
    #[serde(default)]
    pub mode: ContinuationMode,
    /// How many similar library tracks an `autofill` refill appends per true-drain
    /// (the target count after dedup shrinkage; the fetch over-fetches 2x). Unused
    /// in `radio` mode. Default 20.
    #[serde(default = "d_autofill_count")]
    pub autofill_count: u32,
    /// How many tracks to keep AHEAD of the play position, so an armed walk is visible
    /// in the up-next list instead of materialising one track at a time at the drain
    /// edge. `0` restores the old drain-edge-only behavior exactly. Unused in `radio`
    /// mode. Default 5 - enough to see where the walk is going without the queue
    /// running far ahead of what you would actually sit through.
    #[serde(default = "d_lookahead")]
    pub lookahead: u32,
}

/// Manual (not derived) so a MISSING `[continuation]` section - which the top-level
/// `#[serde(default)]` fills from `Default` - matches the per-field serde defaults: a
/// derived `Default` would give `autofill_count = 0` (a zero-length refill), so spell
/// it out to keep the no-section case byte-identical to an empty `[continuation]`.
impl Default for ContinuationConfig {
    fn default() -> Self {
        Self {
            station: None,
            mode: ContinuationMode::Radio,
            autofill_count: d_autofill_count(),
            lookahead: d_lookahead(),
        }
    }
}

pub const DEFAULT_AUTOFILL_COUNT: u32 = 20;

fn d_autofill_count() -> u32 {
    DEFAULT_AUTOFILL_COUNT
}

pub const DEFAULT_LOOKAHEAD: u32 = 5;

fn d_lookahead() -> u32 {
    DEFAULT_LOOKAHEAD
}

/// `[restart]` config for the smooth-restart (sleep-fade-out on SIGTERM + resume
/// state + wake-ramp-in) feature. All fields optional.
#[derive(Debug, Clone, Deserialize)]
pub struct RestartConfig {
    /// Where the resume state file (`resume.toml`) lives. When `None` the daemon
    /// reads `$STATE_DIRECTORY` (set by systemd `StateDirectory=`) at startup;
    /// if neither is present, resume is disabled (safe cold start). This is NEVER
    /// the RuntimeDirectory (/run tmpfs is wiped on stop, defeating SIGKILL
    /// resume) - it must be a persistent location.
    #[serde(default)]
    pub state_dir: Option<PathBuf>,
    /// Coarse periodic checkpoint cadence, seconds (refreshes only elapsed while a
    /// track is live). Edge events (track/state/queue changes) checkpoint
    /// immediately regardless.
    #[serde(default = "d_checkpoint_secs")]
    pub checkpoint_secs: u64,
}

pub const DEFAULT_CHECKPOINT_SECS: u64 = 12;

fn d_checkpoint_secs() -> u64 {
    DEFAULT_CHECKPOINT_SECS
}

impl Default for RestartConfig {
    fn default() -> Self {
        Self {
            state_dir: None,
            checkpoint_secs: DEFAULT_CHECKPOINT_SECS,
        }
    }
}

/// Tunable knobs for the volume-envelope (fade) primitive. Defaults are the
/// research-backed constants below; both [`crate::fade::FadeSpec::new`] (via the
/// handler) and the `fade` DSL parser read from this ONE struct, so wiring a
/// per-user TOML override is a one-line change. See the fade-design-spec /
/// config-knobs memories for the rationale behind each default.
#[derive(Debug, Clone, Deserialize)]
pub struct FadeConfig {
    /// Hard floor on the length of any single-gain transition, ms. Startle
    /// re-emerges below ~200 ms; the design floor is 250 ms and it applies to EVERY
    /// transition incl user nudges. It bounds the whole ramp, not each step.
    #[serde(default = "d_min_slew_ms")]
    pub min_slew_ms: u64,
    /// Max per-step dB delta for a sub-JND fade (sleep-safe, imperceptible).
    #[serde(default = "d_step_db")]
    pub step_size_db: f64,
    /// The non-zero low floor for a wind-down fade (does NOT reach silence).
    /// Reachable from the DSL as `fade to floor` (see the handler): a deliberate
    /// wind-down to this level that leaves playback running, distinct from
    /// `fade out` which ramps all the way to silence + stops. Normalized into
    /// `(synth_floor_db, wake_ceiling_db)` by [`FadeConfig::normalize`].
    #[serde(default = "d_floor_db")]
    pub floor_level_db: f64,
    /// The perceptual synth floor: at/below it the signal is treated as silence
    /// (mpv volume 0). Keeps the dB domain finite (never -inf).
    #[serde(default = "d_synth_floor")]
    pub synth_floor_db: f64,
    /// The comfort ceiling a wake ramp-in must never overshoot (0 dB == vol 100).
    #[serde(default = "d_ceiling_db")]
    pub wake_ceiling_db: f64,
    /// Longest step interval of a single-gain fade, ms. [`crate::fade::FadeSpec::new`]
    /// holds it inside `[FADE_MIN_TICK, FADE_MAX_TICK]` (20-50 ms); the player
    /// interpolates between steps, so the tick shapes the ramp, not its smoothness.
    #[serde(default = "d_tick_ms")]
    pub tick_ms: u64,
    /// Default duration of a sleep-stop fade to silence, seconds. RESERVED and
    /// consumed by the P1 sleep-timer executor (the scheduled `fade out` a sleep
    /// timer fires); the immediate DSL `fade out` uses `winddown_fade_secs`. It
    /// is not silently ignored: [`FadeConfig::normalize`] reads and clamps it
    /// into `[min_slew, max_dur]` so a bad value is caught at load, not at P1.
    #[serde(default = "d_sleep_fade_s")]
    pub sleep_fade_secs: u64,
    /// Default duration of a wind-down `fade out` / `fade to`, seconds.
    #[serde(default = "d_winddown_s")]
    pub winddown_fade_secs: u64,
    /// Default duration of a wake `fade in` ramp, seconds.
    #[serde(default = "d_wake_s")]
    pub wake_ramp_secs: u64,
    /// Absolute ceiling on any fade duration, seconds (clamps a runaway request).
    #[serde(default = "d_max_dur_s")]
    pub max_dur_secs: u64,
    /// Duration of the DELIBERATE sleep-fade-out run on SIGTERM/SIGINT before the
    /// daemon exits, seconds. This is a deliberate (not sub-JND) fade at the 3
    /// dB/step cap, kept SHORT so it never slows a nixos-rebuild / service
    /// restart; the smooth-restart ramp-IN on the next start uses
    /// `restart_fade_secs` (NOT the long alarm `wake_ramp_secs`). Normalized into
    /// `[min_slew_s, max_dur_secs]`.
    #[serde(default = "d_shutdown_fade_s")]
    pub shutdown_fade_secs: u64,
    /// Duration of the smooth-restart ramp-IN, seconds: the counterpart to
    /// `shutdown_fade_secs`, run when the daemon RESTORES playback after a restart.
    /// A restart resume must come back QUICKLY, so this is short and DISTINCT from
    /// the gentle alarm `wake_ramp_secs` (8 min) - reusing that would leave the
    /// music barely audible for minutes after a rebuild.
    #[serde(default = "d_restart_fade_s")]
    pub restart_fade_secs: u64,
    /// Duration of the startle-safe transport pause/resume fade, SECONDS (a float,
    /// unlike the coarse `*_secs` knobs, so a sub-second nominal is expressible).
    /// On PAUSE the transport runs a short sub-JND fade to silence THEN pauses mpv
    /// (silent at the freeze, no click); on RESUME it unpauses from silence THEN
    /// ramps back to the prior level. Kept SHORT so pause feels responsive; the
    /// fade primitive still extends it as far as sub-JND startle safety requires.
    /// Normalized into `[min_slew_s, max_dur_secs]`.
    #[serde(default = "d_pause_fade_s")]
    pub pause_fade_secs: f64,
    /// Duration of the fade-out when the playing head goes away (`clear`, removing
    /// the last row), SECONDS. Deliberately longer than a pause: nothing was asked
    /// to stop NOW, the music is leaving. Normalized into `[min_slew_s, max_dur_secs]`.
    #[serde(default = "d_clear_fade_s")]
    pub clear_fade_secs: f64,
    /// Duration of the startle-safe USER-skip dip fade, SECONDS (a float, like
    /// `pause_fade_secs`). On a USER Next/Previous while playing, the transport
    /// runs a short DELIBERATE dip to silence, loads the target from silence, then
    /// ramps back to the baseline. Kept SHORT (default ~0.35s) so a skip feels
    /// responsive; the fade primitive still extends it as far as deliberate
    /// startle safety requires. Normalized into `[min_slew_s, max_dur_secs]`.
    #[serde(default = "d_skip_fade_s")]
    pub skip_fade_secs: f64,
    /// Duration of the graduated absolute-volume GLIDE fade, SECONDS (a float,
    /// like `pause_fade_secs`). A manual `setvol` / MPRIS Volume set GLIDES to the
    /// target over this span (never snaps), like a hand moving a knob. Distinct
    /// from `pause_fade_secs` so the setvol feel is tunable independently of the
    /// pause ramp. Kept SHORT (default ~0.4s); a large span (e.g. 0 -> 100) still
    /// extends past it via the deliberate 3 dB/step clamp so it stays startle-safe.
    /// Normalized into `[min_slew_s, max_dur_secs]`.
    #[serde(default = "d_glide_fade_s")]
    pub glide_fade_secs: f64,
    /// Length of the CROSSFADE on a user skip (Next/Previous/play-another), SECONDS.
    ///
    /// A crossfade is a different thing from `skip_fade_secs`, not a longer one: that
    /// knob times a DIP - down, swap, up - which is one song at a time however short it
    /// gets, while this one overlaps the two songs so the room never has a seam at all.
    /// Where both could apply the crossfade wins, and `0` turns it off and hands the
    /// skip back to the dip (which also happens with no second deck available).
    ///
    /// NOT clamped into `[min_slew, max_dur]` like the single-gain fades. Those bounds
    /// exist to keep the perceived LEVEL from moving too fast; an equal-power crossfade
    /// holds the level constant, so what governs here is musical taste - long enough to
    /// blend, short enough that a skip still feels like an answer.
    #[serde(default = "d_crossfade_skip_s")]
    pub crossfade_skip_secs: f64,
    /// Length of the crossfade at a NATURAL track boundary, SECONDS. `0` (the default)
    /// leaves ordinary track changes exactly as they are - gapless, and for two tracks
    /// that were recorded to run together that is strictly better than any blend. Opt in
    /// for the radio-style continuous feel.
    ///
    /// Consecutive tracks of the SAME ALBUM are never crossfaded whatever this says: the
    /// existing gapless advance already carries a segue across untouched, and blending
    /// one would be the one place this feature makes a record worse.
    #[serde(default = "d_crossfade_s")]
    pub crossfade_secs: f64,
    /// Step interval for a crossfade, MILLISECONDS - deliberately far finer than
    /// `tick_ms`.
    ///
    /// The coarse tick is a startle measure: it keeps the perceived level from lurching.
    /// A crossfade's perceived level does not move, so a coarse tick buys nothing there
    /// and costs the one artifact this envelope actually has - a ZIPPER, the audible
    /// staircase of the balance stepping between two sources. Two property writes per
    /// tick is cheap; audible stepping is not.
    #[serde(default = "d_crossfade_tick_ms")]
    pub crossfade_tick_ms: u64,
}

// Research-backed defaults (memory 01kxhjqr). Exposed as `pub const` so the fade
// DSL parser can reference the SAME source of truth as the serde defaults.
pub const DEFAULT_MIN_SLEW_MS: u64 = 250;
pub const DEFAULT_STEP_SIZE_DB: f64 = 0.75;
pub const DEFAULT_FLOOR_LEVEL_DB: f64 = -45.0;
pub const DEFAULT_SYNTH_FLOOR_DB: f64 = -60.0;
pub const DEFAULT_WAKE_CEILING_DB: f64 = 0.0;
pub const DEFAULT_TICK_MS: u64 = 25;
pub const DEFAULT_SLEEP_FADE_SECS: u64 = 480;
pub const DEFAULT_WINDDOWN_FADE_SECS: u64 = 300;
pub const DEFAULT_WAKE_RAMP_SECS: u64 = 480;
pub const DEFAULT_MAX_DUR_SECS: u64 = 1800;
pub const DEFAULT_SHUTDOWN_FADE_SECS: u64 = 6;
pub const DEFAULT_RESTART_FADE_SECS: u64 = 5;
pub const DEFAULT_PAUSE_FADE_SECS: f64 = 0.5;
pub const DEFAULT_CLEAR_FADE_SECS: f64 = 5.0;
pub const DEFAULT_SKIP_FADE_SECS: f64 = 0.35;
pub const DEFAULT_GLIDE_FADE_SECS: f64 = 0.4;
/// Long enough for two songs to genuinely overlap rather than butt-splice, short
/// enough that a skip still answers the press. Symfonium's own default sits here.
pub const DEFAULT_CROSSFADE_SKIP_SECS: f64 = 1.5;
/// OFF. A natural boundary is already gapless, and for an album that was sequenced to
/// run together gapless is the right answer - so this is a taste people opt into.
pub const DEFAULT_CROSSFADE_SECS: f64 = 0.0;
pub const DEFAULT_CROSSFADE_TICK_MS: u64 = 25;

/// Positive minimum for `step_size_db`. A `0` (or negative) step would divide by
/// zero in [`crate::fade::FadeSpec::new`]'s sub-JND path (`range / step_size` ->
/// +inf -> `u64::MAX` steps -> `Vec::with_capacity` / `Duration` overflow panic).
/// Floored to this so the divide is always well defined. Small enough to never
/// coarsen a real (>= default) configured step.
pub const MIN_STEP_SIZE_DB: f64 = 0.05;

/// Minimum headroom, in dB, the wake ceiling must sit above the synth floor. The
/// wind-down floor clamp uses `lo = synth_floor + 1` and `hi = ceiling - 1`; with
/// this margin (>= 2) `hi >= lo` always holds, so no `clamp(lo, hi)` can ever be
/// called with `lo > hi` (which `f64::clamp` panics on).
const CEILING_MIN_MARGIN_DB: f64 = 2.0;

fn d_min_slew_ms() -> u64 { DEFAULT_MIN_SLEW_MS }
fn d_step_db() -> f64 { DEFAULT_STEP_SIZE_DB }
fn d_floor_db() -> f64 { DEFAULT_FLOOR_LEVEL_DB }
fn d_synth_floor() -> f64 { DEFAULT_SYNTH_FLOOR_DB }
fn d_ceiling_db() -> f64 { DEFAULT_WAKE_CEILING_DB }
fn d_tick_ms() -> u64 { DEFAULT_TICK_MS }
fn d_sleep_fade_s() -> u64 { DEFAULT_SLEEP_FADE_SECS }
fn d_winddown_s() -> u64 { DEFAULT_WINDDOWN_FADE_SECS }
fn d_wake_s() -> u64 { DEFAULT_WAKE_RAMP_SECS }
fn d_max_dur_s() -> u64 { DEFAULT_MAX_DUR_SECS }
fn d_shutdown_fade_s() -> u64 { DEFAULT_SHUTDOWN_FADE_SECS }
fn d_restart_fade_s() -> u64 { DEFAULT_RESTART_FADE_SECS }
fn d_pause_fade_s() -> f64 { DEFAULT_PAUSE_FADE_SECS }
fn d_clear_fade_s() -> f64 { DEFAULT_CLEAR_FADE_SECS }
fn d_skip_fade_s() -> f64 { DEFAULT_SKIP_FADE_SECS }
fn d_glide_fade_s() -> f64 { DEFAULT_GLIDE_FADE_SECS }
fn d_crossfade_skip_s() -> f64 { DEFAULT_CROSSFADE_SKIP_SECS }
fn d_crossfade_s() -> f64 { DEFAULT_CROSSFADE_SECS }
fn d_crossfade_tick_ms() -> u64 { DEFAULT_CROSSFADE_TICK_MS }

impl FadeConfig {
    /// Clamp every knob into its safe range at LOAD time, logging any correction,
    /// so an out-of-range TOML value can never silently produce a startle-unsafe
    /// or degenerate fade downstream. This is the ONE place the invariants are
    /// enforced across the config surface; the handler and [`crate::fade`] then
    /// trust the normalized values.
    ///
    /// Enforced here:
    ///   - `min_slew_ms >= STARTLE_HARD_MIN_SLEW_MS` (200 ms): below it startle
    ///     re-emerges and, historically, `FadeSpec::new` rejected EVERY fade
    ///     (silent no-op). Clamp up, don't reject.
    ///   - `tick_ms >= min_slew_ms` (the tick is the step interval).
    ///   - `synth_floor_db` is pinned to the player's cubic-softvol seam value
    ///     ([`crate::player::SYNTH_FLOOR_DB`]) - it is the SINGLE source of truth
    ///     shared by `db_to_mpv_volume`'s mute threshold and the `FadeSpec`
    ///     Silence ramp, so the final step into silence is always reached by the
    ///     slewed ramp, never a jump. Not independently tunable; the field exists
    ///     for visibility and is normalized to the seam.
    ///   - `floor_level_db` kept strictly inside `(synth_floor_db, wake_ceiling_db)`
    ///     so `fade to floor` is a real, non-degenerate wind-down.
    ///   - the default durations (`sleep_fade_secs`, `winddown_fade_secs`,
    ///     `wake_ramp_secs`) clamped into `[min_slew, max_dur]`.
    pub fn normalize(&mut self) {
        use crate::fade::STARTLE_HARD_MIN_SLEW_MS;
        use crate::player::SYNTH_FLOOR_DB;

        // TOTAL and provably panic-free: every knob is coerced into a range such
        // that NO `f64::clamp` below can ever be called with `min > max` or a NaN
        // bound (either of which panics), and no downstream divide-by-zero /
        // overflow can arise. Sanitize non-finite floats FIRST (TOML permits
        // `nan` / `inf`), so a poisoned value can never reach a comparison.
        if !self.step_size_db.is_finite() {
            self.step_size_db = DEFAULT_STEP_SIZE_DB;
        }
        if !self.floor_level_db.is_finite() {
            self.floor_level_db = DEFAULT_FLOOR_LEVEL_DB;
        }
        if !self.synth_floor_db.is_finite() {
            self.synth_floor_db = DEFAULT_SYNTH_FLOOR_DB;
        }
        if !self.wake_ceiling_db.is_finite() {
            self.wake_ceiling_db = DEFAULT_WAKE_CEILING_DB;
        }

        if self.min_slew_ms < STARTLE_HARD_MIN_SLEW_MS {
            tracing::warn!(
                configured = self.min_slew_ms,
                floor = STARTLE_HARD_MIN_SLEW_MS,
                "min_slew_ms below the 200ms startle hard floor; clamping up"
            );
            self.min_slew_ms = STARTLE_HARD_MIN_SLEW_MS;
        }
        // The tick is NOT tied to min_slew any more (min_slew bounds the whole
        // ramp); FadeSpec::new clamps it into its [20, 50] ms window.
        // Floor step_size_db to a positive minimum: a 0 (or negative) step would
        // divide by zero in FadeSpec::new's sub-JND path -> u64::MAX steps ->
        // capacity/Duration overflow panic. This is the config-side guarantee;
        // FadeSpec::new guards the divide too (belt and suspenders).
        if self.step_size_db < MIN_STEP_SIZE_DB {
            tracing::warn!(
                configured = self.step_size_db,
                floor = MIN_STEP_SIZE_DB,
                "step_size_db not positive enough; flooring to the minimum"
            );
            self.step_size_db = MIN_STEP_SIZE_DB;
        }
        // The synth floor is defined by the player's cubic softvol seam. Pin it
        // so the mute threshold and the Silence ramp agree exactly.
        if (self.synth_floor_db - SYNTH_FLOOR_DB).abs() > f64::EPSILON {
            tracing::warn!(
                configured = self.synth_floor_db,
                seam = SYNTH_FLOOR_DB,
                "synth_floor_db is fixed by the cubic softvol seam; pinning to it"
            );
            self.synth_floor_db = SYNTH_FLOOR_DB;
        }
        // Keep the wake ceiling a sane margin above the synth floor so the
        // wind-down-floor clamp bounds (lo = synth_floor + 1, hi = ceiling - 1)
        // always satisfy lo <= hi - this is what makes the clamp below panic-free.
        let min_ceiling = self.synth_floor_db + CEILING_MIN_MARGIN_DB;
        if self.wake_ceiling_db < min_ceiling {
            tracing::warn!(
                configured = self.wake_ceiling_db,
                floor = min_ceiling,
                "wake_ceiling_db too close to (or below) the synth floor; raising"
            );
            self.wake_ceiling_db = min_ceiling;
        }
        // Keep the wind-down floor a real level strictly between silence and the
        // ceiling (read floor_level_db so it is never a dead knob). With the
        // ceiling margin enforced above, lo <= hi always; the max() is a
        // belt-and-suspenders so no clamp can ever see min > max.
        let lo = self.synth_floor_db + 1.0;
        let hi = (self.wake_ceiling_db - 1.0).max(lo);
        if self.floor_level_db <= lo || self.floor_level_db >= hi {
            let clamped = self.floor_level_db.clamp(lo, hi);
            tracing::warn!(
                configured = self.floor_level_db,
                clamped,
                "floor_level_db out of (synth_floor, ceiling); clamping"
            );
            self.floor_level_db = clamped;
        }
        // Clamp every default duration into [min_slew, max_dur]. max_dur must
        // itself be >= the per-second min derived from min_slew, otherwise the
        // clamp(min_s, max_dur) would have min > max and panic.
        let min_s = ((self.min_slew_ms as f64 / 1000.0).ceil() as u64).max(1);
        if self.max_dur_secs < min_s {
            tracing::warn!(
                configured = self.max_dur_secs,
                floor = min_s,
                "max_dur_secs below the per-second min_slew floor; raising"
            );
            self.max_dur_secs = min_s;
        }
        for d in [
            &mut self.sleep_fade_secs,
            &mut self.winddown_fade_secs,
            &mut self.wake_ramp_secs,
            &mut self.shutdown_fade_secs,
            &mut self.restart_fade_secs,
        ] {
            *d = (*d).clamp(min_s, self.max_dur_secs);
        }
        // The pause fade is a FLOAT-second knob; a sub-second nominal is allowed
        // down to the per-millisecond min_slew. Sanitize non-finite first (TOML
        // permits nan/inf), then clamp into [min_slew_s, max_dur_secs]. The lower
        // bound uses the exact min_slew in seconds (not the ceil'd `min_s`) so a
        // 0.25s min_slew stays a 0.25s floor, keeping the pause genuinely short.
        if !self.pause_fade_secs.is_finite() {
            self.pause_fade_secs = DEFAULT_PAUSE_FADE_SECS;
        }
        let pause_lo = self.min_slew_ms as f64 / 1000.0;
        self.pause_fade_secs = self.pause_fade_secs.clamp(pause_lo, self.max_dur_secs as f64);
        if !self.clear_fade_secs.is_finite() {
            self.clear_fade_secs = DEFAULT_CLEAR_FADE_SECS;
        }
        self.clear_fade_secs = self.clear_fade_secs.clamp(pause_lo, self.max_dur_secs as f64);
        // The skip-dip fade is the same FLOAT-second shape as the pause fade.
        if !self.skip_fade_secs.is_finite() {
            self.skip_fade_secs = DEFAULT_SKIP_FADE_SECS;
        }
        self.skip_fade_secs = self.skip_fade_secs.clamp(pause_lo, self.max_dur_secs as f64);
        // The glide fade is the same FLOAT-second shape as the pause fade.
        if !self.glide_fade_secs.is_finite() {
            self.glide_fade_secs = DEFAULT_GLIDE_FADE_SECS;
        }
        self.glide_fade_secs = self.glide_fade_secs.clamp(pause_lo, self.max_dur_secs as f64);
        // The crossfade knobs are NOT clamped into the startle envelope. `pause_lo` is
        // there to stop a single gain moving faster than the ear forgives; an
        // equal-power crossfade does not move the level at all, so the only bounds it
        // needs are sanity ones - non-negative, finite, and inside the same absolute
        // ceiling every other duration answers to. Zero is MEANINGFUL here (it turns the
        // trigger off), which is exactly why the shared `pause_lo` floor would be wrong.
        if !self.crossfade_skip_secs.is_finite() || self.crossfade_skip_secs < 0.0 {
            self.crossfade_skip_secs = DEFAULT_CROSSFADE_SKIP_SECS;
        }
        self.crossfade_skip_secs = self.crossfade_skip_secs.min(self.max_dur_secs as f64);
        if !self.crossfade_secs.is_finite() || self.crossfade_secs < 0.0 {
            self.crossfade_secs = DEFAULT_CROSSFADE_SECS;
        }
        self.crossfade_secs = self.crossfade_secs.min(self.max_dur_secs as f64);
        if self.crossfade_tick_ms == 0 {
            self.crossfade_tick_ms = DEFAULT_CROSSFADE_TICK_MS;
        }
    }
}

impl Default for FadeConfig {
    fn default() -> Self {
        Self {
            min_slew_ms: DEFAULT_MIN_SLEW_MS,
            step_size_db: DEFAULT_STEP_SIZE_DB,
            floor_level_db: DEFAULT_FLOOR_LEVEL_DB,
            synth_floor_db: DEFAULT_SYNTH_FLOOR_DB,
            wake_ceiling_db: DEFAULT_WAKE_CEILING_DB,
            tick_ms: DEFAULT_TICK_MS,
            sleep_fade_secs: DEFAULT_SLEEP_FADE_SECS,
            winddown_fade_secs: DEFAULT_WINDDOWN_FADE_SECS,
            wake_ramp_secs: DEFAULT_WAKE_RAMP_SECS,
            max_dur_secs: DEFAULT_MAX_DUR_SECS,
            shutdown_fade_secs: DEFAULT_SHUTDOWN_FADE_SECS,
            restart_fade_secs: DEFAULT_RESTART_FADE_SECS,
            pause_fade_secs: DEFAULT_PAUSE_FADE_SECS,
            clear_fade_secs: DEFAULT_CLEAR_FADE_SECS,
            skip_fade_secs: DEFAULT_SKIP_FADE_SECS,
            glide_fade_secs: DEFAULT_GLIDE_FADE_SECS,
            crossfade_skip_secs: DEFAULT_CROSSFADE_SKIP_SECS,
            crossfade_secs: DEFAULT_CROSSFADE_SECS,
            crossfade_tick_ms: DEFAULT_CROSSFADE_TICK_MS,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct ServerConfig {
    /// Base URL of the OpenSubsonic server, e.g. https://music.example.com
    pub url: String,
    pub username: String,
    pub password: String,
    /// Client name reported to the server (OpenSubsonic `c` param).
    #[serde(default = "default_client_name")]
    pub client_name: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MpdConfig {
    /// Address the MPD-protocol listener binds to.
    ///
    /// Default is 127.0.0.1:6600, the standard MPD port: mopidy is retired, so
    /// hypodj IS the MPD server and clients find it without a port flag.
    #[serde(default = "default_mpd_bind")]
    pub bind: String,
}

impl Default for MpdConfig {
    fn default() -> Self {
        Self { bind: default_mpd_bind() }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct MprisConfig {
    /// Expose the MPRIS (org.mpris.MediaPlayer2.hypodj) D-Bus server on the
    /// session bus so desktops show now-playing + controls. Default true; set
    /// false to disable. Registered under the `.hypodj` bus name (NOT `.mopidy`),
    /// so it never conflicts with a running mopidy MPRIS server.
    #[serde(default = "default_mpris_enable")]
    pub enable: bool,
    /// Command run by the MPRIS root `Raise()` method when a desktop media widget
    /// is clicked - typically a terminal running the user's music client
    /// (e.g. `["kitty", "ncmpcpp"]`). The first element is the program, the rest
    /// are args. Absent = None = `CanRaise` reports false and `Raise()` is a no-op.
    #[serde(default)]
    pub raise_command: Option<Vec<String>>,
}

impl Default for MprisConfig {
    fn default() -> Self {
        Self { enable: default_mpris_enable(), raise_command: None }
    }
}

fn default_mpris_enable() -> bool {
    true
}

fn default_client_name() -> String {
    "hypodj".to_string()
}

fn default_mpd_bind() -> String {
    "127.0.0.1:6600".to_string()
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("reading config {0}: {1}")]
    Io(String, #[source] std::io::Error),
    #[error("parsing config: {0}")]
    Parse(#[from] toml::de::Error),
    /// The `[server]` password could not be resolved; the second field is the
    /// one sentence from `hypodj_setup::secret::resolve_password`.
    #[error("config {0}: cannot get the server password: {1}")]
    Password(String, String),
}

/// Fill `[server].password` from where the config says it lives, BEFORE the typed
/// parse, so [`ServerConfig`] keeps its plain `password: String` (every struct
/// literal and the Nix module's rendered runtime config stay unchanged).
///
/// Order, first present wins (see `hypodj_setup::secret::resolve_password`): a plain
/// `password`, then `password_file` (relative to the config's directory), then
/// `password_source = "keyring"` (the OS keyring, service "hypodj", account
/// "<username>@<url>"). A config with a plain password never touches the keyring.
/// The keyring is a parameter so no test ever reaches the user's real one.
pub fn resolve_server_password(
    table: &mut toml::Table,
    config_dir: &Path,
    keyring: &dyn hypodj_setup::SecretBackend,
) -> Result<(), String> {
    let Some(server) = table.get_mut("server").and_then(|s| s.as_table_mut()) else {
        // No [server] at all: let the typed parse name the missing section.
        return Ok(());
    };
    let get = |k: &str| server.get(k).and_then(|v| v.as_str()).map(str::to_string);
    let (url, user) = (get("url").unwrap_or_default(), get("username").unwrap_or_default());
    let (plain, file, source) = (get("password"), get("password_file"), get("password_source"));
    if plain.as_deref().is_some_and(|p| !p.is_empty()) {
        return Ok(());
    }
    let file = file.map(PathBuf::from);
    let r = hypodj_setup::secret::SecretRef {
        url: &url,
        username: &user,
        password: plain.as_deref(),
        password_file: file.as_deref(),
        password_source: source.as_deref(),
        config_dir,
    };
    let pw = hypodj_setup::secret::resolve_password(&r, keyring)?;
    server.insert("password".into(), toml::Value::String(pw.expose().to_string()));
    Ok(())
}

impl Config {
    /// Load and normalize the config at `path`, resolving the server password from
    /// the OS keyring or a password file when the config does not carry it inline.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        Self::load_with(path, &hypodj_setup::OsKeyring)
    }

    /// [`Config::load`] with an injected keyring (tests use an in-memory one).
    pub fn load_with(path: &Path, keyring: &dyn hypodj_setup::SecretBackend) -> Result<Self, ConfigError> {
        let raw = std::fs::read_to_string(path)
            .map_err(|e| ConfigError::Io(path.display().to_string(), e))?;
        let mut table: toml::Table = toml::from_str(&raw)?;
        let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
        resolve_server_password(&mut table, dir, keyring)
            .map_err(|why| ConfigError::Password(path.display().to_string(), why))?;
        let mut cfg: Config = toml::Value::Table(table).try_into()?;
        cfg.fade.normalize();
        cfg.announce.normalize();
        cfg.recognize.normalize();
        cfg.store.normalize();
        cfg.heard.normalize();
        cfg.tape.normalize();
        cfg.mood_volume.normalize();
        cfg.voice.normalize();
        StreamConfig::normalize_list(&mut cfg.streams);
        Ok(cfg)
    }

    /// Parse from a TOML string (test/embedded use). Kept as an inherent method
    /// with this name for ergonomics; it is not the `FromStr` trait.
    ///
    /// Normalizes the SAME sections as [`Config::load`] - a section normalized in
    /// only one of the two is a latent bug where a test-parsed config and a
    /// file-loaded config disagree.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(raw: &str) -> Result<Self, ConfigError> {
        let mut cfg: Config = toml::from_str(raw)?;
        cfg.fade.normalize();
        cfg.announce.normalize();
        cfg.recognize.normalize();
        cfg.store.normalize();
        cfg.heard.normalize();
        cfg.tape.normalize();
        cfg.mood_volume.normalize();
        cfg.voice.normalize();
        StreamConfig::normalize_list(&mut cfg.streams);
        Ok(cfg)
    }
}

#[cfg(test)]
mod password_source_tests {
    use super::*;
    use hypodj_setup::secret::{MemKeyring, Password};
    use hypodj_setup::SecretBackend;

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("hypodj-core-pw-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    const HEAD: &str = "[server]\nurl = \"https://m.example\"\nusername = \"alice\"\n";

    #[test]
    fn a_plain_password_loads_unchanged_and_never_asks_the_keyring() {
        let d = dir("plain");
        std::fs::write(d.join("c.toml"), format!("{HEAD}password = \"s3cr3t\"\n")).unwrap();
        // An unavailable keyring proves it is never consulted.
        let cfg = Config::load_with(&d.join("c.toml"), &MemKeyring::unavailable("no bus")).unwrap();
        assert_eq!(cfg.server.password, "s3cr3t");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn password_file_is_relative_to_the_config() {
        let d = dir("file");
        std::fs::write(d.join("password"), "from-file\n").unwrap();
        std::fs::write(d.join("c.toml"), format!("{HEAD}password_file = \"password\"\n")).unwrap();
        let cfg = Config::load_with(&d.join("c.toml"), &MemKeyring::default()).unwrap();
        assert_eq!(cfg.server.password, "from-file");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn keyring_source_resolves_and_a_missing_entry_is_one_clear_sentence() {
        let d = dir("kr");
        std::fs::write(d.join("c.toml"), format!("{HEAD}password_source = \"keyring\"\n")).unwrap();
        let kr = MemKeyring::default();
        let e = Config::load_with(&d.join("c.toml"), &kr).unwrap_err().to_string();
        assert!(e.contains("cannot get the server password"), "{e}");
        assert!(e.contains("no hypodj password for alice@https://m.example"), "{e}");
        kr.set("alice@https://m.example", &Password::new("from-keyring")).unwrap();
        let cfg = Config::load_with(&d.join("c.toml"), &kr).unwrap();
        assert_eq!(cfg.server.password, "from-keyring");
        let locked = MemKeyring::unavailable("the keyring is locked or refused access (prompt dismissed)");
        let e = Config::load_with(&d.join("c.toml"), &locked).unwrap_err().to_string();
        assert!(e.contains("locked") && e.contains("--store file"), "{e}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_shipped_example_config_loads() {
        let d = dir("example");
        std::fs::write(d.join("config.toml"), include_str!("../../../config.toml.example")).unwrap();
        let kr = MemKeyring::default();
        kr.set("your-username@https://music.example.com", &Password::new("pw")).unwrap();
        let cfg = Config::load_with(&d.join("config.toml"), &kr).unwrap();
        assert_eq!(cfg.server.password, "pw");
        assert_eq!(cfg.mpd.bind, "127.0.0.1:6600");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_config_djc_setup_writes_loads_in_the_daemon() {
        let d = dir("setup");
        let store = hypodj_setup::plan::StorePlan::File { path: d.join("password"), reason: None };
        std::fs::write(d.join("password"), "pw").unwrap();
        let text = hypodj_setup::plan::render_config("https://m.example", "alice", &store, "127.0.0.1:6610");
        std::fs::write(d.join("config.toml"), text).unwrap();
        let cfg = Config::load_with(&d.join("config.toml"), &MemKeyring::default()).unwrap();
        assert_eq!(cfg.server.password, "pw");
        assert_eq!(cfg.server.client_name, "hypodj");
        assert_eq!(cfg.mpd.bind, "127.0.0.1:6610");
        let _ = std::fs::remove_dir_all(&d);
    }
}

#[cfg(test)]
mod voice_config_tests {
    use super::*;

    #[test]
    fn voice_defaults_and_normalize_is_total() {
        let cfg = Config::from_str("[server]\nurl = \"http://x\"\nusername = \"u\"\npassword = \"p\"\n").unwrap();
        assert_eq!(cfg.voice, VoiceConfig::default());
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1e9, 1e9] {
            let mut v = VoiceConfig {
                duck_db: bad,
                duck_down_secs: bad,
                duck_up_secs: bad,
                duck_floor_db: bad,
                gain_db: bad,
                enable: true,
                ..VoiceConfig::default()
            };
            v.normalize();
            assert!((0.0..=VOICE_DUCK_DB_MAX).contains(&v.duck_db), "{v:?}");
            assert!((0.0..=VOICE_DUCK_SECS_MAX).contains(&v.duck_down_secs), "{v:?}");
            assert!((0.0..=VOICE_DUCK_SECS_MAX).contains(&v.duck_up_secs), "{v:?}");
            assert!(v.duck_floor_db > crate::player::SYNTH_FLOOR_DB && v.duck_floor_db <= 0.0, "{v:?}");
            assert!(v.gain_db.is_finite() && v.gain_db <= 0.0, "{v:?}");
        }
    }

    #[test]
    fn duck_target_dips_by_the_configured_amount_never_to_silence() {
        let v = VoiceConfig::default();
        assert_eq!(v.duck_target(0.0), Some(-10.0));
        assert_eq!(v.duck_target(-12.5), Some(-22.5));
        // Near the floor the dip is shortened to the floor, never past it.
        assert_eq!(v.duck_target(-45.0), Some(-50.0));
        // At or under the floor there is nothing to dip.
        assert_eq!(v.duck_target(-50.0), None);
        assert_eq!(v.duck_target(-60.0), None);
        assert_eq!(v.duck_target(f64::NAN), None);
        let off = VoiceConfig { duck_db: 0.0, ..VoiceConfig::default() };
        assert_eq!(off.duck_target(0.0), None);
    }
}

#[cfg(test)]
mod mood_volume_tests {
    use super::*;

    #[test]
    fn mood_volume_defaults_on_and_normalize_is_total() {
        let cfg = Config::from_str("[server]\nurl = \"http://x\"\nusername = \"u\"\npassword = \"p\"\n").unwrap();
        assert!(cfg.mood_volume.enable);
        assert_eq!(cfg.mood_volume.target(crate::intelligence::Mood::CalmWarm), 50);
        assert_eq!(cfg.mood_volume.target(crate::intelligence::Mood::Motion), 70);
        for r in [f64::NAN, f64::INFINITY, -1.0, 0.0, 1e9] {
            let mut m = MoodVolumeConfig { rate_per_sec: r, motion: 255, ..Default::default() };
            m.normalize();
            assert!((MOOD_VOLUME_RATE_MIN..=MOOD_VOLUME_RATE_MAX).contains(&m.rate_per_sec));
            assert_eq!(m.motion, 100);
        }
        let m = MoodVolumeConfig::default();
        assert_eq!(m.ramp(20), std::time::Duration::from_secs(40));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_entries_parse_and_bad_ones_are_dropped() {
        let cfg = Config::from_str(
            r#"
[server]
url = "https://x"
username = "u"
password = "p"

[[stream]]
url = "https://a.example/live"
name = "A"
logo = "/srv/logos/a.png"

[[stream]]
host = "b.example"
logo = "https://b.example/logo.png"

[[stream]]
host = "c.example"
name = "C"
logo = "/etc/../etc/shadow.png"

[[stream]]
name = "no selector"

[[stream]]
url = "https://d.example/"
logo = "relative/d.png"
"#,
        )
        .unwrap();
        assert_eq!(cfg.streams.len(), 3, "{:?}", cfg.streams);
        assert_eq!(cfg.streams[0].parsed_logo(), Some(StreamLogo::File("/srv/logos/a.png".into())));
        assert_eq!(cfg.streams[1].parsed_logo(), Some(StreamLogo::Url("https://b.example/logo.png".into())));
        assert_eq!(cfg.streams[2].logo, None, "a traversal logo is dropped, the name kept");
        assert_eq!(cfg.streams[2].name.as_deref(), Some("C"));
    }

    #[test]
    fn logo_paths_are_validated_lexically() {
        assert!(validate_logo_path("/srv/logos/a.PNG").is_some());
        assert!(validate_logo_path("/srv/logos/a.jpeg").is_some());
        assert!(validate_logo_path("srv/a.png").is_none(), "relative");
        assert!(validate_logo_path("/srv/../etc/a.png").is_none(), "parent dir");
        assert!(validate_logo_path("/etc/shadow").is_none(), "no extension");
        assert!(validate_logo_path("/etc/passwd.txt").is_none(), "not an image");
    }

    #[test]
    fn parses_and_defaults_bind_to_the_standard_mpd_port() {
        // No [mpd] section -> the default is 6600, the port the live deploy and
        // every client default (`hypodj_client::config::DEFAULT_PORT`) agree on.
        let cfg = Config::from_str(
            r#"
            [server]
            url = "https://music.example.com"
            username = "alice"
            password = "s3cr3t"
        "#,
        )
        .expect("valid config");
        assert_eq!(cfg.server.url, "https://music.example.com");
        assert_eq!(cfg.server.username, "alice");
        assert_eq!(cfg.server.client_name, "hypodj");
        assert_eq!(cfg.mpd.bind, "127.0.0.1:6600");
    }

    #[test]
    fn fade_section_defaults_and_overrides() {
        // No [fade] section -> every knob defaults from the research constants.
        let cfg = Config::from_str(
            r#"
            [server]
            url = "https://m"
            username = "a"
            password = "b"
        "#,
        )
        .unwrap();
        assert_eq!(cfg.fade.min_slew_ms, 250);
        assert_eq!(cfg.fade.step_size_db, 0.75);
        assert_eq!(cfg.fade.synth_floor_db, -60.0);
        assert_eq!(cfg.fade.max_dur_secs, 1800);
        assert_eq!(cfg.fade.pause_fade_secs, 0.5, "pause fade defaults to a short 0.5s");

        // A partial [fade] section overrides only the named knobs.
        let cfg = Config::from_str(
            r#"
            [server]
            url = "https://m"
            username = "a"
            password = "b"
            [fade]
            winddown_fade_secs = 120
            step_size_db = 0.5
        "#,
        )
        .unwrap();
        assert_eq!(cfg.fade.winddown_fade_secs, 120);
        assert_eq!(cfg.fade.step_size_db, 0.5);
        // Untouched knobs still default.
        assert_eq!(cfg.fade.min_slew_ms, 250);
    }

    #[test]
    fn normalize_clamps_bad_min_slew_and_pins_synth_floor() {
        // A sub-200ms min_slew (which historically no-op'd every fade) is clamped
        // UP to the startle hard floor, and an off-seam synth_floor is pinned.
        let cfg = Config::from_str(
            r#"
            [server]
            url = "https://m"
            username = "a"
            password = "b"
            [fade]
            min_slew_ms = 50
            synth_floor_db = -45.0
            tick_ms = 60
        "#,
        )
        .unwrap();
        assert_eq!(cfg.fade.min_slew_ms, 200, "min_slew clamped to startle floor");
        assert_eq!(cfg.fade.synth_floor_db, -60.0, "synth floor pinned to the seam");
    }

    #[test]
    fn normalize_clamps_durations_and_floor() {
        let cfg = Config::from_str(
            r#"
            [server]
            url = "https://m"
            username = "a"
            password = "b"
            [fade]
            max_dur_secs = 100
            winddown_fade_secs = 999999
            sleep_fade_secs = 999999
            floor_level_db = 5.0
        "#,
        )
        .unwrap();
        assert_eq!(cfg.fade.winddown_fade_secs, 100, "clamped to max_dur");
        assert_eq!(cfg.fade.sleep_fade_secs, 100, "sleep_fade read + clamped to max_dur");
        // floor pushed back inside (synth_floor, ceiling) = (-60, 0).
        assert!(cfg.fade.floor_level_db > -60.0 && cfg.fade.floor_level_db < 0.0);
    }

    // C1: normalize is TOTAL - degenerate/extreme values that would make an
    // internal clamp have min > max (or divide by zero downstream) must be
    // coerced to safe bounds, NEVER panic.
    #[test]
    fn normalize_never_panics_on_degenerate_values() {
        // max_dur_secs = 0: the duration clamp(min_s, max_dur) would have
        // min_s (>= 1) > 0 and panic without the guard.
        let cfg = Config::from_str(
            r#"
            [server]
            url = "https://m"
            username = "a"
            password = "b"
            [fade]
            max_dur_secs = 0
        "#,
        )
        .unwrap();
        assert!(cfg.fade.max_dur_secs >= 1, "max_dur raised to per-second min");
        assert!(cfg.fade.winddown_fade_secs <= cfg.fade.max_dur_secs);

        // wake_ceiling_db = -60: hi = ceiling - 1 = -61 < lo = synth_floor + 1 =
        // -59, so the floor clamp would be clamp(-59, -61) and panic.
        let cfg = Config::from_str(
            r#"
            [server]
            url = "https://m"
            username = "a"
            password = "b"
            [fade]
            wake_ceiling_db = -60.0
        "#,
        )
        .unwrap();
        assert!(
            cfg.fade.wake_ceiling_db >= cfg.fade.synth_floor_db + CEILING_MIN_MARGIN_DB,
            "ceiling raised to a sane margin above the synth floor"
        );
        assert!(cfg.fade.floor_level_db > cfg.fade.synth_floor_db);
        assert!(cfg.fade.floor_level_db < cfg.fade.wake_ceiling_db);

        // step_size_db = 0: a 0 step divides by zero downstream. Floored positive.
        let cfg = Config::from_str(
            r#"
            [server]
            url = "https://m"
            username = "a"
            password = "b"
            [fade]
            step_size_db = 0.0
        "#,
        )
        .unwrap();
        assert!(cfg.fade.step_size_db >= MIN_STEP_SIZE_DB);
        // And FadeSpec::new over this normalized config must not panic (belt).
        use crate::fade::{Curve, FadeSpec, FadeTarget, StartleBounds};
        let bounds = StartleBounds {
            min_slew: std::time::Duration::from_millis(cfg.fade.min_slew_ms),
            step_size_db: cfg.fade.step_size_db,
            synth_floor_db: cfg.fade.synth_floor_db,
            sub_jnd: true,
        };
        let _ = FadeSpec::new(
            0.0,
            FadeTarget::Db(-45.0),
            std::time::Duration::from_secs(60),
            std::time::Duration::from_millis(cfg.fade.tick_ms),
            Curve::DbLinear,
            bounds,
        );
    }

    // C1: a battery of extreme / non-finite values must all normalize to sane,
    // ordered bounds without panicking.
    #[test]
    fn normalize_extreme_battery_stays_sane() {
        let cases = [
            "min_slew_ms = 0\ntick_ms = 0\nmax_dur_secs = 0\nstep_size_db = 0.0",
            "step_size_db = -5.0\nwake_ceiling_db = -100.0\nfloor_level_db = 999.0",
            "wake_ceiling_db = nan\nstep_size_db = inf\nfloor_level_db = -inf",
            "max_dur_secs = 1\nmin_slew_ms = 999999\ntick_ms = 1",
            "synth_floor_db = 40.0\nwake_ceiling_db = 41.0\nfloor_level_db = 0.0",
        ];
        for extra in cases {
            let raw = format!(
                "[server]\nurl = \"https://m\"\nusername = \"a\"\npassword = \"b\"\n[fade]\n{extra}\n"
            );
            let cfg = Config::from_str(&raw).unwrap_or_else(|e| panic!("parse {extra:?}: {e}"));
            let f = &cfg.fade;
            // All invariants hold: no clamp could have had min > max.
            assert!(f.min_slew_ms >= 200);
            assert!(f.step_size_db >= MIN_STEP_SIZE_DB);
            assert!(f.step_size_db.is_finite());
            assert_eq!(f.synth_floor_db, -60.0);
            assert!(f.wake_ceiling_db >= f.synth_floor_db + CEILING_MIN_MARGIN_DB);
            assert!(f.wake_ceiling_db.is_finite());
            assert!(f.floor_level_db > f.synth_floor_db && f.floor_level_db < f.wake_ceiling_db);
            let min_s = ((f.min_slew_ms as f64 / 1000.0).ceil() as u64).max(1);
            assert!(f.max_dur_secs >= min_s);
            for d in [f.sleep_fade_secs, f.winddown_fade_secs, f.wake_ramp_secs] {
                assert!(d >= min_s && d <= f.max_dur_secs, "duration {d} out of range in {extra:?}");
            }
        }
    }

    #[test]
    fn continuation_section_defaults_off_and_parses_station() {
        // No [continuation] section -> the feature is entirely off (station None).
        let cfg = Config::from_str(
            r#"
            [server]
            url = "https://m"
            username = "a"
            password = "b"
        "#,
        )
        .unwrap();
        assert_eq!(cfg.continuation.station, None, "no section => feature off");

        // A [continuation] station (name or URL) parses through.
        let cfg = Config::from_str(
            r#"
            [server]
            url = "https://m"
            username = "a"
            password = "b"
            [continuation]
            station = "NTS 1"
        "#,
        )
        .unwrap();
        assert_eq!(cfg.continuation.station.as_deref(), Some("NTS 1"));
        // Back-compat: mode defaults to Radio and autofill_count to 20 whenever the
        // key is absent (a station-only config, or no section at all).
        assert_eq!(cfg.continuation.mode, ContinuationMode::Radio, "mode defaults to radio");
        assert_eq!(cfg.continuation.autofill_count, DEFAULT_AUTOFILL_COUNT);
        let cfg = Config::from_str(
            r#"
            [server]
            url = "https://m"
            username = "a"
            password = "b"
        "#,
        )
        .unwrap();
        assert_eq!(cfg.continuation.mode, ContinuationMode::Radio, "no section => radio");
        assert_eq!(cfg.continuation.autofill_count, DEFAULT_AUTOFILL_COUNT);

        // mode = "autofill" parses (lowercase serde rename) and a custom count sticks.
        let cfg = Config::from_str(
            r#"
            [server]
            url = "https://m"
            username = "a"
            password = "b"
            [continuation]
            mode = "autofill"
            autofill_count = 12
        "#,
        )
        .unwrap();
        assert_eq!(cfg.continuation.mode, ContinuationMode::Autofill);
        assert_eq!(cfg.continuation.autofill_count, 12);
    }

    #[test]
    fn recognize_section_defaults_on_and_clamps_interval() {
        // No [recognize] section -> defaults: auto unset (follows the identify
        // consent, off until turned on), interval 300s.
        let cfg = Config::from_str(
            r#"
            [server]
            url = "https://m"
            username = "a"
            password = "b"
        "#,
        )
        .unwrap();
        assert_eq!(cfg.recognize.auto, None, "auto-identify is no explicit opt-in by default");
        assert_eq!(cfg.recognize.interval_secs, DEFAULT_RECOGNIZE_INTERVAL_SECS);

        // auto can be turned off, and a sub-floor interval clamps to the 60s floor at
        // load so no config typo can hammer Shazam.
        let cfg = Config::from_str(
            r#"
            [server]
            url = "https://m"
            username = "a"
            password = "b"
            [recognize]
            auto = false
            interval_secs = 1
        "#,
        )
        .unwrap();
        assert_eq!(cfg.recognize.auto, Some(false), "auto = false disables the feature");
        assert_eq!(
            cfg.recognize.interval_secs, RECOGNIZE_MIN_INTERVAL_SECS,
            "interval_secs floor-clamped to 60"
        );
    }

    /// The minimal valid config: a `[server]` section and nothing else. Every
    /// section-default test starts from this so "no section at all" is what is
    /// actually being exercised.
    const BARE: &str = r#"
        [server]
        url = "https://m"
        username = "a"
        password = "b"
    "#;

    #[test]
    fn store_section_defaults_on_with_the_documented_budget() {
        // No [store] section at all -> the store is ON by default (the offline path
        // is meant to be the everyday path) with the documented 16 GiB budget.
        let cfg = Config::from_str(BARE).unwrap();
        assert!(cfg.store.enable, "the store defaults ON");
        assert_eq!(cfg.store.dir, None, "dir defaults to <state_dir>/store");
        assert_eq!(cfg.store.max_bytes, 17_179_869_184, "16 GiB");
        assert_eq!(cfg.store.queue_ahead, None, "unset follows the autofill lookahead");
        assert_eq!(
            cfg.store.effective_queue_ahead(cfg.continuation.lookahead),
            DEFAULT_LOOKAHEAD,
            "so by default everything autofill keeps ahead is mirrored"
        );
        assert_eq!(cfg.store.sync_interval_secs, 900);
        assert!(cfg.store.pin_starred, "starred is the pin set by default");
    }

    #[test]
    fn an_unset_queue_ahead_follows_the_lookahead_within_bounds() {
        let unset = StoreConfig::default();
        assert_eq!(unset.effective_queue_ahead(7), 7);
        assert_eq!(unset.effective_queue_ahead(0), STORE_QUEUE_AHEAD_FLOOR);
        assert_eq!(unset.effective_queue_ahead(u32::MAX), STORE_QUEUE_AHEAD_CEILING);
        // A written value is the user's, in both directions.
        for n in [0, 1, 40] {
            let set = StoreConfig { queue_ahead: Some(n), ..StoreConfig::default() };
            assert_eq!(set.effective_queue_ahead(5), n);
        }
    }

    #[test]
    fn store_section_partial_overrides_only_named_keys() {
        let cfg = Config::from_str(
            r#"
            [server]
            url = "https://m"
            username = "a"
            password = "b"
            [store]
            dir = "/srv/hypodj-audio"
            max_bytes = 1073741824
            queue_ahead = 0
        "#,
        )
        .unwrap();
        assert_eq!(cfg.store.dir.as_deref(), Some(Path::new("/srv/hypodj-audio")));
        assert_eq!(cfg.store.max_bytes, 1_073_741_824);
        assert_eq!(cfg.store.queue_ahead, Some(0));
        assert_eq!(
            cfg.store.effective_queue_ahead(cfg.continuation.lookahead),
            0,
            "0 disables queue-ahead downloads whatever the lookahead"
        );
        // Untouched keys still default.
        assert!(cfg.store.enable);
        assert_eq!(cfg.store.sync_interval_secs, DEFAULT_STORE_SYNC_INTERVAL_SECS);
        assert!(cfg.store.pin_starred);

        // The master switch and the pin set are both individually flippable.
        let cfg = Config::from_str(
            r#"
            [server]
            url = "https://m"
            username = "a"
            password = "b"
            [store]
            enable = false
            pin_starred = false
        "#,
        )
        .unwrap();
        assert!(!cfg.store.enable);
        assert!(!cfg.store.pin_starred);
    }

    #[test]
    fn heard_normalize_floors_keep_sessions_and_is_total() {
        // `keep_sessions = 0` would make the retention sweep delete the session it just
        // opened, so the ledger would silently record nothing. Clamp UP, never reject.
        let cfg = Config::from_str(
            r#"
            [server]
            url = "https://m"
            username = "a"
            password = "b"
            [heard]
            keep_sessions = 0
        "#,
        )
        .unwrap();
        assert_eq!(cfg.heard.keep_sessions, HEARD_MIN_KEEP_SESSIONS);
        assert!(cfg.heard.enable, "the section existing must not turn the feature off");

        // An in-range value is untouched, and the dir override is carried verbatim.
        let cfg = Config::from_str(
            r#"
            [server]
            url = "https://m"
            username = "a"
            password = "b"
            [heard]
            enable = false
            dir = "/tmp/ledger"
            keep_sessions = 7
            dedupe_window_secs = 60
        "#,
        )
        .unwrap();
        assert!(!cfg.heard.enable);
        assert_eq!(cfg.heard.dir, Some(PathBuf::from("/tmp/ledger")));
        assert_eq!(cfg.heard.keep_sessions, 7);
        assert_eq!(cfg.heard.dedupe_window_secs, 60);

        // TOTAL: no parseable value can panic, including the extremes.
        for raw in ["keep_sessions = 4294967295", "dedupe_window_secs = 0", "keep_sessions = 1"] {
            let mut c = HeardConfig::default();
            let _ = raw;
            c.keep_sessions = 0;
            c.dedupe_window_secs = 0;
            c.normalize();
            assert_eq!(c.keep_sessions, HEARD_MIN_KEEP_SESSIONS);
            let mut c = HeardConfig { keep_sessions: u32::MAX, ..HeardConfig::default() };
            c.normalize();
            assert_eq!(c.keep_sessions, u32::MAX, "a large value is not clamped down");
        }
    }

    #[test]
    fn store_normalize_floors_max_bytes_and_interval() {
        // A pathologically small budget would make every download instantly
        // over-cap (download-evict thrash), and a 1s cadence would hammer the
        // server. Both clamp UP at load, never reject.
        let cfg = Config::from_str(
            r#"
            [server]
            url = "https://m"
            username = "a"
            password = "b"
            [store]
            max_bytes = 1
            sync_interval_secs = 1
        "#,
        )
        .unwrap();
        assert_eq!(cfg.store.max_bytes, STORE_MIN_MAX_BYTES, "floored to 64 MiB");
        assert_eq!(
            cfg.store.sync_interval_secs, STORE_MIN_SYNC_INTERVAL_SECS,
            "floored to 60s"
        );

        // Zero is the same story (and must not underflow anything).
        let cfg = Config::from_str(
            r#"
            [server]
            url = "https://m"
            username = "a"
            password = "b"
            [store]
            max_bytes = 0
            sync_interval_secs = 0
        "#,
        )
        .unwrap();
        assert_eq!(cfg.store.max_bytes, STORE_MIN_MAX_BYTES);
        assert_eq!(cfg.store.sync_interval_secs, STORE_MIN_SYNC_INTERVAL_SECS);

        // An in-range value is untouched by normalize (it is a FLOOR, not a pin).
        let cfg = Config::from_str(
            r#"
            [server]
            url = "https://m"
            username = "a"
            password = "b"
            [store]
            max_bytes = 209715200
            sync_interval_secs = 120
        "#,
        )
        .unwrap();
        assert_eq!(cfg.store.max_bytes, 209_715_200);
        assert_eq!(cfg.store.sync_interval_secs, 120);
    }

    // The manual `impl Default for StoreConfig` MUST match the per-field serde
    // defaults, or a config with no [store] section behaves differently from one
    // with an empty [store] section. A derived Default would give enable = false
    // and max_bytes = 0 - the store silently off for every existing config.
    #[test]
    fn store_manual_default_matches_serde_defaults() {
        // (a) an EMPTY [store] section: every field comes from its `d_*` fn.
        let from_serde = Config::from_str(
            r#"
            [server]
            url = "https://m"
            username = "a"
            password = "b"
            [store]
        "#,
        )
        .unwrap()
        .store;
        // (b) NO [store] section: the field's #[serde(default)] uses `Default`.
        let from_default = Config::from_str(BARE).unwrap().store;

        assert_eq!(from_default.enable, from_serde.enable);
        assert_eq!(from_default.dir, from_serde.dir);
        assert_eq!(from_default.max_bytes, from_serde.max_bytes);
        assert_eq!(from_default.queue_ahead, from_serde.queue_ahead);
        assert_eq!(from_default.sync_interval_secs, from_serde.sync_interval_secs);
        assert_eq!(from_default.pin_starred, from_serde.pin_starred);

        // And the bare `Default` impl itself (used by main.rs / tests that build a
        // Config in code) agrees with both, field by field.
        let d = StoreConfig::default();
        assert_eq!(d.enable, from_serde.enable);
        assert_eq!(d.dir, from_serde.dir);
        assert_eq!(d.max_bytes, from_serde.max_bytes);
        assert_eq!(d.queue_ahead, from_serde.queue_ahead);
        assert_eq!(d.sync_interval_secs, from_serde.sync_interval_secs);
        assert_eq!(d.pin_starred, from_serde.pin_starred);
    }

    // The same parity bar for the OTHER manually-defaulted sections, so the rule
    // is enforced across the config surface rather than only where it was last
    // remembered.
    #[test]
    fn manual_defaults_match_serde_defaults_for_every_section() {
        let bare = Config::from_str(BARE).unwrap();
        let empty = Config::from_str(
            r#"
            [server]
            url = "https://m"
            username = "a"
            password = "b"
            [mpd]
            [mpris]
            [fade]
            [restart]
            [continuation]
            [recognize]
            [store]
            [heard]
            [tape]
        "#,
        )
        .unwrap();
        assert_eq!(bare.mpd.bind, empty.mpd.bind);
        assert_eq!(bare.mpris.enable, empty.mpris.enable);
        assert_eq!(bare.mpris.raise_command, empty.mpris.raise_command);
        assert_eq!(bare.restart.state_dir, empty.restart.state_dir);
        assert_eq!(bare.restart.checkpoint_secs, empty.restart.checkpoint_secs);
        assert_eq!(bare.continuation.station, empty.continuation.station);
        assert_eq!(bare.continuation.mode, empty.continuation.mode);
        assert_eq!(bare.continuation.autofill_count, empty.continuation.autofill_count);
        assert_eq!(bare.recognize.auto, empty.recognize.auto);
        assert_eq!(bare.recognize.interval_secs, empty.recognize.interval_secs);
        assert_eq!(bare.store.enable, empty.store.enable);
        assert_eq!(bare.store.max_bytes, empty.store.max_bytes);
        assert_eq!(bare.store.queue_ahead, empty.store.queue_ahead);
        assert_eq!(bare.store.sync_interval_secs, empty.store.sync_interval_secs);
        assert_eq!(bare.store.pin_starred, empty.store.pin_starred);
        assert_eq!(bare.heard.enable, empty.heard.enable);
        assert_eq!(bare.heard.dir, empty.heard.dir);
        assert_eq!(bare.heard.keep_sessions, empty.heard.keep_sessions);
        assert_eq!(bare.heard.dedupe_window_secs, empty.heard.dedupe_window_secs);
        assert_eq!(bare.tape.enable, empty.tape.enable);
        assert_eq!(bare.tape.dir, empty.tape.dir);
        assert_eq!(bare.tape.max_bytes, empty.tape.max_bytes);
        assert_eq!(bare.tape.back_secs, empty.tape.back_secs);
        assert_eq!(bare.tape.max_secs, empty.tape.max_secs);
        // The float/int fade knobs too, since [fade] is the largest section.
        assert_eq!(bare.fade.min_slew_ms, empty.fade.min_slew_ms);
        assert_eq!(bare.fade.max_dur_secs, empty.fade.max_dur_secs);
        assert_eq!(bare.fade.pause_fade_secs, empty.fade.pause_fade_secs);
        assert_eq!(bare.fade.skip_fade_secs, empty.fade.skip_fade_secs);
        assert_eq!(bare.fade.glide_fade_secs, empty.fade.glide_fade_secs);
    }

    // Config::load and Config::from_str must normalize the SAME sections: a
    // section normalized in only one is a latent divergence between the daemon's
    // real load path and every test.
    #[test]
    fn load_normalizes_the_same_sections_as_from_str() {
        let raw = r#"
            [server]
            url = "https://m"
            username = "a"
            password = "b"
            [fade]
            min_slew_ms = 10
            [recognize]
            interval_secs = 2
            [store]
            max_bytes = 3
            sync_interval_secs = 4
            [heard]
            keep_sessions = 0
            [tape]
            max_bytes = 5
            back_secs = 1
            max_secs = 2
        "#;
        let dir = std::env::temp_dir().join(format!("hypodj-config-load-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("config.toml");
        std::fs::write(&path, raw).expect("write config");
        let loaded = Config::load(&path).expect("load");
        let parsed = Config::from_str(raw).expect("from_str");
        assert_eq!(loaded.fade.min_slew_ms, parsed.fade.min_slew_ms);
        assert_eq!(loaded.recognize.interval_secs, parsed.recognize.interval_secs);
        assert_eq!(loaded.store.max_bytes, parsed.store.max_bytes);
        assert_eq!(loaded.store.sync_interval_secs, parsed.store.sync_interval_secs);
        assert_eq!(loaded.heard.keep_sessions, parsed.heard.keep_sessions);
        assert_eq!(loaded.tape.max_bytes, parsed.tape.max_bytes);
        assert_eq!(loaded.tape.back_secs, parsed.tape.back_secs);
        assert_eq!(loaded.tape.max_secs, parsed.tape.max_secs);
        // And the values really are the normalized ones, not the raw TOML.
        assert_eq!(loaded.store.max_bytes, STORE_MIN_MAX_BYTES);
        assert_eq!(loaded.store.sync_interval_secs, STORE_MIN_SYNC_INTERVAL_SECS);
        assert_eq!(loaded.heard.keep_sessions, HEARD_MIN_KEEP_SESSIONS);
        assert_eq!(loaded.tape.max_bytes, TAPE_MIN_MAX_BYTES);
        assert_eq!(loaded.tape.back_secs, TAPE_MIN_BACK_SECS);
        assert_eq!(loaded.tape.max_secs, TAPE_MIN_MAX_SECS);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tape_normalize_floors_its_three_knobs_and_never_panics() {
        // Clamp UP from a parsed TOML, in-range untouched, dir carried verbatim, and both
        // extremes total - the `heard_normalize_floors_keep_sessions` shape.
        let low = Config::from_str(
            r#"
            [server]
            url = "https://m"
            username = "a"
            password = "b"
            [tape]
            dir = "/var/tmp/mine"
            max_bytes = 1
            back_secs = 0
            max_secs = 0
        "#,
        )
        .unwrap();
        assert_eq!(low.tape.max_bytes, TAPE_MIN_MAX_BYTES);
        assert_eq!(low.tape.back_secs, TAPE_MIN_BACK_SECS);
        assert_eq!(low.tape.max_secs, TAPE_MIN_MAX_SECS);
        assert_eq!(low.tape.dir, Some(PathBuf::from("/var/tmp/mine")));
        assert!(low.tape.enable);

        let in_range = Config::from_str(
            r#"
            [server]
            url = "https://m"
            username = "a"
            password = "b"
            [tape]
            enable = false
            max_bytes = 1073741824
            back_secs = 600
            max_secs = 900
        "#,
        )
        .unwrap();
        assert_eq!(in_range.tape.max_bytes, 1_073_741_824);
        assert_eq!(in_range.tape.back_secs, 600);
        assert_eq!(in_range.tape.max_secs, 900);
        assert!(!in_range.tape.enable);

        // TOTAL at the extremes: nothing overflows, nothing panics.
        let mut huge = TapeConfig {
            max_bytes: u64::MAX,
            back_secs: u64::MAX,
            max_secs: u64::MAX,
            ..TapeConfig::default()
        };
        huge.normalize();
        assert_eq!(huge.max_bytes, u64::MAX);
        let mut zero = TapeConfig {
            max_bytes: 0,
            back_secs: 0,
            max_secs: 0,
            ..TapeConfig::default()
        };
        zero.normalize();
        assert_eq!(zero.max_bytes, TAPE_MIN_MAX_BYTES);
    }

    #[test]
    fn explicit_bind_overrides_default() {
        let cfg = Config::from_str(
            r#"
            [server]
            url = "https://m.example.com"
            username = "a"
            password = "b"
            [mpd]
            bind = "127.0.0.1:7000"
        "#,
        )
        .unwrap();
        assert_eq!(cfg.mpd.bind, "127.0.0.1:7000");
    }
}

/// The `[announce]` section: the countdown each class of announced act runs before
/// the daemon carries it out. Seconds, per class; every value is clamped into
/// [`crate::announce::ANNOUNCE_MIN`, `crate::announce::ANNOUNCE_MAX`] by
/// [`AnnounceConfig::normalize`], so a cancel is always humanly possible.
#[derive(Debug, Clone, Deserialize)]
pub struct AnnounceConfig {
    #[serde(default = "d_announce_playback")]
    pub playback_secs: f64,
    #[serde(default = "d_announce_queue")]
    pub queue_secs: f64,
    #[serde(default = "d_announce_timer")]
    pub timer_secs: f64,
    #[serde(default = "d_announce_station")]
    pub station_secs: f64,
    #[serde(default = "d_announce_library")]
    pub library_secs: f64,
}

pub const DEFAULT_ANNOUNCE_PLAYBACK_SECS: f64 = 5.0;
pub const DEFAULT_ANNOUNCE_QUEUE_SECS: f64 = 5.0;
pub const DEFAULT_ANNOUNCE_TIMER_SECS: f64 = 5.0;
pub const DEFAULT_ANNOUNCE_STATION_SECS: f64 = 10.0;
pub const DEFAULT_ANNOUNCE_LIBRARY_SECS: f64 = 15.0;

fn d_announce_playback() -> f64 { DEFAULT_ANNOUNCE_PLAYBACK_SECS }
fn d_announce_queue() -> f64 { DEFAULT_ANNOUNCE_QUEUE_SECS }
fn d_announce_timer() -> f64 { DEFAULT_ANNOUNCE_TIMER_SECS }
fn d_announce_station() -> f64 { DEFAULT_ANNOUNCE_STATION_SECS }
fn d_announce_library() -> f64 { DEFAULT_ANNOUNCE_LIBRARY_SECS }

impl Default for AnnounceConfig {
    fn default() -> Self {
        Self {
            playback_secs: DEFAULT_ANNOUNCE_PLAYBACK_SECS,
            queue_secs: DEFAULT_ANNOUNCE_QUEUE_SECS,
            timer_secs: DEFAULT_ANNOUNCE_TIMER_SECS,
            station_secs: DEFAULT_ANNOUNCE_STATION_SECS,
            library_secs: DEFAULT_ANNOUNCE_LIBRARY_SECS,
        }
    }
}

impl AnnounceConfig {
    /// TOTAL: a non-finite value takes its default, every value lands in
    /// `[ANNOUNCE_MIN, ANNOUNCE_MAX]` (constant bounds with min < max, so the clamp
    /// can never be called with `lo > hi`).
    pub fn normalize(&mut self) {
        let lo = crate::announce::ANNOUNCE_MIN.as_secs_f64();
        let hi = crate::announce::ANNOUNCE_MAX.as_secs_f64();
        let fix = |v: &mut f64, default: f64| {
            if !v.is_finite() {
                tracing::warn!(value = *v, default, "[announce] value is not a number; using the default");
                *v = default;
            }
            *v = v.clamp(lo, hi);
        };
        fix(&mut self.playback_secs, DEFAULT_ANNOUNCE_PLAYBACK_SECS);
        fix(&mut self.queue_secs, DEFAULT_ANNOUNCE_QUEUE_SECS);
        fix(&mut self.timer_secs, DEFAULT_ANNOUNCE_TIMER_SECS);
        fix(&mut self.station_secs, DEFAULT_ANNOUNCE_STATION_SECS);
        fix(&mut self.library_secs, DEFAULT_ANNOUNCE_LIBRARY_SECS);
    }

    /// The countdown for `kind`, always inside the bounds even on an unnormalised
    /// config (the duration parse is `try_from_secs_f64`, never a panic).
    pub fn countdown(&self, kind: crate::announce::Kind) -> std::time::Duration {
        use crate::announce::{Kind, ANNOUNCE_MAX, ANNOUNCE_MIN};
        let secs = match kind {
            Kind::Playback => self.playback_secs,
            Kind::Queue => self.queue_secs,
            Kind::Timer => self.timer_secs,
            Kind::Station => self.station_secs,
            Kind::Library => self.library_secs,
        };
        std::time::Duration::try_from_secs_f64(secs)
            .unwrap_or(ANNOUNCE_MIN)
            .clamp(ANNOUNCE_MIN, ANNOUNCE_MAX)
    }
}

#[cfg(test)]
mod announce_config_tests {
    use super::*;
    use crate::announce::{Kind, ANNOUNCE_MAX, ANNOUNCE_MIN};

    #[test]
    fn defaults_are_the_decided_lengths() {
        let c = AnnounceConfig::default();
        let s = |k| c.countdown(k).as_secs();
        assert_eq!((s(Kind::Playback), s(Kind::Queue), s(Kind::Timer), s(Kind::Station), s(Kind::Library)), (5, 5, 5, 10, 15));
    }

    #[test]
    fn normalize_is_total() {
        for v in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1.0, 0.0, 1e12, 2.9, 3.0, 300.0, 300.1] {
            let mut c = AnnounceConfig { playback_secs: v, queue_secs: v, timer_secs: v, station_secs: v, library_secs: v };
            let raw = c.clone();
            for k in [Kind::Playback, Kind::Queue, Kind::Timer, Kind::Station, Kind::Library] {
                let d = raw.countdown(k);
                assert!(d >= ANNOUNCE_MIN && d <= ANNOUNCE_MAX, "{v}: {d:?}");
            }
            c.normalize();
            for x in [c.playback_secs, c.queue_secs, c.timer_secs, c.station_secs, c.library_secs] {
                assert!(x.is_finite() && (3.0..=300.0).contains(&x), "{v} -> {x}");
            }
        }
    }

    #[test]
    fn an_absent_section_is_the_default() {
        let c: AnnounceConfig = toml::from_str("").unwrap();
        assert_eq!(c.countdown(Kind::Library).as_secs(), 15);
        let c: AnnounceConfig = toml::from_str("library_secs = 40").unwrap();
        assert_eq!(c.countdown(Kind::Library).as_secs(), 40);
    }
}
