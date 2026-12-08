//! `hypodj-mir`: the offline audio-feature batch (docs/mir.md,
//! docs/design/audio-features/design.md).
//!
//! Two sources, one analysis loop. `--store` walks the offline store's sidecars
//! READ-ONLY (a single machine with a mirror); `--library` pages the whole
//! library through the server's Subsonic API and finds each song's file under the
//! music dir (the music server itself, docs/mir.md). Either way it analyses each
//! audio file whose feature file is missing or stale and writes
//! `<out>/<song_id>.json` atomically. Killed mid-run = that song is simply not
//! written; the next run resumes there. A run over an up-to-date directory is a
//! no-op.
//!
//! `pull` is the other end: it mirrors a published features directory (a Caddy
//! `file_server browse` listing) into a local one, so a laptop gets the server's
//! analysis and keeps it offline.
//!
//! The extractors run as CHILD processes (Essentia's classic
//! `streaming_extractor_music`, and optionally `tools/mir/mir_tf.py` for the
//! learned heads), so nothing AGPL or non-commercial is linked here. Concurrency
//! follows measured headroom ([`hypodj_core::features::workers_for`]) before
//! every track, and the whole process runs at nice 19.
//!
//! usage:
//!   hypodj-mir (--store DIR | --library DIR --subsonic-url URL --subsonic-user U
//!               --password-file FILE) --out DIR [--extractor PATH]
//!              [--models DIR --tf-python PATH --tf-script PATH]
//!              [--jobs N] [--limit N] [--allow-battery]
//!              [--worker-memory SIZE] [--max-track-seconds N]
//!   hypodj-mir pull --from URL --out DIR

use hypodj_core::features::{
    self, ExtractorInfo, FeatureFile, Scalars, SourceKey, EXTRACTOR_NAME, EXTRACTOR_VERSION,
    FEATURES_SCHEMA,
};
use hypodj_core::subsonic::LibraryEntry;
#[path = "mir/guard.rs"]
mod guard;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

const GIB: u64 = 1 << 30;
/// RAM left for everything else on the machine before a worker may start.
const RESERVE: u64 = 3 * GIB;
/// While workers run, the host's MemAvailable must stay above this or the youngest
/// worker is killed (guard.rs). Half the admission reserve: admission should keep
/// the host well above it, so reaching it means something grew past its estimate.
const HOST_FLOOR: u64 = RESERVE / 2;
/// The default per-worker memory budget (`--worker-memory`): the most a worker's
/// resident set plus swap may reach before the guard kills it. The classic
/// extractor measured 0.16 GiB on a two-minute track and 2.9 GiB on an hour (about
/// 0.8 MiB per second of audio); the TF helper 1.1 GiB and 0.2 MiB per second
/// (the dev workstation, 2026-12-03, docs/mir.md "Memory"). 3 GiB takes every track up to
/// the default length cap with margin, and kills anything stranger.
/// It is also what admission assumes per worker, so `jobs` x this is the most the
/// batch can hold.
const DEFAULT_WORKER_MEMORY: u64 = 3 * GIB;
/// The longest track (seconds) analysed at all: `--max-track-seconds`. The classic
/// extractor grows about 0.8 MiB per second of audio (2.9 GiB for an hour, measured
/// on the dev workstation, 2026-12-03), the TF helper about 0.2; 45 minutes is about 2.2 GiB
/// of the 3 GiB budget at the heavier rate.
const DEFAULT_MAX_TRACK_SECS: u64 = 45 * 60;
/// Cores handed to one TF worker (it barely uses more, design measurement).
const TF_CPUS: usize = 2;
const YIELD_SLEEP: Duration = Duration::from_secs(15);
/// How long worker 0 may be refused with nothing running before the batch gives up.
const STALL_LIMIT: Duration = Duration::from_secs(20 * 60);

/// Where the songs to analyse come from.
enum Source {
    /// `<dir>/<id>.toml` sidecars of the offline store.
    Store(PathBuf),
    /// The whole library: ids and fingerprints from the server's Subsonic API,
    /// bytes from `music_dir`. The password is read from `password_file` at start
    /// and never printed.
    Library { music_dir: PathBuf, url: String, user: String, password_file: PathBuf },
}

struct Args {
    source: Source,
    out: PathBuf,
    extractor: String,
    tf: Option<(PathBuf, PathBuf, PathBuf)>, // (models, python, script)
    jobs: usize,
    limit: Option<usize>,
    allow_battery: bool,
    /// Per-worker memory budget in bytes (resident + swap).
    worker_memory: u64,
    /// Longest track analysed at all, in seconds.
    max_track_secs: u64,
}

fn usage() -> ! {
    eprintln!(
        "usage: hypodj-mir (--store DIR | --library DIR --subsonic-url URL --subsonic-user U --password-file FILE) --out DIR [--extractor PATH] [--models DIR --tf-python PATH --tf-script PATH] [--jobs N] [--limit N] [--allow-battery] [--worker-memory SIZE] [--max-track-seconds N]\n       hypodj-mir pull --from URL --out DIR"
    );
    std::process::exit(2)
}

fn parse_args() -> Args {
    let mut it = std::env::args().skip(1);
    let (mut store, mut out, mut models, mut py, mut script) = (None, None, None, None, None);
    let (mut library, mut url, mut user, mut pwfile) = (None, None, None, None);
    let mut extractor = "streaming_extractor_music".to_string();
    let (mut jobs, mut limit, mut allow_battery) = (2usize, None, false);
    // Flags win over the environment (HYPODJ_MIR_WORKER_MEMORY, HYPODJ_MIR_MAX_TRACK_S).
    let mut worker_memory = std::env::var("HYPODJ_MIR_WORKER_MEMORY").ok().map(|v| {
        guard::parse_size(&v).unwrap_or_else(|| {
            eprintln!("HYPODJ_MIR_WORKER_MEMORY={v:?} is not a size of at least 64M (try 3G)");
            usage()
        })
    });
    let mut max_track_secs = std::env::var("HYPODJ_MIR_MAX_TRACK_S").ok().map(|v| {
        v.parse::<u64>().ok().filter(|n| *n > 0).unwrap_or_else(|| {
            eprintln!("HYPODJ_MIR_MAX_TRACK_S={v:?} is not a positive number of seconds");
            usage()
        })
    });
    while let Some(a) = it.next() {
        let mut val = || it.next().unwrap_or_else(|| usage());
        match a.as_str() {
            "--store" => store = Some(PathBuf::from(val())),
            "--out" => out = Some(PathBuf::from(val())),
            "--library" => library = Some(PathBuf::from(val())),
            "--subsonic-url" => url = Some(val()),
            "--subsonic-user" => user = Some(val()),
            "--password-file" => pwfile = Some(PathBuf::from(val())),
            "--extractor" => extractor = val(),
            "--models" => models = Some(PathBuf::from(val())),
            "--tf-python" => py = Some(PathBuf::from(val())),
            "--tf-script" => script = Some(PathBuf::from(val())),
            "--jobs" => jobs = val().parse().unwrap_or_else(|_| usage()),
            "--limit" => limit = Some(val().parse().unwrap_or_else(|_| usage())),
            "--allow-battery" => allow_battery = true,
            "--worker-memory" => {
                let v = val();
                worker_memory = Some(guard::parse_size(&v).unwrap_or_else(|| {
                    eprintln!("--worker-memory {v:?} is not a size of at least 64M (try 3G)");
                    usage()
                }))
            }
            "--max-track-seconds" => {
                max_track_secs = Some(val().parse().ok().filter(|n| *n > 0).unwrap_or_else(|| usage()))
            }
            _ => usage(),
        }
    }
    let tf = match (models, py, script) {
        (Some(m), Some(p), Some(s)) => Some((m, p, s)),
        (None, None, None) => None,
        _ => {
            eprintln!("--models, --tf-python and --tf-script go together");
            usage()
        }
    };
    let source = match (store, library, url, user, pwfile) {
        (Some(d), None, None, None, None) => Source::Store(d),
        (None, Some(music_dir), Some(url), Some(user), Some(password_file)) => {
            Source::Library { music_dir, url, user, password_file }
        }
        _ => {
            eprintln!("give either --store, or --library with --subsonic-url, --subsonic-user and --password-file");
            usage()
        }
    };
    Args {
        source,
        out: out.unwrap_or_else(|| usage()),
        extractor,
        tf,
        jobs: jobs.max(1),
        limit,
        allow_battery,
        worker_memory: worker_memory.unwrap_or(DEFAULT_WORKER_MEMORY),
        max_track_secs: max_track_secs.unwrap_or(DEFAULT_MAX_TRACK_SECS),
    }
}

/// The model stems the TF helper will use, derived from what is ON DISK (the
/// helper uses exactly the known files that exist), sorted - part of the
/// validity key, so adding a model re-analyses.
fn tf_models(dir: &Path) -> Vec<String> {
    const KNOWN: &[&str] = &[
        "danceability-discogs-effnet-1",
        "deam-msd-musicnn-2",
        "discogs-effnet-bs64-1",
        "mood_relaxed-discogs-effnet-1",
        "msd-musicnn-1",
        "voice_instrumental-discogs-effnet-1",
    ];
    let has = |s: &str| dir.join(format!("{s}.pb")).is_file();
    let mut v: Vec<String> = KNOWN
        .iter()
        .filter(|s| {
            let s = **s;
            if s.ends_with("discogs-effnet-1") {
                has(s) && has("discogs-effnet-bs64-1")
            } else if s == "msd-musicnn-1" || s == "deam-msd-musicnn-2" {
                has("msd-musicnn-1") && has("deam-msd-musicnn-2")
            } else {
                has(s)
            }
        })
        .map(|s| s.to_string())
        .collect();
    v.sort();
    v
}

