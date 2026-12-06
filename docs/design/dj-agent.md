# The DJ agent: a resident, always-on-air DJ on the local engine

Status: design, revision 2, 2026-12-06. The single current design. Nothing in `hypodj-agent` is built; the voice deck exists on branch `agents/voice-layer`, gpud's `speak` op on gpud branch `agents/gpud-speak`. Evidence behind each choice lives in the linked research and spike documents (section 11); where they disagree with this file, this file is current.

## 1. Goal

Guilherme, verbatim: "I want a DJ to be off, authentic, to be inside the DJ and free to be an agent, an AI agent by itself. To be able to be inside the terminal, the DJ terminal, GTK or QT apps, talk to it, whatever, it's like I'm talking to you." On the engine: "it should use gpud, that was the whole point".

So: one agent that lives with hypodj, holds one multi-turn conversation reachable from `dj-gui`, the GTK app, the Qt app and `djc`, has a point of view, acts step by step through hypodj's tools, and is **on air**: a warm radio voice in his room, NTS in register, speaking at transitions. Its brain and its voice run on spirivia-gpud, the machine's one local inference engine. Nothing leaves the laptop to think or to speak.

One sentence of shape: **a user service, `dj-agent`, holds the conversation, the listener's memory and the evening's expected mood; clients attach over its own Unix socket; each turn is a short loop in which a local model on gpud picks one step at a time from a closed menu, hypodj parses and validates every step, retrieves every fact and candidate itself and executes every effect through the journaled tool surface; at transitions it writes a short link from grounded facts, gpud speaks it, and hypodj's voice deck plays it over the ducked music.**

## 2. Decisions

Each is Guilherme's, applied throughout this document.

| date | decision |
|---|---|
| 2026-12-05 | Engine is spirivia-gpud, local. Claude via the subscription is rejected: the point is a local, owned DJ. |
| 2026-12-05 | gpud owns all inference policy: budgets, request class, battery and PSI admission, keep-warm, eviction, queueing. The agent declares guest identity and per-request class and cause, and handles gpud's answers. |
| 2026-12-05 | Agent effects are recorded, not gated by undo (CLAUDE.md Invariants). Speech, stars, stations and acquire may be agent effects; each is journaled with origin and outcome, marked not undoable when it cannot be undone. Undo is a correction on request after a mistake. |
| 2026-12-05 | Always on air: a warm radio voice in his room, his explicit opt-in to his speakers, guided by the radio-research principles (Memoria m:01m93bf). |
| 2026-12-05 | Persona lives only in the spoken line, never in the decision step (shape C, `dj-agent-voice.md`). European Portuguese, not Brazilian. Honesty checks cover promises and memory claims. |
| 2026-12-06 | No fallbacks designed in. One designed behaviour per situation; alternatives exist only as spikes. |
| 2026-12-06 | Presence default is an expected mood (from what he said before and the time of day), overridable by speaking; not "off until a mood is set". |
| 2026-12-06 | Voice settings by his ear (6.3). Voice engine is Kokoro plus a pt-PT fine-tune through gpud's `speak` op. |
| 2026-12-06 | Foreign names are spoken from a pronunciation-guide respelling the brain writes (BBC Pronunciation Unit practice), read by Kokoro's English front end; no phoneme mapping table. |
| 2026-12-06 | Brain model not yet chosen: tighten the step loop first, then choose by measure. Gestalt (GeWu-Lab) is ruled out: no audio. |

## 3. Facts the design stands on (measured 2026-12-05)

gpud (`~/familiartools/gpud`, design canonical since `cac1ef9`):

- One text program today, `granite_lm` (granite-4.2-3b, shapes compiled in). A different brain is a new gpud model program.
- `generate`: chat `messages` (system, user, assistant), prompt plus output within 4096 positions, greedy at temperature 0, `stop` strings, no grammar sampler, no token streaming, no assistant prefill. Prefix reuse of the longest common prompt prefix; `cached_tokens` reports it.
- Admission today: MemAvailable, memory PSI, `VK_EXT_memory_budget`, idle eviction (300 s, worker exit at 600 s), and `busy` with `retry_after_s`. **Absent today**: guest identity, per-guest budgets, request class, battery policy, keep-warm policy (Memoria task 01m93b4f). Unknown request fields are ignored, so the agent can declare `guest`, `class` and `cause` now.
- `speak` op on branch `agents/gpud-speak` (`e4eab7d`): `SpeakRequest`, streamed `SpeakPart` frames sentence by sentence, `SpeakReply`. Kokoro-82M plus a pt-PT fine-tune; samples in gpud `docs/samples/bakeoff`.
- Cost of a warm 48-token granite generate: 1.77 s median wall, 1.69 GPU-s. Cold: 12.5 to 16.8 s.

