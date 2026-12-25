//! The pure, testable core of the jukebox TUI: state, the key -> intent mapping,
//! the command-vs-NL routing reused from hypodj-client, and the announcement
//! board. NO terminal, NO network - crossterm KeyEvents come in, Intents go out,
//! and the event loop in main.rs does all the IO.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use hypodj_client::model::{Mode as PlayMode, NowPlaying, QueueItem};
use hypodj_client::nl::{not_understood_hint, NlTranslatorPin};
use hypodj_client::route::{route, Action};

use crate::find::{Find, Focus};
use crate::keymap;
use crate::menu::{classify, ArtistRef, Avail, Menu, MenuAction, Origin, PlayHow, Target, TargetKind};

/// Vim-style scrolloff: keep this many rows of context above/below the cursor.
const SCROLLOFF: usize = 3;

/// Space enqueues and advances, so holding it walks the list adding as it goes -
/// until the cursor hits the LAST row, where it can advance no further and a held
/// key would pile that one row into the queue dozens of times. Past the tail an
/// enqueue is therefore suppressed when the previous one landed within this window:
/// autorepeat fires far faster than a hand can tap, so a deliberate tap on the last
/// row still adds it (duplicate and all), which is the whole point of tapping it
/// twice. Comfortably above any terminal's repeat INTERVAL, below its initial delay
/// (a hold adds the tail row once, then stops).
const ENQUEUE_REPEAT_WINDOW: Duration = Duration::from_millis(600);

/// Scrub step in seconds for ctrl+f (forward) / ctrl+b (back).
const SCRUB_STEP: i32 = 5;

/// Derive the top visible row for a scrolloff viewport. Pure and testable: given
/// the selected row `sel`, the queue length `n`, the viewport height `h`, and the
/// previous offset `prev`, return the new top row.
///
/// - Top-edge exception: when `sel < so` the cursor reaches literal row 0 with no
///   top buffer (falls out of the saturating_sub).
/// - Bottom reachable: the offset is clamped to `n - h`, so the cursor advances
///   into the bottom margin to reach the last row.
/// - Mid-list the cursor pins (at `h-1-so` going down, `so` going up) while the
///   list scrolls underneath.
/// - In a tiny viewport `so` shrinks so the top/bottom margins never overlap.
pub fn scroll_offset(sel: usize, n: usize, h: usize, prev: usize) -> usize {
    if n == 0 || h == 0 {
        return 0;
    }
    let so = SCROLLOFF.min(h.saturating_sub(1) / 2);
    let max_off = n.saturating_sub(h);
    let mut off = prev;
    if sel < off + so {
        off = sel.saturating_sub(so);
    }
    if sel + so >= off + h {
        off = (sel + so + 1).saturating_sub(h);
    }
    off.min(max_off)
}

/// The pane title for a fetched listing. A title that is still the raw path means
/// nobody on screen could name the level (a "go to album" from a queue row, or a
/// back-step to a drilled album), and an opaque `album/<id>` header says nothing to a
/// human. An album listing names itself: every song row carries the album's `Album`
/// pair, so the first one is the title. Anything else keeps what it was given.
pub fn listing_title(path: &str, title: String, pairs: &[(String, String)]) -> String {
    if title != path || !path.starts_with("album/") {
        return title;
    }
    pairs
        .iter()
        .find(|(k, v)| k == "Album" && !v.trim().is_empty())
        .map(|(_, v)| v.clone())
        .unwrap_or(title)
}

/// Group a server browse pair list into rows. A `directory:` pair starts a dir row
/// (label refined by a following `Album`/`Artist`/`Genre` value, else the path
/// tail); a `file:` pair starts a song row (label from `Title`, with ` - <artist>`
/// appended); a `playlist:` pair becomes a name row for the Playlists screen. Pure
/// and testable - mirrors the boundary logic of client model.rs::group_blocks.
pub fn parse_browse(pairs: &[(String, String)]) -> Vec<BrowseRow> {
    let mut rows: Vec<BrowseRow> = Vec::new();
    for (k, v) in pairs {
        match k.as_str() {
            "directory" => rows.push(BrowseRow {
                label: path_tail(v).to_string(),
                uri: v.clone(),
                is_dir: true,
                song_count: None,
                artist: None,
                album_uri: None, artist_uri: None, on_disk: None, starred: false,
            }),
            "file" => rows.push(BrowseRow {
                label: path_tail(v).to_string(),
                uri: v.clone(),
                is_dir: false,
                song_count: None,
                artist: None,
                album_uri: None, artist_uri: None, on_disk: None, starred: false,
            }),
            "playlist" => rows.push(BrowseRow {
                label: v.clone(),
                uri: v.clone(),
                is_dir: false,
                song_count: None,
                artist: None,
                album_uri: None, artist_uri: None, on_disk: None, starred: false,
            }),
            "Album" | "Genre" => {
                if let Some(last) = rows.last_mut() {
                    if last.is_dir {
                        last.label = v.clone();
                    }
                }
            }
            "X-Starred" => {
                if let Some(last) = rows.last_mut() {
                    if !last.is_dir {
                        last.starred = true;
                    }
                }
            }
            // Per-track "the mirror holds this" on album listings (`held_song_rows`).
            "X-Offline" => {
                if let Some(last) = rows.last_mut() {
                    if !last.is_dir {
                        last.on_disk = Some(v == "1");
                    }
                }
            }
            "X-SongCount" => {
                if let Some(last) = rows.last_mut() {
                    if last.is_dir {
                        last.song_count = v.parse().ok();
                    }
                }
            }
            "Title" => {
                if let Some(last) = rows.last_mut() {
                    if !last.is_dir {
                        last.label = v.clone();
                    }
                }
            }
            // The credit is folded into the label the eye reads AND kept raw, because
            // the composed `"<title> - <artist>"` is a display string: querying with it
            // would find nothing, so "go to artist" needs the name on its own.
            "Artist" => {
                if let Some(last) = rows.last_mut() {
                    // An artist directory (`lsinfo artists`) is named by its Artist.
                    if last.is_dir && last.uri.starts_with("artist/") {
                        last.label = v.clone();
                    } else if !last.is_dir {
                        last.label = format!("{} - {}", last.label, v);
                        last.artist = Some(v.clone());
                    }
                }
            }
            // The owning album of a song row. `lsinfo` already carries it (the daemon's
            // `push_song_tags` emits it beside `Album`), so an opened album's rows can
            // reach their album exactly as a queue row can.
            "X-AlbumUri" => {
                if let Some(last) = rows.last_mut() {
                    if !last.is_dir {
                        last.album_uri = Some(v.clone());
                    }
                }
            }
            "X-ArtistUri" => {
                if let Some(last) = rows.last_mut() {
                    if !last.is_dir {
                        last.artist_uri = Some(v.clone());
                    }
                }
            }
            _ => {}
        }
    }
    rows
}

/// How much of an album currently sits in the queue, for the browse gutter marker.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum QueueMark {
    None,
    Partial,
    Full,
}

/// Classify an album's queue presence from the count of its DISTINCT queued songs
/// and its total track count. Pure and testable.
///
/// - `queued_count == 0` -> [`QueueMark::None`]
/// - a known `song_count > 0` with `queued_count >= song_count` -> [`QueueMark::Full`]
/// - otherwise (some queued, but fewer than the count OR the count is unknown/0)
///   -> [`QueueMark::Partial`]
///
/// The unknown/`0` songCount case degrades to Partial for any queued track - never
/// a false Full. Because the caller counts DISTINCT queued song ids, a duplicated
/// queued track cannot inflate the count past the album size.
pub fn album_mark(queued_count: usize, song_count: Option<u32>) -> QueueMark {
    if queued_count == 0 {
        return QueueMark::None;
    }
    match song_count {
        Some(n) if n > 0 && queued_count >= n as usize => QueueMark::Full,
        _ => QueueMark::Partial,
    }
}

/// Drop a present-but-BLANK credit. An empty `Artist:` pair is on the wire as often
/// as a missing one, and "go to artist" turns its value into a real library query - so
/// a blank has to read as ABSENT ("this listing carries no artist") rather than build a
/// live row that submits nothing and closes the menu with no feedback.
fn named(v: Option<String>) -> Option<String> {
    v.filter(|s| !s.trim().is_empty())
}

/// The last `/`-separated segment of a browse path, used as a fallback row label.
fn path_tail(p: &str) -> &str {
    p.rsplit('/').next().unwrap_or(p)
}

/// Which input surface has focus.
#[derive(Debug, PartialEq, Eq)]
pub enum Mode {
    /// Keybindings + queue navigation.
    Normal,
    /// The bottom command line (bare verb OR natural-language phrase).
    Command,
    /// Incremental jump-to-match search over the active list (`/`).
    Search,
}

/// One DJ scrollback entry. Chat text has no state. A plan or a daemon reply
/// is a [`hypodj_style::Spoken`], and the surface only renders it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DjEntry {
    Text(String),
    Spoken(hypodj_style::Spoken),
}

impl DjEntry {
    #[cfg(test)]
    pub fn contains(&self, needle: &str) -> bool {
        match self {
            DjEntry::Text(s) => s == needle || s.contains(needle),
            DjEntry::Spoken(s) => s.lines.iter().any(|l| l == needle || l.contains(needle)),
        }
    }

    #[cfg(test)]
    pub fn single(&self) -> Option<&str> {
        match self {
            DjEntry::Text(s) => Some(s),
            DjEntry::Spoken(s) if s.lines.len() == 1 => Some(&s.lines[0]),
            DjEntry::Spoken(_) => None,
        }
    }
}

/// The wire line `:clear` announces: the whole queue, journaled and undoable,
/// acting after its countdown unless someone says no.
pub const CLEAR_LINE: &str = "plan announce trigger immediate action clear all origin dj-gui";

/// The `nl` sentence that announces removing exactly this library song (the
/// daemon resolves the song and its file at announce time and acts on that id).
pub fn library_remove_phrase(uri: &str) -> String {
    format!("remove {uri} from the library")
}

/// The `nl` sentence a typed `restore` announces, the same words djc sends.
pub const RESTORE_PHRASE: &str = "restore the last removed song";

/// Which main view is showing. Queue is the live-refreshed default; Albums and
/// Playlists are lazily-fetched browse screens; Dj is the Claude Code intelligence
/// pane (right of Queue) that translates a typed NL query into an announced plan.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Screen {
    Queue,
    Albums,
    /// The artist index: an artist opens to its albums, an album to its songs.
    Artists,
    Playlists,
    Dj,
    /// The library query surface. Named Find in code because every `Search`
    /// identifier is already the `/` cursor jump; the view line says Find.
    Find,
}

impl Screen {
    /// The view order the view line draws and Tab walks.
    pub const ORDER: [Screen; 6] = [
        Screen::Queue,
        Screen::Albums,
        Screen::Artists,
        Screen::Playlists,
        Screen::Dj,
        Screen::Find,
    ];

    /// The view `step` places along [`Screen::ORDER`], wrapping.
    pub fn cycle(self, step: i32) -> Screen {
        let i = Self::ORDER.iter().position(|s| *s == self).unwrap_or(0) as i32;
        Self::ORDER[(i + step).rem_euclid(Self::ORDER.len() as i32) as usize]
    }
}

/// One row in a browse list. `uri` is the server browse path (`album/<id>`,
/// `song/<id>`, `list/<name>`) for Albums, or the playlist NAME for Playlists.
#[derive(Debug, PartialEq, Eq, Clone)]
pub struct BrowseRow {
    pub label: String,
    pub uri: String,
    pub is_dir: bool,
    /// Total track count for an album dir row, from the daemon's non-standard
    /// `X-SongCount` pair. Drives the full-vs-partial queue marker; `None` when the
    /// listing does not carry it (song rows, playlists, missing count).
    pub song_count: Option<u32>,
    /// The artist credit on a song row (`Artist`), kept alongside the label the same
    /// pair is folded into, so "go to artist" has a NAME to query with instead of the
    /// composed `"<title> - <artist>"` display string.
    pub artist: Option<String>,
    /// The owning album on a song row (`X-AlbumUri`), so "go to album" works from a
    /// drilled listing exactly as it does from the queue.
    pub album_uri: Option<String>,
    /// The artist browse uri on a song row (`X-ArtistUri`), so "go to artist" from a
    /// drilled listing is a real jump instead of a name search.
    pub artist_uri: Option<String>,
    /// Whether the mirror holds this SONG row, from the daemon's per-track
    /// `X-Offline` on album listings; `None` when the daemon did not say. Album dir
    /// rows answer from [`Browse::held`] instead.
    pub on_disk: Option<bool>,
    /// The daemon marked this SONG row starred (`X-Starred`), so the menu can offer
    /// "unstar" instead of a static "star" (issue 23).
    pub starred: bool,
}

/// Move `sel` by `delta` over `len` rows, landing only on rows `active` accepts: a
/// step onto an inactive row keeps going the same way, and when nothing active lies
/// that way the cursor stays put. With every row active this is the plain clamped
/// move, so online behaviour is unchanged.
pub fn step_active(len: usize, sel: usize, delta: i32, active: impl Fn(usize) -> bool) -> usize {
    if len == 0 {
        return 0;
    }
    let last = len as i64 - 1;
    let target = (sel as i64 + delta as i64).clamp(0, last);
    let dir: i64 = if delta >= 0 { 1 } else { -1 };
    let mut i = target;
    while (0..=last).contains(&i) {
        if active(i as usize) {
            return i as usize;
        }
        i += dir;
    }
    // Nothing active at or beyond the target: settle on the active row nearest the
    // target between it and the cursor, so a long step toward a greyed tail still
    // moves as far as it can instead of standing still.
    let from = sel.min(len - 1) as i64;
    let mut i = target - dir;
    while i != from && (0..=last).contains(&i) {
        if active(i as usize) {
            return i as usize;
        }
        i -= dir;
    }
    sel.min(len - 1)
}

/// Where a cursor on an inactive row should rest: the nearest active row below it,
/// else above it, else where it is (nothing is active).
pub fn snap_active(len: usize, sel: usize, active: impl Fn(usize) -> bool) -> usize {
    if len == 0 {
        return 0;
    }
    let sel = sel.min(len - 1);
    if active(sel) {
        return sel;
    }
    (sel..len).chain((0..sel).rev()).find(|&i| active(i)).unwrap_or(sel)
}

/// A self-contained browse list with its own cursor, scroll offset, nav stack, and
/// lazy-fetch guard. One per browse screen so cursors are independent.
#[derive(Debug)]
pub struct Browse {
    pub rows: Vec<BrowseRow>,
    pub selected: usize,
    /// The lsinfo path this list currently shows (root default per screen).
    pub path: String,
    /// Display title for the pane header.
    pub title: String,
    /// The screen's own name ("Albums"), the first crumb of [`Browse::crumbs`].
    pub root: String,
    /// (path, cursor) of each ancestor level, for BrowseBack.
    pub stack: Vec<(String, usize)>,
    /// Lazy-fetch guard: false until the first ShowScreen fetch lands.
    pub loaded: bool,
    /// Album uri (`album/<id>`) -> how many of its songs are on disk, from the
    /// daemon's `store albums`. Empty when the store is off or nothing is held; an
    /// album dir row absent from a NON-empty map is stream only.
    pub held: std::collections::HashMap<String, u32>,
    /// Whether `store albums` answered for this listing at all. Without it an empty
    /// `held` cannot tell "nothing on disk" from "no store", and the second must not
    /// be rendered as "stream only".
    pub held_known: bool,
    /// The uri the cursor was on when a refresh of THIS level was asked for without
    /// a keypress (the server came back): the next listing puts the cursor back on
    /// that row instead of row 0, so a refresh never moves what is under the hand.
    pub keep_uri: Option<String>,
    /// Top visible row for the scrolloff viewport (see [`scroll_offset`]). In grid
    /// mode it counts GRID rows, not list rows.
    pub offset: Cell<usize>,
    /// Columns the renderer last laid this level out in as a cover grid; 0 while it
    /// is drawn as a list. Written by the renderer (it alone knows the pane width) and
    /// read by the 2D cursor, the same split as `offset`.
    pub grid_cols: Cell<usize>,
}

impl Browse {
    pub(crate) fn new(path: &str, title: &str) -> Self {
        Browse {
            rows: Vec::new(),
            selected: 0,
            path: path.to_string(),
            title: title.to_string(),
            root: title.to_string(),
            stack: Vec::new(),
            loaded: false,
            held: std::collections::HashMap::new(),
            held_known: false,
            keep_uri: None,
            offset: Cell::new(0),
            grid_cols: Cell::new(0),
        }
    }

    /// The header: the level's title at the root, else `Albums > <level>` so a drill
    /// always says where it came from and that Back leads there. The ancestors between
    /// are not named: their titles are not kept, and the root plus the place he is is
    /// what a glance needs.
    pub fn crumbs(&self) -> String {
        if self.stack.is_empty() || self.title == self.root {
            self.title.clone()
        } else {
            format!("{} > {}", self.root, self.title)
        }
    }

    /// Whether the mirror holds row `i`: an album dir row from `store albums` (any held
    /// track makes it playable offline), a song row from its own `X-Offline`.
    pub fn on_disk(&self, i: usize) -> Option<bool> {
        let r = self.rows.get(i)?;
        if r.is_dir && r.uri.starts_with("album/") {
            return self.held_known.then(|| self.held.get(&r.uri).copied().unwrap_or(0) > 0);
        }
        r.on_disk
    }

    /// Whether row `i` is playable and focusable: every row online, only what the
    /// mirror holds while the server is down (the rule djg and djq share).
    pub fn active(&self, i: usize, down: bool) -> bool {
        hypodj_app::view::row_active(down, self.on_disk(i))
    }

    /// Put a cursor that rests on an inactive row onto the nearest active one.
    pub fn snap(&mut self, down: bool) {
        self.selected = snap_active(self.rows.len(), self.selected, |i| self.active(i, down));
    }

    /// Is this level a cover grid? Every row a directory and at least one an album:
    /// the Albums A-Z root and the smart lists qualify, an opened album (songs) never.
    pub fn is_album_grid(&self) -> bool {
        !self.rows.is_empty()
            && self.rows.iter().all(|r| r.is_dir)
            && self.rows.iter().any(|r| r.uri.starts_with("album/"))
    }

    /// Move the grid cursor. `dx` steps through cells in reading order (so it wraps
    /// rows, as a grid of covers does everywhere else); `dy` moves a whole row, and a
    /// step down into a SHORTER last row lands on its last cell rather than doing
    /// nothing, so the bottom of the grid is always reachable with `j`.
    /// The grid move ([`Self::grid_move_raw`]) that never lands on an inactive cover: a step onto one
    /// keeps going in reading order the way the step went, and stays put when nothing
    /// active lies that way.
    pub fn grid_move_active(&mut self, dx: i32, dy: i32, down: bool) {
        let from = self.selected;
        self.grid_move_raw(dx, dy);
        if self.selected == from || self.active(self.selected, down) {
            return;
        }
        let dir: i64 = if dy > 0 || (dy == 0 && dx > 0) { 1 } else { -1 };
        let mut i = self.selected as i64;
        while (0..self.rows.len() as i64).contains(&i) {
            if self.active(i as usize, down) {
                self.selected = i as usize;
                return;
            }
            i += dir;
        }
        self.selected = from;
    }

    fn grid_move_raw(&mut self, dx: i32, dy: i32) {
        if self.rows.is_empty() {
            self.selected = 0;
            return;
        }
        let cols = self.grid_cols.get().max(1) as i64;
        let last = self.rows.len() as i64 - 1;
        let cur = self.selected as i64;
        let next = if dy > 0 {
            let down = cur + cols * dy as i64;
            if down <= last {
                down
            } else if cur / cols < last / cols {
                last
            } else {
                cur
            }
        } else if dy < 0 {
            let up = cur + cols * dy as i64;
            if up >= 0 { up } else { cur }
        } else {
            (cur + dx as i64).clamp(0, last)
        };
        self.selected = next as usize;
    }

    /// Replace the rows for a freshly-fetched level, resetting cursor + scroll.
    pub fn apply(&mut self, rows: Vec<BrowseRow>, path: String, title: String) {
        self.rows = rows;
        self.selected = 0;
        self.offset.set(0);
        self.path = path;
        self.title = title;
        self.loaded = true;
    }

    fn move_selection(&mut self, delta: i32, down: bool) {
        self.selected = step_active(self.rows.len(), self.selected, delta, |i| self.active(i, down));
    }
}

/// The Egress page's key line (chrome: which keys do what; the words of the paths
/// are the core's).
pub const EGRESS_KEYS: &str = "1-9 switch that path (an enable shows what leaves first, then y; j/k scroll)   E or Esc close";

/// Which read-back the full-frame overlay is currently showing. One overlay, two
/// contents: a ledger and a journal are the same shape (many rows, read at leisure,
/// dismissed by their own letter), and a second popup with its own scroll state and
/// its own close-key pair is a second thing to keep in lockstep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Panel {
    /// The `heard` ledger + tape read-back, opened with `t`.
    Marks,
    /// The undo ring, opened with `U`.
    Journal,
    /// The newest entry's witnessed reason, opened with `w`.
    Why,
    /// The saved arcs and recent listening sessions, opened with `a`. A digit replays
    /// the keyed row ([`TuiState::arc_targets`]).
    Arcs,
    /// The Support page, opened with `S` (or `?` then `S`, or `:support`). `o`/`m`
    /// open the two links, `f` writes feedback, `d` says (or forgets) "I support it".
    Support,
    /// The finished feedback draft, read in full before the hand-off: `m` mail, `g`
    /// GitHub issue, anything else discards. Nothing is sent from here.
    Feedback,
    /// What may leave this machine (`E`, or `:egress`): every path from the shared
    /// egress core. A digit switches a third-party path; an enable shows the core's
    /// echo first and waits for `y`.
    Egress,
}

impl Panel {
    /// The overlay's heading word.
    pub fn title(&self) -> &'static str {
        match self {
            Panel::Marks => "Marks",
            Panel::Journal => "Journal",
            Panel::Why => "Why",
            Panel::Arcs => "Arcs",
            Panel::Support => "Support HypoDJ",
            Panel::Feedback => "Feedback draft",
            Panel::Egress => hypodj_setup::egress::TITLE,
        }
    }

    /// The letter that opened it, and so the letter that closes it.
    pub fn close_key(&self) -> char {
        match self {
            Panel::Marks => 't',
            Panel::Journal => 'U',
            Panel::Why => 'w',
            Panel::Arcs => 'a',
            Panel::Support => 'S',
            // Any key but `m`/`g` discards; Esc is the one the title names.
            Panel::Feedback => '\u{1b}',
            Panel::Egress => 'E',
        }
    }
}

/// The side-effecting request handle_key emits for the event loop to run. IO lives
/// entirely in the loop; the state machine only ever returns one of these.
#[derive(Debug, PartialEq, Eq)]
pub enum Intent {
    /// Run one MPD command line, then refresh.
    Command(String),
    /// Send the phrase through `nl`: the daemon answers, announces, or refuses.
    Nl(String),
    /// Re-read status + currentsong + playlistinfo.
    Refresh,
    /// Send one line that announces (`plan announce ...`).
    Announce(String),
    /// Act on this announcement now (Enter): `nl go <id>`.
    Go(String),
    /// Say no to this announcement (Esc): `nl cancel <id>`.
    CancelAnnouncement(String),
    /// Switch the main view; main.rs lazily fetches the screen if not loaded.
    ShowScreen(Screen),
    /// Drill into a browse directory (fetch its children via lsinfo <uri>).
    BrowseInto(String),
    /// Pop one browse level and re-fetch the parent.
    BrowseBack,
    /// Enqueue a browse uri (`add <uri>`), optionally play the new tail.
    Enqueue { uri: String, play: bool },
    /// Load a playlist by name (`load <name>`), appending to the queue.
    LoadPlaylist(String),
    /// Ask the daemon for one song's detail on the dedicated info socket. Like `Find`
    /// it is NOT a mutation, so it must never set `sent_mutation` and never trail a
    /// refresh.
    Info(String),
    /// Ask for the enrichment on its own socket, after the base card is already up.
    InfoMore(String),
    /// Run a library query on the dedicated find socket. NOT a mutation, so it must
    /// never set `sent_mutation` and never trail a `request_refresh`.
    Find(String),
    /// Ask what the `/` line means (`meaning <q>`): which albums carry it in their
    /// metadata and which are close to it. Debounced by its worker; NOT a mutation.
    Meaning(String),
    /// Translate a DJ View NL query via the Claude Code backend (on the dedicated CC
    /// worker thread, never the command socket), ending in an announcement.
    Cc(String),
    /// Write feedback: suspend the TUI for `$EDITOR` on a draft, then show it for the
    /// mail / GitHub choice. Handled by the render loop, which owns the terminal.
    Feedback,
    /// The honour-system flag: `true` says "I support it", `false` forgets it.
    Supporter(bool),
    /// Hand a URL to the person's own browser or mail client (`xdg-open`).
    OpenUrl(String),
    /// The feedback typed on the input line (no `$EDITOR` set): build the draft
    /// from it and show it for the mail / GitHub choice.
    FeedbackLine(String),
    /// Put the full draft on the terminal's clipboard (OSC 52), only on `c`, only
    /// when the hand-off link had to cut it.
    CopyDraft(String),
    /// Read the egress status (the daemon's view when it answers, else the consent
    /// file) and open the Egress page with `note` lines on top.
    EgressOpen(Vec<String>),
    /// Record an egress switch through the shared core (by `dj-gui`). An enable only
    /// ever comes from a `y` on the echo. `retry` is the DJ View ask that needed it:
    /// once on, that phrase goes to Claude Code.
    EgressSwitch { id: String, enable: bool, retry: Option<String> },
    /// Leave the session.
    Quit,
}

/// The relative-seek delta of a `seekcur +N` / `seekcur -N` command line, or None
/// if it is not a relative scrub. Used to coalesce a held-scrub burst.
fn seekcur_delta(line: &str) -> Option<i32> {
    let rest = line.strip_prefix("seekcur ")?;
    if rest.starts_with('+') || rest.starts_with('-') {
        rest.parse::<i32>().ok()
    } else {
        None
    }
}

/// Coalesce a frame's drained intents so a burst of held-key autorepeat collapses
/// into ONE real action instead of a backlog. Consecutive relative scrubs
/// (`seekcur +/-N`) SUM into a single seek; a run of IDENTICAL `radio` lines
/// collapses to one (holding `r` is one gesture, not forty - and unlike `>`/next,
/// repeating it says nothing new); everything else passes through in order. This is
/// what makes holding a key track the finger and stop the instant it is released -
/// the loop then applies the REAL summed effect (no faked UI preview, no queued
/// backlog draining after release). Pure and testable.
pub fn coalesce_intents(intents: Vec<Intent>) -> Vec<Intent> {
    let mut out: Vec<Intent> = Vec::new();
    let mut scrub: i32 = 0;
    for it in intents {
        if let Intent::Command(line) = &it {
            if let Some(d) = seekcur_delta(line) {
                scrub = scrub.saturating_add(d);
                continue;
            }
            // A repeat of the SAME radio gesture in one frame is the same press.
            if line.starts_with("radio") && out.last() == Some(&it) {
                continue;
            }
        }
        if scrub != 0 {
            out.push(scrub_intent(scrub));
            scrub = 0;
        }
        out.push(it);
    }
    if scrub != 0 {
        out.push(scrub_intent(scrub));
    }
    out
}

/// Decide whether an inbound `idle` wake should enqueue a `Refresh`, given whether
/// a refresh is already in flight. A wake with nothing in flight starts one (returns
/// true, caller sets the in-flight bool); a wake while one is in flight is dropped
/// (returns false) so a wake-storm - e.g. a fade ramp firing `changed` on every
/// volume step - collapses to a SINGLE version-gated refresh. Pure and testable.
pub fn wake_wants_refresh(refresh_in_flight: bool) -> bool {
    !refresh_in_flight
}

/// Whether an inbound worker response tagged with `resp_epoch` is stale and must be
/// dropped, given the render thread's current `epoch`. The epoch bumps on every
/// reconnect, so a response computed against a since-dead socket (epoch strictly
/// less than current) is discarded rather than folded into a fresh connection's
/// state. Pure and testable.
pub fn resp_is_stale(resp_epoch: u64, current_epoch: u64) -> bool {
    resp_epoch < current_epoch
}

/// Build a single coalesced relative-seek intent (`seekcur +N` keeps the sign).
fn scrub_intent(secs: i32) -> Intent {
    let arg = if secs >= 0 {
        format!("+{secs}")
    } else {
        secs.to_string()
    };
    Intent::Command(format!("seekcur {arg}"))
}

/// How long the cursor has rested on the current row, or `None` when it has not
/// settled anywhere (no row, or the stamp has not been taken yet).
///
/// Takes `now` as an ARGUMENT rather than reading the clock, so every test of the
/// depth ladder is exact and instant instead of sleeping.
impl TuiState {


}

/// A scrollable overlay's offset, plus the max the RENDERER last measured.
///
/// The pair has to travel together or the clamp is a lie: the key handler cannot know
/// how tall the content is (that depends on the terminal it is about to be drawn into),
/// so the renderer measures and the keys clamp against that measurement. Splitting them
/// into two loose fields is what let `j` inflate an invisible offset past the end, which
/// `k` then had to walk all the way back before the view moved at all.
///
/// Extracted because the help and heard overlays had this logic line-for-line twice and
/// the info card would have made it three times.
/// Turn a daemon `info more` pair list into card rows.
///
/// ITERATES the pairs; it does not look keys up. That distinction is the whole function:
/// `card_rows_from_pairs` finds the FIRST value for each key in a fixed whitelist, which
/// is right for one-value-per-key facts and catastrophically wrong here - sixty repeated
/// `X-Lyric` pairs would yield a single row, and a whitelist miss would yield none at
/// all, which the caller would read as "nothing came back".
///
/// Section headings are emitted as a row with an EMPTY label, so the renderer's
/// label/value columns lay them out as a lone line rather than a mislabelled value.
pub fn more_rows_from_pairs(pairs: &[(String, String)]) -> Vec<(String, String)> {
    let mut rows: Vec<(String, String)> = Vec::new();
    // A HEADING is a row with a label and NO value; a BODY line is a row with a value
    // and no label. That distinction is what lets the renderer set headings flush and
    // bold while running text stays a plain block - without it both arrive as
    // indistinguishable empty-labelled rows and a heading reads as a stray value.
    let section = |rows: &mut Vec<(String, String)>, title: &str| {
        if !rows.is_empty() {
            rows.push((String::new(), String::new()));
        }
        rows.push((title.to_string(), String::new()));
    };
    let take = |key: &str| -> Vec<&str> {
        pairs.iter().filter(|(k, _)| k == key).map(|(_, v)| v.as_str()).collect()
    };

    let notes = take("X-AlbumNotes");
    if !notes.is_empty() {
        section(&mut rows, "about the album");
        for l in notes {
            rows.push((String::new(), l.to_string()));
        }
    }
    let bio = take("X-ArtistBio");
    if !bio.is_empty() {
        section(&mut rows, "about the artist");
        for l in bio {
            rows.push((String::new(), l.to_string()));
        }
    }
    let similar = take("X-SimilarArtist");
    if !similar.is_empty() {
        section(&mut rows, "similar artists");
        rows.push((String::new(), similar.join(", ")));
    }
    let lyrics = take("X-Lyric");
    if !lyrics.is_empty() {
        section(&mut rows, "lyrics");
        for l in lyrics {
            rows.push((String::new(), l.to_string()));
        }
    }
    rows
}

/// Turn a daemon `info` pair list into card rows.
///
/// The SAME mapping the local path uses, so a card fetched from the daemon and a card
/// built from a queue row cannot label or format the same fact two different ways.
pub fn card_rows_from_pairs(pairs: &[(String, String)]) -> Vec<(String, String)> {
    if pairs.iter().any(|(k, v)| k == "X-Info" && v == "unknown") {
        return Vec::new();
    }
    let find = |k: &str| pairs.iter().find(|(pk, _)| pk == k).map(|(_, v)| v.as_str());
    let mut rows = Vec::new();
    if let Some(t) = find("Title") {
        rows.push(("title".to_string(), t.to_string()));
    }
    if let Some(a) = find("Artist") {
        rows.push(("artist".to_string(), a.to_string()));
    }
    rows.extend(mapped_detail_rows(pairs));
    // Only the fetched path can answer this: residency costs a stat, which a listing
    // cannot afford per row but a single card can.
    match find("X-Offline") {
        Some("1") => rows.push(("offline".to_string(), "yes".to_string())),
        Some("0") => rows.push(("offline".to_string(), "no".to_string())),
        _ => {}
    }
    // WHICH HALF IS FRESH, and only when it is not. A card sourced from the mirror
    // shows user stats frozen at mirror time, and presenting that with the same
    // confidence as a live answer is the lie this line prevents.
    if find("X-InfoSource") == Some("store") {
        rows.push(("source".to_string(), "offline copy - may be stale".to_string()));
    }
    rows
}

/// The label mapping shared by both card paths. A key with no mapping is SKIPPED: an
/// unmapped pair is one the daemon added and this list has not caught up with, and a
/// raw `X-Foo` in a human card is worse than an absent row.
fn mapped_detail_rows(pairs: &[(String, String)]) -> Vec<(String, String)> {
    let find = |k: &str| pairs.iter().find(|(pk, _)| pk == k).map(|(_, v)| v.as_str());
    const LABELS: &[(&str, &str)] = &[
        ("Album", "album"),
        ("Date", "year"),
        ("Track", "track"),
        ("Genre", "genre"),
        ("Composer", "composer"),
        ("Performer", "performer"),
        ("X-Plays", "plays"),
        ("X-LastPlayed", "last played"),
        ("X-Rating", "rating"),
        ("X-Suffix", "format"),
        ("Format", "bitrate"),
        ("X-Size", "size"),
        ("X-Added", "added"),
        ("Comment", "comment"),
    ];
    let mut rows = Vec::new();
    for (key, label) in LABELS {
        // An EMPTY value is not a value. A daemon that sends `Comment: ` (the server
        // does, for unset text fields) must not put a blank row in the card - belt and
        // braces against the daemon-side filter, because the card renders whatever
        // arrives and an older daemon on the other end of this protocol still sends
        // them.
        let Some(v) = find(key).filter(|v| !v.trim().is_empty()) else { continue };
        let shown = match *key {
            "X-LastPlayed" => match v {
                "0" => "today".to_string(),
                "1" => "yesterday".to_string(),
                d => format!("{d} days ago"),
            },
            "X-Rating" => format!("{v}/5"),
            "X-Size" => human_bytes(v.parse::<u64>().unwrap_or(0)),
            _ => v.to_string(),
        };
        rows.push((label.to_string(), shown));
    }
    if find("X-Starred").is_some() {
        rows.push(("starred".to_string(), "yes".to_string()));
    }
    rows
}

/// Bytes a person reads. Mirrors the daemon's own rule so a size shown here and a size
/// shown by `dj store` cannot be spelled two ways.
fn human_bytes(n: u64) -> String {
    const MIB: u64 = 1024 * 1024;
    if n >= 1024 * MIB {
        let g = n as f64 / (1024.0 * MIB as f64);
        if (g - g.round()).abs() < 0.05 {
            format!("{} GiB", g.round() as u64)
        } else {
            format!("{g:.1} GiB")
        }
    } else if n >= MIB {
        format!("{} MiB", n / MIB)
    } else {
        format!("{} KiB", n / 1024)
    }
}

#[derive(Debug, Default)]
pub struct ScrollBox {
    /// Current offset in rows. Only ever nonzero when the content outgrew the terminal.
    pub scroll: u16,
    /// Content rows minus visible inner height, written every frame the overlay draws.
    /// A `Cell` because the renderer holds `&TuiState`, not `&mut`.
    pub max: Cell<u16>,
}

impl ScrollBox {
    /// Back to the top. Called on OPEN rather than on close, so a reopened overlay never
    /// starts halfway down someone else's reading position.
    pub fn reset(&mut self) {
        self.scroll = 0;
    }

    /// Record the measurement and return the offset actually usable this frame.
    /// One call site per overlay, so measuring and clamping cannot drift apart.
    pub fn measure(&self, content_rows: usize, inner_h: u16) -> u16 {
        let max = (content_rows as u16).saturating_sub(inner_h);
        self.max.set(max);
        self.scroll.min(max)
    }

    /// Apply a scroll key. Returns whether it was one - so the caller can keep owning
    /// its own close keys, which differ per overlay (`?` vs `t`).
    pub fn on_key(&mut self, code: KeyCode) -> bool {
        let max = self.max.get();
        match code {
            KeyCode::Char('j') | KeyCode::Down => {
                self.scroll = self.scroll.saturating_add(1).min(max);
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.scroll = self.scroll.min(max).saturating_sub(1);
            }
            KeyCode::PageDown | KeyCode::Char(' ') => {
                self.scroll = self.scroll.saturating_add(10).min(max);
            }
            KeyCode::PageUp => {
                self.scroll = self.scroll.saturating_sub(10);
            }
            _ => return false,
        }
        true
    }
}

/// One sixel image this frame wants on screen: the cell rect it covers and the payload
/// encoded for exactly that rect. The renderer only RECORDS these (every cell of the
/// rect is left blank-and-skipped in the buffer); [`crate::ui::SixelScreen`] decides
/// after the draw which of them the terminal actually has to be sent.
///
/// `on_top` marks an image that is itself part of an overlay (the info card's cover):
/// it is drawn above the popup it belongs to, so a popup never holds it back.
#[derive(Debug, Clone)]
pub struct SixelPlacement {
    pub rect: ratatui::layout::Rect,
    pub payload: std::sync::Arc<str>,
    pub on_top: bool,
}

