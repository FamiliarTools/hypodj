# Support and feedback: how HypoDJ asks

Status: draft
Created: 2026-11-30
Updated: 2026-11-30

## Context

Guilherme, 2026-11-30: "the app should have support from the user, for the
continuing work of this, are you liking it, send feedback, and so on."

What is already decided (see [selling-hypodj.md](../planning/selling-hypodj.md)):
a one-off pay-what-you-want purchase and a EUR 4 monthly supporter tier, both
through Polar.sh with Familiar Tools as seller, on hypodj.familiartools.tech. The
site exists on the `hypodj-site` branch of `~/familiartools/websites`, with
`/api/checkout`, `/api/support`, `/api/waitlist` and a `/thanks/` page, dormant
until the Polar product ids are set. The source is FSL-1.1-MIT: anyone may build
and run it free, and that is a feature, not a leak.

Two things the app already stands for bound this design:

- **Startle-safe.** Nothing interrupts the music or the person. No modal, no
  sound, no focus steal, nothing during a playback start.
- **Nothing leaves the machine unasked.** There is no telemetry today, and this
  design does not add any.

## The one idea

**Asking is a door the person walks through, never a knock.**

Support and feedback are places in the app, always reachable, never pushed. The
app is allowed to say it out loud exactly once, at a moment when nothing is
playing and the person is plainly done with something, and that one time is
dismissible forever with any key. Everything else is the person choosing to go
there.

Feedback follows the same shape: the app writes a draft, the person reads and
edits all of it, and the person's own mail client or browser sends it. The app
never transmits.

## How it feels (experience first)

Three moments, in the order a person meets them.

1. **They look for it.** `?` in dj-gui, the main menu in djg and djq, `djc
   support` in a shell. One place called **Support HypoDJ** that says, in
   Guilherme's voice, what the money is for, and offers two links (pay once,
   support monthly) plus "send feedback". If they have already said they
   support, the same place says thanks instead and drops the ask.
2. **The app mentions it, once.** After the person has lived with HypoDJ for a
   while (see the threshold below), the next time the queue runs out and the
   music has stopped, one line appears where the status line already lives:

   ```
   Liking HypoDJ?  f tell me   s support it   (asked once, never again)
   ```

   It does not move anything else on screen, it makes no sound, it does not take
   focus from a text field, and any key both does its normal job and retires the
   line for good. It is never shown while something plays, during a resume, or
   in the first minute after start.
3. **They write back.** `f` (or `djc feedback`, or the menu entry) opens a
   draft: a few lines of context the app fills in, then empty space. They edit
   it in their `$EDITOR` (dj-gui, djc) or in a text box (djg, djq), and choose
   how to send it: mail or GitHub issue. The app hands the draft to the mail
   client or browser and stops there.

"Are you liking it" is that same single moment, not a recurring pulse. A
pulse asks the person to grade their own listening, which is exactly the
interruption the product exists to remove.

## Copy (approved)

Approved 2026-12-22, decided by adversarial review on Guilherme's delegation.
The source of truth is `hypodj_client::support::copy`; these blocks match it.

Support page (`djc support`; the window front ends lay out the same words):

```
I build HypoDJ in the open.
Every feature works whether you pay or not.
Paying funds the work: updates, research, the next idea.

  pay once, what you want       hypodj.familiartools.tech/#get
  EUR 4 a month, stop any time  hypodj.familiartools.tech/#support
  send feedback                 djc feedback
  already support it            djc support done

(Made by Familiar Tools and Abicoca Labs. Polar handles VAT and invoices.)
```

Supporter variant:

```
Thank you for supporting HypoDJ.
  send feedback                 djc feedback
  change or stop monthly        Polar customer portal (sign in with your email)
  forget that I support it      djc support undo
```

`djc support done` prints `Thank you. HypoDJ will not ask again.`; `djc support
undo` prints `Forgotten. HypoDJ still will not ask again.`

The one unasked line is the one in "How it feels".

Feedback hand-off lines: the chooser `m mail   g GitHub issue (public)
anything else: discard`; a cut link ends in `(cut here, paste the rest)`; the
copy offer `c copy the full text (the link had to cut it)`; djc says `The link
cuts the text short. The full text is above: paste the rest from there.`;
after a copy, `Full text copied. Paste the rest where the link cut off.`, or in
a terminal `Full text offered to your terminal's clipboard (not every terminal
accepts it). Paste the rest where the link cut off.`

Window dialogs (djg, djq): the draft note `Change anything. HypoDJ sends
nothing: it opens your mail app or browser, and you send it there.`, the
context heading `Included with your note`, `No DJ actions to attach yet.`, the
buttons `Open in Mail` and `Open GitHub Issue`, the confirm `Open this draft as
a public GitHub issue in your browser?`, then `Handed over. Send it from
there.` or `No mail app or browser opened it. Open this yourself:`, and on a
cut link `The link is too long for some apps, so it is cut. Copy the full text
and paste the rest.`