struct Job {
    id: String,
    label: String,
    audio: PathBuf,
    source: SourceKey,
    /// Length in seconds as the library or the store's sidecar reports it. It lets
    /// a track over `--max-track-seconds` be refused before ANY child loads it.
    duration: Option<u64>,
}

/// The host's MemAvailable, or `None` when `/proc/meminfo` cannot be read.
fn mem_available_opt() -> Option<u64> {
    std::fs::read_to_string("/proc/meminfo").ok().and_then(|s| {
        s.lines()
            .find(|l| l.starts_with("MemAvailable:"))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|kb| kb.parse::<u64>().ok())
            .map(|kb| kb * 1024)
    })
}

/// For admission: unreadable means "none", so nothing new starts.
fn mem_available() -> u64 {
    mem_available_opt().unwrap_or(0)
}

/// Bytes left under the tightest memory limit of this process's cgroup or any
/// ancestor (`memory.max` minus `memory.current`), `None` when there is no limit.
/// The unit's `MemoryMax` is a cgroup limit the host's MemAvailable knows nothing
/// about: without this, `jobs` workers are admitted into a cgroup that fits fewer.
fn cgroup_headroom() -> Option<u64> {
    let rel = std::fs::read_to_string("/proc/self/cgroup")
        .ok()
        .and_then(|s| s.lines().find_map(|l| l.strip_prefix("0::").map(str::to_owned)))?;
    let mut dir = PathBuf::from("/sys/fs/cgroup").join(rel.trim_start_matches('/'));
    let mut room: Option<u64> = None;
    loop {
        let read = |f: &str| std::fs::read_to_string(dir.join(f)).ok();
        if let (Some(max), Some(cur)) = (read("memory.max"), read("memory.current")) {
            let left = cgroup_room(&max, read("memory.high").as_deref(), &cur, read("memory.stat").as_deref());
            if let Some(left) = left {
                room = Some(room.map_or(left, |r| r.min(left)));
            }
        }
        if dir == Path::new("/sys/fs/cgroup") || !dir.pop() {
            break;
        }
    }
    room
}

/// Room left under one cgroup's limit (the tighter of `memory.max` and
/// `memory.high`; "max" means none). `memory.current` counts the page cache the
/// batch charges by reading audio, and that is reclaimable the moment anything
/// needs it, so the file cache and reclaimable slab in `memory.stat` come off what
/// is counted as used: otherwise reading a few GiB of tracks would make a healthy
/// unit look full and stall the batch for ever.
fn cgroup_room(max: &str, high: Option<&str>, current: &str, stat: Option<&str>) -> Option<u64> {
    let num = |s: &str| s.trim().parse::<u64>().ok();
    let limit = [Some(max), high].into_iter().flatten().filter_map(num).min()?;
    let used = num(current)?;
    let stat_of = |key: &str| {
        stat.and_then(|s| s.lines().find_map(|l| l.strip_prefix(key)?.trim().parse::<u64>().ok())).unwrap_or(0)
    };
    let reclaimable = ["inactive_file ", "active_file ", "slab_reclaimable "].iter().map(|k| stat_of(k)).sum::<u64>();
    Some(limit.saturating_sub(used.saturating_sub(reclaimable)))
}

/// The memory figure admission divides by the per-worker budget. `workers_for`
/// takes `reserve` off it, and the reserve is for the HOST, not for the cgroup, so
/// the cgroup's headroom is lifted by the reserve first: the result is then
/// min(host available - reserve, cgroup room).
fn admission_memory(host_avail: u64, cgroup_room: Option<u64>, reserve: u64) -> u64 {
    cgroup_room.map_or(host_avail, |room| host_avail.min(room.saturating_add(reserve)))
}

/// CPUs online system-wide: the denominator `/proc/loadavg` is measured over.
fn online_cpus() -> usize {
    // SAFETY: sysconf has no preconditions.
    let n = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) };
    if n > 0 { n as usize } else { 1 }
}

/// CPUs this process may actually use: its affinity mask, narrowed by the
/// cgroup v2 `cpu.max` quota (rounded up) of its own cgroup and every ancestor.
fn usable_cpus() -> usize {
    let mut n = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
    let rel = std::fs::read_to_string("/proc/self/cgroup")
        .ok()
        .and_then(|s| s.lines().find_map(|l| l.strip_prefix("0::").map(str::to_owned)));
    if let Some(rel) = rel {
        let mut dir = PathBuf::from("/sys/fs/cgroup").join(rel.trim_start_matches('/'));
        loop {
            if let Ok(s) = std::fs::read_to_string(dir.join("cpu.max")) {
                let mut f = s.split_whitespace();
                if let (Some(q), Some(p)) = (f.next(), f.next()) {
                    if let (Ok(q), Ok(p)) = (q.parse::<u64>(), p.parse::<u64>()) {
                        if p > 0 {
                            n = n.min((q.div_ceil(p) as usize).max(1));
                        }
                    }
                }
            }
            if dir == Path::new("/sys/fs/cgroup") || !dir.pop() {
                break;
            }
        }
    }
    n
}

fn load1() -> f64 {
    std::fs::read_to_string("/proc/loadavg")
        .ok()
        .and_then(|s| s.split_whitespace().next().and_then(|x| x.parse().ok()))
        .unwrap_or(f64::MAX)
}

/// True when a mains supply exists and reports offline.
fn on_battery() -> bool {
    let Ok(rd) = std::fs::read_dir("/sys/class/power_supply") else { return false };
    rd.flatten().any(|e| {
        let p = e.path();
        let read = |f: &str| std::fs::read_to_string(p.join(f)).unwrap_or_default();
        read("type").trim() == "Mains" && read("online").trim() == "0"
    })
}

/// The jobs, how many were already fresh, and, for a library source whose
/// listing was COMPLETE, every listed id (what a finished pass may prune to).
fn collect_jobs(a: &Args, models: &[String]) -> (Vec<Job>, usize, Option<HashSet<String>>) {
    match &a.source {
        Source::Store(dir) => {
            let (j, f) = collect_store_jobs(dir, &a.out, models);
            (j, f, None)
        }
        Source::Library { music_dir, url, user, password_file } => {
            collect_library_jobs(music_dir, url, user, password_file, &a.out, models)
        }
    }
}

fn collect_store_jobs(store: &Path, out: &Path, models: &[String]) -> (Vec<Job>, usize) {
    let mut jobs = Vec::new();
    let mut fresh = 0;
    let Ok(rd) = std::fs::read_dir(store) else {
        eprintln!("cannot read store dir {}", store.display());
        std::process::exit(1)
    };
    let mut paths: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    paths.sort();
    for p in paths {
        if p.extension().and_then(|x| x.to_str()) != Some("toml") {
            continue;
        }
        let Some(sc) = std::fs::read_to_string(&p)
            .ok()
            .and_then(|raw| hypodj_core::store::sidecar_from_toml(&raw))
        else {
            continue;
        };
        let id = sc.song.id.0.clone();
        let audio = store.join(format!("{id}.{}", sc.fingerprint.suffix));
        // The sidecar is the commit; an audio file of another length is mid-write
        // or damaged, never analysed.
        if std::fs::metadata(&audio).map(|m| m.len()).ok() != Some(sc.fingerprint.size) {
            continue;
        }
        let source = SourceKey::from(&sc.fingerprint);
        if features::read_file(&features::file_path(out, &id))
            .is_some_and(|f| f.is_valid_for(&id, &source, models))
        {
            fresh += 1;
            continue;
        }
        let label = format!(
            "{} - {}",
            sc.song.artist.as_deref().unwrap_or("?"),
            sc.song.title
        );
        let duration = sc.song.duration_secs.map(u64::from).filter(|d| *d > 0);
        jobs.push(Job { id, label, audio, source, duration });
    }
    (jobs, fresh)
}

/// Songs per search3 page when enumerating the library.
const LIBRARY_PAGE: i32 = 500;

/// Page the whole library from the server, then hand it to [`library_jobs`]. A
/// listing that failed partway still yields jobs for what it saw, but is not
/// COMPLETE, so nothing is pruned on its word.
fn collect_library_jobs(
    music_dir: &Path,
    url: &str,
    user: &str,
    password_file: &Path,
    out: &Path,
    models: &[String],
) -> (Vec<Job>, usize, Option<HashSet<String>>) {
    let password = match std::fs::read_to_string(password_file) {
        Ok(p) => p.trim_end_matches(['\n', '\r']).to_string(),
        Err(e) => {
            eprintln!("cannot read password file {}: {e}", password_file.display());
            std::process::exit(1)
        }
    };
    let cfg = hypodj_core::config::ServerConfig {
        url: url.to_string(),
        username: user.to_string(),
        password,
        client_name: "hypodj-mir".into(),
    };
    let (entries, complete) = match list_library(&cfg) {
        Ok(v) => v,
        Err(e) => {
            // SubsonicError's Display already redacts credentials.
            eprintln!("cannot list the library at {url}: {e}");
            std::process::exit(1)
        }
    };
    let disk = DiskIndex::scan(music_dir);
    let lib = library_jobs(music_dir, &disk, &entries, out, models);
    println!(
        "hypodj-mir: library {} listed{}, {} files under {}, {} unresolved",
        entries.len(),
        if complete { "" } else { " (INCOMPLETE)" },
        disk.files,
        music_dir.display(),
        lib.unresolved
    );
    let keep = complete.then(|| entries.iter().map(|e| e.id.0.clone()).collect());
    (lib.jobs, lib.fresh, keep)
}

