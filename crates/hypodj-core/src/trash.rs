//! Remove from library: a HUMAN verb that moves one song's file into
//! `<library>/.trash/<yyyy-mm-dd>/<original relative path>` and writes down how to
//! put it back, and `restore`, which does.
//!
//! # Why it is not a `plan::Action`
//!
//! The rule in CLAUDE.md is "never surface to an agent an operation the journal
//! cannot retract". This one lands on the NAS disk and on the server's index, so
//! no in-memory snapshot describes it; its retraction is this module's manifest,
//! not the journal. So it is a wire verb (`remove`, `restore`) and an `nl`
//! announcement only the announcement desk acts on, exactly like acquire's verbs
//! (`docs/design/acquire.md` 3.3). Nothing in `plan.rs`, the executor or
//! `run_action_outcome` can name it, and `dj-mcp` has no tool that reaches it
//! (both tested).
//!
//! # Where each part is decided
//!
//! Locating the file is LOCAL and read-only: the server's `path` is only a hint
//! (Navidrome synthesizes it unless "report real path" is on), so the file is
//! found under `[acquire].library_dir` (the soft NFS mount `/mnt/nas/Music`), and
//! refused when it escapes the library, sits behind a symlink, is in the trash, or
//! the library overlaps the offline store. `restore list` reads the manifests over
//! the same mount, also read-only.
//!
//! The MOVE is not done here. slskd album folders on the NAS are writable only by
//! the NAS's `music-services` group, which this host's account is not in, so a
//! rename over NFS fails EACCES. Every move goes through the NAS's door instead:
//! an ssh forced command, `music-trash-door`, that takes ONE JSON request line on
//! stdin and answers ONE JSON line on stdout ([`Door`]). The door re-checks the
//! path, does the no-clobber move and writes the manifest line on the NAS; this
//! side maps its answer to a human line. There is no NFS-rename fallback: without
//! a door, remove says the door is not configured.
//!
//! Purging the trash after 30 days is the NAS's job.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use chrono::{DateTime, FixedOffset};
use serde::{Deserialize, Serialize};

/// The trash directory, directly under the library root. A dot-directory so the
/// library scanner skips it, and so the locate walk skips it too.
pub const TRASH_DIR: &str = ".trash";
/// One per day directory, one JSON line per removal.
pub const MANIFEST: &str = "manifest.jsonl";
/// What the NAS purge keeps, for the human text only.
pub const KEEP_DAYS: u32 = 30;

/// Which way a door call moves a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Trash,
    Restore,
}

impl Op {
    fn wire(self) -> &'static str {
        match self {
            Op::Trash => "trash",
            Op::Restore => "restore",
        }
    }
}

/// The door's refusal codes (`{"ok":false,"error":...}`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DoorCode {
    BadPath,
    Symlink,
    NotFound,
    Exists,
    Eacces,
    Io,
    /// Not JSON, a missing or wrong `v`, an unknown op, or a `meta` that is not
    /// an object. (A bad trash date is `bad_path`.)
    BadRequest,
}

impl DoorCode {
    fn parse(s: &str) -> Option<DoorCode> {
        Some(match s {
            "bad_path" => DoorCode::BadPath,
            "symlink" => DoorCode::Symlink,
            "not_found" => DoorCode::NotFound,
            "exists" => DoorCode::Exists,
            "eacces" => DoorCode::Eacces,
            "io" => DoorCode::Io,
            "bad_request" => DoorCode::BadRequest,
            _ => return None,
        })
    }
}

/// Why a remove or restore did not happen. `Display` is the line the listener
/// reads, so each one says what to do or what was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrashError {
    /// No `[acquire].library_dir` is configured.
    NotConfigured,
    /// No `[acquire.door]` is configured, so nothing can move.
    DoorNotConfigured,
    /// The library path did not answer (soft NFS away, not a directory).
    Unreachable(String),
    /// The library and the offline store overlap; the store deletes what it does
    /// not recognise, so neither side may contain the other.
    StoreOverlap(String),
    /// The path is outside the library, inside the trash, or behind a symlink.
    Outside(String),
    /// No file for the song could be found in the library.
    NotFound(String),
    /// Several files could be the song; nothing is guessed for a delete.
    Ambiguous(String, usize),
    /// The trash holds nothing to restore.
    NothingToRestore,
    /// The trash holds nothing matching what was named.
    NoMatch(String),
    /// The door answered and refused: nothing was moved.
    Door { op: Op, code: DoorCode, path: String, detail: String },
    /// The door call itself failed (would not start, timed out, closed, answered
    /// garbage). Whether the move happened is unknown.
    DoorFailed(String),
    /// Any other local I/O failure, with what was being done.
    Io(String),
}

impl std::fmt::Display for TrashError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TrashError::NotConfigured => {
                write!(f, "remove needs the library folder: set [acquire] library_dir in the config")
            }
            TrashError::DoorNotConfigured => write!(
                f,
                "the NAS trash door is not configured: set [acquire.door] ssh and key in the config - nothing was moved"
            ),
            TrashError::Unreachable(why) => write!(f, "the library is not reachable ({why}) - nothing was moved"),
            TrashError::StoreOverlap(p) => write!(
                f,
                "refused: the library and the offline store overlap ({p}) - nothing was moved"
            ),
            TrashError::Outside(p) => write!(f, "refused: {p} is not a file inside the library"),
            TrashError::NotFound(p) => write!(f, "no file for this song in the library (server says {p})"),
            TrashError::Ambiguous(p, n) => {
                write!(f, "refused: {n} files could be this song (server says {p}) - nothing was moved")
            }
            TrashError::NothingToRestore => write!(f, "the trash is empty - nothing to restore"),
            TrashError::NoMatch(s) => write!(f, "nothing in the trash matches {s}"),
            TrashError::Door { op, code, path, detail } => {
                let why = if detail.is_empty() { String::new() } else { format!(" ({detail})") };
                match (code, op) {
                    // The door also says bad_path for a trash date outside its today
                    // plus or minus one day, so its own detail is the reason shown.
                    (DoorCode::BadPath, _) if !detail.is_empty() => {
                        write!(f, "refused by the NAS: {detail} ({path}) - nothing was moved")
                    }
                    (DoorCode::BadPath, _) => {
                        write!(f, "refused by the NAS: {path} is not a plain library path - nothing was moved")
                    }
                    (DoorCode::Symlink, _) => {
                        write!(f, "refused by the NAS: {path} is behind a symlink{why} - nothing was moved")
                    }
                    (DoorCode::NotFound, Op::Trash) => {
                        write!(f, "the NAS has no file at {path}{why} - nothing was moved")
                    }
                    (DoorCode::NotFound, Op::Restore) => {
                        write!(f, "the NAS trash no longer holds {path}{why} - nothing was moved")
                    }
                    (DoorCode::Exists, Op::Trash) => {
                        write!(f, "refused: {path} is already in today's trash - nothing was moved")
                    }
                    (DoorCode::Exists, Op::Restore) => write!(f, "refused: {path} already exists - nothing was moved"),
                    (DoorCode::Eacces, _) => {
                        // The folder the move writes into or out of: the file's
                        // own folder for a trash, the original folder for a restore.
                        let dir = Path::new(path).parent().map(|p| p.display().to_string()).filter(|d| !d.is_empty());
                        let dir = dir.unwrap_or_else(|| "at the library root".into());
                        write!(f, "refused by the NAS: the door has no write access to the folder {dir}{why} - nothing was moved")
                    }
                    (DoorCode::BadRequest, _) => write!(
                        f,
                        "refused by the NAS door as a bad request{why} - nothing was moved (hypodj and the door disagree on the request format)"
                    ),
                    (DoorCode::Io, _) => write!(f, "the NAS door hit an I/O error on {path}{why}"),
                }
            }
            TrashError::DoorFailed(why) => write!(
                f,
                "the NAS trash door {why} - the move may or may not have happened, `restore list` shows the trash"
            ),
            TrashError::Io(e) => write!(f, "{e}"),
        }
    }
}

fn io_err(what: &str, p: &Path, e: io::Error) -> TrashError {
    TrashError::Io(format!("{what} {}: {e}", p.display()))
}

