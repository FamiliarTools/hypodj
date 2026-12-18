# hypodj

A single Rust daemon that speaks the **MPD text protocol** to clients (ncmpcpp,
mpc) and is itself an **OpenSubsonic client + mpv audio player**. It replaced the
mopidy + mopidy-subidy stack. This is a Cargo workspace: the daemon plus thin
MPD/TCP client tools. See `README.md` for the full story, feature status, and Nix
usage - this file is only what you need to work in the repo.
Current state and next steps: [`docs/STATUS.md`](docs/STATUS.md). Task tracking
lives in Memoria (project `hypodj`; `memo recall` before assuming what is done).

## Workspace

- `crates/hypodj-core` - the library: config, model, subsonic, player, mpd
  handler, cache, scrobble, fade, clock, plan/executor, event/director, resume.
  Most work happens here.
- `crates/hypodj-daemon` - the `hypodj` daemon binary + the `probe` / `play_probe`
  bins.
- `crates/hypodj-nl` - optional natural-language to validated Plan IR translator
  (deterministic rules + a `feature = "llm"` local-model backend). The DEFAULT
  build is model-free.
- `crates/hypodj-client` - the shared client lib (MpdConn, the `nl` handshake,
  now-playing/queue parsing, verb-vs-NL routing) that both client bins use.
