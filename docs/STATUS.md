# HypoDJ: current state and next steps

Updated 16 Dec 2026, 09:50 Lisbon (UTC+0), for the handoff from Grok Bot to Claude Code.
Task tracking lives in Memoria (project `hypodj`); this file is the short picture.

## Deployed

- `master` is `6e2aae4` (PR #43).
- bubble-gum runs `djc 0.3.2 (g6e2aae4)`; `~/os-configurations` pins `6e2aae4`.

## Merged recently

| PR | Merge | What |
| --- | --- | --- |
| #37 | `fbff43b` | trash: fix the flaky fake-door test |
| #38 | `50e833c` | egress guard: exact trash-door text, more network crates, the ask names N |
| #40 | `4bf3aa1` | ci: macOS Intel native deps no longer build from source; step timeout |
| #41 | `72125b1` | review follow-ups for #37 and #38 |
| #42 | `df388be` | docs(egress): listenbrainz and stations detail reads as about the ids |
| #39 | `70c153e` | announce-then-act: daemon desk, state machine and wire commands (D11) |
| #43 | `6e2aae4` | announce-then-act on every surface: dj-gui strip, djg/djq row, dj-mcp announces (D11 phase 2) |

## In progress: D5, licence notices and paid-download check

- PR #44 (draft), branch `drill/d5-licence-bundle`, worktree `~/Projects/hypodj-d5-licence-wt`.
- Head `498e0a8`: crate exception entries held to the strict crate SPDX rule (GPL refused, only the named libmpv2 and libmpv2-sys exceptions); small NumPy, HDF5 and TFLite model files caught by magic bytes; reviewers never delete or move logs under `~/hypodj-drills/logs`; the missing CI trigger for `nix/**` and `flake.nix` is recorded as a known limit (the workflow is not edited).
- Review at `498e0a8`: CLEAN (`~/hypodj-drills/logs/review-d5-licence-093057.log`).
- CI run 49764194175 on `498e0a8`: Linux tarball and AUR green; Homebrew and macOS app (djq) arm64 cancelled with no runner; macOS arm64 and macOS x86_64 still running at 09:45. Once the run finishes, re-dispatch the cancelled jobs on the same commit: `gh run rerun 49764194175 --failed`.
- Nix closure checks: green on `4f9090c` (hypodj NON-PAID, hypodj-clients PAID). The run on `498e0a8` was still building at 09:42, log `~/hypodj-drills/lead-d5-nix/498e0a8.log`. Check the source hash in the log matches the head.
- Remaining: six-job green and Nix on the exact head, the final PR body summary with known limits, show Guilherme the summary and the five questions below, then merge on full green unless he says no. No tag.

## Waiting on Guilherme (open licence questions)

1. May a paid product run an AGPL program as a separate process (Essentia via `hypodj-mir`, gpud)?
2. macOS licence choice for bundled GPL dylibs (mpv, FFmpeg, libx264, libx265, librubberband, liblzo2, libfribidi, libintl, liblzma). Options: own LGPL decoders-only build (recommended), require Homebrew mpv, or keep GPL with legal advice.
3. Are upstream source pointers for Qt and the LGPL dylibs enough, or is a written offer or a mirror needed?
4. May a paid HypoDJ run the user-installed proprietary Claude Code backend?
5. fdk-aac in the Nix closures (no patent licence, FSF and Debian class it non-free).

## To do after D5

1. D8. Artefact test in CI: start each built artefact with `HYPODJ_AUDIO=null` against the D7 test Navidrome and run the `usability/` journeys across `djc` and `dj-gui` (gate G9).
2. D10. Support loop finish: complete `docs/design/support-and-feedback.md` (the one unasked line, feedback draft hand-off) with surface parity (gate G8).
3. Follow-ups left from review of D2, D3 and D7:
   - D2 (`djc setup`, PR #29): `--json` plan lines stale after a failed apply; an unreachable server blocks `--yes` (offer `--offline` or document); old keyring entry left after `--replace` changes url or user; `apply()` takes the password outside `Plan`; parity test bypasses `dj-gui --pump`.
   - D3 (`djc service`, PR #27): systemd `--no-start` message, dead OLD_LABEL migration, JSON doc nulls, README blank line, hyphen-run comments.
   - D7 (test Navidrome, PR #26): usage exit 2, api exit codes, pointer file, `rm -rf` guard, run trap status, `.part` cleanup, SIGTERM 143.
4. Tag v0.4.0 through the D1 release flow (`scripts/release-cut`, see `docs/releasing.md`), only on Guilherme's or the lead's decision.

## Other open work

- Site waitlist page: waiting for Guilherme's two placeholder lines and go-ahead. Checkout `~/familiartools-hypodj-site-shots-v2`, branch `hypodj-site-shots-v2`. The site does not go live without his green light.
- Apple Developer enrolment: paused at the 2FA SMS step, then EUR 99. Needs Guilherme.
- Packaged builds for macOS and Omarchy (worktree `~/Projects/hypodj-packaging-wt`, branch `packaging/macos-omarchy`).
- egui GUI port: a big intervention in flight. On `master` only the egui token adapter exists (`crates/hypodj-style/src/egui_adapter.rs`); no egui app crate yet. It must share the core and keep listening parity with CLI, TUI, djg and djq.
