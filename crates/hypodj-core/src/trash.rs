//! Remove from library: a HUMAN verb that moves one song's file into
//! `<library>/.trash/<yyyy-mm-dd>/<original relative path>` and writes down how to
//! put it back, and `restore`, which does.
//!
//! # Why it is not a `plan::Action`
//!
//! The rule in CLAUDE.md is "never surface to an agent an operation the journal
//! cannot retract". This one lands on the NAS disk and on the server's index, so
//! no in-memory snapshot describes it; its retraction is this module's manifest,
//! not the journal. So it is a wire verb (`remove`, `restore`) and a held `nl`
//! token confirmed only by `nl confirm`, exactly like acquire's held verbs
//! (`docs/design/acquire.md` 3.3). Nothing in `plan.rs`, the executor or
//! `run_action_outcome` can name it, and `dj-mcp` has no tool that reaches it
//! (both tested).
//!
//! # What is decided here
//!
//! Everything that touches the disk: where the file is (the server's `path` is
//! only a hint, Navidrome synthesizes it unless "report real path" is on), that it
//! is inside the library and not behind a symlink, that the library is reachable
//! and disjoint from the offline store, the no-clobber move, and the manifest.
//! All of it is blocking I/O on a soft NFS mount, so the handler runs it under
//! `spawn_blocking` and never holds a lock across it.
//!
//! Purging the trash after 30 days is the NAS's job; this module only reads and
//! writes `.trash`.

use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};

use chrono::{DateTime, FixedOffset};
use serde::{Deserialize, Serialize};

/// The trash directory, directly under the library root. A dot-directory so the
/// library scanner skips it, and so the locate walk skips it too.
pub const TRASH_DIR: &str = ".trash";
/// One per day directory, one JSON line per removal.
pub const MANIFEST: &str = "manifest.jsonl";
/// What the NAS purge keeps, for the human text only.
pub const KEEP_DAYS: u32 = 30;

/// Why a remove or restore did not happen. `Display` is the line the listener
/// reads, so each one says what to do or what was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrashError {
    /// No `[acquire].library_dir` is configured.
    NotConfigured,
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
    /// Something already exists where the file would go.
    Conflict(String),
    /// The trash holds nothing to restore.
    NothingToRestore,
    /// The trash holds nothing matching what was named.
    NoMatch(String),
    /// This account cannot write a directory the move needs (EACCES / EPERM over
    /// NFS: e.g. a folder only the `music-services` group may write).
    NoWrite(String),
    /// Any other I/O failure, with what was being done.
    Io(String),
}

impl std::fmt::Display for TrashError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TrashError::NotConfigured => {
                write!(f, "remove needs the library folder: set [acquire] library_dir in the config")
            }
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
            TrashError::Conflict(p) => write!(f, "refused: {p} already exists - nothing was moved"),
            TrashError::NothingToRestore => write!(f, "the trash is empty - nothing to restore"),
            TrashError::NoMatch(s) => write!(f, "nothing in the trash matches {s}"),
            TrashError::NoWrite(d) => write!(
                f,
                "refused: this account has no write access to the folder {d} in the library - nothing was changed"
            ),
            TrashError::Io(e) => write!(f, "{e}"),
        }
    }
}

fn io_err(what: &str, p: &Path, e: io::Error) -> TrashError {
    if e.kind() == io::ErrorKind::PermissionDenied {
        // A file's own path names the folder whose write access was missing.
        let dir = if p.is_dir() { p } else { p.parent().unwrap_or(p) };
        return TrashError::NoWrite(dir.display().to_string());
    }
    TrashError::Io(format!("{what} {}: {e}", p.display()))
}

/// May this process create and remove entries in `dir`? `access(2)`, so over NFS
/// the SERVER answers (its ACCESS call sees the export's squash and groups), not
/// a guess from mode bits.
fn writable(dir: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else { return false };
    // SAFETY: a valid NUL-terminated path; access reads it and keeps nothing.
    unsafe { libc::access(c.as_ptr(), libc::W_OK | libc::X_OK) == 0 }
}

