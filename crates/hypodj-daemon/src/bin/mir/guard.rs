//! The memory guard around every analysis child (docs/mir.md, "Memory").
//!
//! Admission (`features::workers_for`) only looks at the host BEFORE a worker
//! starts; nothing used to watch a worker once it ran, so one track that made the
//! child grow could eat the whole machine (the media server, 3 Dec 2026: the classic
//! Essentia extractor, `streaming_extra` to the kernel, reached 5 GiB resident plus
//! 3.9 GiB swapped and the OOM killer took the host's CI runners first). This module runs a child under a watchdog that polls `/proc` and kills
//! it when
//!
//! - its own footprint (resident set plus swapped-out pages) passes the
//!   per-worker budget, or
//! - the HOST's MemAvailable falls under the floor and it is the youngest running
//!   worker (the one that has cost the least to lose).
//!
//! The footprint is summed over the child's whole process group, so a wrapper that
//! forks cannot hide its worker.
//!
//! Why polling `/proc/<pid>/status` and not `RLIMIT_AS`/`RLIMIT_DATA`: TensorFlow
//! reserves a great deal of virtual address space it never touches, so a limit on
//! address space either misfires on a healthy worker or has to be set so high it
//! guards nothing. RSS plus swap is what actually hurts the host. A transient
//! systemd scope or a cgroup per worker would be tighter, but needs a user manager
//! (or delegated cgroup) the batch does not always have, and fails differently on
//! NixOS and Home-Manager; the poll works wherever `/proc` does.

use std::io::Read;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant};

/// How often a running child is measured. Normally growth in that time is a few
/// hundred MiB at most; the poll itself runs at the batch's own (idle) priority, so
/// under heavy load or quota throttling it can be late. The unit's `MemoryMax` is
/// the hard stop behind it, and `MemorySwapMax` bounds what a late poll can push to
/// swap.
pub const POLL: Duration = Duration::from_millis(200);
/// After the guard kills a worker for the host, no other is killed for this long:
/// the freed memory needs a moment to show in MemAvailable.
const COOLDOWN: Duration = Duration::from_secs(5);
/// Most stdout a child may produce (the TF helper prints one line of a few KiB).
const STDOUT_CAP: u64 = 8 << 20;

/// Resident and swapped-out bytes of a process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Footprint {
    pub rss: u64,
    pub swap: u64,
}

impl Footprint {
    pub fn total(self) -> u64 {
        self.rss.saturating_add(self.swap)
    }
}

/// `VmRSS` and `VmSwap` (kB) from a `/proc/<pid>/status` body. A kernel thread or a
/// zombie has neither: that reads as zero.
pub fn parse_status(text: &str) -> Footprint {
    let kb = |key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(key))
            .and_then(|r| r.split_whitespace().next())
            .and_then(|n| n.parse::<u64>().ok())
            .unwrap_or(0)
            .saturating_mul(1024)
    };
    Footprint { rss: kb("VmRSS:"), swap: kb("VmSwap:") }
}

fn footprint(pid: u32) -> Option<Footprint> {
    std::fs::read_to_string(format!("/proc/{pid}/status")).ok().map(|s| parse_status(&s))
}

/// The process group id in a `/proc/<pid>/stat` line. The command name is in
/// parentheses and may hold anything, so fields are counted from the LAST `)`:
/// state, ppid, pgrp.
pub fn parse_stat_pgrp(stat: &str) -> Option<u32> {
    let after = &stat[stat.rfind(')')? + 1..];
    after.split_whitespace().nth(2)?.parse().ok()
}

/// Resident plus swapped bytes of every process in group `pgid`: the child and
/// whatever it forked, so a wrapper script cannot hide its worker from the budget.
/// (A descendant that left the group with `setsid` is not seen.)
fn group_total(pgid: u32) -> u64 {
    let Ok(rd) = std::fs::read_dir("/proc") else { return 0 };
    let mut total = 0u64;
    for e in rd.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
        if pid != pgid {
            let in_group = std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .ok()
                .and_then(|s| parse_stat_pgrp(&s))
                == Some(pgid);
            if !in_group {
                continue;
            }
        }
        total = total.saturating_add(footprint(pid).map_or(0, Footprint::total));
    }
    total
}

/// What the watchdog decides on one poll.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Fine,
    OverBudget { used: u64, budget: u64 },
    HostLow { avail: u64, floor: u64 },
}

/// The decision, pure: over its own budget always loses; under the host floor only
/// the youngest worker loses.
pub fn judge(used: u64, budget: u64, avail: u64, floor: u64, youngest: bool) -> Verdict {
    if used > budget {
        Verdict::OverBudget { used, budget }
    } else if avail < floor && youngest {
        Verdict::HostLow { avail, floor }
    } else {
        Verdict::Fine
    }
}