## Alternatives considered (exhaust the design space)

Each axis was opened to structurally different whole shapes before converging.

### When support surfaces

| Shape | Verdict | Why |
| --- | --- | --- |
| Never unasked; only where the person looks | Lost, narrowly | Honest, but most people never open About. The work goes unfunded by people who would gladly pay if told once. |
| **Milestone moment: once, at a natural stop, dismissible forever** | **Won** | One mention, at a time the music is already over. Costs the person one keypress, ever. |
| Ambient presence (a permanent "support" word in the status bar) | Lost | Permanent ink in the instrument the TUI redesign keeps clear. Becomes noise, then guilt. |
| Seasonal (a yearly reminder, or at each release) | Lost | Recurring is a nag by another name; release-tied ties money to features. |
| Radical: the DJ itself says it, as a conversational beat between songs | Lost | Uses the music as an ad slot. Breaks startle-safe at its core. |
| Radical: support shown only in release notes / `djc whatsnew` | Folded in | Fine as a secondary place, not a mechanism. A release-notes line costs nothing. |

### How a supporter is recognised

| Shape | Verdict | Why |
| --- | --- | --- |
| **Honour system: the person says so** | **Won** | Nothing to enforce, nothing to leak, works offline and from source. The only thing it unlocks is silence and a thank-you, so lying gains nothing. |
| A licence key checked locally | Lost | A key implies a lock. FSL lets anyone build it; a key would be theatre or a crippled build. |
| Polar customer portal login from the app | Lost | Network call, account, token storage in a music player, for a thank-you. |
| Signed receipt file (Polar webhook signs, user drops file in) | Lost | Real crypto and a Worker to recognise someone who already told us. Revisit only if supporters ever get something that must not be faked (early builds, below). |

How the person says so: the `/thanks/` page after checkout says "in HypoDJ, run
`djc support done`, or press `d` on the Support page". That flips one local
flag. Undo is `djc support undo`.

What changes for them: the one unasked line never appears, the Support page
shows thanks and the portal link. Nothing else. Early or nightly builds for
supporters are not built: they would need the signed-receipt shape and a gated
download, and the free source build would then be second-class.

### Feedback channel

| Shape | Verdict | Why |
| --- | --- | --- |
| **mailto: hello@familiartools.tech with a prefilled body** | **Won (default)** | Private, works for people with no GitHub, the reply lands in a real inbox. |
| **GitHub issue URL with prefilled title and body** | **Won (second choice)** | Public, threaded, for bugs people are happy to share. Repo is `FamiliarTools/hypodj`. |
| Site Worker form endpoint | Lost | A server receiving free text needs spam handling, storage, a privacy notice, and moves the send out of the person's hands. |
| In-daemon feedback queue the person reviews later | Lost | A second inbox nobody empties. Feedback is a moment, not a backlog. |
| Radical: feedback as a by-product of the why/undo journal (every undo is a signal) | Lost as a channel, kept as context | Silently harvesting undos is telemetry. But a person may choose to attach "the last 5 things the DJ did and why" to a draft, which is the most useful bug context HypoDJ has. Opt-in, shown in the draft. |

### "Are you liking it"

| Shape | Verdict | Why |
| --- | --- | --- |
| None | Lost | Guilherme asked for it. |
| **One-time question, folded into the single mention** | **Won** | One moment carries "liking it?", support and feedback together. |
| Recurring pulse (every N weeks) | Lost | A nag. |
| Ambient thumbs on the DJ's picks feeding taste | Lost here | That is a taste feature (it changes what plays), not a question to Guilherme. If built, it belongs to the DJ's taste work, stays local, and never doubles as feedback. |

## Front ends

All copy and state come from one place, `hypodj-client::support` (below), so the
front ends render, they do not decide.

### dj-gui (TUI)

The Support page is one more summoned surface, opened from the help overlay
(`?` then `S`, listed under a new `About` group) and from the input line with
the verb `support`. It opens as the lower sheet, like Info and the journal.

```
 Low Tide                                         server online
 Fixture Band - Held Harbour        track 1 of 3   0:04 / 2:00
 ▄▃▃▂▂▂▃▃▄▅▆▆▇▇▇▇▇▆▆▅▄▄▃▃▃▃▄▄▄▅▅▅▅▅▅▄▄▃▂▂▂▂▂▃▄▅▅▆▆▇▇▇▇▆▆▅▄▄▃▃▃
 ─ Support HypoDJ ──────────────────────────────────────────────
 I build HypoDJ in the open.
 Every feature works whether you pay or not.
 Paying funds the work: updates, research, the next idea.

   o  pay once, what you want       opens the browser
   m  EUR 4 a month, stop any time  opens the browser
   f  send feedback                 opens a draft
   d  I already support it

 hypodj 0.31.0+12 (dj-gui)                          Esc close
```