/// The NAS's `music-trash-door`, reached as
/// `ssh -i <key> -o IdentitiesOnly=yes -o IdentityAgent=none -o BatchMode=yes <dest> music-trash-door`
/// (the forced command ignores the argument). One JSON line in, one JSON line
/// out, bounded by a timeout. `program` stands in for `ssh` (a test door, or a
/// wrapper); it receives the same arguments.
#[derive(Debug, Clone)]
pub struct Door {
    argv: Vec<OsString>,
    timeout: Duration,
}

/// How long a door call may take before it is abandoned (and the child killed).
pub const DOOR_TIMEOUT: Duration = Duration::from_secs(20);

impl Door {
    /// From `[acquire.door]`: `None` unless both `ssh` and `key` are set.
    pub fn from_config(c: &crate::config::DoorConfig) -> Option<Door> {
        let (dest, key) = (c.ssh.as_ref()?, c.key.as_ref()?);
        let program = c.program.clone().unwrap_or_else(|| PathBuf::from("ssh"));
        let mut argv: Vec<OsString> = vec![program.into(), "-i".into(), key.into()];
        // Host key checking stays on: the NAS key is pinned in known_hosts.
        for o in ["IdentitiesOnly=yes", "IdentityAgent=none", "BatchMode=yes"] {
            argv.push("-o".into());
            argv.push(o.into());
        }
        argv.push(dest.into());
        argv.push("music-trash-door".into());
        let timeout = c
            .timeout_secs
            .and_then(|s| Duration::try_from_secs_f64(s).ok())
            .filter(|d| !d.is_zero())
            .unwrap_or(DOOR_TIMEOUT);
        Some(Door { argv, timeout })
    }

    /// Send one request, read one reply. `Ok` is the door's `moved_to`.
    pub async fn call(&self, req: &DoorRequest) -> Result<String, TrashError> {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
        let mut line = serde_json::to_string(req).map_err(|e| TrashError::Io(e.to_string()))?;
        line.push('\n');
        let prog = self.argv[0].to_string_lossy().into_owned();
        let mut child = tokio::process::Command::new(&self.argv[0])
            .args(&self.argv[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| TrashError::DoorFailed(format!("could not be started ({prog}: {e})")))?;
        let (Some(mut stdin), Some(stdout), Some(mut stderr)) = (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return Err(TrashError::DoorFailed("had no pipes".into()));
        };
        let exchange = async {
            stdin.write_all(line.as_bytes()).await?;
            stdin.shutdown().await?;
            drop(stdin);
            let mut reply = String::new();
            tokio::io::BufReader::new(stdout).read_line(&mut reply).await?;
            let mut err = String::new();
            if reply.trim().is_empty() {
                // Closed without answering: what it said on stderr (ssh's own
                // "Permission denied (publickey)") is the reason.
                let _ = (&mut stderr).take(4096).read_to_string(&mut err).await;
            }
            Ok::<_, io::Error>((reply, err))
        };
        let (reply, err) = match tokio::time::timeout(self.timeout, exchange).await {
            Err(_) => {
                let _ = child.start_kill();
                return Err(TrashError::DoorFailed(format!("did not answer within {} s", self.timeout.as_secs_f64())));
            }
            Ok(Err(e)) => {
                let _ = child.start_kill();
                return Err(TrashError::DoorFailed(format!("call failed ({e})")));
            }
            Ok(Ok(r)) => r,
        };
        // Reap it off this path: a door that lingers after answering is killed.
        tokio::spawn(async move {
            if tokio::time::timeout(Duration::from_secs(5), child.wait()).await.is_err() {
                let _ = child.kill().await;
            }
        });
        parse_reply(&reply, &err, req)
    }
}

/// One door request line.
#[derive(Debug, Clone, Serialize)]
pub struct DoorRequest {
    pub v: u32,
    pub op: &'static str,
    /// Library-relative. For `restore`, the ORIGINAL path.
    pub path: String,
    /// `yyyy-mm-dd`: today for `trash`, the trash folder for `restore`.
    pub date: String,
    pub meta: DoorMeta,
}

/// What the door writes into the manifest line on the NAS.
#[derive(Debug, Clone, Serialize)]
pub struct DoorMeta {
    pub song_id: String,
    pub title: String,
    pub artist: Option<String>,
    pub starred: bool,
    pub origin: String,
    pub time: String,
}

#[derive(Deserialize)]
struct DoorReply {
    ok: bool,
    #[serde(default)]
    moved_to: Option<String>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    detail: Option<String>,
}

/// PURE. Map the door's reply line (and its stderr, when it said nothing) to a
/// result. Anything but a well-formed reply is a failed call, never a success.
pub fn parse_reply(reply: &str, stderr: &str, req: &DoorRequest) -> Result<String, TrashError> {
    let op = if req.op == "restore" { Op::Restore } else { Op::Trash };
    let reply = reply.trim();
    if reply.is_empty() {
        let last = stderr.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
        return Err(TrashError::DoorFailed(if last.is_empty() {
            "closed without answering".into()
        } else {
            format!("closed without answering ({last})")
        }));
    }
    let short: String = reply.chars().take(120).collect();
    let malformed = || TrashError::DoorFailed(format!("answered something unreadable: {short}"));
    let r: DoorReply = serde_json::from_str(reply).map_err(|_| malformed())?;
    match r {
        DoorReply { ok: true, moved_to: Some(m), .. } if !m.is_empty() => Ok(m),
        DoorReply { ok: false, error: Some(code), detail, .. } => {
            let code = DoorCode::parse(&code).ok_or_else(malformed)?;
            Err(TrashError::Door { op, code, path: req.path.clone(), detail: detail.unwrap_or_default() })
        }
        _ => Err(malformed()),
    }
}

/// One manifest line. Everything `restore` needs and everything a human reading
/// the file on the NAS needs, with no reference to hypodj state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// The library-relative path the file had, and gets back.
    pub original: String,
    pub song_id: String,
    pub title: String,
    #[serde(default)]
    pub artist: Option<String>,
    /// It was starred before the remove (and was unstarred by it).
    pub starred: bool,
    /// RFC 3339, local offset.
    pub time: String,
    /// Who asked: `wire` or `nl`.
    pub origin: String,
}

/// A trashed entry and the day directory it lives in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trashed {
    pub date: String,
    pub entry: Entry,
}

impl Trashed {
    /// The file's path now, relative to the library root.
    pub fn trash_rel(&self) -> String {
        format!("{TRASH_DIR}/{}/{}", self.date, self.entry.original)
    }

    /// "Title by Artist", for the human line.
    pub fn label(&self) -> String {
        match &self.entry.artist {
            Some(a) if !a.is_empty() => format!("\"{}\" by {a}", self.entry.title),
            _ => format!("\"{}\"", self.entry.title),
        }
    }
}

/// PURE. Is `rel` a plain library-relative path: non-empty, only normal
/// components, not inside the trash.
pub fn check_rel(rel: &str) -> Result<(), TrashError> {
    let p = Path::new(rel);
    if rel.is_empty() || rel.contains('\0') {
        return Err(TrashError::Outside(format!("{rel:?}")));
    }
    let mut first = true;
    for c in p.components() {
        match c {
            Component::Normal(s) if !(first && s == TRASH_DIR) => {}
            _ => return Err(TrashError::Outside(rel.to_string())),
        }
        first = false;
    }
    Ok(())
}

/// Prove the library answers and is disjoint from the offline store. Returns the
/// canonical root every other call confines under.
///
/// `/mnt/nas` is a soft NFS mount: away from the tailnet it errors rather than
/// hangs, and that error is what the listener reads.
pub fn check_root(root: &Path, store_dir: Option<&Path>) -> Result<PathBuf, TrashError> {
    let md = fs::metadata(root).map_err(|e| TrashError::Unreachable(format!("{}: {e}", root.display())))?;
    if !md.is_dir() {
        return Err(TrashError::Unreachable(format!("{} is not a directory", root.display())));
    }
    // A listing, not just a stat: a stale soft mount can answer the stat from cache.
    fs::read_dir(root).map_err(|e| TrashError::Unreachable(format!("{}: {e}", root.display())))?;
    let canon = fs::canonicalize(root).map_err(|e| TrashError::Unreachable(format!("{}: {e}", root.display())))?;
    if let Some(s) = store_dir {
        // The store dir need not exist yet. Resolve the deepest part that does,
        // then put the rest back, so a symlinked ancestor (macOS /var is
        // /private/var) reads the same on both sides of the comparison.
        let s = canonical_or_nearest(s);
        if s.starts_with(&canon) || canon.starts_with(&s) {
            return Err(TrashError::StoreOverlap(format!("{} and {}", canon.display(), s.display())));
        }
    }
    Ok(canon)
}