/// Why a guarded child did not produce output.
#[derive(Debug, PartialEq, Eq)]
pub enum RunError {
    Spawn(String),
    /// Exited with a non-zero code on its own (the text is the exit status): the
    /// track's problem, as far as anyone can tell.
    Exit(String),
    /// Ended by a signal this guard did not send (the kernel OOM killer, an
    /// operator, a service stop): says nothing about the track.
    Signalled(i32),
    /// Killed: it outgrew its budget. Will not fix itself.
    OverBudget { peak: u64, budget: u64 },
    /// Killed: the host ran low and this was the youngest worker. Transient.
    HostLow { avail: u64, floor: u64 },
}

/// A successful child: what it printed and the most memory it held.
#[derive(Debug)]
pub struct Ran {
    pub stdout: Vec<u8>,
    /// Asserted in tests; the journal's summary line reports the children's maxrss.
    #[cfg_attr(not(test), allow(dead_code))]
    pub peak: u64,
}

/// The host-wide half of the guard, shared by every worker: the floor, a way to
/// read MemAvailable (a function so a test can fake it), and who is running.
pub struct HostGuard {
    floor: u64,
    avail: Box<dyn Fn() -> u64 + Send + Sync>,
    state: Mutex<HostState>,
}

#[derive(Default)]
struct HostState {
    running: Vec<(usize, Instant)>,
    cooldown_until: Option<Instant>,
}

impl HostGuard {
    pub fn new(floor: u64, avail: impl Fn() -> u64 + Send + Sync + 'static) -> Self {
        HostGuard { floor, avail: Box::new(avail), state: Mutex::new(HostState::default()) }
    }

    /// Mark worker `who` as running from now (once per track, so "youngest" means
    /// the track started last). Dropping the guard unmarks it.
    pub fn register(&self, who: usize) -> Registration<'_> {
        self.state.lock().unwrap().running.push((who, Instant::now()));
        Registration { host: self, who }
    }

    /// `Some((avail, floor))` when `who` must give way now.
    fn must_yield(&self, who: usize, used: u64, budget: u64) -> Verdict {
        let avail = (self.avail)();
        let st = self.state.lock().unwrap();
        let youngest = st.running.iter().max_by_key(|(_, t)| *t).is_some_and(|(w, _)| *w == who);
        let cooling = st.cooldown_until.is_some_and(|t| Instant::now() < t);
        judge(used, budget, avail, self.floor, youngest && !cooling)
    }

    /// Start the cooldown once a host-low kill has actually happened.
    fn killed_for_host(&self) {
        self.state.lock().unwrap().cooldown_until = Some(Instant::now() + COOLDOWN);
    }
}

pub struct Registration<'a> {
    host: &'a HostGuard,
    who: usize,
}

impl Drop for Registration<'_> {
    fn drop(&mut self) {
        let mut st = self.host.state.lock().unwrap();
        if let Some(i) = st.running.iter().position(|(w, _)| *w == self.who) {
            st.running.remove(i);
        }
    }
}

fn kill_group(child: &mut Child) {
    // The child leads its own process group (see `run`), so its descendants die
    // with it. It is not reaped yet, so its pid cannot have been reused.
    // SAFETY: kill has no memory-safety preconditions.
    unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
    let _ = child.kill();
    let _ = child.wait();
}

/// How long to wait for the stdout reader once the child is gone. A descendant
/// that outlived it and still holds the pipe must not hang the batch.
const READER_GRACE: Duration = Duration::from_secs(2);

