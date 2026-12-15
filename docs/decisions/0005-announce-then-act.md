# 0005. Natural language announces, then acts

Status: accepted 2026-12-09 (design in `docs/design/announce-then-act.md`,
section 12 records the decisions)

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
skip the wait, but only from the announcing connection or a listening surface
(dj-gui, djg, djq).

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
  exit-code table from 0 to 17 (16: a go refused because the announcement is
  not this invocation's; 17: a partial batch, some steps acted and some did
  not; both decided by the lead 2026-12-15). Nothing reads stdin.
- A batch reports one result per step on the wire and in the JSON: `acted`,
  `armed` (a deferred plan still waiting for its trigger), `stale` or
  `refused`. The batch is decided over every step, deferred ones included:
  `acted` when every step did something (`acted`, fired or `armed`; a step
  that ran but changed nothing, zero rows matched, an allow with no held
  filter to lift or a mode set to what it already was, reads `stale`),
  `refused` when every step was refused, `stale` when no step did anything
  (nothing happened and nothing will), and `partial` otherwise (lead
  decisions, 2026-12-15).

Not converted, and staying hard gates: egress consent (`djc egress enable
--yes`), `djc service`, `djc setup`, spend, new accounts, outreach, secrets, and
the fetch verbs not yet built. Direct wire verbs stay immediate; dj-mcp writes
announce like every other agent act.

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
- Decided (2026-12-09): station add (10 s) and trash remove and restore (15 s)
  announce; dj-mcp writes announce; `go` counts only from the announcing
  connection or a listening surface, declared with `hypodj_client <kind>`,
  which is a convention against accidents and not a security boundary (the
  MPD socket has no authentication); every early go is journaled with who
  asked; text only, no voice.

## Replaces

Parity rule 2 "Echo before arm" in `docs/product/stance-2026-10-06.md`, the
echo-and-confirm handshake (`nl_echo`, `nl_token`, `nl confirm`), the held-verb
tokens in `acquire.rs`, and the client-side y/N prompts in djc, dj-gui, djg and
djq.