/// `p` canonicalised; when `p` does not exist, its deepest existing ancestor
/// canonicalised with the missing tail appended.
///
/// Walks forward one component at a time and keeps the prefix canonical for as
/// long as it exists. A `..` is then always a plain `pop`: on an existing prefix
/// it is canonical, so its parent is the real parent; on a missing tail no
/// symlink can exist, so `miss/..` cancels by text. This is what keeps
/// `/w/alias/miss/../lib/store` equal to `/w/real/lib/store` and stops
/// `/lib/miss/../../elsewhere` from reading as inside `/lib`.
fn canonical_or_nearest(p: &Path) -> PathBuf {
    let p = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => continue,
            Component::ParentDir => {
                out.pop();
                continue;
            }
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => out.push(c),
        }
        if let Ok(canon) = fs::canonicalize(&out) {
            out = canon;
        }
    }
    out
}

/// `root/rel` with every directory resolved and proven inside `root` (no `..`, no
/// symlinked directory out), and the leaf itself not a symlink. `root` must be
/// canonical (from [`check_root`]). The leaf need not exist.
pub fn confine(root: &Path, rel: &str) -> Result<PathBuf, TrashError> {
    check_rel(rel)?;
    let joined = root.join(rel);
    let (Some(parent), Some(name)) = (joined.parent(), joined.file_name()) else {
        return Err(TrashError::Outside(rel.to_string()));
    };
    let parent = fs::canonicalize(parent).map_err(|_| TrashError::NotFound(rel.to_string()))?;
    if !parent.starts_with(root) || parent.starts_with(root.join(TRASH_DIR)) {
        return Err(TrashError::Outside(rel.to_string()));
    }
    let leaf = parent.join(name);
    if fs::symlink_metadata(&leaf).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(TrashError::Outside(rel.to_string()));
    }
    Ok(leaf)
}

fn is_regular(p: &Path) -> Option<u64> {
    fs::symlink_metadata(p).ok().filter(|m| m.file_type().is_file()).map(|m| m.len())
}

/// Find the song's file under the canonical `root`, as a library-relative path,
/// with a throwaway index (every call walks). The daemon keeps one
/// [`LibraryIndex`] and calls [`locate_indexed`] instead.
pub fn locate(root: &Path, reported: &str, size: Option<u64>, suffix: Option<&str>) -> Result<String, TrashError> {
    locate_indexed(&LibraryIndex::new(Duration::ZERO), root, reported, size, suffix)
}

/// Find the song's file under the canonical `root`, as a library-relative path.
///
/// 1. The server's `reported` path, confined, when it is a regular file of the
///    reported size (true when Navidrome's "report real path" is on). Navidrome
///    then reports the path on ITS disk (`/mnt/storage/Music/A/B.flac`), so each
///    tail of it (`Music/A/B.flac`, `A/B.flac`, ...) is tried too: a handful of
///    stats, no walk. A tail is only taken at the exact reported size.
/// 2. Else the ONE regular file of that size and suffix in the library, from
///    `index` (one walk that skips dot-directories and never follows a symlink,
///    kept for its TTL); among several, the ONE with the reported basename.
///    Anything else is refused: this is a delete, so nothing is guessed. Every
///    candidate is re-checked on disk; an index built before this call is
///    rebuilt once before it may answer "none" or drop a dead candidate. A
///    duplicate that arrived inside the TTL is what the short TTL, and the
///    invalidation after every move, bound. Measured live 2026-12-10: the walk of
///    `/mnt/nas/Music` over NFS takes about 36 s, so it is done once, not per
///    remove.
pub fn locate_indexed(
    index: &LibraryIndex,
    root: &Path,
    reported: &str,
    size: Option<u64>,
    suffix: Option<&str>,
) -> Result<String, TrashError> {
    if let Some(rel) = reported_tail(root, reported, size) {
        return Ok(rel);
    }
    let Some(size) = size else { return Err(TrashError::NotFound(reported.to_string())) };
    let ext = suffix
        .map(str::to_string)
        .or_else(|| Path::new(reported).extension().map(|e| e.to_string_lossy().into_owned()))
        .unwrap_or_default()
        .to_ascii_lowercase();
    let live = |c: &String| confine(root, c).ok().and_then(|p| is_regular(&p)) == Some(size);
    let (mut cands, fresh) = index.lookup(root, size, &ext)?;
    let all_live = cands.iter().all(live);
    if !fresh && (cands.is_empty() || !all_live) {
        // Built before this question: a file may have arrived or gone since.
        cands = index.rebuild(root, size, &ext)?;
    }
    cands.retain(live);
    match cands.len() {
        0 => Err(TrashError::NotFound(reported.to_string())),
        1 => Ok(cands.remove(0)),
        n => {
            let base = Path::new(reported).file_name();
            let named: Vec<_> = cands.iter().filter(|c| Path::new(c.as_str()).file_name() == base).collect();
            match named.as_slice() {
                [one] => Ok((*one).clone()),
                _ => Err(TrashError::Ambiguous(reported.to_string(), n)),
            }
        }
    }
}

/// The reported path, or the longest tail of it, that is a regular file of the
/// reported size inside `root`. A tail needs a known size: without one only the
/// path exactly as reported is trusted.
fn reported_tail(root: &Path, reported: &str, size: Option<u64>) -> Option<String> {
    let hit = |rel: &str| {
        confine(root, rel).ok().and_then(|p| is_regular(&p)).is_some_and(|len| size.is_none_or(|s| s == len))
    };
    if hit(reported) {
        return Some(reported.to_string());
    }
    size?;
    let parts: Vec<&str> = reported.split('/').filter(|c| !c.is_empty()).collect();
    (1..parts.len()).map(|i| parts[i..].join("/")).find(|rel| hit(rel))
}

type SizeIndex = std::collections::HashMap<(u64, String), Vec<String>>;

struct Built {
    root: PathBuf,
    at: std::time::Instant,
    map: SizeIndex,
}

/// Every regular file in the library by (size, lowercase suffix), from one walk,
/// reused for `ttl`. The lock is held through a walk, so concurrent removes wait
/// for the one walk instead of starting their own. Only ever touched from a
/// blocking thread.
pub struct LibraryIndex {
    ttl: Duration,
    built: std::sync::Mutex<Option<Built>>,
}

impl LibraryIndex {
    pub fn new(ttl: Duration) -> Self {
        LibraryIndex { ttl, built: std::sync::Mutex::new(None) }
    }