pub struct TuiState {
    pub now: NowPlaying,
    /// When `now` was applied: the base `now.elapsed` is extrapolated from, so the
    /// playhead moves between status reads without polling for it.
    pub now_at: Option<Instant>,
    pub queue: Vec<QueueItem>,
    pub selected: usize,
    /// The active main view.
    pub screen: Screen,
    /// The Albums browse screen (the flat A-Z index; the shelves are a row in it).
    pub albums: Browse,
    /// The Artists browse screen: the artist index, then an artist's albums.
    pub artists: Browse,
    /// The Playlists browse screen (server currently exposes only `Starred`).
    pub playlists: Browse,
    /// The Find (library query) screen.
    pub find: Find,
    /// Top visible queue row, derived in render (where the viewport height is
    /// known) via [`scroll_offset`] and persisted here so scroll state survives
    /// across frames. Interior-mutable so the render (which holds `&TuiState`)
    /// can write the freshly computed offset back.
    pub offset: Cell<usize>,
    pub mode: Mode,
    pub input: String,
    /// Every announcement this surface shows, its own and other connections',
    /// newest first (the one shared [`hypodj_client::announce::Board`]).
    pub board: hypodj_client::announce::Board,
    /// The render clock the countdown ticks against: set each frame by the loop
    /// (and by tests), so a frame never reads the wall clock itself.
    pub board_now: std::time::Instant,
    /// When `nl status` was last asked while something counted down.
    pub board_polled: Option<std::time::Instant>,
    /// The last thing that acted was a remove-from-library: `u` restores it rather
    /// than asking the journal (which never holds a file move). Cleared by any
    /// other command.
    pub restore_on_undo: bool,
    /// The announcements THIS dj-gui made (the ids its own announce replies
    /// carried). Plain Enter goes now only on one of these: an announcement from
    /// another connection (an agent's djc or dj-mcp) is answered by Esc (no, open
    /// to anyone) or the typed `:go`, never by an Enter meant for the screen.
    pub own_announcements: HashSet<String>,
    pub status_msg: Option<String>,
    /// Set only when `status_msg` is a plan or daemon reply. Local notices leave it
    /// empty, so the bar does not invent a state for them.
    pub status_state: Option<hypodj_style::State>,
    /// Every part of the reply on the bar. One part for an ordinary banner.
    /// A settled announcement keeps one part per result line.
    pub status_parts: Vec<hypodj_style::Spoken>,
    /// When Space last enqueued the LAST row of a list (`None` anywhere else) -
    /// only ever read to tell a held Space from a deliberate tap once the cursor
    /// can advance no further. See [`ENQUEUE_REPEAT_WINDOW`].
    pub last_enqueue: Option<Instant>,
    pub connected: bool,
    /// The MPD queue version (`playlist:` in `status`) of the currently-held
    /// `queue`. A refresh re-fetches the (expensive) full `playlistinfo` ONLY when
    /// this changes, so the common actions that never touch the queue (fav, volume,
    /// pause, seek) cost two cheap commands instead of a whole-queue round-trip.
    pub queue_version: Option<u64>,
    /// THE one answer to "is this uri starred", for every [`Target`] (`o` on any
    /// screen and `O`). Each row the daemon sends carries its star as of the moment it
    /// was READ (`X-Starred` on a queue row, a browse row, a Find hit, `currentsong`),
    /// and those copies age differently: starring changes no queue version, so a
    /// queue row would keep the old mark while `currentsong` already had the new one,
    /// and the two menus disagreed about the same song. So every observation is
    /// folded in here as it lands (the latest word wins), a CONFIRMED star or unstar
    /// overrides it the moment the daemon says OK, and the rows' own flags are only
    /// the fallback for a uri this map has never heard of.
    pub starred: HashMap<String, bool>,
    /// The daemon's `X-StarVersion` as of the last status read: it moves on every
    /// confirmed star write from ANY client, which is what tells this surface to
    /// re-read the queue rows whose marks just went stale. `None` from an older daemon.
    pub star_version: Option<u64>,
    /// Decoded cover art for the current track, cached by its uri (fetched on a
    /// dedicated connection when the track changes). `None` for a stream, missing
    /// art, or a fetch/decode failure - the art panel then shows a placeholder.
    pub art: Option<crate::art::AlbumArt>,
    /// The album the held `art` was fetched for (album name, then album artist), set
    /// when a cover is ADOPTED (album uri, else album name; then artist). The deck draws the cover only while this names the
    /// album on screen: a skip into another album whose fetch has not landed (or never
    /// will, the server being gone) shows the neutral swatch, never the last album's
    /// cover under the new title. Within one album the cover is held, so a track
    /// change inside it never blinks.
    pub art_album: Option<(Option<String>, Option<String>)>,
    /// Set by the first F1-F6 press, so the "Tab replaces the F-keys" note is said
    /// once per session.
    pub fkey_hinted: bool,
    /// The plans the daemon holds, from the last snapshot. The deck says each one
    /// that `status` does not already say (the sleep / wind-down / wake features).
    pub held_plans: Vec<hypodj_client::model::HeldPlan>,
    /// The active cursor saved when `/` is pressed, so Esc can restore it after a
    /// non-destructive jump-to-match search.
    pub search_origin: usize,
    /// The last ACCEPTED search query (set on Enter, cleared on a new `/` and on a
    /// screen change). Drives `n`/`N` repeat jumps and the standing substring
    /// highlight while in Normal mode; empty means no standing search.
    pub last_search: String,
    /// The daemon's `meaning` answer for the `/` query it echoes (the raw query as
    /// typed). Read only while that query is the live input or the standing search,
    /// so a stale answer can never colour another query's rows.
    pub meaning: Option<(String, crate::meaning::MeaningHits)>,
    /// True while a `Req::Refresh` is outstanding on the worker (set when one is
    /// sent, cleared when its `Snapshot` lands). Gates wake-driven refreshes so a
    /// wake-storm collapses to one refresh (see [`wake_wants_refresh`]).
    pub refresh_in_flight: bool,
    /// Set when a wake (or a mutation-driven refresh request) is suppressed because a
    /// refresh is already in flight. The outstanding refresh may have read the server
    /// state BEFORE the suppressed change landed, so when its Snapshot (or a Banner
    /// that clears the gate) arrives we re-arm exactly one more refresh to catch up.
    /// Without this a lost wake is not reflected until the 5s safety-net refresh.
    pub refresh_dirty: bool,
    /// The connection epoch, bumped on every worker reconnect. A response tagged
    /// with an older epoch is stale and dropped (see [`resp_is_stale`]).
    pub epoch: u64,
    /// The art-request KEY the art thread was last asked to fetch: `(file uri,
    /// recognized cover url)`. The render thread sends one art request per KEY
    /// change, so a stream gaining a cover (`None` -> `Some(url)`) or a re-identify
    /// swapping the cover on the same uri each fires exactly one fetch, never per
    /// frame (task kmrhj8m).
    pub art_req_key: Option<(String, Option<String>)>,
    /// A failed fetch for [`TuiState::art_req_key`]: when to ask again, and how many
    /// times it has failed. Without it one transient miss (the daemon's remote cover
    /// fetch is bounded at 2.5s against a CDN) stuck for the life of the key, and a
    /// stream's key is its station image, which holds for a whole show: the pane kept
    /// the sigil for hours while every other client, having asked at another moment,
    /// drew the cover.
    pub art_retry: Option<(Instant, u32)>,
    /// The cover for the song the INFO CARD is showing, and the key it was asked for.
    ///
    /// The card owns its own art rather than borrowing the now-playing pane's. An
    /// earlier design previewed a rested row's cover in that pane and swapped its title
    /// to "Preview", which worked but made a piece of global chrome stop meaning "what
    /// is playing" - the cost of a title swap is that you have to read it. Art inside
    /// the card has no such ambiguity: the card is already about one song and says which.
    ///
    /// The key is held separately so a reply for a card that has since closed, or moved
    /// to another row, is dropped rather than drawn (the `Inbound::Art` staleness
    /// discipline).
    pub card_art: Option<crate::art::AlbumArt>,
    pub card_art_key: Option<String>,
    /// Albums grid covers, `album/<id>` -> the decoded grid thumbnail, or `None` once
    /// the fetch answered that there is none (the cell then keeps its sigil and is not
    /// asked again). Absent = never asked.
    pub grid_art: std::collections::HashMap<String, Option<crate::art::AlbumArt>>,
    /// Uris asked of the grid worker and not yet answered, so a cell is asked once.
    pub grid_pending: std::collections::HashSet<String>,
    /// The album uris the last grid frame showed, in draw order: what the main loop
    /// asks covers for. Written by the renderer, which alone knows what is visible.
    pub grid_visible: RefCell<Vec<String>>,
    /// The ambient-visualizer clock, in seconds. The render loop advances this by
    /// the wall-clock frame delta ONLY while playback is `play` (so it freezes when
    /// paused/stopped) and writes it here before each draw; the idle bottom-bar wave
    /// reads it as its animation phase. Pure display state - no key/logic meaning.
    pub anim_secs: f64,
    /// Free-running animation clock, advanced EVERY frame regardless of play state
    /// (unlike `anim_secs`, which freezes when paused). Drives the DJ "thinking..."
    /// spinner so it keeps rotating while a CC call is in flight even on a paused
    /// or stopped deck. Pure display state - no key/logic meaning.
    pub spin_secs: f64,
    /// The DJ View "ask>" input line (the NL query being typed on Screen::Dj).
    pub dj_input: String,
    /// NL translator pin (env `HYPODJ_NL_TRANSLATOR`; default Auto). Shared with
    /// the CLI so a probe can force rules on every surface.
    pub nl_translator: NlTranslatorPin,
    /// The DJ View scrollback: coarse CC progress + result lines, newest at the
    /// bottom. Bounded so a long session never grows without limit.
    pub dj_log: Vec<DjEntry>,
    /// The current CC phase line (e.g. "thinking..."), shown next to a spinner while
    /// a call is in flight; `None` when idle.
    pub dj_phase: Option<String>,
    /// Whether the REAL post-gain level wave is live this frame (the viz socket is
    /// connected and a frame has landed). `false` => the render draws the decorative
    /// fallback wave. Set by the render loop from the viz worker's slot.
    pub viz_active: bool,
    /// The smoothed normalized level A in `[0, 1]` (the ballistics envelope output),
    /// persisted across frames so the one-pole attack/release integrates over time.
    pub viz_env: f32,
    /// Whether the daemon reports audio is playing (from the latest viz frame); gates
    /// the level wave between the live field and the resting hairline.
    pub viz_playing: bool,
    /// The open row CONTEXT MENU, if any. An OVERLAY like `help_open`, never a fifth
    /// [`Mode`]: `Mode` is the text-routing discriminant (a typed buffer plus a caret)
    /// and the menu has neither, so a variant there would force a dead arm into every
    /// `match self.mode`. Intercepted at the very top of `key_normal` (above the help
    /// intercept, which `open_menu` closes), so while it is open it is a true modal and
    /// its rows can never describe a row the cursor has since left.
    pub menu: Option<Menu>,
    /// Whether the `?` help overlay is open. Normal-mode-only modal: while open, only
    /// `?`/Esc/q resolve (toggle-close), everything else is swallowed.
    pub help_open: bool,
    /// The help overlay's vertical scroll offset (rows). Nonzero only when the overlay
    /// is taller than the terminal; nav keys scroll it and the renderer clamps it to the
    /// real max so a short terminal can still reach every binding. Reset when help opens.
    pub help: ScrollBox,
    /// The daemon's `heard` read-back, one entry per rendered line, or empty when the
    /// overlay has never been asked for. THE TAPE'S ONLY WINDOW in this process: `mark`
    /// keeps audio, and the segment outlives by weeks the one-line banner that announced
    /// it, so the read-back needs a surface with more than one row. Rendered daemon-side
    /// (it joins ledger text to the audio actually on disk), so these are printed
    /// verbatim and in order and this process interprets nothing.
    pub heard_lines: Vec<String>,
    /// Whether the heard/tape overlay is open. A normal-mode modal in the exact shape of
    /// [`Self::help_open`]: `t`/Esc/q close it, j/k/PgUp/PgDn scroll, everything else is
    /// swallowed. Modal rather than a transient banner because reading a ledger takes
    /// longer than the next keypress.
    pub heard_open: bool,
    /// The overlay's vertical scroll offset (rows), clamped by the renderer against the
    /// real content so a short terminal can still reach the last row. Reset on open.
    pub heard: ScrollBox,
    /// The info card's rows, or `None` when it is closed. An OVERLAY FIELD and never a
    /// fifth [`Mode`] - the same call this file already made for the context menu, and
    /// for the same reason: mutual exclusion between overlays holds by construction
    /// through [`Self::take_screen`], while a Mode variant would need every dispatch arm
    /// to remember it exists.
    ///
    /// Pre-rendered `(label, value)` rows rather than a Song, because the card's job is
    /// to display whatever pairs the daemon actually sent - a field the daemon does not
    /// know is simply a row that is not there, with no `Option` to thread per field.
    pub card: Option<Vec<(String, String)>>,
    /// The card's scroll, in the shape help and heard now share.
    pub card_scroll: ScrollBox,
    /// The uri the open card is ABOUT, when it was opened on a row whose detail had to
    /// be fetched. Load-bearing for staleness: an `info` reply is adopted only while
    /// this still matches, so a card closed or moved off before the answer arrives
    /// simply discards it. `None` for a card rendered entirely from local row data.
    pub card_uri: Option<String>,
    /// The enrichment rows, held SEPARATELY from `card` so the two replies can land in
    /// either order.
    ///
    /// They arrive on different sockets, and the enrichment is often the FASTER of the
    /// two - `info more` resolves a mirrored song from local disk while `info` does a
    /// live lookup. Appending into `card` therefore lost the enrichment whenever it won
    /// the race, because the base reply then replaced the whole vector. Keeping them
    /// apart and concatenating at render makes order irrelevant.
    pub card_more: Vec<(String, String)>,
    /// Which read-back [`Self::heard_lines`] currently holds, which decides the
    /// overlay's title and the letter that closes it.
    pub panel: Panel,
    /// The Egress page's digit targets: (path id, on now), in row order.
    pub egress_targets: Vec<(String, bool)>,
    /// The enable echo on screen, waiting for `y`: (path id, the DJ ask to retry).
    pub egress_ask: Option<(String, Option<String>)>,
    /// Paths a DJ View ask already asked about this run (asked once, never again).
    pub egress_asked: std::collections::HashSet<String>,
    /// The consent file this front reads and writes (the environment's; a test
    /// points it at a throwaway one).
    pub egress_gk: hypodj_setup::egress::Gatekeeper,
    /// A pinned timestamp for what this front writes (tests); `None` is the clock.
    pub egress_now: Option<String>,
    /// In the Arcs panel: what `arc play` takes for the row keyed `1`..=`9` (a saved
    /// arc's name, or a recent session's number), in key order.
    pub arc_targets: Vec<String>,
    /// The retraction currently on offer, already rendered by the SHARED badge
    /// formatter from the daemon's own `PlanOutcome::render()` and its own live
    /// undoability - so nothing an agent said reaches a character of it, and the
    /// footer never offers an undo the daemon would refuse. `None` when there is
    /// nothing to retract (or the daemon is too old to keep a journal).
    pub undo_offer: Option<String>,
    /// The detected terminal background (OSC 11 at startup / on resize), seeded to the
    /// guaranteed dark default so the visual system always has a bg to contrast against.
    pub term_bg: crate::album_color::TermBg,
    /// The detected inline-image protocol; `None` => the album sigil is drawn in the
    /// album-art slot's image-less path.
    pub image_protocol: crate::album_color::ImageProtocol,

    /// Cell size in pixels, set only when the terminal both ADVERTISED sixel and
    /// reported a usable pixel geometry.
    ///
    /// `None` is the default and the fallback, so every terminal that does not answer,
    /// answers without parameter 4, or reports a zero-sized cell keeps the sextant
    /// renderer without any special casing. It is also why the existing TestBackend
    /// tests still exercise the cell path unchanged.

    /// Whether the terminal ANSWERED that it can draw sixel.
    ///
    /// Kept apart from [`sixel_cell_px`] because only the geometry is racy: a
    /// freshly mapped window answers DA1 at once but can take 20 to 100 ms to
    /// publish a pixel size. Storing only the combined answer meant a startup
    /// inside that window disabled images for the whole session.
    pub sixel_supported: bool,
    pub sixel_cell_px: Option<(u16, u16)>,
    /// Whether an overlay (menu, help, heard, card) is drawn on THIS frame.
    /// Images under it are held back rather than sent over the popup; see
    /// [`crate::ui::SixelScreen`].
    pub sixel_covered: Cell<bool>,
    /// Where THIS frame put the text caret, if it shows one (the DJ input, the command
    /// line). Set by the renderer; read by the frame writer so the caret is revealed
    /// once, at its place, after every cell and image is written.
    pub caret: Cell<Option<(u16, u16)>>,
    /// The images this frame placed, in draw order. Filled by the renderer, drained by
    /// the event loop after the draw. This is the ONE image path: the deck cover, the
    /// album grid and the info card all record here, and nothing writes a sixel payload
    /// into the ratatui buffer.
    ///
    /// Why not the buffer: ratatui sizes a cell by the display width of its symbol, and
    /// a payload is thousands of printable bytes wide, so the diff treats every cell
    /// after it as invalidated and re-sends it on EVERY frame - measured: 357 of the
    /// 400 cells of an identical 40x10 frame. A second image anywhere after the first
    /// was therefore re-sent twenty times a second, which is why only one in-buffer
    /// image could ever exist.
    pub sixel_frame: RefCell<Vec<SixelPlacement>>,
    /// Whether the terminal advertises truecolor (else colors quantize to xterm-256).
    pub truecolor: bool,
    /// The cached album sigil, rebuilt only when the album identity changes (static -
    /// never regenerated per frame).
    pub sigil: Option<crate::sigil::Sigil>,
    /// The one unasked support mention is on the status line. Set only by
    /// [`crate::support::SupportUi`] (which retires it on disk the moment it shows);
    /// any key clears it, and `f` / `s` while it shows are its own two actions.
    pub mention: bool,
    /// The person said they support HypoDJ (honour system), as the support file says.
    /// Decides which Support page variant opens.
    pub supporter: bool,
    /// The feedback text on show in the [`Panel::Feedback`] panel, the exact text the
    /// hand-off would carry.
    pub draft: Option<String>,
    /// The `:` line is collecting a feedback draft (no `$EDITOR`), not a command.
    pub feedback_line: bool,
}

/// Either hand-off link had to cut `text` to fit, so `c` may copy it in full.
fn draft_is_cut(text: &str) -> bool {
    use hypodj_client::feedback::{is_cut, issue_url, mailto_url};
    is_cut(&mailto_url(text), text) || is_cut(&issue_url(text), text)
}

/// Perceptual floor / ceiling (dBFS) for the level normalize. Below the floor is
/// the resting hairline; the loudest music tops out at the ceiling.
pub const VIZ_FLOOR_DB: f32 = -54.0;
pub const VIZ_CEIL_DB: f32 = -6.0;

/// Normalize an audible post-gain level (dBFS) into `[0, 1]` in the perceptual dB
/// domain, with a gentle gamma expand of the quiet range so verses do not flatline.
/// Pure and testable.
pub fn normalize_level(post_gain_db: f32) -> f32 {
    let a = ((post_gain_db - VIZ_FLOOR_DB) / (VIZ_CEIL_DB - VIZ_FLOOR_DB)).clamp(0.0, 1.0);
    a.powf(0.8)
}

/// One asymmetric one-pole envelope step on the normalized level, computed at
/// render `dt` (seconds): quick attack (~60 ms) so a swell feels causal, slow
/// release (~350 ms) so it falls like a needle with gravity and never snaps. A fade
/// (falling target) rides the release tau, so the field settles with the audible
/// sound. Pure and testable (deterministic in `dt`, no wall clock).
pub fn envelope_step(prev: f32, target: f32, dt: f32) -> f32 {
    let tau = if target >= prev { 0.060 } else { 0.350 };
    // alpha = 1 - exp(-dt/tau); guard a zero/negative dt.
    let alpha = if dt <= 0.0 { 0.0 } else { 1.0 - (-dt / tau).exp() };
    prev + (target - prev) * alpha.clamp(0.0, 1.0)
}

impl Default for TuiState {
    fn default() -> Self {
        TuiState {
            now: NowPlaying::default(),
            now_at: None,
            queue: Vec::new(),
            selected: 0,
            screen: Screen::Queue,
            albums: Browse::new("albums/all", "Albums"),
            artists: Browse::new("artists", "Artists"),
            playlists: Browse::new("", "Playlists"),
            find: Find::default(),
            offset: Cell::new(0),
            mode: Mode::Normal,
            input: String::new(),
            board: hypodj_client::announce::Board::default(),
            board_now: std::time::Instant::now(),
            board_polled: None,
            restore_on_undo: false,
            own_announcements: HashSet::new(),
            status_msg: None,
            status_state: None,
            status_parts: Vec::new(),
            last_enqueue: None,
            connected: true,
            queue_version: None,
            starred: HashMap::new(),
            star_version: None,
            art: None,
            search_origin: 0,
            last_search: String::new(),
            meaning: None,
            refresh_in_flight: false,
            refresh_dirty: false,
            epoch: 0,
            art_req_key: None,
            art_retry: None,
            art_album: None,
            fkey_hinted: false,
            held_plans: Vec::new(),
            card_art: None,
            grid_art: std::collections::HashMap::new(),
            grid_pending: std::collections::HashSet::new(),
            grid_visible: RefCell::new(Vec::new()),
            card_art_key: None,
            anim_secs: 0.0,
            spin_secs: 0.0,
            dj_input: String::new(),
            nl_translator: NlTranslatorPin::Auto,
            dj_log: Vec::new(),
            dj_phase: None,
            viz_active: false,
            viz_env: 0.0,
            viz_playing: false,
            menu: None,
            help_open: false,
            help: ScrollBox::default(),
            heard_lines: Vec::new(),
            heard_open: false,
            heard: ScrollBox::default(),
            card: None,
            card_scroll: ScrollBox::default(),
            card_uri: None,
            card_more: Vec::new(),
            panel: Panel::Marks,
            egress_targets: Vec::new(),
            egress_ask: None,
            egress_asked: std::collections::HashSet::new(),
            egress_gk: hypodj_setup::egress::Gatekeeper::from_env(),
            egress_now: None,
            arc_targets: Vec::new(),
            undo_offer: None,
            term_bg: crate::album_color::TermBg::dark_default(),
            image_protocol: crate::album_color::ImageProtocol::None,
            sixel_supported: false,
            sixel_cell_px: None,
            sixel_covered: Cell::new(false),
            caret: Cell::new(None),
            sixel_frame: RefCell::new(Vec::new()),
            truecolor: false,
            sigil: None,
            mention: false,
            supporter: false,
            draft: None,
            feedback_line: false,
        }
    }
}