/// Run `cmd` as worker `who` under the guard; the caller holds the worker's
/// [`Registration`]. `capture` keeps its stdout (bounded); otherwise stdout is
/// discarded. stderr is always discarded.
pub fn run(mut cmd: Command, who: usize, budget: u64, host: &HostGuard, capture: bool) -> Result<Ran, RunError> {
    cmd.stdin(Stdio::null())
        .stdout(if capture { Stdio::piped() } else { Stdio::null() })
        .stderr(Stdio::null())
        .process_group(0);
    // SAFETY: only async-signal-safe calls run between fork and exec. If
    // hypodj-mir itself dies, the child must not outlive it holding gigabytes; the
    // getppid check closes the window where it died before the prctl landed.
    let parent = unsafe { libc::getpid() };
    unsafe {
        cmd.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong, 0, 0, 0) != 0
                || libc::getppid() != parent
            {
                return Err(std::io::Error::other("cannot tie the worker to hypodj-mir"));
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn().map_err(|e| RunError::Spawn(e.to_string()))?;
    let pgid = child.id();
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    if let Some(mut out) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = (&mut out).take(STDOUT_CAP).read_to_end(&mut buf);
            let _ = tx.send(buf);
            // Keep draining so a chatty child never blocks on a full pipe.
            let _ = std::io::copy(&mut out, &mut std::io::sink());
        });
    } else {
        drop(tx);
    }
    let collect = |rx: mpsc::Receiver<Vec<u8>>| rx.recv_timeout(READER_GRACE).unwrap_or_default();
    let mut peak = 0u64;
    let verdict = loop {
        match child.try_wait() {
            Ok(Some(st)) => {
                // The leader is gone; anything it left behind in the group goes too.
                // If it left nothing the id is free, and a reuse in the microseconds
                // since the reap is the (accepted) price of not using waitid.
                // SAFETY: kill has no memory-safety preconditions.
                unsafe { libc::kill(-(pgid as i32), libc::SIGKILL) };
                let stdout = collect(rx);
                return match (st.success(), st.signal()) {
                    (true, _) => Ok(Ran { stdout, peak }),
                    (false, Some(sig)) => Err(RunError::Signalled(sig)),
                    (false, None) => Err(RunError::Exit(st.to_string())),
                };
            }
            Ok(None) => {}
            Err(e) => {
                kill_group(&mut child);
                return Err(RunError::Exit(e.to_string()));
            }
        }
        let used = group_total(pgid);
        peak = peak.max(used);
        match host.must_yield(who, used, budget) {
            Verdict::Fine => std::thread::sleep(POLL),
            v => {
                // It may have ended between the poll and now: then it is not a kill.
                if let Ok(Some(_)) = child.try_wait() {
                    continue;
                }
                break v;
            }
        }
    };
    kill_group(&mut child);
    if matches!(verdict, Verdict::HostLow { .. }) {
        host.killed_for_host();
    }
    let _ = collect(rx);
    Err(match verdict {
        Verdict::OverBudget { budget, .. } => RunError::OverBudget { peak, budget },
        Verdict::HostLow { avail, floor } => RunError::HostLow { avail, floor },
        Verdict::Fine => unreachable!("the loop only breaks on a kill"),
    })
}

/// The smallest budget accepted: a TF helper needs about 1 GiB to start, but the
/// batch is also used classic-only; anything under this is a typo (`3` meaning
/// three bytes would kill and record every track).
pub const MIN_BUDGET: u64 = 64 << 20;