    /// Forget the index: the next lookup walks. Called after every move.
    pub fn invalidate(&self) {
        *self.built.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Whether an index for `root` is held and still inside its TTL.
    pub fn is_warm(&self, root: &Path) -> bool {
        let g = self.built.lock().unwrap_or_else(|e| e.into_inner());
        g.as_ref().is_some_and(|b| b.root == root && b.at.elapsed() < self.ttl)
    }

    /// The candidates for (size, ext), and whether the index was built by this
    /// call (so it cannot be stale).
    fn lookup(&self, root: &Path, size: u64, ext: &str) -> Result<(Vec<String>, bool), TrashError> {
        let mut g = self.built.lock().unwrap_or_else(|e| e.into_inner());
        let fresh = match g.as_ref() {
            Some(b) if b.root == root && b.at.elapsed() < self.ttl => false,
            _ => {
                *g = Some(build(root)?);
                true
            }
        };
        let map = &g.as_ref().expect("just built").map;
        Ok((map.get(&(size, ext.to_string())).cloned().unwrap_or_default(), fresh))
    }

    fn rebuild(&self, root: &Path, size: u64, ext: &str) -> Result<Vec<String>, TrashError> {
        let mut g = self.built.lock().unwrap_or_else(|e| e.into_inner());
        let b = build(root)?;
        let out = b.map.get(&(size, ext.to_string())).cloned().unwrap_or_default();
        *g = Some(b);
        Ok(out)
    }
}

fn build(root: &Path) -> Result<Built, TrashError> {
    let mut map = SizeIndex::new();
    walk(root, root, &mut |rel, len| {
        let e = Path::new(rel).extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
        map.entry((len, e)).or_default().push(rel.to_string());
    })?;
    Ok(Built { root: root.to_path_buf(), at: std::time::Instant::now(), map })
}

/// Every regular file under `dir`, as (path relative to `root`, length). Skips
/// dot-entries (the trash, acquire's staging) and never follows a symlink. An
/// error anywhere aborts: a partial walk could make a duplicate look unique.
/// The one exception is an entry that vanished between its listing and its read
/// (the library is reorganised live: observed 2026-12-10, an album folder renamed
/// mid-walk). It is gone, so it cannot be the song or its duplicate.
fn walk(root: &Path, dir: &Path, f: &mut dyn FnMut(&str, u64)) -> Result<(), TrashError> {
    let gone = |e: &io::Error| e.kind() == io::ErrorKind::NotFound;
    let rd = match fs::read_dir(dir) {
        Err(e) if gone(&e) && dir != root => return Ok(()),
        r => r.map_err(|e| io_err("reading", dir, e))?,
    };
    for ent in rd {
        let ent = ent.map_err(|e| io_err("reading", dir, e))?;
        if ent.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let ft = match ent.file_type() {
            Err(e) if gone(&e) => continue,
            r => r.map_err(|e| io_err("reading", &ent.path(), e))?,
        };
        let p = ent.path();
        if ft.is_dir() {
            walk(root, &p, f)?;
        } else if ft.is_file() {
            let len = match ent.metadata() {
                Err(e) if gone(&e) => continue,
                r => r.map_err(|e| io_err("reading", &p, e))?.len(),
            };
            if let Ok(rel) = p.strip_prefix(root) {
                f(&rel.to_string_lossy(), len);
            }
        }
    }
    Ok(())
}

/// What a removal records about the song, beside the path.
#[derive(Debug, Clone)]
pub struct Removal {
    pub song_id: String,
    pub title: String,
    pub artist: Option<String>,
    pub starred: bool,
    pub origin: String,
}

/// The `trash` request for the library file `rel`, and the [`Trashed`] it
/// describes once the door has done it.
pub fn trash_request(rel: &str, r: &Removal, now: DateTime<FixedOffset>) -> Result<(DoorRequest, Trashed), TrashError> {
    check_rel(rel)?;
    let date = now.format("%Y-%m-%d").to_string();
    let entry = Entry {
        original: rel.to_string(),
        song_id: r.song_id.clone(),
        title: r.title.clone(),
        artist: r.artist.clone(),
        starred: r.starred,
        time: now.to_rfc3339(),
        origin: r.origin.clone(),
    };
    let t = Trashed { date, entry };
    Ok((request(Op::Trash, &t), t))
}

/// The `restore` request for a trashed entry: its original path and its folder.
pub fn restore_request(t: &Trashed) -> Result<DoorRequest, TrashError> {
    check_rel(&t.entry.original)?;
    if !is_date(&t.date) {
        return Err(TrashError::Outside(t.trash_rel()));
    }
    Ok(request(Op::Restore, t))
}

fn request(op: Op, t: &Trashed) -> DoorRequest {
    let e = &t.entry;
    DoorRequest {
        v: 1,
        op: op.wire(),
        path: e.original.clone(),
        date: t.date.clone(),
        meta: DoorMeta {
            song_id: e.song_id.clone(),
            title: e.title.clone(),
            artist: e.artist.clone(),
            starred: e.starred,
            origin: e.origin.clone(),
            time: e.time.clone(),
        },
    }
}

fn is_date(s: &str) -> bool {
    chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok() && s.len() == 10
}

/// Everything in the trash whose file is still there, newest first. A path
/// trashed twice on one day (remove, restore, remove) is listed once, by its last
/// line. Unreadable lines are skipped: the manifest is a human-editable file.
pub fn list(root: &Path) -> Result<Vec<Trashed>, TrashError> {
    let base = root.join(TRASH_DIR);
    let rd = match fs::read_dir(&base) {
        Ok(rd) => rd,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(io_err("reading", &base, e)),
    };
    let mut out: Vec<Trashed> = Vec::new();
    for ent in rd {
        let ent = ent.map_err(|e| io_err("reading", &base, e))?;
        let date = ent.file_name().to_string_lossy().into_owned();
        if !is_date(&date) {
            continue;
        }
        let Ok(raw) = fs::read_to_string(ent.path().join(MANIFEST)) else { continue };
        let mut day: Vec<Trashed> = Vec::new();
        for line in raw.lines() {
            match parse_manifest_line(line) {
                Some(ManifestLine::Trashed(entry)) => {
                    day.retain(|t| t.entry.original != entry.original);
                    day.push(Trashed { date: date.clone(), entry });
                }
                // A later restore line hides the entry it names.
                Some(ManifestLine::Restored(p)) => day.retain(|t| t.entry.original != p),
                None => {}
            }
        }
        day.retain(|t| is_regular(&ent.path().join(&t.entry.original)).is_some());
        out.extend(day);
    }
    let key = |t: &Trashed| parse_time(&t.entry.time);
    out.sort_by(|a, b| key(b).cmp(&key(a)));
    Ok(out)
}

/// One line of the door's `manifest.jsonl`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestLine {
    /// `{"path", "trashed_at", "meta": <what hypodj sent, verbatim>}`.
    Trashed(Entry),
    /// `{"restored": <path>, "restored_at", "meta"}`.
    Restored(String),
}

/// PURE. Read one manifest line as the door writes it. `None` for anything
/// unreadable or naming a path that is not a plain library path.
pub fn parse_manifest_line(line: &str) -> Option<ManifestLine> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    let str_of = |o: &serde_json::Value, k: &str| o.get(k).and_then(|x| x.as_str()).map(str::to_string);
    if let Some(p) = str_of(&v, "restored") {
        return check_rel(&p).is_ok().then_some(ManifestLine::Restored(p));
    }
    let original = str_of(&v, "path")?;
    check_rel(&original).ok()?;
    let meta = v.get("meta").filter(|m| m.is_object())?;
    Some(ManifestLine::Trashed(Entry {
        original,
        song_id: str_of(meta, "song_id")?,
        title: str_of(meta, "title").unwrap_or_default(),
        artist: str_of(meta, "artist"),
        starred: meta.get("starred").and_then(|x| x.as_bool()).unwrap_or(false),
        time: str_of(&v, "trashed_at").unwrap_or_default(),
        origin: str_of(meta, "origin").unwrap_or_default(),
    }))
}

/// RFC 3339, or an offset-less ISO 8601 time read as UTC.
fn parse_time(s: &str) -> Option<DateTime<FixedOffset>> {
    DateTime::parse_from_rfc3339(s).ok().or_else(|| {
        chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f").ok().map(|n| n.and_utc().fixed_offset())
    })
}

/// Choose what to restore from `items` (newest first, from [`list`]): the newest,
/// or the newest one `sel` names (a song id, the original path, or
/// `<date>/<original path>`).
pub fn pick(items: Vec<Trashed>, sel: Option<&str>) -> Result<Trashed, TrashError> {
    match sel {
        None => items.into_iter().next().ok_or(TrashError::NothingToRestore),
        Some(s) => items
            .into_iter()
            .find(|t| t.entry.song_id == s || t.entry.original == s || format!("{}/{}", t.date, t.entry.original) == s)
            .ok_or_else(|| TrashError::NoMatch(s.to_string())),
    }
}