impl TuiState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Apply a fresh (now-playing, queue) snapshot. Clamps `selected` down when the
    /// queue shrinks so it never dangles past the end.
    pub fn apply_snapshot(&mut self, now: NowPlaying, queue: Vec<QueueItem>) {
        self.apply_now(now);
        for it in &queue {
            if let Some(u) = it.uri.as_deref().filter(|u| u.starts_with("song/")) {
                let on = it.details.iter().any(|(k, _)| k == "X-Starred");
                self.starred.insert(u.to_string(), on);
            }
        }
        // `currentsong` is read in the same frame as the rows and is never staler.
        self.learn_now_starred();
        self.queue = queue;
        if self.queue.is_empty() {
            self.selected = 0;
        } else if self.selected >= self.queue.len() {
            self.selected = self.queue.len() - 1;
        }
        self.snap_cursors();
    }

    /// Update only the now-playing card, leaving the queue (and cursor) untouched.
    /// Used by the fast refresh path when the queue version is unchanged.
    pub fn apply_now(&mut self, now: NowPlaying) {
        self.now = now;
        self.learn_now_starred();
        self.now_at = Some(Instant::now());
        self.snap_cursors();
    }

    /// `currentsong`'s heart, folded into [`Self::starred`]. Library songs only: a
    /// stream's heart is about its recognized match, which is a different uri.
    fn learn_now_starred(&mut self) {
        if let Some(f) = self.now.file.as_deref().filter(|f| f.starts_with("song/")) {
            self.starred.insert(f.to_string(), self.now.starred);
        }
    }

    /// Fold fresh song rows (a browse listing, Find hits) into [`Self::starred`].
    pub fn learn_starred<'a>(&mut self, rows: impl IntoIterator<Item = (&'a str, bool)>) {
        for (uri, on) in rows {
            if uri.starts_with("song/") {
                self.starred.insert(uri.to_string(), on);
            }
        }
    }

    /// Is `uri` starred, by the one truth; `seen` is the row's own (possibly stale)
    /// mark, used only for a uri nothing has told this surface about.
    pub fn is_starred(&self, uri: Option<&str>, seen: bool) -> bool {
        uri.and_then(|u| self.starred.get(u).copied()).unwrap_or(seen)
    }

    /// The playhead as of `at`: the reported `elapsed` plus the time since it was
    /// read, advancing only while playing and never past the track's duration. A
    /// scrub or pause refreshes the snapshot, which rebases it.
    pub fn live_elapsed(&self, at: Instant) -> Option<f64> {
        let base = self.now.elapsed?;
        let moved = match (self.now.state.as_deref(), self.now_at) {
            (Some("play"), Some(t)) => at.saturating_duration_since(t).as_secs_f64(),
            _ => 0.0,
        };
        let e = base + moved;
        Some(match self.now.duration {
            Some(d) => e.min(d),
            None => e,
        })
    }

    /// Fold announcement records into the board. `own` when they answer this
    /// surface's own request. On the DJ (chat) screen a new announcement and each
    /// settle are also written into the scrollback, so the conversation keeps them.
    /// A remove-from-library that acted arms `u` to restore it.
    pub fn absorb_announcements(&mut self, recs: Vec<hypodj_client::announce::Announcement>, own: bool, full: bool) {
        let now = self.board_now;
        let before: Vec<(String, bool)> =
            self.board.items().iter().map(|s| (s.a.id.clone(), s.a.is_live())).collect();
        let was = |id: &str| before.iter().find(|(i, _)| i == id).map(|(_, live)| *live);
        let mut said: Vec<String> = Vec::new();
        for a in &recs {
            if own && a.is_live() {
                self.own_announcements.insert(a.id.clone());
            }
            match was(&a.id) {
                None if a.is_live() => said.push(format!("announced: {}", a.countdown_line())),
                Some(true) | None if a.is_terminal() && (own || was(&a.id).is_some()) => {
                    said.push(a.state_line());
                    // Only this dj-gui's own remove arms `u`: another connection's
                    // remove is theirs to restore.
                    if a.state == "acted"
                        && a.kind == "library"
                        && a.say.starts_with("remove ")
                        && self.own_announcements.contains(&a.id)
                    {
                        self.restore_on_undo = true;
                    }
                }
                _ => {}
            }
        }
        if full {
            self.board.sync(recs, now);
        } else {
            self.board.absorb(recs, now, own);
        }
        if self.screen == Screen::Dj {
            for l in said {
                self.push_dj_log(l);
            }
        }
    }

    /// Whether the newest live announcement is one this dj-gui made.
    pub fn newest_live_is_own(&self) -> bool {
        self.board.newest_live().is_some_and(|s| self.own_announcements.contains(&s.a.id))
    }

    /// The newest live announcement takes Esc (say no, whoever made it: cancel is
    /// open to any client) whenever no overlay owns the key. Enter goes now only
    /// when that announcement is this dj-gui's own and no input line is being
    /// typed; with another connection's announcement live, Enter keeps doing what
    /// the screen does (play the row, open the album), and `:go` is the explicit
    /// answer. The strip is not an overlay: it never takes the screen.
    fn key_announcement(&mut self, key: KeyEvent) -> Option<Intent> {
        if !key.modifiers.is_empty() {
            return None;
        }
        let id = self.board.newest_live()?.a.id.clone();
        let typing = (self.screen == Screen::Dj && !self.dj_input.is_empty())
            || (self.screen == Screen::Find && self.find.focus == Focus::Query);
        match key.code {
            KeyCode::Esc => Some(Intent::CancelAnnouncement(id)),
            KeyCode::Enter if !typing && self.own_announcements.contains(&id) => Some(Intent::Go(id)),
            _ => None,
        }
    }

    /// Connection dropped. The announcements live on in the daemon; the board is
    /// refilled from `nl status` once the socket is back. Fall back to Normal and
    /// show the reconnect banner.
    pub fn mark_disconnected(&mut self) {
        self.connected = false;
        self.board.clear();
        self.mode = Mode::Normal;
        // A draft line open on the dead socket ends with it, or the next `:` would
        // still read as `feedback> ` and turn a command into a draft.
        self.feedback_line = false;
        // A refresh outstanding on the dead socket will never land a Snapshot (a
        // Disconnected arrives instead); clear the gate so a post-reconnect wake can
        // drive a fresh refresh.
        self.refresh_in_flight = false;
        // The command worker pushes a catch-up Snapshot on reconnect, so a suppressed
        // wake from the dead socket needs no re-arm; drop the dirty bit.
        self.refresh_dirty = false;
        // Force a full queue re-fetch on reconnect: the queue may have changed while
        // we were away, and the fresh socket's version numbering may differ.
        self.queue_version = None;
        // Browse caches were fetched on the dead socket; drop them so a reconnect
        // re-fetches on the next screen visit.
        self.albums.loaded = false;
        self.playlists.loaded = false;
        self.find.drill.loaded = false;
        // A query outstanding on the dead socket will never land, so the spinner
        // would turn forever. Fall back to Done and KEEP the hits: they are a
        // truthful snapshot of a question the user asked, and re-running is one
        // Enter away.
        if matches!(self.find.phase, crate::find::Phase::Loading(_)) {
            self.find.phase = crate::find::Phase::Done;
        }
        self.find.drill_loading = false;
        self.set_status("connection lost - reconnecting...".to_string());
    }

    /// Reconnected on a fresh socket. Announcements made before the drop are
    /// still the daemon's; the loop reads them back with `nl status`.
    pub fn mark_connected(&mut self) {
        self.connected = true;
        self.set_status("reconnected".to_string());
    }

    /// Park the daemon's `heard` read-back and open the overlay on it.
    ///
    /// Called when the reply LANDS, so the panel is never painted around an answer that
    /// has not arrived. An empty reply cannot open it: the daemon always renders at
    /// least a coverage line or a reason, so nothing at all means an older daemon, and
    /// the worker turns that into a sentence on the bar rather than an empty box.
    /// Close every normal-mode overlay, so the caller can take the screen alone.
    ///
    /// The ONE place the "at most one overlay is live" invariant is enforced. It exists
    /// because the pairwise version of this rule kept being incomplete: `open_menu`
    /// closed help, then the heard panel arrived and closed the menu, and a popup
    /// landing over help or over the panel stranded them - a full-frame overlay
    /// drawn with every key dead. Each new overlay multiplied the pairs someone had
    /// to remember. (The announcement strip is not an overlay: it never takes the
    /// screen, and its Esc and Enter sit below every overlay's own.)
    ///
    /// So openers call this and then set their own flag, and the invariant holds by
    /// construction for an overlay nobody has written yet.
    fn take_screen(&mut self) {
        self.menu = None;
        self.help_open = false;
        self.help.reset();
        self.heard_open = false;
        self.heard.reset();
        self.card = None;
        self.card_scroll.reset();
        self.draft = None;
        self.card_uri = None;
        self.card_more.clear();
        self.card_art = None;
        self.card_art_key = None;
    }

    /// Open the info card on the given rows. Empty rows are refused rather than opening
    /// an empty box, matching `open_heard` - an overlay with nothing in it reads as a
    /// bug, not as an answer.
    pub fn open_card(&mut self, rows: Vec<(String, String)>) {
        if rows.is_empty() {
            return;
        }
        self.take_screen();
        self.card = Some(rows);
        self.card_scroll.reset();
        // A fresh card never inherits the previous row's enrichment or cover.
        self.card_more.clear();
        self.card_art = None;
        self.card_art_key = None;
    }

    /// The label/value rows for the info card, built from the selected queue row.
    ///
    /// Returns empty for anything with nothing to say (a stream, an out-of-range
    /// selection), which `open_card` turns into "do not open" rather than an empty box.
    ///
    /// LABELS ARE MAPPED, values are not. The wire keys are MPD-shaped (`X-Rating`,
    /// `X-LastPlayed`) and a card is read by a person, so the mapping happens here at
    /// the display edge. A key with no mapping is skipped rather than shown raw: an
    /// unmapped pair is one the daemon added and this list has not caught up with, and
    /// showing `X-Foo` to a user is worse than showing nothing.
    #[cfg(test)]
    pub(crate) fn card_rows_for_selection_for_test(&self) -> Vec<(String, String)> {
        self.card_rows_for_selection()
    }

    fn card_rows_for_selection(&self) -> Vec<(String, String)> {
        let Some(item) = self.queue.get(self.selected) else { return Vec::new() };
        // Only the QUEUE holds per-row pairs; a browse or Find row was never sent them,
        // so an empty answer here is the caller's signal to ask the daemon instead.
        if self.screen != Screen::Queue {
            return Vec::new();
        }
        let mut rows = vec![("title".to_string(), item.title.clone())];
        if let Some(a) = &item.artist {
            rows.push(("artist".to_string(), a.clone()));
        }
        // ONE mapping for both card sources: a locally-built card and a fetched one
        // cannot label or format the same fact differently.
        rows.extend(mapped_detail_rows(&item.details));
        rows
    }

    pub fn open_heard(&mut self, lines: Vec<String>) {
        self.open_panel(Panel::Marks, lines);
    }

    /// The undo ring, in the same overlay under its own title. Opened by `U`.
    pub fn open_journal(&mut self, lines: Vec<String>) {
        self.open_panel(Panel::Journal, lines);
    }

    /// The newest entry's reason, in the same overlay under its own title. Opened by `w`.
    pub fn open_why(&mut self, lines: Vec<String>) {
        self.open_panel(Panel::Why, lines);
    }

    /// The arcs picker: `rows` are (play target, daemon line), keyed `1`..=`9` in
    /// order; `notes` are the daemon's lines with no row behind them ("no saved arcs
    /// yet"). Opened by `a`.
    pub fn open_arcs(&mut self, rows: Vec<(String, String)>, notes: Vec<String>) {
        let mut lines = Vec::new();
        let mut targets = Vec::new();
        for (target, line) in rows {
            if targets.len() < 9 {
                targets.push(target);
                lines.push(format!("{}  {line}", targets.len()));
            } else {
                lines.push(format!("   {line}"));
            }
        }
        lines.extend(notes);
        if !targets.is_empty() {
            lines.push(String::new());
            lines.push("press 1-9 to replay that arc (skipped tracks stay out; u takes it back)".to_string());
        }
        self.open_panel(Panel::Arcs, lines);
        self.arc_targets = targets;
    }

    /// The Support page, in the variant for this person. Opened by `S`.
    pub fn open_support(&mut self) {
        use hypodj_client::support::copy::gui;
        let row = |k: &str, what: &str, how: &str| format!("  {k}  {what:<28}  {how}");
        let mut lines: Vec<String> = Vec::new();
        if self.supporter {
            lines.push(gui::SUPPORTER_INTRO.to_string());
            lines.push(String::new());
            lines.push(row("f", gui::FEEDBACK, gui::OPENS_DRAFT));
            lines.push(row(" ", gui::PORTAL, gui::PORTAL_WHERE));
            lines.push(row("d", gui::FORGET, ""));
        } else {
            lines.extend(gui::PAGE_INTRO.lines().map(str::to_string));
            lines.push(String::new());
            lines.push(row("o", gui::PAY_ONCE, gui::OPENS_BROWSER));
            lines.push(row("m", gui::MONTHLY, gui::OPENS_BROWSER));
            lines.push(row("f", gui::FEEDBACK, gui::OPENS_DRAFT));
            lines.push(row("d", gui::I_SUPPORT, ""));
            lines.push(String::new());
            lines.push(gui::VENDOR_NOTE.to_string());
        }
        self.open_panel(Panel::Support, lines);
    }

    /// Show the finished feedback text for the hand-off choice. The panel holds the
    /// whole text the URL would carry, so nothing leaves that was not on screen.
    pub fn open_draft(&mut self, text: String) {
        let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
        lines.push(String::new());
        lines.push(hypodj_client::support::copy::SEND_CHOOSER.to_string());
        if draft_is_cut(&text) {
            lines.push(hypodj_client::support::copy::COPY_CHOOSER.to_string());
        }
        self.open_panel(Panel::Feedback, lines);
        self.draft = Some(text);
    }

    /// No `$EDITOR`: the input line becomes the draft's text area.
    pub fn open_feedback_line(&mut self) {
        self.take_screen();
        self.mode = Mode::Command;
        self.input.clear();
        self.feedback_line = true;
    }

    /// A text input has focus: the `:` / `/` line, the DJ ask line, or
    /// the Find query. The one mention never appears over typing.
    pub fn input_focused(&self) -> bool {
        self.mode != Mode::Normal
            || self.screen == Screen::Dj
            || (self.screen == Screen::Find && self.find.focus == Focus::Query)
    }

    fn open_panel(&mut self, panel: Panel, lines: Vec<String>) {
        if lines.is_empty() {
            return;
        }
        self.take_screen();
        self.panel = panel;
        self.heard_lines = lines;
        self.heard_open = true;
        self.heard.reset();
    }

    /// The identity of what the deck names right now, the key [`TuiState::art_album`]
    /// is compared against. An album uri is the album on its own (a compilation's
    /// per-track artist must not drop its cover); a bare album name is ambiguous, so
    /// it is paired with the artist; an item with no album identity at all (a stream)
    /// is keyed by what its cover was fetched for - the uri and the cover id - so two
    /// streams never share a cover. Nothing playing is `(None, None)`, which never
    /// matches.
    pub fn album_identity(&self) -> (Option<String>, Option<String>) {
        // A raw stream's cover is fetched per (uri, cover) - `art_want` - not per
        // album, so it must be OWNED by that same key. Keying it by the recognized
        // album instead dropped the cover on every identified track whose stream
        // cover url did not change (NTS serves the show image for the whole show):
        // no refetch fires, the held art's album no longer matches, the pane fell
        // back to the sigil.
        if let Some(f) = self.now.file.as_ref().filter(|f| !f.starts_with("song/")) {
            return (None, Some(format!("fetch:{f}\u{1f}{}", self.now.cover.as_deref().unwrap_or(""))));
        }
        if let Some(u) = &self.now.album_uri {
            return (Some(u.clone()), None);
        }
        if let Some(a) = &self.now.album {
            return (Some(a.clone()), self.now.artist.clone());
        }
        match &self.now.file {
            Some(f) => (None, Some(format!("fetch:{f}\u{1f}{}", self.now.cover.as_deref().unwrap_or("")))),
            None => (None, None),
        }
    }

    /// The cover to draw for what is playing, or `None` for the neutral swatch: the
    /// held art only while it belongs to the item on screen. What is drawn belongs to
    /// what is named.
    pub fn art_for_now(&self) -> Option<&crate::art::AlbumArt> {
        let art = self.art.as_ref()?;
        let id = self.album_identity();
        match &self.art_album {
            Some(held) if id != (None, None) && *held == id => Some(art),
            _ => None,
        }
    }

    /// Map a key to an Intent (or pure state change). The dispatch is per-mode.
    pub fn handle_key(&mut self, key: KeyEvent) -> Option<Intent> {
        // Any keypress dismisses a stale banner; the action below may set a new one.
        self.clear_status();
        // The one support mention: any key retires it (already written on show) AND
        // does its normal job. Only `f` and `s`, while it shows on a plain Normal
        // screen, are its own: tell me, support it.
        if std::mem::take(&mut self.mention)
            && self.mode == Mode::Normal
            && self.menu.is_none()
            && !self.help_open
            && !self.heard_open
            && self.card.is_none()
            && key.modifiers.is_empty()
        {
            match key.code {
                KeyCode::Char('f') => return Some(Intent::Feedback),
                KeyCode::Char('s') => {
                    self.open_support();
                    return None;
                }
                _ => {}
            }
        }
        let fkey = self.mode == Mode::Normal && matches!(key.code, KeyCode::F(1..=6));
        let out = match self.mode {
            Mode::Normal => self.key_normal(key),
            Mode::Command => self.key_command(key),
            Mode::Search => self.key_search(key),
        };
        // The F-keys are the old view names, kept for one release. The first press
        // says once what replaces them; every later press is silent.
        if fkey && !self.fkey_hinted && self.status_msg.is_none() {
            self.fkey_hinted = true;
            self.set_status("Tab or 1-6 switch views now; F1-F6 retire next release");
        }
        out
    }

    fn key_normal(&mut self, key: KeyEvent) -> Option<Intent> {
        // The row context menu is the OUTERMOST modal - above the help intercept, and
        // `open_menu` closes help, so the two are mutually exclusive by construction.
        // It must be first because it is a SNAPSHOT of one row: letting a nav key
        // through would move the cursor out from under rows that still describe the old
        // one, and letting `>`/`p` through would act on something the popup does not
        // even name.
        if self.menu.is_some() {
            return self.key_menu(key);
        }
        // The help overlay is a true modal: while open, ONLY `?`/Esc/q toggle it
        // closed and every other key is swallowed (never leaks to nav/transport).
        if self.help_open {
            // A true modal: `?`/Esc/q close it; j/k/arrows/PgUp/PgDn scroll it (so a
            // short terminal that cannot show the whole table can still reach every
            // binding); everything else is swallowed. The offset is clamped HERE against
            // the max the renderer last measured, so `j` at the bottom is a no-op rather
            // than silently inflating an offset `k` would then have to unwind.
            match key.code {
                KeyCode::Char('?') | KeyCode::Esc | KeyCode::Char('q') => {
                    self.help_open = false;
                    self.help.reset();
                }
                // `?` then `S`: the About group's one entry, reachable from the help.
                KeyCode::Char('S') => {
                    self.help_open = false;
                    self.help.reset();
                    self.open_support();
                }
                // Every other key either scrolls or is swallowed, which is what makes
                // this a true modal.
                code => {
                    self.help.on_key(code);
                }
            }
            return None;
        }
        // The heard/tape overlay is the same true modal, and deliberately the same keys:
        // its own letter, Esc or q close it, j/k/PgUp/PgDn scroll. A ledger takes longer
        // to read than the next keypress, so it must NOT be dismissed by any key the way
        // a one-line banner is.
        if self.heard_open && self.panel == Panel::Feedback {
            return self.key_feedback(key);
        }
        if self.heard_open && self.panel == Panel::Egress {
            if let Some(out) = self.key_egress(key) {
                return out;
            }
        }
        if self.heard_open && self.panel == Panel::Support {
            if let Some(out) = self.key_support(key) {
                return out;
            }
        }
        if self.heard_open {
            // Offsets clamped against the renderer's measured max, same as help.
            match key.code {
                // Its OWN letter closes it, so `t` and `U` each toggle the panel
                // they opened and neither silently closes the other's.
                KeyCode::Char(c) if c == self.panel.close_key() => {
                    self.heard_open = false;
                    self.heard.reset();
                }
                // In the Arcs panel a digit replays its row, and the panel closes so
                // the replay lands on a visible queue.
                KeyCode::Char(c @ '1'..='9') if self.panel == Panel::Arcs => {
                    let i = (c as usize) - ('1' as usize);
                    if let Some(t) = self.arc_targets.get(i) {
                        // A session row's target is the reserved `session <n>` form,
                        // sent as words; a saved name is quoted as one value.
                        let line = match t.strip_prefix("session ") {
                            Some(n) if n.parse::<usize>().is_ok() => format!("arc play session {n}"),
                            _ => format!("arc play {}", hypodj_client::nl::quote_arg(t)),
                        };
                        self.heard_open = false;
                        self.heard.reset();
                        return Some(Intent::Command(line));
                    }
                }
                KeyCode::Esc | KeyCode::Char('q') => {
                    self.heard_open = false;
                    self.heard.reset();
                }
                code => {
                    self.heard.on_key(code);
                }
            }
            return None;
        }
        // The info card, the third overlay in the same shape: its own letter, Esc or q
        // close it, everything else scrolls or is swallowed. `i` is a toggle for the same
        // reason `?` is - the key that opened it is the key a hand reaches for to be rid
        // of it.
        if self.card.is_some() {
            match key.code {
                KeyCode::Char('i') | KeyCode::Esc | KeyCode::Char('q') => {
                    self.card = None;
                    self.card_scroll.reset();
                }
                // Help ABOUT the card, drawn over it; closing help returns to the card.
                KeyCode::Char('?') => {
                    self.help_open = true;
                    self.help.reset();
                }
                code => {
                    self.card_scroll.on_key(code);
                }
            }
            return None;
        }
        // A LIVE ANNOUNCEMENT (design section 8): Esc says no to the newest, Enter
        // sends it now. Below every overlay, which keeps its own Esc; above the
        // screens, so the no is never one more key away than it has to be.
        if let Some(intent) = self.key_announcement(key) {
            return Some(intent);
        }
        // The DJ View captures typing into its own "ask>" line (a DJ query is always
        // NL), so nav/verb keys never shadow the input. `1`/`2`/`3` still tab away is
        // NOT wanted here - Esc leaves the pane. Handled before the shared bindings.
        if self.screen == Screen::Dj {
            return self.key_dj(key);
        }
        // Find captures typing into its own `find>` line while the QUERY half has
        // focus, so nav/verb keys never shadow the input. With focus on the RESULTS
        // half it falls straight through to the shared bindings, so every global key
        // behaves exactly as it does on the other screens.
        if self.screen == Screen::Find {
            // Tab is the query/results focus toggle on this view, never the next view,
            // whichever half it just moved focus to.
            let tab = key.code == KeyCode::Tab;
            if let Some(intent) = self.key_find(key) {
                return Some(intent);
            }
            if tab || self.find.focus == Focus::Query {
                return None;
            }
        }
        // Dispatch is DERIVED from the single-source KEYMAP: resolve the key to its
        // Act via `match_key` (which already encodes the readline-first ordering - a
        // Ctrl chord is a `Ctrl` matcher, so a plain `p`/`n`/`s` never shadows
        // `C-p`/`C-n`/`C-s`) and run it through `apply_act`. Because `apply_act` is an
        // EXHAUSTIVE match on `Act`, a new KEYMAP row (help + dispatch) cannot be added
        // without a compiler error until it is handled here, and an Act cannot be
        // removed from dispatch while a row still advertises it - so help and behavior
        // can never drift. Keys with no row (Backspace, a freed `f`) fall through to a
        // safe no-op.
        if let Some(intent) = self.key_grid(key) {
            return intent;
        }
        if let Some(act) = keymap::match_key(key, self.screen) {
            return self.apply_act(act);
        }
        None
    }

    /// What the `?` overlay is about: the info card when one is open (help is drawn
    /// over it), otherwise the current view.
    pub fn help_view(&self) -> keymap::HelpView {
        use keymap::HelpView;
        if self.card.is_some() {
            return HelpView::Info;
        }
        match self.screen {
            Screen::Queue => HelpView::Queue,
            Screen::Albums => HelpView::Albums,
            Screen::Artists => HelpView::Artists,
            Screen::Playlists => HelpView::Lists,
            Screen::Dj => HelpView::Dj,
            Screen::Find => HelpView::Find,
        }
    }

    /// The Albums cover grid's keys. Claimed HERE, before the keymap, because in the
    /// list `h`/`l` and Left/Right mean back/drill and Enter plays - and only the Albums
    /// browse is ever moved, never the queue cursor. In the grid all four directions
    /// move (h/j/k/l like the arrows), Enter opens the album under the cursor, and
    /// Alt+Enter (or Shift+Enter where the terminal reports it) plays it unopened.
    /// Back out of an opened album stays `h` / Left / Esc: that view is a list.
    fn key_grid(&mut self, key: KeyEvent) -> Option<Option<Intent>> {
        // `grid_cols` is 0 whenever the last frame drew the LIST (a small terminal),
        // and then these keys keep their list meaning.
        if self.screen != Screen::Albums
            || !self.albums.is_album_grid()
            || self.albums.grid_cols.get() == 0
        {
            return None;
        }
        // Read from the same table the `?` overlay renders, so the two cannot drift.
        Some(match keymap::grid_action(key)? {
            keymap::GridDo::Step(dx, dy) => {
                let down = self.server_down();
                self.albums.grid_move_active(dx, dy, down);
                None
            }
            keymap::GridDo::Open => self.open_selected(),
            keymap::GridDo::Play => self.enter_action(),
        })
    }

    /// Execute a resolved [`keymap::Act`]. The ONE place a normal-mode binding turns
    /// into an Intent or state change; [`key_normal`] routes every table key here, so
    /// this exhaustive match is the dispatch half of the single-source keymap.
    fn apply_act(&mut self, act: keymap::Act) -> Option<Intent> {
        use keymap::Act;
        match act {
            // Screen switch: main.rs lazily fetches the target view.
            Act::ScreenFind => self.switch_screen(Screen::Find),
            // Section jumps are Find-only: elsewhere they are a deliberate no-op
            // rather than a surprise, since no other screen has kinds to jump between.
            Act::SectionNext => {
                if self.screen == Screen::Find && !self.find.drilling {
                    self.find.jump_section(1);
                }
                None
            }
            Act::SectionPrev => {
                if self.screen == Screen::Find && !self.find.drilling {
                    self.find.jump_section(-1);
                }
                None
            }
            Act::ScreenQueue => self.switch_screen(Screen::Queue),
            Act::ScreenAlbums => self.switch_screen(Screen::Albums),
            Act::ScreenArtists => self.switch_screen(Screen::Artists),
            Act::ScreenPlaylists => self.switch_screen(Screen::Playlists),
            Act::ScreenDj => self.switch_screen(Screen::Dj),
            Act::ViewNext => self.switch_screen(self.screen.cycle(1)),
            Act::ViewPrev => self.switch_screen(self.screen.cycle(-1)),
            Act::Down => {
                self.move_selection(1);
                None
            }
            Act::Up => {
                self.move_selection(-1);
                None
            }
            Act::Top => {
                self.go_top();
                None
            }
            Act::Bottom => {
                self.go_bottom();
                None
            }
            // Shift+P jumps the Queue cursor to the currently-playing song (browse
            // screens have no now-playing row, so it no-ops there).
            Act::JumpCurrent => {
                self.go_current();
                None
            }
            Act::SearchStart => {
                self.last_search.clear();
                self.search_origin = self.active_cursor();
                self.input.clear();
                self.mode = Mode::Search;
                None
            }
            // `n`/`N` repeat the last accepted search over the active list, stepping
            // OFF the current match (origin +/- 1); no standing search -> no-op.
            Act::SearchNext => {
                self.repeat_search(true);
                None
            }
            Act::SearchPrev => {
                self.repeat_search(false);
                None
            }
            Act::CommandLine => {
                self.mode = Mode::Command;
                self.feedback_line = false;
                self.input.clear();
                None
            }
            // Volume is a physical-potentiometer KNOB: each press is one equal-
            // loudness (dB) detent, computed server-side.
            Act::VolumeUp => Some(Intent::Command("knob up".into())),
            Act::VolumeDown => Some(Intent::Command("knob down".into())),
            Act::Pause => Some(Intent::Command("pause".into())),
            Act::ToggleRandom => self.toggle_mode(PlayMode::Random),
            Act::ToggleRepeat => self.toggle_mode(PlayMode::Repeat),
            Act::ToggleSingle => self.toggle_mode(PlayMode::Single),
            Act::ToggleConsume => self.toggle_mode(PlayMode::Consume),
            Act::Next => Some(Intent::Command("next".into())),
            Act::Prev => Some(Intent::Command("previous".into())),
            // Scrub the current track (relative seekcur).
            Act::ScrubFwd => Some(Intent::Command(format!("seekcur +{SCRUB_STEP}"))),
            Act::ScrubBack => Some(Intent::Command(format!("seekcur -{SCRUB_STEP}"))),
            // `r` starts an ENDLESS radio from the selected row (the daemon resolves a
            // bare `radio` from what is playing, so an unseedable screen still has a
            // meaning - but never a silent one; see `radio_selected`).
            Act::Radio | Act::PlaySel | Act::Enqueue if !self.selection_active() => {
                self.set_status("not on disk - the server is unreachable, so only what is held plays");
                None
            }
            Act::Radio => self.radio_selected(),
            // `s` stars the SELECTED row; C-s stars the CURRENT playing track.
            Act::FavSelected => self.favorite_selected(),
            Act::FavCurrent => self.favorite_current(),
            // `t` reads the tape back. `marks` rather than the default view because
            // THIS key exists for the presses and the audio they kept, and a marked row
            // is the only row that can carry a segment. The overlay opens when the reply
            // lands (see `open_heard`), never optimistically: a key that painted an
            // empty panel and then filled it would be claiming an answer it does not
            // have yet.
            Act::Heard => Some(Intent::Command("heard marks".into())),
            // `i` opens the card from what the SELECTED ROW ALREADY CARRIES - no socket,
            // no request, no latency and nothing that can fail. The daemon sent these
            // pairs with the listing; the client was discarding them. Anything needing a
            // fresh server read (a play count that moved since the listing) is a later
            // layer that fills this same card in.
            Act::Info => {
                // LOCAL FIRST. A queue row already carries its pairs from the listing,
                // so the card opens with no socket, no latency and nothing that can
                // fail. Anywhere else - a browse row, a Find hit - the listing never
                // carried that detail, so the daemon is asked. Same card either way.
                let rows = self.card_rows_for_selection();
                if !rows.is_empty() {
                    let uri = self.cursor_target().and_then(|t| t.uri);
                    self.open_card(rows);
                    // The card is up INSTANTLY from local pairs; the enrichment is asked
                    // for separately and appends when it lands. `card_uri` is set so a
                    // reply for a card the user has since closed is dropped.
                    if let Some(u) = uri.filter(|u| u.starts_with("song/")) {
                        self.card_uri = Some(u.clone());
                        return Some(Intent::InfoMore(u));
                    }
                    return None;
                }
                let uri = self.cursor_target().and_then(|t| t.uri)?;
                if !uri.starts_with("song/") {
                    // An album or playlist row is not a song; say so rather than
                    // opening an empty box or silently doing nothing.
                    self.set_status("no details for that row");
                    return None;
                }
                self.take_screen();
                self.card_uri = Some(uri.clone());
                self.card = Some(vec![("".to_string(), "looking it up...".to_string())]);
                Some(Intent::Info(uri))
            }
            // `u` retracts, `U` shows what there is to retract. Both go straight to
            // the daemon: the refusal is the daemon's to make (it checks the world
            // key), and every refusal it makes is loud, so a stale offer answers with
            // a sentence rather than with silence.
            Act::Undo if std::mem::take(&mut self.restore_on_undo) => Some(Intent::Command("restore".into())),
            Act::Undo => Some(Intent::Command("undo".into())),
            Act::Journal => Some(Intent::Command("journal".into())),
            // Read-only: the daemon's witnessed reason for its newest entry.
            Act::Why => Some(Intent::Command("why".into())),
            Act::Arcs => Some(Intent::Command("arc all".into())),
            Act::PlaySel => self.enter_action(),
            // `d` / Delete removes the selected QUEUE row (elsewhere a deliberate no-op:
            // a browse row is not IN the queue, so there is nothing to remove). The
            // daemon owns the audio side - deleting the playing row is routed through
            // the same startle-safe dip a skip uses - so this is just the gesture.
            Act::RemoveSel => match self.screen {
                Screen::Queue => self
                    .queue
                    .get(self.selected)
                    .map(|it| Intent::Command(format!("delete {}", it.pos))),
                _ => None,
            },
            // Space ADDS the selected browse row to the queue (Queue: no-op).
            Act::Enqueue => self.enqueue_selected(),
            // `l` / Right DRILLS into the selected browse directory - the body `o` ran
            // before the menu took that key, moved verbatim.
            Act::BrowseIn => self.open_selected(),
            // `o` opens the context menu for the row under the cursor, on EVERY screen
            // and every row kind. An empty list has no row to describe, so it says so
            // rather than flashing an empty popup.
            Act::Menu => {
                match self.cursor_target() {
                    Some(t) => self.open_menu(t),
                    None => self.set_status("nothing here"),
                }
                None
            }
            // `O` opens the same menu for what is PLAYING, from anywhere - the one row
            // the cursor may not be able to reach at all (it is not on this screen, or
            // the queue is scrolled away).
            Act::MenuCurrent => {
                match self.now_target() {
                    Some(t) => self.open_menu(t),
                    None => self.set_status("nothing is playing"),
                }
                None
            }
            // Back out of a browse drill-down (Queue / a browse root: no-op).
            Act::BrowseBack => self.browse_back(),
            // `?` opens the help overlay (a normal-mode modal); the modal intercept at
            // the top of key_normal then handles every key until it is toggled closed.
            Act::HelpToggle => {
                self.take_screen();
                self.help_open = true;
                None
            }
            Act::Support => {
                self.open_support();
                None
            }
            Act::Egress => Some(Intent::EgressOpen(Vec::new())),
            Act::Quit => Some(Intent::Quit),
        }
    }

    /// The Support page's own keys. `Some(out)` when the key was one of them; `None`
    /// lets the shared panel keys (its letter, Esc, q, scrolling) handle it.
    fn key_support(&mut self, key: KeyEvent) -> Option<Option<Intent>> {
        use hypodj_client::support::copy::gui;
        if !key.modifiers.is_empty() {
            return None;
        }
        let out = match key.code {
            KeyCode::Char('o') if !self.supporter => Intent::OpenUrl(gui::PAY_ONCE_URL.to_string()),
            KeyCode::Char('m') if !self.supporter => Intent::OpenUrl(gui::MONTHLY_URL.to_string()),
            KeyCode::Char('f') => Intent::Feedback,
            KeyCode::Char('d') => Intent::Supporter(!self.supporter),
            _ => return None,
        };
        self.heard_open = false;
        self.heard.reset();
        Some(Some(out))
    }

    /// Open the Egress page from a status. `note` lines (an echo, an armed line, a
    /// refusal) go on top; then the core's status lines, each switchable row keyed
    /// by a digit. Every word is the core's; this only numbers the rows.
    pub fn open_egress(&mut self, status: &hypodj_setup::egress::Status, note: Vec<String>) {
        let mut lines = note;
        if !lines.is_empty() {
            lines.push(String::new());
        }
        lines.extend(status.head_lines());
        let mut targets = Vec::new();
        // Number the gated rows; a row's further lines (its terms) sit under it.
        for r in &status.rows {
            for (i, l) in hypodj_setup::egress::row_lines(r).iter().enumerate() {
                if i == 0 && r.gated {
                    targets.push((r.id.clone(), r.on));
                    lines.push(format!("{}  {l}", targets.len()));
                } else {
                    lines.push(format!("   {l}"));
                }
            }
        }
        lines.push(hypodj_setup::egress::HINT.to_string());
        lines.push(EGRESS_KEYS.to_string());
        self.egress_ask = None;
        self.open_panel(Panel::Egress, lines);
        self.egress_targets = targets;
    }

    /// Show the core's enable echo for `id` on the Egress page and wait for `y`.
    /// `retry` is the DJ View phrase that needed it: that ask has three answers
    /// (`y`, `n`/`N`/`Esc`, anything else), the page's own enable has two.
    pub fn ask_egress(&mut self, id: &str, retry: Option<String>) {
        use hypodj_setup::egress::{CHOICE_LATER, CHOICE_OFF, CHOICE_ON};
        let Ok(p) = hypodj_setup::egress::switchable(id) else { return };
        let mut lines = hypodj_setup::egress::echo(p, true).lines;
        lines.push(String::new());
        lines.push(format!("y  {CHOICE_ON}"));
        if retry.is_some() {
            lines.push(format!("n, N or Esc  {CHOICE_OFF}"));
            lines.push(format!("any other key  {CHOICE_LATER}"));
        } else {
            lines.push(format!("any other key  {CHOICE_OFF}"));
        }
        self.open_panel(Panel::Egress, lines);
        self.egress_targets.clear();
        self.egress_ask = Some((id.to_string(), retry));
    }

    /// A DJ View ask needed a third-party path that is off. Until someone decided
    /// (no explicit entry for it in the consent file) and not yet this run, the page
    /// asks (the echo, then `y`); otherwise the refusal sentence is the whole
    /// answer, so it never nags. Only an explicit no (`n`, `N`, `Esc`) is recorded,
    /// as an explicit off, so a later launch does not ask again; any other key
    /// leaves it unanswered: nothing is written and the next launch asks again. The
    /// Egress page and `djc egress` can change it either way.
    pub fn egress_needed(&mut self, id: &str, phrase: String) {
        let decided = self
            .egress_gk
            .file
            .as_deref()
            .is_some_and(|f| hypodj_setup::egress::decided_at(f, id));
        let first = self.egress_asked.insert(id.to_string());
        if first && !decided {
            self.ask_egress(id, Some(phrase));
        } else {
            let sentence = hypodj_setup::egress::refusal_sentence(id);
            if self.screen == Screen::Dj {
                self.push_dj_log(sentence.clone());
            }
            self.set_status(sentence);
        }
    }

    /// The Egress page's own keys. `Some(out)` when the key was one of them.
    fn key_egress(&mut self, key: KeyEvent) -> Option<Option<Intent>> {
        if self.egress_ask.is_some()
            && matches!(key.code, KeyCode::Char('j' | 'k') | KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown)
        {
            // Scrolling reads the echo; it neither arms nor declines.
            self.heard.on_key(key.code);
            return Some(None);
        }
        if let Some((id, retry)) = self.egress_ask.take() {
            // The echo is up: only `y` arms; any other key keeps it off and closes.
            self.heard_open = false;
            self.heard.reset();
            if key.modifiers.is_empty() && key.code == KeyCode::Char('y') {
                return Some(Some(Intent::EgressSwitch { id, enable: true, retry }));
            }
            let sentence = hypodj_setup::egress::refusal_sentence(&id);
            if retry.is_some() && self.screen == Screen::Dj {
                self.push_dj_log(sentence.clone());
            }
            self.set_status(sentence);
            // Only an explicit no to the DJ View ask is remembered for good (an
            // explicit off in the consent file). Any other key leaves the ask
            // unanswered, and declining an enable on the Egress page writes nothing.
            // The switch intent carries the ask's phrase only as the mark "this was
            // the DJ View ask"; `egress_switch` records the off without reopening the page.
            let plain = key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT;
            let explicit_no = (matches!(key.code, KeyCode::Char('n' | 'N')) && plain)
                || (key.code == KeyCode::Esc && key.modifiers.is_empty());
            return Some(
                retry
                    .filter(|_| explicit_no)
                    .map(|phrase| Intent::EgressSwitch { id, enable: false, retry: Some(phrase) }),
            );
        }
        if !key.modifiers.is_empty() {
            return None;
        }
        let KeyCode::Char(c @ '1'..='9') = key.code else { return None };
        let (id, on) = self.egress_targets.get((c as usize) - ('1' as usize))?.clone();
        if on {
            // Reducing egress never waits for a yes.
            return Some(Some(Intent::EgressSwitch { id, enable: false, retry: None }));
        }
        self.ask_egress(&id, None);
        Some(None)
    }

    /// The draft panel: `m` mail, `g` GitHub issue, scroll keys scroll, anything else
    /// discards. The URL is built here from the text on screen, so what is handed
    /// over is exactly what was read.
    fn key_feedback(&mut self, key: KeyEvent) -> Option<Intent> {
        use hypodj_client::feedback;
        let plain = key.modifiers.is_empty();
        if key.code == KeyCode::Char('c') && plain {
            // Copy keeps the draft open: the person still chooses where it goes.
            return self.draft.as_deref().filter(|t| draft_is_cut(t)).map(|t| Intent::CopyDraft(t.to_string()));
        }
        let url = match key.code {
            KeyCode::Char('m') if plain => self.draft.as_deref().map(feedback::mailto_url),
            KeyCode::Char('g') if plain => self.draft.as_deref().map(feedback::issue_url),
            KeyCode::Char('j' | 'k') | KeyCode::Up | KeyCode::Down | KeyCode::PageUp
            | KeyCode::PageDown | KeyCode::Char(' ')
                if plain || !matches!(key.code, KeyCode::Char(_)) =>
            {
                self.heard.on_key(key.code);
                return None;
            }
            _ => None,
        };
        self.heard_open = false;
        self.heard.reset();
        self.draft = None;
        match url {
            Some(u) => Some(Intent::OpenUrl(u)),
            None => {
                self.set_status("Discarded; nothing sent.");
                None
            }
        }
    }

    /// Switch to `screen` (clearing any standing search); main.rs lazily fetches it.
    fn switch_screen(&mut self, screen: Screen) -> Option<Intent> {
        // Idempotent: re-pressing the tab key you are already on must not wipe a
        // standing `/` query or re-fetch. Without this, F2-while-on-Albums silently
        // clears the search the user is stepping through with `n`.
        if self.screen == screen {
            return None;
        }
        self.last_search.clear();
        self.screen = screen;
        self.snap_cursors();
        Some(Intent::ShowScreen(screen))
    }

    /// The browse list for a specific target screen, if it is a browse screen. Used
    /// to fold a worker `Browse` response into the right list even if the user has
    /// since switched screens while the fetch was in flight.
    pub fn browse_for(&mut self, target: Screen) -> Option<&mut Browse> {
        match target {
            Screen::Queue | Screen::Dj => None,
            Screen::Albums => Some(&mut self.albums),
            Screen::Artists => Some(&mut self.artists),
            Screen::Playlists => Some(&mut self.playlists),
            // The drill is the ONLY browse list Find owns, and only while it is the
            // visible one. Returning it off-drill would let a drill response that
            // landed after the user backed out flash under the next drill's title.
            Screen::Find => self.find.drilling.then(|| &mut self.find.drill),
        }
    }

    /// The active screen's browse list, if the active screen is a browse screen.
    pub fn active_browse(&mut self) -> Option<&mut Browse> {
        match self.screen {
            Screen::Queue | Screen::Dj => None,
            Screen::Albums => Some(&mut self.albums),
            Screen::Artists => Some(&mut self.artists),
            Screen::Playlists => Some(&mut self.playlists),
            Screen::Find => self.find.drilling.then(|| &mut self.find.drill),
        }
    }

    /// Jump the selection to the top of the active list (no-op when empty).
    fn go_top(&mut self) {
        // The Find HIT list is not a `Browse`, so `active_browse()` returns None for
        // it off-drill and the queue fallback below would silently move the QUEUE
        // cursor while the visible list sat still. Claim it before that fallback.
        if self.screen == Screen::Find && !self.find.drilling {
            self.find.selected = 0;
            return;
        }
        let down = self.server_down();
        match self.active_browse() {
            Some(b) if !b.rows.is_empty() => {
                b.selected = step_active(b.rows.len(), 0, 0, |i| b.active(i, down));
            }
            Some(_) => {}
            None => {
                if !self.queue.is_empty() {
                    self.selected = step_active(self.queue.len(), 0, 0, |i| self.queue_active(i));
                }
            }
        }
    }

    /// Jump the selection to the last row of the active list (no-op when empty).
    fn go_bottom(&mut self) {
        // The Find HIT list is not a `Browse`, so `active_browse()` returns None for
        // it off-drill and the queue fallback below would silently move the QUEUE
        // cursor while the visible list sat still. Claim it before that fallback.
        if self.screen == Screen::Find && !self.find.drilling {
            self.find.selected = self.find.hits.rows.len().saturating_sub(1);
            return;
        }
        let down = self.server_down();
        match self.active_browse() {
            Some(b) if !b.rows.is_empty() => {
                let last = b.rows.len() - 1;
                b.selected = step_active(b.rows.len(), last, 0, |i| b.active(i, down));
                if !b.active(b.selected, down) {
                    b.selected = step_active(b.rows.len(), last, -1, |i| b.active(i, down));
                }
            }
            Some(_) => {}
            None => {
                if !self.queue.is_empty() {
                    let last = self.queue.len() - 1;
                    let mut i = step_active(self.queue.len(), last, 0, |i| self.queue_active(i));
                    if !self.queue_active(i) {
                        i = step_active(self.queue.len(), last, -1, |i| self.queue_active(i));
                    }
                    self.selected = i;
                }
            }
        }
    }

    /// Jump the Queue cursor to the currently-playing song. Queue only (browse
    /// screens have no now-playing row); no-op when nothing is playing or the
    /// current index is out of range. `now.song` is the 0-based queue index of the
    /// current track; the queue is pos-ordered so it normally equals the row index,
    /// but we match on `pos` and fall back to the index directly to be safe.
    fn go_current(&mut self) {
        if self.screen != Screen::Queue || self.queue.is_empty() {
            return;
        }
        if let Some(song) = self.now.song {
            let idx = self
                .queue
                .iter()
                .position(|it| it.pos == song)
                .unwrap_or(song);
            if idx < self.queue.len() {
                self.selected = idx;
            }
        }
    }

    /// Enter always PLAYS the selection: Queue plays the selected row; an album/dir
    /// row enqueues the whole album and plays its first track; a song row enqueues
    /// and plays; Playlists loads the selected playlist. Drilling-in is `l` / Right.
    fn enter_action(&mut self) -> Option<Intent> {
        match self.screen {
            // Dj Enter is handled in key_dj (submit the query), never here.
            Screen::Dj => None,
            // Enter ALWAYS plays the selection, on every screen (drilling-in is `l`).
            // On an album row that enqueues the whole album and plays its first
            // track, exactly as the Albums tab does.
            Screen::Find if !self.find.drilling => {
                let uri = self.find.current_row()?.uri.clone();
                Some(Intent::Enqueue { uri, play: true })
            }
            Screen::Find => {
                let b = &self.find.drill;
                let uri = b.rows.get(b.selected).map(|r| r.uri.clone())?;
                Some(Intent::Enqueue { uri, play: true })
            }
            Screen::Queue => self
                .queue
                .get(self.selected)
                .map(|it| Intent::Command(format!("play {}", it.pos))),
            Screen::Albums => {
                let row = self.albums.rows.get(self.albums.selected)?;
                // A shelf is a menu of albums, not something playable: the daemon
                // ACKs `add list/newest` as "unsupported uri". Enter opens it instead.
                if is_shelf_uri(&row.uri) {
                    return Some(Intent::BrowseInto(row.uri.clone()));
                }
                Some(Intent::Enqueue { uri: row.uri.clone(), play: true })
            }
            Screen::Artists => {
                let row = self.artists.rows.get(self.artists.selected)?;
                // An artist is a shelf of albums: the daemon has no `add artist/<id>`,
                // so Enter opens it, the way a shelf row does on Albums.
                if row.uri.starts_with("artist/") {
                    return Some(Intent::BrowseInto(row.uri.clone()));
                }
                Some(Intent::Enqueue { uri: row.uri.clone(), play: true })
            }
            Screen::Playlists => {
                let row = self.playlists.rows.get(self.playlists.selected)?;
                Some(Intent::LoadPlaylist(row.uri.clone()))
            }
        }
    }

    /// Back out one browse level; only on a browse screen with a non-empty stack.
    fn browse_back(&mut self) -> Option<Intent> {
        // Backing out of a Find drill returns to the hits, which are still in memory
        // and were never overwritten - so it costs NO round trip and the query is
        // preserved by construction. Sending a BrowseBack here would re-fetch
        // `lsinfo ""`, the whole artist root, because the drill starts at depth 0
        // with an empty stack.
        if self.screen == Screen::Find && self.find.drilling && self.find.drill.stack.is_empty() {
            self.find.drilling = false;
            self.find.drill_loading = false;
            return None;
        }
        match self.active_browse() {
            Some(b) if !b.stack.is_empty() => Some(Intent::BrowseBack),
            _ => None,
        }
    }

    /// `s`: favorite (star) the SELECTED row - the thing under the cursor, mirroring
    /// Enter, so any track can be starred without playing it.
    ///
    /// EVERY screen answers, and the row it acts on is always the one the EYE is on.
    /// It used to fall through to `self.queue[self.selected]` on every non-Find screen,
    /// which is the QUEUE cursor: pressing `s` on an Albums row starred whatever library
    /// song happened to sit at that queue index - invisible, wrong, and a write into the
    /// user's library. That is the exact failure the mark work exists to prevent, so the
    /// dispatch is now per-screen like `radio_selected`, and an unstarrable row says WHY.
    fn favorite_selected(&mut self) -> Option<Intent> {
        // The Find HIT list is not a `Browse`, so it must be claimed BEFORE any
        // `active_browse()` consultation (which returns None off-drill and would fall
        // through to the QUEUE row while the visible list sat still).
        if self.screen == Screen::Find && !self.find.drilling {
            let Some(row) = self.find.current_row() else {
                self.set_status("nothing here to star");
                return None;
            };
            let (uri, label) = (row.uri.clone(), row.label.clone());
            return self.favorite_from_uri(&uri, &label);
        }
        match self.screen {
            // The DJ ask line owns every printable key, so `s` is text there and never
            // reaches dispatch; unreachable rather than meaningful.
            Screen::Dj => None,
            // A Playlists row is a NAME, not a uri (see `BrowseRow::uri`), so there is
            // no id to star - the same reason `r` cannot seed a radio from one.
            Screen::Playlists => {
                self.set_status("a playlist is a name, not a track - can't star it");
                None
            }
            // Albums, and a Find drill, are real browse lists keyed by uri.
            Screen::Albums | Screen::Artists | Screen::Find => {
                let Some(b) = self.active_browse() else { return None };
                let Some(row) = b.rows.get(b.selected) else {
                    self.set_status("nothing here to star");
                    return None;
                };
                let (uri, label) = (row.uri.clone(), row.label.clone());
                self.favorite_from_uri(&uri, &label)
            }
            Screen::Queue => {
                let Some(it) = self.queue.get(self.selected) else {
                    self.set_status("nothing here to star");
                    return None;
                };
                let (uri, label, is_current) = (
                    it.uri.clone(),
                    it.title.clone(),
                    self.now.song == Some(it.pos),
                );
                match uri {
                    Some(uri) if uri.starts_with("song/") => {
                        Some(Intent::Command(format!("playlistadd Starred {uri}")))
                    }
                    // A stream row: "can't favorite" became FALSE the moment `mark`
                    // shipped, and a false reason is worse than a dead key. The subject
                    // of a mark is what is ON AIR, though, not what the cursor is on, so
                    // only the PLAYING stream row marks; another one says what to do.
                    Some(_) if is_current => Some(Intent::Command("mark".into())),
                    Some(_) => {
                        self.set_status(
                            "that row is a stream - play it, then s marks what is on",
                        );
                        None
                    }
                    None => {
                        self.set_status(format!("{label} has no track to star"));
                        None
                    }
                }
            }
        }
    }

    /// The ONE uri gate behind `s`: `playlistadd Starred` accepts a library `song/<id>`
    /// or `album/<id>` (`Favorite::from_uri` handles exactly those two), so the client
    /// whitelists the same two shapes and turns every other row into a REASON rather
    /// than an ACK banner. Mirrors [`radio_from_uri`].
    fn favorite_from_uri(&mut self, uri: &str, label: &str) -> Option<Intent> {
        if uri.starts_with("song/") || uri.starts_with("album/") {
            return Some(Intent::Command(format!("playlistadd Starred {uri}")));
        }
        self.set_status(if uri.starts_with("artist/") {
            "can't star an artist - open it and star an album".to_string()
        } else if is_shelf_uri(uri) {
            "can't star a shelf - open it and star an album".to_string()
        } else if uri.starts_with("station/") {
            // Subsonic has no star endpoint for internet radio at all, but the thing
            // PLAYING on it is markable - so the refusal points at the verb that works
            // instead of stopping at "can't".
            "a saved station is a stream - play it, then C-s marks what is on".to_string()
        } else if uri.contains("://") {
            "that row is a stream - play it, then C-s marks what is on".to_string()
        } else {
            format!("can't star {label}")
        });
        None
    }

    /// `r`: start an ENDLESS radio from the SELECTED row - the thing under the cursor
    /// plays, and the daemon's continuation walk owns the end of the queue from then
    /// on. Mirrors `favorite_selected` in acting on the cursor rather than on the
    /// current track, so a radio can be started from anything the eye is on.
    ///
    /// Every screen answers: a seedable row emits `radio <uri>`, an unseedable one
    /// (a playlist name, a smart-list dir, a stream) says WHY in the status line, and
    /// an empty list says there is nothing here - the key is never silently dead.
    fn radio_selected(&mut self) -> Option<Intent> {
        // The Find HIT list is not a `Browse`, so it must be claimed BEFORE any
        // `active_browse()` consultation (which returns None off-drill and would fall
        // through to the QUEUE row while the visible list sat still). All three hit
        // kinds are valid seeds - this is also the artist row's first working action,
        // since `enqueue_uri` rejects `artist/<id>` outright.
        if self.screen == Screen::Find && !self.find.drilling {
            let Some(row) = self.find.current_row() else {
                self.set_status("nothing here to start a radio from");
                return None;
            };
            let (uri, label) = (row.uri.clone(), row.label.clone());
            return self.radio_from_uri(&uri, &label);
        }
        match self.screen {
            // The DJ ask line owns every printable key, so `r` is text there and never
            // reaches dispatch; unreachable rather than meaningful.
            Screen::Dj => None,
            // A Playlists row is a NAME, not a uri (see `BrowseRow::uri`), so there is
            // no id to seed a radio from.
            Screen::Playlists => {
                self.set_status("can't start a radio from a playlist");
                None
            }
            // Albums, and a Find drill, are real browse lists keyed by uri.
            Screen::Albums | Screen::Artists | Screen::Find => {
                let Some(b) = self.active_browse() else { return None };
                let Some(row) = b.rows.get(b.selected) else {
                    self.set_status("nothing here to start a radio from");
                    return None;
                };
                let (uri, label) = (row.uri.clone(), row.label.clone());
                self.radio_from_uri(&uri, &label)
            }
            Screen::Queue => {
                let Some(it) = self.queue.get(self.selected) else {
                    self.set_status("nothing here to start a radio from");
                    return None;
                };
                let (uri, label) = (it.uri.clone(), it.title.clone());
                match uri {
                    Some(uri) => self.radio_from_uri(&uri, &label),
                    // A queue row with no uri is a raw stream (an internet radio
                    // station), which has no library id to seed a walk from. Every
                    // sibling branch sets a reason first; returning bare here made `r`
                    // a SILENTLY dead key - it did nothing and said nothing, which
                    // reads as a broken binding rather than an inapplicable one.
                    None => {
                        self.set_status("that row is a stream, not a library track");
                        None
                    }
                }
            }
        }
    }

    /// The ONE uri gate behind `r`: the daemon's `radio` verb seeds from `song/`,
    /// `album/` and `artist/` and parse-ACKs everything else, so the client whitelists
    /// the same three shapes and turns every other row into a reason rather than an
    /// ACK banner. The status line is the instant feedback; the standing confirmation
    /// is the `then: more like <seed>` queue-tail hint the armed walk emits.
    fn radio_from_uri(&mut self, uri: &str, label: &str) -> Option<Intent> {
        if uri.starts_with("song/") || uri.starts_with("album/") || uri.starts_with("artist/") {
            self.set_status(format!("radio from {label}"));
            return Some(Intent::Command(format!("radio {uri}")));
        }
        self.set_status(if uri.starts_with("list/") || uri.starts_with("shelf/") || uri == "Shelves" {
            "can't start a radio from a shelf".to_string()
        } else if uri.starts_with("station/") {
            // A saved station is a STREAM, not a library object, so there is no id for
            // the continuation walk to seed from - and `radio` here would be confused
            // with the algorithmic `radio/random` generator, which is a different thing
            // entirely. Enter is the verb that works on this row.
            "a saved station is a stream, not a library seed - enter plays it".to_string()
        } else if uri.contains("://") {
            "that row is a stream, can't start a radio".to_string()
        } else {
            "can't start a radio from that row".to_string()
        });
        None
    }

    /// Space: enqueue the selected browse row (no play) and advance the cursor one
    /// row for rapid multi-add. On Playlists a row name is not a file URI, so it
    /// loads via `LoadPlaylist` (mirrors Enter's semantics without playing); an
    /// Albums/dir/song row enqueues with `add <uri>`. Queue has nothing to add ->
    /// no-op.
    fn enqueue_selected(&mut self) -> Option<Intent> {
        self.enqueue_selected_at(Instant::now())
    }

    /// [`enqueue_selected`](Self::enqueue_selected) with an injected clock, so the
    /// held-key suppression is testable without sleeping.
    fn enqueue_selected_at(&mut self, now: Instant) -> Option<Intent> {
        // The Find HIT list is not a `Browse`, so it must be claimed BEFORE the
        // active_browse() consultation below (which returns None off-drill).
        let (uri, at_tail) = if self.screen == Screen::Find && !self.find.drilling {
            let rows = self.find.hits.rows.len();
            (self.find.current_row()?.uri.clone(), self.find.selected + 1 >= rows)
        } else {
            let b = self.active_browse()?;
            (b.rows.get(b.selected)?.uri.clone(), b.selected + 1 >= b.rows.len())
        };
        // Only the tail needs the guard: anywhere else the cursor advances, so a
        // held Space adds a DIFFERENT row each repeat, which is what it is for.
        // The mark is set only by a tail add, so sweeping INTO the last row still
        // adds it (its predecessor was a different row) - only the repeats after it
        // are dropped.
        if at_tail && self.last_enqueue.is_some_and(|t| now.duration_since(t) < ENQUEUE_REPEAT_WINDOW)
        {
            // Refresh the mark so an unbroken hold stays suppressed rather than
            // slipping one add through every window.
            self.last_enqueue = Some(now);
            return None;
        }
        self.last_enqueue = at_tail.then_some(now);
        let intent = match self.screen {
            Screen::Playlists => Intent::LoadPlaylist(uri),
            _ => Intent::Enqueue { uri, play: false },
        };
        if self.screen == Screen::Find && !self.find.drilling {
            self.find.move_selection(1);
        } else {
            self.move_selection(1);
        }
        Some(intent)
    }

    /// `l` / Right: DRILL into the selected browse directory. A song row or the Queue
    /// screen is a no-op (Enter is the play verb there).
    fn open_selected(&mut self) -> Option<Intent> {
        // A hit row is not a `Browse` row, so claim it before active_browse(). Album
        // and artist hits drill; a song has nothing to open.
        if self.screen == Screen::Find && !self.find.drilling {
            let row = self.find.current_row()?;
            return match row.kind {
                crate::find::FindKind::Album | crate::find::FindKind::Artist => {
                    Some(Intent::BrowseInto(row.uri.clone()))
                }
                // A saved station is a LEAF: `lsinfo station/<name>` falls into the
                // daemon's catch-all and returns a well-formed EMPTY listing, while
                // `browse_into` sets `drilling` unconditionally - so drilling would
                // paint an empty bordered box over the hits. Say why instead of going
                // quiet, since the cursor can land here and `o` works on the rows above.
                crate::find::FindKind::Station => {
                    self.set_status("a station has nothing to open - enter plays it");
                    None
                }
                crate::find::FindKind::Song => None,
            };
        }
        let b = self.active_browse()?;
        let row = b.rows.get(b.selected)?;
        if row.is_dir {
            Some(Intent::BrowseInto(row.uri.clone()))
        } else {
            None
        }
    }

    /// The thing under the cursor, as a [`Target`]. THE resolver: the per-screen "what
    /// is selected" match, written ONCE here instead of a seventh time per action.
    ///
    /// The Find HIT list is not a `Browse`, so it is claimed BEFORE `active_browse()`,
    /// which returns None off-drill and would otherwise fall through to the QUEUE row
    /// while the visible list sat still - the bug every hand-rolled copy of this match
    /// has to remember. An empty list yields `None`, so the caller can say "nothing
    /// here" rather than opening a popup over nothing.
    pub(crate) fn cursor_target(&self) -> Option<Target> {
        if self.screen == Screen::Find && !self.find.drilling {
            let row = self.find.current_row()?;
            return Some(Target {
                // The hit's KIND is already decided by the uri prefix daemon-side
                // (`Block::start`), so classifying the uri here reproduces it exactly
                // rather than translating one enum into another.
                kind: classify(Some(&row.uri), false),
                origin: Origin::FindHit,
                label: row.label.clone(),
                uri: Some(row.uri.clone()),
                album_uri: row.album_uri.clone(),
                artist: named(row.artist.clone()),
                artist_uri: row.artist_uri.clone(),
                match_uri: None,
                starred: self.is_starred(Some(&row.uri), false),
            });
        }
        match self.screen {
            // The DJ ask line owns every printable key, so `o` is text there and never
            // reaches dispatch; unreachable rather than meaningful.
            Screen::Dj => None,
            Screen::Queue => {
                let it = self.queue.get(self.selected)?;
                Some(Target {
                    kind: classify(it.uri.as_deref(), false),
                    // The MPD `Pos`, not the row index: `play`/`delete` address by
                    // position and the two only coincide while the queue is dense.
                    origin: Origin::Queue { pos: it.pos },
                    label: it.title.clone(),
                    uri: it.uri.clone(),
                    album_uri: it.album_uri.clone(),
                    artist: named(it.artist.clone()),
                    artist_uri: it.artist_uri.clone(),
                    match_uri: None,
                    starred: self.is_starred(
                        it.uri.as_deref(),
                        it.details.iter().any(|(k, _)| k == "X-Starred"),
                    ),
                })
            }
            Screen::Albums | Screen::Artists | Screen::Playlists | Screen::Find => {
                // A Playlists row is a NAME, not a browse path (see `BrowseRow::uri`),
                // which no uri prefix can reveal - the SCREEN is the only thing that
                // knows, so it is the only place that can say so.
                let playlists = self.screen == Screen::Playlists;
                let b = match self.screen {
                    Screen::Albums => &self.albums,
                    Screen::Artists => &self.artists,
                    Screen::Playlists => &self.playlists,
                    _ => &self.find.drill,
                };
                let row = b.rows.get(b.selected)?;
                Some(Target {
                    kind: if playlists {
                        TargetKind::Playlist
                    } else {
                        classify(Some(&row.uri), row.is_dir)
                    },
                    origin: Origin::Browse,
                    label: row.label.clone(),
                    uri: Some(row.uri.clone()),
                    album_uri: row.album_uri.clone(),
                    artist: named(row.artist.clone()),
                    artist_uri: row.artist_uri.clone(),
                    match_uri: None,
                    starred: self.is_starred(Some(&row.uri), row.starred),
                })
            }
        }
    }

    /// The playing track as a [`Target`] (`O`). A `song/` file is a LibrarySong whose
    /// `album_uri` comes from `currentsong`'s `X-AlbumUri`; anything else is a Stream
    /// carrying `match_uri`, so a RECOGNIZED radio track keeps every library action
    /// exactly as `C-s` already does for starring - the stream url stays `uri` because
    /// the playing entry is never rewritten.
    fn now_target(&self) -> Option<Target> {
        let file = self.now.file.clone()?;
        // What the eye sees on the now-playing card: the track title, else the station
        // name, else the bare url - never a blank popup heading.
        let label = self
            .now
            .title
            .clone()
            .or_else(|| self.now.name.clone())
            .unwrap_or_else(|| file.clone());
        Some(Target {
            kind: classify(Some(&file), false),
            origin: Origin::NowPlaying,
            label,
            uri: Some(file),
            album_uri: self.now.album_uri.clone(),
            artist: named(self.now.artist.clone()),
            artist_uri: self.now.artist_uri.clone(),
            match_uri: self.now.match_uri.clone(),
            starred: self.is_starred(self.now.file.as_deref(), self.now.starred),
        })
    }

    /// Open the menu on a resolved target. Closes the help and heard overlays first so
    /// the modals are mutually exclusive by construction rather than by an ordering the
    /// intercepts have to agree on.
    fn open_menu(&mut self, target: Target) {
        self.take_screen();
        self.menu = Some(Menu::new(target, self.queue.len()));
    }

    /// The menu's own key handling while it is open. A true modal: motion moves the
    /// popup, Enter (or `l`/Right, matching the drill key) runs the highlighted row,
    /// any [`crate::menu::MenuItem::hotkey`] runs its row directly, `q`/Esc close, and
    /// everything else is SWALLOWED - never leaked to nav or transport.
    fn key_menu(&mut self, key: KeyEvent) -> Option<Intent> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        // The readline chords first: crossterm delivers C-n as `Char('n') + CONTROL`,
        // so the plain-char arms below would otherwise claim them.
        if ctrl {
            if let KeyCode::Char(c) = key.code {
                if let Some(m) = self.menu.as_mut() {
                    match c {
                        'n' => m.move_selection(1),
                        'p' => m.move_selection(-1),
                        _ => {}
                    }
                }
            }
            return None;
        }
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => {
                self.menu = None;
                None
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if let Some(m) = self.menu.as_mut() {
                    m.move_selection(1);
                }
                None
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if let Some(m) = self.menu.as_mut() {
                    m.move_selection(-1);
                }
                None
            }
            KeyCode::Char('g') => {
                if let Some(m) = self.menu.as_mut() {
                    m.selected = 0;
                }
                None
            }
            KeyCode::Char('G') => {
                if let Some(m) = self.menu.as_mut() {
                    m.selected = m.rows.len().saturating_sub(1);
                }
                None
            }
            KeyCode::Enter | KeyCode::Char('l') | KeyCode::Right => {
                let i = self.menu.as_ref()?.selected;
                self.run_menu_row(i)
            }
            // A direct pick. An unclaimed letter is swallowed, not leaked: the popup
            // names its whole vocabulary, so a key it does not list means nothing here.
            KeyCode::Char(c) => {
                let i = self.menu.as_ref().and_then(|m| m.pick(c))?;
                self.run_menu_row(i)
            }
            _ => None,
        }
    }

    /// Run the row at `i`. A BLOCKED row states its reason and leaves the menu OPEN
    /// (a refusal is information, and the next row is one keystroke away); a live row
    /// dispatches and closes. Dispatch runs BEFORE the close so it can still read the
    /// snapshot target (its label, and the uri `guard_pos` re-checks).
    fn run_menu_row(&mut self, i: usize) -> Option<Intent> {
        let picked = self.menu.as_mut().and_then(|m| {
            let avail = m.rows.get(i)?.avail.clone();
            m.selected = i;
            Some(avail)
        })?;
        match picked {
            Avail::No(why) => {
                self.set_status(why.to_string());
                None
            }
            Avail::Yes(action) => {
                let intent = self.run_menu_action(action);
                self.menu = None;
                intent
            }
        }
    }

    /// Run one resolved [`MenuAction`]. EXHAUSTIVE, so a new action cannot be built in
    /// `rows_for` without a compiler error here - the same lockstep `apply_act` gives
    /// `Act`. Every arm is the EXISTING verb: no new `Intent` variant ships with the
    /// menu, and the radio row routes through `radio_from_uri` so the popup and the
    /// bare `r` key share one gate and one set of reason strings.
    fn run_menu_action(&mut self, a: MenuAction) -> Option<Intent> {
        match a {
            MenuAction::OpenContents(u) => Some(Intent::BrowseInto(u)),
            MenuAction::Play(PlayHow::QueuePos(p)) => {
                self.guard_pos(p).map(|p| Intent::Command(format!("play {p}")))
            }
            MenuAction::Play(PlayHow::Enqueue(u)) => Some(Intent::Enqueue { uri: u, play: true }),
            MenuAction::Play(PlayHow::LoadPlaylist(n)) => Some(Intent::LoadPlaylist(n)),
            MenuAction::Enqueue(u) => Some(Intent::Enqueue { uri: u, play: false }),
            MenuAction::GoToAlbum(u) => {
                let label = self.menu_label();
                self.reveal(u, &label)
            }
            MenuAction::GoToArtist(ArtistRef::Uri(u)) => {
                // Name the place being shown (the artist), not the row it was reached
                // from: "showing Everest - Klangstof" read as if the song were opened.
                let label = self
                    .menu
                    .as_ref()
                    .and_then(|m| m.target.artist.clone())
                    .unwrap_or_else(|| self.menu_label());
                self.reveal(u, &label)
            }
            // The row carried no artist uri, so this is a real library QUERY -
            // it lands on the Find hits, whose first section is Artists. The query line
            // is filled with the name so the screen says what it asked.
            MenuAction::GoToArtist(ArtistRef::Name(n)) => {
                self.screen = Screen::Find;
                self.find.drilling = false;
                self.find.drill_loading = false;
                self.find.focus = Focus::Results;
                self.find.query = n.clone();
                self.drop_stale_hits();
                self.submit_find(n)
            }
            MenuAction::Radio(u) => {
                let label = self.menu_label();
                self.radio_from_uri(&u, &label)
            }
            MenuAction::Favorite(u) => Some(Intent::Command(format!("playlistadd Starred {u}"))),
            MenuAction::Unfavorite(u) => Some(Intent::Command(format!("playlistdelete Starred {u}"))),
            MenuAction::RemoveFromQueue(p) => {
                self.guard_pos(p).map(|p| Intent::Command(format!("delete {p}")))
            }
            MenuAction::RemoveFromLibrary(u) => Some(self.library_remove(&u)),
        }
    }

    /// `remove` on the command line: the PLAYING song, announced the same way the
    /// menu row announces it.
    fn remove_current(&mut self) -> Option<Intent> {
        match self.now.file.clone() {
            Some(uri) if uri.starts_with("song/") => Some(self.library_remove(&uri)),
            _ => {
                self.set_status("nothing (library) is playing to remove");
                None
            }
        }
    }

    /// A remove-from-library ANNOUNCES (15 s): the daemon resolves exactly this
    /// song and its file now, names both in the announcement, and moves that file
    /// into the trash at the deadline unless someone says no.
    fn library_remove(&mut self, uri: &str) -> Intent {
        Intent::Nl(library_remove_phrase(uri))
    }

    /// The open menu's target label, for status wording.
    fn menu_label(&self) -> String {
        self.menu.as_ref().map(|m| m.target.label.clone()).unwrap_or_default()
    }

    /// Re-check a snapshot queue position against the row the menu was built from.
    /// The event loop already closes the menu when a refresh changes `queue.len()`;
    /// this catches the SAME-LENGTH reorder that length alone misses, so `play`/`delete`
    /// can never act on a row that slid under the popup.
    fn guard_pos(&mut self, pos: usize) -> Option<usize> {
        let want = self.menu.as_ref().and_then(|m| m.target.uri.clone());
        match self.queue.iter().find(|it| it.pos == pos) {
            Some(it) if it.uri == want => Some(pos),
            _ => {
                self.set_status("the queue moved - reopen the menu");
                None
            }
        }
    }

    /// Reveal a browse uri in the FIND drill: the one pane that shows an arbitrary path
    /// without disturbing another screen's cursor or nav stack (it starts at depth 0
    /// with a deliberately empty stack, and `h`/Esc returns to the hits at no round
    /// trip). Revealing into the Albums tab instead would clobber THAT tab's cursor and
    /// stack. No new Intent: the screen flip is local state and `browse_into` already
    /// handles the Find-off-drill case.
    ///
    /// The hits underneath are kept ONLY when the menu was opened on one of them - the
    /// case where "back out to the hits is free" means anything, and where a key that
    /// beats the drill in still acts on the row the popup just named. Revealed from a
    /// queue row, an album or the playing track, they answer a question from some
    /// earlier session of use and are dropped (see [`drop_stale_hits`]).
    ///
    /// [`drop_stale_hits`]: Self::drop_stale_hits
    fn reveal(&mut self, uri: String, label: &str) -> Option<Intent> {
        let from_hits = self.menu.as_ref().is_some_and(|m| m.target.origin == Origin::FindHit);
        self.screen = Screen::Find;
        self.find.drilling = false;
        self.find.drill_loading = false;
        self.find.focus = Focus::Results;
        if !from_hits {
            self.drop_stale_hits();
        }
        self.last_search.clear();
        self.set_status(format!("showing {label}"));
        Some(Intent::BrowseInto(uri))
    }

    /// Drop the visible hits, because the screen is about to answer a DIFFERENT
    /// question than the one they answered.
    ///
    /// The query line can leave a stale answer standing while the next one flies - the
    /// renderer keeps it deliberately legible - because focus stays on the TEXT there
    /// and every key is swallowed as input. A menu jump cannot: it lands the cursor on
    /// the RESULTS half at once, and `find.hits`/`find.selected` are only replaced when
    /// the response lands. For that whole round trip Enter would enqueue and PLAY, `s`
    /// would star and `r` would seed a radio from a row belonging to a search nobody is
    /// looking at - invisible, wrong, and in the `s` case a write into the user's
    /// library. The rows go with the question.
    fn drop_stale_hits(&mut self) {
        self.find.hits = crate::find::FindHits::default();
        self.find.selected = 0;
        self.find.offset.set(0);
    }

    /// Submit a library query. Factored out of `key_find`'s Enter arm so the menu's
    /// "go to artist (search)" and the query line are ONE submit path and cannot drift
    /// on history, the in-flight phase, or the echoed query. An empty query sends
    /// nothing and records nothing.
    fn submit_find(&mut self, q: String) -> Option<Intent> {
        if q.is_empty() {
            return None;
        }
        self.find.push_history(&q);
        self.find.phase = crate::find::Phase::Loading(q.clone());
        self.find.submitted = q.clone();
        Some(Intent::Find(q))
    }

    /// The rows of the active list for search matching: the label the eye sees, the
    /// metadata the row carries beyond it, and the uris the daemon's `meaning`
    /// answer is keyed by.
    fn active_rows(&self) -> Vec<crate::meaning::RowKeys> {
        use crate::meaning::RowKeys;
        let browse_rows = |b: &Browse| -> Vec<RowKeys> {
            b.rows
                .iter()
                .map(|r| RowKeys {
                    label: r.label.clone(),
                    meta: r.artist.iter().cloned().collect(),
                    uris: [Some(&r.uri), r.album_uri.as_ref(), r.artist_uri.as_ref()]
                        .into_iter()
                        .flatten()
                        .cloned()
                        .collect(),
                })
                .collect()
        };
        match self.screen {
            Screen::Queue => self
                .queue
                .iter()
                .map(|it| RowKeys {
                    label: match &it.artist {
                        Some(a) => format!("{} - {}", it.title, a),
                        None => it.title.clone(),
                    },
                    // Everything the daemon sent for the row that describes the
                    // music, not the file: album, genre, year, composer, comment.
                    meta: it
                        .details
                        .iter()
                        .filter(|(k, _)| {
                            matches!(k.as_str(), "Album" | "AlbumArtist" | "Genre" | "Date" | "Composer" | "Performer" | "Comment" | "Label")
                        })
                        .map(|(_, v)| v.clone())
                        .collect(),
                    uris: [it.uri.as_ref(), it.album_uri.as_ref(), it.artist_uri.as_ref()]
                        .into_iter()
                        .flatten()
                        .cloned()
                        .collect(),
                })
                .collect(),
            Screen::Albums => browse_rows(&self.albums),
            Screen::Artists => browse_rows(&self.artists),
            Screen::Playlists => browse_rows(&self.playlists),
            // The DJ pane has no navigable list to search.
            Screen::Dj => Vec::new(),
            // `/` inside a drill steps the DRILL rows; over the hit list it steps
            // the hits. Both are real lists the eye can see, so both are searchable.
            Screen::Find if self.find.drilling => browse_rows(&self.find.drill),
            Screen::Find => self
                .find
                .hits
                .rows
                .iter()
                .map(|r| RowKeys {
                    label: r.label.clone(),
                    meta: r.artist.iter().cloned().chain(std::iter::once(r.trailer.clone())).collect(),
                    uris: [Some(&r.uri), r.album_uri.as_ref(), r.artist_uri.as_ref()]
                        .into_iter()
                        .flatten()
                        .cloned()
                        .collect(),
                })
                .collect(),
        }
    }

    /// The daemon's meaning answer, when it answers `query`.
    pub fn meaning_for(&self, query: &str) -> Option<&crate::meaning::MeaningHits> {
        self.meaning.as_ref().filter(|(q, _)| !query.is_empty() && q == query).map(|(_, h)| h)
    }

    /// How each row of the active list matches `query`.
    fn classes_for(&self, query: &str) -> Vec<Option<crate::meaning::RowMatch>> {
        crate::meaning::classify(&self.active_rows(), query, self.meaning_for(query))
    }

    /// How each row of the ACTIVE list matches the query driving the highlight, for
    /// the renderer: a label hit underlines as before, a metadata hit and a related
    /// one are drawn apart from it.
    pub fn row_classes(&self) -> Vec<Option<crate::meaning::RowMatch>> {
        self.classes_for(self.highlight_query())
    }

    /// Fold a `meaning` answer; it re-runs a live jump so a related row can catch
    /// the cursor when nothing literal did. A reply for a query no longer typed or
    /// standing is dropped.
    pub fn fold_meaning(&mut self, query: String, hits: crate::meaning::MeaningHits) {
        let live = self.mode == Mode::Search && self.input == query;
        if !live && self.last_search != query {
            return;
        }
        self.meaning = Some((query, hits));
        if live {
            self.run_search();
        }
    }

    /// The Meaning intent for the live `/` line: none for a query too short to mean
    /// anything (one letter would ask the model about "k").
    fn meaning_intent(&self) -> Option<Intent> {
        (self.input.trim().chars().count() >= 2).then(|| Intent::Meaning(self.input.clone()))
    }

    /// The active list's current cursor index (Queue or the active browse).
    fn active_cursor(&self) -> usize {
        match self.screen {
            Screen::Queue | Screen::Dj => self.selected,
            Screen::Albums => self.albums.selected,
            Screen::Artists => self.artists.selected,
            Screen::Playlists => self.playlists.selected,
            // Never `self.selected` here: that is the QUEUE cursor, and returning it
            // would silently move the queue while the visible list sat still.
            Screen::Find if self.find.drilling => self.find.drill.selected,
            Screen::Find => self.find.selected,
        }
    }

    /// Set the active list's cursor index (Queue or the active browse).
    fn set_active_cursor(&mut self, i: usize) {
        match self.screen {
            Screen::Queue | Screen::Dj => self.selected = i,
            Screen::Albums => self.albums.selected = i,
            Screen::Artists => self.artists.selected = i,
            Screen::Playlists => self.playlists.selected = i,
            Screen::Find if self.find.drilling => self.find.drill.selected = i,
            Screen::Find => self.find.selected = i,
        }
    }

    /// Re-run the incremental search from `search_origin` against the current input,
    /// moving the active cursor to the match (or sticking at the origin on no match).
    fn run_search(&mut self) {
        let classes = self.classes_for(&self.input.clone());
        let i = crate::meaning::order(&classes, self.search_origin).first().copied().unwrap_or(self.search_origin);
        self.set_active_cursor(i);
    }

    /// Repeat the last accepted search over the active list, stepping OFF the
    /// current match: forward (`n`) from cursor+1, backward (`N`) from cursor-1,
    /// wrapping once. A no-match or empty standing search leaves the cursor put.
    fn repeat_search(&mut self, forward: bool) {
        if self.last_search.is_empty() {
            return;
        }
        let classes = self.classes_for(&self.last_search.clone());
        if let Some(i) = crate::meaning::step(&classes, self.active_cursor(), forward) {
            self.set_active_cursor(i);
        }
    }

    /// The query currently driving the substring highlight: the live input while in
    /// Search mode, else the standing `last_search` in Normal mode, else empty.
    /// Used by the renderer to underline every matching row.
    pub fn highlight_query(&self) -> &str {
        match self.mode {
            Mode::Search => &self.input,
            // On Find, the query that produced the visible hits is what the eye is
            // looking for, so it underlines even with no standing `/` search. A live
            // `/` still wins: it is the more recent intent, and `/` inside a drill
            // must highlight what it is stepping through.
            Mode::Normal if self.screen == Screen::Find && self.last_search.is_empty() => {
                &self.find.submitted
            }
            Mode::Normal => &self.last_search,
            _ => "",
        }
    }

    /// Map of `album/<id>` -> the set of DISTINCT queued `song/<id>` uris for that
    /// album, folded from the current queue. A set (not a count) so a duplicated
    /// queued track cannot inflate an album past Full. Drives the browse markers.
    pub fn queued_by_album(&self) -> HashMap<String, HashSet<String>> {
        let mut map: HashMap<String, HashSet<String>> = HashMap::new();
        for it in &self.queue {
            if let (Some(al), Some(uri)) = (&it.album_uri, &it.uri) {
                map.entry(al.clone()).or_default().insert(uri.clone());
            }
        }
        map
    }

    /// The set of DISTINCT `song/<id>` uris currently in the queue, so an opened
    /// album's song rows can be marked when they are already queued.
    pub fn queued_uris(&self) -> HashSet<String> {
        self.queue.iter().filter_map(|it| it.uri.clone()).collect()
    }

    /// Incremental jump-to-match search: Char/Backspace re-run the jump, Enter
    /// accepts in place, Esc restores the pre-search cursor. Non-destructive.
    fn key_search(&mut self, key: KeyEvent) -> Option<Intent> {
        match key.code {
            KeyCode::Esc => {
                self.set_active_cursor(self.search_origin);
                self.mode = Mode::Normal;
                self.input.clear();
                None
            }
            KeyCode::Enter => {
                // Keep the accepted query as the standing search for n/N + the
                // post-accept highlight; an empty query (bare Enter) leaves any
                // prior standing search untouched (Esc-like no-op).
                if !self.input.is_empty() {
                    self.last_search = self.input.clone();
                }
                self.mode = Mode::Normal;
                self.input.clear();
                None
            }
            KeyCode::Backspace => {
                self.input.pop();
                self.run_search();
                self.meaning_intent()
            }
            KeyCode::Char(c) => {
                self.input.push(c);
                self.run_search();
                self.meaning_intent()
            }
            _ => None,
        }
    }

    /// Move the ACTIVE screen's selection with clamping (no wrap). Queue moves
    /// `self.selected`; browse screens move their own cursor.
    fn move_selection(&mut self, delta: i32) {
        // The Find HIT list is not a `Browse`, so `active_browse()` returns None for
        // it off-drill and the queue fallback below would silently move the QUEUE
        // cursor while the visible list sat still. Claim it before that fallback.
        if self.screen == Screen::Find && !self.find.drilling {
            self.find.move_selection(delta);
            return;
        }
        let down = self.server_down();
        if let Some(b) = self.active_browse() {
            b.move_selection(delta, down);
            return;
        }
        self.selected = step_active(self.queue.len(), self.selected, delta, |i| self.queue_active(i));
    }

    /// Whether the music server is unusable right now, so only what is on disk can
    /// play. The rule djg and djq use, read from the same `server` word.
    pub fn server_down(&self) -> bool {
        hypodj_app::view::server_down(self.now.server.as_deref())
    }

    /// Whether queue row `i` is playable and focusable (see [`Browse::active`]).
    pub fn queue_active(&self, i: usize) -> bool {
        let down = self.server_down();
        self.queue
            .get(i)
            .is_some_and(|it| hypodj_app::view::row_active(down, hypodj_app::view::queue_on_disk(it)))
    }

    /// Rest every cursor on an active row. Called whenever what is active can change
    /// under a still hand: a snapshot (the server went away or came back), a listing
    /// landing, a view switch. Online it is a no-op.
    pub fn snap_cursors(&mut self) {
        let down = self.server_down();
        if !down {
            return;
        }
        self.selected = snap_active(self.queue.len(), self.selected, |i| self.queue_active(i));
        self.albums.snap(down);
        self.playlists.snap(down);
        self.find.drill.snap(down);
    }

    /// Whether the row under the cursor of the active list may be played. Offline an
    /// inactive row can only fail, so the play gestures refuse it in words instead.
    fn selection_active(&mut self) -> bool {
        let down = self.server_down();
        if !down {
            return true;
        }
        if self.screen == Screen::Find && !self.find.drilling {
            return true;
        }
        if self.screen == Screen::Dj {
            return true;
        }
        let sel = self.selected;
        match self.active_browse() {
            Some(b) => b.rows.is_empty() || b.active(b.selected, down),
            None => self.queue.is_empty() || self.queue_active(sel),
        }
    }

    fn key_command(&mut self, key: KeyEvent) -> Option<Intent> {
        match key.code {
            KeyCode::Esc => {
                self.mode = Mode::Normal;
                self.input.clear();
                if std::mem::take(&mut self.feedback_line) {
                    self.set_status("Discarded; nothing sent.");
                }
                None
            }
            KeyCode::Backspace => {
                self.input.pop();
                None
            }
            KeyCode::Enter if self.feedback_line => {
                self.feedback_line = false;
                self.mode = Mode::Normal;
                Some(Intent::FeedbackLine(std::mem::take(&mut self.input)))
            }
            KeyCode::Enter => self.submit(),
            KeyCode::Char(c) => {
                self.input.push(c);
                None
            }
            _ => None,
        }
    }

    /// Flip a playback mode against the last snapshot. A stale snapshot can only make
    /// the flip a repeat of the current value (the next idle refresh corrects the
    /// indicator), never set a mode he did not ask about.
    fn toggle_mode(&mut self, m: PlayMode) -> Option<Intent> {
        let line = self.now.modes.toggle_command(m);
        // The words wait for the daemon's OK. Saying them here would claim a
        // flip the server has not accepted yet.
        Some(Intent::Command(line))
    }

    /// Route the typed line through the SAME client route() the CLI uses, so a bare
    /// verb goes to Command and a phrase goes to NL - one routing source.
    fn submit(&mut self) -> Option<Intent> {
        let words: Vec<String> = self.input.split_whitespace().map(str::to_string).collect();
        // `support` and `feedback` are the person going there: intercepted before
        // route(), so a request about money or a message never reaches the translator.
        match words.as_slice() {
            // `:go`: go now on the newest live announcement, whoever made it. Typed,
            // so it is never an Enter meant for the screen. The daemon still decides
            // (a go counts from a listening surface, which dj-gui declares).
            [w] if w == "go" => {
                self.mode = Mode::Normal;
                self.input.clear();
                match self.board.newest_live() {
                    Some(s) => return Some(Intent::Go(s.a.id.clone())),
                    None => {
                        self.set_status("Nothing is counting down.".to_string());
                        return None;
                    }
                }
            }
            [w] if w == "support" => {
                self.mode = Mode::Normal;
                self.input.clear();
                self.open_support();
                return None;
            }
            [w] if w == "egress" => {
                self.mode = Mode::Normal;
                self.input.clear();
                return Some(Intent::EgressOpen(Vec::new()));
            }
            [w] if w == "feedback" => {
                self.mode = Mode::Normal;
                self.input.clear();
                return Some(Intent::Feedback);
            }
            _ => {}
        }
        let action = route(&words);
        self.mode = Mode::Normal;
        self.input.clear();
        match action {
            Action::NowPlaying | Action::Queue => Some(Intent::Refresh),
            // `restore` announces like djc's; `restore list` only reads.
            Action::Command(line) if line == "restore" => Some(Intent::Nl(RESTORE_PHRASE.to_string())),
            Action::Command(line) => Some(Intent::Command(line)),
            Action::Help => {
                self.set_status(not_understood_hint());
                None
            }
            Action::Clear => Some(Intent::Announce(CLEAR_LINE.to_string())),
            Action::RemoveFromLibrary => self.remove_current(),
            Action::FavoriteCurrent => self.favorite_current(),
            Action::Unfavorite { previous } => self.unfavorite(previous),
            Action::ToggleMode(m) => self.toggle_mode(m),
            // Colon Auto stays on daemon `nl` (today's split). Pin overrides below.
            Action::Nl(phrase) => Some(self.nl_intent_for_colon(phrase)),
        }
    }

    /// Colon-line NL: Auto and Rules use daemon `nl`; Claude forces the CC door.
    fn nl_intent_for_colon(&mut self, phrase: String) -> Intent {
        match self.nl_translator {
            NlTranslatorPin::Claude => {
                self.dj_phase = Some("thinking...".to_string());
                Intent::Cc(phrase)
            }
            NlTranslatorPin::Auto | NlTranslatorPin::Rules => Intent::Nl(phrase),
        }
    }

    /// DJ-view NL: Auto and Claude use the CC door; Rules forces daemon `nl`.
    fn nl_intent_for_dj(&mut self, phrase: String) -> Intent {
        match self.nl_translator {
            NlTranslatorPin::Rules => Intent::Nl(phrase),
            NlTranslatorPin::Auto | NlTranslatorPin::Claude => {
                self.dj_phase = Some("thinking...".to_string());
                Intent::Cc(phrase)
            }
        }
    }

    /// Favorite (star) the current track - Ctrl-s, and the typed `fav`/`favorite`
    /// phrase. TOTAL: every playing thing answers, and none of the answers is silence.
    ///
    /// A library `song/<id>` stars itself. A raw stream goes to the daemon's `mark`
    /// verb, which is the only place that holds what the decision needs - the previous
    /// ICY title, the subject ages, the provenance-stamped library match and the heard
    /// ledger - so it stars the local copy when the subject is owned and unambiguous,
    /// records a pointer row when it is not, refuses to pick between two plausible
    /// subjects, and ALWAYS answers with a sentence the worker turns into a banner.
    ///
    /// Deliberately NOT the client-side `match_uri` shortcut this replaced: that starred
    /// silently (nothing on screen changed at all), recorded nothing, and read a match
    /// the client cannot age-check. Nothing playing is still answered here rather than
    /// on a round trip, because the client already knows.
    fn favorite_current(&mut self) -> Option<Intent> {
        match self.now.file.as_deref() {
            Some(uri) if uri.starts_with("song/") => {
                Some(Intent::Command(format!("playlistadd Starred {uri}")))
            }
            Some(_) => Some(Intent::Command("mark".into())),
            None => {
                self.set_status("nothing is playing to favorite");
                None
            }
        }
    }

    /// `unfav` / `unfav previous`: unstar the current track, or the queue entry just
    /// before it, from the snapshot this view already holds.
    fn unfavorite(&mut self, previous: bool) -> Option<Intent> {
        let uri = if previous {
            self.now
                .song
                .and_then(|p| p.checked_sub(1))
                .and_then(|p| self.queue.iter().find(|q| q.pos == p))
                .and_then(|q| q.uri.clone())
        } else {
            self.now.file.clone()
        };
        match uri.as_deref().map(hypodj_client::route::unfavorite_line) {
            Some(Some(line)) => Some(Intent::Command(line)),
            Some(None) => {
                self.set_status("a stream has no favorite to take back");
                None
            }
            None => {
                self.set_status("nothing there to unfavorite");
                None
            }
        }
    }

    /// DJ View input: printable chars build the "ask>" query, Enter submits it,
    /// Esc leaves back to the Queue screen. A blank Enter is a no-op. Enter routes
    /// the phrase through the SAME client route() the ':' command line uses, so a
    /// bare-favorite phrase ("favorite this song") stars the current track here too
    /// instead of falling to the CC translator that has no favorite capability;
    /// anything else stays a CC translation (a DJ query is otherwise never a bare
    /// verb).
    /// The Find screen's key handling. Returns `Some(intent)` when it acted, and
    /// `None` when the caller should fall through to the shared keymap - which only
    /// happens with focus on the results half.
    ///
    /// This deliberately does NOT introduce a fifth `Mode`. `state.mode` stays
    /// `Mode::Normal` throughout, exactly as the Dj screen's `ask>` line does, so
    /// `render_command`'s per-mode caret match and `handle_key`'s mode dispatch need
    /// no new arm.
    fn key_find(&mut self, key: KeyEvent) -> Option<Intent> {
        // The screen-switch keys and help must work here too, resolved through the
        // SINGLE-SOURCE keymap so this screen can never drift from KEYMAP. F-keys are
        // never part of a query, so they switch outright. `?` opens help ONLY on an
        // empty query line, so a literal `?` can still be typed mid-query.
        if let Some(act) = keymap::match_key(key, self.screen) {
            use keymap::Act;
            match act {
                // A digit is query text; only a non-character key (F-key, Shift-Tab)
                // switches from here. Tab stays the query/results focus toggle.
                Act::ScreenQueue
                | Act::ScreenAlbums
                | Act::ScreenArtists
                | Act::ScreenPlaylists
                | Act::ScreenDj
                | Act::ScreenFind
                | Act::ViewPrev
                    if !matches!(key.code, KeyCode::Char(_)) =>
                {
                    return self.apply_act(act)
                }
                Act::HelpToggle if self.find.query.is_empty() => return self.apply_act(act),
                _ => {}
            }
        }
        if self.find.focus == Focus::Results {
            // The results half is an ordinary list: everything falls through to the
            // shared bindings. Only Tab (back to the query) is claimed here.
            return match key.code {
                KeyCode::Tab => {
                    self.find.focus = Focus::Query;
                    None
                }
                // Esc in the results half steps UP the ladder to the query line
                // (out of a drill first). Falling through to the shared BrowseBack
                // would be a silent no-op here, leaving the key feeling dead.
                KeyCode::Esc if !self.find.drilling => {
                    self.find.focus = Focus::Query;
                    None
                }
                _ => None,
            };
        }
        // A Ctrl chord is NEVER query text. crossterm delivers Ctrl-s as
        // `Char('s') + CONTROL`, and the `KeyCode::Char(c)` arm below inspects only the
        // code - so without this the mark gesture silently TYPED an `s` into the query
        // the user was in the middle of writing. A key that corrupts input is worse than
        // a dead one, and the gesture cannot be called total while a screen eats it.
        // Resolved through the SINGLE-SOURCE keymap, so this can never drift from KEYMAP.
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return keymap::match_key(key, self.screen).and_then(|act| self.apply_act(act));
        }
        match key.code {
            // The Esc ladder: out of a drill, then off the query line to the results,
            // then off the screen. Each press makes progress rather than ping-ponging.
            KeyCode::Esc => {
                // The ladder: out of a drill, then off the screen. Each press makes
                // progress rather than ping-ponging between two states.
                if self.find.drilling {
                    self.find.drilling = false;
                    self.find.drill_loading = false;
                    return None;
                }
                self.screen = Screen::Queue;
                Some(Intent::ShowScreen(Screen::Queue))
            }
            KeyCode::Tab => {
                if !self.find.hits.rows.is_empty() {
                    self.find.focus = Focus::Results;
                }
                None
            }
            KeyCode::Backspace => {
                self.find.query.pop();
                None
            }
            // Up/Down walk the query history rather than moving a cursor, because a
            // submit-driven screen has no type-then-arrow-into-results gesture: Enter
            // already lands the cursor on row 0.
            KeyCode::Up => {
                self.find.walk_history(1);
                None
            }
            KeyCode::Down => {
                self.find.walk_history(-1);
                None
            }
            KeyCode::Enter => {
                // The ONE submit path, shared with the menu's "go to artist (search)"
                // so the two cannot drift on history, the in-flight phase or the
                // echoed query.
                let q = self.find.query.trim().to_string();
                self.submit_find(q)
            }
            KeyCode::Char(c) => {
                self.find.query.push(c);
                self.find.history_pos = None;
                None
            }
            _ => None,
        }
    }

    fn key_dj(&mut self, key: KeyEvent) -> Option<Intent> {
        // The Scope::Global view + help bindings must work here too, and they are
        // resolved through the SINGLE-SOURCE keymap (match_key) - NOT hand-written -
        // so the DJ screen can never drift from KEYMAP. Only the four screen-switch
        // Acts and HelpToggle are honored here; every other Global matcher (j/k/p/vol
        // etc.) falls through to be captured as ask-line input, since a DJ query is
        // always typed text. F-keys are never part of an NL query, so switch outright;
        // `?` opens help ONLY on an empty ask line, so a literal `?` can still be typed
        // mid-phrase ("what should I play?").
        if let Some(act) = keymap::match_key(key, self.screen) {
            use keymap::Act;
            match act {
                // A digit is ask-line text; only a non-character key (F-key, Tab,
                // Shift-Tab) switches from here.
                Act::ScreenQueue
                | Act::ScreenAlbums
                | Act::ScreenArtists
                | Act::ScreenPlaylists
                | Act::ScreenDj
                | Act::ScreenFind
                | Act::ViewNext
                | Act::ViewPrev
                    if !matches!(key.code, KeyCode::Char(_)) =>
                {
                    return self.apply_act(act);
                }
                Act::HelpToggle if self.dj_input.is_empty() => {
                    return self.apply_act(act);
                }
                _ => {}
            }
        }
        // A Ctrl chord is NEVER ask-line text - same reason as the Find query line:
        // crossterm delivers Ctrl-s as `Char('s') + CONTROL` and the `KeyCode::Char(c)`
        // arm below inspects only the code, so the mark gesture silently typed an `s`
        // into the phrase being written. Resolved through the SINGLE-SOURCE keymap.
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return keymap::match_key(key, self.screen).and_then(|act| self.apply_act(act));
        }
        match key.code {
            KeyCode::Esc => {
                self.screen = Screen::Queue;
                self.dj_input.clear();
                Some(Intent::ShowScreen(Screen::Queue))
            }
            KeyCode::Backspace => {
                self.dj_input.pop();
                None
            }
            KeyCode::Enter => {
                let phrase = self.dj_input.trim().to_string();
                self.dj_input.clear();
                if phrase.is_empty() {
                    return None;
                }
                self.push_dj_log(format!("> {phrase}"));
                let words: Vec<String> =
                    phrase.split_whitespace().map(str::to_string).collect();
                // Route bare control verbs (favorite/star, play/pause/stop/next/prev,
                // clear) to the DETERMINISTIC client verb path BEFORE Claude - the
                // same spirit as the favorite fix. A queue-manipulation ask that is
                // NOT a bare verb (a fuzzy phrase) still goes to CC. This is the
                // hybrid split: bare verbs never reach the translator (which cannot
                // express favorite/clear and would degrade them to a no-op enqueue).
                match route(&words) {
                    Action::FavoriteCurrent => self.favorite_current(),
            Action::Unfavorite { previous } => self.unfavorite(previous),
                    Action::ToggleMode(m) => self.toggle_mode(m),
                    Action::Command(line) if line == "restore" => Some(Intent::Nl(RESTORE_PHRASE.to_string())),
                    Action::Command(line) => {
                        self.push_dj_log(format!("ok: {line}"));
                        Some(Intent::Command(line))
                    }
                    Action::Clear => Some(Intent::Announce(CLEAR_LINE.to_string())),
                    Action::RemoveFromLibrary => self.remove_current(),
                    Action::NowPlaying | Action::Queue => Some(Intent::Refresh),
                    Action::Help => {
                        self.push_dj_log(not_understood_hint());
                        None
                    }
                    // A fuzzy phrase -> CC under Auto/Claude; daemon `nl` under Rules.
                    Action::Nl(phrase) => Some(self.nl_intent_for_dj(phrase)),
                }
            }
            KeyCode::Char(c) => {
                self.dj_input.push(c);
                None
            }
            _ => None,
        }
    }

    pub fn set_status(&mut self, msg: impl Into<String>) {
        self.status_msg = Some(msg.into());
        self.status_state = None;
        self.status_parts.clear();
    }

    pub fn set_reply(&mut self, reply: hypodj_client::spoken::Reply) {
        self.status_parts = reply.parts.clone();
        self.status_state = match reply.parts.as_slice() {
            [only] => Some(only.state),
            _ => None,
        };
        self.status_msg = Some(reply.text());
    }

    pub fn clear_status(&mut self) {
        self.status_msg = None;
        self.status_state = None;
        self.status_parts.clear();
    }

    /// Append one line to the DJ scrollback, bounding it so a long session never
    /// grows without limit. Pure (no IO) - folded by the render thread on a CC frame.
    pub fn push_dj_log(&mut self, line: String) {
        self.dj_log.push(DjEntry::Text(line));
        self.trim_dj_log();
    }

    pub fn push_spoken(&mut self, spoken: hypodj_style::Spoken) {
        self.dj_log.push(DjEntry::Spoken(spoken));
        self.trim_dj_log();
    }

    fn trim_dj_log(&mut self) {
        const MAX_DJ_LOG: usize = 200;
        if self.dj_log.len() > MAX_DJ_LOG {
            let drop = self.dj_log.len() - MAX_DJ_LOG;
            self.dj_log.drain(0..drop);
        }
    }

}