/// The pass marker: written into the features dir only when a library pass
/// FINISHED (complete listing, every job attempted, then pruned to it). Its
/// presence and its `files` count are what let a puller prune; the server's own
/// prune happens only at that same moment. Not a `.json` name, so the daemon's
/// feature scan never reads it.
const PASS_MARKER: &str = "pass.complete";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PassMarker {
    /// Unix seconds the pass finished: the pass id.
    pass: u64,
    /// Songs the complete listing named.
    songs: usize,
    /// `<id>.json` files in the dir right after the pass pruned.
    files: usize,
}

impl PassMarker {
    fn to_json(self) -> String {
        format!(r#"{{"pass":{},"songs":{},"files":{}}}"#, self.pass, self.songs, self.files)
    }
    fn parse(body: &[u8]) -> Option<Self> {
        let v: serde_json::Value = serde_json::from_slice(body).ok()?;
        let n = |k: &str| v.get(k).and_then(|x| x.as_u64());
        Some(PassMarker { pass: n("pass")?, songs: n("songs")? as usize, files: n("files")? as usize })
    }
}

/// End of a library pass: prune to `keep` and publish the marker, but only when
/// the pass covered the whole library (`keep` from a complete listing, no
/// `--limit` truncation; tracks held back by a `<id>.fail` record count as
/// covered, they were decided, not skipped). A partial pass leaves the dir and any older marker
/// alone, so a puller never prunes against it.
fn finish_pass(out: &Path, keep: Option<&HashSet<String>>, truncated: bool) -> Option<PassMarker> {
    let keep = keep.filter(|k| !k.is_empty() && !truncated)?;
    let removed = prune(out, keep);
    if removed > 0 {
        println!("hypodj-mir: pruned {removed} files for songs no longer in the library");
    }
    let pass = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let m = PassMarker { pass, songs: keep.len(), files: local_feature_names(out).len() };
    match hypodj_core::resume::atomic_write_bytes(&out.join(PASS_MARKER), m.to_json().as_bytes()) {
        Ok(()) => {
            println!("hypodj-mir: pass complete, {} songs, {} files", m.songs, m.files);
            Some(m)
        }
        Err(e) => {
            eprintln!("hypodj-mir: cannot write {PASS_MARKER}: {e}");
            None
        }
    }
}

/// Every library entry, and whether the listing reached the end without error.
fn list_library(cfg: &hypodj_core::config::ServerConfig) -> Result<(Vec<LibraryEntry>, bool), String> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    rt.block_on(async {
        let client = hypodj_core::subsonic::SubsonicClient::connect(cfg).map_err(|e| e.to_string())?;
        let mut all = Vec::new();
        let mut offset = 0;
        loop {
            match client.library_page(LIBRARY_PAGE, offset).await {
                Ok(page) => {
                    all.extend(page.entries);
                    if page.listed < LIBRARY_PAGE as usize {
                        return Ok((all, true));
                    }
                    offset += page.listed as i32;
                }
                // Nothing at all: a real error. Partway: keep what was seen.
                Err(e) if all.is_empty() => return Err(e.to_string()),
                Err(e) => {
                    eprintln!("hypodj-mir: listing stopped at offset {offset}: {e}");
                    return Ok((all, false));
                }
            }
        }
    })
}

/// Every regular file under the music dir by (size, lowercase extension), found
/// WITHOUT following symlinks, so each path in it is inside the root.
#[derive(Default)]
struct DiskIndex {
    by_key: HashMap<(u64, String), Vec<PathBuf>>,
    files: usize,
}

impl DiskIndex {
    fn scan(root: &Path) -> Self {
        let mut ix = DiskIndex::default();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&dir) else { continue };
            for e in rd.flatten() {
                let Ok(ft) = e.file_type() else { continue };
                let p = e.path();
                if ft.is_dir() {
                    stack.push(p);
                } else if ft.is_file() {
                    let Ok(md) = e.metadata() else { continue };
                    ix.files += 1;
                    ix.by_key.entry((md.len(), ext_of(&p))).or_default().push(p);
                }
            }
        }
        for v in ix.by_key.values_mut() {
            v.sort();
        }
        ix
    }
}

fn ext_of(p: &Path) -> String {
    p.extension().and_then(|x| x.to_str()).unwrap_or("").to_ascii_lowercase()
}

/// `root/rel` when `rel` is a plain relative path that stays inside `root`: no
/// absolute path, no `..`, no root or prefix component, and a target that, with
/// symlinks resolved, is still under the resolved root. The server is trusted,
/// but `path` is wire data and this is the boundary.
fn resolve_in(root: &Path, rel: &str) -> Option<PathBuf> {
    use std::path::Component;
    let relp = Path::new(rel);
    if rel.is_empty() || !relp.components().all(|c| matches!(c, Component::Normal(_))) {
        return None;
    }
    let real = root.join(relp).canonicalize().ok()?;
    let real_root = root.canonicalize().ok()?;
    real.starts_with(&real_root).then_some(real)
}

/// The one file that holds `e`'s bytes, or why there is none.
///
/// 1. the reported path, confined under `root`, when it is a regular file of the
///    reported size (Navidrome reports the real path only to a player with
///    "report real path" on);
/// 2. else the ONE file of that size and suffix under `root`; among several, the
///    one named like the reported basename; else, when every candidate holds the
///    same bytes (a duplicated album), the first. Anything else is skipped: a
///    file of the wrong size is mid-copy or another song, never analysed.
fn resolve_entry(root: &Path, disk: &DiskIndex, e: &LibraryEntry) -> Result<PathBuf, String> {
    let size = e.fingerprint.size;
    if let Some(p) = resolve_in(root, &e.path) {
        if std::fs::metadata(&p).is_ok_and(|m| m.is_file() && m.len() == size) {
            return Ok(p);
        }
    }
    let ext = e.path.rsplit_once('.').map(|(_, x)| x.to_ascii_lowercase()).unwrap_or_default();
    let cands = disk.by_key.get(&(size, ext)).map(Vec::as_slice).unwrap_or(&[]);
    match cands {
        [] => Err(format!("no file of {size} bytes")),
        [one] => Ok(one.clone()),
        many => {
            let base = e.path.rsplit('/').next().unwrap_or("");
            let named: Vec<&PathBuf> =
                many.iter().filter(|p| p.file_name().and_then(|n| n.to_str()) == Some(base)).collect();
            if let [one] = named.as_slice() {
                return Ok((*one).clone());
            }
            if many[1..].iter().all(|p| same_bytes(&many[0], p)) {
                return Ok(many[0].clone());
            }
            Err(format!("{} different files of {size} bytes", many.len()))
        }
    }
}

fn same_bytes(a: &Path, b: &Path) -> bool {
    use std::io::Read;
    let (Ok(fa), Ok(fb)) = (std::fs::File::open(a), std::fs::File::open(b)) else { return false };
    let (mut ra, mut rb) = (std::io::BufReader::new(fa), std::io::BufReader::new(fb));
    let (mut ba, mut bb) = (vec![0u8; 1 << 16], vec![0u8; 1 << 16]);
    loop {
        let (Ok(na), Ok(nb)) = (read_full(&mut ra, &mut ba), read_full(&mut rb, &mut bb)) else { return false };
        if na != nb || ba[..na] != bb[..nb] {
            return false;
        }
        if na == 0 {
            return true;
        }
    }
    fn read_full(r: &mut impl Read, buf: &mut [u8]) -> std::io::Result<usize> {
        let mut n = 0;
        while n < buf.len() {
            match r.read(&mut buf[n..])? {
                0 => break,
                k => n += k,
            }
        }
        Ok(n)
    }
}

struct LibraryJobs {
    jobs: Vec<Job>,
    fresh: usize,
    unresolved: usize,
}

/// The analysis jobs for a library listing: each entry resolved to its file
/// ([`resolve_entry`]), skipped when its feature file is already valid for the
/// same store fingerprint the mirror would have produced.
fn library_jobs(root: &Path, disk: &DiskIndex, entries: &[LibraryEntry], out: &Path, models: &[String]) -> LibraryJobs {
    let mut r = LibraryJobs { jobs: Vec::new(), fresh: 0, unresolved: 0 };
    for e in entries {
        let id = e.id.0.clone();
        let source = SourceKey::from(&e.fingerprint);
        if features::read_file(&features::file_path(out, &id))
            .is_some_and(|f| f.is_valid_for(&id, &source, models))
        {
            r.fresh += 1;
            continue;
        }
        match resolve_entry(root, disk, e) {
            Ok(audio) => r.jobs.push(Job {
                id,
                label: e.label.clone(),
                audio,
                source,
                duration: e.duration_secs.map(u64::from).filter(|d| *d > 0),
            }),
            Err(why) => {
                r.unresolved += 1;
                println!("hypodj-mir: skip {} ({id}): {why}: {}", e.label, e.path);
            }
        }
    }
    r
}

/// Delete `<dir>/<id>.json` for every id not in `keep`. Called only after a
/// COMPLETE listing, and never with an empty one: an empty answer is far more
/// likely a broken server than an empty library, and a prune cannot be undone.
fn prune(dir: &Path, keep: &HashSet<String>) -> usize {
    if keep.is_empty() {
        return 0;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    let mut n = 0;
    for e in rd.flatten() {
        let name = e.file_name();
        let Some(name) = name.to_str() else { continue };
        if features::is_fail_name(name) {
            // A failure record for a song the library dropped: not counted (and
            // `pull` never reads it), only tidied.
            if !name.strip_suffix(".fail").is_some_and(|stem| keep.contains(stem)) {
                let _ = std::fs::remove_file(e.path());
            }
            continue;
        }
        let Some(stem) = name.strip_suffix(".json") else { continue };
        if !keep.contains(stem) && std::fs::remove_file(e.path()).is_ok() {
            n += 1;
        }
    }
    n
}

// ---- pull: mirror a published features directory ----

/// What the server listed for one file: Caddy's browse JSON `name`, `size`,
/// `mod_time` (kept verbatim, only ever compared).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Listed {
    name: String,
    size: u64,
    mod_time: String,
}

