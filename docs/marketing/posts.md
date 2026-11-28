# HypoDJ - posts (drafts, not published)

Drafts in Guilherme's voice. Nothing here has been posted. Every post needs his yes on the exact text before it goes anywhere.

Repo: https://github.com/FamiliarTools/hypodj

Credit: HypoDJ is co-produced and co-branded by Familiar Tools and Abicoca Labs. Every post carries that credit in the form its channel expects (footnote line on LinkedIn and the Abicoca page, a closing line elsewhere).

Shape held across every draft: each post is a story of a real change - what was, what moved it, what it became - told so the reader can step in and answer (Memoria m:01m8hq4t, his why in m:01m8bjb). Every beat is a merged fact from git or Memoria. Where a beat needs his own lived detail, there is a `[his line: ...]` placeholder to fill or cut; nothing is invented. Each post ends with a real question or a way to shape the product.

Rules held across every draft: first person, short, no exclamation marks, no emojis, no em dashes, no double hyphens, plain text where the channel renders plain text (LinkedIn, X, Mastodon, Bluesky). The NL model and the AI angle stay a footnote, never the storefront. The licence is FSL-1.1-MIT (source-available, MIT two years after each release), so no draft says "open source".

## Images

All from the README.

- `Screenshots/dj-view.png` - the DJ View: queue beside the natural-language DJ after a confirmed "play something calmer", now-playing card, up-next, level meter, undo pill.
- `Screenshots/queue-view.png` - the Queue View: playing row, favorited now-playing card, level meter, offline mirror line.
- `Screenshots/search-view.png` - the Search View: incremental find over artists, albums and songs.

Note: the README says these screenshots predate the current Deck layout. They show the product honestly, but not its newest face. Retaking them first would be better (a separate shots worktree, `agents/w31-shots`, exists).

| Post | Image |
|---|---|
| LinkedIn | `Screenshots/dj-view.png` |
| X thread | 1: `dj-view.png`, 3: `queue-view.png`, 4: `search-view.png` |
| X single post | `Screenshots/dj-view.png` |
| r/selfhosted | `queue-view.png` (gallery: all three) |
| r/navidrome | `dj-view.png` (gallery: all three) |
| r/rust | none needed, or `dj-view.png` |
| r/NixOS | none (text post with the module snippet) |
| r/commandline | `search-view.png`, then `dj-view.png` |
| Show HN | none (HN has no images; the README carries them) |
| Mastodon / Bluesky | `Screenshots/dj-view.png` with the README alt text |
| Abicoca Labs | `Screenshots/dj-view.png` |

## What is real and what is not (checked against master 5ffb38f, 28 Nov 2026)

Merged and safe to claim: the daemon speaking MPD to any client (ncmpcpp, mpc) over a Navidrome or other OpenSubsonic server; startle-safe pause, resume and skip (fades, not cuts) and a fader-like volume; sleep, wind-down and wake; plain-words requests echoed as a plan before they arm, rules-first in the daemon, with an optional local model in the daemon and an optional Claude CLI backend in the clients; endless radio from a song, album or artist; `mark` keeping the last few minutes of a stream from mpv's RAM cache; the offline mirror; undo for what you asked the DJ to do; `arc` recording listening sessions and replaying a named one (merged 28 Nov 2026, so brand new); the `dj-gui` TUI, `djc` / `dj`, GNOME Activities search, MPRIS; the Nix flake and NixOS / Home-Manager module.

Needs care in wording:
- Measured audio features (`hypodj-mir`: BPM, key, energy, voice) are a first slice. The learned heads need an extra ~290 MB TensorFlow wheel and CC BY-NC-SA models. The timer runs only on AC power (`ConditionACPower=true`), at idle priority, and the batch defers on battery. Without it, "calmer" falls back to a genre heuristic.
- The daemon's local language model is off in both default packages. You only get it in a build with the `llm-llama` feature and a ~1.1 GB GGUF.
- The clients (`dj-gui`, `djc`) have a default `cc` feature: when the `claude` CLI is on PATH, a plain-words request goes to Claude (Anthropic). So "nothing leaves your machine" is false for a default client build with `claude` installed. Every local-only claim is scoped to the daemon.
- Undo covers what you asked the DJ to do, held in memory, while the queue is still as that action left it. Autonomous loops (end-of-song advance, autofill, the offline mirror) and scrobbles are not undoable. The journal records what an action did, not why.
- The GTK (`djg`) and Qt (`djq`) apps, the Flatpak, and `hypodj-sense` (tempo-lock from a video file) are first slices. They stay out of the headline posts.
- The tape's track-shaped filenames are gated off. Only windowed names exist today.

