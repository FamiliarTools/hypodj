//! The IO side. Every socket lives on a std thread; the GTK main loop only ever
//! receives [`Msg`] values over an `async_channel` and never blocks.
//!
//! - ONE command thread owns ONE persistent [`MpdConn`], declared a listening
//!   surface (`hypodj_client djg` or `djq`), so the app's Go now counts on any
//!   announcement (announce-then-act section 5). Requests are serialised on it.
//! - An idle thread parks on `idle player announce` and asks the command thread to
//!   refresh, and on `announce` to read `nl status`, so an agent's announcement
//!   shows in the app and can be cancelled there.
//! - Art and search are slow and stateless, so each runs on its own short-lived
//!   socket and can never delay a transport press.

use std::sync::mpsc::{channel, Receiver, Sender};
use std::thread;
use std::time::Duration;

use hypodj_client::model::{now_playing, parse_journal, parse_queue, NowPlaying, QueueItem};
use hypodj_client::mpd::{MpdConn, MpdError};
use hypodj_client::announce::{self, Announcement};
use hypodj_client::nl::{answer_from_pairs, quote_arg};
use hypodj_client::route::{route, Action};
use hypodj_client::spoken;

use crate::view::{self, AlbumRow, ArtistRow, Hit, SongRow};

/// What the UI asks for.
#[derive(Debug)]
pub enum Req {
    Refresh,
    /// One MPD command line (transport, setvol, add, play).
    Command(String),
    /// Add `uri` to the queue and start playing it.
    PlayUri(String),
    /// What the user typed in the ask entry: routed like `djc`.
    Ask(String),
    /// Go now on this announcement (`nl go <id>`).
    Go(String),
    /// Say no to this announcement (`nl cancel <id>`).
    CancelAnnouncement(String),
    /// Where every announcement stands (`nl status`).
    AnnounceStatus,
    Albums,
    Album { uri: String, title: String },
    /// The artist index (`lsinfo artists`).
    Artists,
    /// One artist's albums (`lsinfo artist/<id>`), joined with what is on disk.
    Artist { uri: String, name: String },
    Search(String),
    Art(String),
    /// The feedback draft's two daemon facts: its greeting version and the
    /// journal's sentences (newest first). The UI attaches the journal only when
    /// the person ticks the box.
    Feedback,
}

/// What the UI receives.
pub enum Msg {
    Snapshot { now: Box<NowPlaying>, queue: Vec<QueueItem> },
    /// The connection is down; the UI says so in words and keeps its last state.
    Down(String),
    Albums { rows: Vec<AlbumRow>, note: Option<String> },
    Album { uri: String, title: String, rows: Vec<SongRow> },
    Artists { rows: Vec<ArtistRow>, note: Option<String> },
    Artist { uri: String, name: String, rows: Vec<AlbumRow> },
    Search { query: String, result: Result<Vec<Hit>, String> },
    Art { file: String, bytes: Option<Vec<u8>> },
    /// One sentence for a toast.
    Say(String),
    /// Announcement records for the row. `own` when they answer this app's own
    /// request (an announce, a cancel, a go).
    Announced { recs: Vec<Announcement>, own: bool },
    /// A whole `nl status` listing.
    AnnounceSync(Vec<Announcement>),
    /// Show the Playing page (the router's `now` / `queue`).
    ShowPlaying,
    /// The answer to [`Req::Feedback`]; `daemon` is `None` when unreachable.
    Feedback { daemon: Option<String>, journal: Vec<String> },
}

pub struct Handles {
    pub cmd: Sender<Req>,
}