/// The local record of what each pulled file was on the server, so an unchanged
/// file is never fetched again. Not a `.json` name, so the daemon's feature scan
/// never reads it.
const PULL_INDEX: &str = ".pull-index";

#[derive(Debug, Default, PartialEq, Eq)]
struct PullReport {
    listed: usize,
    fetched: usize,
    removed: usize,
    rejected: usize,
}

#[derive(Debug)]
enum PullError {
    /// The server could not be reached at all: nothing was touched.
    Offline(String),
    /// It answered, but not with a usable listing: nothing was touched.
    Listing(String),
}

/// Parse a Caddy browse JSON listing into the feature files it names. `None`
/// when it is not a JSON array: an unparseable answer is not a COMPLETE listing,
/// and only a complete one may prune. Entries that are directories or not a
/// plain `<id>.json` name are left out (a name with a path separator could write
/// outside the output dir).
fn parse_listing(body: &str) -> Option<(Vec<Listed>, Option<Listed>)> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    let mut out = Vec::new();
    let mut marker = None;
    for e in v.as_array()? {
        if e.get("is_dir").and_then(|d| d.as_bool()).unwrap_or(false) {
            continue;
        }
        let (Some(name), Some(size)) = (e.get("name").and_then(|n| n.as_str()), e.get("size").and_then(|s| s.as_u64()))
        else {
            continue;
        };
        let mod_time = e.get("mod_time").and_then(|m| m.as_str()).unwrap_or("").to_string();
        let l = Listed { name: name.to_string(), size, mod_time };
        if name == PASS_MARKER {
            marker = Some(l);
        } else if is_feature_name(name) {
            out.push(l);
        }
    }
    Some((out, marker))
}

fn is_feature_name(name: &str) -> bool {
    name.strip_suffix(".json").is_some_and(|stem| {
        !stem.is_empty() && !stem.starts_with('.') && stem.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    })
}

/// May a pull prune against this listing? Only when the server published a
/// finished pass ([`PASS_MARKER`]) and the listing still holds at least the files
/// that pass left. No marker = the server has not covered the library yet (its
/// first pass is running, or the dir was just restored); fewer files than the
/// marker = the dir is mid-rewrite or damaged. Either way the server has not
/// covered what is missing, so nothing local is removed.
fn may_prune(listing: &[Listed], marker: Option<PassMarker>) -> bool {
    marker.is_some_and(|m| m.files > 0 && listing.len() >= m.files)
}

/// What a pull must do: fetch every listed file whose (size, mod_time) differs
/// from what the index recorded or that is missing locally, and, when `prune`
/// ([`may_prune`]), remove every local `<id>.json` the listing no longer names.
fn plan_pull(listing: &[Listed], index: &HashMap<String, (u64, String)>, local: &HashSet<String>, prune: bool) -> (Vec<Listed>, Vec<String>) {
    let fetch = listing
        .iter()
        .filter(|l| !local.contains(&l.name) || index.get(&l.name) != Some(&(l.size, l.mod_time.clone())))
        .cloned()
        .collect();
    let named: HashSet<&str> = listing.iter().map(|l| l.name.as_str()).collect();
    let remove = if !prune || listing.is_empty() {
        Vec::new()
    } else {
        let mut r: Vec<String> = local.iter().filter(|n| !named.contains(n.as_str())).cloned().collect();
        r.sort();
        r
    };
    (fetch, remove)
}

fn read_pull_index(dir: &Path) -> HashMap<String, (u64, String)> {
    let Ok(raw) = std::fs::read_to_string(dir.join(PULL_INDEX)) else { return HashMap::new() };
    raw.lines()
        .filter_map(|l| {
            let mut f = l.splitn(3, '\t');
            let (n, s, m) = (f.next()?, f.next()?.parse().ok()?, f.next()?);
            Some((n.to_string(), (s, m.to_string())))
        })
        .collect()
}

fn write_pull_index(dir: &Path, index: &HashMap<String, (u64, String)>) -> std::io::Result<()> {
    let mut lines: Vec<String> = index.iter().map(|(n, (s, m))| format!("{n}\t{s}\t{m}")).collect();
    lines.sort();
    hypodj_core::resume::atomic_write_bytes(&dir.join(PULL_INDEX), (lines.join("\n") + "\n").as_bytes())
}

fn local_feature_names(dir: &Path) -> HashSet<String> {
    std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| e.file_name().to_str().map(str::to_owned))
                .filter(|n| is_feature_name(n))
                .collect()
        })
        .unwrap_or_default()
}

/// A fetched body is accepted only when it is the feature file it is named as:
/// the same checks the daemon's reader applies (bounded, schema, sane values) and
/// a `song_id` equal to the file stem.
fn accept_feature(name: &str, body: &[u8]) -> bool {
    let Some(stem) = name.strip_suffix(".json") else { return false };
    if body.len() as u64 > features::MAX_FEATURE_FILE {
        return false;
    }
    let Ok(ff) = serde_json::from_slice::<FeatureFile>(body) else { return false };
    ff.song_id == stem && features::is_readable(&ff)
}

/// Mirror the listing at `from` into `out`. Idempotent; a run killed halfway
/// leaves only whole files (each lands by atomic rename). Offline or a bad
/// listing: returns an error having touched nothing.
fn pull(from: &str, out: &Path) -> Result<PullReport, PullError> {
    let base = url::Url::parse(from).map_err(|e| PullError::Listing(format!("bad url {from}: {e}")))?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| PullError::Listing(e.to_string()))?;
    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(60))
        .build()
        .map_err(|e| PullError::Listing(e.to_string()))?;
    rt.block_on(async {
        let resp = http
            .get(base.clone())
            .header("Accept", "application/json")
            .send()
            .await
            .map_err(|e| if e.is_connect() || e.is_timeout() { PullError::Offline(e.to_string()) } else { PullError::Listing(e.to_string()) })?;
        if !resp.status().is_success() {
            return Err(PullError::Listing(format!("listing answered {}", resp.status())));
        }
        let body = resp.text().await.map_err(|e| PullError::Offline(e.to_string()))?;
        let (listing, marker_entry) =
            parse_listing(&body).ok_or_else(|| PullError::Listing("listing is not a JSON array".into()))?;
        let marker = match &marker_entry {
            Some(_) => match base.join(PASS_MARKER) {
                Ok(u) => match http.get(u).send().await.and_then(|r| r.error_for_status()) {
                    Ok(resp) => resp.bytes().await.ok().and_then(|b| PassMarker::parse(&b)),
                    Err(_) => None,
                },
                Err(_) => None,
            },
            None => None,
        };
        let prune_ok = may_prune(&listing, marker);
        if !prune_ok {
            println!(
                "hypodj-mir pull: no finished server pass covers this listing ({} files, marker {:?}); not pruning",
                listing.len(),
                marker
            );
        }
        std::fs::create_dir_all(out).map_err(|e| PullError::Listing(format!("cannot create {}: {e}", out.display())))?;
        let mut index = read_pull_index(out);
        let local = local_feature_names(out);
        let (fetch, remove) = plan_pull(&listing, &index, &local, prune_ok);
        let mut r = PullReport { listed: listing.len(), ..Default::default() };
        let mut dirty = false;
        for l in &fetch {
            let Ok(u) = base.join(&l.name) else { continue };
            let got = match http.get(u).send().await.and_then(|r| r.error_for_status()) {
                Ok(resp) => resp.bytes().await.ok(),
                Err(_) => None,
            };
            match got {
                Some(b) if accept_feature(&l.name, b.as_ref()) => {
                    if hypodj_core::resume::atomic_write_bytes(&out.join(&l.name), &b).is_ok() {
                        index.insert(l.name.clone(), (l.size, l.mod_time.clone()));
                        r.fetched += 1;
                        dirty = true;
                    }
                }
                Some(_) => {
                    r.rejected += 1;
                    println!("hypodj-mir pull: rejected {} (not a valid feature file)", l.name);
                }
                None => println!("hypodj-mir pull: fetching {} failed; kept the local copy", l.name),
            }
        }
        for n in &remove {
            if std::fs::remove_file(out.join(n)).is_ok() {
                index.remove(n);
                r.removed += 1;
                dirty = true;
            }
        }
        if dirty {
            if let Err(e) = write_pull_index(out, &index) {
                eprintln!("hypodj-mir pull: cannot write {PULL_INDEX}: {e}");
            }
        }
        Ok(r)
    })
}

fn pull_main(mut it: impl Iterator<Item = String>) -> ! {
    let (mut from, mut out) = (None, None);
    while let Some(a) = it.next() {
        let mut val = || it.next().unwrap_or_else(|| usage());
        match a.as_str() {
            "--from" => from = Some(val()),
            "--out" => out = Some(PathBuf::from(val())),
            _ => usage(),
        }
    }
    let (Some(from), Some(out)) = (from, out) else { usage() };
    unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, 19) };
    match pull(&from, &out) {
        Ok(r) => {
            println!(
                "hypodj-mir pull: listed {}, fetched {}, removed {}, rejected {}",
                r.listed, r.fetched, r.removed, r.rejected
            );
            std::process::exit(0)
        }
        Err(PullError::Offline(e)) => {
            println!("hypodj-mir pull: offline ({e}), 0 changes");
            std::process::exit(0)
        }
        Err(PullError::Listing(e)) => {
            eprintln!("hypodj-mir pull: {e}; 0 changes");
            std::process::exit(1)
        }
    }
}