---

## The story every post draws from

True beats, in order, with their source:

1. July 2026: music at home ran through mopidy + mopidy-subidy, a Python stack between Navidrome and ncmpcpp. On 4 July the first commits replaced it with one Rust daemon, and the same day ncmpcpp was talking to it. (git log, 2026-07-04)
2. The want that grew out of it: music that meets you where you are. Winds down for sleep, ramps up to wake, takes a request in human words. (m:01kxhhz3, 15 Jul)
3. The first thing built for that was a fade, before any feature. Pause, skip and resume stopped cutting. (git: "P0: cancellable dB-domain fade primitive", 15 Jul)
4. A long evening session in July, driven by plain requests, that he loved and wanted to keep as a playlist: Warm Room, downtempo into ambient, groove to stillness. The player could not save it then. (m:01kxpmv) It can now: `arc` records listening sessions and replays one by name. (git abdacad, 28 Nov)
5. The why underneath, in his words: the player listens the way it wants to be listened to. It acts only on what it truly witnessed, stays out of sight while it is right, and shows what it did the moment it is asked. (m:01m8bjb)
6. When it gets an ask wrong, the ask can be undone. (journal, merged)
7. When offline, the queue is already on disk. (offline mirror, merged)

---

## LinkedIn

Plain text. Paste as is.

```
In July my music ran through mopidy, a Python stack between my server and my player. It worked like a remote control. Press, and it jumped.

I wanted something else. A player that behaves like a good DJ reading the room. One that winds down when the night does, and does not startle you when you press pause.

So I rebuilt it as one small program, and the first thing I made was a fade. Before any feature. Pause, skip and resume stopped cutting.

Then I started talking to it. "Play something calmer." "Fade out in 20 minutes." It tells me what it understood before it does anything. If it gets me wrong, I undo it.

One evening it played a session I loved, downtempo slowly turning into stillness. I wanted to keep it and it could not. [his line: what that evening was, if he wants to share it] Today it can. It remembers the shape of a session and plays it back by name.

The idea underneath is simple. A player should listen the way it wants to be listened to. Act only on what it actually knows. Stay out of sight while it is right.

What would you want your music to notice about you, and what should it never assume?

github.com/FamiliarTools/hypodj

(HypoDJ is a Familiar Tools and Abicoca Labs project. Technically: a Rust daemon that speaks the MPD protocol and plays from your own Navidrome or any OpenSubsonic server. Plain words are handled by rules first, with an optional local model, and the terminal clients can use the Claude CLI if it is installed.)
```

---

## X thread

1/
```
In July my music player cut every song like a light switch. Press pause, silence. Press skip, a jolt.

So I rebuilt it to act like a DJ reading the room. This is how it changed.

github.com/FamiliarTools/hypodj
```
[image: Screenshots/dj-view.png]

2/
```
The first thing I built was a fade. Before any feature. Pause, skip and resume stopped cutting. Volume started moving like a fader, not a step.
```

3/
```
Then I started talking to it. "Play something calmer." It shows the plan it understood before it runs. If it got me wrong, I undo the ask.

Rules first. For the rest, an optional local model, or the Claude CLI if installed.
```
[image: Screenshots/queue-view.png]

4/
```
One evening it played a session I loved, downtempo turning into stillness. I could not keep it.

Now it remembers the shape of a session and plays it back by name.
```

5/
```
The rule underneath: act only on what it actually knows, stay out of sight while it is right.

What should a player notice about you, and what should it never guess?

A Familiar Tools and Abicoca Labs project. Source-available (FSL, MIT after two years).
```
[image: Screenshots/search-view.png]

## X single post

```
My music player used to cut like a light switch. I rebuilt it to fade, take requests in plain words, show the plan first, and undo when it gets me wrong.

What should a player notice about you?

A Familiar Tools and Abicoca Labs project. github.com/FamiliarTools/hypodj
```
[image: Screenshots/dj-view.png]

---

## Reddit