/// Before anything changes (the unstar comes first in a remove): can the file's
/// folder lose it, and can the trash take it? Refused with the folder named.
pub fn preflight(root: &Path, rel: &str) -> Result<(), TrashError> {
    let src = confine(root, rel)?;
    let dir = src.parent().unwrap_or(root);
    if !writable(dir) {
        return Err(TrashError::NoWrite(dir.display().to_string()));
    }
    let trash = root.join(TRASH_DIR);
    let probe = if trash.is_dir() { trash } else { root.to_path_buf() };
    if !writable(&probe) {
        return Err(TrashError::NoWrite(probe.display().to_string()));
    }
    Ok(())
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
        let s = fs::canonicalize(s).unwrap_or_else(|_| s.to_path_buf());
        if s.starts_with(&canon) || canon.starts_with(&s) {
            return Err(TrashError::StoreOverlap(format!("{} and {}", canon.display(), s.display())));
        }
    }
    Ok(canon)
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

/// Find the song's file under the canonical `root`, as a library-relative path.
///
/// 1. The server's `reported` path, confined, when it is a regular file of the
///    reported size (true when Navidrome's "report real path" is on).
/// 2. Else the ONE regular file of that size and suffix in the library (a walk
///    that skips dot-directories and never follows a symlink); among several,
///    the ONE with the reported basename. Anything else is refused: this is a
///    delete, so nothing is guessed. Measured on bubble-gum 2026-12-08: the
///    library walk is 2766 files in 1.6 s over the tailnet.
pub fn locate(root: &Path, reported: &str, size: Option<u64>, suffix: Option<&str>) -> Result<String, TrashError> {
    if let Ok(p) = confine(root, reported) {
        if let Some(len) = is_regular(&p) {
            if size.is_none_or(|s| s == len) {
                return Ok(reported.to_string());
            }
        }
    }
    let Some(size) = size else { return Err(TrashError::NotFound(reported.to_string())) };
    let ext = suffix
        .map(str::to_string)
        .or_else(|| Path::new(reported).extension().map(|e| e.to_string_lossy().into_owned()))
        .unwrap_or_default()
        .to_ascii_lowercase();
    let mut cands = Vec::new();
    walk(root, root, &mut |rel, len| {
        let e = Path::new(rel).extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
        if len == size && e == ext {
            cands.push(rel.to_string());
        }
    })?;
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

/// Every regular file under `dir`, as (path relative to `root`, length). Skips
/// dot-entries (the trash, acquire's staging) and never follows a symlink. An
/// error anywhere aborts: a partial walk could make a duplicate look unique.
fn walk(root: &Path, dir: &Path, f: &mut dyn FnMut(&str, u64)) -> Result<(), TrashError> {
    let rd = fs::read_dir(dir).map_err(|e| io_err("reading", dir, e))?;
    for ent in rd {
        let ent = ent.map_err(|e| io_err("reading", dir, e))?;
        if ent.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let ft = ent.file_type().map_err(|e| io_err("reading", &ent.path(), e))?;
        let p = ent.path();
        if ft.is_dir() {
            walk(root, &p, f)?;
        } else if ft.is_file() {
            let len = ent.metadata().map_err(|e| io_err("reading", &p, e))?.len();
            if let Ok(rel) = p.strip_prefix(root) {
                f(&rel.to_string_lossy(), len);
            }
        }
    }
    Ok(())
}

/// Move `src` to `dst` without ever replacing `dst`. A hard link refuses an
/// existing name atomically (NFS 4 included, where `RENAME_NOREPLACE` is not
/// available); the old name is then unlinked. Both names are in one export, so
/// nothing is ever copied. Where links are unsupported, an existence check and a
/// rename.
fn move_noreplace(src: &Path, dst: &Path) -> Result<(), TrashError> {
    match fs::hard_link(src, dst) {
        Ok(()) => fs::remove_file(src).map_err(|e| {
            let _ = fs::remove_file(dst);
            io_err("unlinking", src, e)
        }),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(TrashError::Conflict(dst.display().to_string())),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => Err(io_err("moving", src, e)),
        Err(_) => {
            if fs::symlink_metadata(dst).is_ok() {
                return Err(TrashError::Conflict(dst.display().to_string()));
            }
            fs::rename(src, dst).map_err(|e| io_err("moving", src, e))
        }
    }
}

fn append_line(path: &Path, e: &Entry) -> Result<(), TrashError> {
    let mut line = serde_json::to_string(e).map_err(|x| TrashError::Io(x.to_string()))?;
    line.push('\n');
    let mut f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|x| io_err("opening", path, x))?;
    f.write_all(line.as_bytes()).map_err(|x| io_err("writing", path, x))?;
    f.sync_all().map_err(|x| io_err("syncing", path, x))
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

/// Move the library file `rel` into today's trash and append its manifest line.
/// If the manifest cannot be written the file is moved back: a trashed file with
/// no line would be invisible to `restore`.
pub fn trash(root: &Path, rel: &str, r: &Removal, now: DateTime<FixedOffset>) -> Result<Trashed, TrashError> {
    let src = confine(root, rel)?;
    if is_regular(&src).is_none() {
        return Err(TrashError::NotFound(rel.to_string()));
    }
    preflight(root, rel)?;
    let date = now.format("%Y-%m-%d").to_string();
    let day = root.join(TRASH_DIR).join(&date);
    let dst = day.join(rel);
    let parent = dst.parent().unwrap_or(&day);
    fs::create_dir_all(parent).map_err(|e| io_err("creating", parent, e))?;
    move_noreplace(&src, &dst)?;
    let entry = Entry {
        original: rel.to_string(),
        song_id: r.song_id.clone(),
        title: r.title.clone(),
        artist: r.artist.clone(),
        starred: r.starred,
        time: now.to_rfc3339(),
        origin: r.origin.clone(),
    };
    if let Err(e) = append_line(&day.join(MANIFEST), &entry) {
        let _ = move_noreplace(&dst, &src);
        return Err(e);
    }
    Ok(Trashed { date, entry })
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
            let Ok(entry) = serde_json::from_str::<Entry>(line) else { continue };
            if check_rel(&entry.original).is_err() {
                continue;
            }
            day.retain(|t| t.entry.original != entry.original);
            day.push(Trashed { date: date.clone(), entry });
        }
        day.retain(|t| is_regular(&ent.path().join(&t.entry.original)).is_some());
        out.extend(day);
    }
    let key = |t: &Trashed| DateTime::parse_from_rfc3339(&t.entry.time).ok();
    out.sort_by(|a, b| key(b).cmp(&key(a)));
    Ok(out)
}