/// Why a track produced no feature file. Which of these is recorded, and how it is
/// retried, is [`JobError::record`].
#[derive(Debug, PartialEq)]
enum JobError {
    /// A child outgrew `--worker-memory` and was killed.
    Memory { peak: u64, budget: u64 },
    /// The host ran low while this was the youngest worker; killed, not recorded.
    HostLow { avail: u64 },
    /// Longer than `--max-track-seconds`; no child is run for it.
    TooLong { secs: u64, max: u64 },
    /// The extractor or helper exited non-zero by itself: a bad file, as far as
    /// anyone can tell. Recorded, but only once the run has shown it can analyse
    /// something (see `main`), so a broken setup does not blacklist the library.
    Failed(String),
    /// Anything that says nothing about the track: cannot spawn, an outside signal,
    /// unparseable output, a full disk. Never recorded; the next run tries again.
    Other(String),
}

impl std::fmt::Display for JobError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mib = |b: &u64| b >> 20;
        match self {
            JobError::Memory { peak, budget } => {
                write!(f, "memory_budget: killed at {} MiB (budget {} MiB)", mib(peak), mib(budget))
            }
            JobError::HostLow { avail } => {
                write!(f, "host_memory: killed, host MemAvailable {} MiB; will retry next run", mib(avail))
            }
            JobError::TooLong { secs, max } => write!(f, "too_long: {secs} s, over the {max} s limit"),
            JobError::Failed(e) | JobError::Other(e) => f.write_str(e),
        }
    }
}

impl JobError {
    /// What to write to `<id>.fail`: reason, text and limit; `None` when the next
    /// run may simply succeed.
    fn record(&self) -> Option<(features::FailReason, String, u64)> {
        use features::FailReason::*;
        match self {
            JobError::Memory { budget, .. } => Some((MemoryBudget, self.to_string(), *budget)),
            JobError::TooLong { max, .. } => Some((TooLong, self.to_string(), *max)),
            JobError::Failed(_) => Some((Error, self.to_string(), 0)),
            JobError::Other(_) | JobError::HostLow { .. } => None,
        }
    }
}

fn guarded(e: guard::RunError, what: &str) -> JobError {
    match e {
        guard::RunError::Spawn(e) => JobError::Other(format!("cannot run {what}: {e}")),
        guard::RunError::Exit(st) => JobError::Failed(format!("{what} exited {st}")),
        // A crash in the decoder is the file's doing; a kill or a stop is not.
        guard::RunError::Signalled(sig)
            if [libc::SIGSEGV, libc::SIGABRT, libc::SIGBUS, libc::SIGFPE, libc::SIGILL].contains(&sig) =>
        {
            JobError::Failed(format!("{what} crashed with signal {sig}"))
        }
        guard::RunError::Signalled(sig) => JobError::Other(format!("{what} was ended by signal {sig}")),
        guard::RunError::OverBudget { peak, budget } => JobError::Memory { peak, budget },
        guard::RunError::HostLow { avail, .. } => JobError::HostLow { avail },
    }
}

/// The track length in seconds the classic extractor measured.
fn classic_length_secs(raw: &str) -> Option<f64> {
    let v: serde_json::Value = serde_json::from_str(raw).ok()?;
    v.get("metadata")?.get("audio_properties")?.get("length")?.as_f64().filter(|l| l.is_finite() && *l >= 0.0)
}

fn analyse(a: &Args, models: &[String], tmp: &Path, worker: usize, job: &Job, host: &guard::HostGuard) -> Result<FeatureFile, JobError> {
    let other = |e: String| JobError::Other(e);
    // One registration per track, so "youngest" is the track that started last.
    let _running = host.register(worker);
    // The classic extractor is the heavier of the two children (measured 0.8 MiB per
    // second of audio, 2.9 GiB for an hour) and loads the whole file, so a track
    // whose length is already known is refused before it runs.
    if let Some(secs) = job.duration.filter(|d| *d > a.max_track_secs) {
        return Err(JobError::TooLong { secs, max: a.max_track_secs });
    }
    let raw_path = tmp.join(format!("{}.classic.json", job.id));
    let mut classic = Command::new(&a.extractor);
    classic.arg(&job.audio).arg(&raw_path);
    guard::run(classic, worker, a.worker_memory, host, false).map_err(|e| guarded(e, &a.extractor))?;
    let raw = std::fs::read_to_string(&raw_path).map_err(|e| other(e.to_string()))?;
    let _ = std::fs::remove_file(&raw_path);
    let (mut scalars, timeline) =
        features::parse_classic(&raw).ok_or_else(|| other("unparseable extractor output".into()))?;
    // A track whose length was not known up front is checked against what the
    // classic extractor measured (it has already run, under the budget). An
    // extractor that reports no length skips this.
    if let Some(len) = classic_length_secs(&raw).filter(|l| *l > a.max_track_secs as f64) {
        return Err(JobError::TooLong { secs: len as u64, max: a.max_track_secs });
    }
    let mut embedding = None;
    if let Some((mdir, py, script)) = &a.tf {
        let mut tf = Command::new(py);
        tf.arg("-I")
            .arg(script)
            .arg(mdir)
            .arg(&job.audio)
            .env("HYPODJ_MIR_CPUS", TF_CPUS.to_string())
            .env("HYPODJ_MIR_CPU_OFFSET", (worker * TF_CPUS).to_string());
        let ran = guard::run(tf, worker, a.worker_memory, host, true).map_err(|e| guarded(e, "TF helper"))?;
        let tf = features::parse_tf(&String::from_utf8_lossy(&ran.stdout))
            .ok_or_else(|| other("unparseable TF helper output".into()))?;
        if tf.models != models {
            return Err(other(format!("TF helper used {:?}, expected {:?}", tf.models, models)));
        }
        scalars = Scalars {
            voice: tf.voice,
            relaxed: tf.relaxed,
            danceable: tf.danceable,
            arousal: tf.arousal,
            valence: tf.valence,
            ..scalars
        };
        embedding = tf.embedding;
    }
    Ok(FeatureFile {
        schema: FEATURES_SCHEMA,
        song_id: job.id.clone(),
        source: job.source.clone(),
        extractor: ExtractorInfo {
            name: EXTRACTOR_NAME.into(),
            version: EXTRACTOR_VERSION.into(),
            models: models.to_vec(),
        },
        scalars,
        embedding,
        timeline,
    })
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Write `<id>.fail` for a failure that will not fix itself (see
/// [`JobError::record`]); a transient one leaves nothing behind.
fn record_failure(out: &Path, job: &Job, models: &[String], err: &JobError) {
    let Some((reason, detail, limit)) = err.record() else { return };
    let path = features::fail_path(out, &job.id);
    let prev = features::read_failure(&path);
    let rec = features::FailureRecord::next(prev.as_ref(), &job.id, &job.source, models, reason, detail, limit, unix_now());
    if let Err(e) = serde_json::to_vec(&rec)
        .map_err(|e| e.to_string())
        .and_then(|b| hypodj_core::resume::atomic_write_bytes(&path, &b).map_err(|e| e.to_string()))
    {
        eprintln!("hypodj-mir: cannot write {}: {e}", path.display());
    }
}

/// Drop the jobs an earlier failure record says to leave alone, and say how many.
fn hold_failed(jobs: &mut Vec<Job>, a: &Args, models: &[String]) -> usize {
    let now = unix_now();
    let before = jobs.len();
    jobs.retain(|j| {
        !features::read_failure(&features::fail_path(&a.out, &j.id))
            .is_some_and(|r| r.should_skip(&j.id, &j.source, models, a.worker_memory, a.max_track_secs, now))
    });
    before - jobs.len()
}

fn summary(ff: &FeatureFile) -> String {
    let s = &ff.scalars;
    let mut parts = Vec::new();
    if let Some(b) = s.bpm {
        parts.push(format!("bpm {b:.1}"));
    }
    if let (Some(k), Some(sc)) = (&s.key, &s.scale) {
        parts.push(format!("key {k} {sc}"));
    }
    if let Some(g) = s.replay_gain_db {
        parts.push(format!("rg {g:+.1} dB"));
    }
    if let Some(e) = ff.energy() {
        parts.push(format!("energy {e:.2}"));
    }
    if let Some(v) = s.voice {
        parts.push(format!("voice {v:.2}"));
    }
    if let Some(r) = s.relaxed {
        parts.push(format!("relaxed {r:.2}"));
    }
    if let (Some(a), Some(v)) = (s.arousal, s.valence) {
        parts.push(format!("arousal {a:.2} valence {v:.2}"));
    }
    parts.join(", ")
}

fn rusage_children() -> (f64, u64) {
    // SAFETY: getrusage writes into the zeroed struct we own.
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_CHILDREN, &mut ru) };
    let t = |tv: libc::timeval| tv.tv_sec as f64 + tv.tv_usec as f64 / 1e6;
    (t(ru.ru_utime) + t(ru.ru_stime), ru.ru_maxrss as u64 * 1024)
}