General: post from his own account, say plainly it is his project, answer comments. Do not post to several subs on the same day (cross-posting the same text reads as spam and trips Reddit's own filters). Check each sub's sidebar on the day; rules change and I could not read them live. Reddit wants substance under the story, so each post keeps a short plain list of what is there after the story.

### r/selfhosted

Rules that apply (verify on the day): self-promotion is allowed for self-hosted software if you disclose it is yours and take part in the community; recent moderation limits new-project posts (there has been a weekday rule for new or AI-assisted projects; check the sidebar and post on the allowed day). Flair it as a release or new project. Say up front that it is a client for something you already host, not a new server to run.

Title:
```
I replaced mopidy with one daemon that plays my Navidrome like a DJ: fades instead of cuts, plain-words requests, undo
```

Body:
```
I host my music on Navidrome. Until July the listening end was mopidy + mopidy-subidy, and it felt like a remote control: press, and it jumps.

So I wrote HypoDJ (I am the author). One daemon that speaks MPD to clients (ncmpcpp, mpc, its own TUI and CLI) and plays from Navidrome or any OpenSubsonic server through mpv.

How it changed over the months:
- First a fade. Pause, skip and resume fade instead of cutting; volume moves like a fader.
- Then sleep, wind-down and wake.
- Then requests in plain words ("play something calmer", "fade out in 20 minutes"), shown as a plan before it arms, and undo for what you asked (in memory, while the queue is as it left it).
- An offline mirror. When offline, the queue is already on disk.
- Endless radio from a song, album or artist, walking your own library.
- Newest: it records listening sessions and can replay one by name.

Locality: the daemon is rules-first, with an optional local model. The terminal clients send plain-words requests to the Claude CLI if it is on your PATH, so keep it off PATH, or build without the `cc` feature, if you want everything local.

Limits: Nix flake and NixOS / Home-Manager module, no Docker image yet. Measured audio features (BPM, energy) are an optional batch that only runs on AC power. Licence FSL-1.1-MIT: source-available, MIT after two years.

https://github.com/FamiliarTools/hypodj

What does your listening end look like? If you would run this, what would you need from it first, a container or something else?

(HypoDJ is a Familiar Tools and Abicoca Labs project.)
```
Image: gallery of `Screenshots/queue-view.png`, `Screenshots/dj-view.png`, `Screenshots/search-view.png`.

### r/navidrome

Rules that apply (verify on the day): small, friendly sub. Announcements of clients that work with Navidrome are on topic. Disclose authorship, one post, answer questions.

Title:
```
I wanted my Navidrome to play like a DJ reading the room, so I built HypoDJ
```

Body:
```
One evening in July I had a session going that I loved, downtempo turning slowly into ambient. I wanted to save it as a playlist and my player could not. [his line: optional, what the evening was]

That player was HypoDJ, which I had started that month to replace mopidy-subidy. It talks OpenSubsonic to Navidrome and MPD to clients, so ncmpcpp, mpc, or its own terminal UI work against your library.

Since then: fades instead of cuts, sleep and wind-down, requests in plain words shown before they run, endless radio, starred songs, albums and artists, scrobbling, your saved radio stations named properly, and an offline mirror. Find ranks exact matches first, then by what you play and star, from Navidrome's own counters.

And as of this week, that evening has an answer. It records sessions and replays one by name.

One thing Navidrome taught me: every permanent download failure in my offline mirror was a wrong size in the index, not a network fault. It now accepts the length the server actually serves. (docs/research/offline-download-failures.md)

https://github.com/FamiliarTools/hypodj

How do you listen to your Navidrome at home, and what does your player get wrong?

(A Familiar Tools and Abicoca Labs project.)
```
Image: gallery of `Screenshots/dj-view.png`, `Screenshots/queue-view.png`, `Screenshots/search-view.png`.

### r/rust

Rules that apply (verify on the day): project posts are welcome when the Rust angle is real; the weekly "What's everyone working on" thread is the alternative for smaller things. Link the source. No low-effort self-promotion.

Title:
```
I rewrote my mopidy stack as one Rust MPD server, and the hardest part was a fade
```

Body:
```
In July I replaced mopidy + mopidy-subidy with HypoDJ, one Rust process: a hand-rolled MPD server (idle push, binary albumart, stickers, enough for ncmpcpp) over an OpenSubsonic client and a libmpv actor. That part took a day.

The fade took longer. I wanted pause, skip and resume to fade instead of cut, and a fade is shared state that every connection can touch. What it settled into:
- All fades share one tokio slot. A manual volume change cancels the running fade and applies its change under the same lock, and the fade's end is epoch-guarded, so a fade from another connection cannot slip in between.
- The std Mutex on player state is never held across an .await.
- End-of-file and queue advance go over a lossless channel, never a broadcast that can drop.
- Every timed path runs on a fake clock in tests (start_paused), never the wall clock.

Later, plain-words requests became a typed, validated Plan IR. An optional local model (llama.cpp feature) may only propose a plan whose words and numbers appear in the request, and it is shown before it runs. Every action goes through one function that snapshots state, which is what makes undo honest.

https://github.com/FamiliarTools/hypodj (FSL-1.1-MIT, MIT after two years). A Familiar Tools and Abicoca Labs project.

How would you have shaped the fade ownership? I would like to hear where this breaks.
```
Image: optional, `Screenshots/dj-view.png`.

### r/NixOS

Rules that apply (verify on the day): sharing your own flakes and modules is on topic. Show the Nix, not only the app.

Title:
```
My music player is a services.hypodj module, and it only analyses audio when the laptop is on AC
```

Body:
```
HypoDJ started in July as a replacement for my mopidy stack, and it was a flake from the first day. The same module imports as NixOS or Home-Manager:

    nix run github:FamiliarTools/hypodj#dj

    services.hypodj = {
      enable = true;
      server.url = "https://navidrome.example.com";
      server.username = "you";
      server.passwordFile = config.sops.secrets."hypodj/password".path;
    };

The password is read at start into a 0600 runtime config, never the store. The service is headless (audio = "null") until you let it own the speakers.

The part I care about most came later. The optional audio-analysis batch should never be the reason my laptop gets hot. It is a timer at idle priority, two cores and 4 GB at most, only on AC power, and it catches up after the laptop wakes. The optional local language model is pinned by hash as .#nl-model.

https://github.com/FamiliarTools/hypodj

How do you keep background jobs from taking over a laptop in your configs?

(A Familiar Tools and Abicoca Labs project.)
```
Image: none.

### r/commandline

Rules that apply (verify on the day): CLI and TUI tools are on topic; show it in use. Disclose authorship.

Title:
```
I wanted to tell my terminal music player "play something calmer" and have it ask before doing it
```

Body:
```
My terminal player used to take exact commands only. Now it also takes plain words, shows the plan it understood, and waits for my yes.

    djc "play something calmer"
    djc "fade out in 20 minutes"

djc also keeps the short verbs: bare djc prints what is playing, djc next, djc vol 40, djc radio. dj-gui is the full jukebox: a now-playing strip that stays in sight, the queue, an album cover grid drawn in cells, incremental find with matches underlined, vim keys, a : line. dj opens the TUI with no arguments and acts as djc otherwise.

Both speak MPD to the HypoDJ daemon, which plays from Navidrome or any OpenSubsonic server. ncmpcpp and mpc still work. Plain words are handled by rules first; the clients use the Claude CLI for the rest if it is installed.

https://github.com/FamiliarTools/hypodj

What would you type to it first? Those phrases are what the rules learn from.

(A Familiar Tools and Abicoca Labs project.)
```
Image: `Screenshots/search-view.png`, then `Screenshots/dj-view.png`.

### Not posted to

- r/unixporn: its posts are desktop screenshots with a required title format and a dotfiles link. HypoDJ is an app, not a rice. Skip.
- r/mpd: tiny and mostly support questions. Optional, with the r/commandline text.

---

## Hacker News

Rules that apply: Show HN is for something people can run or try; title starts with "Show HN:"; no marketing language in the title; 80 characters at most; the author posts the first comment with the backstory and stays to answer. Do not ask anyone to upvote. Expect the FSL licence to be questioned; answer it plainly.

Title (75 characters):
```
Show HN: HypoDJ - an MPD server for your music library that fades, not cuts
```

URL: `https://github.com/FamiliarTools/hypodj`

First comment:
```
In July I replaced mopidy + mopidy-subidy with one process. HypoDJ speaks MPD to clients (ncmpcpp, mpc, its own TUI and CLI) and plays from Navidrome or any OpenSubsonic server through libmpv. The protocol part took a day.

What I actually wanted took months: a player that acts like a DJ reading the room. It acts only on what it actually knows, stays out of sight while it is right, and shows what it did the moment you ask.

That became a few rules. Pause, skip and resume fade rather than cut. Volume moves like a fader. A request in plain words ("fade out in 20 minutes") becomes a typed plan, shown before it arms. Rules first; an optional local model in the daemon may only propose plans whose words and numbers appear in your request, and the terminal clients can ask the Claude CLI if it is installed. Every action you ask for is journaled with what it did and can be undone while the queue is still as it left it. An undo only puts back what that one action took away. The autonomous parts (end-of-song advance, autofill, scrobbling) are not undoable.

One evening in July it played a session I wanted to keep, and it could not keep it. This week it learnt to record listening sessions and replay one by name.

Not there yet: measured audio features are an optional batch (AC power only), the GTK and Qt apps are early, no Docker image. Install is a Nix flake. The licence is FSL-1.1-MIT: use and modify it for anything except a competing commercial product, and each release becomes MIT two years after it ships.

HypoDJ is made by Familiar Tools and Abicoca Labs together; I am the author. I would like to know where you think a player should stop acting on its own.
```

---

## Mastodon / Bluesky

Bluesky has a 300-character limit; the Bluesky text below fits. Mastodon can take the longer one. Add hashtags on Mastodon only: #Navidrome #SelfHosted #Rust #MPD.

Mastodon:
```
In July my music player cut every song like a light switch.

So I rebuilt it to act like a DJ reading the room. First a fade, before any feature. Then requests in plain words, shown before they run, and undo when it gets me wrong. This week it learnt to keep a session I loved and play it back by name.

What should a player notice about you, and what should it never guess?

A Familiar Tools and Abicoca Labs project.
https://github.com/FamiliarTools/hypodj

#Navidrome #SelfHosted #Rust #MPD
```

Bluesky:
```
My music player used to cut like a light switch. I rebuilt it to fade, take plain-words requests, show the plan first, and undo when it gets me wrong.

What should a player notice about you?

A Familiar Tools and Abicoca Labs project.
github.com/FamiliarTools/hypodj
```
Image (both): `Screenshots/dj-view.png`, alt text from the README.

---

## Abicoca Labs (abicoca.pt)

The live site (fetched 28 Nov 2026) is in English: short, quiet, place-anchored ("A small, remote place. A cottage tucked into the serra."), with the Labs page still a stub ("The lab's own page, starting small"). So this entry is in English, not pt-PT, and the pt-text-review pass does not apply. If he wants a Portuguese version, write it then and run that review.

Entry for the Labs page:

```
HypoDJ

Music, the way a good DJ plays it.

The player I had cut every song like a light switch. Pause, and silence. Skip, and a jolt.

[his line: an evening here, what the music was for]

I wanted it to know the evening. To get calmer as the night goes, to fade out when I fall asleep, to not jump at me when I press pause.

So I rebuilt it. It works out of sight. I ask in plain words, "something calmer", "fade out in twenty minutes", and it tells me what it understood before it does it. Nothing cuts, everything fades. If it gets my ask wrong, I undo it.

It plays my own library, from my own machines. When offline, the queue is already on disk.

What would you want your music to know about your evenings? Write to us.

(HypoDJ is a Familiar Tools and Abicoca Labs project. Source at github.com/FamiliarTools/hypodj.)
```
Image: `Screenshots/dj-view.png`.

---

## README opening (story-shaped, for him to place)

Replaces the lines above the screenshots. The technical description moves just below it, unchanged.

```
# hypodj - The DJ Underneath

My music player used to cut every song like a light switch. Pause, silence. Skip, a jolt.

HypoDJ is what it became. A player that behaves like a good DJ reading the room: it acts only on what it actually knows, stays out of sight while it is right, and shows what it did the moment you ask. Pause, skip and resume fade. You ask in plain words, it shows the plan before it runs, and you can undo the ask.

It plays your own library (Navidrome or any OpenSubsonic server) and any MPD client can drive it. When offline, the queue is already on disk.

If it acts on a guess about you, that is a bug. Open an issue and tell me what it got wrong.

A Familiar Tools and Abicoca Labs project.
```
