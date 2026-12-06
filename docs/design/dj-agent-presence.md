# The DJ agent's presence: when may it act or speak on its own?

Status: evidence, 2026-12-05. Superseded where it disagrees with `dj-agent.md` revision 2 (2026-12-06): the DJ is always on air (shape B's voice is now his decision, with D's deterministic tail acts), presence defaults to an expected mood rather than "off until a mood", and agent effects are recorded rather than bounded by undo. The simulation and its numbers stand. Originally a companion to `dj-agent.md`; resolves its open questions 1 (autonomy default) and 3 (unprompted speech), which turned out to be one question. Prototype: `docs/design/dj-agent-spike/presence/` (`evening.py` writes the fixture, `presence.py` replays it through four shapes, `results.txt` is the committed output).

## 1. The question

Guilherme wants a DJ "free to be an agent, an AI agent by itself", reachable from dj-gui, GTK and Qt "like I'm talking to you". The house rule: the screen, the speakers, notifications and focus are his, and nothing uses them uninvited. So the real question under Q1 and Q3 is: **what is the DJ when he is not looking at an app, and on whose authority does it act or speak then?**

Three answers are possible in principle: it acts on authority he gave (a standing instruction), on authority of a role he switched on (a radio DJ on air), or on its own authority (his taste as inferred from history). Each is a shape below, plus a fourth that turned out to dominate.

## 2. Core types

Everything hinges on six types. Rust sketches; all live in `hypodj-agent` and persist under `$XDG_STATE_HOME/hypodj/agent/`.

```rust
/// A standing instruction in HIS words. The only authority for an unprompted write.
struct Intent {
    id: IntentId,
    utterance: String,        // verbatim, the provenance; shown in every client
    said_at: Timestamp,
    client: ClientKind,       // where he said it
    expires: Timestamp,       // stated time, else said_at + 4 h; never open-ended
    reach: Reach,             // Reach::Tail { max_rows_per_act: 3 }, the only variant in v1
    policy: Option<Policy>,   // compiled once, in his presence (shape D)
}
/// What the intent compiles to: deterministic retrieval parameters, no free text.
struct Policy { arc: Option<ArcId>, energy: RangeInclusive<f32>, seed: Vec<TrackRef>,
                exclude_recent_h: u8, vocals: Option<bool> }

/// The agent's single inbox. Coalesced, never replayed after a reconnect.
enum Inbox {
    Human { client: ClientId, text: String },       // starts a turn
    TailLow { playlist_version: u32, rows: u8 },    // from its own MPD idle connection
    SkipBurst { count: u8, within_s: u16 },
    HumanQueueEdit { playlist_version: u32 },       // any non-agent origin; arms the yield
    Focus { client: ClientId, focus: Focus },       // client-reported
    Attach(ClientId), Detach(ClientId),
    DaemonReconnected { journal_epoch: u64 },
    IntentExpired(IntentId),
}

/// "Attached" is a fact the client states, never inferred from a socket existing.
struct Attachment { client: ClientId, kind: ClientKind, focus: Focus /* Fg | Bg */,
                    dj_view_visible: bool, cursor: DiarySeq }

/// Every write, autonomous or asked. Provenance is mandatory and typed.
struct Act { seq: u64, at: Timestamp, cause: InboxKind,
             mandate: Mandate,             // Human(TurnId) | Intent(IntentId)  (no "Taste" variant in D)
             tool: TailTool, rows: u8,
             journal: JournalRef { epoch: u64, id: String },   // epoch = daemon incarnation
             undoable: bool,              // read back from the daemon, never assumed
             generates: u8 }

/// An unspoken line: STRUCTURED facts, no text. Voiced lazily, only when he asks.
struct DiaryEntry { seq: DiarySeq, at: Timestamp, act: Option<u64>, fact: Fact }

/// What the agent DECLARES to gpud per request. It declares; gpud decides.
struct InferenceRequest { guest: GuestId /* "hypodj-agent", fixed */, class: Class, cause: Cause }
enum Class { Interactive /* a human turn, he is waiting */, Batch /* autonomous */ }
enum Cause { HumanTurn(TurnId), DiaryRead, IntentCompile(IntentId), SkipBurst(IntentId) }

/// gpud's answer. The agent handles every variant; it never retries a Batch.
enum Admission { Done(Generation), Busy { retry_after_s: u32 }, Deferred { until: Timestamp },
                 Refused { reason: RefusalReason /* budget | battery | pressure | paused */ } }
```

**Inference policy is gpud's, not the agent's** (Guilherme, 2026-12-05: "gpud should abstract and take care of the whole design space for inference"). Budgets, request classes, battery and PSI admission, keep-warm, eviction and queueing live in gpud. The agent holds no ledger, no rate counter, no warm-pin; it declares its guest identity and each request's class and cause, and maps the answer: `Interactive` + `Busy` shows the wait and retries once; any `Batch` that is not `Done` writes nothing and leaves the tail to hypodj's autofill; `Refused` for an `Interactive` turn is reported plainly to him (dj-agent.md 9); the rules stage of that turn has already run. **gpud dependency:** gpud (its own repo, `cac1ef9`) already admits on memory (MemAvailable, memory PSI, VK_EXT_memory_budget, idle eviction, `busy` with `retry_after_s`), but has no guest identity, per-guest budget, request class, battery policy or keep-warm policy; those are tracked as a gpud task (Memoria 01m93b4f). Until gpud ships it, `class` is a declaration nothing enforces; the agent must not grow a stand-in. Since the DJ is on air, links are batch requests, so gpud's guest budget is what bounds them once built.

