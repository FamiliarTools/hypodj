# Announce, then act

Status: decided 2026-12-09 (section 12); built: unit 1, the daemon desk (PR #39,
`70c153e`), and phase 2, every surface (PR #43, `6e2aae4`)
Created: 2026-12-09
Replaces, when phase 2 lands: parity rule 2 "Echo before arm" in
`docs/product/stance-2026-10-06.md`, the echo-and-confirm text in `README.md`,
`CLAUDE.md` and `djc --help`. Decision record:
`docs/decisions/0005-announce-then-act.md`.

"Don't wait for my yes. Be ready for my no." (Guilherme, principle 6)

Today `nl "<request>"` answers `nl_echo` + `nl_token` and nothing happens until
someone sends `nl confirm <token>`. The human is a gate on every act. Under
announce-then-act the daemon says what it will do and when, then does it at that
time without being asked again. A no, from anyone, wins until the act starts. A
yes is never needed; "go now" may skip the wait.

## 1. One announcement

An announcement is one request the daemon has understood, validated and promised
to carry out at a deadline. A multi-plan batch is ONE announcement (it acts all
or none, as `plan_add_batch_asked` does today).

```
announced
  |- cancel (any connection), daemon stopping  -> cancelled
  '- deadline, or go (announcer, a listening surface)
       -> acting
            |- acted    every step acted
            |- partial  some steps acted, some did not
            |- stale    no step acted (revalidation failed)
            '- refused  the act was refused, nothing ran
```

- `announced` is the only live state. `acting` is internal: the deadline (or a
  go) has claimed the announcement and its effect is being run. It is not
  terminal and no command moves it backwards.
- Every announcement ends in exactly ONE terminal state: `acted`, `partial`,
  `cancelled`, `stale` or `refused`. A batch is decided over EVERY step,
  deferred ones included (lead decision, 2026-12-15): a step did something
  when it is `acted` (a deferred plan that already fired reads `acted` too) or
  `armed` (a deferred plan still waiting for its trigger). A step that ran
  but changed nothing (an add, play, remove, move, clear or jump of zero
  rows: nothing matched; a noop; an allow with no held filter to lift; a mode
  such as random or repeat set to what it already was) did
  NOT do something; it reads `stale` with its
  own line as the reason. Every step did
  something: `acted`. No step did anything: `refused` if every step was
  refused, else `stale`; so `stale` and `refused` mean nothing happened and
  nothing will. Otherwise `partial`. The record lists each step with its own
  state and line (section 6).
- `too late` is not a state. It is the answer a cancel gets when the
  announcement is already `acting`, `acted` or `partial`. A cancel that finds
  `stale` or `refused` answers with that state (it did not happen, which is
  what the canceller wanted).
- `stale`: at act time the plan no longer validates against the CURRENT queue
  snapshot (the target row moved or went, the song a removal named is no longer
  the one resolved), or the machine slept through the countdown (section 4).
  Nothing ran. Never fire on a neighbour.
- `refused`: the act itself was refused by the path it runs through (the trash
  door is not configured, the server rejected the station write, a singleton
  feature could not arm, a gate said no). Nothing ran. The reason is the
  refusing path's own sentence.

**Atomic decision.** The daemon keeps live announcements in one std
`Mutex<HashMap<Id, Announced>>` (the announcement desk, replacing `nl_pending`
and the token maps in `acquire.rs`). Whoever REMOVES the entry under that lock
decides: the deadline fire and `go` remove it and record `acting`; a cancel
removes it and records `cancelled`. The loser finds the entry gone and reads the
settled record. The lock is never held across `.await` (the act runs after the
lock is dropped, then records its terminal under the lock again). Settled
records are kept for 10 minutes so `status` and `--wait` can read them; after
that the id is unknown.

| transition | reached by | surfaces |
| --- | --- | --- |
| (new) -> announced | `nl "<request>"`, `plan announce <dsl>` | djc, dj-gui, djg, djq |
| announced -> cancelled | `nl cancel <id>` or `nl cancel` (all) from ANY connection; daemon shutdown | all; the daemon itself |
| announced -> acting | the deadline; `nl go <id>` from the announcing connection or a listening surface (section 5) | daemon; the announcer; dj-gui, djg, djq |
| acting -> acted, partial, stale, refused | the daemon only | none (they display it) |
| cancel on acting or acted | answered `too late`, nothing changes | all |

## 2. What announces

| request today | under announce-then-act | kind |
| --- | --- | --- |
| `nl` plan(s) from the rules or local-model translator (`PendingNl`, `nl confirm`) | announces | from its actions (section 3) |
| multi-plan batch | one announcement, all or none at act time | longest class in the batch |
| named feature: sleep, wind-down (`PendingNl.session`, `nl_arm_feature`) | announces; acting ARMS the timer, which then has its own off (`sleep off`) | `timer` |
| client-translated plan (Claude Code in djc and dj-gui, today `plan add` after a client-side y/N) | announces through the new `plan announce <dsl> origin .. asked .. via ..` | from its actions |
| read-side question (`nl_answer`: favourites, offline, is this a favourite) | acts at once: it reads, nothing changes | none |
| cancel a session ("cancel the sleep timer", `NlQuery::CancelSession`) | acts at once: it only takes away something pending, and the session can be set again | none |
| held station add from a pasted URL (`acquire.rs` `HeldStation`) | announces (recommended, Q1) | `station` |
| `remove` / `restore` through the NAS trash door (`trash.rs`, held `LibraryCmd`) | announces (recommended, Q2) | `library` |
| djc `clear` (client-side y/N today) | announces as `plan announce` with `clear all` (an Action, so journaled and `u` undoable) | `queue` |
| djc `remove` / dj-gui, djg, djq row remove (client-side y/N, then `remove song/<id>`) | announces as the library intent above, resolved to the exact song id at announce time | `library` |
| dj-mcp writes (today `plan add trigger immediate ... origin mcp:<sess>`) | announce through `plan announce` (section 2.1) | from its actions |
| direct wire verbs (`play`, `pause`, `next`, `setvol`, `plan add`, `station add`, `remove song/<id>`) | unchanged: immediate. They are the MPD primitives stock clients (ncmpcpp, mpc) speak and are already explicit | none |

**Station add from a pasted URL announces (decided, 10 s).** The egress it
causes (`pasted-url`, user-directed, docs/design/egress.md) already happens at
announce time, exactly as at echo time before, because the URL is resolved to
build the sentence; the act itself only writes one row on your own server, and
that row has a true inverse (`station rm <name>`, named in the result line).
acquire.md 3.3 said "a typed, confirmed sentence is consent"; now the typed
sentence plus an unrefused countdown is the consent. `dj-mcp` still has no `nl`,
`station` or `acquire` tool, so an MCP agent cannot reach it.

**Remove and restore announce (decided, 15 s).** The trash keeps the file for
30 days (`trash::KEEP_DAYS`) and `restore` brings it back, so the harm is
bounded and reversible by an existing control. The announcement names the exact
song and path resolved at announce time and acts on exactly that id, whatever is
playing by then: it never re-resolves, so it can never act on a neighbour. The
cost: a file move on the NAS happens without a yes, and a restore after 30 days
is impossible.

### 2.1 dj-mcp writes

dj-mcp writes announce too, so an agent on MCP and an agent on djc meet one
contract (listening parity). Every write tool already funnels through one
function (`write_plan`), which sends `plan add trigger immediate action <a>
origin mcp:<sess>`; it sends `plan announce trigger immediate action <a> origin
mcp:<sess>` instead, and the tool returns the announcement (id, say, at,
in_secs) to the MCP caller instead of the outcome, because there is none yet.

| tool | action | announces as |
| --- | --- | --- |
| `dj_enqueue` | enqueue by query, artist, genre, radio, similar | `queue` |
| `dj_play_now` | play now | `playback` |
| `dj_play_arc` | play an arc | `playback` |
| `dj_jump` | play a queue row | `playback` |
| `dj_volume` | set or fade the level | `playback` |
| `dj_transport` | pause, stop, next, previous | `playback` |
| `dj_remove` | remove queue rows | `queue` |
| `dj_clear` | clear the queue | `queue` |
| `dj_transport {"do":"resume"}` | wire `pause 0` | stays immediate: it destroys nothing and its inverse is one keypress (the exemption tools.rs already states) |
| `dj_undo` | wire `undo` | stays immediate: it is the correction of an act, put back only what that act took, and a correction that waits is a second surprise |

Cancel is open to the MCP caller (a `dj_cancel` tool, in the dj-mcp unit) and
to every surface. dj-mcp gets NO go tool: an MCP write always runs its full
countdown, so the human always has his window.

**Hard gates (no countdown ever arms these).**

- No spend, no new accounts or channels, no outreach (messages or posts to
  anyone), never show secrets. Nothing in the desk can name such an act: it only
  calls the existing act paths listed above.
- Egress consent (`djc egress enable <id> --yes`, `egress::switch_at`) stays an
  opt-in with its echo. It is a standing permission for the machine to talk to a
  third party, not a playback act, and a countdown would turn silence into
  consent. It is not converted.
- `djc service install|uninstall --yes` and `djc setup` stay as they are: they
  change the system outside playback (unit files, launchd, the config file),
  they run in the client with no daemon to own a countdown, and their `--yes`
  is already non-interactive for agents.
- Fetch verbs that are designed but not built (`acquire` from a URL or Soulseek,
  acquire.md) stay hard gates until their own design says otherwise: pulled
  bytes cannot be un-pulled.

**Egress stays true.** The desk makes no connection, spawns nothing and adds no
entry to `hypodj_setup::egress::CATALOGUE`; `egress_guard.rs` needs no change.
An act runs the same code `nl confirm` runs today, so every third-party path
inside it still passes `HypodjHandler::egress_gate` at act time. An announcement
can never make a path run that consent has not already turned on; if consent is
withdrawn during the countdown, the act is `refused` by the gate.

## 3. Countdown length

A default per class, in a new optional `[announce]` config section, with the
`[fade]` section and `FadeConfig::normalize` as the precedent:

| class (`kind`) | what | default | key |
| --- | --- | --- | --- |
| `playback` | fade, stop, pause, volume, play, play now | 5 s | `playback_secs` |
| `queue` | enqueue, remove rows, move, clear, modes, allow | 5 s | `queue_secs` |
| `timer` | arm a deferred trigger: sleep, wind-down, wake, stop after | 5 s | `timer_secs` |
| `station` | save a station | 10 s | `station_secs` |
| `library` | move a file into or out of the trash | 15 s | `library_secs` |

- Hard minimum 3 s (`ANNOUNCE_MIN`), so a human who hears or sees it can still
  say no. Maximum 300 s (`ANNOUNCE_MAX`, the TTL tokens have today).
- `AnnounceConfig::normalize` is total: each value is clamped to
  `[ANNOUNCE_MIN, ANNOUNCE_MAX]` (constants with min < max, so no `clamp(lo, hi)`
  can panic), a non-finite or unparsable value takes the default with a warn,
  durations parse through `try_from_secs_f64`, sums are saturating.
- A batch takes the longest class among its plans.
- A client MAY lengthen: `nl later <id> <secs>` sets the deadline to now plus
  `secs` if that is LATER than the current one, capped at `ANNOUNCE_MAX`; an
  earlier value is an ACK, never a quiet shortening. Any connection may lengthen
  (more time to say no is always safe).
- A client may NOT shorten. The only way to skip the wait is the separate,
  explicit `nl go <id>`. There is no `secs = 0`.

## 4. Where the countdown lives

In the daemon, never in a client. The desk arms each deadline on the timer
infrastructure in `timer.rs` (`spawn_timer_source` over the shared `Clock`,
`TimerHandle::arm`, a `TimerGuard` that disarms on drop), with its own lossless
fire channel into one small desk task.

Why not as a plan in the executor (the obvious reading of "the plan timers"): an
announcement's payload is itself a plan, often a DEFERRED one ("sleep in 1 h"),
and a plan whose action is "arm this other plan" would put a token-like action
into Plan IR, which acquire.md 3.3 and the `run_action_outcome` rule forbid (no
Action may name or confirm a held verb). Sharing `timer.rs` and the `Clock`
gives the same fake-clock determinism (`start_paused`) without overloading the
plan registry.

- **No client needs to stay connected.** `djc` announces and exits; the daemon
  acts at the deadline; the human sees and can cancel it on any surface.
- **Act = what `nl confirm` does today.** At the deadline the desk claims the
  entry, then runs the stored payload through the existing paths:
  `plan_add_batch_asked` (re-validates every plan against ONE current snapshot,
  arms all or none, journals under the plan's origin with the witnessed or
  claimed ask), `nl_arm_feature`, `handle_station`, `handle_library`. A failure
  of re-validation is `stale`; a failure of the path is `refused`.
- **Queue changes during the countdown.** Two rules, both decided at announce
  time:
  - *Pinned rows.* Every immediate plan that names existing queue rows (a
    remove, a play of a row, a move), whatever its selector (a row number, a
    range, the last n, the current row, a query, a queue id, a curation filter,
    duplicates), is pinned to the stable queue ids that selector resolved to
    when the announcement was made. When that plan runs it acts on exactly those
    rows, never on its selector resolved again, so a row that arrived since
    (during the countdown, or while an earlier step of the same batch waited on
    the network) is never touched. If one of its pinned rows has left the queue
    by the time it runs, that plan goes stale ("a row it named left the queue
    before it ran") and no later step of the batch runs.
  - *After a step that adds rows* (an enqueue, a play-now, or a wake with a
    selector, earlier in the same batch; a wake without one adds nothing).
    Every step is still pinned at announce time; what it may also mean are
    the rows this batch itself appends, which the batch records where the
    append happens (never guessed from the queue).
    - A non-positional step acts on exactly its pinned rows (all of which
      must still be present) plus the rows its selector names among those THIS batch
      appended; it goes stale if a pinned row has gone, and a change during
      the wait (another track playing, a reorder) cannot widen it.
    - A positional remove or play acts on exactly the rows it named at
      announce time ("enqueue X, then remove the last 2" removes the two rows
      that were last when it was announced, as its "2 rows would go right now"
      said, never X), and goes stale if one has gone.
    - A positional move ("enqueue X, then move the last one to the top") is
      resolved AT ANNOUNCE TIME against the queue as it will be once the
      batch's own earlier additions land: the queue then, plus at its end the
      rows those steps ask for (an enqueue or a play-now of songs its count, a
      station play-now one stream row, a wake with a selector its count; a
      play-now's first row becomes the current one). Approved by the lead,
      2026-12-15. It names existing rows by id and the batch's own rows as
      "the k-th row this batch adds"; when it runs it acts on exactly those,
      and goes stale if a named row has gone or the batch added fewer rows
      than it named. It is never resolved from the queue as it is then.
  - *Steps that count positions.* A positional step after an adding step, and
    every move (its destination is a position), runs only if the queue is
    exactly as announced apart from the rows this batch added: the same rows in
    the same order, and the same current row (or a current row the batch
    added). A delete, a move or a track change during an earlier step's wait
    makes it stale ("the queue moved during the act"). A batch whose own
    earlier step removed or moved rows also fails this check, which is the
    safe direction.
  - *Positional guard.* A batch with a positional selector or destination (a
    row number, a range, the last n rows, the current row; every move, because
    its destination is a position; a clear after the current row or of a range)
    also checks the playlist version and the current row before its first step:
    ANY change of either, an append or a track change included, is stale before
    anything runs ("the rows it counted moved").
  - *One terminal state for a batch, and one result per step.* An immediate
    step reads `acted`, `stale` or `refused` with its line: one that ran is
    `acted` (or `refused` when its path failed, or `stale` when it changed
    nothing, for example "nothing matched"), one that went stale says
    why, and one after it says "did not run: step k went stale". The batch is
    decided over every step (section 1): `acted` when every step did
    something, `stale` (or `refused`) when none did, `partial` otherwise.
    `nl_reason` names the first step that did nothing.
  - *Deferred plans are steps.* They are armed with the batch and resolve when
    their own trigger fires, as every armed plan does. One still armed when
    the act settles reads `armed` ("armed (plan N): it acts on its own
    trigger; plan cancel N stops it"); one that already fired during the act
    reads `acted` ("had already fired before the batch stopped"). Both did
    something. When an immediate step goes stale, every deferred plan after
    it is cancelled again and reads `stale` ("not armed: step k went stale");
    one before it stays armed. So [immediate acted, deferred armed] is
    `acted`, [deferred armed, immediate stale] and [immediate stale, deferred
    fired] are `partial`, and a `stale` batch never leaves a plan armed. A
    sleep or wind-down timer is one `armed` step, and its announcement
    `acted`.
  - A clear of the whole queue names no rows and is not pinned.
  The removal preview line ("3 rows would go right now") stays a preview.
- **Daemon restart.** Announcements are in memory and are NOT persisted in the
  resume state. When a graceful stop begins the desk CLOSES: every live
  announcement is cancelled (`by: daemon`, reason "the daemon stopped before
  acting") and published on the feed, a new `nl` or `plan announce` received
  while the daemon finishes its checkpoint and fade is refused ("the daemon is
  stopping; nothing new is announced"), and nothing is claimed; the daemon
  cancels once more just before it exits. A crash loses them silently.
- **An act that fails.** If an act panics, a drop guard settles it `refused`
  ("the act failed before it finished; part of it may have run, see the
  journal"), so no record reads `acting` forever. Either way nothing
  acts after a restart (fails safe). A `--wait` client sees its connection end
  and exits `lost`; a later `status` of that id answers unknown.
- **Suspend.** The countdown sleeps on the monotonic clock, which stops while
  the laptop sleeps. At the fire the desk compares the civil clock with `at`: if
  it is more than 2 s past, the announcement is `stale` ("the machine slept
  through the countdown"). Nobody was there to say no, so it does not act.

## 5. Ownership and visibility

Before, `nl confirm` and `nl cancel` were scoped to the connection that made
the token (`owner`). Now:

- A cancel from ANY connection wins. The human's no beats the agent's yes.
- `later` (lengthen) is open to any connection: more time to say no is always
  safe.
- `go` may NOT cut short another connection's countdown. It counts only from
  the connection that created the announcement, or from a listening surface
  (dj-gui, djg, djq). A refused go changes nothing, the countdown continues,
  and the reply is `ACK [4@0] {nl} go refused: ...` (MPD's permission code,
  distinct from every other `nl` ACK) with the sentence saying why.
- Every early go is journaled (`verb go`, not undoable) with who asked: the
  declared client kind and whether it was the announcing connection, so `djc
  journal` and `why` show that a countdown was cut short and by what.

**Client kind.** A connection declares what it is with `hypodj_client <kind>`,
kind one of `djc`, `dj-gui`, `djg`, `djq`, `dj-mcp`, `unknown`. A connection that
declares nothing is `unknown`. The declaration is held by the connection's own
task in the daemon and dies with it; a second declaration of a different kind
on the same connection is refused. **This is a convention, not a security
boundary.** The MPD socket has no authentication (CLAUDE.md), so any client can
claim any kind, and `nc 127.0.0.1 6600` can claim `dj-gui`. The rule stops
accidents (an agent's script cutting short the human's window by mistake) and
keeps the contract legible in the journal; it does not stop a determined caller.

**djc and go.** `djc` closes its connection after printing, so a later `djc` is
a new connection and not the owner. `djc` therefore goes only on its own
announcement, in the same invocation: `djc "<request>" --go` announces and then
sends `nl go` on the same connection (with `--wait` it then stays open until the
terminal state). `djc go <id>` exists so the refusal is legible: from a later
invocation it is a new connection, the daemon refuses it, the countdown
continues, and djc exits 16 (go refused) rather than doing nothing silently.

Ids stay unguessable (`mint_nl_token`, `nl-<16 hex>`) because they already are;
secrecy is not what protects anything.

**Learning about other connections' announcements.** Extend the existing idle
feed rather than polling: the desk tracks a changed-subsystem flag next to
`changed: Notify` and wakes idlers with a new hypodj subsystem `announce`
(`changed: announce`) whenever an announcement is created, lengthened or
settled. A client that sends `idle` with no list keeps getting `changed:
player` exactly as today (ncmpcpp and mpc are untouched); a client that names
`announce` in its `idle` list gets it, then reads `nl status`. This is the first
step of the per-subsystem tracking `MpdHandler::idle` already names as missing.

## 6. Wire contract (MPD text)

All pairs are `nl_`-prefixed, like today's `nl_echo` / `nl_token` /
`nl_answer`. In a list, `nl_id` starts each record (as `file:` does in MPD).

```
hypodj_client <kind>     declare the connection's kind (section 5);
                         OK, or ACK on an unknown or changed kind
nl "<request>"           translate; reply: an announcement,
                         an nl_answer, or an ACK
plan announce <dsl> [origin <o>] [asked "<text>" via <who>]
                         announce a client-translated plan;
                         same reply
nl cancel <id>           OK + the record (cancelled, or the
                         state that won)
nl cancel                cancel every live announcement;
                         OK + one record each
nl go <id>               claim now (announcer or listening surface);
                         OK + the record once settled
nl later <id> <secs>     lengthen; OK + the record
nl status [<id>]         one record, or every live one plus
                         settled ones younger than 10 minutes
```

Record fields:

| key | value |
| --- | --- |
| `nl_id` | `nl-<16 hex>`, stable for the announcement's life |
| `nl_state` | `announced`, `acting`, `acted`, `cancelled`, `stale`, `refused` |
| `nl_kind` | `playback`, `queue`, `timer`, `station`, `library` |
| `nl_say` | the one human sentence, WITHOUT time words ("fade out over 30 seconds, then pause") |
| `nl_will` | repeated, one per step, in order (today's numbered echo clauses) |
| `nl_at` | the deadline, RFC 3339 UTC to the second |
| `nl_in_secs` | whole seconds left when the reply was built (ceil; 0 once claimed) |
| `nl_origin` | `nl:rules`, `nl:llm`, `cli:claude-code`, ... (the plan origin) |
| `nl_via` | `rules`, `local model`, `Claude Code`: who read the words |
| `nl_by` | absent while live; `deadline`, `go`, `cancel`, `daemon` once settled |
| `nl_result` | repeated, after `acted`: `PlanOutcome::render()` lines, the `result` the path returned |
| `nl_reason` | after `partial` / `stale` / `refused` / `cancelled` by daemon: the sentence |
| `nl_step` | repeated, once the act ran: `acted`, `armed` (a deferred plan still waiting for its trigger), `stale` or `refused`, one per step in order |
| `nl_step_text` | follows each `nl_step`: that step's line (what it did, or why not) |

ACKs: a request that cannot be announced (not understood, ambiguous, invalid)
is the same ACK it is today. `nl cancel|go|later|status <id>` for an unknown or
expired id: `ACK [50@0] {nl} no such announcement`. A cancel that is too late
answers OK with the record (`nl_state: acting` or `acted`), not an ACK, so the
caller sees what happened. `nl go` on a settled id: OK with that record. `nl
go` from a connection that may not: `ACK [4@0] {nl} go refused: ...`, the
countdown continues. `nl later` earlier than the deadline: `ACK [2@0] {nl}
later can only lengthen`.

`nl confirm <id>` survives ONE release as an alias of `nl go <id>` (identical
meaning and the same go rule, a log line marks its use), then is deleted. The
old `nl_echo` / `nl_token` pairs are not sent alongside the new ones: no two
meanings.

## 7. CLI contract (djc)

```
djc "<request>" [--in <secs>] [--go] [--wait] [--json]
djc go <id> [--json]
djc cancel [<id>] [--json]
djc status <id> [--wait] [--json]
djc pending [--json]
```

- Announcing returns at once with the announcement and exit 0; the daemon acts
  later. `--in` lengthens through `nl later` on the same connection (a value
  below the class default is a usage error, exit 2). `djc status` with no id
  stays the now-playing card.
- `--go` sends `nl go` on the same connection right after announcing: the
  only way djc cuts a countdown short, and only its own (section 5).
- `--wait` blocks (no stdin) until a terminal state and exits with its code.
- No prompt ever reads stdin. `read_answer`, `confirm()` and `CONFIRM_LINE` go.
- Times: every machine key (`at`) is RFC 3339 UTC; the human `message` (and
  dj-mcp's `line`, the same formatter) shows the deadline in the machine's
  local time with its explicit offset ("at 21:04:13 +00:00"), so no reader can
  mistake the zone (lead decision, 2026-12-15).
- `--json` prints ONE object, schema `hypodj.announce.v1`, every key always
  present (null when it does not apply), like `hypodj.service.v1`. Stable keys,
  golden-tested in phase 2.

```json
{
  "schema": "hypodj.announce.v1",
  "ok": true,
  "exit": 0,
  "error": null,
  "message": "fade out over 30 seconds, then pause in 5 s (at 21:04:13 +00:00)",
  "announcements": [
    {
      "id": "nl-3f9c2a61d0b8e47a",
      "state": "announced",
      "kind": "playback",
      "say": "fade out over 30 seconds, then pause",
      "will": ["fade out over 30 seconds", "pause"],
      "at": "2026-12-09T21:04:13Z",
      "in_secs": 5,
      "origin": "nl:rules",
      "via": "rules",
      "by": null,
      "result": [],
      "reason": null,
      "steps": []
    }
  ]
}
```

A settled record, as `djc status <id> --json` or `--wait` prints it:

```json
{
  "schema": "hypodj.announce.v1",
  "ok": false,
  "exit": 10,
  "error": "cancelled",
  "message": "cancelled: fade out over 30 seconds, then pause",
  "announcements": [
    {
      "id": "nl-3f9c2a61d0b8e47a",
      "state": "cancelled",
      "kind": "playback",
      "say": "fade out over 30 seconds, then pause",
      "will": ["fade out over 30 seconds", "pause"],
      "at": "2026-12-09T21:04:13Z",
      "in_secs": 0,
      "origin": "nl:rules",
      "via": "rules",
      "by": "cancel",
      "result": [],
      "reason": null,
      "steps": []
    }
  ]
}
```

`announcements` is empty for an answered question (the `message` carries the
answer) and holds one record per announcement for `pending` and bare `cancel`.
`error` is null or one of `usage`, `io`, `refused`, `cancelled`, `too-late`,
`unknown-id`, `stale`, `refused-at-act`, `lost`, `go-refused`, `partial`.
Each record also carries `steps`: `[{"state": "acted" | "armed" | "stale" |
"refused", "text": "..."}]`, one per step in order once the act ran, else `[]`
(an additive field). `armed` is a deferred plan still waiting for its own
trigger. The record's `state` follows the batch rule of section 1, decided
over every step; `stale` and `refused` mean nothing happened and nothing
will.

Exit codes (stable; written into `djc --help`). 0, 1 and 2 keep the meaning
they have in `egress` and `service`; 3 keeps egress's "nothing changed"; the
outcome codes start at 10 so they never collide with a sub-verb's own table.

| code | meaning |
| --- | --- |
| 0 | ok: announced (no `--wait`); acted (`--wait`); cancelled, or already settled without acting (`cancel`); a record read (`status`, `pending`); a question answered |
| 1 | io: the daemon could not be reached, or the connection failed |
| 2 | usage: unknown flag, `--in` below the default, missing id |
| 3 | not announced: the daemon refused the request (not understood, ambiguous, invalid); nothing changed |
| 10 | cancelled (`--wait`, `status --wait`) |
| 11 | too late: the act had already started or ran (`cancel <id>`) |
| 12 | unknown id (`cancel`, `status`) |
| 13 | stale: nothing ran (`--wait`) |
| 14 | refused at act time: nothing ran (`--wait`) |
| 15 | lost: the daemon went away before a terminal state (`--wait`) |
| 16 | go refused: not an announcement of this invocation (`go`) |
| 17 | partial: some steps acted and some did not (`--wait`); `steps` says which |

## 8. Surface contract

One announcement, on every surface (dj-gui TUI, djg GTK, djq Qt; djc prints
the same lines once):

1. the sentence (`say`), with the steps (`will`) where there is room;
2. a live countdown ("in 4 s, at 21:04:13"), ticking from `in_secs` against the
   surface's own monotonic clock from the moment the reply arrived, with `at`
   shown in local time (immune to clock skew between hosts);
3. a cancel control: Esc in the TUI, a Cancel button in the GUI;
4. a "go now" control: Enter in the TUI, a Go now button in the GUI;
5. the terminal line when it settles: the `result` lines, or "cancelled",
   "stale: <reason>", "refused: <reason>", "too late".

Announcements made by OTHER connections (an agent's `djc`) appear the same way,
learned from `idle announce` + `nl status`, so the human can say no to them.
Several live announcements stack, newest first; Esc cancels the newest. Chrome
may differ; outcomes may not.

**One formatter.** A new `hypodj_client::announce` module owns parsing the
record pairs into an `Announcement`, the countdown line, the terminal line and
the JSON object; `djc`, `hypodj-tui` and `hypodj-app` (shared by djg and djq)
call it and format nothing themselves. It replaces `nl::token_from_pairs`,
`echo_from_pairs`, `split_echo`, `confirm_lines`, `armed_line` and
`spoken::plan_echo` / `CONFIRM_LINE`; `map_ack_reason` stays for request-time
ACKs.

## 9. Startle safety

The announcement changes WHEN an act happens, never HOW. The act goes through
the same paths as today, so every level change is still a ramp through the one
fade slot, pause, resume and skip still fade, and a manual volume change still
cancels an in-flight fade. The desk never touches the player. A plan the fade
engine or `validate` would refuse is refused at announce time (an ACK, nothing
announced) and checked again at act time (`stale` or `refused`); the countdown
cannot schedule a jump the fade engine would not take. The countdown makes no
sound: the voice deck does not speak announcements in this design.

## 10. Test plan

- Desk unit tests on `#[tokio::test(start_paused)]` and `tokio::time::advance`:
  each transition in section 1, `later` only lengthens, a batch is all or none,
  normalize is total (min, max, non-finite, absent section). No real sleeps, no
  sleep added to production code.
- Race test, daemon level: arm an announcement, advance to the exact deadline
  and send `nl cancel` in the same tick, many times (1000 iterations, both
  orders of polling with `tokio::join!` and `yield_now`): exactly one terminal
  state each time, and the plan registry and journal agree with it (acted means
  one journal record; cancelled means none).
- Go rule: go from the owner acts; go from a foreign `unknown` or `djc`
  connection is `ACK [4@0]` and the countdown still fires at the deadline; go
  from a declared `dj-gui` acts and is journaled with its kind.
- Cross-connection: an announcement made on owner A is cancelled from owner B;
  an `idle announce` on B wakes on create and on settle.
- Stale: a removal of row 3 announced, the queue reordered, the deadline acts:
  `stale`, the queue unchanged, no neighbour removed.
- Restart: a graceful stop with a live announcement records `cancelled by
  daemon` and nothing acts after start.
- Handler tests skip without a player
  (`let Some((h, _)) = handler_with_null_player() else { return };`).
- Golden tests: the `hypodj.announce.v1` objects above, every exit code.
- Egress: `egress_guard.rs` unchanged and green; a test that an announced act
  whose path is off is `refused` and makes no connection.
- Live proof (`scripts/announce-live-proof`, phase 2): a daemon with
  `HYPODJ_AUDIO=null`, MPRIS off, `[store].enable = false`, a throwaway
  Navidrome on 127.0.0.1, inside a loopback-only network namespace as
  `scripts/egress-live-proof` does. For each surface, driven by its existing
  scripted path (`djc` argv, dj-gui and hypodj-app pump), the same three runs
  with the same outcomes: let it act; cancel it from ANOTHER surface; go now.
  Assert on `nl status`, the queue and the journal, not on screenshots.

## 11. Migration

Delete the legacy path with the new one; no parallel old and new behaviour.

| where | today | becomes |
| --- | --- | --- |
| `handler.rs` `PendingNl`, `nl_pending`, `NL_TOKEN_TTL`, `prune_expired_nl`, `nl_confirm`, `nl_cancel` | token store, owner-scoped confirm | the desk; `nl go` / `nl cancel` / `nl later` / `nl status` |
| `acquire.rs` `HeldStation`, `HeldLibrary`, `HELD_TTL`, `take`, `take_library`, `cancel` | separate held-verb maps | payload kinds in the desk; `on_translate` returns the payload, not a reply |
| `mpd.rs` `NlCmd::Confirm` / `Cancel`, `parse_nl` | two keyword forms | `Cancel`, `Go`, `Later`, `Status` (+ `Confirm` as a one-release alias of `Go`); `plan announce` in `parse_plan` |
| `hypodj-client/src/nl.rs` token/echo/confirm helpers | confirm handshake | `hypodj_client::announce` |
| `hypodj-client/src/spoken.rs` `CONFIRM_LINE`, `plan_echo`, `confirm_question` | "confirm? [y/N]" | countdown and terminal lines |
| `hypodj-client/src/route.rs` `ClearConfirm`, remove confirm | client y/N | announce |
| `hypodj-cli/src/lib.rs` `read_answer`, `confirm`, NL and Claude Code handshakes, help text | y/N on stdin | announce, `--wait`, `go`, `cancel`, `status <id>`, `pending`, exit table |
| `hypodj-tui` `Mode::Confirm`, `Intent::ConfirmArm` / `ConfirmCancel`, `key_confirm` | popup, y/n/Esc | announcement strip, Esc cancel, Enter go |
| `hypodj-app/src/worker.rs` `Msg::Confirm`, `ConfirmCommand`, `Req::Confirm` | one pending plan, newer cancels older | announcements from the feed; a newer one no longer cancels the older |
| `hypodj-gtk` ui, `hypodj-qt` `confirmPlan` / `confirmCommand` | confirm dialog | announcement row with Cancel and Go now |
| `hypodj-style` echo row "confirm? [y/N]" | prompt row | countdown row |
| `hypodj-core/src/echo.rs`, `nl.rs` doc comments | "confirmation prompt" | "announcement" |
| `hypodj-search` | rows "confirmed by a human" in a terminal | rows announce like any other request |
| `README.md`, `CLAUDE.md`, `docs/gui/qt.md`, `docs/design/acquire.md` 3.3 | echo-before-arm, `nl confirm` | announce-then-act (phase 2, with the behaviour) |
| `docs/product/stance-2026-10-06.md` rule 2, `egui-entry-gate-2026-10-06.md` checklist | echo before arm | announce then act (phase 1 adds a superseded note only) |
| `scripts/release-cut` "echo before arm" | dry run by default | unchanged: a release is not playback and stays a hard gate |
| `docs/usability/runs/**` snapshots | historical captures | unchanged (history) |

`egress` and `service` keep their echo and `--yes` (section 2).

## 12. Decisions

Given by the lead on 2026-12-09 and not objected to by Guilherme; they bind
until his no.

- Q1 station add from a pasted URL: announces, 10 s (section 2).
- Q2 NAS trash remove and restore: announce, 15 s (section 2).
- Q3 go from another connection: NO. Go counts only from the announcing
  connection or a listening surface (dj-gui, djg, djq), declared with
  `hypodj_client <kind>`, a convention and not a security boundary. A refused
  go changes nothing and says why (`ACK [4@0]`); every early go is journaled
  with who asked. Cancel and lengthen stay open to any connection (section 5).
- Q4 dj-mcp writes: announce, under the same contract (section 2.1).
- Q5 lengths: 5 / 5 / 5 / 10 / 15 s, minimum 3 s, maximum 300 s (section 3).
- Q6 voice: text only; the voice deck does not speak announcements.