/// Start the worker. `kind` is what this app declares itself (`djg`, `djq`): a
/// listening surface, so its Go now counts, and the origin of what it announces.
pub fn spawn(host: String, port: u16, kind: &'static str, out: async_channel::Sender<Msg>) -> Handles {
    let (tx, rx) = channel::<Req>();
    {
        let (h, out) = (host.clone(), out.clone());
        thread::spawn(move || command_thread(&h, port, kind, rx, out));
    }
    {
        let (h, tx) = (host.clone(), tx.clone());
        thread::spawn(move || idle_thread(&h, port, tx));
    }
    let _ = tx.send(Req::Refresh);
    let _ = tx.send(Req::AnnounceStatus);
    let _ = tx.send(Req::Albums);
    let _ = tx.send(Req::Artists);
    Handles { cmd: tx }
}

fn idle_thread(host: &str, port: u16, tx: Sender<Req>) {
    loop {
        let Ok(mut conn) = MpdConn::connect(host, port) else {
            thread::sleep(Duration::from_secs(2));
            continue;
        };
        if conn.clear_read_timeout().is_err() {
            continue;
        }
        while let Ok(changed) = conn.idle_on(&["player", announce::IDLE_SUBSYSTEM]) {
            if changed.iter().any(|c| c == announce::IDLE_SUBSYSTEM) && tx.send(Req::AnnounceStatus).is_err() {
                return;
            }
            if tx.send(Req::Refresh).is_err() {
                return;
            }
        }
        // Dropped: the command thread will notice too; ask it to report.
        if tx.send(Req::Refresh).is_err() {
            return;
        }
        thread::sleep(Duration::from_secs(1));
    }
}

fn command_thread(host: &str, port: u16, kind: &str, rx: Receiver<Req>, out: async_channel::Sender<Msg>) {
    let mut conn: Option<MpdConn> = None;
    // A request read ahead while coalescing refreshes, run next - never dropped.
    let mut ahead: Option<Req> = None;
    while let Some(req) = ahead.take().or_else(|| rx.recv().ok()) {
        // Coalesce a burst of idle wakes into one refresh.
        if matches!(req, Req::Refresh) {
            loop {
                match rx.try_recv() {
                    Ok(Req::Refresh) => continue,
                    Ok(other) => {
                        ahead = Some(other);
                        break;
                    }
                    Err(_) => break,
                }
            }
        }
        // Art and search never touch the command socket.
        match req {
            Req::Art(file) => {
                let (h, out) = (host.to_string(), out.clone());
                thread::spawn(move || {
                    let bytes = hypodj_client::art::fetch_albumart(&h, port, &file);
                    let _ = out.send_blocking(Msg::Art { file, bytes });
                });
                continue;
            }
            Req::Search(query) => {
                let (h, out) = (host.to_string(), out.clone());
                thread::spawn(move || {
                    let result = MpdConn::connect(&h, port)
                        .map_err(|_| "search unavailable - could not reach the player".to_string())
                        .and_then(|mut c| match c.command(&format!("searchall {}", quote_arg(&query))) {
                            Ok(p) => Ok(view::search_hits(&p)),
                            Err(MpdError::Ack(m)) => Err(hypodj_client::nl::map_ack_reason(&m)),
                            Err(_) => Err("search timed out - try a narrower query".into()),
                        });
                    let _ = out.send_blocking(Msg::Search { query, result });
                });
                continue;
            }
            Req::Feedback => {
                let (h, out) = (host.to_string(), out.clone());
                thread::spawn(move || {
                    let msg = match MpdConn::connect(&h, port) {
                        Ok(mut c) => Msg::Feedback {
                            daemon: Some(c.protocol_version().to_string()),
                            journal: c
                                .command("journal")
                                .map(|p| parse_journal(&p).into_iter().map(|e| e.did).collect())
                                .unwrap_or_default(),
                        },
                        Err(_) => Msg::Feedback { daemon: None, journal: Vec::new() },
                    };
                    let _ = out.send_blocking(msg);
                });
                continue;
            }
            Req::Albums => {
                let (h, out) = (host.to_string(), out.clone());
                thread::spawn(move || {
                    let msg = MpdConn::connect(&h, port)
                        .and_then(|mut c| {
                            // A whole-library listing pages through the server and
                            // can outlast the interactive 5 s timeout; nobody is
                            // waiting on a transport press here.
                            let _ = c.set_read_timeout(Some(Duration::from_secs(60)));
                            albums(&mut c)
                        })
                        .unwrap_or_else(|e| Msg::Albums {
                            rows: Vec::new(),
                            note: Some(format!("Could not list albums - {e}")),
                        });
                    let _ = out.send_blocking(msg);
                });
                continue;
            }
            Req::Artists => {
                let (h, out) = (host.to_string(), out.clone());
                thread::spawn(move || {
                    let msg = MpdConn::connect(&h, port)
                        .and_then(|mut c| {
                            // The first listing walks the whole artist index.
                            let _ = c.set_read_timeout(Some(Duration::from_secs(60)));
                            c.command("lsinfo artists")
                        })
                        .map(|p| Msg::Artists { rows: view::artists(&p), note: None })
                        .unwrap_or_else(|e| Msg::Artists {
                            rows: Vec::new(),
                            note: Some(match e {
                                MpdError::Ack(m) => {
                                    format!("Could not list artists: {}", hypodj_client::nl::map_ack_reason(&m))
                                }
                                e => format!("Could not list artists - {e}"),
                            }),
                        });
                    let _ = out.send_blocking(msg);
                });
                continue;
            }
            _ => {}
        }
        if conn.is_none() {
            match open(host, port, kind) {
                Ok((c, refill)) => {
                    conn = Some(c);
                    if let Some(m) = refill {
                        if out.send_blocking(m).is_err() {
                            return;
                        }
                    }
                }
                Err(e) => {
                    let _ = out.send_blocking(Msg::Down(format!("cannot reach the player at {host}:{port} - {e}")));
                    continue;
                }
            }
        }
        let c = conn.as_mut().expect("connected above");
        let mut msgs = Vec::new();
        match handle(c, kind, req, &mut msgs) {
            Ok(()) => {}
            Err(MpdError::Ack(m)) => msgs.push(Msg::Say(spoken::refusal_ack(&m).text())),
            Err(e) => {
                conn = None;
                msgs.push(Msg::Down(format!("lost the player - {e}")));
            }
        }
        for m in msgs {
            if out.send_blocking(m).is_err() {
                return;
            }
        }
    }
}