The one mention, only when stopped, in the status line slot:

```
 Nothing playing                                   server online



 Liking HypoDJ?  f tell me   s support it   (asked once, never again)
 > _                       type to play, ask, or find   ? help
```

Feedback draft: `f` suspends the TUI and opens `$EDITOR` on a temp file (the
same way `git commit` does), falling back to the input line (`feedback> `) as
the text area when no editor is set. On save, a two-line chooser: `m mail   g GitHub issue (public)   anything else:
discard`. The temp file is deleted after hand-off.

```
# Lines starting with # are left out. Change or delete anything.
# HypoDJ sends nothing. It opens your mail app or browser; you send it there.
#
hypodj 0.31.0+12 · dj-gui · daemon 0.31.0 · NixOS · 120x40
#
# [ ] attach the DJ's last 5 actions (what it did and why)
#     put an x in the brackets to include them

What happened, or what you'd like:

```

Context included: version and build, front end, daemon version, OS name,
terminal size or window layout. Never included: server URL, user names,
library contents, queue, track names, unless the person ticks the journal box,
and then they see the lines in the draft before sending.

### djg (GTK) sketch

The main menu gains two items above `About HypoDJ`: `Support HypoDJ` and `Send
Feedback`. `About HypoDJ` (AdwAboutDialog) gets its support links and the
issue URL in the standard fields, so GNOME's own About carries them.

```
 [=] menu
 ├ Support HypoDJ        -> AdwDialog: copy + "Pay once" "Monthly" buttons
 ├ Send Feedback         -> AdwDialog: context (read-only, expandable),
 │                          TextView, [x] attach DJ actions,
 │                          [Open in Mail] [Open GitHub Issue]
 └ About HypoDJ
```

The one mention is an `AdwBanner` at the top of the content, revealed only
when stopped, with `Tell me` and `Support` buttons and a close button. Closing
it, or any action, retires it forever. A banner, not a toast: it waits for the
person and never times out on them.

### djq (Qt)

Same three items in the hamburger menu, same dialogs in QML, same inline
banner. Copy from the same Rust source through the bridge.

### djc and dj

```
djc support          prints the support page, links included
djc support done     "Thank you. HypoDJ will not ask again." and records it
djc support undo     forgets it
djc feedback         $EDITOR draft, then: mail or issue?  (prints the URL
                     when no browser or mail handler is available)
```

djc never prints the one mention: a CLI run is a task, not a resting moment,
and it would pollute scripted output.

### dj-mcp and the GNOME search provider

Neither gets anything. An agent must not be able to ask a person for money or
fire off feedback in their name, and a search result is not a place to sell.
The DJ may answer "how do I support HypoDJ" with the page text if asked, through
the existing question route, because that is the person asking.

## How it works

### The domain

```rust
/// Everything HypoDJ remembers about asking this person. One file, per user.
struct SupportState {
    first_seen: Date,            // set on first client run
    listened_days: u32,          // distinct days with any playback seen by a client
    mention: Mention,
    supporter: Option<Date>,     // honour system; when they said so
}

enum Mention {
    NotYet,        // threshold not met, or met but no stopped moment yet
    Due,           // threshold met; show at the next stopped moment
    Retired,       // shown once (any outcome); never again
}
```

A state machine, not flags: `NotYet -> Due -> Retired`, and `supporter.is_some()`
forces `Retired`. There is no path back to `Due`.

Threshold: 14 distinct listening days and at least 21 days since `first_seen`.
Days, not hours, so a person who leaves it on overnight is not counted as a fan.
The number is Guilherme's to tune.

The moment: `Due` and the player is `stop` with an empty or finished queue, and
the client has been open at least 60 s, and no text input has focus. A
resume is told apart from rest by time: a restarting daemon answers stopped and
empty for the seconds before its resume restores the deck, so the resting moment
must have held for `RESUME_SETTLE_SECS` (20 s) on the client's own open clock,
and a lost connection starts that window again. Each front
end evaluates that from state it already has; the decision function lives in
`hypodj-client` and is pure, so it is unit tested with no clock.

### Ownership: the client, not the daemon

State lives in `$XDG_STATE_HOME/hypodj/support.toml`, read and written only by
`hypodj-client::support`.

- Support is a relationship with a **person**; the daemon is a machine service
  that may serve several people or none. A person who only ever uses ncmpcpp
  never sees the ask, which is right: they did not install our front ends.
- It keeps the MPD surface unchanged: no new verb, no
  `ADVERTISED_MPD_VERSION` bump, nothing for the plan journal or agents to
  reach.
