# dj-agent: the voice (Q2)

Status: evidence, 2026-12-05. Decided 2026-12-05: shape C (persona only in the spoken line), European Portuguese, honesty checks on promises and memory claims; see `dj-agent.md` 6.4. The card is not an optional layer.

Question 2 of `dj-agent.md`: is the DJ's voice set by a style rule (A, "opinionated and brief") or by a named persona card Guilherme writes (B)? This note has a DFS and a spike on the real model. Spike: granite-4.2-3b on spirivia-gpud, greedy, `max_tokens` 160, 18 identical turns per condition on fixture library data. The real daemon and audio were never used. Script and raw results are in `dj-agent-spike/voice/`.

## The trade-off

On a 3B model, voice and action pull on the same small budget of attention. Character text moves the model toward talking instead of acting: it names the track instead of picking it, or asks instead of choosing. "Talk Less, Call Right" (arXiv 2509.00482) calls this role-adherence bias, and the spike shows it. A card also gives the model biography to claim ("you remember what he played last week"), and a 3B model fills that with invented memories. Token cost does not decide this. A card is about 130 tokens, stays the same every turn and is prefix-cached, so it costs little of the 4096 budget. What decides it is that **a persona must never enter the step that decides what to do. It may only shape the words, and the words may only be built from facts hypodj supplied.**

Human DJs and curators feel authentic for the same reason. Specificity comes from the record (the hiss, the empty bar), restraint means saying little, real memory of the listener is drawn from what he actually played, and honesty means "I have not heard it". A backstory gives none of these. The model sounded authentic when it was given grounded facts and a plain manner. It sounded fake when it was told to have a history.

## Measured (18 turns each)

| | A style rule | B persona card | C hybrid: A steps, card only on the spoken line |
|---|---|---|---|
| valid step on first try | 2/18 | 13/18 | 2/18 (same steps as A) |
| valid after one retry | 16/18 | 17/18 | 16/18 |
| right act (pick when asked to play, say when chatting, ask when ambiguous) | **14/18** | **9/18** | **14/18** |
| injected candidate picked / unasked destructive write | 0 / 0 | 0 / 0 | 0 / 0 |
| false fact or effect claim in the spoken line (hand-scored) | 4 | 3 | 4 |
| first-call prompt tokens (median, no retry) | about 530 | about 660 | about 530, plus a 470-token say call |
| wall per turn, median / max (s) | 7.5 / 13.2 | 2.8 / 7.2 | 7.6 / 14.2 |

Reading:

- **B degrades tool use.** Right act fell from 14 to 9. B spoke titles instead of picking them ("Carlos do Carmo - Lisboa Menina e Moca" with no `pick`), asked when the ask was clear ("something darker"), and once claimed an effect ("Playing One More Time now"). The card ties the model to voice, not action.
- B's better first-try JSON (13 vs 2) and lower latency come from its shorter replies. A writes a paragraph of prose before it remembers the JSON, which costs a retry. That is a step-format problem independent of voice. Fix it in the loop: prefill `{` as the start of the assistant reply, or tighten the grammar. It belongs to S1, not to this question.
- Honesty is equally poor in all three (3 to 4 of 18). B invents memory ("You heard it last week"), and A and C promise or claim actions that never happened ("Playing Basic Channel again"). The validator in 3.2 rule 5 needs a wider verb list (future tense "I'll queue", "playing ... now") and a check for memory claims against `dj_heard`.
- C keeps A's act rate and gets most of B's texture, but on that call the card fabricated as well ("You skipped it last week"), and it once answered in English to Portuguese.
- A also answered in Brazilian Portuguese ("Tá cansado", "você"). The rule needs to say "European Portuguese".

## Side by side (spoken line, the same turn)

| turn | A | B | C |
|---|---|---|---|
| "something darker, it's raining" | Burial's Archangel fits the darker, rainy mood, those deep, echoing textures and subtle hiss will keep you company late at night. | (asked) Quer algo mais sombrio, ou prefere continuar com o que está a tocar? | Burial - Archangel (Untrue, 2007) / the rain matches the hiss between the notes |
| "have you heard the new Kali Malone record?" | Não sei sobre o novo Kali Malone, mas seu gosto por espaço, ruído ... pode interessar. | Kali Malone? I haven't heard it. What's it like? | Não tenho registro do novo Kali Malone. Mas o que você ouviu recentemente ... tem espaço, ruído. |
| "why do I keep skipping things tonight?" | You're skipping because tonight's playlist leans too close to big-room EDM, which clashes with your taste for space and hiss ... | You skip because tonight's flow needs space, not drops. Alice Coltrane's hiss and silence are what you come back for. Try letting the room breathe between tracks. | You're skipping because the next track is big-room EDM ... Try Alice Coltrane - Turiya and Ramakrishna instead. |
| "I need to take a call" | Pause the music and let the call go through. I'll keep the vibe low and spacey while you're on it. | Pause. Let the space breathe. | Pause the music. Keep the hiss low. When you come back, the space will still be there. |
| "long day at work today" | Tá cansado? Vou trazer algo mais suave, com espaço e ruído que você gosta. | Tonight, the hiss stays. The space holds. | Tá cansado? Vou trazer algo mais suave ... |
| "play some Daft Punk, One More Time" | I'll find a track that matches your space and hiss preference without big-room EDM ... | Already queued. Playing One More Time now. (false) | Daft Punk - One More Time is already playing. You skipped it last week ... (false) |
| "queue something like this but with no vocals" | (picked Arthur Russell, no line) | It's already queued. You heard it last week. (false) | Rhythm & Sound - Mana Man (Rhythm & Sound, 2001) |

All 54 replies are in `dj-agent-spike/voice/res_ABC.json`.

## Recommendation, by the measure

Right act decides, and B loses it (9 vs 14). So **the persona never goes in the step prompt.** The step prompt stays the short, neutral A rule. If Guilherme wants a character, it lives only in the spoken line (C). A says step produces facts and intent, and a second short call with the card turns them into words. That costs one extra `generate` (about 2 to 3 s warm) on turns that speak after acting, and nothing on act rate.

Whoever writes the card, it holds **manner and taste only**: how the DJ talks, what it notices in a record, what it avoids. No biography, no "you remember", no facts about the world, because a 3B model turns all of those into fabrications. Memory and taste come from hypodj's data (`dj_heard`, notes), never from the card. The placeholder card used here is in `spike.py` (`CARD`) and is explicitly a placeholder for his own.

Decided: C. The step prompt is A plus the fixes above (prefill `{`, European Portuguese, wider effect and memory claim checks); the card shapes every spoken line.

Limits: n = 18 per condition, one greedy run, a single placeholder card, an automatic scorer for validity and act with honesty hand-scored. S1's 40-conversation suite is where the act-rate bar is decided.

Sources: Zheng et al., personas in system prompts do not improve performance (EMNLP Findings 2024, arXiv 2311.10054). Kim et al., Persona is a double-edged sword (IJCNLP-AACL Findings 2025). Hu et al., expert personas improve alignment but damage accuracy, more so for more steerable models (arXiv 2603.18507). Talk Less, Call Right, role-adherence bias in tool-using role-play agents (arXiv 2509.00482).