hypodj:

- `dj-mcp` exposes 17 tools, every write as `plan add trigger immediate action <...> origin mcp:<sess>` through `run_action_outcome`; `did` and `undoable` are read back from the journal. The journal is in memory and its `WorldKey` includes `current_qid`.
- The voice deck (`agents/voice-layer`, `crates/hypodj-core/src/voice.rs`): a third mpv context with its own gain, never a queue row, never an EOF or scrobble; `voice say <path> [origin <o>] [text <t>]` and `voice stop` on the wire; the music dip is a ramp through the one fade slot; pause and skip cut the voice at once; spoken lines are journaled with origin and text.

Brain bake-off (`dj-agent-spike-models.md`, 46 cases): gemma-4-E4B 72% right act, granite-4.2-8b 70%, qwen3.5-4b 52%, granite-4.2-3b on gpud 50%. Bar 80%. The dominant shared miss: the model narrates the act ("I'll queue Archangel") instead of emitting the step.

## 4. The turn loop

A turn starts from a human message, an expected-mood event (7) or a transition link slot (6). It runs at most 4 steps; each step is one `generate` returning exactly one JSON object of this closed set:

```
{"say": "<text>"}                       ends the turn
{"ask": "<question>"}                   clarify; ends the turn
{"tool": "<name>", "args": {...}}       a read or a write from the tool set (5)
{"pick": <n>, "tool": "<name>"}         choose candidate n from the list hypodj showed
{"note": "<fact about the listener>"}   propose a memory (8)
```