/// A size such as `3G`, `3GiB`, `512M`, `2048K`, `1.5G` or plain bytes. `None` for
/// zero, anything unparseable, or anything under [`MIN_BUDGET`].
pub fn parse_size(s: &str) -> Option<u64> {
    let s = s.trim();
    let s = s.strip_suffix("iB").or_else(|| s.strip_suffix('B')).unwrap_or(s);
    let (num, mult) = match s.chars().last()? {
        'k' | 'K' => (&s[..s.len() - 1], 1u64 << 10),
        'm' | 'M' => (&s[..s.len() - 1], 1 << 20),
        'g' | 'G' => (&s[..s.len() - 1], 1 << 30),
        _ => (s, 1),
    };
    let v: f64 = num.trim().parse().ok()?;
    let bytes = v * mult as f64;
    (bytes.is_finite() && bytes >= MIN_BUDGET as f64 && bytes < u64::MAX as f64).then_some(bytes as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    const MIB: u64 = 1 << 20;

    #[test]
    fn status_parses_rss_and_swap_and_tolerates_their_absence() {
        let body = "Name:\tpython3\nVmPeak:\t 9000000 kB\nVmRSS:\t  2048 kB\nVmSwap:\t   512 kB\nThreads:\t4\n";
        assert_eq!(parse_status(body), Footprint { rss: 2 << 20, swap: 512 << 10 });
        assert_eq!(parse_status(body).total(), (2 << 20) + (512 << 10));
        assert_eq!(parse_status("Name:\tkthreadd\n"), Footprint { rss: 0, swap: 0 });
        assert_eq!(parse_status("VmRSS:\tnonsense kB\n").rss, 0);
    }

    #[test]
    fn swapped_out_pages_count_against_the_budget() {
        // 1 GiB resident is under a 3 GiB budget, but 1 GiB + 3 GiB swapped is not:
        // the media server's worker held 5 GiB resident AND 3.9 GiB in swap.
        let f = Footprint { rss: 1 << 30, swap: 3 << 30 };
        assert!(matches!(judge(f.total(), 3 << 30, u64::MAX, 0, false), Verdict::OverBudget { .. }));
    }

    #[test]
    fn judge_kills_over_budget_always_and_host_low_only_the_youngest() {
        let g = 1u64 << 30;
        assert_eq!(judge(g, 3 * g, 8 * g, g, true), Verdict::Fine);
        assert_eq!(judge(3 * g + 1, 3 * g, 8 * g, g, false), Verdict::OverBudget { used: 3 * g + 1, budget: 3 * g });
        assert_eq!(judge(g, 3 * g, g / 2, g, true), Verdict::HostLow { avail: g / 2, floor: g });
        assert_eq!(judge(g, 3 * g, g / 2, g, false), Verdict::Fine, "an older worker is spared");
        assert_eq!(judge(g, 3 * g, g, g, true), Verdict::Fine, "exactly at the floor is not under it");
    }

    #[test]
    fn host_guard_picks_the_youngest_and_then_cools_down() {
        let host = HostGuard::new(1000, || 10);
        let _a = host.register(0);
        std::thread::sleep(Duration::from_millis(5));
        let _b = host.register(1);
        assert_eq!(host.must_yield(0, 1, 100), Verdict::Fine, "worker 0 is older");
        assert_eq!(host.must_yield(1, 1, 100), Verdict::HostLow { avail: 10, floor: 1000 });
        host.killed_for_host();
        assert_eq!(host.must_yield(1, 1, 100), Verdict::Fine, "cooling down after a kill");
    }

    #[test]
    fn sizes_parse() {
        assert_eq!(parse_size("3G"), Some(3 << 30));
        assert_eq!(parse_size("3GiB"), Some(3 << 30));
        assert_eq!(parse_size("3GB"), Some(3 << 30));
        assert_eq!(parse_size("512m"), Some(512 << 20));
        assert_eq!(parse_size("131072K"), Some(128 << 20));
        assert_eq!(parse_size("1.5G"), Some(3 << 29));
        assert_eq!(parse_size("67108864"), Some(MIN_BUDGET));
        for bad in ["", "0", "G", "-1G", "abc", "1X", "nan", "3", "4096", "10M", "0G"] {
            assert_eq!(parse_size(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn the_group_id_is_read_from_after_the_last_paren() {
        assert_eq!(parse_stat_pgrp("123 (python3) S 1 456 456 0 -1 4194560"), Some(456));
        assert_eq!(parse_stat_pgrp("123 (a) b) c (d) R 7 99 99 0"), Some(99), "a name with parens");
        assert_eq!(parse_stat_pgrp("garbage"), None);
        assert_eq!(parse_stat_pgrp("1 (x) S 1"), None);
    }

    // ---- a fake worker: this test binary, re-run as a child that allocates ----

    const ALLOC_ENV: &str = "HYPODJ_GUARD_TEST_ALLOC_MIB";
    const HOLD_ENV: &str = "HYPODJ_GUARD_TEST_HOLD_MS";
    const SPAWN_ENV: &str = "HYPODJ_GUARD_TEST_SPAWN_MIB";

    /// Not a test when run normally. Re-executed by the tests below with
    /// `HYPODJ_GUARD_TEST_ALLOC_MIB` set: touches that much memory in 16 MiB steps,
    /// holds it for `..._HOLD_MS`, then (if it survives) prints `done` and exits.
    /// With `..._SPAWN_MIB` it hands the allocation to a grandchild and only waits.
    #[test]
    fn fake_worker_child() {
        let env = |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<u64>().ok());
        if let Some(mib) = env(SPAWN_ENV) {
            // A wrapper: the memory is held by a child of this process.
            let mut c = Command::new(std::env::current_exe().unwrap());
            c.args(["--exact", "--nocapture", "--test-threads=1", "guard::tests::fake_worker_child"])
                .env_remove(SPAWN_ENV)
                .env(ALLOC_ENV, mib.to_string())
                .env(HOLD_ENV, "30000");
            let mut kid = c.spawn().unwrap();
            let _ = kid.wait();
            return;
        }
        let Some(mib) = env(ALLOC_ENV) else { return };
        let mut held: Vec<Vec<u8>> = Vec::new();
        for _ in 0..mib.div_ceil(16) {
            held.push(vec![1u8; 16 << 20]);
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(env(HOLD_ENV).unwrap_or(600)));
        println!("done {}", held.len());
    }

    fn fake_worker(mib: u64, hold_ms: u64) -> Command {
        let mut c = Command::new(std::env::current_exe().unwrap());
        c.args(["--exact", "--nocapture", "--test-threads=1", "guard::tests::fake_worker_child"])
            .env(ALLOC_ENV, mib.to_string())
            .env(HOLD_ENV, hold_ms.to_string());
        c
    }

    #[test]
    fn a_worker_that_allocates_past_its_budget_is_killed_and_the_batch_goes_on() {
        let host = HostGuard::new(0, || u64::MAX);
        let t0 = Instant::now();
        let reg = host.register(0);
        let r = run(fake_worker(600, 600), 0, 200 * MIB, &host, true);
        match r {
            Err(RunError::OverBudget { peak, budget }) => {
                assert_eq!(budget, 200 * MIB);
                assert!(peak > 200 * MIB, "peak {peak}");
                assert!(peak < 590 * MIB, "killed well before it finished allocating: {peak}");
            }
            other => panic!("expected OverBudget, got {other:?}"),
        }
        assert!(t0.elapsed() < Duration::from_secs(20));
        // The same guard then runs the next worker fine.
        let ok = run(fake_worker(16, 600), 0, 400 * MIB, &host, true).expect("a small worker passes");
        assert!(String::from_utf8_lossy(&ok.stdout).contains("done 1"), "{:?}", String::from_utf8_lossy(&ok.stdout));
        assert!(ok.peak > 0);
        drop(reg);
    }

    #[test]
    fn memory_held_by_a_workers_child_counts_against_the_budget() {
        let host = HostGuard::new(0, || u64::MAX);
        let _reg = host.register(0);
        let mut c = Command::new(std::env::current_exe().unwrap());
        c.args(["--exact", "--nocapture", "--test-threads=1", "guard::tests::fake_worker_child"])
            .env(SPAWN_ENV, "500");
        match run(c, 0, 200 * MIB, &host, true) {
            Err(RunError::OverBudget { peak, .. }) => assert!(peak > 200 * MIB),
            other => panic!("a forking wrapper must not hide its worker: {other:?}"),
        }
    }

    #[test]
    fn host_low_kills_the_youngest_worker_only() {
        let avail = Arc::new(AtomicU64::new(u64::MAX));
        let a = avail.clone();
        let host = Arc::new(HostGuard::new(1 << 30, move || a.load(Ordering::SeqCst)));
        std::thread::scope(|s| {
            // Worker 0 starts first and outlives the squeeze; worker 1 is the youngest.
            let h0 = host.clone();
            let old = s.spawn(move || {
                let _r = h0.register(0);
                run(fake_worker(32, 4000), 0, 4096 * MIB, &h0, true)
            });
            std::thread::sleep(Duration::from_millis(400));
            let h1 = host.clone();
            let young = s.spawn(move || {
                let _r = h1.register(1);
                run(fake_worker(32, 8000), 1, 4096 * MIB, &h1, true)
            });
            std::thread::sleep(Duration::from_millis(600));
            avail.store(MIB, Ordering::SeqCst);
            let young = young.join().unwrap();
            assert!(matches!(young, Err(RunError::HostLow { .. })), "{young:?}");
            // The squeeze is still on: the older worker is spared while it ends.
            let old = old.join().unwrap();
            assert!(old.is_ok(), "the older worker survives: {old:?}");
        });
    }

    #[test]
    fn a_failing_child_reports_its_exit_not_a_memory_kill() {
        let host = HostGuard::new(0, || u64::MAX);
        let _reg = host.register(0);
        let r = run(Command::new("false"), 0, GIB_TEST, &host, false);
        assert!(matches!(r, Err(RunError::Exit(_))), "{r:?}");
        let r = run(Command::new("/nonexistent/hypodj-worker"), 0, GIB_TEST, &host, false);
        assert!(matches!(r, Err(RunError::Spawn(_))), "{r:?}");
        let mut c = Command::new("sh");
        c.args(["-c", "kill -TERM $$"]);
        let r = run(c, 0, GIB_TEST, &host, false);
        assert!(matches!(r, Err(RunError::Signalled(15))), "an outside signal is not the track's fault: {r:?}");
    }

    #[test]
    fn a_descendant_holding_the_pipe_cannot_hang_the_batch() {
        let host = HostGuard::new(0, || u64::MAX);
        let _reg = host.register(0);
        let mut c = Command::new("sh");
        c.args(["-c", "sleep 60 & echo hi"]);
        let t0 = Instant::now();
        let r = run(c, 0, GIB_TEST, &host, true).expect("the leader exited cleanly");
        assert_eq!(String::from_utf8_lossy(&r.stdout).trim(), "hi");
        assert!(t0.elapsed() < Duration::from_secs(10), "returned in {:?}", t0.elapsed());
    }

    const GIB_TEST: u64 = 1 << 30;
}
