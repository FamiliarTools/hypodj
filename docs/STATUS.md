# HypoDJ: current state and next steps

Updated 17 Dec 2026, Lisbon (UTC+0).
Task tracking lives in Memoria (project `hypodj`); this file is the short picture.

## Deployed

- `master` is `b120bb1` (PR #50).
- bubble-gum still runs `djc 0.3.2 (g6e2aae4)`; `~/os-configurations` pins `6e2aae4`. Nothing after #43 is deployed.

## Merged since the handoff

| PR | Merge | What |
| --- | --- | --- |
| #44 | `1fefb94` | D5: third-party licence notices in every artefact and a paid-bundle check in CI and on the Nix closures (gate G6) |
| #46 | `9cd3b64` | D8: user journeys (`djc`, `dj`, `dj-gui` in tmux) against every built artefact and the test Navidrome in CI (gate G9) |
| #47 | `13780e4` | D10: support loop finish, the one unasked mention (60 s open, 20 s settled rest), the no-editor draft line, copy of a cut draft (gate G8) |
| #48 | `cde4724` | D7 follow-ups: test Navidrome exit codes, `rm -rf` guard, `.part` cleanup, SIGTERM 143 |
| #49 | `9ba0b5b` | D3 follow-ups: `djc service` messages, dead OLD_LABEL migration removed |
| #50 | `b120bb1` | D2 follow-ups: tested password in `Plan`, `djc setup --offline`, stale keyring entry named (never deleted), true failed-apply output |

Each passed six-job CI, the whole-workspace build and test, `nix build .#hypodj .#hypodj-clients` where Rust changed, a live proof, and an independent review with no critical or high finding left.

## Waiting on Guilherme

1. The D5 licence questions. Decided 17 Dec 2026 (part A PR, `packaging/README.md` "Licence decisions"): Claude Code is a reviewed never-shipped acceptance with a disclosure; fdk-aac is out of the Nix closures; libmpv's LGPL basis is recorded; `mir_tf` is AGPL and forbidden in paid artefacts; fribidi, libintl and liblzma ship as LGPL-2.1 and 0BSD libraries. Still open:
   1. May a paid product run an AGPL program as a separate process (Essentia via `hypodj-mir`, gpud)?
   2. macOS GPL dylibs and the LGPL source: decided too, and implemented in part B (draft PR, not merged): an own LGPL libmpv and FFmpeg on both macOS tarballs, `disable-library-validation` with a CI relinking test, and `HypoDJ-<ver>-third-party-source.tar` attached to each release (no written offer needed). `pending macos-gpl-dylibs` is deleted there.
2. The wording of the one unasked line and the Support page copy (placeholder). The opening is settled: "Liking HypoDJ?" on every front.
3. Tag v0.4.0 through the D1 release flow (`scripts/release-cut`, `docs/releasing.md`), on his decision.
4. Deploy: bump `hypodj` in `~/os-configurations` when he wants master on bubble-gum.

## Other open work

- Site waitlist page: waiting for Guilherme's two placeholder lines and go-ahead. Checkout `~/familiartools-hypodj-site-shots-v2`, branch `hypodj-site-shots-v2`. The `/thanks/` line telling people to run `djc support done` lives on the `hypodj-site` branch. The site does not go live without his green light.
- Apple Developer enrolment: paused at the 2FA SMS step, then EUR 99. Needs Guilherme.
- Packaged builds for macOS and Omarchy (gate G1; worktree `~/Projects/hypodj-packaging-wt`, branch `packaging/macos-omarchy`). Depends in part on licence question 2 and the Apple enrolment.
- egui GUI port: on `master` only the egui token adapter exists (`crates/hypodj-style/src/egui_adapter.rs`); no egui app crate yet. It must share the core and keep listening parity with CLI, TUI, djg and djq.