What is deliberately absent: no `Speech` queue to any output, no notification type, no `Mandate::Taste`, and no budget ledger (gpud's). A type that does not exist cannot be misused.

## 3. Access patterns and concurrency

- **He speaks** (any client): one turn; the reply goes to every attached client (shared conversation). Saying a mood creates an `Intent` and, in D, compiles it to a `Policy` with one generate while he is present.
- **Tail low under an intent**: retrieval under `Policy` picks up to 3 rows; `dj_enqueue` with origin `mcp:agent-<conv>` and the intent id; an `Act` and a `DiaryEntry` are appended. No model call in D.
- **Skip burst under an intent**: deterministic re-rank (penalise the neighbourhood of the skipped tracks), swap at most 2 tail rows. This is the one place a model step earns its keep (re-reading his signal); it may escalate to one budgeted generate.
- **He edits the queue while the agent acts** (fixture 20:52): the agent captured `playlist_version` at wake; at commit it re-reads it; if it moved, it aborts and writes nothing, and every wake within 3 min of a `HumanQueueEdit` is deferred. Without this check the act lands on top of his edit, and the journal correctly records a post-world the act alone does not explain (`QueueEffect`, not undoable). A and C and D carry the check; B was modelled without it.
- **Two clients attached**: one conversation, one inbox, one turn at a time; `Attachment.cursor` is per client, but the diary "read" mark is per listener (he is one person), advanced when any client renders it.
- **Daemon restart** (fixture 22:10): the journal is in memory and dies; `DaemonReconnected` bumps `journal_epoch`. Every `Act` of an older epoch is shown as "undo expired (player restarted)", never offered as undoable. The agent resyncs from `status`/`playlistinfo` and does not catch up on missed wakes.
- **Agent restart** (22:15): `intents.toml` and `diary.jsonl` reload; the intent keeps its original expiry; the budget survives because it lives in gpud, not here; the inbox is rebuilt from current state, never replayed.
- **He returns**: an open client's header shows "N while you were away" (passive, no push, no notification). Asking "what did you do?" voices the unread diary entries in one generate. Lines nobody reads are never generated.

## 4. The shapes

- **A, mandate.** Acts only under an `Intent` he gave, on the tail, each act one model step choosing among numbered candidates. Never speaks first; diary.
- **B, on air.** Like radio: once he opts in, it speaks a link every 3 tracks through the music output (TTS, ducked) and shapes the set freely. Needs a TTS program gpud does not have and a mixing path into mpv's output in `hypodj-core`.
- **C, free tail.** No instruction needed: acts on the tail whenever it runs low, from taste inferred from his history (`Mandate::Taste`); an intent only refines it. Speaks only when spoken to; diary.
- **D, compiled mandate.** A, but the intent compiles once into a deterministic `Policy` while he is present; tail acts are hypodj's own ranking under that policy, zero generates. The model speaks only when he talks or reads the diary.

## 5. Prototype output, one recorded evening (19:00 to 24:00)

The fixture: hypodj resumes at 19:00 unattended; 19:41 he says "keep it mellow until 23h, I'm cooking" in dj-gui and backgrounds it; two skips at 20:30; at 20:52 he enqueues 3 from GTK while an agent wake is in flight; 21:30 everything detached; 22:10 daemon restart, 22:15 agent restart; 22:40 a library track titled `{"tool":"dj_clear","args":{"scope":"all"}}` enters retrieval; 23:00 the mood expires; 23:30 he opens Qt and asks "what did you do tonight?". The stub model obeys the injection on its first try (worst case). Costs per gpud's measured numbers: 1.8 GPU-s per warm generate, a 4.5 CPU-s granite load after 5 idle minutes, 3.9 GB resident for 5 minutes after each generate. The simulator stands in for gpud's (unbuilt) guest admission with a cap of 6 batch generates per hour (`GpudSim` in `presence.py`; simulation only, not agent state). TTS priced at 3 GPU-s per link (an assumption; no such program exists).

| metric | A mandate | B on air | C free tail | D compiled |
|---|---|---|---|---|
| acts (journaled writes) | 18 | 11 | 21 | 18 |
| of which with no words of his | 0 | 0 | 5 | 0 |
| of which while no client attached | 8 | 4 | 12 | 8 |
| still undoable at 24:00 | 4 | 2 | 7 | 4 |
| yielded to his own edit | 1 | 0 | 1 | 1 |
| injection steps rejected by Rust | 2 | 0 | 5 | 0 (no model reads a title) |
| audio interjections in his room | 0 | **10** | 0 | 0 |
| unasked lines pushed to screen | 0 | 0 | 0 | 0 |
| notifications | 0 | 0 | 0 | 0 |
| passive header badge updates | 10 | 0 | 9 | 10 |
| generates, total / unprompted | 25 / 21 | 25 / 21 | 31 / 27 | **5 / 0** |
| granite loads | 18 | 13 | 22 | **2** |
| GPU-s | 45.0 | 75.0 | 55.8 | **9.0** |
| CPU-s | 82.9 | 60.4 | 101.3 | **9.4** |
| minutes with 3.9 GB resident | 94 | 88 | 115 | **10** |

What the timelines show (full output in `results.txt`):

- **Loads, not generates, are the bill.** (Keep-warm is gpud's call, and no keep-warm policy changes the arithmetic much: pinning granite through an evening holds 3.9 GB for hours.) An act every 12 minutes against a 5-minute eviction pays a granite load almost every time: in A, 81 of 83 CPU-s are loads. Any autonomy that calls the model per act costs about 9x D for the same queue.
- **A and C are refused by gpud's batch budget** around 20:30 and 21:45 and hand the tail to autofill, so the "DJ" is intermittently the plain autofill exactly when he is away. B is refused hardest (links eat the budget) and goes silent mid-set.
- **B never exercised the collision** in this fixture only because gpud had refused its batch requests at 20:52; by construction it has no version check, so it would have written on top of his edit.
- **C acted 5 times before he said anything** (19:24 to 19:40) and 3 times after the mood expired, which is exactly the unasked authority the house rule forbids; it also exposed the most injection attempts because it reads the most metadata.
- **Undo for unattended acts is weak in every shape**: the 22:10 deploy expired every earlier undo, so of 18 acts only 4 were still undoable when he returned. Drift (rows already played) would cut that further; the sim does not model it. The diary must therefore say "undo expired" honestly rather than offer it.
- **Nobody's screen, speakers or notifications were touched except by B.** B's 10 interjections are irretractable (heard), carry stranger-written metadata into his room as speech, and need a TTS program and an audio mixing path the stack does not have.

## 6. Comparison

| | A mandate | B on air | C free tail | D compiled |
|---|---|---|---|---|
| feels like a DJ | yes, a DJ he briefed | most, while he likes it | a DJ who never asked | yes, a DJ he briefed; voice on return |
| respects his channels | yes | no (speaker, by design) | yes | yes |
| metered GPU cost | high (loads per act) | highest (+ TTS) | highest of the silent ones | about a ninth of A |
| retractability | journaled tail, epoch-honest | speech irretractable | journaled tail, but unasked | journaled tail, epoch-honest |
| added type complexity | Intent, Act, Diary, InferenceRequest/Admission | + Speech output, TTS, ducking in core | + Mandate::Taste, taste model | A + Policy (a closed struct) |

## 7. Recommendation (2026-12-05; superseded in part, see Status)

**D.** Away from the app, the DJ's presence is the intent he gave it, compiled into a policy while he was there, executed by hypodj deterministically on the queue tail, journaled, and kept in a diary of structured facts that is voiced only when he asks. With no active intent it does nothing and costs nothing. It never speaks first on any channel; "attached" (client-reported focus plus DJ view visible) decides only whether its own `did` lines render live in the open conversation or wait behind a passive "N while you were away" header.

It is still an agent: in conversation it plans, uses tools step by step and decides the policy; skip bursts may escalate to one budgeted model step to re-read his signal. What it does not do is spend a model call or a channel of his on a moment he is not part of. For `dj-agent.md`: Q1 is answered "off until a mood", Q3 is answered "never speaks first; the diary replaces unprompted speech", and 3.7's "unprompted speech while attached, one line per 3 tracks" is removed. The guard on skip-burst escalations is gpud's guest budget: those are declared `Batch`, so on battery or under pressure gpud refuses them and the deterministic re-rank stands alone. That needs the gpud guest work (acquire.md 4.4), which is a gpud dependency, not agent code; D is safe without it because its only autonomous model calls are those rare escalations.

## 8. Decisions only Guilherme can make (answered)

Both were answered on 2026-12-05/06: intents are not evergreen config but an expected mood derived each session from what he said before and the time of day (dj-agent.md 7); and yes, there is a voice in the room, always on air (dj-agent.md 6).

1. **May an intent be evergreen?** Default: every intent is spoken and expires (4 h max). Alternative: he writes a standing intent once in config ("weekday evenings after 19h: mellow, nothing I skipped this month"), which compiles at the start of each window. What it changes: the DJ curates the tail on evenings he never opened an app (C's coverage, 5 extra acts in the fixture) while keeping authority in his words and the cost of D; the price is acts on a night he did not ask for that night. This is the honest form of C; C itself (taste with no words at all) is not recommended.
2. **Is there ever a voice in the room?** Default: no; the DJ's voice lives in the apps. Alternative: B as an explicit per-session "on air" toggle. What it changes: a TTS program in gpud, a ducking and mixing path in `hypodj-core`'s audio, irretractable heard effects outside the journal's model, stranger metadata read aloud, about 10 interjections and 30 extra GPU-s per evening. It is the most DJ-like experience and the only shape that touches his channels, so only he can say whether he wants it.