/// Open the command socket: declare the listening surface, then read where every
/// announcement stands. On a REconnect this refills the row the app cleared when
/// the connection dropped (`Msg::Down`), as dj-gui refills its board.
fn open(host: &str, port: u16, kind: &str) -> Result<(MpdConn, Option<Msg>), MpdError> {
    let mut c = MpdConn::connect(host, port)?;
    // An older daemon ACKs the verb, which changes nothing.
    let _ = c.command(&announce::declare_line(kind));
    // An older daemon with no desk ACKs `nl status`: nothing to show.
    let refill = c.command("nl status").ok().map(|p| Msg::AnnounceSync(announce::from_pairs(&p)));
    Ok((c, refill))
}

fn snapshot(c: &mut MpdConn, msgs: &mut Vec<Msg>) -> Result<(), MpdError> {
    let status = c.command("status")?;
    let current = c.command("currentsong")?;
    let queue = parse_queue(&c.command("playlistinfo")?);
    msgs.push(Msg::Snapshot { now: Box::new(now_playing(&status, &current)), queue });
    Ok(())
}

/// The `Id` an `addid` answered with (an album's first row), if any.
fn play_uri_id(added: &[(String, String)]) -> Option<&str> {
    hypodj_client::model::find(added, "Id").filter(|v| v.parse::<u64>().is_ok())
}

