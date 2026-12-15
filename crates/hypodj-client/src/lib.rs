//! hypodj-client - the single blocking MPD-protocol client shared by djc, dj-gui,
//! djg, djq and dj-mcp. ONE persistent socket per session: the daemon counts a
//! `nl go` only from the connection that announced or from a declared listening
//! surface, so a client goes on the same socket it announced or declared on.
//! Model-free: std::net + thiserror only.

pub mod announce;
pub mod art;
pub mod config;
pub mod feedback;
pub mod grounding;
pub mod model;
pub mod mpd;
pub mod nl;
pub mod route;
pub mod search;
pub mod spoken;
pub mod support;
pub mod viz;

/// The track an `unfav` names, as `(uri, title)`: the current song, or with
/// `previous` the queue entry just before it. `None` when there is no such entry.
/// The uri may be a stream; [`route::unfavorite_line`] decides whether it unstars.
pub fn unfavorite_target(
    conn: &mut mpd::MpdConn,
    previous: bool,
) -> Result<Option<(String, Option<String>)>, mpd::MpdError> {
    let block = if previous {
        let status = conn.command("status")?;
        match model::now_playing(&status, &[]).song.and_then(|p| p.checked_sub(1)) {
            Some(p) => conn.command(&format!("playlistinfo {p}"))?,
            None => return Ok(None),
        }
    } else {
        conn.command("currentsong")?
    };
    Ok(model::find(&block, "file").map(|f| (f.to_string(), model::find(&block, "Title").map(str::to_string))))
}

/// Make the process exit QUIETLY when its stdout reader goes away, as `cat`, `ls`
/// and every other Unix filter do (`djc status | head`).
///
/// Rust ignores SIGPIPE at startup, so a write to a closed pipe returns EPIPE and
/// `println!` turns that into a panic ("failed printing to stdout: Broken pipe",
/// exit 101). Restoring the default disposition lets the kernel end the process on
/// the first such write, silently, which is the only correct reaction: nobody is
/// left to read the rest. Call it first thing in `main` of the short-lived CLIs and
/// of dj-gui/dj-mcp, whose sockets are std `TcpStream`s (written with MSG_NOSIGNAL,
/// so a daemon hang-up stays an error, never this signal). NEVER in a long-lived
/// service writing through a library that sends without MSG_NOSIGNAL (zbus in
/// dj-search-provider): there a dead bus would kill the service outright.
pub fn quiet_on_broken_pipe() {
    // SAFETY: restoring SIGPIPE to SIG_DFL installs no handler code; the disposition
    // is process-wide and `signal` is safe to call with other threads running.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
}
