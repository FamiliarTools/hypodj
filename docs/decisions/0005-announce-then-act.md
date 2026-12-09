# 0005. Natural language announces, then acts

Status: proposed (design in `docs/design/announce-then-act.md`; behaviour lands
in phase 2)

## Context

Every natural-language request today is echo before arm: `nl "<request>"`
answers an echo and a single-use token, and nothing happens until someone sends
`nl confirm <token>` (`y` in djc, a key in dj-gui, a button in djg and djq). The
held station add and the library remove and restore use the same token. The
human is a gate on every act, and an agent driving `djc` must either answer its
own prompt or stall.

Guilherme's principle 6: "Don't wait for my yes. Be ready for my no."

## Decision

The daemon announces what it will do and when (a sentence, an absolute time and
a countdown), then does it at that time without being asked again. A cancel from
any connection wins until the act starts; a yes is never needed, and `go` may
skip the wait.

- The countdown lives in the daemon, on `timer.rs` and the shared `Clock`, in an
  announcement desk that replaces the token maps. No client has to stay
  connected.
- One announcement has exactly one terminal state (`acted`, `cancelled`,
  `stale`, `refused`), decided atomically under one lock. A cancel after the act
  started is answered "too late".
- At act time the daemon re-validates against the current queue, exactly as
  `nl confirm` does today; a request that no longer fits is `stale` and nothing
  runs.
- Default lengths per class in a new `[announce]` config section (minimum 3 s,
  maximum 300 s); a client may lengthen, never shorten except by `go`.
- Other connections learn of announcements through a new `announce` idle
  subsystem; one formatter in `hypodj_client::announce` serves djc, dj-gui, djg
  and djq.
- `djc` announces and exits 0; `--wait`, `go`, `cancel`, `status <id>` and
  `pending` with a versioned JSON schema (`hypodj.announce.v1`) and a stable
  exit-code table. Nothing reads stdin.

Not converted, and staying hard gates: egress consent (`djc egress enable
--yes`), `djc service`, `djc setup`, spend, new accounts, outreach, secrets, and
the fetch verbs not yet built. Direct wire verbs and `dj-mcp` stay immediate.

## Consequences

- The human is no longer a gate; he is a veto. An act he did not see happens if
  nobody says no in time, so the minimum countdown and the cross-surface
  visibility carry the weight the confirm used to.
- Every act is still journaled with its origin through the same paths, and the
  terminal record says who decided it (`deadline`, `go`, `cancel`, `daemon`).
- Announcements are not persisted: a restart cancels them (fails safe), and a
  machine that slept through a countdown does not act on wake.
- Clients lose their confirm code: one shared module, no prompt, no token
  handling.
- Open for Guilherme: whether station add and remove/restore join (recommended
  yes), whether any connection may `go` (recommended yes), whether `dj-mcp`
  writes should announce (recommended no change).

## Replaces

Parity rule 2 "Echo before arm" in `docs/product/stance-2026-10-06.md`, the
echo-and-confirm handshake (`nl_echo`, `nl_token`, `nl confirm`), the held-verb
tokens in `acquire.rs`, and the client-side y/N prompts in djc, dj-gui, djg and
djq.