/// One line that answers with announcement records (`plan announce`, `nl`, `nl go`,
/// `nl cancel`). A refusal is said in words; the row then re-reads where every
/// announcement stands, since a refused go leaves its countdown running.
fn announce_line(c: &mut MpdConn, line: &str, msgs: &mut Vec<Msg>) -> Result<(), MpdError> {
    match c.command(line) {
        Ok(pairs) => {
            msgs.push(Msg::Announced { recs: announce::from_pairs(&pairs), own: true });
            Ok(())
        }
        Err(MpdError::Ack(m)) => {
            msgs.push(Msg::Say(spoken::refusal_ack(&m).text()));
            if let Ok(pairs) = c.command("nl status") {
                msgs.push(Msg::AnnounceSync(announce::from_pairs(&pairs)));
            }
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// The line `clear` announces from this app: the whole queue, journaled under the
/// app's own name.
pub fn clear_line(kind: &str) -> String {
    format!("plan announce trigger immediate action clear all origin {kind}")
}

/// The words a typed `restore` and the remove-from-library verb announce through
/// the daemon's library sentences, the same djc and dj-gui send.
pub const RESTORE_PHRASE: &str = "restore the last removed song";
pub const REMOVE_PHRASE: &str = "remove this from the library";

fn handle(c: &mut MpdConn, kind: &str, req: Req, msgs: &mut Vec<Msg>) -> Result<(), MpdError> {
    match req {
        Req::Refresh => snapshot(c, msgs),
        Req::Command(line) => {
            let pairs = c.command(&line)?;
            if let Some(s) = spoken::command_spoken(&line, &pairs) {
                msgs.push(Msg::Say(s.text()));
            }
            snapshot(c, msgs)
        }
        Req::PlayUri(uri) => {
            // `addid` then `playid`: the daemon names the row it added, so an add from
            // another connection between the two cannot make us start the wrong one
            // (reading playlistlength first and then `play N` could).
            let added = c.command(&format!("addid {}", quote_arg(&uri)))?;
            if let Some(id) = play_uri_id(&added) {
                c.command(&format!("playid {id}"))?;
            }
            snapshot(c, msgs)
        }
        Req::Ask(text) => ask(c, kind, &text, msgs),
        Req::Go(id) => {
            announce_line(c, &format!("nl go {id}"), msgs)?;
            snapshot(c, msgs)
        }
        Req::CancelAnnouncement(id) => announce_line(c, &format!("nl cancel {id}"), msgs),
        Req::AnnounceStatus => match c.command("nl status") {
            Ok(pairs) => {
                msgs.push(Msg::AnnounceSync(announce::from_pairs(&pairs)));
                Ok(())
            }
            // An older daemon with no desk: nothing to show.
            Err(MpdError::Ack(_)) => Ok(()),
            Err(e) => Err(e),
        },
        Req::Album { uri, title } => {
            let rows = view::songs(&c.command(&format!("lsinfo {}", quote_arg(&uri)))?);
            msgs.push(Msg::Album { uri, title, rows });
            Ok(())
        }
        Req::Artist { uri, name } => {
            let listed = c.command(&format!("lsinfo {}", quote_arg(&uri)))?;
            let held = match c.command("store albums") {
                Ok(p) => Some(p),
                Err(MpdError::Ack(_)) => None,
                Err(e) => return Err(e),
            };
            let rows = view::albums(Some(&listed), held.as_deref());
            msgs.push(Msg::Artist { uri, name, rows });
            Ok(())
        }
        Req::Art(_) | Req::Search(_) | Req::Albums | Req::Artists | Req::Feedback => Ok(()),
    }
}

/// The ask entry, routed exactly like `djc`: a bare verb (or verb plus its one
/// scalar) runs deterministically; everything else is natural language, where a
/// question comes back as an answer and an action comes back ANNOUNCED: it acts at
/// its deadline unless someone cancels it. `clear`, `remove` and `restore` announce
/// too.
fn ask(c: &mut MpdConn, kind: &str, text: &str, msgs: &mut Vec<Msg>) -> Result<(), MpdError> {
    let args: Vec<String> = text.split_whitespace().map(str::to_string).collect();
    match route(&args) {
        Action::NowPlaying | Action::Queue => {
            msgs.push(Msg::ShowPlaying);
            snapshot(c, msgs)
        }
        Action::Command(line) if line == "restore" => nl(c, RESTORE_PHRASE, msgs),
        Action::Command(line) => handle(c, kind, Req::Command(line), msgs),
        Action::Clear => announce_line(c, &clear_line(kind), msgs),
        // Remove from library: the daemon resolves the playing song and its file
        // now, names both, and moves exactly that file at the deadline.
        Action::RemoveFromLibrary => nl(c, REMOVE_PHRASE, msgs),
        Action::Help => {
            msgs.push(Msg::Say(hypodj_client::nl::not_understood_hint()));
            Ok(())
        }
        Action::Unfavorite { previous } => {
            let line = hypodj_client::unfavorite_target(c, previous)?
                .and_then(|(u, _)| hypodj_client::route::unfavorite_line(&u));
            match line {
                Some(line) => handle(c, kind, Req::Command(line), msgs),
                None => {
                    msgs.push(Msg::Say("Nothing to unfavourite - no library song there.".into()));
                    Ok(())
                }
            }
        }
        Action::FavoriteCurrent => {
            let cur = c.command("currentsong")?;
            let uri = hypodj_client::model::find(&cur, "X-MatchUri")
                .or_else(|| hypodj_client::model::find(&cur, "file").filter(|f| f.starts_with("song/")));
            match uri {
                Some(u) => {
                    let line = format!("playlistadd Starred {}", quote_arg(u));
                    handle(c, kind, Req::Command(line), msgs)
                }
                None => {
                    msgs.push(Msg::Say("Nothing to favourite - this is not a song in the library.".into()));
                    Ok(())
                }
            }
        }
        Action::ToggleMode(m) => {
            let status = c.command("status")?;
            let line = now_playing(&status, &[]).modes.toggle_command(m);
            handle(c, kind, Req::Command(line), msgs)
        }
        Action::Nl(phrase) => nl(c, &phrase, msgs),
    }
}

/// `nl "<words>"`: an answer, an announcement, or a refusal (said in words).
fn nl(c: &mut MpdConn, phrase: &str, msgs: &mut Vec<Msg>) -> Result<(), MpdError> {
    let pairs = hypodj_client::nl::ask(c, phrase)?;
    if let Some(answer) = answer_from_pairs(&pairs) {
        let words = spoken::command_spoken("nl", &pairs).unwrap_or_else(|| spoken::live_text(answer));
        msgs.push(Msg::Say(words.text()));
        return Ok(());
    }
    let recs = announce::from_pairs(&pairs);
    if recs.is_empty() {
        msgs.push(Msg::Say("The player answered without an announcement.".into()));
    } else {
        msgs.push(Msg::Announced { recs, own: true });
    }
    Ok(())
}

/// The Albums page: the server's listing joined with what is on disk. With the
/// server unreachable the held albums alone are the page.
fn albums(c: &mut MpdConn) -> Result<Msg, MpdError> {
    let listed = match c.command("lsinfo albums/all") {
        Ok(p) => Ok(p),
        Err(MpdError::Ack(m)) => Err(hypodj_client::nl::map_ack_reason(&m)),
        Err(e) => return Err(e),
    };
    let held = match c.command("store albums") {
        Ok(p) => Some(p),
        Err(MpdError::Ack(_)) => None,
        Err(e) => return Err(e),
    };
    let rows = view::albums(listed.as_deref().ok(), held.as_deref());
    let note = match &listed {
        Ok(_) => None,
        Err(reason) if rows.is_empty() => Some(format!("Could not list albums: {reason}")),
        Err(_) => Some(format!(
            "The server is unreachable, showing {} on disk",
            if rows.len() == 1 { "1 album".to_string() } else { format!("{} albums", rows.len()) }
        )),
    };
    Ok(Msg::Albums { rows, note })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::sync::{Arc, Mutex};

    /// A fake MPD on a loopback socket that records every command line and answers
    /// `addid` with `Id: 7` and a `playlistlength` of 3 in `status`, everything else OK.
    fn fake_mpd() -> Option<(u16, Arc<Mutex<Vec<String>>>)> {
        let l = std::net::TcpListener::bind("127.0.0.1:0").ok()?;
        let port = l.local_addr().ok()?.port();
        let log = Arc::new(Mutex::new(Vec::new()));
        let seen = log.clone();
        std::thread::spawn(move || {
            let Ok((sock, _)) = l.accept() else { return };
            let mut w = sock.try_clone().expect("clone");
            let _ = w.write_all(b"OK MPD 0.23.0\n");
            for line in BufReader::new(sock).lines() {
                let Ok(line) = line else { return };
                let reply = if line.starts_with("addid") {
                    "Id: 7\nOK\n"
                } else if line == "status" {
                    "playlistlength: 3\nOK\n"
                } else {
                    "OK\n"
                };
                seen.lock().unwrap().push(line);
                if w.write_all(reply.as_bytes()).is_err() {
                    return;
                }
            }
        });
        Some((port, log))
    }

    /// Opening (and so REopening) the command socket declares the listening surface
    /// and refills the announcement row from `nl status`.
    #[test]
    fn opening_declares_and_refills_the_row() {
        let Some((port, log)) = fake_mpd() else { return };
        let (mut c, refill) = open("127.0.0.1", port, "djq").expect("open");
        c.command("ping").expect("ping");
        assert!(matches!(refill, Some(Msg::AnnounceSync(_))), "the row is refilled");
        let log = log.lock().unwrap().clone();
        assert_eq!(&log[..2], &["hypodj_client djq".to_string(), "nl status".to_string()], "{log:?}");
    }

    /// PlayUri must start the row the daemon says it added (`playid <Id>`), never a
    /// position read before the add: a concurrent add would make that the wrong row.
    #[test]
    fn play_uri_starts_the_added_id_not_a_position() {
        let Some((port, log)) = fake_mpd() else { return };
        let mut c = MpdConn::connect("127.0.0.1", port).expect("connect");
        let mut msgs = Vec::new();
        handle(&mut c, "djg", Req::PlayUri("song/s-1".into()), &mut msgs).expect("handled");
        let log = log.lock().unwrap().clone();
        assert!(log.iter().any(|l| l == "playid 7"), "{log:?}");
        assert!(!log.iter().any(|l| l.starts_with("play ") || l.starts_with("add ")), "{log:?}");
    }

    /// `clear` and remove-from-library announce through the daemon; a second
    /// announcement never cancels the first (each runs its own countdown).
    #[test]
    fn clear_and_remove_announce_and_a_newer_one_cancels_nothing() {
        let Some((port, log)) = fake_mpd() else { return };
        let mut c = MpdConn::connect("127.0.0.1", port).expect("connect");
        let mut msgs = Vec::new();
        ask(&mut c, "djq", "clear", &mut msgs).expect("clear");
        ask(&mut c, "djq", "remove", &mut msgs).expect("remove");
        ask(&mut c, "djq", "restore", &mut msgs).expect("restore");
        c.command("ping").expect("ping");
        let log = log.lock().unwrap().clone();
        assert!(log.iter().any(|l| l == "plan announce trigger immediate action clear all origin djq"), "{log:?}");
        assert!(log.iter().any(|l| l == "nl \"remove this from the library\""), "{log:?}");
        assert!(log.iter().any(|l| l == "nl \"restore the last removed song\""), "{log:?}");
        assert!(!log.iter().any(|l| l.starts_with("nl cancel") || l == "clear" || l.starts_with("remove ")), "{log:?}");
    }
}