#[cfg(test)]
mod tests {

    #[test]
    fn step_active_lands_on_the_nearest_active_row_short_of_a_greyed_target() {
        assert_eq!(step_active(10, 0, 5, |i| i == 2), 2);
        assert_eq!(step_active(10, 9, -5, |i| i == 7), 7);
        assert_eq!(step_active(10, 0, 5, |i| i == 0), 0);
        assert_eq!(step_active(10, 0, 5, |i| i == 6), 6);
    }

    /// Every key `?` advertises for a view must DO something in that view: pressed in a
    /// prepared state, it either returns an intent or changes what the user can see.
    /// This is the drift guard for [`keymap::VIEW_KEYS`], whose rows describe dispatch
    /// arms written by hand (the ask line, the query line, the card's scroll).
    #[test]
    fn view_keys_each_do_something_in_their_view() {
        use crate::keymap::{HelpView, KeyMatch, VIEW_KEYS};
        fn prepared(view: HelpView) -> TuiState {
            let mut s = TuiState::new();
            match view {
                HelpView::Dj => {
                    s.screen = Screen::Dj;
                    s.dj_input = "ab".into();
                }
                HelpView::Find => {
                    s.screen = Screen::Find;
                    s.find.query = "ab".into();
                    s.find.history = vec!["x".into(), "y".into(), "z".into()];
                    s.find.history_pos = Some(1);
                    s.find.hits.rows = vec![crate::find::FindRow {
                        kind: crate::find::FindKind::Song,
                        label: "Sweden".into(),
                        uri: "song/s1".into(),
                        trailer: String::new(),
                        song_count: None,
                        album_uri: None,
                        artist_uri: None,
                        artist: None,
                    }];
                }
                HelpView::Info => {
                    s.card = Some(vec![("title".into(), "Loro".into())]);
                    s.card_scroll.max.set(30);
                    s.card_scroll.scroll = 15;
                }
                _ => {}
            }
            s
        }
        fn seen(s: &TuiState) -> String {
            format!(
                "{:?}|{}|{}|{:?}|{:?}|{}|{}|{}",
                s.screen,
                s.dj_input,
                s.find.query,
                s.find.focus,
                s.find.history_pos,
                s.card.is_some(),
                s.card_scroll.scroll,
                s.help_open
            )
        }
        let mut checked = 0;
        for v in VIEW_KEYS {
            for m in v.matchers {
                let key = match *m {
                    KeyMatch::Char(c) => ch(c),
                    KeyMatch::Ctrl(c) => KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL),
                    KeyMatch::Code(code) => KeyEvent::new(code, KeyModifiers::NONE),
                };
                let mut s = prepared(v.view);
                let before = seen(&s);
                let intent = s.handle_key(key);
                assert!(
                    intent.is_some() || seen(&s) != before,
                    "{:?} key {m:?} ({}) does nothing in its own view",
                    v.view,
                    v.keys
                );
                checked += 1;
            }
        }
        assert!(checked > 10, "the table is exercised: {checked}");
    }

    /// Offline, only what the mirror holds is active: the cursor rests on and steps
    /// between held rows, skipping the rest, and a play gesture on an inactive row is
    /// refused in words. Online nothing changes.
    #[test]
    fn a_browse_song_row_carries_its_starred_mark() {
        // Issue 23: the menu reads the row's state, so the parse must keep it.
        let pairs: Vec<(String, String)> = vec![
            ("file".into(), "song/1".into()), ("X-Starred".into(), "1".into()),
            ("file".into(), "song/2".into()),
        ];
        let rows = parse_browse(&pairs);
        assert!(rows[0].starred, "the starred song keeps its mark");
        assert!(!rows[1].starred, "no pair, no mark");
    }

    #[test]
    fn offline_the_cursor_skips_rows_the_mirror_does_not_hold() {
        let mut s = TuiState::new();
        s.screen = Screen::Albums;
        let row = |uri: &str| BrowseRow {
            label: uri.into(), uri: uri.into(), is_dir: true, song_count: Some(3),
            artist: None, album_uri: None, artist_uri: None, on_disk: None, starred: false,
        };
        s.albums.apply(
            vec![row("album/a"), row("album/b"), row("album/c"), row("album/d")],
            "albums".into(),
            "Albums".into(),
        );
        s.albums.held_known = true;
        s.albums.held = [("album/b".to_string(), 3), ("album/d".to_string(), 1)].into_iter().collect();

        // Online: every row is active, plain moves.
        s.handle_key(ch('j'));
        assert_eq!(s.albums.selected, 1);
        s.albums.selected = 0;

        // The server goes away: the cursor rests on the first held album.
        s.apply_now(NowPlaying { server: Some("unreachable".into()), ..NowPlaying::default() });
        assert_eq!(s.albums.selected, 1, "snapped off the stream-only row");
        s.handle_key(ch('j'));
        assert_eq!(s.albums.selected, 3, "j skips album/c");
        s.handle_key(ch('j'));
        assert_eq!(s.albums.selected, 3, "nothing held below: stays");
        s.handle_key(ch('k'));
        assert_eq!(s.albums.selected, 1, "k skips album/c back");
        s.handle_key(ch('g'));
        assert_eq!(s.albums.selected, 1, "top is the first held row");
        s.handle_key(ch('G'));
        assert_eq!(s.albums.selected, 3, "bottom is the last held row");

        // Song rows answer from their own X-Offline.
        let rows = parse_browse(&[
            ("file".into(), "song/1".into()), ("X-Offline".into(), "0".into()),
            ("file".into(), "song/2".into()), ("X-Offline".into(), "1".into()),
            ("file".into(), "song/3".into()),
        ]);
        assert_eq!(rows.iter().map(|r| r.on_disk).collect::<Vec<_>>(), vec![Some(false), Some(true), None]);

        // Nothing held at all: the cursor stays and Enter refuses instead of failing.
        s.albums.held.clear();
        s.albums.selected = 0;
        assert_eq!(s.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)), None);
        assert!(
            s.status_msg.as_deref().is_some_and(|m| m.contains("not on disk")),
            "refused in words: {:?}",
            s.status_msg
        );
    }

    #[test]
    fn offline_the_queue_cursor_skips_stream_only_rows() {
        let mut s = TuiState::new();
        let q = |pos: usize, held: Option<&str>| QueueItem {
            pos,
            title: format!("t{pos}"),
            artist: None,
            uri: Some(format!("song/{pos}")),
            album_uri: None,
            artist_uri: None,
            details: held.map(|h| vec![("X-Offline".to_string(), h.to_string())]).unwrap_or_default(),
        };
        s.apply_snapshot(
            NowPlaying { server: Some("no-network".into()), ..NowPlaying::default() },
            vec![q(0, Some("0")), q(1, Some("1")), q(2, None), q(3, Some("1"))],
        );
        assert_eq!(s.selected, 1, "snapped onto the first held track");
        s.handle_key(ch('j'));
        assert_eq!(s.selected, 3, "unknown availability while down is inactive too");
    }

    /// The grid keys the help advertises are the ones `key_grid` dispatches from.
    #[test]
    fn grid_keys_each_move_the_cover_cursor() {
        use crate::keymap::{KeyMatch, GRID_KEYS};
        for g in GRID_KEYS {
            for m in g.matchers {
                let key = match *m {
                    KeyMatch::Char(c) => ch(c),
                    KeyMatch::Ctrl(c) => KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL),
                    KeyMatch::Code(code) => KeyEvent::new(code, KeyModifiers::NONE),
                };
                let key = KeyEvent::new(key.code, key.modifiers | g.with);
                assert_eq!(crate::keymap::grid_action(key), Some(g.does), "{m:?}");
            }
        }
        // A Ctrl-arrow is not a grid key.
        assert_eq!(
            crate::keymap::grid_action(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL)),
            None
        );
    }

    #[test]
    fn a_recognized_track_on_the_same_stream_cover_keeps_the_cover() {
        // NTS: the stream cover url is the show image for the whole show while
        // songrec names each track in turn (Artist/Album change, cover does not).
        let mut s = TuiState::new();
        s.now.file = Some("http://stream-relay-geo.ntslive.net/stream".into());
        s.now.cover = Some("https://media.ntslive.co.uk/show.jpeg".into());
        s.now.artist = Some("The Blue Nile".into());
        s.now.album = Some("High".into());
        s.art = Some(crate::art::AlbumArt::for_test_solid([1, 2, 3]));
        s.art_album = Some(s.album_identity());
        s.now.artist = Some("Tara Clerkin Trio".into());
        s.now.album = Some("Somewhere Good".into());
        assert!(s.art_for_now().is_some(), "the next identified track keeps the stream's cover");
    }

    #[test]
    fn stream_to_stream_drops_the_previous_stations_cover() {
        let mut s = TuiState::new();
        s.now.file = Some("https://a.example/live".into());
        s.now.cover = Some("https://a.example/a.jpg".into());
        s.art = Some(crate::art::AlbumArt::for_test_solid([1, 2, 3]));
        s.art_album = Some(s.album_identity());
        assert!(s.art_for_now().is_some(), "a station draws its own cover");
        s.now.file = Some("https://b.example/live".into());
        s.now.cover = Some("https://b.example/b.jpg".into());
        assert!(s.art_for_now().is_none(), "station B must not wear station A's cover");
    }

    #[test]
    fn compilation_track_artist_change_keeps_the_album_cover() {
        let mut s = TuiState::new();
        s.now.file = Some("song/1".into());
        s.now.album_uri = Some("album/7".into());
        s.now.album = Some("Hits".into());
        s.now.artist = Some("Artist One".into());
        s.art = Some(crate::art::AlbumArt::for_test_solid([1, 2, 3]));
        s.art_album = Some(s.album_identity());
        s.now.file = Some("song/2".into());
        s.now.artist = Some("Artist Two".into());
        assert!(s.art_for_now().is_some(), "same album uri keeps its cover across artists");
        s.now.album_uri = Some("album/8".into());
        assert!(s.art_for_now().is_none(), "another album drops it");
    }

    #[test]
    fn live_elapsed_advances_only_while_playing_and_stops_at_the_end() {
        let mut st = TuiState::new();
        st.now = NowPlaying {
            state: Some("play".into()),
            elapsed: Some(10.0),
            duration: Some(12.0),
            ..Default::default()
        };
        let t0 = Instant::now();
        st.now_at = Some(t0);
        assert_eq!(st.live_elapsed(t0), Some(10.0));
        assert_eq!(st.live_elapsed(t0 + Duration::from_secs(1)), Some(11.0));
        assert_eq!(st.live_elapsed(t0 + Duration::from_secs(9)), Some(12.0), "capped");
        st.now.state = Some("pause".into());
        assert_eq!(st.live_elapsed(t0 + Duration::from_secs(5)), Some(10.0), "paused holds");
        st.now.elapsed = None;
        assert_eq!(st.live_elapsed(t0), None);
    }

    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn key(c: KeyCode) -> KeyEvent {
        KeyEvent::new(c, KeyModifiers::NONE)
    }

    fn ch(c: char) -> KeyEvent {
        key(KeyCode::Char(c))
    }

    #[test]
    fn artists_root_names_each_artist_and_enter_opens_it() {
        let pairs: Vec<(String, String)> = [
            ("directory", "artist/ar-1"),
            ("Artist", "Kalabrese"),
            ("directory", "artist/ar-2"),
            ("Artist", "Tosca"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let rows = parse_browse(&pairs);
        let labels: Vec<_> = rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(labels, ["Kalabrese", "Tosca"], "an artist row reads as its name");
        assert!(rows.iter().all(|r| r.is_dir));
        let mut s = TuiState::new();
        assert_eq!(s.handle_key(ch('3')), Some(Intent::ShowScreen(Screen::Artists)));
        s.artists.apply(rows, "artists".into(), "Artists".into());
        s.artists.selected = 1;
        // No `add artist/<id>` exists, so Enter opens the artist rather than ACKing.
        assert_eq!(s.handle_key(key(KeyCode::Enter)), Some(Intent::BrowseInto("artist/ar-2".into())));
    }

    #[test]
    fn tab_and_digits_walk_the_views_and_the_f_keys_say_once_that_they_are_going() {
        let mut s = TuiState::new();
        assert_eq!(s.screen, Screen::Queue);
        s.handle_key(key(KeyCode::Tab));
        assert_eq!(s.screen, Screen::Albums, "Tab is the next view");
        s.handle_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
        assert_eq!(s.screen, Screen::Queue, "Shift-Tab the previous");
        s.handle_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
        assert_eq!(s.screen, Screen::Find, "and it wraps");
        s.screen = Screen::Queue;
        s.handle_key(ch('3'));
        assert_eq!(s.screen, Screen::Artists, "a digit jumps");
        s.handle_key(ch('4'));
        assert_eq!(s.screen, Screen::Playlists);
        // The old names still work, and the first one says so once.
        s.handle_key(key(KeyCode::F(2)));
        assert_eq!(s.screen, Screen::Albums);
        assert!(s.status_msg.as_deref().is_some_and(|m| m.contains("Tab")), "{:?}", s.status_msg);
        s.handle_key(key(KeyCode::F(1)));
        assert_eq!(s.screen, Screen::Queue);
        assert_eq!(s.status_msg, None, "said once, not every press");
        // On the DJ view a digit is part of the sentence, not a jump.
        s.handle_key(key(KeyCode::F(5)));
        s.handle_key(ch('3'));
        assert_eq!(s.screen, Screen::Dj);
        assert_eq!(s.dj_input, "3");
        s.handle_key(key(KeyCode::Tab));
        assert_eq!(s.screen, Screen::Find, "Tab leaves the DJ view");
        // On Find a digit is query text too.
        s.handle_key(ch('5'));
        assert_eq!(s.find.query, "5");
    }

    #[test]
    fn u_and_shift_u_go_straight_to_the_daemon() {
        // Neither is interpreted here. The daemon owns the refusal (it checks the
        // world key), and every refusal it makes is loud - so a stale offer answers
        // with a sentence rather than with a key that quietly did nothing.
        let mut s = TuiState::new();
        assert_eq!(s.handle_key(ch('u')), Some(Intent::Command("undo".into())));
        assert_eq!(s.handle_key(ch('U')), Some(Intent::Command("journal".into())));
    }

    #[test]
    fn the_arcs_panel_replays_a_keyed_row_and_closes() {
        let mut s = TuiState::new();
        assert_eq!(s.handle_key(ch('a')), Some(Intent::Command("arc all".into())));
        s.open_arcs(
            vec![
                ("Warm Room".into(), "Warm Room: 9 kept of 10 | night".into()),
                ("session 1".into(), "[1] evening 2026-11-28 21:00-23:10, ...".into()),
            ],
            vec![],
        );
        assert!(s.heard_open && s.panel == Panel::Arcs);
        assert!(s.heard_lines[0].starts_with("1  Warm Room"), "{:?}", s.heard_lines);
        // A digit with no row behind it does nothing and keeps the panel up.
        assert_eq!(s.handle_key(ch('7')), None);
        assert!(s.heard_open);
        assert_eq!(s.handle_key(ch('2')), Some(Intent::Command("arc play session 1".into())));
        assert!(!s.heard_open, "the panel gets out of the way of the replay");
        s.open_arcs(vec![("Warm Room".into(), "x".into())], vec![]);
        assert_eq!(s.handle_key(ch('1')), Some(Intent::Command("arc play \"Warm Room\"".into())));
    }

    #[test]
    fn each_read_back_panel_is_closed_by_its_own_letter() {
        let mut s = TuiState::new();
        s.open_journal(vec!["[ 12]  4s  mpd  added 3".to_string()]);
        assert_eq!(s.panel, Panel::Journal);
        // `t` is the LEDGER's letter; it must not close the journal, and it must not
        // leak through to the daemon either.
        assert_eq!(s.handle_key(ch('t')), None);
        assert!(s.heard_open, "the wrong letter neither closes nor acts");
        assert_eq!(s.handle_key(ch('U')), None);
        assert!(!s.heard_open);
        // And symmetrically for the ledger.
        s.open_heard(vec!["3 marks, oldest first".to_string()]);
        assert_eq!(s.panel, Panel::Marks);
        assert_eq!(s.handle_key(ch('U')), None);
        assert!(s.heard_open);
        assert_eq!(s.handle_key(ch('t')), None);
        assert!(!s.heard_open);
        // Esc and q still close either one.
        s.open_journal(vec!["x".to_string()]);
        assert_eq!(s.handle_key(key(KeyCode::Esc)), None);
        assert!(!s.heard_open);
    }

    #[test]
    fn favorite_current_marks_a_stream_and_never_goes_silent() {
        // THE gesture. A stream has no star surface of its own, and the client holds
        // none of what the subject decision needs (the previous ICY title, the ages, the
        // provenance-stamped match, the ledger) - so every stream shape goes to the
        // daemon's `mark`, which always answers with a sentence.
        let mut s = TuiState::default();
        s.now.file = Some("https://stream.example/live".into());
        assert_eq!(
            s.favorite_current(),
            Some(Intent::Command("mark".into())),
            "a stream marks rather than refusing - this WAS the silent no-op"
        );
        assert!(s.status_msg.is_none(), "no client-side refusal is invented");

        // A stream with a recognized library match goes the SAME way. The old
        // client-side `match_uri` shortcut starred it silently, recorded nothing, and
        // could not age-check the match; `mark` stars the owned copy AND says so.
        let mut s = TuiState::default();
        s.now.file = Some("https://stream.example/live".into());
        s.now.match_uri = Some("song/s7".into());
        assert_eq!(s.favorite_current(), Some(Intent::Command("mark".into())));

        // A library song still stars itself, ignoring any match uri.
        let mut s = TuiState::default();
        s.now.file = Some("song/lib1".into());
        s.now.match_uri = Some("song/other".into());
        assert_eq!(
            s.favorite_current(),
            Some(Intent::Command("playlistadd Starred song/lib1".into()))
        );

        // Nothing playing is answered HERE rather than on a round trip - the client
        // already knows - but it is still answered, never silence.
        let mut s = TuiState::default();
        assert_eq!(s.favorite_current(), None);
        assert_eq!(s.status_msg.as_deref(), Some("nothing is playing to favorite"));
    }

    /// Guilherme's report: `O` offered "unstar" while `o` on the SAME song's queue row
    /// offered "star". Starring changes no queue version, so the refresh after it
    /// re-reads only `currentsong` and the queue row kept the mark it was fetched with.
    /// Both menus must read the one truth, on either path (refresh or confirmed write).
    #[test]
    fn o_on_the_playing_queue_row_agrees_with_o_after_a_star() {
        let mut s = TuiState::default();
        let playing = |on: bool| NowPlaying {
            file: Some("song/1".into()),
            title: Some("t1".into()),
            starred: on,
            ..NowPlaying::default()
        };
        s.apply_snapshot(playing(false), vec![item(0), item(1)]);
        s.selected = 1;
        assert!(!s.cursor_target().unwrap().starred);
        // The star landed; the version-gated refresh carries `currentsong` only.
        s.apply_now(playing(true));
        assert!(s.now_target().unwrap().starred, "O sees the fresh heart");
        assert!(s.cursor_target().unwrap().starred, "o on the same song's queue row agrees");
        // And back, through a confirmed unstar before any re-read.
        s.starred.insert("song/1".into(), false);
        assert!(!s.now_target().unwrap().starred);
        assert!(!s.cursor_target().unwrap().starred);
    }

    fn item(pos: usize) -> QueueItem {
        QueueItem {
            pos,
            title: format!("t{pos}"),
            artist: None,
            uri: Some(format!("song/{pos}")),
            album_uri: None,
            artist_uri: None,
            details: Vec::new(),
        }
    }

    fn cmd(s: &str) -> Intent {
        Intent::Command(s.to_string())
    }

    #[test]
    fn coalesce_sums_a_held_scrub_burst_into_one_seek() {
        // A held Space burst: five +5 scrubs collapse to a single +25 seek, so the
        // player jumps once instead of draining five queued seeks after release.
        let batch = (0..5).map(|_| cmd("seekcur +5")).collect();
        assert_eq!(coalesce_intents(batch), vec![cmd("seekcur +25")]);
        // Mixed directions net out (held back then forward).
        let batch = vec![cmd("seekcur -5"), cmd("seekcur -5"), cmd("seekcur +5")];
        assert_eq!(coalesce_intents(batch), vec![cmd("seekcur -5")]);
        // A net-zero burst emits nothing (no spurious seek).
        assert_eq!(coalesce_intents(vec![cmd("seekcur +5"), cmd("seekcur -5")]), vec![]);
    }

    #[test]
    fn coalesce_collapses_a_held_radio_burst_to_one_gesture() {
        // `r` is a GLOBAL auto-repeating binding: resting a finger on it delivers a
        // Repeat stream, and every one of those would otherwise be a separate seed
        // resolve on the daemon. Holding it is ONE press.
        let batch = (0..8).map(|_| cmd("radio song/abc")).collect();
        assert_eq!(coalesce_intents(batch), vec![cmd("radio song/abc")]);
        // Two DIFFERENT radio gestures are two gestures, and a repeat that resumes
        // after another action is a new press, not a duplicate to swallow.
        let batch = vec![cmd("radio song/a"), cmd("radio song/b"), cmd("next"), cmd("radio song/b")];
        assert_eq!(
            coalesce_intents(batch),
            vec![cmd("radio song/a"), cmd("radio song/b"), cmd("next"), cmd("radio song/b")],
        );
        // And a held `>` still means N skips - only radio is idempotent.
        let batch = vec![cmd("next"), cmd("next")];
        assert_eq!(coalesce_intents(batch), vec![cmd("next"), cmd("next")]);
    }

    #[test]
    fn wake_gate_collapses_a_storm_to_one_refresh() {
        // First wake with nothing in flight -> start a refresh.
        assert!(wake_wants_refresh(false));
        // A wake while a refresh is already in flight -> dropped (storm collapses).
        assert!(!wake_wants_refresh(true));
    }

    #[test]
    fn stale_resp_dropped_below_current_epoch() {
        // A response from before a reconnect (older epoch) is stale.
        assert!(resp_is_stale(0, 1));
        // Same-epoch and future-epoch responses are live.
        assert!(!resp_is_stale(1, 1));
        assert!(!resp_is_stale(2, 1));
    }

    #[test]
    fn coalesce_preserves_order_around_non_scrub() {
        // Non-scrub intents pass through in order; a scrub run flushes as one seek
        // before the next distinct action. Absolute setvol is NOT a relative scrub.
        let batch = vec![
            cmd("seekcur +5"),
            cmd("seekcur +5"),
            cmd("knob down"),
            cmd("seekcur -5"),
            cmd("setvol 40"),
        ];
        assert_eq!(
            coalesce_intents(batch),
            vec![cmd("seekcur +10"), cmd("knob down"), cmd("seekcur -5"), cmd("setvol 40")],
        );
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    #[test]
    fn apply_snapshot_sets_and_clamps_selected() {
        let mut s = TuiState::new();
        s.apply_snapshot(NowPlaying::default(), vec![item(0), item(1), item(2)]);
        s.selected = 2;
        // Queue shrinks to 1 item -> selected clamps down to 0.
        s.apply_snapshot(NowPlaying::default(), vec![item(0)]);
        assert_eq!(s.queue.len(), 1);
        assert_eq!(s.selected, 0);
        // Empty queue -> selected 0.
        s.apply_snapshot(NowPlaying::default(), vec![]);
        assert_eq!(s.selected, 0);
    }

    fn live(id: &str, say: &str) -> hypodj_client::announce::Announcement {
        hypodj_client::announce::Announcement {
            id: id.into(),
            state: "announced".into(),
            kind: "playback".into(),
            say: say.into(),
            at: "2026-12-15T21:04:13Z".into(),
            in_secs: 5,
            ..Default::default()
        }
    }

    #[test]
    fn dj_screen_writes_announcements_and_settles_into_the_chat() {
        let mut s = TuiState::new();
        s.screen = Screen::Dj;
        s.absorb_announcements(vec![live("nl-a1", "add 5 calmer tracks")], true, false);
        assert!(s.dj_log.iter().any(|l| l.contains("announced: add 5 calmer tracks in 5 s")), "{:?}", s.dj_log);
        let mut done = live("nl-a1", "add 5 calmer tracks");
        done.state = "acted".into();
        done.result = vec!["added 5 tracks".into()];
        s.absorb_announcements(vec![done], false, false);
        assert!(s.dj_log.iter().any(|l| l.contains("added 5 tracks")), "{:?}", s.dj_log);
        // On a non-DJ screen the strip carries it and the chat stays untouched.
        let mut q = TuiState::new();
        q.absorb_announcements(vec![live("nl-b2", "clear the whole queue")], true, false);
        assert!(q.dj_log.is_empty());
        assert_eq!(q.board.newest_live().unwrap().a.id, "nl-b2");
    }

    #[test]
    fn normal_transport_keys() {
        let mut s = TuiState::new();
        // Space is enqueue-selected (Queue: no-op); Backspace is a safe no-op.
        assert_eq!(s.handle_key(ch(' ')), None);
        assert_eq!(s.handle_key(key(KeyCode::Backspace)), None);
        // Pause on bare `p`.
        assert_eq!(s.handle_key(ch('p')), Some(Intent::Command("pause".into())));
        // `<`/`>` are prev/next.
        assert_eq!(s.handle_key(ch('<')), Some(Intent::Command("previous".into())));
        assert_eq!(s.handle_key(ch('>')), Some(Intent::Command("next".into())));
        assert_eq!(s.handle_key(ch('q')), Some(Intent::Quit));
        // Bare b/f are freed - no transport. Bare n/N are the repeat-search jumps:
        // with no standing search they are inert no-ops (return None, cursor put).
        assert_eq!(s.handle_key(ch('n')), None);
        assert_eq!(s.handle_key(ch('N')), None);
        assert_eq!(s.handle_key(ch('b')), None);
        assert_eq!(s.handle_key(ch('f')), None);
    }

    #[test]
    fn dj_view_honors_global_view_and_help_bindings() {
        let mut s = TuiState::new();
        s.screen = Screen::Dj;
        // F-keys switch views even from the DJ screen (Scope::Global, never NL text).
        assert_eq!(s.handle_key(key(KeyCode::F(2))), Some(Intent::ShowScreen(Screen::Albums)));
        assert_eq!(s.screen, Screen::Albums);
        // Back into DJ; `?` on an EMPTY ask line opens help.
        s.screen = Screen::Dj;
        assert!(s.dj_input.is_empty());
        assert_eq!(s.handle_key(ch('?')), None);
        assert!(s.help_open);
        // Close help, then a `?` typed mid-phrase is captured as input, not help.
        s.help_open = false;
        s.screen = Screen::Dj;
        s.handle_key(ch('w'));
        s.handle_key(ch('?'));
        assert!(!s.help_open, "? mid-phrase is text, not a help toggle");
        assert_eq!(s.dj_input, "w?");
    }

    #[test]
    fn dj_screen_all_f_keys_dispatch_via_match_key() {
        // Every F1-F6 switch resolves through the SINGLE-SOURCE keymap (match_key) even
        // from the DJ screen, so the Global view keys are alive on every screen and can
        // never drift from KEYMAP.
        for (fk, want) in [
            (KeyCode::F(1), Screen::Queue),
            (KeyCode::F(2), Screen::Albums),
            (KeyCode::F(3), Screen::Artists),
            (KeyCode::F(4), Screen::Playlists),
            (KeyCode::F(6), Screen::Find),
        ] {
            let mut s = TuiState::new();
            s.screen = Screen::Dj;
            assert_eq!(s.handle_key(key(fk)), Some(Intent::ShowScreen(want)));
            assert_eq!(s.screen, want);
        }
    }




    #[test]
    fn radio_starts_from_every_row_kind_that_has_an_id() {
        use crate::find::{FindKind, FindRow, Focus};
        let hit = |kind: FindKind, label: &str, uri: &str| FindRow {
            kind,
            label: label.into(),
            uri: uri.into(),
            trailer: String::new(),
            song_count: None,
            album_uri: None, artist_uri: None,
            artist: None,
        };
        // The Find HIT list: all three kinds seed. The ARTIST row's first working
        // action - Enter emits an Enqueue the daemon rejects outright.
        let mut s = TuiState::new();
        s.screen = Screen::Find;
        s.find.focus = Focus::Results;
        s.find.hits.rows = vec![
            hit(FindKind::Artist, "El Waili", "artist/a1"),
            hit(FindKind::Album, "Volume Alpha", "album/b1"),
            hit(FindKind::Song, "Sweden", "song/s1"),
        ];
        assert_eq!(s.handle_key(ch('r')), Some(cmd("radio artist/a1")));
        assert_eq!(s.status_msg.as_deref(), Some("radio from El Waili"));
        s.find.selected = 1;
        assert_eq!(s.handle_key(ch('r')), Some(cmd("radio album/b1")));
        s.find.selected = 2;
        assert_eq!(s.handle_key(ch('r')), Some(cmd("radio song/s1")));

        // A Find DRILL row is an ordinary browse row and seeds the same way.
        s.find.drilling = true;
        s.find.drill.rows = vec![brow("Sweden", "song/s9", false)];
        assert_eq!(s.handle_key(ch('r')), Some(cmd("radio song/s9")));

        // Albums: an album dir row and a song row both seed.
        let mut s = TuiState::new();
        s.screen = Screen::Albums;
        s.albums.rows = vec![brow("Volume Alpha", "album/b1", true), brow("Sweden", "song/s1", false)];
        assert_eq!(s.handle_key(ch('r')), Some(cmd("radio album/b1")));
        s.albums.selected = 1;
        assert_eq!(s.handle_key(ch('r')), Some(cmd("radio song/s1")));

        // Queue: the row under the cursor, never the playing track.
        let mut s = TuiState::new();
        s.apply_snapshot(NowPlaying::default(), vec![item(0), item(1)]);
        s.selected = 1;
        assert_eq!(s.handle_key(ch('r')), Some(cmd("radio song/1")));
    }

    #[test]
    fn enter_on_a_shelf_row_opens_it_instead_of_queueing() {
        // `add list/newest` is ACKed "unsupported uri"; a shelf is a menu, so Enter opens it.
        for uri in ["list/newest", "shelf/Jazz", "Shelves"] {
            let mut s = TuiState::new();
            s.screen = Screen::Albums;
            s.albums.rows = vec![brow("shelf", uri, true)];
            let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
            assert_eq!(s.handle_key(enter), Some(Intent::BrowseInto(uri.into())), "{uri}");
        }
    }

    #[test]
    fn radio_on_an_unseedable_row_says_why_instead_of_acting() {
        // A row with no library id must never emit a command the daemon would ACK, and
        // must never be a dead key either: each case states its own reason.
        let mut s = TuiState::new();
        // Albums: a smart-list dir row has no id to seed from.
        s.screen = Screen::Albums;
        s.albums.rows = vec![brow("newest", "list/newest", true)];
        assert_eq!(s.handle_key(ch('r')), None);
        assert_eq!(s.status_msg.as_deref(), Some("can't start a radio from a shelf"));
        // Queue: a stream row.
        let mut s = TuiState::new();
        s.apply_snapshot(NowPlaying::default(), vec![item(0)]);
        s.queue[0].uri = Some("http://stream.example/live".into());
        assert_eq!(s.handle_key(ch('r')), None);
        assert_eq!(s.status_msg.as_deref(), Some("that row is a stream, can't start a radio"));
        // Playlists: the row is a NAME, not a uri.
        let mut s = TuiState::new();
        s.screen = Screen::Playlists;
        s.playlists.rows = vec![brow("Starred", "Starred", false)];
        assert_eq!(s.handle_key(ch('r')), None);
        assert_eq!(s.status_msg.as_deref(), Some("can't start a radio from a playlist"));
        // An empty list still answers rather than feeling dead.
        let mut s = TuiState::new();
        assert_eq!(s.handle_key(ch('r')), None);
        assert_eq!(s.status_msg.as_deref(), Some("nothing here to start a radio from"));
    }

    #[test]
    fn radio_over_the_find_hits_never_moves_the_queue_cursor() {
        // THE per-screen-helper trap: the hit list is not a `Browse`, so a resolver
        // that consulted active_browse() first would fall through to the QUEUE row and
        // start a radio from something the user is not even looking at.
        use crate::find::{FindKind, FindRow, Focus};
        let mut s = TuiState::new();
        s.apply_snapshot(NowPlaying::default(), vec![item(0), item(1)]);
        s.screen = Screen::Find;
        s.find.focus = Focus::Results;
        s.find.hits.rows = vec![FindRow {
            kind: FindKind::Song,
            label: "Sweden".into(),
            uri: "song/s1".into(),
            trailer: String::new(),
            song_count: None,
            album_uri: None, artist_uri: None,
            artist: None,
        }];
        assert_eq!(s.handle_key(ch('r')), Some(cmd("radio song/s1")), "the HIT row, not song/0");
        assert_eq!(s.selected, 0, "and the queue cursor never moved");
    }

    #[test]
    fn r_is_a_letter_on_an_input_line_never_a_gesture() {
        // On the Find query line and the DJ ask line `r` is text a user is typing; the
        // route to the verb from there is the `:`/ask line itself.
        let mut s = TuiState::new();
        s.screen = Screen::Find;
        assert_eq!(s.handle_key(ch('r')), None);
        assert_eq!(s.find.query, "r");
        let mut s = TuiState::new();
        s.screen = Screen::Dj;
        assert_eq!(s.handle_key(ch('r')), None);
        assert_eq!(s.dj_input, "r");
    }

    #[test]
    fn the_colon_line_routes_radio_through_the_shared_router() {
        // One routing source with the CLI: `:radio` is the bare gesture, and the
        // keywords pass through verbatim.
        let mut s = TuiState::new();
        s.mode = Mode::Command;
        s.input = "radio".into();
        assert_eq!(s.handle_key(key(KeyCode::Enter)), Some(cmd("radio")));
        s.mode = Mode::Command;
        s.input = "radio off".into();
        assert_eq!(s.handle_key(key(KeyCode::Enter)), Some(cmd("radio off")));
    }

    #[test]
    fn a_lost_connection_stops_the_find_spinner_but_keeps_the_hits() {
        use crate::find::{FindKind, FindRow};
        let mut s = TuiState::new();
        s.screen = Screen::Find;
        s.find.phase = crate::find::Phase::Loading("c418".into());
        s.find.hits.rows = vec![FindRow {
            kind: FindKind::Song, label: "Sweden".into(), uri: "song/1".into(),
            trailer: String::new(), song_count: None, album_uri: None, artist_uri: None,
            artist: None,
        }];
        s.mark_disconnected();
        // The outstanding query can never land on the dead socket, so the spinner
        // would otherwise turn forever.
        assert!(matches!(s.find.phase, crate::find::Phase::Done), "spinner stopped");
        assert_eq!(s.find.hits.rows.len(), 1, "the hits are a truthful snapshot - kept");
        assert!(!s.find.drill.loaded, "the drill was fetched on the dead socket");
    }

    #[test]
    fn the_find_query_underlines_its_own_hits_without_a_standing_slash_search() {
        let mut s = TuiState::new();
        s.screen = Screen::Find;
        s.find.submitted = "c418".into();
        assert_eq!(s.highlight_query(), "c418");
        // A live `/` is the more recent intent and still wins.
        s.last_search = "sweden".into();
        assert_eq!(s.highlight_query(), "sweden");
    }

    #[test]
    fn section_jumps_are_a_no_op_off_the_find_screen() {
        let mut s = TuiState::new();
        s.screen = Screen::Queue;
        assert_eq!(s.handle_key(ch('}')), None);
        assert_eq!(s.selected, 0, "the queue cursor must not move");
    }

    #[test]
    fn open_drills_an_album_hit_but_a_song_hit_has_nothing_to_open() {
        use crate::find::{FindKind, FindRow, Focus};
        let mut s = TuiState::new();
        s.screen = Screen::Find;
        s.find.focus = Focus::Results;
        s.find.hits.rows = vec![
            FindRow { kind: FindKind::Album, label: "Volume Alpha".into(), uri: "album/9".into(), trailer: String::new(), song_count: None, album_uri: None, artist_uri: None, artist: None, },
            FindRow { kind: FindKind::Song, label: "Sweden".into(), uri: "song/1".into(), trailer: String::new(), song_count: None, album_uri: None, artist_uri: None, artist: None, },
        ];
        assert_eq!(s.handle_key(ch('l')), Some(Intent::BrowseInto("album/9".into())));
        s.find.selected = 1;
        assert_eq!(s.handle_key(ch('l')), None, "a song row has nothing to drill into");
    }

    #[test]
    fn every_key_answers_on_a_station_hit_row() {
        // A row the cursor can land on with no working verb is a defect (the artist row
        // had exactly this). So: Enter and Space ENQUEUE through the `station/<name>`
        // uri `enqueue_uri` already resolves, and `s`, `o` and `r` each SAY why they do
        // not apply rather than reading as a broken binding.
        use crate::find::{FindKind, FindRow, Focus};
        const URI: &str = "station/Moon Mission Recordings, Tokyo Deep and Electronic";
        let station = || FindRow {
            kind: FindKind::Station,
            label: "Moon Mission Recordings, Tokyo Deep and Electronic".into(),
            uri: URI.into(),
            trailer: "uk5.internet-radio.com".into(),
            song_count: None,
            album_uri: None, artist_uri: None,
            artist: None,
        };
        let fresh = || {
            let mut s = TuiState::new();
            // A populated queue is the trap: every per-screen helper that consults
            // active_browse() first falls through to the QUEUE cursor, silently acting
            // on a row the user is not even looking at.
            s.apply_snapshot(NowPlaying::default(), vec![item(0), item(1)]);
            s.screen = Screen::Find;
            s.find.focus = Focus::Results;
            s.find.hits.rows = vec![station()];
            s
        };

        // Enter: enqueue AND play.
        let mut s = fresh();
        assert_eq!(
            s.handle_key(key(KeyCode::Enter)),
            Some(Intent::Enqueue { uri: URI.into(), play: true }),
            "the name rides the uri whole, comma and spaces included"
        );
        assert_eq!(s.selected, 0, "the queue cursor never moved");

        // Space: enqueue without playing, and advance for rapid multi-add.
        let mut s = fresh();
        s.find.hits.rows.push(station());
        assert_eq!(
            s.handle_key(ch(' ')),
            Some(Intent::Enqueue { uri: URI.into(), play: false })
        );
        assert_eq!(s.find.selected, 1, "the HIT cursor advanced");
        assert_eq!(s.selected, 0, "and the queue cursor did not");

        // `s`: Subsonic has no star endpoint for internet radio at all, so this is a
        // refusal with a reason, never a silent no-op - and now the reason points at the
        // verb that DOES work on a station, which is marking what it is playing.
        let mut s = fresh();
        assert_eq!(s.handle_key(ch('s')), None);
        assert_eq!(
            s.status_msg.as_deref(),
            Some("a saved station is a stream - play it, then C-s marks what is on")
        );

        // `l`: a station is a leaf. Drilling would paint an empty bordered box over the
        // hits, so it says so instead. (This was `o` until the context menu took that
        // key; the drill body is unchanged, only the key that reaches it.)
        let mut s = fresh();
        assert_eq!(s.handle_key(ch('l')), None);
        assert_eq!(
            s.status_msg.as_deref(),
            Some("a station has nothing to open - enter plays it")
        );

        // `r`: a stream has no library id for the continuation walk to seed from, and
        // the message is station-specific rather than the generic fallback.
        let mut s = fresh();
        assert_eq!(s.handle_key(ch('r')), None);
        assert_eq!(
            s.status_msg.as_deref(),
            Some("a saved station is a stream, not a library seed - enter plays it")
        );
    }

    #[test]
    fn backing_out_of_a_drill_costs_no_round_trip_and_keeps_the_hits() {
        use crate::find::{FindKind, FindRow, Focus};
        let mut s = TuiState::new();
        s.screen = Screen::Find;
        s.find.focus = Focus::Results;
        s.find.submitted = "c418".into();
        s.find.hits.rows = vec![FindRow {
            kind: FindKind::Album, label: "Volume Alpha".into(), uri: "album/9".into(),
            trailer: String::new(), song_count: None, album_uri: None, artist_uri: None,
            artist: None,
        }];
        s.find.drilling = true;
        s.find.drill.rows = vec![crate::state::BrowseRow {
            label: "Sweden".into(), uri: "song/1".into(), is_dir: false, song_count: None,
            artist: None,
            album_uri: None, artist_uri: None, on_disk: None, starred: false,
        }];
        // `h` must NOT emit a BrowseBack: the drill sits at depth 0 with an empty
        // stack, so that would re-fetch `lsinfo ""` - the whole artist root.
        assert_eq!(s.handle_key(ch('h')), None, "no round trip on the way back");
        assert!(!s.find.drilling);
        assert_eq!(s.find.hits.rows.len(), 1, "the hits were never overwritten");
        assert_eq!(s.find.submitted, "c418", "and the query that produced them survives");
    }

    #[test]
    fn a_drill_response_that_lands_after_backing_out_is_dropped() {
        // Req::Browse carries no request identity and Browse::apply latches `loaded`,
        // so without the `drilling` gate a late response would silently win and sit
        // there waiting to flash under the NEXT drill's title.
        let mut s = TuiState::new();
        s.screen = Screen::Find;
        s.find.drilling = false;
        assert!(s.browse_for(Screen::Find).is_none(), "no drill target while not drilling");
        s.find.drilling = true;
        assert!(s.browse_for(Screen::Find).is_some());
    }

    #[test]
    fn cursor_keys_move_the_drill_while_drilling_and_the_hits_otherwise() {
        use crate::find::{FindKind, FindRow, Focus};
        let mut s = TuiState::new();
        s.screen = Screen::Find;
        s.find.focus = Focus::Results;
        s.find.hits.rows = vec![
            FindRow { kind: FindKind::Song, label: "a".into(), uri: "song/1".into(), trailer: String::new(), song_count: None, album_uri: None, artist_uri: None, artist: None, },
            FindRow { kind: FindKind::Song, label: "b".into(), uri: "song/2".into(), trailer: String::new(), song_count: None, album_uri: None, artist_uri: None, artist: None, },
        ];
        s.find.drill.rows = vec![
            crate::state::BrowseRow { label: "x".into(), uri: "song/8".into(), is_dir: false, song_count: None, artist: None, album_uri: None, artist_uri: None, on_disk: None, starred: false, },
            crate::state::BrowseRow { label: "y".into(), uri: "song/9".into(), is_dir: false, song_count: None, artist: None, album_uri: None, artist_uri: None, on_disk: None, starred: false, },
        ];
        s.find.drilling = true;
        s.handle_key(ch('j'));
        assert_eq!(s.find.drill.selected, 1, "the DRILL cursor moved");
        assert_eq!(s.find.selected, 0, "the hit cursor stayed put");
        assert_eq!(s.selected, 0, "and the queue cursor never moved");
        s.find.drilling = false;
        s.handle_key(ch('j'));
        assert_eq!(s.find.selected, 1, "off-drill, `j` moves the hits again");
    }

    #[test]
    fn slash_inside_a_drill_searches_the_drill_rows() {
        let mut s = TuiState::new();
        s.screen = Screen::Find;
        s.find.hits.rows = vec![];
        s.find.drill.rows = vec![
            crate::state::BrowseRow { label: "Sweden".into(), uri: "song/1".into(), is_dir: false, song_count: None, artist: None, album_uri: None, artist_uri: None, on_disk: None, starred: false, },
        ];
        s.find.drilling = true;
        assert_eq!(s.active_rows().iter().map(|r| r.label.clone()).collect::<Vec<_>>(), vec!["Sweden".to_string()]);
    }

    #[test]
    fn typing_in_the_find_query_produces_no_intent_at_all() {
        // This is the test that proves there is NO per-keystroke request path: the
        // screen is submit-driven, so a query is one round trip, not one per letter.
        let mut s = TuiState::new();
        s.screen = Screen::Find;
        for c in "c418".chars() {
            assert_eq!(s.handle_key(ch(c)), None, "typing {c:?} must not hit the network");
        }
        assert_eq!(s.find.query, "c418");
    }

    #[test]
    fn nav_keys_type_literally_in_the_query_but_move_the_cursor_in_the_results() {
        use crate::find::{FindKind, FindRow, Focus};
        let mut s = TuiState::new();
        s.screen = Screen::Find;
        // Query focus: `j` is a letter, not a movement.
        assert_eq!(s.handle_key(ch('j')), None);
        assert_eq!(s.find.query, "j");
        // Results focus: `j` moves the HIT cursor - and crucially NOT self.selected,
        // which is the queue cursor the active_browse() fallback would have moved.
        s.find.query.clear();
        s.find.focus = Focus::Results;
        s.find.hits.rows = vec![
            FindRow { kind: FindKind::Song, label: "a".into(), uri: "song/1".into(), trailer: String::new(), song_count: None, album_uri: None, artist_uri: None, artist: None, },
            FindRow { kind: FindKind::Song, label: "b".into(), uri: "song/2".into(), trailer: String::new(), song_count: None, album_uri: None, artist_uri: None, artist: None, },
        ];
        s.handle_key(ch('j'));
        assert_eq!(s.find.selected, 1, "the hit cursor moved");
        assert_eq!(s.selected, 0, "the QUEUE cursor must not have moved");
        assert_eq!(s.find.query, "", "and nothing was typed");
    }

    #[test]
    fn enter_submits_the_query_and_marks_it_in_flight() {
        let mut s = TuiState::new();
        s.screen = Screen::Find;
        s.find.query = "  c418  ".into();
        let intent = s.handle_key(key(KeyCode::Enter));
        assert_eq!(intent, Some(Intent::Find("c418".into())), "trimmed and dispatched");
        assert!(matches!(&s.find.phase, crate::find::Phase::Loading(q) if q == "c418"));
        assert_eq!(s.find.history[0], "c418", "recorded for the ^v ring");
    }

    #[test]
    fn an_empty_query_submits_nothing() {
        let mut s = TuiState::new();
        s.screen = Screen::Find;
        s.find.query = "   ".into();
        assert_eq!(s.handle_key(key(KeyCode::Enter)), None);
        assert!(matches!(s.find.phase, crate::find::Phase::Cold));
    }

    #[test]
    fn a_held_space_stops_adding_at_the_last_row_but_a_tap_still_duplicates() {
        // Holding Space to add a whole album used to keep firing on the LAST row
        // once the cursor could advance no further - one long press, twenty copies
        // of the final track. Autorepeat is suppressed there; a tap is not.
        let mut s = TuiState::new();
        s.screen = Screen::Albums;
        s.albums.rows = vec![
            BrowseRow { label: "one".into(), uri: "song/1".into(), is_dir: false, song_count: None, artist: None, album_uri: None, artist_uri: None, on_disk: None, starred: false, },
            BrowseRow { label: "two".into(), uri: "song/2".into(), is_dir: false, song_count: None, artist: None, album_uri: None, artist_uri: None, on_disk: None, starred: false, },
        ];
        let t0 = Instant::now();
        assert_eq!(
            s.enqueue_selected_at(t0),
            Some(Intent::Enqueue { uri: "song/1".into(), play: false }),
        );
        // Repeat off the tail still adds - the cursor advanced, so it is a NEW row.
        let t1 = t0 + Duration::from_millis(40);
        assert_eq!(
            s.enqueue_selected_at(t1),
            Some(Intent::Enqueue { uri: "song/2".into(), play: false }),
        );
        assert_eq!(s.albums.selected, 1, "the cursor is parked on the last row");
        // Still held: repeats land far inside the window and add nothing.
        let mut t = t1;
        for _ in 0..10 {
            t += Duration::from_millis(40);
            assert_eq!(s.enqueue_selected_at(t), None, "a held Space never piles up the tail row");
        }
        // A deliberate tap, long after the repeats, adds the duplicate on purpose.
        assert_eq!(
            s.enqueue_selected_at(t + ENQUEUE_REPEAT_WINDOW + Duration::from_millis(1)),
            Some(Intent::Enqueue { uri: "song/2".into(), play: false }),
            "tapping the last row again is how you deliberately queue it twice"
        );
    }

    #[test]
    fn enter_on_a_result_plays_it_and_space_enqueues_without_playing() {
        use crate::find::{FindKind, FindRow, Focus};
        let mut s = TuiState::new();
        s.screen = Screen::Find;
        s.find.focus = Focus::Results;
        s.find.hits.rows = vec![FindRow {
            kind: FindKind::Album, label: "Volume Alpha".into(), uri: "album/9".into(),
            trailer: String::new(), song_count: None, album_uri: None, artist_uri: None,
            artist: None,
        }];
        assert_eq!(
            s.handle_key(key(KeyCode::Enter)),
            Some(Intent::Enqueue { uri: "album/9".into(), play: true }),
            "Enter ALWAYS plays, on every screen - drilling is `o`"
        );
        assert_eq!(
            s.handle_key(ch(' ')),
            Some(Intent::Enqueue { uri: "album/9".into(), play: false })
        );
    }

    #[test]
    fn favoriting_a_find_row_stars_the_row_under_the_cursor() {
        use crate::find::{FindKind, FindRow, Focus};
        let mut s = TuiState::new();
        s.screen = Screen::Find;
        s.find.focus = Focus::Results;
        s.find.hits.rows = vec![FindRow {
            kind: FindKind::Song, label: "Sweden".into(), uri: "song/1".into(),
            trailer: String::new(), song_count: None, album_uri: None, artist_uri: None,
            artist: None,
        }];
        assert_eq!(
            s.handle_key(ch('s')),
            Some(Intent::Command("playlistadd Starred song/1".into()))
        );
    }

    #[test]
    fn esc_leaves_the_find_screen_rather_than_ping_ponging() {
        let mut s = TuiState::new();
        s.screen = Screen::Find;
        assert_eq!(s.handle_key(key(KeyCode::Esc)), Some(Intent::ShowScreen(Screen::Queue)));
        assert_eq!(s.screen, Screen::Queue);
    }

    #[test]
    fn help_opens_on_an_empty_query_but_types_a_literal_question_mark_mid_query() {
        let mut s = TuiState::new();
        s.screen = Screen::Find;
        assert_eq!(s.handle_key(ch('?')), None);
        assert!(s.help_open, "? on an EMPTY query line opens help");
        s.handle_key(ch('?'));
        s.find.query = "who".into();
        s.handle_key(ch('?'));
        assert_eq!(s.find.query, "who?", "? mid-query is a literal character");
    }

    #[test]
    fn tab_toggles_focus_only_when_there_are_results_to_move_to() {
        use crate::find::{FindKind, FindRow, Focus};
        let mut s = TuiState::new();
        s.screen = Screen::Find;
        s.handle_key(key(KeyCode::Tab));
        assert_eq!(s.find.focus, Focus::Query, "no results yet: focus stays put");
        s.find.hits.rows = vec![FindRow {
            kind: FindKind::Song, label: "a".into(), uri: "song/1".into(),
            trailer: String::new(), song_count: None, album_uri: None, artist_uri: None,
            artist: None,
        }];
        s.handle_key(key(KeyCode::Tab));
        assert_eq!(s.find.focus, Focus::Results);
        s.handle_key(key(KeyCode::Tab));
        assert_eq!(s.find.focus, Focus::Query, "and back");
    }

    #[test]
    fn pressing_the_tab_key_you_are_already_on_is_a_no_op() {
        // switch_screen is IDEMPOTENT: re-pressing your current tab must not emit a
        // ShowScreen (which re-fetches) and must not clear a standing `/` query the
        // user is stepping through with `n`.
        for (fk, screen) in [
            (KeyCode::F(1), Screen::Queue),
            (KeyCode::F(2), Screen::Albums),
            (KeyCode::F(5), Screen::Dj),
            (KeyCode::F(6), Screen::Find),
        ] {
            let mut s = TuiState::new();
            s.screen = screen;
            s.last_search = "sweden".to_string();
            assert_eq!(s.handle_key(key(fk)), None, "{screen:?} re-press must not re-fetch");
            assert_eq!(s.screen, screen);
            assert_eq!(s.last_search, "sweden", "{screen:?} re-press must not wipe the / query");
        }
    }

    #[test]
    fn help_scroll_stops_at_the_measured_end_so_k_moves_immediately() {
        // The bug: `j` past the bottom kept incrementing an offset only the RENDERER
        // clamped, so the view sat still while the number ran away - and `k` then had to
        // unwind all that phantom distance before the overlay appeared to move at all.
        let mut s = TuiState::new();
        s.handle_key(ch('?'));
        s.help.max.set(3);
        for _ in 0..20 {
            s.handle_key(ch('j'));
        }
        assert_eq!(s.help.scroll, 3, "j pins at the last page instead of running past it");
        // One `k` moves one row up - immediately.
        s.handle_key(ch('k'));
        assert_eq!(s.help.scroll, 2);
        // PgDn is bounded the same way, and a stale offset from a taller terminal (the
        // window was resized shorter, shrinking the max) is pulled back on the first key.
        s.handle_key(key(KeyCode::PageDown));
        assert_eq!(s.help.scroll, 3);
        s.help.scroll = 50;
        s.handle_key(ch('k'));
        assert_eq!(s.help.scroll, 2, "an over-large offset resolves against the real max");
    }

    #[test]
    fn heard_scroll_stops_at_the_measured_end() {
        // Same contract as help: the tape overlay cannot over-scroll either.
        let mut s = TuiState::new();
        s.open_heard(vec!["a".into(), "b".into(), "c".into()]);
        s.heard.max.set(1);
        for _ in 0..10 {
            s.handle_key(ch('j'));
        }
        assert_eq!(s.heard.scroll, 1);
        s.handle_key(ch('k'));
        assert_eq!(s.heard.scroll, 0);
    }

    #[test]
    fn help_overlay_scrolls_and_resets() {
        let mut s = TuiState::new();
        // `?` opens help at the top.
        assert_eq!(s.handle_key(ch('?')), None);
        assert!(s.help_open);
        assert_eq!(s.help.scroll, 0);
        // Stand in for a frame having been drawn: the keys clamp against the max the
        // renderer measured, and a tall-enough viewport leaves plenty of room here.
        s.help.max.set(100);
        // j / Down scroll down; k / Up scroll up (clamped at 0). PageDown jumps.
        s.handle_key(ch('j'));
        s.handle_key(key(KeyCode::Down));
        assert_eq!(s.help.scroll, 2);
        s.handle_key(ch('k'));
        assert_eq!(s.help.scroll, 1);
        s.handle_key(key(KeyCode::PageDown));
        assert_eq!(s.help.scroll, 11);
        // Up never underflows.
        s.help.scroll = 0;
        s.handle_key(ch('k'));
        assert_eq!(s.help.scroll, 0);
        // Every other key is swallowed while the modal is open (no transport leak).
        assert_eq!(s.handle_key(ch('p')), None);
        assert!(s.help_open);
        // Closing resets the offset so the next open starts at the top.
        s.help.scroll = 5;
        s.handle_key(key(KeyCode::Esc));
        assert!(!s.help_open);
        assert_eq!(s.help.scroll, 0);
    }

    #[test]
    fn every_keymap_row_is_dispatched() {
        // Drift guard: each KEYMAP matcher must resolve through key_normal's table
        // dispatch (apply_act) to a real effect - never silently fall through. We only
        // assert it does not panic and that the Act round-trips (match_key), which with
        // apply_act's exhaustive match is the single-source contract.
        for b in keymap::KEYMAP {
            let mut s = TuiState::new();
            let ev = match b.matchers[0] {
                keymap::KeyMatch::Char(c) => ch(c),
                keymap::KeyMatch::Ctrl(c) => KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL),
                keymap::KeyMatch::Code(code) => key(code),
            };
            assert_eq!(
                keymap::match_key(ev, Screen::Queue),
                Some(b.act),
                "row {:?} does not resolve to its Act",
                b.keys
            );
            // Exercising dispatch must not panic for any table key.
            let _ = s.handle_key(ev);
        }
    }

    #[test]
    fn shift_p_jumps_queue_cursor_to_current_song() {
        let mut s = TuiState::new();
        let now = NowPlaying {
            song: Some(2),
            ..NowPlaying::default()
        };
        s.apply_snapshot(now, vec![item(0), item(1), item(2), item(3), item(4)]);
        s.selected = 4;
        // Shift+P (Char 'P') moves the cursor to the playing row (index 2).
        assert_eq!(s.handle_key(ch('P')), None);
        assert_eq!(s.selected, 2);
        // Idempotent.
        s.handle_key(ch('P'));
        assert_eq!(s.selected, 2);
        // Nothing playing -> cursor unchanged.
        s.apply_snapshot(NowPlaying::default(), vec![item(0), item(1)]);
        s.selected = 1;
        s.handle_key(ch('P'));
        assert_eq!(s.selected, 1);
        // On a browse screen it no-ops (no now-playing row there).
        s.screen = Screen::Albums;
        s.albums.rows = vec![brow("A", "album/1", true), brow("B", "album/2", true)];
        s.albums.selected = 1;
        s.handle_key(ch('P'));
        assert_eq!(s.albums.selected, 1);
    }

    #[test]
    fn n_and_shift_n_repeat_the_accepted_search() {
        let mut s = TuiState::new();
        s.albums.rows = vec![
            brow("Alpha", "album/1", true),
            brow("Beta", "album/2", true),
            brow("Gamma", "album/3", true),
            brow("beta two", "album/4", true),
        ];
        s.screen = Screen::Albums;
        // No standing search -> n/N are inert.
        s.handle_key(ch('n'));
        assert_eq!(s.albums.selected, 0);
        // Accept a `/beta` search: it jumps to the first match (index 1).
        s.handle_key(ch('/'));
        for c in "beta".chars() {
            s.handle_key(ch(c));
        }
        s.handle_key(key(KeyCode::Enter));
        assert_eq!(s.albums.selected, 1);
        assert_eq!(s.last_search, "beta");
        // n steps OFF the current match to the next one (index 3).
        s.handle_key(ch('n'));
        assert_eq!(s.albums.selected, 3);
        // n again wraps back to index 1.
        s.handle_key(ch('n'));
        assert_eq!(s.albums.selected, 1);
        // N steps backward, wrapping to index 3.
        s.handle_key(ch('N'));
        assert_eq!(s.albums.selected, 3);
        // A screen switch clears the standing search (no stale highlight/jump).
        s.handle_key(key(KeyCode::F(1)));
        assert_eq!(s.last_search, "");
    }


    #[test]
    fn album_mark_none_partial_full() {
        // Nothing queued -> None.
        assert_eq!(album_mark(0, Some(10)), QueueMark::None);
        // All tracks queued (>= count) -> Full.
        assert_eq!(album_mark(10, Some(10)), QueueMark::Full);
        assert_eq!(album_mark(11, Some(10)), QueueMark::Full);
        // Some but not all -> Partial.
        assert_eq!(album_mark(3, Some(10)), QueueMark::Partial);
        // Unknown or zero songCount with queued tracks -> Partial (never false Full).
        assert_eq!(album_mark(3, None), QueueMark::Partial);
        assert_eq!(album_mark(3, Some(0)), QueueMark::Partial);
    }

    #[test]
    fn queued_by_album_dedups_and_groups() {
        let mut s = TuiState::new();
        let it = |pos: usize, uri: &str, al: &str| QueueItem {
            pos,
            title: format!("t{pos}"),
            artist: None,
            uri: Some(uri.into()),
            album_uri: Some(al.into()),
            artist_uri: None,
            details: Vec::new(),
        };
        // Two distinct songs of album/1, plus a DUPLICATE of song/1 (must not
        // double-count), plus one song of album/2.
        s.queue = vec![
            it(0, "song/1", "album/1"),
            it(1, "song/2", "album/1"),
            it(2, "song/1", "album/1"),
            it(3, "song/9", "album/2"),
        ];
        let map = s.queued_by_album();
        assert_eq!(map.get("album/1").map(|s| s.len()), Some(2));
        assert_eq!(map.get("album/2").map(|s| s.len()), Some(1));
        // A full album/1 (count 2) marks Full despite the duplicate row.
        assert_eq!(album_mark(map["album/1"].len(), Some(2)), QueueMark::Full);
        assert!(s.queued_uris().contains("song/9"));
    }

    #[test]
    fn parse_browse_captures_song_count_on_dir() {
        let pairs: Vec<(String, String)> = vec![
            ("directory".into(), "album/1".into()),
            ("Album".into(), "X".into()),
            ("X-SongCount".into(), "12".into()),
            ("file".into(), "song/9".into()),
            ("Title".into(), "T".into()),
            // A stray count on a file row is ignored (not a dir).
            ("X-SongCount".into(), "99".into()),
        ];
        let rows = parse_browse(&pairs);
        assert_eq!(rows[0].song_count, Some(12));
        assert_eq!(rows[1].song_count, None);
    }

    #[test]
    fn ctrl_f_and_b_scrub() {
        let mut s = TuiState::new();
        assert_eq!(s.handle_key(ctrl('f')), Some(Intent::Command("seekcur +5".into())));
        assert_eq!(s.handle_key(ctrl('b')), Some(Intent::Command("seekcur -5".into())));
    }

    #[test]
    fn ctrl_s_favorites_current() {
        let mut s = TuiState::new();
        // Current song row -> star it.
        s.now.file = Some("song/3".into());
        assert_eq!(
            s.handle_key(ctrl('s')),
            Some(Intent::Command("playlistadd Starred song/3".into()))
        );
        // A stream -> the mark gesture, NOT a refusal. This key was a silent no-op on
        // 92% of his listening; the whole point is that it now always does something.
        s.now.file = Some("http://stream.example/live".into());
        assert_eq!(s.handle_key(ctrl('s')), Some(Intent::Command("mark".into())));
        // Nothing playing -> friendly status.
        s.now.file = None;
        assert_eq!(s.handle_key(ctrl('s')), None);
        assert!(s.status_msg.is_some());
    }

    #[test]
    fn ctrl_s_on_the_find_query_line_marks_and_never_types_an_s() {
        // crossterm delivers Ctrl-s as `Char('s') + CONTROL`, and key_find's Char arm
        // inspected only the CODE - so the gesture silently TYPED an `s` into the query
        // the user was writing. A key that corrupts input is worse than a dead one.
        let mut s = TuiState::new();
        s.screen = Screen::Find;
        s.find.query = "takuya".into();
        s.now.file = Some("http://stream.example/live".into());
        assert_eq!(s.handle_key(ctrl('s')), Some(Intent::Command("mark".into())));
        assert_eq!(s.find.query, "takuya", "the query is UNCHANGED");
        // A plain `s` is still ordinary query text on this line.
        assert_eq!(s.handle_key(ch('s')), None);
        assert_eq!(s.find.query, "takuyas");
    }

    #[test]
    fn ctrl_s_on_the_dj_ask_line_marks_and_never_types_an_s() {
        let mut s = TuiState::new();
        s.screen = Screen::Dj;
        s.dj_input = "something like".into();
        s.now.file = Some("http://stream.example/live".into());
        assert_eq!(s.handle_key(ctrl('s')), Some(Intent::Command("mark".into())));
        assert_eq!(s.dj_input, "something like", "the ask line is UNCHANGED");
        // A plain `s` is still ordinary ask-line text.
        assert_eq!(s.handle_key(ch('s')), None);
        assert_eq!(s.dj_input, "something likes");
    }

    #[test]
    fn ctrl_np_move_cursor() {
        let mut s = TuiState::new();
        s.apply_snapshot(NowPlaying::default(), vec![item(0), item(1), item(2)]);
        assert_eq!(s.handle_key(ctrl('n')), None);
        assert_eq!(s.selected, 1);
        assert_eq!(s.handle_key(ctrl('n')), None);
        assert_eq!(s.selected, 2);
        assert_eq!(s.handle_key(ctrl('p')), None);
        assert_eq!(s.selected, 1);
    }

    #[test]
    fn g_and_shift_g_jump_and_empty_noop() {
        let mut s = TuiState::new();
        s.apply_snapshot(NowPlaying::default(), vec![item(0), item(1), item(2), item(3)]);
        s.selected = 2;
        s.handle_key(ch('g'));
        assert_eq!(s.selected, 0);
        s.handle_key(ch('G'));
        assert_eq!(s.selected, 3);
        // Empty queue -> both no-op.
        s.apply_snapshot(NowPlaying::default(), vec![]);
        s.handle_key(ch('G'));
        assert_eq!(s.selected, 0);
        s.handle_key(ch('g'));
        assert_eq!(s.selected, 0);
    }

    #[test]
    fn s_favorites_selected_row() {
        let mut s = TuiState::new();
        s.apply_snapshot(NowPlaying::default(), vec![item(6), item(7)]);
        s.selected = 1;
        assert_eq!(
            s.handle_key(ch('s')),
            Some(Intent::Command("playlistadd Starred song/7".into()))
        );
        // A stream row that is NOT the one playing: the subject of a mark is what is on
        // AIR, not what the cursor is on, so it says what to do instead of guessing.
        s.queue[1].uri = Some("http://stream.example/live".into());
        assert_eq!(s.handle_key(ch('s')), None);
        assert_eq!(
            s.status_msg.as_deref(),
            Some("that row is a stream - play it, then s marks what is on")
        );
        // No uri at all -> a reason, not the old silent no-op.
        s.queue[1].uri = None;
        assert_eq!(s.handle_key(ch('s')), None);
        assert!(s.status_msg.is_some(), "a row the cursor can land on always answers");
        // Empty queue -> no command, and it says there is nothing here.
        s.apply_snapshot(NowPlaying::default(), vec![]);
        assert_eq!(s.handle_key(ch('s')), None);
        assert_eq!(s.status_msg.as_deref(), Some("nothing here to star"));
    }

    #[test]
    fn s_on_the_playing_stream_row_marks_it() {
        // "that row is a stream, can't favorite" became FALSE the moment `mark` shipped,
        // and a false reason is worse than a dead key.
        let mut s = TuiState::new();
        let mut now = NowPlaying::default();
        now.song = Some(1);
        let mut stream = item(1);
        stream.uri = Some("http://stream.example/live".into());
        s.apply_snapshot(now, vec![item(0), stream]);
        s.selected = 1;
        assert_eq!(s.handle_key(ch('s')), Some(Intent::Command("mark".into())));
    }

    #[test]
    fn t_asks_the_daemon_for_the_marks_and_their_audio() {
        // `mark` keeps the audio of what it marked, and the segment outlives by weeks the
        // one-line banner that announced it. Without a key for the read-back the only
        // route was `:heard` typed from memory or leaving for `dj heard` at a shell - a
        // gesture whose result you cannot look at again.
        //
        // `marks` rather than the default view: a marked row is the ONLY row that can
        // carry a segment, so this key asks for exactly what it is about.
        let mut s = TuiState::new();
        assert_eq!(s.handle_key(ch('t')), Some(Intent::Command("heard marks".into())));
        // And it does NOT open optimistically: a panel painted around an answer still in
        // flight would be claiming to show something it does not have.
        assert!(!s.heard_open, "the overlay waits for the reply");
    }

    #[test]
    fn the_tape_overlay_is_a_modal_that_scrolls_and_swallows_everything_else() {
        // A ledger takes longer to read than the next keypress, so this must NOT be
        // dismissed the way a one-line banner is (any key). Same contract as help.
        let mut s = TuiState::new();
        s.open_heard(vec!["3 marks, oldest first".into(), "23:17  * NTS 2  [tape 2: 5m, window]".into()]);
        assert!(s.heard_open);
        assert_eq!(s.heard.scroll, 0);
        s.heard.max.set(100);
        // Scrolls.
        assert_eq!(s.handle_key(ch('j')), None);
        assert_eq!(s.heard.scroll, 1);
        assert_eq!(s.handle_key(ch('k')), None);
        assert_eq!(s.heard.scroll, 0);
        // Under-scroll saturates rather than wrapping to the last page.
        assert_eq!(s.handle_key(ch('k')), None);
        assert_eq!(s.heard.scroll, 0);
        // Transport and nav keys are SWALLOWED: `p` must not pause the music under a
        // panel the human is reading, and `>` must not skip the very track being read
        // about.
        assert_eq!(s.handle_key(ch('p')), None);
        assert_eq!(s.handle_key(ch('>')), None);
        assert_eq!(s.handle_key(ctrl('s')), None, "and a mark cannot fire from under it");
        assert!(s.heard_open, "none of that closed it either");
        // Its own letter closes it, and the scroll resets so the next open starts at the
        // top rather than wherever the last read ended.
        s.heard.scroll = 4;
        assert_eq!(s.handle_key(ch('t')), None);
        assert!(!s.heard_open);
        assert_eq!(s.heard.scroll, 0);
        // Esc and q close it too, exactly as they close help.
        s.open_heard(vec!["a".into(), "b".into()]);
        assert_eq!(s.handle_key(key(KeyCode::Esc)), None);
        assert!(!s.heard_open);
        s.open_heard(vec!["a".into(), "b".into()]);
        assert_eq!(s.handle_key(ch('q')), None);
        assert!(!s.heard_open, "q closes the panel rather than quitting the program");
    }

    #[test]
    fn an_empty_read_back_never_opens_an_empty_panel() {
        // The daemon always renders at least a coverage line or a reason, so nothing at
        // all means an OLDER daemon - which the worker turns into a sentence on the bar.
        // An empty box would be a key that answered with a blank stare.
        let mut s = TuiState::new();
        s.open_heard(Vec::new());
        assert!(!s.heard_open);
        assert!(s.heard_lines.is_empty());
    }

    #[test]
    fn help_wins_over_the_tape_panel_so_the_modals_cannot_stack() {
        // Both are normal-mode modals and `?` is checked first; with help open, `t` must
        // scroll nothing and close nothing - it is swallowed like every other key.
        let mut s = TuiState::new();
        s.open_heard(vec!["a".into(), "b".into()]);
        s.help_open = true;
        assert_eq!(s.handle_key(ch('t')), None);
        assert!(s.help_open, "help still owns the keyboard");
        assert!(s.heard_open, "and the panel under it is untouched");
    }

    fn album_rows(n: usize) -> Vec<BrowseRow> {
        (0..n)
            .map(|i| BrowseRow {
                label: format!("A{i}"),
                uri: format!("album/{i}"),
                is_dir: true,
                song_count: Some(3),
                artist: None,
                album_uri: None,
                artist_uri: None, on_disk: None, starred: false,
            })
            .collect()
    }

    #[test]
    fn shift_h_l_leave_and_enter_while_h_l_still_move_covers() {
        let mut s = TuiState::new();
        s.screen = Screen::Albums;
        s.albums.rows = album_rows(6);
        s.albums.grid_cols.set(4);
        s.albums.stack.push(Default::default());
        let shift = |c: char| KeyEvent::new(KeyCode::Char(c), KeyModifiers::SHIFT);
        assert_eq!(s.handle_key(ch('l')), None);
        assert_eq!(s.albums.selected, 1, "l still steps covers");
        assert_eq!(s.handle_key(shift('L')), Some(Intent::BrowseInto("album/1".into())));
        assert_eq!(s.handle_key(shift('H')), Some(Intent::BrowseBack));
        assert_eq!(s.handle_key(ch('h')), None);
        assert_eq!(s.albums.selected, 0, "h still steps covers");
    }

    #[test]
    fn grid_cursor_moves_in_2d_and_never_touches_the_queue() {
        let mut s = TuiState::new();
        s.apply_snapshot(NowPlaying::default(), vec![item(11), item(22), item(33)]);
        s.selected = 2;
        s.screen = Screen::Albums;
        s.albums.rows = album_rows(10); // 4 columns: rows of 4, 4, 2
        s.albums.grid_cols.set(4);
        assert!(s.albums.is_album_grid());
        s.handle_key(key(KeyCode::Right));
        assert_eq!(s.albums.selected, 1);
        s.handle_key(ch('j'));
        assert_eq!(s.albums.selected, 5, "j moves a whole row");
        s.handle_key(key(KeyCode::Down));
        assert_eq!(s.albums.selected, 9, "down into a shorter last row lands on its last cell");
        s.handle_key(key(KeyCode::Down));
        assert_eq!(s.albums.selected, 9, "the last row is the floor");
        s.handle_key(ch('k'));
        assert_eq!(s.albums.selected, 5);
        s.handle_key(key(KeyCode::Up));
        s.handle_key(key(KeyCode::Up));
        assert_eq!(s.albums.selected, 1, "the first row is the ceiling");
        s.handle_key(key(KeyCode::Left));
        s.handle_key(key(KeyCode::Left));
        assert_eq!(s.albums.selected, 0, "left clamps at the first cell");
        s.albums.selected = 3;
        s.handle_key(key(KeyCode::Right));
        assert_eq!(s.albums.selected, 4, "right wraps to the next row, reading order");
        assert_eq!(s.selected, 2, "the queue cursor never moved");
    }

    #[test]
    fn a_list_drawn_albums_root_keeps_the_list_keys() {
        // A small terminal draws the list (grid_cols 0): Right still opens, j still
        // steps one row, exactly as before the grid existed.
        let mut s = TuiState::new();
        s.screen = Screen::Albums;
        s.albums.rows = album_rows(5);
        s.handle_key(ch('j'));
        assert_eq!(s.albums.selected, 1);
        assert_eq!(s.handle_key(key(KeyCode::Right)), Some(Intent::BrowseInto("album/1".into())));
    }

    #[test]
    fn grid_moves_with_hjkl_enter_opens_alt_enter_plays() {
        let mut s = TuiState::new();
        s.screen = Screen::Albums;
        s.albums.rows = album_rows(6);
        s.albums.grid_cols.set(3);
        s.albums.selected = 1;
        // h / l move like the arrows: the grid has four directions, not two.
        assert_eq!(s.handle_key(ch('l')), None);
        assert_eq!(s.albums.selected, 2);
        assert_eq!(s.handle_key(ch('h')), None);
        assert_eq!(s.albums.selected, 1);
        // Enter looks into the album under the cursor.
        assert_eq!(s.handle_key(key(KeyCode::Enter)), Some(Intent::BrowseInto("album/1".into())));
        // Alt+Enter (and Shift+Enter, where reported) plays it without opening it.
        for m in [KeyModifiers::ALT, KeyModifiers::SHIFT] {
            assert_eq!(
                s.handle_key(KeyEvent::new(KeyCode::Enter, m)),
                Some(Intent::Enqueue { uri: "album/1".into(), play: true }),
                "{m:?}"
            );
        }
        assert_eq!(s.selected, 0, "the queue cursor never moved");
    }

    #[test]
    fn an_opened_album_is_a_list_not_a_grid() {
        let mut b = Browse::new("album/1", "A1");
        b.rows = vec![BrowseRow {
            label: "Song".into(),
            uri: "song/1".into(),
            is_dir: false,
            song_count: None,
            artist: None,
            album_uri: None,
            artist_uri: None, on_disk: None, starred: false,
        }];
        assert!(!b.is_album_grid());
        assert!(!Browse::new("albums/all", "Albums").is_album_grid(), "empty is not a grid");
    }

    #[test]
    fn s_stars_the_visible_album_row_not_the_queue_cursor() {
        // THE wrong-target star. `favorite_selected` fell through to
        // `self.queue[self.selected]` on every non-Find screen, which is the QUEUE
        // cursor - so `s` on an Albums row starred whatever library song happened to sit
        // at that queue index. Invisible, wrong, and a WRITE into his library.
        let mut s = TuiState::new();
        s.apply_snapshot(NowPlaying::default(), vec![item(11), item(22), item(33)]);
        s.selected = 2; // the queue cursor sits on song/33 and must not be touched
        s.screen = Screen::Albums;
        s.albums.rows = vec![
            BrowseRow { label: "Sun Ra".into(), uri: "album/a1".into(), is_dir: true, song_count: None, artist: None, album_uri: None, artist_uri: None, on_disk: None, starred: false, },
            BrowseRow { label: "Takuya Nakamura".into(), uri: "album/a2".into(), is_dir: true, song_count: None, artist: None, album_uri: None, artist_uri: None, on_disk: None, starred: false, },
        ];
        s.albums.selected = 1;
        assert_eq!(
            s.handle_key(ch('s')),
            Some(Intent::Command("playlistadd Starred album/a2".into())),
            "the VISIBLE album is starred, never queue[selected]"
        );
        assert_eq!(s.selected, 2, "the queue cursor never moved");

        // A smart-list row on the same screen is not starrable, and says so rather than
        // reaching for the queue.
        s.albums.rows.push(BrowseRow {
            label: "Recently Added".into(),
            uri: "list/recent".into(),
            is_dir: true,
            song_count: None,
            artist: None,
            album_uri: None, artist_uri: None, on_disk: None, starred: false,
        });
        s.albums.selected = 2;
        assert_eq!(s.handle_key(ch('s')), None);
        assert_eq!(s.status_msg.as_deref(), Some("can't star a shelf - open it and star an album"));
    }

    #[test]
    fn s_on_a_playlist_row_says_why_instead_of_starring_a_queue_song() {
        // A Playlists row is a NAME, not a uri - the same reason `r` cannot seed a radio
        // from one. Before the per-screen dispatch this starred queue[selected].
        let mut s = TuiState::new();
        s.apply_snapshot(NowPlaying::default(), vec![item(5)]);
        s.screen = Screen::Playlists;
        s.playlists.rows = vec![BrowseRow {
            label: "Starred".into(),
            uri: "Starred".into(),
            is_dir: false,
            song_count: None,
            artist: None,
            album_uri: None, artist_uri: None, on_disk: None, starred: false,
        }];
        assert_eq!(s.handle_key(ch('s')), None);
        assert_eq!(
            s.status_msg.as_deref(),
            Some("a playlist is a name, not a track - can't star it")
        );
    }

    #[test]
    fn space_enqueues_and_advances_on_browse() {
        let mut s = TuiState::new();
        // Queue: space is a no-op and leaves the cursor put.
        s.apply_snapshot(NowPlaying::default(), vec![item(0), item(1)]);
        assert_eq!(s.handle_key(ch(' ')), None);
        assert_eq!(s.selected, 0);
        // Browse: space enqueues the selected uri (no play) and advances the cursor.
        s.albums.rows = vec![brow("a", "song/1", false), brow("b", "song/2", false)];
        s.screen = Screen::Albums;
        assert_eq!(
            s.handle_key(ch(' ')),
            Some(Intent::Enqueue { uri: "song/1".into(), play: false })
        );
        assert_eq!(s.albums.selected, 1);
        // Playlists: space loads the playlist (a name is not a file uri) and advances.
        s.playlists.rows = vec![brow("Starred", "Starred", false), brow("Chill", "Chill", false)];
        s.screen = Screen::Playlists;
        assert_eq!(s.handle_key(ch(' ')), Some(Intent::LoadPlaylist("Starred".into())));
        assert_eq!(s.playlists.selected, 1);
    }

    #[test]
    fn l_drills_the_selected_dir_exactly_as_o_used_to() {
        // The no-regression test for the rebind: `o` now opens the context menu, and the
        // drill it used to be moved VERBATIM onto `l` / Right. Every assertion here is
        // the one `o` carried before, so the behavior is provably unchanged.
        let mut s = TuiState::new();
        s.albums.rows = vec![brow("X", "album/9", true), brow("song", "song/7", false)];
        s.screen = Screen::Albums;
        // A dir row -> BrowseInto.
        assert_eq!(s.handle_key(ch('l')), Some(Intent::BrowseInto("album/9".into())));
        // Right is the same binding, so it must reach the same Act.
        assert_eq!(
            s.handle_key(key(KeyCode::Right)),
            Some(Intent::BrowseInto("album/9".into()))
        );
        // A song row -> no-op.
        s.albums.selected = 1;
        assert_eq!(s.handle_key(ch('l')), None);
        // Queue -> no-op.
        s.screen = Screen::Queue;
        assert_eq!(s.handle_key(ch('l')), None);
    }

    #[test]
    fn esc_in_normal_backs_out_browse() {
        let mut s = TuiState::new();
        // Queue: Esc is a no-op.
        assert_eq!(s.handle_key(key(KeyCode::Esc)), None);
        s.screen = Screen::Albums;
        // Browse root (empty stack) -> no-op.
        assert_eq!(s.handle_key(key(KeyCode::Esc)), None);
        // Browse sub-level (non-empty stack) -> BrowseBack.
        s.albums.stack.push(("list/newest".into(), 0));
        assert_eq!(s.handle_key(key(KeyCode::Esc)), Some(Intent::BrowseBack));
    }

    #[test]
    fn colon_opens_command_slash_opens_search() {
        let mut s = TuiState::new();
        s.apply_snapshot(NowPlaying::default(), vec![item(0), item(1)]);
        s.selected = 1;
        // `:` -> Command mode.
        assert_eq!(s.handle_key(ch(':')), None);
        assert_eq!(s.mode, Mode::Command);
        s.handle_key(key(KeyCode::Esc));
        // `/` -> Search mode, seeding search_origin from the active cursor.
        assert_eq!(s.handle_key(ch('/')), None);
        assert_eq!(s.mode, Mode::Search);
        assert_eq!(s.search_origin, 1);
    }


    #[test]
    fn search_mode_transitions() {
        let mut s = TuiState::new();
        s.albums.rows = vec![
            brow("Alpha", "song/1", false),
            brow("Beta", "song/2", false),
            brow("Gamma", "song/3", false),
        ];
        s.screen = Screen::Albums;
        s.albums.selected = 0;
        // Enter search, seeding origin.
        s.handle_key(ch('/'));
        assert_eq!(s.search_origin, 0);
        // Typing a matching char jumps the active cursor.
        s.handle_key(ch('g'));
        assert_eq!(s.albums.selected, 2);
        // Enter accepts in place and returns to Normal.
        s.handle_key(key(KeyCode::Enter));
        assert_eq!(s.mode, Mode::Normal);
        assert_eq!(s.albums.selected, 2);
        // A no-match char leaves the cursor at origin (never jumps to 0 blindly).
        s.albums.selected = 1;
        s.handle_key(ch('/'));
        assert_eq!(s.search_origin, 1);
        s.handle_key(ch('z'));
        assert_eq!(s.albums.selected, 1);
        // Esc restores the pre-search cursor (origin 1), even after it moved.
        s.albums.selected = 2;
        s.handle_key(key(KeyCode::Esc));
        assert_eq!(s.mode, Mode::Normal);
        assert_eq!(s.albums.selected, 1);
    }

    #[test]
    fn keys_9_and_0_turn_the_knob() {
        let mut s = TuiState::new();
        // The knob is a server-side relative control: the keys emit `knob up|down`
        // regardless of the current (client-side, possibly stale) volume, and the
        // server owns the dB step + the off-click pause. 0/+/= up, 9/-/_ down.
        assert_eq!(s.handle_key(ch('0')), Some(Intent::Command("knob up".into())));
        assert_eq!(s.handle_key(ch('9')), Some(Intent::Command("knob down".into())));
        assert_eq!(s.handle_key(ch('+')), Some(Intent::Command("knob up".into())));
        assert_eq!(s.handle_key(ch('-')), Some(Intent::Command("knob down".into())));
        // No dependence on knowing the current volume.
        s.now.volume = None;
        assert_eq!(s.handle_key(ch('0')), Some(Intent::Command("knob up".into())));
    }

    #[test]
    fn scroll_offset_top_edge_and_bottom_and_tiny() {
        // Top-edge exception: cursor within the top margin -> offset 0 (literal top).
        assert_eq!(scroll_offset(1, 100, 10, 0), 0);
        assert_eq!(scroll_offset(0, 100, 10, 0), 0);
        // Moving down past the bottom margin scrolls: sel 6, h 10, so 3 -> pins at
        // 6 + 3 + 1 - 10 = 0 still (6+3 < 10). sel 7 -> 7+3+1-10 = 1.
        assert_eq!(scroll_offset(7, 100, 10, 0), 1);
        // Mid-list the cursor pins at h-1-so while scrolling: sel 50 -> 50+3+1-10=44.
        assert_eq!(scroll_offset(50, 100, 10, 40), 44);
        // Bottom: last row reachable, offset clamps to n-h = 90.
        assert_eq!(scroll_offset(99, 100, 10, 80), 90);
        // Tiny viewport: so shrinks to (h-1)/2 so margins never overlap.
        // h=2 -> so=0; sel 5 -> off = 5+0+1-2 = 4, clamped to n-h=8 -> 4.
        assert_eq!(scroll_offset(5, 10, 2, 0), 4);
        // Empty queue / zero height -> 0.
        assert_eq!(scroll_offset(0, 0, 10, 5), 0);
        assert_eq!(scroll_offset(3, 100, 0, 5), 0);
    }

    #[test]
    fn enter_plays_selected_and_arrows_move() {
        let mut s = TuiState::new();
        s.apply_snapshot(NowPlaying::default(), vec![item(10), item(11), item(12)]);
        // j/Down and k/Up move within bounds, no wrap.
        s.handle_key(ch('j'));
        assert_eq!(s.selected, 1);
        s.handle_key(key(KeyCode::Down));
        assert_eq!(s.selected, 2);
        s.handle_key(key(KeyCode::Down)); // clamp at last
        assert_eq!(s.selected, 2);
        // Enter plays the SELECTED item's pos (12), not the index.
        assert_eq!(s.handle_key(key(KeyCode::Enter)), Some(Intent::Command("play 12".into())));
        s.handle_key(ch('k'));
        s.handle_key(key(KeyCode::Up));
        assert_eq!(s.selected, 0);
        s.handle_key(key(KeyCode::Up)); // clamp at 0
        assert_eq!(s.selected, 0);
    }

    #[test]
    fn command_mode_edit() {
        let mut s = TuiState::new();
        s.handle_key(ch(':'));
        assert_eq!(s.mode, Mode::Command);
        s.handle_key(ch('a'));
        s.handle_key(ch('b'));
        s.handle_key(key(KeyCode::Backspace));
        assert_eq!(s.input, "a");
        s.handle_key(key(KeyCode::Esc));
        assert_eq!(s.mode, Mode::Normal);
        assert_eq!(s.input, "");
    }

    #[test]
    fn submit_routes_verb_vs_nl() {
        let mut s = TuiState::new();
        s.mode = Mode::Command;
        s.input = "pause".into();
        assert_eq!(s.handle_key(key(KeyCode::Enter)), Some(Intent::Command("pause".into())));
        assert_eq!(s.mode, Mode::Normal);
        s.mode = Mode::Command;
        s.input = "fade out".into();
        assert_eq!(s.handle_key(key(KeyCode::Enter)), Some(Intent::Nl("fade out".into())));
    }

    #[test]
    fn a_live_announcement_takes_esc_and_enter_newest_first() {
        let mut s = TuiState::new();
        s.apply_snapshot(NowPlaying::default(), vec![item(0)]);
        // Nothing live: Enter is the row's own action, Esc is nothing to cancel.
        assert!(!matches!(s.handle_key(key(KeyCode::Enter)), Some(Intent::Go(_))));
        s.absorb_announcements(vec![live("nl-a1", "pause")], true, false);
        s.absorb_announcements(vec![live("nl-b2", "stop")], false, false);
        // Esc says no to the newest, whoever made it; Enter does NOT go on another
        // connection's announcement.
        assert_eq!(s.handle_key(key(KeyCode::Esc)), Some(Intent::CancelAnnouncement("nl-b2".into())), "newest");
        assert!(!matches!(s.handle_key(key(KeyCode::Enter)), Some(Intent::Go(_))), "not ours: no go");
        // Once the newest settles, the keys reach the next one down, which is ours.
        let mut b = live("nl-b2", "stop");
        b.state = "cancelled".into();
        s.absorb_announcements(vec![b], true, false);
        assert_eq!(s.handle_key(key(KeyCode::Enter)), Some(Intent::Go("nl-a1".into())), "ours: Enter goes now");
        assert_eq!(s.handle_key(key(KeyCode::Esc)), Some(Intent::CancelAnnouncement("nl-a1".into())));
        // A y no longer means anything: there is nothing to confirm.
        assert!(!matches!(s.handle_key(ch('y')), Some(Intent::Go(_) | Intent::CancelAnnouncement(_))));
        // Typing on the DJ ask line keeps Enter for the line, Esc still says no.
        s.screen = Screen::Dj;
        s.dj_input = "more".into();
        assert!(!matches!(s.handle_key(key(KeyCode::Enter)), Some(Intent::Go(_))));
        assert_eq!(s.handle_key(key(KeyCode::Esc)), Some(Intent::CancelAnnouncement("nl-a1".into())));
    }

    /// Review at bfbe84f: with ANOTHER connection's announcement live, plain Enter
    /// on the Queue does what the Queue does and sends no go; `:go` is the explicit
    /// answer, and Esc still says no.
    #[test]
    fn a_foreign_announcement_never_takes_the_screens_enter() {
        let mut plain = TuiState::new();
        plain.apply_snapshot(NowPlaying::default(), vec![item(0), item(1)]);
        let queue_enter = plain.handle_key(key(KeyCode::Enter));
        assert!(queue_enter.is_some(), "the Queue's Enter does something");

        let mut s = TuiState::new();
        s.apply_snapshot(NowPlaying::default(), vec![item(0), item(1)]);
        s.absorb_announcements(vec![live("nl-f1", "clear the whole queue")], false, false);
        assert_eq!(s.screen, Screen::Queue);
        let enter = s.handle_key(key(KeyCode::Enter));
        assert_eq!(enter, queue_enter, "Enter is the Queue's own action");
        assert!(!matches!(enter, Some(Intent::Go(_))));
        assert!(!s.newest_live_is_own());
        // The explicit answer.
        s.mode = Mode::Command;
        s.input = "go".into();
        assert_eq!(s.handle_key(key(KeyCode::Enter)), Some(Intent::Go("nl-f1".into())));
        assert_eq!(s.handle_key(key(KeyCode::Esc)), Some(Intent::CancelAnnouncement("nl-f1".into())));
        // `:go` with nothing live says so and sends nothing.
        let mut q = TuiState::new();
        q.mode = Mode::Command;
        q.input = "go".into();
        assert_eq!(q.handle_key(key(KeyCode::Enter)), None);
    }

    /// Enter goes now on dj-gui's own announcement, on any screen.
    #[test]
    fn enter_goes_now_on_our_own_announcement() {
        let mut s = TuiState::new();
        s.apply_snapshot(NowPlaying::default(), vec![item(0)]);
        s.absorb_announcements(vec![live("nl-o1", "clear the whole queue")], true, false);
        assert!(s.newest_live_is_own());
        assert_eq!(s.handle_key(key(KeyCode::Enter)), Some(Intent::Go("nl-o1".into())));
    }

    /// Review at bfbe84f: another connection's library remove that acts while this
    /// board watched it count down does not arm `u` to restore; ours does.
    #[test]
    fn only_our_own_library_remove_arms_restore() {
        let mut s = TuiState::new();
        let mut a = live("nl-x9", "remove \"x\" from the library");
        a.kind = "library".into();
        s.absorb_announcements(vec![a.clone()], false, false);
        a.state = "acted".into();
        s.absorb_announcements(vec![a], false, true);
        assert!(!s.restore_on_undo, "theirs to restore");
        let mut b = live("nl-y8", "remove \"y\" from the library");
        b.kind = "library".into();
        s.absorb_announcements(vec![b.clone()], true, false);
        b.state = "acted".into();
        s.absorb_announcements(vec![b], false, true);
        assert!(s.restore_on_undo, "ours arms u");
    }

    #[test]
    fn clear_announces_and_remove_names_the_exact_song() {
        let mut s = TuiState::new();
        s.mode = Mode::Command;
        s.input = "clear".into();
        assert_eq!(s.handle_key(key(KeyCode::Enter)), Some(Intent::Announce(CLEAR_LINE.into())));
        assert_eq!(s.mode, Mode::Normal);
        s.mode = Mode::Command;
        s.input = "restore".into();
        assert_eq!(s.handle_key(key(KeyCode::Enter)), Some(Intent::Nl(RESTORE_PHRASE.into())));
        s.now.file = Some("song/s-7".into());
        s.mode = Mode::Command;
        s.input = "remove".into();
        assert_eq!(s.handle_key(key(KeyCode::Enter)), Some(Intent::Nl("remove song/s-7 from the library".into())));
        // An acted remove-from-library arms `u` to restore it.
        let mut a = live("nl-c3", "remove \"x\" from the library");
        a.kind = "library".into();
        s.absorb_announcements(vec![a.clone()], true, false);
        assert!(!s.restore_on_undo);
        a.state = "acted".into();
        s.absorb_announcements(vec![a], false, false);
        assert!(s.restore_on_undo);
    }

    fn brow(label: &str, uri: &str, is_dir: bool) -> BrowseRow {
        BrowseRow { label: label.into(), uri: uri.into(), is_dir, song_count: None, artist: None, album_uri: None, artist_uri: None, on_disk: None, starred: false, }
    }

    #[test]
    fn screen_switch_keys_set_screen_and_intent() {
        let mut s = TuiState::new();
        assert_eq!(s.handle_key(key(KeyCode::F(2))), Some(Intent::ShowScreen(Screen::Albums)));
        assert_eq!(s.screen, Screen::Albums);
        assert_eq!(s.handle_key(key(KeyCode::F(4))), Some(Intent::ShowScreen(Screen::Playlists)));
        assert_eq!(s.screen, Screen::Playlists);
        assert_eq!(s.handle_key(key(KeyCode::F(1))), Some(Intent::ShowScreen(Screen::Queue)));
        assert_eq!(s.screen, Screen::Queue);
    }

    #[test]
    fn nav_moves_active_screen_cursor() {
        let mut s = TuiState::new();
        s.apply_snapshot(NowPlaying::default(), vec![item(0), item(1), item(2)]);
        s.albums.rows = vec![brow("a", "album/1", true), brow("b", "album/2", true), brow("c", "album/3", true)];
        s.screen = Screen::Albums;
        s.handle_key(ch('j'));
        assert_eq!(s.albums.selected, 1);
        s.handle_key(ch('j'));
        s.handle_key(ch('j')); // clamp, no wrap
        assert_eq!(s.albums.selected, 2);
        s.handle_key(ch('k'));
        assert_eq!(s.albums.selected, 1);
        // Queue cursor untouched.
        assert_eq!(s.selected, 0);
    }

    #[test]
    fn enter_is_contextual_per_screen() {
        let mut s = TuiState::new();
        s.apply_snapshot(NowPlaying::default(), vec![item(4), item(5)]);
        s.selected = 1;
        // Queue: play selected pos.
        assert_eq!(s.handle_key(key(KeyCode::Enter)), Some(Intent::Command("play 5".into())));
        // Albums: Enter now PLAYS both a dir (enqueue album + play first) and a song.
        s.albums.rows = vec![brow("X", "album/9", true), brow("song", "song/7", false)];
        s.screen = Screen::Albums;
        assert_eq!(
            s.handle_key(key(KeyCode::Enter)),
            Some(Intent::Enqueue { uri: "album/9".into(), play: true })
        );
        s.albums.selected = 1;
        assert_eq!(
            s.handle_key(key(KeyCode::Enter)),
            Some(Intent::Enqueue { uri: "song/7".into(), play: true })
        );
        // Playlists -> LoadPlaylist(name).
        s.playlists.rows = vec![brow("Starred", "Starred", false)];
        s.screen = Screen::Playlists;
        assert_eq!(s.handle_key(key(KeyCode::Enter)), Some(Intent::LoadPlaylist("Starred".into())));
    }

    #[test]
    fn browse_back_needs_stack_and_screen() {
        let mut s = TuiState::new();
        // Queue: h is a no-op.
        assert_eq!(s.handle_key(ch('h')), None);
        s.screen = Screen::Albums;
        // No stack yet -> no-op.
        assert_eq!(s.handle_key(ch('h')), None);
        s.albums.stack.push(("list/newest".into(), 0));
        assert_eq!(s.handle_key(ch('h')), Some(Intent::BrowseBack));
        assert_eq!(s.handle_key(key(KeyCode::Left)), Some(Intent::BrowseBack));
    }

    #[test]
    fn transport_keys_work_on_every_screen() {
        let mut s = TuiState::new();
        s.screen = Screen::Albums;
        assert_eq!(s.handle_key(ctrl('f')), Some(Intent::Command("seekcur +5".into())));
        assert_eq!(s.handle_key(ch('p')), Some(Intent::Command("pause".into())));
        assert_eq!(s.handle_key(ch('>')), Some(Intent::Command("next".into())));
        assert_eq!(s.handle_key(ch('0')), Some(Intent::Command("knob up".into())));
    }

    #[test]
    fn apply_now_keeps_queue_and_cursor() {
        // The fast refresh path (queue version unchanged) updates only now-playing
        // and must NOT touch the held queue or the cursor.
        let mut s = TuiState::new();
        s.apply_snapshot(NowPlaying::default(), vec![item(0), item(1), item(2)]);
        s.selected = 2;
        let mut np = NowPlaying::default();
        np.title = Some("New Track".into());
        s.apply_now(np);
        assert_eq!(s.now.title.as_deref(), Some("New Track"), "now-playing updated");
        assert_eq!(s.queue.len(), 3, "queue untouched");
        assert_eq!(s.selected, 2, "cursor untouched");
    }

    #[test]
    fn empty_browse_enter_and_move_noop() {
        let mut s = TuiState::new();
        s.screen = Screen::Albums;
        assert_eq!(s.handle_key(key(KeyCode::Enter)), None);
        s.handle_key(ch('j'));
        assert_eq!(s.albums.selected, 0);
    }

    #[test]
    fn parse_browse_groups_dirs_songs_playlists() {
        let pairs: Vec<(String, String)> = vec![
            ("directory".into(), "album/1".into()),
            ("Album".into(), "X".into()),
            ("file".into(), "song/9".into()),
            ("Title".into(), "T".into()),
            ("Artist".into(), "A".into()),
            ("playlist".into(), "Starred".into()),
        ];
        let rows = parse_browse(&pairs);
        assert_eq!(rows.len(), 3);
        assert_eq!(
            rows[0],
            BrowseRow { label: "X".into(), uri: "album/1".into(), is_dir: true, song_count: None, artist: None, album_uri: None, artist_uri: None, on_disk: None, starred: false, }
        );
        assert_eq!(
            rows[1],
            // The credit is folded into the label the eye reads AND kept raw: the
            // composed "T - A" is a display string, so "go to artist" needs "A" alone.
            BrowseRow { label: "T - A".into(), uri: "song/9".into(), is_dir: false, song_count: None, artist: Some("A".into()), album_uri: None, artist_uri: None, on_disk: None, starred: false, }
        );
        assert_eq!(
            rows[2],
            BrowseRow {
                label: "Starred".into(),
                uri: "Starred".into(),
                is_dir: false,
                song_count: None,
                artist: None,
                album_uri: None, artist_uri: None, on_disk: None, starred: false,
            }
        );
    }

    #[test]
    fn key_f4_opens_dj_view() {
        let mut s = TuiState::new();
        assert_eq!(s.handle_key(key(KeyCode::F(5))), Some(Intent::ShowScreen(Screen::Dj)));
        assert_eq!(s.screen, Screen::Dj);
    }

    #[test]
    fn dj_input_builds_and_submits_as_cc() {
        let mut s = TuiState::new();
        s.handle_key(key(KeyCode::F(5)));
        assert_eq!(s.screen, Screen::Dj);
        // Printable chars build the ask> line (never shadowed by nav/verb keys like
        // `p`/`j`/`q`, which would be transport/nav on other screens).
        for c in "pause the 3rd".chars() {
            assert_eq!(s.handle_key(ch(c)), None);
        }
        assert_eq!(s.dj_input, "pause the 3rd");
        // Backspace edits.
        s.handle_key(key(KeyCode::Backspace));
        assert_eq!(s.dj_input, "pause the 3r");
        // Enter submits the whole line as a CC translation (always NL), logs the
        // query, sets the thinking phase, and clears the input.
        s.dj_input = "fade out".into();
        assert_eq!(s.handle_key(key(KeyCode::Enter)), Some(Intent::Cc("fade out".into())));
        assert_eq!(s.dj_input, "");
        assert_eq!(s.dj_phase.as_deref(), Some("thinking..."));
        assert!(s.dj_log.iter().any(|l| l.contains("> fade out")));
        // A blank Enter is a no-op (no spurious CC call).
        let mut s2 = TuiState::new();
        s2.handle_key(key(KeyCode::F(5)));
        assert_eq!(s2.handle_key(key(KeyCode::Enter)), None);
    }

    #[test]
    fn dj_bare_favorite_phrase_stars_current_track() {
        // A bare-favorite phrase typed in the DJ view routes through the SAME
        // route() the ':' line uses, so it stars the current track instead of
        // falling to the CC translator (which has no favorite capability).
        let mut s = TuiState::new();
        s.now.file = Some("song/7".into());
        s.handle_key(key(KeyCode::F(5)));
        s.dj_input = "favorite this song".into();
        assert_eq!(
            s.handle_key(key(KeyCode::Enter)),
            Some(Intent::Command("playlistadd Starred song/7".into()))
        );
        // No spurious CC thinking phase on the favorite path.
        assert_eq!(s.dj_phase, None);
        assert_eq!(s.dj_input, "");
    }

    #[test]
    fn dj_bare_queue_verb_routes_to_command_not_cc() {
        // A bare control verb typed in the DJ pane must run the DETERMINISTIC verb
        // path (never Claude, which cannot express clear/next and would no-op).
        let mut s = TuiState::new();
        s.handle_key(key(KeyCode::F(5)));
        s.dj_input = "next".into();
        assert_eq!(
            s.handle_key(key(KeyCode::Enter)),
            Some(Intent::Command("next".into()))
        );
        // No CC thinking phase on the verb path.
        assert_eq!(s.dj_phase, None);
        // Feedback is surfaced in the DJ pane scrollback.
        assert!(s.dj_log.iter().any(|l| l.contains("ok: next")));

        // `clear` ANNOUNCES (a countdown anyone can refuse), never a silent run.
        let mut s = TuiState::new();
        s.handle_key(key(KeyCode::F(5)));
        s.dj_input = "clear".into();
        assert_eq!(s.handle_key(key(KeyCode::Enter)), Some(Intent::Announce(CLEAR_LINE.into())));
        assert_eq!(s.dj_phase, None);

        // A fuzzy phrase still goes to CC (the translator path).
        let mut s = TuiState::new();
        s.handle_key(key(KeyCode::F(5)));
        s.dj_input = "fade out slowly".into();
        assert_eq!(
            s.handle_key(key(KeyCode::Enter)),
            Some(Intent::Cc("fade out slowly".into()))
        );
        assert_eq!(s.dj_phase.as_deref(), Some("thinking..."));
    }

    #[test]
    fn dj_rules_pin_sends_fuzzy_phrase_to_daemon_nl() {
        let mut s = TuiState::new();
        s.nl_translator = NlTranslatorPin::Rules;
        s.handle_key(key(KeyCode::F(5)));
        s.dj_input = "play something calmer".into();
        assert_eq!(
            s.handle_key(key(KeyCode::Enter)),
            Some(Intent::Nl("play something calmer".into()))
        );
        assert_eq!(s.dj_phase, None, "rules pin must not open the CC thinking phase");
    }

    #[test]
    fn colon_claude_pin_sends_phrase_to_cc() {
        let mut s = TuiState::new();
        s.nl_translator = NlTranslatorPin::Claude;
        s.mode = Mode::Command;
        s.input = "fade out".into();
        assert_eq!(
            s.handle_key(key(KeyCode::Enter)),
            Some(Intent::Cc("fade out".into()))
        );
        assert_eq!(s.dj_phase.as_deref(), Some("thinking..."));
    }

    #[test]
    fn dj_esc_returns_to_queue() {
        let mut s = TuiState::new();
        s.handle_key(key(KeyCode::F(5)));
        s.dj_input = "half typed".into();
        assert_eq!(s.handle_key(key(KeyCode::Esc)), Some(Intent::ShowScreen(Screen::Queue)));
        assert_eq!(s.screen, Screen::Queue);
        assert_eq!(s.dj_input, "");
    }

    #[test]
    fn dj_log_folds_and_bounds() {
        let mut s = TuiState::new();
        for i in 0..250 {
            s.push_dj_log(format!("line {i}"));
        }
        // Bounded at 200, newest kept.
        assert_eq!(s.dj_log.len(), 200);
        assert_eq!(s.dj_log.last().unwrap().single(), Some("line 249"));
        assert_eq!(s.dj_log.first().unwrap().single(), Some("line 50"));
    }

    #[test]
    fn normalize_level_maps_floor_ceiling_and_gamma() {
        // At/below the floor -> 0; at/above the ceiling -> 1.
        assert_eq!(normalize_level(-54.0), 0.0);
        assert_eq!(normalize_level(-90.0), 0.0);
        assert!((normalize_level(-6.0) - 1.0).abs() < 1e-6);
        assert!((normalize_level(0.0) - 1.0).abs() < 1e-6);
        // Midpoint sits above the linear 0.5 because of the <1 gamma (quiet expand).
        let mid = normalize_level(-30.0);
        assert!(mid > 0.5 && mid < 1.0, "gamma lifts the mid: {mid}");
        // Monotone increasing.
        assert!(normalize_level(-40.0) < normalize_level(-20.0));
    }

    #[test]
    fn envelope_attack_faster_than_release() {
        // From rest, a step UP rises quickly; a step DOWN of the same size falls
        // slower - the asymmetric ballistics (attack 60ms vs release 350ms).
        let dt = 0.05; // one ~20fps frame
        let up = envelope_step(0.0, 1.0, dt);
        let down = 1.0 - envelope_step(1.0, 0.0, dt);
        assert!(up > down, "attack ({up}) outpaces release ({down})");
        // A zero dt makes no move; the envelope converges toward the target over
        // repeated steps and never overshoots.
        assert_eq!(envelope_step(0.3, 0.9, 0.0), 0.3);
        let mut a = 0.0f32;
        for _ in 0..200 {
            a = envelope_step(a, 1.0, dt);
        }
        assert!(a > 0.99 && a <= 1.0, "converges to the target without overshoot: {a}");
    }

    #[test]
    fn disconnect_clears_the_board_reconnect_banner() {
        let mut s = TuiState::new();
        s.absorb_announcements(vec![live("nl-a1", "pause")], true, false);
        s.mark_disconnected();
        assert!(!s.connected);
        assert!(s.board.is_empty(), "refilled from nl status once back");
        assert_eq!(s.mode, Mode::Normal);
        assert!(s.status_msg.as_ref().unwrap().contains("reconnecting"));
        s.mark_connected();
        assert!(s.connected);
        assert!(s.status_msg.as_ref().unwrap().contains("reconnected"));
    }

    #[test]
    fn a_draft_line_ends_with_its_socket() {
        let mut s = TuiState::new();
        s.open_feedback_line();
        assert!(s.feedback_line);
        s.mark_disconnected();
        assert!(!s.feedback_line, "the next `:` is a command, not the dead draft");
        s.open_feedback_line();
        s.mode = Mode::Normal;
        s.apply_act(keymap::Act::CommandLine);
        assert!(!s.feedback_line, "`:` always opens the command line");
    }
    // The row context menu.

    /// A Find hit row, with only the fields a menu fixture actually states.
    fn hit_row(
        kind: crate::find::FindKind,
        label: &str,
        uri: &str,
        artist: Option<&str>,
    ) -> crate::find::FindRow {
        crate::find::FindRow {
            kind,
            label: label.into(),
            uri: uri.into(),
            trailer: String::new(),
            song_count: None,
            album_uri: None, artist_uri: None,
            artist: artist.map(str::to_string),
        }
    }


    #[test]
    fn cursor_target_names_the_row_the_eye_is_on_for_every_screen() {
        use crate::find::{FindKind, Focus};
        use crate::menu::{Origin, TargetKind};
        // The trap this resolver exists to avoid: a POPULATED queue under every other
        // screen. A per-screen match that forgets to claim the Find hits (or the
        // playlists) falls through to `self.queue[self.selected]` and describes a row
        // the user is not even looking at.
        let fresh = || {
            let mut s = TuiState::new();
            let mut it = item(0);
            it.album_uri = Some("album/queue".into());
            it.artist = Some("Queue Artist".into());
            s.apply_snapshot(NowPlaying::default(), vec![it, item(1)]);
            s.albums.rows = vec![brow("Volume Alpha", "album/9", true)];
            s.playlists.rows = vec![brow("Starred", "Starred", false)];
            s.artists.rows = vec![brow("Artist Alpha", "artist/3", true)];
            s.find.hits.rows = vec![hit_row(FindKind::Album, "Hit", "album/hit", Some("C418"))];
            s.find.drill.rows = vec![BrowseRow {
                label: "Sweden - C418".into(),
                uri: "song/drill".into(),
                is_dir: false,
                song_count: None,
                artist: Some("C418".into()),
                album_uri: Some("album/drill".into()), artist_uri: None, on_disk: None, starred: false,
            }];
            s
        };

        let s = fresh();
        let t = s.cursor_target().expect("the queue row");
        assert_eq!(t.origin, Origin::Queue { pos: 0 });
        assert_eq!(t.kind, TargetKind::LibrarySong);
        assert_eq!(t.uri.as_deref(), Some("song/0"));
        assert_eq!(t.album_uri.as_deref(), Some("album/queue"));
        assert_eq!(t.artist.as_deref(), Some("Queue Artist"));

        let mut s = fresh();
        s.screen = Screen::Albums;
        let t = s.cursor_target().expect("the album row");
        assert_eq!((t.kind, t.origin), (TargetKind::Album, Origin::Browse));
        assert_eq!(t.uri.as_deref(), Some("album/9"));

        // A playlist row is a NAME; no uri prefix can reveal that, so the SCREEN says it.
        let mut s = fresh();
        s.screen = Screen::Playlists;
        let t = s.cursor_target().expect("the playlist row");
        assert_eq!(t.kind, TargetKind::Playlist);
        assert_eq!(t.uri.as_deref(), Some("Starred"));

        // Off-drill, Find shows the HITS - which are not a `Browse`, so a resolver that
        // consulted active_browse() first would silently return the QUEUE row here.
        let mut s = fresh();
        s.screen = Screen::Find;
        s.find.focus = Focus::Results;
        let t = s.cursor_target().expect("the hit row");
        assert_eq!((t.kind, t.origin), (TargetKind::Album, Origin::FindHit));
        assert_eq!(t.uri.as_deref(), Some("album/hit"));
        assert_eq!(t.artist.as_deref(), Some("C418"));

        // Drilling, the same screen shows the drill rows instead.
        s.find.drilling = true;
        let t = s.cursor_target().expect("the drilled row");
        assert_eq!((t.kind, t.origin), (TargetKind::LibrarySong, Origin::Browse));
        assert_eq!(t.uri.as_deref(), Some("song/drill"));
        assert_eq!(t.album_uri.as_deref(), Some("album/drill"));
        assert_eq!(t.artist.as_deref(), Some("C418"));

        // An empty list has no row to describe - never a popup over nothing.
        let mut s = TuiState::new();
        assert!(s.cursor_target().is_none(), "an empty queue has no target");
        s.screen = Screen::Albums;
        assert!(s.cursor_target().is_none(), "an empty browse has no target");
        s.screen = Screen::Find;
        assert!(s.cursor_target().is_none(), "an empty hit list has no target");
        // The DJ ask line owns every printable key, so `o` never reaches dispatch there.
        s.screen = Screen::Dj;
        assert!(s.cursor_target().is_none());
    }

    #[test]
    fn a_queue_target_carries_the_mpd_pos_not_the_row_index() {
        // `play` / `delete` address by POSITION, and the two only coincide while the
        // queue is dense. A resolver that handed the row index over would delete the
        // wrong track on any sparse listing.
        let mut s = TuiState::new();
        let mut a = item(0);
        a.pos = 7;
        let mut b = item(1);
        b.pos = 11;
        s.apply_snapshot(NowPlaying::default(), vec![a, b]);
        s.selected = 1;
        assert_eq!(
            s.cursor_target().unwrap().origin,
            crate::menu::Origin::Queue { pos: 11 }
        );
    }

    #[test]
    fn o_opens_the_menu_on_every_screen_and_esc_closes_it() {
        use crate::find::{FindKind, Focus};
        let screens = [Screen::Queue, Screen::Albums, Screen::Artists, Screen::Playlists, Screen::Find];
        for screen in screens {
            let mut s = TuiState::new();
            s.apply_snapshot(NowPlaying::default(), vec![item(0)]);
            s.albums.rows = vec![brow("Volume Alpha", "album/9", true)];
            s.playlists.rows = vec![brow("Starred", "Starred", false)];
            s.artists.rows = vec![brow("Artist Alpha", "artist/3", true)];
            s.find.hits.rows = vec![hit_row(FindKind::Song, "Sweden", "song/1", None)];
            s.find.focus = Focus::Results;
            s.screen = screen;
            assert_eq!(s.handle_key(ch('o')), None, "{screen:?}: opening emits no intent");
            let menu = s.menu.as_ref().unwrap_or_else(|| panic!("{screen:?} has no menu"));
            assert!(!menu.rows.is_empty(), "{screen:?}: an empty menu is a dead popup");
            // The cursor parks on the first LIVE row, so Enter is never a refusal.
            assert!(
                matches!(menu.rows[menu.selected].avail, crate::menu::Avail::Yes(_)),
                "{screen:?}: the preselected row is blocked"
            );
            assert_eq!(s.handle_key(key(KeyCode::Esc)), None);
            assert!(s.menu.is_none(), "{screen:?}: Esc closes the menu");
        }
    }

    #[test]
    fn o_on_an_empty_list_says_so_instead_of_flashing_an_empty_popup() {
        let mut s = TuiState::new();
        assert_eq!(s.handle_key(ch('o')), None);
        assert!(s.menu.is_none());
        assert_eq!(s.status_msg.as_deref(), Some("nothing here"));
    }

    #[test]
    fn shift_o_opens_the_playing_track_and_says_so_when_nothing_is() {
        use crate::menu::{Origin, TargetKind};
        // Nothing playing: a reason, never a silently dead key.
        let mut s = TuiState::new();
        assert_eq!(s.handle_key(ch('O')), None);
        assert!(s.menu.is_none());
        assert_eq!(s.status_msg.as_deref(), Some("nothing is playing"));

        // A library song, reached from a screen whose cursor is somewhere else entirely
        // - which is the whole point of `O`.
        let now = NowPlaying {
            file: Some("song/5".into()),
            title: Some("Sweden".into()),
            album_uri: Some("album/7".into()),
            artist: Some("C418".into()),
            ..NowPlaying::default()
        };
        s.apply_snapshot(now, vec![item(0)]);
        s.screen = Screen::Albums;
        s.albums.rows = vec![brow("Elsewhere", "album/99", true)];
        assert_eq!(s.handle_key(ch('O')), None);
        let m = s.menu.as_ref().expect("the playing track has a menu");
        assert_eq!(m.target.origin, Origin::NowPlaying);
        assert_eq!(m.target.kind, TargetKind::LibrarySong);
        assert_eq!(m.target.label, "Sweden");
        assert_eq!(m.target.album_uri.as_deref(), Some("album/7"));
    }

    #[test]
    fn shift_o_on_a_recognized_stream_keeps_the_library_actions() {
        use crate::menu::{MenuAction, TargetKind};
        let mut s = TuiState::new();
        let now = NowPlaying {
            file: Some("https://stream-relay.ntslive.net/1".into()),
            name: Some("NTS 1".into()),
            match_uri: Some("song/42".into()),
            starred: false,
            ..NowPlaying::default()
        };
        s.apply_now(now);
        s.handle_key(ch('O'));
        let m = s.menu.as_ref().unwrap();
        assert_eq!(m.target.kind, TargetKind::Stream);
        assert_eq!(m.target.label, "NTS 1", "the station name, not the bare url");
        // The star and the radio seed both come off the MATCHED track, exactly as C-s
        // already does - the stream url stays the target's own uri.
        assert!(m.rows.iter().any(|r| r.avail
            == crate::menu::Avail::Yes(MenuAction::Favorite("song/42".into()))));
        assert!(m.rows.iter().any(|r| r.avail
            == crate::menu::Avail::Yes(MenuAction::Radio("song/42".into()))));
    }

    #[test]
    fn the_open_menu_swallows_every_key_it_does_not_claim() {
        // A true modal: a transport key must not act on something the popup does not
        // even name, and a nav key must not move the cursor out from under a snapshot.
        let mut s = TuiState::new();
        s.apply_snapshot(NowPlaying::default(), vec![item(0), item(1), item(2)]);
        s.handle_key(ch('o'));
        assert!(s.menu.is_some());
        assert_eq!(s.handle_key(ch('>')), None, "next track is swallowed");
        assert_eq!(s.handle_key(ch(':')), None, "the command line is swallowed");
        assert_eq!(s.handle_key(ch('s')), Some(cmd("playlistadd Starred song/0")),
            "a hotkey runs its OWN row - `s` is the menu's star, not the global one");
        s.handle_key(ch('o'));
        assert_eq!(s.mode, Mode::Normal, "and no mode change leaked through");
        assert_eq!(s.selected, 0, "the queue cursor never moved");
        assert!(s.menu.is_some(), "and the menu is still open");
        // j/k move the POPUP, not the list underneath.
        let before = s.menu.as_ref().unwrap().selected;
        s.handle_key(ch('j'));
        assert_eq!(s.menu.as_ref().unwrap().selected, before + 1);
        assert_eq!(s.selected, 0);
        s.handle_key(ch('G'));
        let last = s.menu.as_ref().unwrap().rows.len() - 1;
        assert_eq!(s.menu.as_ref().unwrap().selected, last);
        s.handle_key(ch('g'));
        assert_eq!(s.menu.as_ref().unwrap().selected, 0);
        // `p` is the menu's OWN "play now" hotkey, so it jumps to the row the popup
        // names - the global pause never sees it, which is the property that matters.
        assert_eq!(s.handle_key(ch('p')), Some(cmd("play 0")));
        assert!(s.menu.is_none());
    }

    #[test]
    fn the_menu_and_the_help_overlay_are_never_both_open() {
        // Mutually exclusive BY CONSTRUCTION rather than by an ordering the two
        // intercepts would each have to remember.
        let mut s = TuiState::new();
        s.apply_snapshot(NowPlaying::default(), vec![item(0)]);
        s.handle_key(ch('?'));
        assert!(s.help_open);
        // With help open, `o` is swallowed by the help modal (it is the inner one).
        s.handle_key(ch('o'));
        assert!(s.menu.is_none(), "the help modal swallows it");
        s.handle_key(key(KeyCode::Esc));
        s.handle_key(ch('o'));
        assert!(s.menu.is_some());
        s.help_open = true;
        s.open_menu(s.cursor_target().unwrap());
        assert!(!s.help_open, "opening the menu closes help");
    }

    #[test]
    fn go_to_album_reveals_the_album_in_the_find_drill() {
        // The one pane that can show an arbitrary path without clobbering another
        // screen's cursor or nav stack. `drilling` stays false so main.rs takes the
        // Find-ENTRY branch of browse_into (depth 0, empty stack, free back-out).
        let mut s = TuiState::new();
        let mut it = item(0);
        it.album_uri = Some("album/7".into());
        s.apply_snapshot(NowPlaying::default(), vec![it]);
        s.handle_key(ch('o'));
        assert_eq!(s.handle_key(ch('b')), Some(Intent::BrowseInto("album/7".into())));
        assert_eq!(s.screen, Screen::Find);
        assert!(!s.find.drilling);
        assert_eq!(s.find.focus, crate::find::Focus::Results);
        assert!(s.menu.is_none(), "a run row closes the menu");
        assert_eq!(s.status_msg.as_deref(), Some("showing t0"));
    }

    #[test]
    fn go_to_artist_runs_a_real_library_query_and_marks_it_in_flight() {
        // There is no artist uri on the wire yet, so this is a SEARCH - and the row
        // says so. It must go through the same submit path Enter on the query line
        // uses, or the two would drift on history / phase / the echoed query.
        let mut s = TuiState::new();
        let mut it = item(0);
        it.artist = Some("Alice Coltrane".into());
        s.apply_snapshot(NowPlaying::default(), vec![it]);
        s.handle_key(ch('o'));
        let row = s
            .menu
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .find(|r| r.item == crate::menu::MenuItem::GoToArtist)
            .unwrap();
        assert_eq!(row.label, "go to artist (search)", "honest about being a search");
        assert_eq!(s.handle_key(ch('t')), Some(Intent::Find("Alice Coltrane".into())));
        assert_eq!(s.screen, Screen::Find);
        assert_eq!(s.find.query, "Alice Coltrane", "the screen says what it asked");
        assert_eq!(s.find.submitted, "Alice Coltrane");
        assert_eq!(
            s.find.phase,
            crate::find::Phase::Loading("Alice Coltrane".into()),
            "the spinner turns while it is in flight"
        );
        assert_eq!(s.find.history.first().map(String::as_str), Some("Alice Coltrane"));
    }

    #[test]
    fn a_blocked_pick_says_why_and_leaves_the_menu_open() {
        // A refusal is information, and the next row is one keystroke away - so the
        // popup must NOT close under the user for a key that did nothing.
        let mut s = TuiState::new();
        // A queue song with no album uri: the family applies, this listing lacks it.
        s.apply_snapshot(NowPlaying::default(), vec![item(0)]);
        s.handle_key(ch('o'));
        assert_eq!(s.handle_key(ch('b')), None);
        assert_eq!(s.status_msg.as_deref(), Some("this listing carries no album uri"));
        assert!(s.menu.is_some(), "the menu stays open on a refusal");
        // And picking a live row from the still-open menu works.
        assert_eq!(s.handle_key(ch('p')), Some(cmd("play 0")));
        assert!(s.menu.is_none());
    }

    #[test]
    fn a_letter_the_menu_does_not_list_is_swallowed_not_leaked() {
        let mut s = TuiState::new();
        s.apply_snapshot(NowPlaying::default(), vec![item(0)]);
        s.handle_key(ch('o'));
        // `a` (add to queue) is absent on a queue row - it is already queued.
        assert_eq!(s.handle_key(ch('a')), None);
        assert!(s.menu.is_some());
        assert_eq!(s.status_msg, None, "an unlisted key means nothing here, silently");
    }

    #[test]
    fn enter_runs_the_highlighted_row_and_l_is_the_same_gesture() {
        let mut s = TuiState::new();
        s.apply_snapshot(NowPlaying::default(), vec![item(0), item(1)]);
        s.selected = 1;
        s.handle_key(ch('o'));
        assert_eq!(s.handle_key(key(KeyCode::Enter)), Some(cmd("play 1")));
        s.handle_key(ch('o'));
        assert_eq!(s.handle_key(ch('l')), Some(cmd("play 1")), "l runs it too");
    }

    #[test]
    fn a_same_length_reorder_under_the_popup_refuses_rather_than_acting() {
        // The event loop closes the menu when the queue LENGTH changes; this is the
        // reorder that length alone cannot see, so dispatch re-checks the uri at the
        // snapshot pos before playing or deleting.
        let mut s = TuiState::new();
        s.apply_snapshot(NowPlaying::default(), vec![item(0), item(1)]);
        s.selected = 1;
        s.handle_key(ch('o'));
        // The rows swap places, keeping both the length and the positions.
        let mut a = item(1);
        a.pos = 0;
        let mut b = item(0);
        b.pos = 1;
        s.apply_snapshot(NowPlaying::default(), vec![a, b]);
        assert_eq!(s.handle_key(ch('x')), None, "remove refuses on a moved row");
        assert_eq!(s.status_msg.as_deref(), Some("the queue moved - reopen the menu"));
        // And the same guard covers the jump.
        s.handle_key(ch('o'));
        s.selected = 1;
        assert_eq!(s.handle_key(ch('p')), Some(cmd("play 1")), "an unmoved row still runs");
    }

    #[test]
    fn remove_from_queue_deletes_the_snapshot_position() {
        let mut s = TuiState::new();
        s.apply_snapshot(NowPlaying::default(), vec![item(0), item(1), item(2)]);
        s.selected = 2;
        s.handle_key(ch('o'));
        assert_eq!(s.handle_key(ch('x')), Some(cmd("delete 2")));
        assert!(s.menu.is_none());
    }

    #[test]
    fn the_menu_radio_row_shares_the_bare_r_keys_gate_and_its_reasons() {
        use crate::find::{FindKind, Focus};
        // One gate, one set of reason strings: the popup row and `r` cannot drift.
        let mut s = TuiState::new();
        s.screen = Screen::Find;
        s.find.focus = Focus::Results;
        s.find.hits.rows = vec![hit_row(FindKind::Album, "Volume Alpha", "album/9", None)];
        s.handle_key(ch('o'));
        assert_eq!(s.handle_key(ch('r')), Some(cmd("radio album/9")));
        assert_eq!(s.status_msg.as_deref(), Some("radio from Volume Alpha"));
    }

    #[test]
    fn a_playlist_row_loads_from_the_menu_exactly_as_enter_does() {
        let mut s = TuiState::new();
        s.screen = Screen::Playlists;
        s.playlists.rows = vec![brow("Starred", "Starred", false)];
        s.handle_key(ch('o'));
        // Row 0 is the blocked "open contents"; the cursor parks on the load below it.
        assert_eq!(s.handle_key(key(KeyCode::Enter)), Some(Intent::LoadPlaylist("Starred".into())));
    }

    #[test]
    fn an_album_row_opens_its_contents_from_the_menu_just_as_l_drills_it() {
        let mut s = TuiState::new();
        s.screen = Screen::Albums;
        s.albums.rows = vec![brow("Volume Alpha", "album/9", true)];
        s.handle_key(ch('o'));
        // OpenContents is row 0 and preselected, so `o` then Enter still drills.
        assert_eq!(
            s.handle_key(key(KeyCode::Enter)),
            Some(Intent::BrowseInto("album/9".into()))
        );
    }

    #[test]
    fn ctrl_n_and_ctrl_p_move_the_menu_cursor() {
        let mut s = TuiState::new();
        s.apply_snapshot(NowPlaying::default(), vec![item(0)]);
        s.handle_key(ch('o'));
        s.handle_key(ctrl('n'));
        assert_eq!(s.menu.as_ref().unwrap().selected, 1);
        s.handle_key(ctrl('p'));
        assert_eq!(s.menu.as_ref().unwrap().selected, 0);
        assert_eq!(s.selected, 0, "and never the queue underneath");
    }

    /// An album listing whose title is still its raw path names itself from the
    /// `Album` pair every song row carries (the live `lsinfo album/<id>` shape).
    #[test]
    fn an_unnamed_album_listing_takes_its_title_from_the_album_pair() {
        let pairs: Vec<(String, String)> = [
            ("file", "song/6lwfyStSzzVhdW6HZ2WJdJ"),
            ("Title", "The Peacocks"),
            ("Artist", "Aruan Ortiz"),
            ("Album", "Junjo"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let p = "album/0R99v5y8Ta6qQroEdhZXY6";
        assert_eq!(listing_title(p, p.into(), &pairs), "Junjo");
        // A title someone already chose is kept, and non-album paths are left alone.
        assert_eq!(listing_title(p, "Junjo (row)".into(), &pairs), "Junjo (row)");
        assert_eq!(listing_title("artist/x", "artist/x".into(), &pairs), "artist/x");
        // An empty album listing has nothing to say; keep the path rather than invent.
        assert_eq!(listing_title(p, p.into(), &[]), p);
    }

    #[test]
    fn parse_browse_keeps_the_raw_artist_and_the_album_uri_off_a_song_row() {
        // Both are pairs `lsinfo` ALREADY carries; the client simply never read them.
        let pairs: Vec<(String, String)> = vec![
            ("file".into(), "song/9".into()),
            ("Title".into(), "Sweden".into()),
            ("Artist".into(), "C418".into()),
            ("X-AlbumUri".into(), "album/7".into()),
            // A dir row must take neither: the pair means something else there.
            ("directory".into(), "album/1".into()),
            ("Album".into(), "Volume Alpha".into()),
        ];
        let rows = parse_browse(&pairs);
        assert_eq!(rows[0].label, "Sweden - C418", "the eye still reads the credit");
        assert_eq!(rows[0].artist.as_deref(), Some("C418"), "and the query gets it raw");
        assert_eq!(rows[0].album_uri.as_deref(), Some("album/7"));
        assert_eq!(rows[1].artist, None);
        assert_eq!(rows[1].album_uri, None);
    }

    #[test]
    fn a_menu_jump_to_find_never_leaves_the_previous_querys_hits_actionable() {
        use crate::find::{FindKind, Focus};
        // THE hazard of landing the cursor on the results half: `find.hits` and
        // `find.selected` are only replaced when the response lands, so for the whole
        // round trip the PREVIOUS query's rows are the visible AND actionable list,
        // with the old cursor index intact. Enter would enqueue and PLAY an unrelated
        // track over what is playing, and `s` would write a star into the user's
        // library. The query line does not have this hole because it keeps focus on the
        // text, where those keys are captured as input.
        let stale = |s: &mut TuiState| {
            s.find.hits.rows = vec![
                hit_row(FindKind::Song, "Sweden", "song/9", None),
                hit_row(FindKind::Song, "Wet Hands", "song/1", None),
            ];
            s.find.selected = 1;
        };
        let queue_row = || {
            let mut it = item(0);
            it.artist = Some("Alice Coltrane".into());
            it.album_uri = Some("album/7".into());
            it
        };

        // "go to artist (search)": the window is the whole searchall round trip.
        let mut s = TuiState::new();
        s.apply_snapshot(NowPlaying::default(), vec![queue_row()]);
        stale(&mut s);
        s.handle_key(ch('o'));
        assert_eq!(s.handle_key(ch('t')), Some(Intent::Find("Alice Coltrane".into())));
        assert_eq!(s.find.focus, Focus::Results);
        assert!(s.find.hits.rows.is_empty(), "the rows go with the question");
        assert_eq!(s.find.selected, 0);
        assert_eq!(s.handle_key(key(KeyCode::Enter)), None, "nothing to play but the old answer");
        assert_eq!(s.handle_key(ch('s')), None, "and nothing to star into the library");

        // "go to album" from a queue row: the window is one key-drain frame, because
        // main.rs drains every pending key before dispatch runs `browse_into` (which is
        // what sets `drilling`). Same rows, same keys, same wrong track.
        let mut s = TuiState::new();
        s.apply_snapshot(NowPlaying::default(), vec![queue_row()]);
        stale(&mut s);
        s.handle_key(ch('o'));
        assert_eq!(s.handle_key(ch('b')), Some(Intent::BrowseInto("album/7".into())));
        assert!(!s.find.drilling, "main.rs still takes the Find-ENTRY branch");
        assert!(s.find.hits.rows.is_empty());
        assert_eq!(s.handle_key(key(KeyCode::Enter)), None);

        // But revealing FROM a hit keeps them: that is the one case where backing out
        // to the hits means something, and a key that beats the drill in still acts on
        // the row the popup itself named - not on a stranger.
        let mut s = TuiState::new();
        s.screen = Screen::Find;
        s.find.focus = Focus::Results;
        s.find.hits.rows = vec![crate::find::FindRow {
            album_uri: Some("album/7".into()),
            ..hit_row(FindKind::Song, "Sweden", "song/9", None)
        }];
        s.handle_key(ch('o'));
        assert_eq!(s.handle_key(ch('b')), Some(Intent::BrowseInto("album/7".into())));
        assert_eq!(s.find.hits.rows.len(), 1, "backing out of the drill is still free");
    }

    #[test]
    fn an_announcement_arriving_over_the_menu_leaves_the_menu_its_esc() {
        // An announcement lands ASYNCHRONOUSLY, so it can arrive with the menu open.
        // The strip is not an overlay: the menu keeps the screen and its own Esc, and
        // the next Esc says no.
        let mut s = TuiState::new();
        s.apply_snapshot(NowPlaying::default(), vec![item(0)]);
        s.handle_key(ch('o'));
        assert!(s.menu.is_some());
        s.absorb_announcements(vec![live("nl-a1", "fade out")], false, false);
        assert!(s.menu.is_some(), "the menu stays");
        assert_eq!(s.handle_key(key(KeyCode::Esc)), None, "Esc closes the menu first");
        assert!(s.menu.is_none());
        assert_eq!(s.handle_key(key(KeyCode::Esc)), Some(Intent::CancelAnnouncement("nl-a1".into())));
    }

    #[test]
    fn at_most_one_overlay_is_ever_live_whatever_lands_over_whatever() {
        // The pairwise version of this rule kept shipping incomplete: whatever landed
        // last could leave an earlier overlay standing with every key dead. This
        // asserts the invariant itself over the whole cross product, so the next
        // overlay someone adds cannot quietly reintroduce one arm of it.
        fn live(s: &TuiState) -> Vec<&'static str> {
            let mut v = Vec::new();
            if s.menu.is_some() { v.push("menu"); }
            if s.help_open { v.push("help"); }
            if s.heard_open { v.push("heard"); }
            v
        }
        let openers: Vec<(&str, fn(&mut TuiState))> = vec![
            ("menu", |s: &mut TuiState| {
                let t = s.cursor_target().expect("a queue row resolves");
                s.open_menu(t);
            }),
            ("help", |s: &mut TuiState| { s.apply_act(keymap::Act::HelpToggle); }),
            ("heard", |s: &mut TuiState| s.open_heard(vec!["12:04  a mark".to_string()])),
        ];
        // Every ORDERED pair and triple: whatever is already up, the next thing to land
        // must take the screen alone.
        for (na, a) in &openers {
            for (nb, b) in &openers {
                for (nc, c) in &openers {
                    let mut s = TuiState::new();
                    s.apply_snapshot(NowPlaying::default(), vec![item(0)]);
                    let mut last = "";
                    for (name, open) in [(na, a), (nb, b), (nc, c)] {
                        open(&mut s);
                        last = name;
                        let l = live(&s);
                        assert_eq!(
                            l.len(),
                            1,
                            "{na} then {nb} then {nc}: after {name} the live set was {l:?}; \
                             exactly one thing must own the screen"
                        );
                        assert_eq!(l[0], *name, "the LAST thing to land owns the screen");
                    }
                    assert!(!last.is_empty(), "every sequence lands at least one overlay");
                }
            }
        }
    }

    #[test]
    fn the_menu_and_the_heard_panel_are_never_open_at_the_same_time() {
        // The same async shape as the confirm above, and the reason `open_menu` closes
        // help: the heard reply LANDS after `t` is pressed, so the menu can be opened in
        // the window between. `key_normal` intercepts the menu ABOVE the heard panel, so
        // both open means the panel is painted over by a modal that swallows the j/k/q
        // the panel needs - a ledger the user asked for, unreadable and unscrollable.
        let mut s = TuiState::new();
        s.apply_snapshot(NowPlaying::default(), vec![item(0)]);
        // Reply lands over an open menu: the panel takes the screen.
        s.handle_key(ch('o'));
        assert!(s.menu.is_some());
        s.open_heard(vec!["12:04  Future Proof  taped 0:30".to_string()]);
        assert!(s.heard_open, "the panel opens");
        assert!(s.menu.is_none(), "and the menu does not survive under it");
        // And the other direction: the panel is up, so `o` must not leave it behind.
        // (The panel swallows `o` while it is open, so drive `open_menu` directly - the
        // guarantee belongs to the opener, not to one key's intercept order.)
        s.heard_open = true;
        let target = s.cursor_target().expect("a queue row resolves");
        s.open_menu(target);
        assert!(s.menu.is_some());
        assert!(!s.heard_open, "the panel closes rather than sitting under the menu");
    }

    #[test]
    fn a_blank_artist_pair_reads_as_absent_not_as_an_empty_query() {
        // An empty `Artist:` is on the wire as often as a missing one. Left live, the
        // row would submit nothing and close the menu with no feedback at all.
        let mut s = TuiState::new();
        let mut it = item(0);
        it.artist = Some("   ".into());
        s.apply_snapshot(NowPlaying::default(), vec![it]);
        assert_eq!(s.cursor_target().unwrap().artist, None);
        s.handle_key(ch('o'));
        assert_eq!(s.handle_key(ch('t')), None);
        assert_eq!(s.status_msg.as_deref(), Some("this listing carries no artist"));
        assert!(s.menu.is_some(), "and it is a stated refusal, not a silent close");
    }
}


/// A shelf row (`Shelves`, `shelf/<genre>`, `list/<smart list>`) browses into albums;
/// it has no queue form.
fn is_shelf_uri(uri: &str) -> bool {
    uri.starts_with("list/") || uri.starts_with("shelf/") || uri == "Shelves"
}