/// Create the directories `rel`'s file lives in, one level at a time, refusing a
/// level that exists as anything but a real directory (a symlink out of the
/// library is never followed, so nothing is created outside it).
fn make_dirs_inside(root: &Path, rel: &str) -> Result<(), TrashError> {
    let mut cur = root.to_path_buf();
    let comps: Vec<_> = Path::new(rel).components().collect();
    for c in &comps[..comps.len().saturating_sub(1)] {
        cur.push(c);
        match fs::symlink_metadata(&cur) {
            Ok(m) if m.file_type().is_dir() => {}
            Ok(_) => return Err(TrashError::Outside(rel.to_string())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(&cur).map_err(|e| io_err("creating", &cur, e))?
            }
            Err(e) => return Err(io_err("reading", &cur, e)),
        }
    }
    Ok(())
}

/// Put the newest trashed entry (or the newest one `sel` names: a song id, the
/// original path, or `<date>/<original path>`) back at its exact original path.
/// Refused when something now exists there.
pub fn restore(root: &Path, sel: Option<&str>) -> Result<Trashed, TrashError> {
    let items = list(root)?;
    let pick = match sel {
        None => items.into_iter().next().ok_or(TrashError::NothingToRestore)?,
        Some(s) => items
            .into_iter()
            .find(|t| t.entry.song_id == s || t.entry.original == s || format!("{}/{}", t.date, t.entry.original) == s)
            .ok_or_else(|| TrashError::NoMatch(s.to_string()))?,
    };
    let rel = &pick.entry.original;
    check_rel(rel)?;
    let src = root.join(TRASH_DIR).join(&pick.date).join(rel);
    if is_regular(&src).is_none() {
        return Err(TrashError::NotFound(pick.trash_rel()));
    }
    // Recreate the directories the original lived in, then confine: a directory
    // that is now a symlink out of the library is refused before anything moves.
    make_dirs_inside(root, rel)?;
    let dst = confine(root, rel)?;
    if fs::symlink_metadata(&dst).is_ok() {
        return Err(TrashError::Conflict(rel.clone()));
    }
    move_noreplace(&src, &dst).map_err(|e| match e {
        TrashError::Conflict(_) => TrashError::Conflict(rel.clone()),
        other => other,
    })?;
    Ok(pick)
}