- All front ends share the file, so retiring the mention in dj-gui retires it in
  djg. Writes are whole-file atomic (write temp, rename); the only concurrent
  writers are two front ends of the same person, and the merge is monotone
  (take the later `Mention`, the earlier `first_seen`, any `supporter`), so a
  race cannot resurrect a retired mention.
- `listened_days` is counted by clients from the `state: play` they already
  receive, not by new tracking.

### Feedback

`hypodj-client::feedback` builds a `Draft { context: Vec<(label, value)>,
journal: Option<Vec<String>>, body: String }` and renders it two ways:

- `mailto:hello@familiartools.tech?subject=HypoDJ%20feedback&body=...`
- `https://github.com/FamiliarTools/hypodj/issues/new?title=...&body=...`

Both URL-encoded and capped at a safe length (about 6 KB; mail clients and
GitHub both truncate long URLs). Over the cap, the body is shortened with a
visible "(cut here, paste the rest)" line and the full text is put on the clipboard
only if the person presses `c`, never silently. Opening goes through
`xdg-open` / `gio::AppInfo::launch_default_for_uri` / `QDesktopServices`.

Journal lines come from the existing `journal` verb over MPD, rendered with
`PlanOutcome::render`, never `echo::render_dsl` (the repo rule for
human-facing text).

## The back end

Almost none, on purpose.

- **Feedback** arrives in Guilherme's mail or the GitHub repo. No endpoint.
- **Payment** is the site's existing `/api/checkout` (one-off) and
  `/api/support` (monthly) Workers creating Polar checkouts. The app links to
  `hypodj.familiartools.tech/#get` and `#support`, never to Polar directly, so
  prices and the Polar org can change without a release.
- **The thank-you loop**: the site's `/thanks/` page gains one line telling the
  person to run `djc support done` or press `d`. That is the only change the
  site needs.
- **The supporter portal**: Polar's customer portal for the Familiar Tools org,
  linked from the supporter variant of the page.

## The full causality arc

| # | Step | Owner | Artifact that witnesses it |
| --- | --- | --- | --- |
| 1 | Person installs and uses a HypoDJ front end | user | `support.toml` created with `first_seen` |
| 2 | Clients count distinct listening days | app | `listened_days` rises in `support.toml` |
| 3 | Threshold met | app | `mention = "due"` in `support.toml` |
| 4 | Queue ends, music stops, client idle 60 s | app | the line renders (headless screenshot in tests) |
| 5 | Person presses any key | user | `mention = "retired"`; line gone in next frame |
| 6a | Person presses `s` (or opens Support any time) | user | Support page on screen |
| 7a | Person picks pay once or monthly | user | browser opens `hypodj.familiartools.tech/#get` or `#support` |
| 8a | Site creates the Polar checkout | site | Polar checkout session URL; Worker log |
| 9a | Person pays | user, Polar | Polar order or subscription in the Familiar Tools dashboard; Polar receipt email |
| 10a | `/thanks/` tells them `djc support done` | site | the line on `/thanks/` |
| 11a | Person runs it | user | `supporter = <date>` in `support.toml`; page shows thanks |
| 12a | Guilherme sees the money and the count of supporters | Guilherme, Polar | Polar dashboard; payout |
| 6b | Person presses `f` (or `djc feedback`, menu) | user | draft open in `$EDITOR` or dialog |
| 7b | Person edits, ticks or not the journal box | user | the draft text they see |
| 8b | Person chooses mail or issue | user | mail client compose window, or GitHub new-issue page, prefilled |
| 9b | Person sends | user | message in hello@familiartools.tech, or issue on FamiliarTools/hypodj |
| 10b | Guilherme reads and answers | Guilherme | reply sent / issue comment |
| 11b | Feedback becomes work | Guilherme, agent | a Memoria task or a commit that cites it |

The cycle is done only when its last row is witnessed: a payment in Polar and a
supporter flag on the person's machine, or a reply to the feedback. Shipping the
page is not done.

## What we deliberately do not build

- No telemetry, analytics, crash upload or "anonymous usage stats", opt-in or
  not. The listening-days count never leaves the machine.
- No licence key, no enforcement, no feature held back from the source build.
- No in-app checkout or payment form; the browser and Polar own money.
- No feedback endpoint, form Worker or in-app sender.
- No recurring prompt, no rating stars, no "rate us" store link.
- No ask from an agent (dj-mcp) or in search results.
- No supporter-only builds (needs signed receipts; see open questions).

## Open questions

- Threshold: 14 listening days over at least 21 days, or something else.
- Whether feedback mail goes to hello@familiartools.tech or a hypodj-specific
  address, and whether GitHub issues are welcome for non-bug feedback.
- Whether the repo is public by the time this ships (the issue link is
  pointless if not).
- Whether supporters should ever get something beyond thanks; if yes, the
  signed-receipt shape returns and this design is revisited.