/// What an `nl` sentence asks of the library, decided by rules over the RAW
/// request alone (the same discipline as [`crate::acquire::parse`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LibraryIntent {
    /// Remove the PLAYING song's file from the library.
    Remove,
    /// Remove the file of exactly this song (`song/<id>` named in the sentence,
    /// as a surface's row menu sends it). The id is the target, never a guess.
    RemoveSong(String),
    /// Put the newest trashed file back.
    Restore,
    /// A remove-from-library sentence naming something other than the playing
    /// song. A delete is never aimed by a guess, so it is refused with the shape
    /// that works.
    Refuse(String),
}

/// Words that may surround the verb without naming another target.
fn is_filler(w: &str) -> bool {
    matches!(
        w,
        "this" | "the" | "current" | "currently" | "song" | "track" | "tune" | "playing" | "from"
            | "my" | "library" | "it" | "now" | "file" | "please" | "that" | "one" | "out" | "of"
            | "entirely" | "completely" | "disk" | "music" | "collection" | "to" | "trash" | "bin"
            | "is" | "whats" | "what" | "s" | "just" | "last" | "removed" | "deleted" | "back"
            | "and" | "move" | "put"
    )
}

/// PURE. `None` = not a library sentence; the translator handles it unchanged
/// (so "remove the 2nd track" stays a QUEUE edit). The only input is the raw
/// `nl` argument.
pub fn parse_nl(raw: &str) -> Option<LibraryIntent> {
    let lower = raw.to_lowercase();
    let words: Vec<&str> = lower.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let has = |w: &str| words.contains(&w);
    if words.iter().any(|w| matches!(*w, "queue" | "playlist" | "playlists" | "favorites" | "favourites" | "starred")) {
        return None;
    }
    let restore = has("restore") || has("undelete") || (has("bring") && has("back") && (has("removed") || has("deleted") || has("trash")));
    if restore && (has("trash") || has("library") || has("removed") || has("deleted") || has("song") || has("track") || has("last") || has("it")) {
        return Some(LibraryIntent::Restore);
    }
    let verb = has("remove") || has("delete") || has("erase") || words.first() == Some(&"trash") || (has("move") && has("trash"));
    let place = has("library") || has("trash") || has("disk") || has("collection") || words.first() == Some(&"trash");
    if !(verb && place) {
        return None;
    }
    // An exact `song/<id>` names its target; every other word must still be filler.
    let named: Vec<&str> = raw.split_whitespace().filter_map(|t| t.strip_prefix("song/")).collect();
    if let [id] = named.as_slice() {
        let id_ok = !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        let rest = raw.split_whitespace().filter(|t| !t.starts_with("song/")).collect::<Vec<_>>().join(" ").to_lowercase();
        let rest_filler = rest
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .all(|w| is_filler(w) || matches!(w, "remove" | "delete" | "erase"));
        if id_ok && rest_filler {
            return Some(LibraryIntent::RemoveSong((*id).to_string()));
        }
    }
    if words.iter().all(|w| is_filler(w) || matches!(*w, "remove" | "delete" | "erase")) {
        return Some(LibraryIntent::Remove);
    }
    Some(LibraryIntent::Refuse(
        "remove from the library works on the playing song: say \"remove this from the library\"".into(),
    ))
}

/// The human line for a done removal.
pub fn removed_line(t: &Trashed, scan: Result<(), String>) -> String {
    let mut s = format!(
        "removed {} (in trash for {KEEP_DAYS} days, `restore` brings it back)",
        t.label()
    );
    if let Err(e) = scan {
        s.push_str(&format!(" - library rescan failed ({e}), it disappears at the next scan"));
    }
    s
}