fn main() {
    let mut argv = std::env::args().skip(1).peekable();
    if argv.peek().map(String::as_str) == Some("pull") {
        argv.next();
        pull_main(argv);
    }
    let a = parse_args();
    // Background work: the whole tree (children inherit) at the lowest priority.
    // SAFETY: plain syscall on our own process.
    unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, 19) };
    if !a.allow_battery && on_battery() {
        println!("hypodj-mir: on battery, deferring (pass --allow-battery to override)");
        return;
    }
    if let Err(e) = std::fs::create_dir_all(&a.out) {
        eprintln!("cannot create {}: {e}", a.out.display());
        std::process::exit(1);
    }
    let models = a.tf.as_ref().map(|(m, _, _)| tf_models(m)).unwrap_or_default();
    let (mut jobs, fresh, keep) = collect_jobs(&a, &models);
    let unsafe_ids = jobs.len();
    jobs.retain(|j| hypodj_core::store::is_storable_id(&j.id));
    if jobs.len() < unsafe_ids {
        eprintln!("hypodj-mir: skipped {} songs whose id is not a plain file name", unsafe_ids - jobs.len());
    }
    let held = hold_failed(&mut jobs, &a, &models);
    if held > 0 {
        println!("hypodj-mir: {held} held back by an earlier failure record (<id>.fail in {})", a.out.display());
    }
    let truncated = a.limit.is_some_and(|n| jobs.len() > n);
    if let Some(n) = a.limit {
        jobs.truncate(n);
    }
    let total = jobs.len();
    println!(
        "hypodj-mir: {fresh} up to date, {total} to analyse, models [{}]",
        models.join(", ")
    );
    if total == 0 {
        finish_pass(&a.out, keep.as_ref(), truncated);
        return;
    }
    let tmp = std::env::temp_dir().join(format!("hypodj-mir-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).expect("temp dir");
    // Admission assumes the full budget per worker for either child: the classic
    // extractor is the heavier one (0.8 MiB per second, 2.2 GiB at the length cap).
    let (cpus, per_mem) = (if a.tf.is_some() { TF_CPUS } else { 1 }, a.worker_memory);
    let (online, usable) = (online_cpus(), usable_cpus());
    println!(
        "hypodj-mir: {usable} usable of {online} online CPUs; worker memory budget {} MiB, host floor {} MiB",
        a.worker_memory >> 20,
        HOST_FLOOR >> 20
    );
    // An unreadable meminfo must not read as "no memory": the guard would kill a
    // worker every few seconds for nothing.
    let host = guard::HostGuard::new(HOST_FLOOR, || mem_available_opt().unwrap_or(u64::MAX));
    let running = std::sync::atomic::AtomicUsize::new(0);
    let queue = Mutex::new(jobs.into_iter().collect::<VecDeque<_>>());
    let done = Mutex::new((0usize, 0usize, Duration::ZERO)); // (written, failed, wall sum)
    let doubtful: Mutex<Vec<(Job, JobError)>> = Mutex::new(Vec::new());
    let stalled: Mutex<Option<Instant>> = Mutex::new(None);
    let stop = std::sync::atomic::AtomicBool::new(false);
    // Failures that are not per-track outcomes already on record (a memory kill, a
    // length refusal): what makes a run with nothing written exit non-zero.
    let unexplained = std::sync::atomic::AtomicUsize::new(0);
    let started = Instant::now();
    std::thread::scope(|s| {
        for w in 0..a.jobs {
            let (a, models, tmp, queue, done, running, host, doubtful, stalled, unexplained, stop) =
                (&a, &models, &tmp, &queue, &done, &running, &host, &doubtful, &stalled, &unexplained, &stop);
            s.spawn(move || loop {
                // Measure BEFORE taking a track: worker w runs only while the
                // headroom allows more than w workers.
                loop {
                    let allowed = features::workers_for(
                        online,
                        usable,
                        load1(),
                        running.load(Ordering::SeqCst) * cpus,
                        cpus,
                        admission_memory(mem_available(), cgroup_headroom(), RESERVE),
                        RESERVE,
                        per_mem,
                        a.jobs,
                    );
                    if w < allowed {
                        break;
                    }
                    if queue.lock().unwrap().is_empty() {
                        return;
                    }
                    println!(
                        "hypodj-mir: worker {w} yielding (load {:.1}, {:.1} GiB free)",
                        load1(),
                        mem_available() as f64 / GIB as f64
                    );
                    // Nothing running and still refused: the limits can never fit a
                    // worker (or something else holds the memory). Say so and stop,
                    // rather than yield for ever with the timer unit stuck active.
                    if w == 0 && running.load(Ordering::SeqCst) == 0 {
                        let since = *stalled.lock().unwrap().get_or_insert_with(Instant::now);
                        if since.elapsed() > STALL_LIMIT {
                            eprintln!(
                                "hypodj-mir: no worker could start for {} minutes with nothing running (worker budget {} MiB); check the unit's memory limits",
                                STALL_LIMIT.as_secs() / 60,
                                a.worker_memory >> 20
                            );
                            stop.store(true, Ordering::SeqCst);
                        }
                    }
                    if stop.load(Ordering::SeqCst) {
                        return;
                    }
                    std::thread::sleep(YIELD_SLEEP);
                }
                *stalled.lock().unwrap() = None;
                let Some(job) = queue.lock().unwrap().pop_front() else { return };
                let t0 = Instant::now();
                running.fetch_add(1, Ordering::SeqCst);
                let res = analyse(a, models, tmp, w, &job, host).and_then(|ff| {
                    let bytes = serde_json::to_vec(&ff).map_err(|e| JobError::Other(e.to_string()))?;
                    hypodj_core::resume::atomic_write_bytes(
                        &features::file_path(&a.out, &job.id),
                        &bytes,
                    )
                    .map_err(|e| JobError::Other(e.to_string()))?;
                    // Analysed after all (a raised budget, a smaller file): the old
                    // record is obsolete.
                    let _ = std::fs::remove_file(features::fail_path(&a.out, &job.id));
                    Ok(ff)
                });
                running.fetch_sub(1, Ordering::SeqCst);
                let dt = t0.elapsed();
                let mut d = done.lock().unwrap();
                let failure = match res {
                    Ok(ff) => {
                        d.0 += 1;
                        d.2 += dt;
                        println!(
                            "[{}/{}] {} ({}) {:.1}s: {}",
                            d.0 + d.1,
                            total,
                            job.label,
                            job.id,
                            dt.as_secs_f64(),
                            summary(&ff)
                        );
                        None
                    }
                    Err(e) => {
                        d.1 += 1;
                        println!("[{}/{}] {} ({}) FAILED: {e}", d.0 + d.1, total, job.label, job.id);
                        Some(e)
                    }
                };
                drop(d); // the record is a disk write: not under the shared counter lock
                match failure {
                    // Per-track by nature: the track outgrew its budget or its cap.
                    Some(e @ (JobError::Memory { .. } | JobError::TooLong { .. })) => {
                        record_failure(&a.out, &job, models, &e)
                    }
                    // An exit code could as well be a broken install: held until the
                    // run is known to work (below).
                    Some(e @ JobError::Failed(_)) => doubtful.lock().unwrap().push((job, e)),
                    Some(_) => {
                        unexplained.fetch_add(1, Ordering::SeqCst);
                    }
                    None => {}
                }
            });
        }
    });
    let _ = std::fs::remove_dir_all(&tmp);
    let stopped = stop.load(Ordering::SeqCst);
    // A stalled run did not cover the library: no marker, no prune.
    if !stopped {
        finish_pass(&a.out, keep.as_ref(), truncated);
    }
    let (written, failed, wall) = *done.lock().unwrap();
    // Exit-code failures count against their tracks only when this run also
    // analysed something: then the install works and the files are the problem.
    // A run where nothing succeeded may just be a broken extractor or wheel, and
    // must not hold back the whole library.
    let doubtful = doubtful.into_inner().unwrap();
    // "The install works" is shown by this run writing a file, or, in the steady
    // state where almost everything is already fresh, by that fresh library plus
    // only a handful of failures (a broken extractor would fail every track).
    let works = written > 0 || (fresh > 0 && doubtful.len() <= 3);
    // Decided per track: recorded when the install is shown to work, or when this
    // exact file already carries an `error` record (an earlier run proved the
    // install then, and the back-off must keep counting).
    let mut unrecorded = 0;
    for (job, e) in &doubtful {
        let known = features::read_failure(&features::fail_path(&a.out, &job.id))
            .is_some_and(|r| r.reason == features::FailReason::Error && r.describes(&job.id, &job.source, &models));
        if works || known {
            record_failure(&a.out, job, &models, e);
        } else {
            unrecorded += 1;
        }
    }
    if unrecorded > 0 {
        println!("hypodj-mir: nothing was written and the library is not up to date, so {unrecorded} failures are not recorded against their tracks");
    }
    let (cpu, maxrss) = rusage_children();
    println!(
        "hypodj-mir: wrote {written}, failed {failed}; wall {:.1}s total, {:.1}s/track; child CPU {:.1}s ({:.1}s/track); peak child RSS {} MiB",
        started.elapsed().as_secs_f64(),
        wall.as_secs_f64() / written.max(1) as f64,
        cpu,
        cpu / (written + failed).max(1) as f64,
        maxrss >> 20
    );
    // A per-track failure (a corrupt file, a track that outgrew its memory budget)
    // is reported above and counted, and recorded as `<id>.fail` so the next run
    // backs off instead of retrying it every night; it is not the batch failing.
    // Only a run that wrote nothing while some failure is unexplained is: a memory
    // kill or a length refusal is a normal, recorded outcome.
    if stopped {
        std::process::exit(3);
    }
    if written == 0 && unexplained.load(Ordering::SeqCst) + unrecorded > 0 {
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hypodj_core::model::SongId;
    use hypodj_core::store::Fingerprint;

    fn tmp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hypodj-mir-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(p: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, bytes).unwrap();
    }

    fn entry(id: &str, path: &str, size: u64) -> LibraryEntry {
        let suffix = path.rsplit_once('.').map(|(_, x)| x.to_string());
        LibraryEntry {
            id: SongId(id.into()),
            path: path.into(),
            fingerprint: Fingerprint {
                size,
                suffix: hypodj_core::store::sanitize_suffix(suffix.as_deref()),
                created: Some("2024-01-01T00:00:00Z".into()),
                indexed: None,
            },
            label: format!("a - {id}"),
            duration_secs: None,
        }
    }

    fn feature(id: &str, source: SourceKey) -> FeatureFile {
        FeatureFile {
            schema: FEATURES_SCHEMA,
            song_id: id.into(),
            source,
            extractor: ExtractorInfo { name: EXTRACTOR_NAME.into(), version: EXTRACTOR_VERSION.into(), models: vec![] },
            scalars: Scalars { arousal: Some(5.0), ..Default::default() },
            embedding: None,
            timeline: Default::default(),
        }
    }

    #[test]
    fn resolve_in_confines_paths_under_the_root() {
        let root = tmp("confine");
        let music = root.join("music");
        write(&music.join("A/B/01.flac"), b"abc");
        write(&root.join("secret.flac"), b"abc");
        assert_eq!(resolve_in(&music, "A/B/01.flac"), Some(music.join("A/B/01.flac").canonicalize().unwrap()));
        for bad in ["", "/etc/passwd", "../secret.flac", "A/../../secret.flac", "A//B/../B/01.flac"] {
            assert_eq!(resolve_in(&music, bad), None, "{bad:?} must be refused");
        }
        // A symlink inside the root that points out of it is refused too.
        std::os::unix::fs::symlink(root.join("secret.flac"), music.join("A/escape.flac")).unwrap();
        assert_eq!(resolve_in(&music, "A/escape.flac"), None);
        // The index walk never follows it either.
        let ix = DiskIndex::scan(&music);
        assert_eq!(ix.files, 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn library_jobs_resolve_by_path_then_by_size_and_skip_a_size_mismatch() {
        let root = tmp("jobs");
        let (music, out) = (root.join("music"), root.join("out"));
        std::fs::create_dir_all(&out).unwrap();
        // Real path reported, right size.
        write(&music.join("Art/Alb/01 - One.flac"), b"0123456789");
        // Synthesized path (Navidrome without "report real path"): found by size.
        write(&music.join("[1971] Alb/Art - Alb - 02 Two.flac"), b"01234567890123");
        // Reported path exists but holds other bytes (mid-copy): no other file of
        // the reported size, so it is skipped, never analysed.
        write(&music.join("Art/Alb/03 - Three.flac"), b"short");
        // Two different files of one size: ambiguous, skipped.
        write(&music.join("X/a.mp3"), b"aaaa");
        write(&music.join("Y/b.mp3"), b"bbbb");
        // Two byte-identical copies of a duplicated album: either is the song.
        write(&music.join("D1/dup.ogg"), b"same-bytes");
        write(&music.join("D2/dup2.ogg"), b"same-bytes");
        let entries = vec![
            entry("one", "Art/Alb/01 - One.flac", 10),
            entry("two", "Art/Alb/02 - Two.flac", 14),
            entry("three", "Art/Alb/03 - Three.flac", 99),
            entry("amb", "Z/zz.mp3", 4),
            entry("dup", "Art/Dup/dup.ogg", 10),
            entry("traversal", "../../etc/passwd.flac", 3),
        ];
        let disk = DiskIndex::scan(&music);
        let r = library_jobs(&music, &disk, &entries, &out, &[]);
        let got: HashMap<&str, &Path> = r.jobs.iter().map(|j| (j.id.as_str(), j.audio.as_path())).collect();
        assert_eq!(got.len(), 3, "{got:?}");
        assert!(got["one"].ends_with("Art/Alb/01 - One.flac"));
        assert!(got["two"].ends_with("[1971] Alb/Art - Alb - 02 Two.flac"));
        assert!(got["dup"].ends_with("D1/dup.ogg"));
        assert_eq!((r.fresh, r.unresolved), (0, 3));
        // The job carries the store fingerprint, so a valid file makes it fresh.
        let one = r.jobs.iter().find(|j| j.id == "one").unwrap();
        assert_eq!(one.source, SourceKey::from(&entries[0].fingerprint));
        let ff = feature("one", one.source.clone());
        hypodj_core::resume::atomic_write_bytes(&features::file_path(&out, "one"), &serde_json::to_vec(&ff).unwrap()).unwrap();
        let r2 = library_jobs(&music, &disk, &entries, &out, &[]);
        assert_eq!(r2.fresh, 1);
        assert!(r2.jobs.iter().all(|j| j.id != "one"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn prune_removes_unlisted_ids_and_never_on_an_empty_listing() {
        let dir = tmp("prune");
        for n in ["a.json", "b.json", ".pull-index", "notes.txt"] {
            write(&dir.join(n), b"{}");
        }
        assert_eq!(prune(&dir, &HashSet::new()), 0, "an empty listing prunes nothing");
        assert!(dir.join("b.json").exists());
        assert_eq!(prune(&dir, &HashSet::from(["a".to_string()])), 1);
        assert!(dir.join("a.json").exists() && !dir.join("b.json").exists());
        assert!(dir.join(".pull-index").exists() && dir.join("notes.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_listing_reads_caddy_browse_json_and_refuses_a_non_listing() {
        let body = r#"[
            {"name":"s1.json","size":120,"url":"./s1.json","mod_time":"2026-11-29T03:31:00Z","mode":416,"is_dir":false,"is_symlink":false},
            {"name":"sub","size":0,"mod_time":"x","is_dir":true},
            {"name":"../evil.json","size":1,"mod_time":"x","is_dir":false},
            {"name":".pull-index","size":1,"mod_time":"x","is_dir":false},
            {"name":"README","size":1,"mod_time":"x","is_dir":false}
        ]"#;
        let (files, marker) = parse_listing(body).unwrap();
        assert_eq!(files, vec![Listed { name: "s1.json".into(), size: 120, mod_time: "2026-11-29T03:31:00Z".into() }]);
        assert_eq!(marker, None);
        let with_marker = r#"[{"name":"pass.complete","size":30,"mod_time":"m","is_dir":false}]"#;
        assert_eq!(parse_listing(with_marker).unwrap().1.map(|l| l.name), Some(PASS_MARKER.to_string()));
        // An HTML page or a truncated body is not a complete listing.
        assert_eq!(parse_listing("<html>"), None);
        assert_eq!(parse_listing(r#"[{"name":"s1.json""#), None);
        assert_eq!(parse_listing(r#"{"error":"x"}"#), None);
    }

    #[test]
    fn plan_pull_fetches_only_changes_and_prunes_only_after_a_nonempty_listing() {
        let l = |n: &str, s: u64, m: &str| Listed { name: n.into(), size: s, mod_time: m.into() };
        let listing = vec![l("same.json", 10, "t1"), l("moved.json", 10, "t2"), l("new.json", 5, "t1"), l("lost.json", 7, "t1")];
        let index: HashMap<String, (u64, String)> = [
            ("same.json", (10, "t1")),
            ("moved.json", (10, "t1")),
            ("lost.json", (7, "t1")),
            ("gone.json", (3, "t0")),
        ]
        .into_iter()
        .map(|(n, (s, m))| (n.to_string(), (s, m.to_string())))
        .collect();
        // lost.json is indexed but missing locally: refetched.
        let local: HashSet<String> = ["same.json", "moved.json", "gone.json"].iter().map(|s| s.to_string()).collect();
        let (fetch, remove) = plan_pull(&listing, &index, &local, true);
        let names: Vec<&str> = fetch.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["moved.json", "new.json", "lost.json"]);
        assert_eq!(remove, ["gone.json"]);
        // Up to date: nothing to do. An empty listing removes nothing.
        let (f, r) = plan_pull(&listing[..1], &index, &HashSet::from(["same.json".to_string()]), true);
        assert!(f.is_empty() && r.is_empty());
        let (f, r) = plan_pull(&[], &index, &local, true);
        assert!(f.is_empty() && r.is_empty());
        // Not allowed to prune: fetches still happen, nothing is removed.
        let (f, r) = plan_pull(&listing, &index, &local, false);
        assert_eq!(f.len(), 3);
        assert!(r.is_empty());
    }

    #[test]
    fn accept_feature_requires_the_named_valid_file() {
        let ff = feature("s1", SourceKey { size: 1, suffix: "flac".into(), created: None });
        let body = serde_json::to_vec(&ff).unwrap();
        assert!(accept_feature("s1.json", &body));
        assert!(!accept_feature("s2.json", &body), "a file is only the answer for its own id");
        assert!(!accept_feature("s1.json", b"{\"truncated"));
        let mut bad = ff.clone();
        bad.scalars.voice = Some(2.0); // a probability out of range
        assert!(!accept_feature("s1.json", &serde_json::to_vec(&bad).unwrap_or_default()));
    }

    #[test]
    fn pull_offline_touches_nothing() {
        let dir = tmp("offline");
        write(&dir.join("keep.json"), b"{}");
        write(&dir.join(PULL_INDEX), b"keep.json\t2\tt\n");
        // A port nothing listens on: connection refused, i.e. offline.
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        match pull(&format!("http://127.0.0.1:{port}/hypodj-features/"), &dir) {
            Err(PullError::Offline(_)) => {}
            other => panic!("expected offline, got {other:?}"),
        }
        assert_eq!(std::fs::read(dir.join("keep.json")).unwrap(), b"{}");
        assert_eq!(std::fs::read(dir.join(PULL_INDEX)).unwrap(), b"keep.json\t2\tt\n");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn may_prune_needs_a_finished_pass_that_covers_the_listing() {
        let l = |n: &str| Listed { name: n.into(), size: 1, mod_time: "t".into() };
        let one = vec![l("a.json")];
        let three = vec![l("a.json"), l("b.json"), l("c.json")];
        // The server's first pass is still running: no marker, never prune.
        assert!(!may_prune(&one, None));
        assert!(!may_prune(&three, None));
        let m = PassMarker { pass: 1, songs: 3, files: 3 };
        assert!(may_prune(&three, Some(m)));
        // Fewer files than the finished pass left: mid-rewrite or damaged.
        assert!(!may_prune(&one, Some(m)));
        assert!(!may_prune(&three, Some(PassMarker { files: 0, ..m })));
        assert_eq!(PassMarker::parse(m.to_json().as_bytes()), Some(m));
        assert_eq!(PassMarker::parse(b"{}"), None);
    }

    #[test]
    fn finish_pass_prunes_and_marks_only_a_whole_pass() {
        let dir = tmp("finish");
        for n in ["a.json", "b.json", "gone.json"] {
            write(&dir.join(n), b"{}");
        }
        let keep: HashSet<String> = ["a", "b"].iter().map(|s| s.to_string()).collect();
        // Incomplete listing or a --limit run: nothing pruned, no marker.
        assert_eq!(finish_pass(&dir, None, false), None);
        assert_eq!(finish_pass(&dir, Some(&keep), true), None);
        assert_eq!(finish_pass(&dir, Some(&HashSet::new()), false), None);
        assert!(dir.join("gone.json").exists() && !dir.join(PASS_MARKER).exists());
        // A whole pass prunes, then publishes what it left.
        let m = finish_pass(&dir, Some(&keep), false).unwrap();
        assert_eq!((m.songs, m.files), (2, 2));
        assert!(!dir.join("gone.json").exists());
        assert_eq!(PassMarker::parse(&std::fs::read(dir.join(PASS_MARKER)).unwrap()), Some(m));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn job(id: &str) -> Job {
        Job {
            id: id.into(),
            label: id.into(),
            audio: PathBuf::from("/nonexistent"),
            source: SourceKey { size: 1, suffix: "flac".into(), created: None },
            duration: None,
        }
    }

    fn args(out: &Path, worker_memory: u64, max_track_secs: u64) -> Args {
        Args {
            source: Source::Store(PathBuf::from("/nonexistent")),
            out: out.to_path_buf(),
            extractor: "x".into(),
            tf: None,
            jobs: 1,
            limit: None,
            allow_battery: false,
            worker_memory,
            max_track_secs,
        }
    }

    #[test]
    fn classic_length_comes_from_the_audio_properties() {
        assert_eq!(classic_length_secs(r#"{"metadata":{"audio_properties":{"length":170.3}}}"#), Some(170.3));
        assert_eq!(classic_length_secs(r#"{"metadata":{}}"#), None);
        assert_eq!(classic_length_secs("not json"), None);
        assert_eq!(classic_length_secs(r#"{"metadata":{"audio_properties":{"length":-1}}}"#), None);
    }

    #[test]
    fn only_failures_that_will_not_fix_themselves_are_recorded() {
        use features::FailReason::*;
        let mem = JobError::Memory { peak: 4 << 30, budget: 3 << 30 };
        assert_eq!(mem.record().map(|r| (r.0, r.2)), Some((MemoryBudget, 3 << 30)));
        assert!(mem.to_string().starts_with("memory_budget:"));
        let long = JobError::TooLong { secs: 40000, max: 2700 };
        assert_eq!(long.record().map(|r| (r.0, r.2)), Some((TooLong, 2700)));
        assert_eq!(JobError::Failed("exited 1".into()).record().map(|r| r.0), Some(Error));
        assert_eq!(JobError::Other("cannot run python".into()).record(), None, "a broken install is not the track's fault");
        assert_eq!(JobError::HostLow { avail: 1 << 20 }.record(), None, "a host squeeze is not the track's fault");
    }

    #[test]
    fn a_memory_failure_is_held_back_until_the_budget_is_raised_then_cleared_by_success() {
        let dir = tmp("heldfail");
        let models = vec!["m".to_string()];
        let j = job("s1");
        record_failure(&dir, &j, &models, &JobError::Memory { peak: 4 << 30, budget: 3 << 30 });
        let rec = features::read_failure(&features::fail_path(&dir, "s1")).expect("written");
        assert_eq!((rec.reason, rec.limit, rec.attempts), (features::FailReason::MemoryBudget, 3 << 30, 1));
        assert!(!dir.join("s1.json").exists(), "no feature file for a failed track");

        let mut jobs = vec![job("s1"), job("s2")];
        assert_eq!(hold_failed(&mut jobs, &args(&dir, 3 << 30, 2700), &models), 1);
        assert_eq!(jobs.iter().map(|j| j.id.as_str()).collect::<Vec<_>>(), ["s2"], "the batch carries on with the rest");
        let mut jobs = vec![job("s1")];
        assert_eq!(hold_failed(&mut jobs, &args(&dir, 6 << 30, 2700), &models), 0, "a raised budget retries it");

        record_failure(&dir, &j, &models, &JobError::Memory { peak: 7 << 30, budget: 6 << 30 });
        let again = features::read_failure(&features::fail_path(&dir, "s1")).unwrap();
        assert_eq!((again.attempts, again.limit), (2, 6 << 30));

        record_failure(&dir, &job("s3"), &models, &JobError::HostLow { avail: 0 });
        record_failure(&dir, &job("s4"), &models, &JobError::Other("boom".into()));
        assert!(!features::fail_path(&dir, "s3").exists() && !features::fail_path(&dir, "s4").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_track_over_the_length_cap_is_refused_before_any_child_runs() {
        let dir = tmp("precap");
        let host = guard::HostGuard::new(0, || u64::MAX);
        let mut j = job("long");
        j.duration = Some(3 * 3600);
        // The extractor path does not exist: reaching it would be a Spawn error.
        let r = analyse(&args(&dir, 3 << 30, 2700), &[], &dir, 0, &j, &host);
        assert_eq!(r.err(), Some(JobError::TooLong { secs: 3 * 3600, max: 2700 }));
        let mut ok = job("short");
        ok.duration = Some(600);
        let r = analyse(&args(&dir, 3 << 30, 2700), &[], &dir, 0, &ok, &host);
        assert!(matches!(r, Err(JobError::Other(ref e)) if e.contains("cannot run")), "{r:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn page_cache_does_not_count_against_cgroup_room() {
        let g = 1u64 << 30;
        // 5G limit, 3G "used" of which 2.5G is reclaimable file cache: 4.5G left.
        let stat = format!("anon {g}\nfile {}\ninactive_file {}\nactive_file {}\nslab_reclaimable 0\n", 5 * g / 2, g, 3 * g / 2);
        assert_eq!(cgroup_room(&(5 * g).to_string(), Some("max"), &(3 * g).to_string(), Some(&stat)), Some(5 * g - g / 2));
        // memory.high tighter than memory.max wins; "max" means no limit at all.
        assert_eq!(cgroup_room(&(6 * g).to_string(), Some(&(4 * g).to_string()), &g.to_string(), None), Some(3 * g));
        assert_eq!(cgroup_room("max", Some("max"), "100", None), None);
        assert_eq!(cgroup_room(&g.to_string(), None, &(2 * g).to_string(), None), Some(0));
    }

    #[test]
    fn a_decoder_crash_is_the_files_fault_a_kill_is_not() {
        let crash = guarded(guard::RunError::Signalled(libc::SIGSEGV), "x");
        assert!(matches!(crash, JobError::Failed(_)) && crash.record().is_some());
        let kill = guarded(guard::RunError::Signalled(libc::SIGKILL), "x");
        assert!(matches!(kill, JobError::Other(_)) && kill.record().is_none());
    }

    #[test]
    fn admission_memory_is_the_tighter_of_the_host_and_the_cgroup() {
        let g = 1u64 << 30;
        assert_eq!(admission_memory(10 * g, None, 3 * g), 10 * g, "no cgroup limit");
        // A 4G cgroup with 3G used leaves 1G: after the 3G host reserve comes off in
        // `workers_for`, 1G is what a worker may use.
        assert_eq!(admission_memory(10 * g, Some(g), 3 * g) - 3 * g, g);
        assert_eq!(admission_memory(5 * g, Some(8 * g), 3 * g), 5 * g, "the host is tighter");
        assert_eq!(admission_memory(10 * g, Some(0), 3 * g), 3 * g, "a full cgroup admits nothing");
        let workers = |room| features::workers_for(16, 16, 0.0, 0, 2, admission_memory(10 * g, room, 3 * g), 3 * g, 3 * g, 4);
        assert_eq!(workers(None), 2);
        assert_eq!(workers(Some(4 * g)), 1, "a 4G cgroup fits one 3G worker, not two");
        assert_eq!(workers(Some(2 * g)), 0);
    }

    #[test]
    fn prune_also_tidies_failure_records_for_dropped_songs() {
        let dir = tmp("prunefail");
        for n in ["keep.json", "keep.fail", "gone.fail"] {
            write(&dir.join(n), b"{}");
        }
        assert_eq!(prune(&dir, &HashSet::from(["keep".to_string()])), 0, "records are not counted");
        assert!(dir.join("keep.fail").exists() && !dir.join("gone.fail").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
