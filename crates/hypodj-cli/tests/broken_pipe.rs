//! t:01m8hkt: piping `djc status` into a reader that quits early used to panic with
//! "failed printing to stdout: Broken pipe". Each client bin is run with a stdout pipe
//! whose read end is ALREADY closed, so its first write is guaranteed to hit EPIPE (no
//! race with the reader). It must end without a panic message, and never with Rust's
//! panic exit 101.

use std::os::fd::FromRawFd;
use std::process::{Command, Stdio};

fn closed_pipe_writer() -> Stdio {
    let mut fds = [0i32; 2];
    // SAFETY: a plain pipe(2) into a two-int array; both fds are owned below.
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0, "pipe(2)");
    // SAFETY: fds[0] is a fresh fd we own; closing it leaves the writer readerless.
    unsafe { libc::close(fds[0]) };
    // SAFETY: fds[1] is a fresh fd we own, moved into the Stdio.
    unsafe { Stdio::from_raw_fd(fds[1]) }
}

fn assert_quiet(bin: &str, args: &[&str]) {
    let out = Command::new(bin)
        .args(args)
        // Nothing listens here, so no command can reach a daemon.
        .env("HYPODJ_HOST", "127.0.0.1")
        .env("HYPODJ_PORT", "1")
        .stdin(Stdio::null())
        .stdout(closed_pipe_writer())
        .stderr(Stdio::piped())
        .output()
        .expect("spawn the client bin");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("panicked") && !err.contains("Broken pipe"), "{bin} {args:?}: {err}");
    assert_ne!(out.status.code(), Some(101), "{bin} {args:?} panicked: {err}");
}

#[test]
fn djc_and_dj_exit_quietly_on_a_closed_stdout() {
    for bin in [env!("CARGO_BIN_EXE_djc"), env!("CARGO_BIN_EXE_dj")] {
        assert_quiet(bin, &["--version"]);
        assert_quiet(bin, &["--completions", "fish"]);
    }
}