/// The human line for a done restore.
pub fn restored_line(t: &Trashed, starred: Result<bool, String>, scan: Result<(), String>) -> String {
    let mut s = format!("restored {} to {}", t.label(), t.entry.original);
    match starred {
        Ok(true) => s.push_str(", starred again"),
        Ok(false) => {}
        Err(e) => s.push_str(&format!(" - it was starred, re-starring failed ({e})")),
    }
    if let Err(e) = scan {
        s.push_str(&format!(" - library rescan failed ({e}), it reappears at the next scan"));
    }
    s
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("hypodj-trash-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        fs::canonicalize(&p).unwrap()
    }

    fn write(p: &Path, bytes: &[u8]) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, bytes).unwrap();
    }

    fn at(s: &str) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339(s).unwrap()
    }

    fn removal(id: &str, starred: bool) -> Removal {
        Removal {
            song_id: id.into(),
            title: "Ether".into(),
            artist: Some("Thomas Vaquie".into()),
            starred,
            origin: "wire".into(),
        }
    }

    /// A fake door: a shell script standing in for `ssh`. It ignores the ssh
    /// arguments, saves the request line next to itself, and runs `body`.
    ///
    /// The door's program is `/bin/sh` with the script as its first argument,
    /// never the script itself: the script was just written, and a process that
    /// another test thread forks while it is open for writing keeps that write
    /// descriptor until its own exec, so exec'ing the script fails with ETXTBSY.
    /// `sh` only opens it for reading, which a writer does not block.
    ///
    /// The script is written to a fresh file and renamed over `door.sh`, never
    /// rewritten in place: `sh` reads its script in pieces, so a door still
    /// running from an earlier call would otherwise read the tail of this newer,
    /// longer script. A rename leaves that `sh` reading the old file.
    #[cfg(unix)]
    pub(crate) fn fake_door(dir: &Path, body: &str, timeout_secs: Option<f64>) -> Door {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let script = dir.join("door.sh");
        let req = dir.join("request.json");
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let fresh = dir.join(format!("door.sh.{}.{n}", std::process::id()));
        fs::write(&fresh, format!("IFS= read -r line\nprintf '%s\\n' \"$line\" > '{}'\n{body}\n", req.display())).unwrap();
        fs::rename(&fresh, &script).unwrap();
        let mut door = Door::from_config(&crate::config::DoorConfig {
            ssh: Some("music-trash@nas".into()),
            key: Some(dir.join("key")),
            program: Some(PathBuf::from("/bin/sh")),
            timeout_secs,
        })
        .unwrap();
        door.argv.insert(1, script.into());
        door
    }

    #[test]
    fn rel_paths_must_be_plain_and_outside_the_trash() {
        assert!(check_rel("A/B/01 - x.flac").is_ok());
        for bad in ["", "/etc/passwd", "../x.flac", "A/../../x", ".trash/2026-12-08/x.flac", "./x", "a\0b"] {
            assert!(check_rel(bad).is_err(), "{bad:?}");
        }
        // A dot-file deeper down is a legitimate name.
        assert!(check_rel("A/.trash/x").is_ok());
    }

    #[test]
    fn root_must_answer_and_be_disjoint_from_the_store() {
        let root = tmp("root");
        assert!(matches!(check_root(&root.join("missing"), None), Err(TrashError::Unreachable(_))));
        write(&root.join("f"), b"x");
        assert!(matches!(check_root(&root.join("f"), None), Err(TrashError::Unreachable(_))));
        let lib = root.join("lib");
        fs::create_dir_all(lib.join("store")).unwrap();
        assert_eq!(check_root(&lib, Some(&root.join("elsewhere"))).unwrap(), lib);
        for s in [lib.clone(), lib.join("store"), root.clone()] {
            assert!(matches!(check_root(&lib, Some(&s)), Err(TrashError::StoreOverlap(_))), "{s:?}");
        }
        // A symlink to the library is the library.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&lib, root.join("alias")).unwrap();
            assert!(matches!(check_root(&lib, Some(&root.join("alias"))), Err(TrashError::StoreOverlap(_))));
        }
        let _ = fs::remove_dir_all(&root);
    }

    // A store that does not exist yet, reached through a symlinked ancestor, is
    // still inside the library. This is the macOS case: TMPDIR sits under /var,
    // which is a symlink to /private/var.
    #[cfg(unix)]
    #[test]
    fn a_missing_store_under_a_symlinked_ancestor_still_overlaps() {
        let root = tmp("symlink-store");
        let real = root.join("real");
        let lib = real.join("lib");
        fs::create_dir_all(&lib).unwrap();
        std::os::unix::fs::symlink(&real, root.join("alias")).unwrap();
        let store = root.join("alias/lib/store");
        assert!(!store.exists());
        assert!(matches!(check_root(&lib, Some(&store)), Err(TrashError::StoreOverlap(_))), "{store:?}");
        // Outside the library, missing, is still fine.
        assert!(check_root(&lib, Some(&root.join("alias/elsewhere/store"))).is_ok());
        let _ = fs::remove_dir_all(&root);
    }

    // A `..` after a missing directory cancels that directory, and only that one.
    #[cfg(unix)]
    #[test]
    fn dotdot_in_a_missing_store_tail_resolves_before_comparing() {
        let root = tmp("dotdot-store");
        let real = root.join("real");
        let lib = real.join("lib");
        fs::create_dir_all(&lib).unwrap();
        std::os::unix::fs::symlink(&real, root.join("alias")).unwrap();
        // A real overlap through a symlink and a missing directory is still seen.
        let store = root.join("alias/miss/../lib/store");
        assert!(matches!(check_root(&lib, Some(&store)), Err(TrashError::StoreOverlap(_))), "{store:?}");
        // A path that only starts with the library as written is not inside it.
        let store = lib.join("miss/../../elsewhere");
        assert!(check_root(&lib, Some(&store)).is_ok(), "{store:?}");
        // And a `..` that climbs back into the library is.
        let store = root.join("real/miss/../lib/x/../store");
        assert!(matches!(check_root(&lib, Some(&store)), Err(TrashError::StoreOverlap(_))), "{store:?}");
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_escapes_are_refused_before_any_request_exists() {
        let root = tmp("escape");
        let (lib, out) = (root.join("lib"), root.join("out"));
        write(&out.join("secret.flac"), b"0123");
        fs::create_dir_all(&lib).unwrap();
        std::os::unix::fs::symlink(&out, lib.join("Out")).unwrap();
        std::os::unix::fs::symlink(out.join("secret.flac"), lib.join("leaf.flac")).unwrap();
        assert!(matches!(confine(&lib, "Out/secret.flac"), Err(TrashError::Outside(_))));
        assert!(matches!(confine(&lib, "leaf.flac"), Err(TrashError::Outside(_))));
        // locate is what hands the door a path, and it never yields either one.
        assert!(locate(&lib, "Out/secret.flac", Some(4), Some("flac")).is_err());
        assert!(locate(&lib, "leaf.flac", Some(4), Some("flac")).is_err());
        assert!(matches!(locate(&lib, "X/secret.flac", Some(4), Some("flac")), Err(TrashError::NotFound(_))));
        // Nor can a request carry a traversal or a trash path.
        let now = at("2026-12-08T10:00:00+00:00");
        for bad in ["../out/secret.flac", ".trash/2026-12-08/x.flac", "/etc/passwd"] {
            assert!(trash_request(bad, &removal("s", false), now).is_err(), "{bad}");
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn locate_maps_a_server_absolute_real_path_by_its_tail() {
        let lib = tmp("tail");
        write(&lib.join("Thomas Vaquie - Ecume/03 - Ether.flac"), b"0123456789");
        let server = "/mnt/storage/Music/Thomas Vaquie - Ecume/03 - Ether.flac";
        // A cold index that a walk would need: the tail answers without one.
        let idx = LibraryIndex::new(Duration::from_secs(600));
        assert_eq!(
            locate_indexed(&idx, &lib, server, Some(10), Some("flac")).unwrap(),
            "Thomas Vaquie - Ecume/03 - Ether.flac"
        );
        assert!(!idx.is_warm(&lib), "a real path must not cost a walk");
        // A tail of the wrong size is not taken, and with no size no tail is.
        assert!(locate_indexed(&idx, &lib, server, Some(11), Some("flac")).is_err());
        assert!(locate(&lib, server, None, Some("flac")).is_err());
        let _ = fs::remove_dir_all(&lib);
    }

    #[test]
    fn a_folder_that_vanishes_mid_walk_is_skipped_not_fatal() {
        let lib = tmp("vanish");
        write(&lib.join("A/x.flac"), b"0123456789");
        // As if listed by the parent, then renamed away before it was read.
        let mut n = 0;
        walk(&lib, &lib.join("Gone Album"), &mut |_, _| n += 1).unwrap();
        assert_eq!(n, 0);
        // A missing ROOT is still an error, never an empty library.
        assert!(walk(&lib.join("nope"), &lib.join("nope"), &mut |_, _| ()).is_err());
        let _ = fs::remove_dir_all(&lib);
    }

    #[test]
    fn index_walks_once_then_answers_from_memory_and_tracks_changes() {
        let lib = tmp("index");
        write(&lib.join("A/x.flac"), b"0123456789");
        let idx = LibraryIndex::new(Duration::from_secs(600));
        assert_eq!(locate_indexed(&idx, &lib, "syn/x.flac", Some(10), Some("flac")).unwrap(), "A/x.flac");
        assert!(idx.is_warm(&lib));
        // A file added after the walk: the warm index has no candidate, so it
        // rebuilds once rather than answering "not found".
        write(&lib.join("B/y.mp3"), b"yyy");
        assert_eq!(locate_indexed(&idx, &lib, "syn/y.mp3", Some(3), Some("mp3")).unwrap(), "B/y.mp3");
        // A file gone since the walk is never handed out.
        fs::rename(lib.join("A/x.flac"), lib.join("A/z.flac")).unwrap();
        assert_eq!(locate_indexed(&idx, &lib, "syn/x.flac", Some(10), Some("flac")).unwrap(), "A/z.flac");
        fs::remove_file(lib.join("A/z.flac")).unwrap();
        assert!(matches!(locate_indexed(&idx, &lib, "syn/x.flac", Some(10), Some("flac")), Err(TrashError::NotFound(_))));
        idx.invalidate();
        assert!(!idx.is_warm(&lib));
        let _ = fs::remove_dir_all(&lib);
    }

    #[test]
    fn locate_by_reported_path_then_by_size_and_never_guesses() {
        let lib = tmp("locate");
        // Real path reported, right size.
        write(&lib.join("Art/Alb/01 - One.flac"), b"0123456789");
        assert_eq!(locate(&lib, "Art/Alb/01 - One.flac", Some(10), Some("flac")).unwrap(), "Art/Alb/01 - One.flac");
        // Synthesized path (the live server): found by size + suffix.
        write(&lib.join("Thomas - Ecume/03 - Ether.flac"), b"01234567890123");
        assert_eq!(
            locate(&lib, "Thomas/Ecume/01-03 - Ether.flac", Some(14), Some("flac")).unwrap(),
            "Thomas - Ecume/03 - Ether.flac"
        );
        // Two of one size: the reported basename decides, else refused.
        write(&lib.join("X/a.mp3"), b"aaaa");
        write(&lib.join("Y/b.mp3"), b"bbbb");
        assert_eq!(locate(&lib, "Z/b.mp3", Some(4), Some("mp3")).unwrap(), "Y/b.mp3");
        assert!(matches!(locate(&lib, "Z/c.mp3", Some(4), Some("mp3")), Err(TrashError::Ambiguous(_, 2))));
        // Nothing of that size; a traversal path is not trusted either.
        assert!(matches!(locate(&lib, "A/none.flac", Some(99), Some("flac")), Err(TrashError::NotFound(_))));
        assert!(matches!(locate(&lib, "../../etc/passwd", Some(3), Some("flac")), Err(TrashError::NotFound(_))));
        // The trash is never a candidate.
        write(&lib.join(".trash/2026-12-01/Q/q.ogg"), b"qqqqqqq");
        assert!(matches!(locate(&lib, "Q/q.ogg", Some(7), Some("ogg")), Err(TrashError::NotFound(_))));
        let _ = fs::remove_dir_all(&lib);
    }

    #[test]
    fn requests_carry_the_protocol_fields() {
        let (req, t) = trash_request("Art/Alb/01 - One.flac", &removal("s1", true), at("2026-12-08T10:00:00+01:00")).unwrap();
        let v = serde_json::to_value(&req).unwrap();
        assert_eq!(v["v"], 1);
        assert_eq!(v["op"], "trash");
        assert_eq!(v["path"], "Art/Alb/01 - One.flac");
        assert_eq!(v["date"], "2026-12-08");
        assert_eq!(v["meta"]["song_id"], "s1");
        assert_eq!(v["meta"]["title"], "Ether");
        assert_eq!(v["meta"]["artist"], "Thomas Vaquie");
        assert_eq!(v["meta"]["starred"], true);
        assert_eq!(v["meta"]["origin"], "wire");
        assert_eq!(v["meta"]["time"], "2026-12-08T10:00:00+01:00");
        assert_eq!(t.trash_rel(), ".trash/2026-12-08/Art/Alb/01 - One.flac");
        let r = serde_json::to_value(restore_request(&t).unwrap()).unwrap();
        assert_eq!((r["op"].as_str(), r["path"].as_str(), r["date"].as_str()), (Some("restore"), Some("Art/Alb/01 - One.flac"), Some("2026-12-08")));
        // A hand-edited folder name is never sent.
        let mut bad = t.clone();
        bad.date = "../x".into();
        assert!(restore_request(&bad).is_err());
    }

    /// Every reply shape: ok, each refusal code with its human line, and every
    /// malformed or empty answer as a failed call (never a success).
    #[test]
    fn door_replies_map_to_results_and_human_lines() {
        let (tr, t) = trash_request("A/b.flac", &removal("s", false), at("2026-12-08T10:00:00+00:00")).unwrap();
        let rr = restore_request(&t).unwrap();
        assert_eq!(parse_reply("{\"ok\":true,\"moved_to\":\".trash/2026-12-08/A/b.flac\"}\n", "", &tr).unwrap(), ".trash/2026-12-08/A/b.flac");
        let refused = |code: &str, req: &DoorRequest| {
            let line = format!("{{\"ok\":false,\"error\":\"{code}\",\"detail\":\"d\"}}");
            parse_reply(&line, "", req).unwrap_err().to_string()
        };
        for (code, req, want) in [
            ("bad_path", &tr, "refused by the NAS: d (A/b.flac) - nothing was moved"),
            ("symlink", &tr, "refused by the NAS: A/b.flac is behind a symlink (d) - nothing was moved"),
            ("not_found", &tr, "the NAS has no file at A/b.flac (d) - nothing was moved"),
            ("not_found", &rr, "the NAS trash no longer holds A/b.flac (d) - nothing was moved"),
            ("exists", &tr, "refused: A/b.flac is already in today's trash - nothing was moved"),
            ("exists", &rr, "refused: A/b.flac already exists - nothing was moved"),
            ("eacces", &tr, "refused by the NAS: the door has no write access to the folder A (d) - nothing was moved"),
            ("bad_request", &tr, "refused by the NAS door as a bad request (d) - nothing was moved (hypodj and the door disagree on the request format)"),
            ("io", &tr, "the NAS door hit an I/O error on A/b.flac (d)"),
        ] {
            assert_eq!(refused(code, req), want, "{code}");
        }
        for bad in ["not json", "{\"ok\":true}", "{\"ok\":true,\"moved_to\":\"\"}", "{\"ok\":false}", "{\"ok\":false,\"error\":\"wat\"}", "[1]"] {
            let e = parse_reply(bad, "", &tr).unwrap_err();
            assert!(matches!(e, TrashError::DoorFailed(ref m) if m.contains("unreadable")), "{bad}: {e:?}");
        }
        let e = parse_reply("", "Warning: x\nPermission denied (publickey).\n", &tr).unwrap_err();
        assert_eq!(e, TrashError::DoorFailed("closed without answering (Permission denied (publickey).)".into()));
        assert!(e.to_string().contains("may or may not have happened"), "{e}");
    }

    #[test]
    fn a_door_needs_both_dest_and_key_and_builds_the_ssh_line() {
        let mut c = crate::config::DoorConfig { ssh: Some("u@nas".into()), ..Default::default() };
        assert!(Door::from_config(&c).is_none());
        c.key = Some("/k".into());
        let d = Door::from_config(&c).unwrap();
        let argv: Vec<_> = d.argv.iter().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(argv, ["ssh", "-i", "/k", "-o", "IdentitiesOnly=yes", "-o", "IdentityAgent=none", "-o", "BatchMode=yes", "u@nas", "music-trash-door"]);
        assert_eq!(d.timeout, DOOR_TIMEOUT);
        c.ssh = None;
        assert!(Door::from_config(&c).is_none());
    }

    /// The real process path: one line in, one line out, through a fake door.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_door_call_sends_one_line_and_reads_one() {
        let dir = tmp("door-ok");
        let door = fake_door(&dir, "echo '{\"ok\":true,\"moved_to\":\".trash/2026-12-08/A/b.flac\"}'", None);
        let (req, _) = trash_request("A/b.flac", &removal("s", true), at("2026-12-08T10:00:00+00:00")).unwrap();
        assert_eq!(door.call(&req).await.unwrap(), ".trash/2026-12-08/A/b.flac");
        let sent: serde_json::Value = serde_json::from_str(&fs::read_to_string(dir.join("request.json")).unwrap()).unwrap();
        assert_eq!(sent["op"], "trash");
        assert_eq!(sent["meta"]["starred"], true);
        // A refusal, a garbage answer, and a silent exit with stderr.
        let door = fake_door(&dir, "echo '{\"ok\":false,\"error\":\"eacces\",\"detail\":\"Permission denied\"}'", None);
        assert!(matches!(door.call(&req).await, Err(TrashError::Door { code: DoorCode::Eacces, .. })));
        let door = fake_door(&dir, "echo '{\"ok\":false,\"error\":\"bad_request\",\"detail\":\"date\"}'", None);
        let e = door.call(&req).await.unwrap_err();
        assert!(matches!(e, TrashError::Door { code: DoorCode::BadRequest, .. }), "{e:?}");
        // A bad trash date is the door's bad_path, and its detail is the line.
        let door = fake_door(&dir, "echo '{\"ok\":false,\"error\":\"bad_path\",\"detail\":\"trash date must be today\"}'", None);
        assert_eq!(door.call(&req).await.unwrap_err().to_string(), "refused by the NAS: trash date must be today (A/b.flac) - nothing was moved");
        assert_eq!(
            parse_reply("{\"ok\":false,\"error\":\"bad_path\"}", "", &req).unwrap_err().to_string(),
            "refused by the NAS: A/b.flac is not a plain library path - nothing was moved"
        );
        let door = fake_door(&dir, "echo 'Welcome to the NAS'", None);
        assert!(matches!(door.call(&req).await, Err(TrashError::DoorFailed(m)) if m.contains("unreadable")));
        let door = fake_door(&dir, "echo 'Permission denied (publickey).' >&2; exit 255", None);
        assert_eq!(door.call(&req).await, Err(TrashError::DoorFailed("closed without answering (Permission denied (publickey).)".into())));
        // A program that does not exist.
        let mut gone = door.clone();
        gone.argv[0] = dir.join("no-such-ssh").into();
        assert!(matches!(gone.call(&req).await, Err(TrashError::DoorFailed(m)) if m.contains("could not be started")));
        let _ = fs::remove_dir_all(&dir);
    }

    /// A door that never answers is abandoned at the timeout (virtual clock: the
    /// paused runtime advances to the deadline as soon as it is idle).
    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn a_silent_door_times_out() {
        let dir = tmp("door-slow");
        let door = fake_door(&dir, "exec sleep 600", Some(20.0));
        let (req, _) = trash_request("A/b.flac", &removal("s", false), at("2026-12-08T10:00:00+00:00")).unwrap();
        let e = door.call(&req).await.unwrap_err();
        assert_eq!(e, TrashError::DoorFailed("did not answer within 20 s".into()));
        let _ = fs::remove_dir_all(&dir);
    }

    /// A fake door is rewritten and run straight away, while other tests spawn
    /// processes. A process forked in that moment inherits the script's write
    /// descriptor until its own exec, so exec'ing the script itself fails with
    /// ETXTBSY ("Text file busy"); 18 of 2000 calls did before `fake_door` ran
    /// the script through `/bin/sh` instead.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_fake_door_starts_while_other_threads_spawn() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = tmp("door-busy");
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        /// Sets `stop` on any exit from the test, a panic included, so the
        /// spawners never outlive it forking in a tight loop.
        struct StopOnDrop(std::sync::Arc<AtomicBool>);
        impl Drop for StopOnDrop {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Relaxed);
            }
        }
        let stop_guard = StopOnDrop(stop.clone());
        let spawners: Vec<_> = (0..2)
            .map(|_| {
                let stop = stop.clone();
                std::thread::spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        let _ = std::process::Command::new("false").status();
                    }
                })
            })
            .collect();
        let (req, _) = trash_request("A/b.flac", &removal("s", true), at("2026-12-08T10:00:00+00:00")).unwrap();
        let mut wrong = std::collections::BTreeMap::<String, u32>::new();
        let n = 500;
        for _ in 0..n {
            let door = fake_door(&dir, "echo '{\"ok\":false,\"error\":\"eacces\",\"detail\":\"Permission denied\"}'", None);
            match door.call(&req).await {
                Err(TrashError::Door { code: DoorCode::Eacces, .. }) => {}
                other => *wrong.entry(format!("{other:?}")).or_default() += 1,
            }
        }
        drop(stop_guard);
        for s in spawners {
            s.join().unwrap();
        }
        let _ = fs::remove_dir_all(&dir);
        assert!(wrong.is_empty(), "{} of {n} calls went wrong: {wrong:#?}", wrong.values().sum::<u32>());
    }

    /// A trash line exactly as the door writes it: `meta` is the request's, verbatim.
    pub(crate) fn door_line(t: &Trashed) -> String {
        let req = request(Op::Trash, t);
        serde_json::json!({"path": req.path, "trashed_at": t.entry.time, "meta": req.meta}).to_string()
    }

    #[test]
    fn manifest_lines_in_the_doors_format() {
        let l = r#"{"path":"A/b.flac","trashed_at":"2026-12-08T10:00:00Z","meta":{"song_id":"s","title":"T","artist":"Ar","starred":true,"origin":"nl","time":"x"}}"#;
        let Some(ManifestLine::Trashed(e)) = parse_manifest_line(l) else { panic!() };
        assert_eq!((e.original.as_str(), e.song_id.as_str(), e.title.as_str(), e.artist.as_deref(), e.starred, e.origin.as_str(), e.time.as_str()),
                   ("A/b.flac", "s", "T", Some("Ar"), true, "nl", "2026-12-08T10:00:00Z"));
        assert_eq!(parse_manifest_line(r#"{"restored":"A/b.flac","restored_at":"t","meta":{}}"#), Some(ManifestLine::Restored("A/b.flac".into())));
        for bad in ["not json", r#"{"path":"../x","meta":{"song_id":"s"}}"#, r#"{"path":"A/b","meta":"no"}"#, r#"{"path":"A/b","meta":{}}"#] {
            assert_eq!(parse_manifest_line(bad), None, "{bad}");
        }
        assert!(parse_time("2026-12-08T10:00:00Z").is_some());
        assert!(parse_time("2026-12-08T10:00:00.123456").is_some());
    }

    #[test]
    fn list_reads_the_doors_manifest_and_pick_chooses() {
        let lib = tmp("list");
        let day = lib.join(".trash/2026-12-08");
        write(&day.join("Art/Alb/01 - One.flac"), b"one");
        write(&day.join("Art/Alb/02 - Two.flac"), b"two");
        let (_, t1) = trash_request("Art/Alb/01 - One.flac", &removal("s1", true), at("2026-12-08T10:00:00+00:00")).unwrap();
        let (_, t2) = trash_request("Art/Alb/02 - Two.flac", &removal("s2", false), at("2026-12-08T11:00:00+00:00")).unwrap();
        // What the door writes: one JSON line per removal, plus a line whose file
        // was already restored (listed only while its file is there).
        let (_, gone) = trash_request("Art/Alb/03.flac", &removal("s3", false), at("2026-12-08T12:00:00+00:00")).unwrap();
        let mut lines: Vec<String> = [&t1, &t2, &gone].iter().map(|t| door_line(t)).collect();
        // A file trashed, restored, and still lying in the trash (a copy) is hidden
        // by its later restore line.
        write(&day.join("Art/Alb/04.flac"), b"four");
        let (_, back) = trash_request("Art/Alb/04.flac", &removal("s4", false), at("2026-12-08T09:00:00+00:00")).unwrap();
        lines.push(door_line(&back));
        lines.push(r#"{"restored":"Art/Alb/04.flac","restored_at":"2026-12-08T09:30:00Z","meta":{}}"#.into());
        fs::write(day.join(MANIFEST), lines.join("\n") + "\n").unwrap();
        let items = list(&lib).unwrap();
        assert_eq!(items, vec![t2.clone(), t1.clone()], "newest first");
        assert_eq!(pick(items.clone(), None).unwrap(), t2);
        assert_eq!(pick(items.clone(), Some("s1")).unwrap(), t1);
        assert_eq!(pick(items.clone(), Some("2026-12-08/Art/Alb/01 - One.flac")).unwrap(), t1);
        assert!(matches!(pick(items, Some("nope")), Err(TrashError::NoMatch(_))));
        assert!(matches!(pick(Vec::new(), None), Err(TrashError::NothingToRestore)));
        let _ = fs::remove_dir_all(&lib);
    }

    #[test]
    fn a_hand_edited_manifest_cannot_aim_restore_outside() {
        let lib = tmp("evil");
        let day = lib.join(".trash/2026-12-08");
        write(&day.join("x.flac"), b"x");
        let evil = Entry {
            original: "../escaped.flac".into(),
            song_id: "e".into(),
            title: "t".into(),
            artist: None,
            starred: false,
            time: "2026-12-08T10:00:00+00:00".into(),
            origin: "wire".into(),
        };
        let t = Trashed { date: "2026-12-08".into(), entry: evil };
        fs::write(day.join(MANIFEST), format!("{}\nnot json\n", door_line(&t))).unwrap();
        assert!(list(&lib).unwrap().is_empty());
        let _ = fs::remove_dir_all(&lib);
    }

    #[test]
    fn nl_sentences() {
        use LibraryIntent::*;
        for s in ["remove this from the library", "delete this song from my library", "trash this track",
                  "remove the current track from the library please", "move this to the trash"] {
            assert_eq!(parse_nl(s), Some(Remove), "{s}");
        }
        for s in ["restore the last removed track", "restore it", "undelete that song", "bring back the deleted track"] {
            assert_eq!(parse_nl(s), Some(Restore), "{s}");
        }
        // Queue edits and everything else stay with the translator.
        for s in ["remove the 2nd track", "remove this from the queue", "delete the last 3 songs",
                  "play something calmer", "remove radiohead", "restore the volume"] {
            assert_eq!(parse_nl(s), None, "{s}");
        }
        // Another target is never guessed at.
        assert!(matches!(parse_nl("remove radiohead from the library"), Some(Refuse(_))));
        // An exact song id is a target, not a guess.
        assert_eq!(parse_nl("remove song/abc-12 from the library"), Some(RemoveSong("abc-12".into())));
        assert!(matches!(parse_nl("remove song/abc radiohead from the library"), Some(Refuse(_))));
        assert!(matches!(parse_nl("remove song/a song/b from the library"), Some(Refuse(_))));
        assert_eq!(parse_nl("remove song/abc from the queue"), None);
        // The parser's sole input is the raw string.
        let f: fn(&str) -> Option<LibraryIntent> = parse_nl;
        assert!(f("trash this").is_some());
    }

    #[test]
    fn human_lines() {
        let t = Trashed {
            date: "2026-12-08".into(),
            entry: Entry {
                original: "A/b.flac".into(),
                song_id: "s".into(),
                title: "Ether".into(),
                artist: Some("Thomas Vaquie".into()),
                starred: true,
                time: String::new(),
                origin: "wire".into(),
            },
        };
        assert_eq!(
            removed_line(&t, Ok(())),
            "removed \"Ether\" by Thomas Vaquie (in trash for 30 days, `restore` brings it back)"
        );
        assert_eq!(restored_line(&t, Ok(true), Ok(())), "restored \"Ether\" by Thomas Vaquie to A/b.flac, starred again");
        assert!(TrashError::DoorNotConfigured.to_string().contains("[acquire.door]"));
    }
}