- `crates/hypodj-cli` - the `djc` jukebox CLI (pure MPD/TCP, no libmpv), plus
  `dj`, the listening shell: `dj-gui` on an interactive TTY with no args,
  otherwise exactly `djc` (both bins share the crate's lib).
- `crates/hypodj-tui` - the `dj-gui` interactive TUI (product name HypoDJ; ratatui
  over `hypodj-client`, no libmpv).
- `crates/hypodj-dsl` - the plan-DSL quoting rule (`dsl_value`), zero deps. The
  SINGLE source of quoting truth for the daemon and for `dj-mcp`, so the two
  cannot diverge.
- `crates/hypodj-mcp` - the `dj-mcp` stdio MCP server: the agent's whole reach
  into hypodj. Depends on `hypodj-client` + `hypodj-dsl` and must NEVER depend on
  `hypodj-core`, which hard-links libmpv.
- `crates/hypodj-search` - `dj-search-provider`, the GNOME Shell
  `org.gnome.Shell.SearchProvider2` service (zbus over `hypodj-client`). Same rule
  as `dj-mcp`: never depends on `hypodj-core`. Test it in a private
  `dbus-run-session`, never the real session bus.

Build or test one crate with `-p <crate>`.

## Build, test, run

Cargo is not on `PATH`; the toolchain, linker, and libmpv come from the flake
devshell. Always build/test inside it:

```
nix develop --command cargo build -j4 --workspace
nix develop --command cargo test  -j4 --workspace
```

- `CARGO_BUILD_JOBS=4`; never exceed 4 cores on this machine (Framework 13 AMD).
  Dev profile is `opt-level = 0`.
- The one `#[ignore]` test, `player::tests::live_mpv_fractional_volume_round_trip`
  in `crates/hypodj-core/src/player.rs`, needs a real libmpv runtime: run it
  manually with `cargo test -p hypodj-core -- --ignored`.
- Prove feature paths against a REAL server - the `probe` / `play_probe` daemon
  bins against the throwaway test Navidrome (`scripts/test-navidrome.sh`, D7)
  are the sanctioned proof, not mocks; unit tests cover parsing / mapping /
  logic. NEVER point a test or probe at Guilherme's real Navidrome.
- **Time-based code is always fake-clocked.** Fades, timers, and the executor use
  `clock.rs` and `#[tokio::test(start_paused)]`, NEVER wall-clock (flaky). Apply
  the pattern to any new time-dependent logic before writing it.
- **After touching a shared crate (`hypodj-core`/`hypodj-client`) or any
  cross-crate enum/type, build AND test the WHOLE `--workspace`, never just
  `-p <crate>`.** A new enum variant (e.g. an `Action`/`MpdCommand` case) breaks
  another crate's exhaustive `match` (this broke the `dj-gui` build once).
- **A workflow must not merge to master until ALL gates pass: whole-workspace
  build+test green, `nix build .#hypodj`/`.#hypodj-clients` green, the LIVE
  functional proof for the change passes, AND every confirmed critical/high review
  finding is resolved and re-verified.** Gate the integrate phase on these
  explicitly - never merge-then-discover (this shipped a live-broken favorite
  route, a latent cc contract bug, and a critical skip-EOF audible-bleed before
  being caught post-merge). A `let Some(..) = handler_with_null_player()` unit test
  CANNOT prove a real-mpv path (warm-skip, EOF auto-advance, astats) - those need
  an `#[ignore]` live-libmpv test that the gate actually runs.
- **A workflow live-proof that spins up an isolated daemon MUST force
  `audio = null` (e.g. `HYPODJ_AUDIO=null`), never clone the user's real audio
  device.** The runtime config at `/run/user/1000/hypodj/config.toml` binds the
  real speakers, so a test daemon copied from it plays sound through the user's
  room on the alt port. Always override audio to null in the copied config (and
  MPRIS off) so the live proof stays SILENT - your process must leave no sound in
  the human's environment. Also always tear the test daemon down afterward.
  **The same copied config also resolves the same `store.dir`, so the probe
  daemon's reconciler converges the REAL offline mirror** - two reconcilers on one
  directory, and convergence deletes what it does not recognise. Override
  `[store].enable = false` (or point `dir` at a throwaway path) in the copied
  config. Observed 2026-09-11: a probe launched from a shell escaped this only by
  accident, because `$STATE_DIRECTORY` is set by systemd and a shell-launched
  process lacks it, so the store disabled itself with a warn. Do not rely on that
  - the audio rule and this one are the same rule about the same file.
- **Devshell `cargo test` green does NOT mean the Nix package builds.**
  `nix/package.nix` and `nix/clients.nix` run `doCheck` with `-p hypodj-core` in a
  CERTLESS, network-less sandbox where `handler_with_null_player()` returns `None`.
  Tests using it MUST skip via `let Some((h, _)) = handler_with_null_player() else
  { return };` - NEVER `.unwrap()` the `Option` (an unwrap panics in the sandbox
  and fails the build while the devshell stays green). Run `nix build .#hypodj` (or
  `nixos-rebuild build`) before calling a change deploy-ready.

## Testing rules (silent and headless)

- Every test, probe or screenshot run is silent and headless:
  `HYPODJ_AUDIO=null`, no `DISPLAY`, never speaker playback. Tear test daemons
  down afterwards.
- Any Xvfb goes through `scripts/private-x.sh` (private `/tmp`, `-displayfd`).
  Never take `:0` and never touch the host's `/tmp/.X11-unix`.
- Use a private `CARGO_TARGET_DIR` per worktree.
- Never touch Guilherme's real Navidrome; use `scripts/test-navidrome.sh`.
- A flaky test is fixed at its cause, never retried into green or ignored.

## Merge rules

- Full green on all six jobs of `.github/workflows/package.yml` (macOS arm64,
  macOS x86_64, macOS app (djq) arm64, Linux x86_64 tarball, AUR, Homebrew) on
  the exact merge head.
- A cancelled job (no runner) or a runner failure is not green: re-dispatch it
  on the same commit (`gh run rerun <run> --failed`). Never edit the workflow
  or drop jobs to get green.
- A rebased head needs its own green.
- No tags without a decision from Guilherme or the lead. v0.4.0 is not tagged.

## Licence facts

- HypoDJ is FSL-1.1-MIT (`LICENSE.md`).
- Paid artefacts never include essentia, `hypodj-mir` or anything AGPL. The
  `mir` feature stays out of paid builds.
- gpud (the shared local inference daemon) is never bundled (ADR 0003).
- D5 (PR #44) adds the licence bundle and the paid-download check; its open
  questions for Guilherme are listed in `docs/STATUS.md`.
- libmpv: HypoDJ uses only libmpv's LGPL client API and no GPL-only mpv or
  FFmpeg feature. A user's system GPL libmpv is the user's own combination;
  we would carry GPL obligations only where we ship a GPL build ourselves (a
  binary cache). The macOS tarballs bundle our own LGPL libmpv and FFmpeg
  (`packaging/macos/build-lgpl-mpv.sh`, gated in CI), the app and daemon
  carry `disable-library-validation` for relinking, and every release
  attaches `HypoDJ-<ver>-third-party-source.tar`. No PAID Nix closure is
  ever published to a binary cache. Details and the other 17 Dec 2026
  decisions (mir_tf AGPL, Claude Code, fdk-aac): `packaging/README.md`,
  "Licence decisions" and "macOS: the LGPL build, relinking and source".

## Deploy (an agent CAN finish it on the dev workstation)

hypodj is the `hypodj` flake input (`github:FamiliarTools/hypodj`) in
the host configuration repo. An agent can run all three steps. `sudo` is dead in an
agent process (no-new-privileges), but the switch does not need it - see
`hosts/<workstation>/agent-operations.nix`.

1. push `master`, then in the host configuration repo: `nix flake update hypodj` and
   commit the bump scoped (`git commit -m "..." -- flake.lock`, message BEFORE
   the `--`), leaving unrelated lock churn unstaged.
2. `nixos-rebuild build --flake .#<workstation> --cores 4 --max-jobs 1`
3. `systemctl start agent-nixos-switch.service` (it builds the toplevel itself,
   so step 2 is only a warm-up). Watch `ActiveState`, not `is-active` - a
   `Type=oneshot` reads inactive while still activating. Read the run from
   `journalctl -u agent-nixos-switch`.

The switch restarts `hypodj.service`; smooth restart fades out, persists the
resume state and picks the same track and position back up, so do not wait for
the music to stop - deploy, then confirm it resumed (`djc status`, and
"resume state found; restoring" in `journalctl --user -u hypodj`). A resume that
does not come back is a bug to fix, not a reason to time deploys.

The live daemon binds `127.0.0.1:6600`. NOTE: the running build can lag `master`
by several merges (the user switches manually) - match the deployed
`crates/.../handler.rs` to a commit before diagnosing a "regression".

## Surfaces and listening parity

One daemon, several fronts for the SAME design. The shared core is the daemon's
behaviour plus the client libraries (`hypodj-client`, `hypodj-app`,
`hypodj-setup`, `hypodj-style`): a ports-and-adapters shape where each surface
is a presentation adapter and product meaning is never forked per surface.

- `djc`: the CLI. Its main audience is AI agents, especially language models:
  agent-legible verbs, stable contracts (versioned JSON, the exit-code table
  below), no guesswork, nothing read from stdin.
- `dj`: the listening shell. On an interactive TTY with no args it opens
  `dj-gui`; otherwise it is exactly `djc`.
- `dj-gui`: the ratatui TUI (product name HypoDJ).
- `djg` (GTK4 + libadwaita) and `djq` (Qt 6 / QML): the desktop apps, over
  `hypodj-app`.
- egui GUI port: in flight. Only the egui token adapter exists on master
  (`crates/hypodj-style/src/egui_adapter.rs`).
- `dj-mcp`: the stdio MCP server for agents, 19 tools, and deliberately no
  `go` tool (an agent cannot skip an announcement's wait).
- `dj-search-provider`: the GNOME Shell search provider.

Listening parity: any user, human or agent, must be able to reach the same
musical and control outcomes through CLI, TUI or GUI. The chrome differs; the
outcomes must not. A behaviour change lands on every surface, or says why not.

## Architecture

A **deterministic capability core** (player + queue + Subsonic select) with a
typed **Plan-IR trigger/executor** over it (P2), an optional NL translator that
only ever emits a *validated* Plan IR (P3), and content-selection embeddings
(P4) - all merged, plus the human features (sleep/wind-down/wake, smooth-restart,
startle-safe pause/resume/skip, first-class favorites). `subsonic.rs` is the ONLY
file that touches `opensubsonic` wire types - a one-file blast radius. The client
tools are thin over the MPD protocol + the `nl` command and never link libmpv.

**Announce then act** (docs/design/announce-then-act.md, ADR 0005): an `nl`
request, a client-translated plan (`plan announce`), a dj-mcp write, `clear` and a
library remove or restore are ANNOUNCED by the daemon's desk and act after a
countdown unless cancelled (`nl cancel`, open to anyone); `nl go` acts early only
from the owner or a declared listening surface (`hypodj_client dj-gui|djg|djq`).
Every surface renders through `hypodj_client::announce` and formats nothing
itself. There is no y/N confirm anywhere; egress consent and `djc service` keep
their echo and `--yes`.

The CLI contract (`docs/design/announce-then-act.md`, section 7): `djc`
announces and exits 0; `--wait`, `go`, `cancel`, `status <id>` and `pending`
use the versioned JSON schema `hypodj.announce.v1`. Exit codes are stable:

| code | meaning |
| --- | --- |
| 0 | ok |
| 1 | io: the daemon could not be reached |
| 2 | usage |
| 3 | not announced: the daemon refused the request, nothing changed |
| 10 | cancelled |
| 11 | too late: the act had already started or ran |
| 12 | unknown id |
| 13 | stale: nothing ran |
| 14 | refused at act time: nothing ran |
| 15 | lost: the daemon went away before a terminal state |
| 16 | go refused: not an announcement of this invocation |
| 17 | partial: some steps acted and some did not |

Default waits: playback, queue and timer 5 s; station 10 s; library 15 s.
Hard minimum 3 s, maximum 300 s. Announcements are text only, no voice.

## Invariants (foundational - do not violate)

Hard-won from the player/fade work; they apply to all player/state code:

- `std::sync::Mutex<State>` is **never held across `.await`**; a tokio async mutex
  (e.g. the fade slot) may be.
- The MPD handler is `Arc`-shared and `&self` (queue/current/volume/idle are
  shared across connections); mutate through interior mutability, never
  `&mut self`.
- A manual volume change (setvol/stop/clear/mpris) must **cancel any in-flight
  fade and apply the state mutation atomically under one slot lock** - releasing
  between cancel and mutate lets a concurrent fade from another connection slip in.
- Fade supersede **validates before aborting** the running fade; the fade
  terminal is **epoch-guarded** under the slot lock. Duration math is
  **saturating**; durations parse via `try_from_secs_f64`; `FadeConfig::normalize`
  must be **total** (no `clamp(lo, hi)` with `lo > hi` on any finite config).
- `Eof` / queue-advance must stay on a **lossless** channel - never a droppable
  broadcast.
- ncmpcpp-blocking commands (`listplaylists`/`listplaylistinfo`/`load`,
  `plchanges`, capability probes) must return well-formed responses, never ACK -
  they are explicit `MpdCommand` variants so dispatch cannot forget them.
- `ADVERTISED_MPD_VERSION` tracks the surface actually implemented; bump it in
  lockstep, never ahead.
- A socket task must always be awaiting the socket's own termination signal
  (read-half EOF) - never only an application event stream - and a push protocol
  must emit bounded-time idle traffic; every listener sleeps on accept error
  (EMFILE is saturation, not a transient) and an optional side-channel listener is
  connection-capped so it can never drain the shared fd pool.
- **Agent-caused effects are RECORDED, not gated by undo.** Something said is said
  and something done is done (Guilherme, 2026-12-05): an agent may do and say
  things that cannot be taken back, exactly as a person can. What is required is
  that every such effect is recorded and attributable, never that it is
  undoable. The MPD socket is unauthenticated (`password` is not a verb), so this
  was never a permission boundary either.
  **Never add an `Action` execution path that bypasses `run_action_outcome`**: it
  snapshots queue + qids + playhead + transport + volume and records the real
  `PlanOutcome::render()` under the act's `origin`, which is what makes an act
  attributable. An effect outside the `Action` layer (a Navidrome write, a spoken
  line) that an agent causes must still land in the journal with its origin and
  its rendered outcome, marked not undoable. Human-facing text is always
  `PlanOutcome::render`, never `echo::render_dsl` (a partial, non-injective
  renderer, not an inverse of the parser).
  Undo is a corrective act ON REQUEST (`u`), not a property every act must have
  in advance: only after a mistake has happened can it be derived that the
  opposite of the previous action should be done, so it is computed then, from
  the record. It is offered where it is honest, and two rules keep it honest,
  which are one
  idea - **an undo may put back only what THIS action alone took away**: (a) an
  action is not atomic (it awaits the network while every other connection is
  still being served), so a post-world the action alone does not explain carries
  NO snapshot (`journal::QueueEffect`) - recorded, attributable, not undoable;
  (b) a retraction touches only the dimensions the action disturbed - the rows
  always, the deck only if it moved, the level only if the action moved the
  level, and then as a RAMP through the one fade slot, never a step.
  **What the record does NOT cover:** wire verbs, MPRIS and the autonomous loops
  (EOF advance, autofill, resume, store reconciler, scrobbler) are unjournaled,
  and the journal is in memory only and dies with the daemon. Recording is not a
  security boundary: harn ships `bash` with no OS sandbox and `nc 127.0.0.1 6600`
  reaches the daemon directly.

- **Nothing leaves the machine unasked (egress).** Every outbound path is in the
  catalogue (`hypodj_setup::egress::CATALOGUE`) and in `docs/design/egress.md`,
  classed `your-server` (the configured music server, and the NAS trash door
  when `[acquire.door]` is set: never gated),
  `user-directed` (the person typed or clicked the destination: listed, not gated)
  or `third-party` (gated, OFF by default). A third-party call passes the gate
  first (`HypodjHandler::egress_gate` in the daemon, `egress::gate` in a client)
  and makes NO connection when it is off; the refusal is
  `egress::refusal_sentence`, never a new sentence. Switching goes through
  `egress::switch_at` only (echo before arm; `djc egress enable` without `--yes`
  changes nothing). `crates/hypodj-setup/tests/egress_guard.rs` reads CODE only
  (comments and strings masked) in every crate's `src`, `tests`, `benches`,
  `examples` and `build.rs`, and fails until each of these is in its allow-list
  with file, exact count, a catalogue id or `local`/`test`, and a reason (names
  resolved within one file through `use`, including renames, groups and globs,
  and `type` aliases): every `Command::new` (std or tokio) whose program is not
  a literal on its local-tool list (a computed program, config's `argv[0]`, a
  shell, a networked or unknown tool); every reqwest client construction, full
  path or through an import or alias; any reference to another network client
  crate; every `TcpStream::connect`, `TcpListener::bind`, `UdpSocket`,
  `tokio::net`, DNS lookup and raw `libc` socket or exec. It also fails on a new
  `Cargo.toml` edge to a network client crate, or a new workspace
  crate reaching one through `Cargo.lock`. A third-party entry must call its
  gate. It CANNOT see: whether a listed bind or connect stays on loopback (the
  reason says so, review checks it), a name from another file (a `pub use`
  re-export or `type` alias in another module, `Self::new` on one), a crate
  renamed in `Cargo.toml` (the edge is caught, the call is not), a macro,
  `Command::new` passed as a function, URLs handed to mpv or ffmpeg by a person
  or by the code, what a spawned tool or a dependency does internally, code
  loaded at run time, and anything outside the crates (`scripts/`, `nix/`).
  `scripts/egress-live-proof` (a loopback-only network namespace plus `strace`
  of every connect, with fake `claude`, `songrec` and `ssh`) is the second
  line. Unit tests never read the real consent file: a test handler
  starts with every third-party path off and turns one on with `egress_on`.

## Conventions

- Match the surrounding code style and doc-comment density.
- No emojis, no em dashes, no double hyphens (`--`) anywhere including comments;
  use a single hyphen with spaces for a parenthetical break.
- Roadmap/task state and non-obvious project context live in Memoria (`memo
  recall` before assuming what is done); this file holds only stable facts.
  The current work list is in `docs/STATUS.md`.