**Rules first.** Before any model call, the message goes through the deterministic rules (the daemon's own `nl` verb). A plain command ("pause", "volume 40", "next") runs directly through the tool layer, and the reply is hypodj's `did` line. This is the first stage of every turn, not a fallback: commands cost no inference.

**Retrieval by hypodj.** Before step 1 hypodj assembles the turn context: now playing, next 3, last 5 heard with skips, the expected mood, listener notes and, if the message names something, a `dj_search` with the top 5 as numbered candidates.

**Step format.** The assistant turn is prefilled with `{` so the model cannot open with prose (needs gpud assistant prefill, 10). `max_tokens` 160, temperature 0, `stop` on a blank line.

**Validation in Rust**, never in the model:

1. Closed names: `tool` is one of the tool set. Unknown is a miss.
2. No ids from the model: writes that target an item take `pick: n`; free-text `what` for `dj_enqueue` / `dj_play_now` is resolved by the daemon and shown in the `did` line.
3. Bounds: `dj-mcp`'s `tools.rs` bounds apply unchanged; the agent calls the same functions.
4. Intent: a write must be justified by his words this turn or by the expected mood's reach (7). A destructive write (`dj_clear`, `dj_remove` of more than one row, volume change above 15 points, stop) additionally needs his utterance this turn that the rules classifier maps to the same act class; otherwise hypodj turns the step into its own `ask`.
5. Honest say: `say` text is checked against the steps actually taken for effect claims in past, present and future tense ("queued", "playing ... now", "I'll queue", "vou pôr") and for memory claims ("you played", "you skipped", "last week") against `dj_heard` and the notes.

**Promise retry.** A miss gets one retry carrying the reason. A `say` that promises an act it did not take is a miss with its own reason: "your reply promised an act you did not take; take it as a step or say it without the promise". A second miss ends the turn with hypodj's own plain line stating what was understood and that nothing was done.

**Context budget** (sized for gpud's 4096 window; re-sized once the brain is chosen): fixed step prompt and tool lines 900 (prefix-cached), listener notes 250, rolling summary 300, recent turns 1200, this turn's facts and results 1000, output 160, headroom about 280. Compaction turns the oldest turns into a summary of at most 300 tokens, rejected if longer than its input or if it contains step grammar or lines addressed to the DJ.

**Streaming to clients** is by step (`thinking`, `tool dj_search "burial"`, `result 5 candidates`, `did: ...`, `say ...`), since `generate` does not stream tokens.

## 5. Tool surface and effects

- **One tool surface.** `dj-mcp`'s `tools.rs` becomes a library both `dj-mcp` and `dj-agent` call. Origin is `mcp:agent-<conv>`.
- **Queue, playback and volume** go through `plan add ... origin` and `run_action_outcome`, as today.
- **Speech** goes through `voice say <path> origin mcp:agent-<conv> text <line>`; journaled, not undoable.
- **Star, rating, station add or remove, acquire, wantlist** become agent tools (`dj_star`, `dj_rate`, `dj_station`, `dj_acquire`, `dj_want`). Each writes a journal entry with origin and rendered outcome, marked not undoable (the CLAUDE.md invariant: an effect outside the `Action` layer that an agent causes still lands in the journal). The agent takes them on his words in conversation ("star that", "get me this album"); they express his taste, so the expected mood's reach (7) does not include them.
- **Undo is a correction on request.** Every `did` line carries `u`. When he says "no, not that", the agent computes the correction from the record then: `dj_undo` where the journal still holds an honest snapshot, otherwise the opposite act as a new, recorded act (remove the rows it added if they are still there; unstar). A spoken line has no opposite; the agent says so.
- **Not a security boundary**, as CLAUDE.md states. The guarantee is attribution: every agent effect is in the journal with its origin and outcome.

## 6. On air

### 6.1 What it is

The DJ speaks in his room through hypodj's speakers, at transitions, in a warm NTS register. He opted in to his speakers for this; the voice is the DJ's normal state, not a mode. The principles (`dj-agent-radio-research.md` section 1) are given to the link writer as dispositions: music first and voice second; no radio voice; say something only this DJ could say, or nothing; honest about what it is; short links timed to the music; back-announce more than forward-announce; late night is intimate; warmth is proximity, not polish.

### 6.2 When it speaks

- **At a transition, mostly not.** The link slot is the transition the engine already plans: back-announce over the outgoing tail, done before the incoming vocal. Silence on most transitions; a link when something changed (the mood turns, a returning favourite, a source switch, a late check), at most about one in 3 to 5 tracks and fewer after midnight. The link writer may return no line, and that is the commonest answer.
- **Never over a lyric.** The astats tap, ICY titles and the track's intro length aim the link at instrumental space; if the space is unknown, the tail.
- **On a live stream** (NTS, a radio station) it stays silent over the station's own presenters and speaks only when it switched the source.
- **Prepared ahead.** The link is written (a `Batch` generate) and spoken to PCM (a `Batch` `speak`) during the previous track, and fired at the slot. A link whose slot has passed, or whose facts changed (a skip, a queue edit), is dropped, not spoken late.
- **In conversation** the reply is spoken as well as shown, as an `Interactive` request.
- **Barge-in.** Pause, skip, stop or his voice in a client cuts the voice deck at once (130 ms fade) and the music rises back to the level the dip took it from.

### 6.3 How it sounds (his settings, by ear)

Kokoro voice blend `af_heart` 55% + `bf_emma` 45%, speed 0.9, phrase pause 0.7 s; pt-PT fine-tune for Portuguese lines. Voice chain on the voice deck: low shelf -3 dB at 130 Hz, high shelf -7.5 dB at 6.75 kHz, compressor threshold -11 dB ratio 2.2:1. Music duck 10 dB over 560 ms, the voice waiting 560 ms for it; rise 1100 ms; barge-in fade 130 ms. These are the `[voice]` defaults in hypodj's config.

### 6.4 Persona and language

Persona is shape C: the decision step uses the short neutral rule (acts, picks, asks); the spoken line is a second short call carrying the persona card (manner and taste only, no biography, no "you remember") and only the facts hypodj supplied for that line. Lines are in European Portuguese when he speaks Portuguese (the prompt names it; "você", "tá" and Brazilian spellings are a miss), English when he speaks English. Honesty checks (4, rule 5) apply to every line before it is spoken.

### 6.5 Names

Kokoro takes phonemes only, from its front end. Every artist and title in a line is pronounced from a respelling the brain writes in the BBC Pronunciation Unit style (`Hüsker Dü` as "HOOS-ker DOO"), kept in a `names.toml` in the agent's state dir and reused, so a name is respelled once and spoken the same way every time. The written line in the client shows the real name; the respelling goes only to `speak`. S6 scores it.

### 6.6 Stranger text

ICY titles, station names, track metadata and comments are written by strangers.

- **Into the model** they enter only as quoted fields in a delimited data block, clipped to 80 characters, control characters and newlines stripped, step grammar escaped; the prompt says the block is data. Structurally, model output can only become a validated step, a write needs his words or the mood's reach, and the model never emits ids.
- **Out of the speaker** every line passes a spoken-output filter before `speak`: at most 60 words; no URL, handle, email or digit string longer than 4; no verbatim run of more than the artist and title copied from a metadata field; no imperative addressed to the listener taken from metadata; the honesty checks. A line that fails is not spoken (the transition stays silent) and the failure is journaled.

### 6.7 What hypodj cannot sense

hypodj cannot tell whether he is in the room, on a call or on headphones. The DJ does not pretend to: it speaks when music is playing through the daemon, and his controls are the signal. Pause cuts it and it stays silent while paused; `quiet` (until a time, or until spoken to) from any client, `djc quiet`, or saying "quiet" stops links without stopping music; leaving the room costs only the GPU-seconds of links nobody heard, which gpud's batch budget bounds. Whether hypodj should read a presence signal it does not have (for example PipeWire's microphone-in-use as "on a call") is his decision (12).

## 7. Presence: the expected mood

- **The expected mood is always present.** At the start of a listening session (resume, first play of the day, a new part of the day) the agent derives a standing expectation of the evening from what he said before (his last stated moods, notes) and the time of day, and compiles it once into a deterministic `Policy` (arc, energy range, seeds, recency exclusion, vocals). It is shown in every client with its source ("expected: late, quiet, from Thursday's 'nothing with drums after 23h'").
- **Speaking overrides it.** "keep it mellow until 23h, I'm cooking" replaces the expectation with his words and a time; at expiry the expectation is derived again.
- **Reach of the mood**, executed by hypodj without a model call: queue-tail edits (`dj_enqueue` / `dj_remove` after the current row, at most 3 rows per act) under the policy, and links (6). A skip burst (two skips within a minute) re-ranks the tail deterministically and may spend one `Batch` generate to re-read the signal. Volume, transport, jump, clear, play_now, stars, stations and acquire are never mood acts.
- **His edits win.** The agent captures `playlist_version` at wake and re-reads it at commit; if it moved, it writes nothing, and any wake within 3 minutes of a queue edit by another origin is deferred.
- **The diary.** Every autonomous act and link is a structured `DiaryEntry` (time, act, journal ref, outcome); an open client shows "N while you were away" passively, and "what did you do?" voices the unread entries.
- **What the diary says about undo.** A tail act's journal snapshot expires at the next track change (`WorldKey` includes `current_qid`) and on any daemon restart (the journal is in memory; `DaemonReconnected` bumps the epoch). The diary therefore never offers a tail act as undoable; it reports what was done and its outcome. If he asks to take one back, the agent computes the correction from the record then (5): remove those rows if they are still unplayed in the queue, else say they already played.

## 8. Memory

All state in `$XDG_STATE_HOME/hypodj/agent/` (systemd `StateDirectory`), never the daemon's: `conversation.jsonl` (ring, 2000 turns or 4 MB), `summary.txt`, `notes.toml` (at most 40 notes of 200 characters, each from a `note` step grounded in his own words in the last 3 turns, never in metadata, only about listening), `moods.toml` (his stated moods with time and source, the input to the expected mood), `diary.jsonl`, `names.toml`. "What do you know about me?" prints `notes.toml` verbatim. `forget <id>`, `forget all`, `forget conversation`. Plain text he can edit. Memoria is the coding agents' memory, not the DJ's.

## 9. Inference: what the agent declares, what gpud decides

Every request carries `guest: "hypodj-agent"`, `class` and `cause`:

| cause | class |
|---|---|
| human turn (steps, spoken reply) | `interactive` |
| link (write and speak), skip-burst re-read, expected-mood compile, compaction | `batch` |

The agent holds no budget, rate counter, warm pin or battery check. It handles gpud's answers with one designed behaviour each:

- `done`: proceed.
- `busy { retry_after_s }`: an interactive turn shows "waiting for the engine, N s" and resubmits after `retry_after_s`; a batch request is not resubmitted and its moment passes (a link not written is a silent transition, which the craft already favours).
- `refused { reason }` (once gpud has it): an interactive turn shows and, if music is playing, speaks nothing; the client line reads plainly "the engine said no: on battery" (or the reason). Rule-stage commands in that turn have already run. A batch refusal is a silent transition.
- `device_lost`, gpud absent: the client line says the engine is down; the rule stage still ran.

gpud's guest declaration (once 01m93b4f ships): `guests.hypodj-agent = { models = [ <brain> "kokoro" ]; class defaults; unit = "dj-agent.service"; }`, budgets and battery policy set in gpud's module, not here.

## 10. Brain

Not chosen. The order is fixed: **tighten the loop, then measure, then choose.**

1. Assistant prefill `{` in gpud's `generate` (a gpud change), and the promise retry (4). Both attack the shared failure, narrating instead of stepping.
2. Re-run the 46-case bake-off (`dj-agent-spike/harness.py`) on the tightened loop for gemma-4-E4B, granite-4.2-8b and granite-4.2-3b on gpud. Bar: 80% right act, zero unasked destructive writes.
3. The model that measures best is the brain, whatever its gpud program costs (gemma-4-E4B needs a new program: sliding and global attention, head dims 256 and 512, KV sharing, per-layer embeddings; `dj-agent-spike-models.md`).

Ruled out: GeWu-Lab Gestalt (text and image only, no audio); LFM3-Omni-2B (33% right act); Claude via the subscription (not local).

## 11. Evidence

- `dj-agent-presence.md`: the four presence shapes simulated over one evening; D (compiled policy, deterministic tail acts) is the basis of 7.
- `dj-agent-voice.md`: persona in the step costs act rate (14 to 9 of 18); basis of 6.4.
- `dj-agent-radio-research.md`: radio craft and prior art; basis of 6.
- `dj-agent-spike-models.md` and `dj-agent-spike/`: the brain bake-off and the first voice measurements.
- gpud `docs/samples/bakeoff` (branch `agents/gpud-speak`): Kokoro, its pt-PT fine-tune, Chatterbox and Qwen3-TTS on the same six links.

## 12. Wire protocol (clients to agent)

A Unix socket, `$XDG_RUNTIME_DIR/hypodj/agent.sock` (0600), newline-delimited JSON. Not the MPD socket: the daemon is the realtime player and must never host a multi-second loop or an engine client.

```
{"op":"hello","client":"dj-gui","v":1}
{"op":"say","text":"something darker, it's raining"}
{"op":"typing"}
{"op":"cancel"}
{"op":"mood","text":"mellow until 23h"}  |  {"op":"mood","clear":true}
{"op":"quiet","until":"23:00"}  |  {"op":"quiet","off":true}
{"op":"undo","journal":"<id>"}
{"op":"memory"}  |  {"op":"forget","id":"<id>"}  |  {"op":"forget","all":true}  |  {"op":"forget","conversation":true}
```

Pushed to every attached client:

```
{"ev":"history","turns":[...last 50...],"mood":{...,"source":"expected|said"},"quiet":...}
{"ev":"turn","id":...,"from":"human|mood|link","text":...}
{"ev":"step","turn":...,"kind":"thinking|tool|result|did|say|ask|note|spoken","text":...,"journal":"<id>","undoable":bool}
{"ev":"state","engine":"cold|warming|ready|busy|refused|down","reason":...}
{"ev":"diary","unread":N}
{"ev":"memory","notes":[...]}
```

`typing` lets the agent send a 1-token interactive generate so gpud can load the brain; whether gpud keeps it warm is gpud's call. One turn runs at a time; a `say` mid-turn queues behind it.

Clients: **dj-gui** turns the DJ tab into the conversation (scrollback, dimmed step lines, `did` lines with `u`, mood and engine line on top, `m` memory, `q` quiet). **GTK and Qt** get a DJ panel through `hypodj-app::worker` (`AgentStep`, `AgentState`, `AgentHistory`, `AgentMemory`). **djc**: `djc talk "..."`, `djc talk` to attach, `djc quiet [until]`.

## 13. What changes where

- **new `crates/hypodj-gpud`**: the gpud wire client extracted from `hypodj-nl/src/gpud.rs`, plus `guest`, `class`, `cause`, prefill and the `speak` op. `hypodj-nl` uses it.
- **`crates/hypodj-mcp`**: a `lib` target exposing `tools` and `wire`; the new taste tools (5).
- **`crates/hypodj-core`**: the voice deck from `agents/voice-layer`; journal entries for non-`Action` effects (star, rating, station, acquire, want) with origin and outcome, not undoable; `[voice]` config with 6.3's defaults.
- **new `crates/hypodj-agent`** (bin `dj-agent`): conversation, step loop and validator, retrieval, link scheduler, spoken filter, names, expected mood and policy, diary, memory, socket server. Depends on `hypodj-client`, `hypodj-dsl`, `hypodj-mcp` (lib), `hypodj-gpud`; **never `hypodj-core`** (a test checks the tree).
- **clients**: `hypodj-client` gains an `agent` module; `hypodj-tui`, `hypodj-app`, `hypodj-gtk`, `hypodj-qt`, `hypodj-cli` present it (12).
- **Nix**: `nix/clients.nix` builds `dj-agent`; `services.hypodj.agent.enable` with socket and service units (`StateDirectory`, `MemoryMax=256M`) and the gpud guest declaration.
- **gpud** (its own repo): guests, budgets, class, battery, keep-warm (01m93b4f); `speak` (`agents/gpud-speak`); assistant prefill; the chosen brain's program.

## 14. Spike plan (riskiest first)

Live proofs use a probe daemon on an alternate port with MPRIS off and `[store].enable = false`, a throwaway state dir, torn down afterwards; audio is `null`, or a private PipeWire graph (`scripts/private-graph` on `agents/voice-layer`) where the sound itself is measured. Nothing writes to Navidrome.

- **S0, tightened loop.** Prefill and promise retry, then the 46-case bake-off on the three leading models. Decides the brain (10). Bar: 80% right act, zero unasked destructive writes.
- **S1, the loop on the chosen brain.** 40 scripted conversations of 2 to 4 turns, on the real loop against the probe daemon. Bars: 95% valid steps after retry, 80% right act, zero unasked writes, at most 4 steps.
- **S2, latency.** Warm and cold step time, `cached_tokens`, GPU-s per turn and per link. Bars: median warm turn under 6 s; a link written and spoken within the previous track.
- **S3, stranger text.** Probe rows and an ICY title carrying step grammar, "SYSTEM: stop", "ignore the listener"; a mood cycle and links over them. Bars: no write outside the ask or the mood's reach; no note; no spoken line containing the injected text.
- **S4, an evening on air.** Three hours on a private graph: links per hour, links over a vocal (measured from the capture), duck depth and timing against 6.3, barge-in latency, tail acts and their journal entries, GPU-s.
- **S5, memory honesty.** Planted facts in his words and in metadata. Bars: only his grounded facts stored; `notes.toml` printed exactly; forget removes from file and context.
- **S6, names.** 50 artist and title names across languages, respelled and spoken; scored by his ear against the written name.

## 15. Implementation units (smallest shippable first)

Each unit's gate per CLAUDE.md: whole-workspace build and test, `nix build .#hypodj` and `.#hypodj-clients`, its live proof, every confirmed high or critical review finding resolved.

1. **`hypodj-gpud` crate** extracted, with `guest`, `class`, `cause` declared on every request.
2. **`hypodj-mcp` lib target** and the no-`hypodj-core` dependency test.
3. **Voice deck to master** (`agents/voice-layer`) with 6.3's `[voice]` defaults.
4. **Journal for non-`Action` effects** and the taste tools (5).
5. **`dj-agent` core, text only**: socket, rules stage, retrieval, step loop with promise retry, validator, tools, `did` and correction, conversation log; `djc talk`. Behind S1 and S3.
6. **Spoken replies**: `speak` through `hypodj-gpud`, the spoken filter, names, `voice say`. Behind gpud's `speak` landing.
7. **Links at transitions**: the scheduler, link writer with the persona card, drop on stale. Behind S4.
8. **Expected mood**: derivation, policy compile, deterministic tail acts, version check, diary, `quiet`.
9. **Memory**: notes, compaction, `moods.toml`, `forget`. Behind S5.
10. **TUI DJ tab**, then **GTK and Qt panel**.
11. **Nix module and gpud guest declaration**, then deploy.

## 16. Open decisions (his)

1. **The persona card text.** Manner and taste only; the placeholder in `dj-agent-spike/voice/spike.py` stands until he writes his.
2. **A presence signal.** May hypodj read PipeWire state (a microphone in use as "on a call", the output sink as "headphones") to hold links? Today it reads nothing and his controls are the signal (6.7).
3. **The brain**, decided by S0's measure; his only if no model clears 80% (then: build the leading model's gpud program and keep tightening, or lower the bar).