/// What an `nl` sentence asks of the library, decided by rules over the RAW
/// request alone (the same discipline as [`crate::acquire::parse`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LibraryIntent {
    /// Remove the PLAYING song's file from the library.
    Remove,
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
mod tests {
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

    #[cfg(unix)]
    #[test]
    fn symlink_escapes_are_refused() {
        let root = tmp("escape");
        let (lib, out) = (root.join("lib"), root.join("out"));
        write(&out.join("secret.flac"), b"0123");
        fs::create_dir_all(&lib).unwrap();
        std::os::unix::fs::symlink(&out, lib.join("Out")).unwrap();
        std::os::unix::fs::symlink(out.join("secret.flac"), lib.join("leaf.flac")).unwrap();
        assert!(matches!(confine(&lib, "Out/secret.flac"), Err(TrashError::Outside(_))));
        assert!(matches!(confine(&lib, "leaf.flac"), Err(TrashError::Outside(_))));
        let r = removal("s1", false);
        assert!(trash(&lib, "Out/secret.flac", &r, at("2026-12-08T10:00:00+00:00")).is_err());
        assert!(trash(&lib, "leaf.flac", &r, at("2026-12-08T10:00:00+00:00")).is_err());
        assert!(out.join("secret.flac").exists(), "nothing outside moved");
        // A restore whose directory is now a symlink out creates nothing outside.
        write(&lib.join("Real/r.flac"), b"r");
        trash(&lib, "Real/r.flac", &r, at("2026-12-08T10:00:00+00:00")).unwrap();
        fs::remove_dir(lib.join("Real")).unwrap();
        std::os::unix::fs::symlink(&out, lib.join("Real")).unwrap();
        assert!(matches!(restore(&lib, None), Err(TrashError::Outside(_))));
        assert!(!out.join("r.flac").exists());
        // The walk never follows the symlinked directory either.
        assert!(matches!(locate(&lib, "X/secret.flac", Some(4), Some("flac")), Err(TrashError::NotFound(_))));
        let _ = fs::remove_dir_all(&root);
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
    fn trash_writes_the_manifest_and_restore_reads_it_back() {
        let lib = tmp("round");
        write(&lib.join("Art/Alb/01 - One.flac"), b"one");
        write(&lib.join("Art/Alb/02 - Two.flac"), b"two");
        let t1 = trash(&lib, "Art/Alb/01 - One.flac", &removal("s1", true), at("2026-12-08T10:00:00+00:00")).unwrap();
        let t2 = trash(&lib, "Art/Alb/02 - Two.flac", &removal("s2", false), at("2026-12-08T11:00:00+00:00")).unwrap();
        assert_eq!(t1.trash_rel(), ".trash/2026-12-08/Art/Alb/01 - One.flac");
        assert!(!lib.join("Art/Alb/01 - One.flac").exists());
        assert_eq!(fs::read(lib.join(t1.trash_rel())).unwrap(), b"one");
        let raw = fs::read_to_string(lib.join(".trash/2026-12-08").join(MANIFEST)).unwrap();
        let first: serde_json::Value = serde_json::from_str(raw.lines().next().unwrap()).unwrap();
        assert_eq!(first["original"], "Art/Alb/01 - One.flac");
        assert_eq!(first["song_id"], "s1");
        assert_eq!(first["starred"], true);
        assert_eq!(first["artist"], "Thomas Vaquie");
        assert_eq!(first["origin"], "wire");
        assert_eq!(list(&lib).unwrap(), vec![t2.clone(), t1.clone()], "newest first");
        // Bare restore takes the newest; a named one takes that one.
        assert_eq!(restore(&lib, None).unwrap(), t2);
        assert_eq!(fs::read(lib.join("Art/Alb/02 - Two.flac")).unwrap(), b"two");
        assert_eq!(restore(&lib, Some("s1")).unwrap(), t1);
        assert!(t1.entry.starred);
        assert_eq!(fs::read(lib.join("Art/Alb/01 - One.flac")).unwrap(), b"one");
        assert!(matches!(restore(&lib, None), Err(TrashError::NothingToRestore)));
        // The same file trashed again the same day is listed once.
        let t3 = trash(&lib, "Art/Alb/01 - One.flac", &removal("s1", false), at("2026-12-08T12:00:00+00:00")).unwrap();
        assert_eq!(list(&lib).unwrap(), vec![t3]);
        let _ = fs::remove_dir_all(&lib);
    }

    #[test]
    fn restore_recreates_directories_and_refuses_a_conflict() {
        let lib = tmp("conflict");
        write(&lib.join("Solo/Only/01.flac"), b"orig");
        let t = trash(&lib, "Solo/Only/01.flac", &removal("s1", false), at("2026-12-08T10:00:00+00:00")).unwrap();
        fs::remove_dir_all(lib.join("Solo")).unwrap();
        // Something new now holds the name: refused, both files kept.
        write(&lib.join("Solo/Only/01.flac"), b"new");
        assert_eq!(restore(&lib, None), Err(TrashError::Conflict("Solo/Only/01.flac".into())));
        assert_eq!(fs::read(lib.join("Solo/Only/01.flac")).unwrap(), b"new");
        assert!(lib.join(t.trash_rel()).exists());
        // Gone again, including its directories: restore makes them.
        fs::remove_dir_all(lib.join("Solo")).unwrap();
        restore(&lib, Some("2026-12-08/Solo/Only/01.flac")).unwrap();
        assert_eq!(fs::read(lib.join("Solo/Only/01.flac")).unwrap(), b"orig");
        assert!(matches!(restore(&lib, Some("nope")), Err(TrashError::NoMatch(_))));
        // A trash target that already exists is a conflict too, the source stays.
        write(&lib.join(".trash/2026-12-09/Solo/Only/01.flac"), b"old");
        let e = trash(&lib, "Solo/Only/01.flac", &removal("s1", false), at("2026-12-09T10:00:00+00:00"));
        assert!(matches!(e, Err(TrashError::Conflict(_))), "{e:?}");
        assert!(lib.join("Solo/Only/01.flac").exists());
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
        fs::write(day.join(MANIFEST), format!("{}\nnot json\n", serde_json::to_string(&evil).unwrap())).unwrap();
        assert!(list(&lib).unwrap().is_empty());
        assert!(matches!(restore(&lib, None), Err(TrashError::NothingToRestore)));
        let _ = fs::remove_dir_all(&lib);
    }

    /// The coordinator's NAS fact: slskd folders are writable only by group
    /// `music-services`, so a move out of one fails EACCES over NFS. That must be
    /// known BEFORE the unstar, so the check is its own step, and it names the folder.
    #[cfg(unix)]
    #[test]
    fn a_folder_without_write_access_is_refused_before_anything_changes() {
        use std::os::unix::fs::PermissionsExt;
        let lib = tmp("nowrite");
        write(&lib.join("slskd/Album/01.flac"), b"x");
        let dir = lib.join("slskd/Album");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
        if writable(&dir) {
            // Running as root: access(2) grants everything, nothing to prove here.
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
            let _ = fs::remove_dir_all(&lib);
            return;
        }
        let e = preflight(&lib, "slskd/Album/01.flac").unwrap_err();
        assert_eq!(e, TrashError::NoWrite(dir.display().to_string()));
        assert!(e.to_string().contains("no write access to the folder"), "{e}");
        assert!(e.to_string().contains("slskd/Album"), "{e}");
        let t = trash(&lib, "slskd/Album/01.flac", &removal("s", false), at("2026-12-08T10:00:00+00:00"));
        assert_eq!(t.unwrap_err(), TrashError::NoWrite(dir.display().to_string()));
        assert!(dir.join("01.flac").exists(), "the file stayed");
        assert!(!lib.join(TRASH_DIR).exists(), "no trash was even created");
        // A read-only trash is refused the same way.
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        fs::create_dir_all(lib.join(TRASH_DIR)).unwrap();
        fs::set_permissions(lib.join(TRASH_DIR), fs::Permissions::from_mode(0o555)).unwrap();
        assert_eq!(preflight(&lib, "slskd/Album/01.flac").unwrap_err(), TrashError::NoWrite(lib.join(TRASH_DIR).display().to_string()));
        fs::set_permissions(lib.join(TRASH_DIR), fs::Permissions::from_mode(0o755)).unwrap();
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
    }
}
