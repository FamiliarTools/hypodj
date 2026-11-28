# HypoDJ - posts (drafts, not published)

Drafts in Guilherme's voice. Nothing here has been posted. Every post needs his yes on the exact text before it goes anywhere.

Repo: https://github.com/FamiliarTools/hypodj

Credit: HypoDJ is co-produced and co-branded by Familiar Tools and Abicoca Labs. Every post carries that credit in the form its channel expects (footnote line on LinkedIn and the Abicoca page, a closing line elsewhere).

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

Merged and safe to claim: the daemon speaking MPD to any client (ncmpcpp, mpc) over a Navidrome or other OpenSubsonic server; startle-safe pause, resume and skip (fades, not cuts) and a fader-like volume; sleep, wind-down and wake; plain-words requests echoed as a plan before they arm, rules-first in the daemon, with an optional local model in the daemon and an optional Claude CLI backend in the clients; endless radio from a song, album or artist; `mark` keeping the last few minutes of a stream from mpv's RAM cache; the offline mirror; undo for what you asked the DJ to do; the `dj-gui` TUI, `djc` / `dj`, GNOME Activities search, MPRIS; the Nix flake and NixOS / Home-Manager module.

Needs care in wording:
- Measured audio features (`hypodj-mir`: BPM, key, energy, voice) are a first slice. The learned heads need an extra ~290 MB TensorFlow wheel and CC BY-NC-SA models. The timer runs only on AC power (`ConditionACPower=true`), at idle priority, and the batch defers on battery. Without it, "calmer" falls back to a genre heuristic.
- The daemon's local language model is off in both default packages. You only get it in a build with the `llm-llama` feature and a ~1.1 GB GGUF.
- The clients (`dj-gui`, `djc`) have a default `cc` feature: when the `claude` CLI is on PATH, a plain-words request goes to Claude (Anthropic). So "nothing leaves your machine" is false for a default client build with `claude` installed. Every local-only claim is scoped to the daemon.
- Undo covers what you asked the DJ to do, held in memory, while the queue is still as that action left it. Autonomous loops (end-of-song advance, autofill, the offline mirror) and scrobbles are not undoable. The journal records what an action did, not why.
- The GTK (`djg`) and Qt (`djq`) apps, the Flatpak, and `hypodj-sense` (tempo-lock from a video file) are first slices. They stay out of the headline posts.
- The tape's track-shaped filenames are gated off. Only windowed names exist today.

---

## LinkedIn

Plain text. Paste as is.

```
I built a music player that does its work out of sight.

It is called HypoDJ. It sits between my own music server and whatever I use to listen, and it tries to behave like a good DJ reading the room. I say "play something calmer" or "fade out in 20 minutes" in plain words. It tells me what it understood before it does anything. Pause, skip and resume fade instead of cutting, so nothing startles you. Volume moves like a fader, not a step.

When I ask it for something, I can see what it did, and undo it. That part matters most to me. A tool that acts on your behalf should be able to show its work the moment you ask.

A few things I use every day: an endless radio that starts from a song and keeps walking through my own library. One key that keeps the last few minutes of an internet radio stream, because the moment you want to save a track is always after it started. An offline copy of the queue, so the train has music too.

It runs on my machines, with my library. Most requests are handled by plain rules. For the rest, the daemon can use a small local model, and the terminal clients can hand them to the Claude CLI if you have it installed.

Code and setup: github.com/FamiliarTools/hypodj

(A Familiar Tools and Abicoca Labs project. Technically: a Rust daemon that speaks the MPD protocol and plays from Navidrome or any OpenSubsonic server.)
```

---

## X thread

1/
```
I built a music player that tries to act like a DJ reading the room, and stays out of sight while it is right.

HypoDJ. Plays from your own Navidrome. Works with any MPD client.

github.com/FamiliarTools/hypodj
```
[image: Screenshots/dj-view.png]

2/
```
You say "play something calmer" or "fade out in 20 minutes". It shows you the plan it understood before it arms it. Never a surprise.

Rules first. For the rest, an optional local model, or the Claude CLI if it is installed.
```

3/
```
Pause, skip and resume fade instead of cutting. Volume moves like a physical fader. Sleep, wind-down and wake are built in.

And what you asked the DJ to do, you can undo.
```
[image: Screenshots/queue-view.png]

4/
```
Endless radio from any song, album or artist, walking your own library.

An offline mirror of the queue.

One key that keeps the last few minutes of a radio stream, straight from what the player already holds in memory.
```
[image: Screenshots/search-view.png]

5/
```
Rust daemon, MPD protocol in, OpenSubsonic out. ncmpcpp and mpc work unchanged. Terminal UI, CLI, GNOME search. Nix flake and module.

Source-available (FSL, MIT after two years). A Familiar Tools and Abicoca Labs project.

github.com/FamiliarTools/hypodj
```

## X single post

```
I built HypoDJ: a music player for your own Navidrome that acts like a DJ reading the room. Ask in plain words, it shows the plan first. Fades instead of cuts. Undo for what you asked. Any MPD client works. A Familiar Tools and Abicoca Labs project.

github.com/FamiliarTools/hypodj
```
[image: Screenshots/dj-view.png]

---

## Reddit

General: post from his own account, say plainly it is his project, answer comments. Do not post to several subs on the same day (cross-posting the same text reads as spam and trips Reddit's own filters). Check each sub's sidebar on the day; rules change and I could not read them live.

### r/selfhosted

Rules that apply (verify on the day): self-promotion is allowed for self-hosted software if you disclose it is yours and take part in the community; recent moderation limits new-project posts (there has been a weekday rule for new or AI-assisted projects; check the sidebar and post on the allowed day). Flair it as a release or new project. Say up front that it is a client for something you already host, not a new server to run.

Title:
```
HypoDJ: an MPD-compatible player for your Navidrome that fades instead of cuts and takes requests in plain words
```

Body:
```
I host my music on Navidrome and wanted the listening end to feel calmer than a remote control. So I built HypoDJ, and I am the author.

It is a single daemon that speaks the MPD protocol to clients (ncmpcpp, mpc, or its own terminal UI and CLI) and plays from Navidrome or any OpenSubsonic server through mpv. It replaced my mopidy + mopidy-subidy setup.

What it does:
- Pause, skip and resume fade instead of cutting. Volume moves like a fader.
- Sleep, wind-down and wake timers.
- Plain-words requests ("play something calmer", "fade out in 20 minutes"), shown back to you as a plan before it arms. Rules-based by default. The daemon can optionally use a local model. The terminal clients send requests to the Claude CLI if it is on your PATH, so keep it off PATH, or build without the `cc` feature, if you want everything local.
- Undo for what you asked the DJ to do (in memory, while the queue is as it left it).
- Endless radio from a song, album or artist, through your own library.
- An offline mirror of the queue, with a plain count of what is on disk.
- One key keeps the last few minutes of an internet radio stream.
- Scrobbling, favourites, MPRIS, GNOME Activities search.

Limits: there is a Nix flake and a NixOS / Home-Manager module, and no Docker image yet. Measured audio features (BPM, energy) are an optional batch that only runs on AC power. Licence is FSL-1.1-MIT: source-available, each release becomes MIT after two years.

Repo, screenshots and setup: https://github.com/FamiliarTools/hypodj

Feedback from other Navidrome users is what I am after.

(HypoDJ is a Familiar Tools and Abicoca Labs project.)
```
Image: gallery of `Screenshots/queue-view.png`, `Screenshots/dj-view.png`, `Screenshots/search-view.png`.

Not verified: whether a Docker image is wanted is the first question this sub will ask; there is none.

### r/navidrome

Rules that apply (verify on the day): small, friendly sub. Announcements of clients that work with Navidrome are on topic. Disclose authorship, one post, answer questions.

Title:
```
I built HypoDJ, a player for Navidrome that any MPD client can drive
```

Body:
```
HypoDJ is a daemon that talks OpenSubsonic to your Navidrome and MPD to your clients, so ncmpcpp, mpc, or its own terminal UI all work against your library. I made it and use it every day.

The Navidrome parts: browse and search3, starred songs, albums and artists, scrobbling, saved internet radio stations (it names a raw stream from the station you saved), album art over MPD, and an offline mirror of the queue. Find ranks results by exact match first, then by what you play and star, using Navidrome's own counters.

On top: fades instead of cuts, sleep and wind-down, endless radio from any song, album or artist, and requests in plain words that are shown back before they run, and undo for what you asked.

One thing I learnt along the way: every permanent download failure in my offline mirror was a wrong `size` in the Navidrome index, not a network fault. It now accepts the length the server actually serves. (docs/research/offline-download-failures.md)

https://github.com/FamiliarTools/hypodj

(A Familiar Tools and Abicoca Labs project.)
```
Image: gallery of `Screenshots/dj-view.png`, `Screenshots/queue-view.png`, `Screenshots/search-view.png`.

### r/rust

Rules that apply (verify on the day): project posts are welcome when the Rust angle is real; the weekly "What's everyone working on" thread is the alternative for smaller things. Link the source. No low-effort self-promotion.

Title:
```
HypoDJ: an MPD server in Rust that plays from OpenSubsonic through libmpv, with fades held to a few invariants
```

Body:
```
I wrote HypoDJ to replace a mopidy + mopidy-subidy stack with one Rust process. It is a hand-rolled MPD text-protocol server (idle push, binary albumart, stickers, playlists, enough for ncmpcpp) over an OpenSubsonic client and a libmpv actor.

A few things that might interest people here:
- Fades share one tokio slot. A manual volume change cancels the running fade and applies its mutation under the same lock, and the fade's end is epoch-guarded, so a fade from another connection cannot slip in between.
- The std Mutex on player state is never held across an .await.
- End-of-file and queue advance go over a lossless channel, never a broadcast that can drop.
- Every timed path (fades, timers, the plan executor) runs on a fake clock in tests with start_paused, never the wall clock.
- Plain-words requests become a typed, validated Plan IR. A local model (llama.cpp, optional feature) can only propose a plan whose words and numbers appear in the request, and it is shown before it runs.
- One file touches the OpenSubsonic wire types, so the blast radius of an API change is one file.

The workspace also has a ratatui TUI, a CLI, an MCP server and a zbus GNOME search provider, none of which link libmpv.

https://github.com/FamiliarTools/hypodj (FSL-1.1-MIT, MIT after two years). A Familiar Tools and Abicoca Labs project.
```
Image: optional, `Screenshots/dj-view.png`.

### r/NixOS

Rules that apply (verify on the day): sharing your own flakes and modules is on topic. Show the Nix, not only the app.

Title:
```
HypoDJ: a music daemon with one services.hypodj module for both NixOS and Home-Manager
```

Body:
```
I package and run my music player, HypoDJ, entirely through Nix, and the module might be useful as an example or as a player.

    nix run github:FamiliarTools/hypodj#dj

    services.hypodj = {
      enable = true;
      server.url = "https://navidrome.example.com";
      server.username = "you";
      server.passwordFile = config.sops.secrets."hypodj/password".path;
    };

The same module imports as a NixOS or a Home-Manager module. The password is read at service start into a 0600 runtime config, never into the store. The service is headless by default (audio = "null") until you tell it to own the speakers.

The optional audio-analysis batch is a systemd timer that runs at idle priority, capped at two cores and 4 GB, only on AC power, and catches up after the laptop wakes. The optional local language model is pinned by hash as .#nl-model.

What it is: an MPD-compatible player for Navidrome / OpenSubsonic with fades instead of cuts, sleep and wind-down, and plain-words requests shown before they run.

https://github.com/FamiliarTools/hypodj

(A Familiar Tools and Abicoca Labs project.)
```
Image: none.

### r/commandline

Rules that apply (verify on the day): CLI and TUI tools are on topic; show it in use. Disclose authorship.

Title:
```
dj-gui and djc: a terminal jukebox for your own music server, vim keys, plain-words requests
```

Body:
```
HypoDJ's terminal side, which I wrote:

- dj-gui: a ratatui jukebox. Now-playing strip that stays in sight, queue, album cover grid drawn in cells, incremental find with matches underlined, vim keys, a : command line.
- djc: bare djc prints what is playing. djc next, djc vol 40, djc radio. Anything else is a request in plain words, shown as a plan before it runs: djc "play something calmer".
- dj: one name to type. Opens the TUI on a terminal with no arguments, acts as djc otherwise.

Both speak MPD over TCP to the HypoDJ daemon, which plays from Navidrome or any OpenSubsonic server. ncmpcpp and mpc work too.

https://github.com/FamiliarTools/hypodj

(A Familiar Tools and Abicoca Labs project.)
```
Image: `Screenshots/search-view.png`, then `Screenshots/dj-view.png`.

### Not posted to

- r/unixporn: its posts are desktop screenshots with a required title format and a dotfiles link. HypoDJ is an app, not a rice. Skip.
- r/mpd: tiny and mostly support questions. Optional, with the r/commandline text.

---

## Hacker News

Rules that apply: Show HN is for something people can run or try; title starts with "Show HN:"; no marketing language in the title; the author posts the first comment with the backstory and stays to answer. Do not ask anyone to upvote. Expect the FSL licence to be questioned; answer it plainly.

Title:
```
Show HN: HypoDJ - an MPD server for your music library that fades, not cuts
```

URL: `https://github.com/FamiliarTools/hypodj`

First comment:
```
I wrote this to replace mopidy + mopidy-subidy with one process. HypoDJ speaks the MPD protocol to clients (ncmpcpp, mpc, its own TUI and CLI) and plays from Navidrome or any OpenSubsonic server through libmpv.

The idea behind it: the player should act like a DJ reading the room. It acts only on what it actually knows, stays out of sight while it is right, and shows what it did the moment you ask.

In practice that turned into a few rules. Pause, skip and resume fade rather than cut. Volume moves like a fader. A request in plain words ("fade out in 20 minutes") becomes a typed plan that is shown to you before it arms. That is rules-first; an optional local model in the daemon can only propose plans whose words and numbers appear in your request, and the terminal clients can also ask the Claude CLI if it is installed. Every action you ask for is journaled with what it did and can be undone while the queue is still as it left it, and an undo only puts back what that one action took away. The autonomous parts (end-of-song advance, autofill, scrobbling) are not undoable.

Other parts: endless radio walking your own library, an offline mirror, and a "mark" key that keeps the last few minutes of an internet radio stream by dumping what mpv already holds in RAM (about 6 ms, no network). The file name only claims what was proved: a time window, never an artist and title it cannot back.

What is not there yet: measured audio features are an optional batch (AC power only), the GTK and Qt apps are early, and there is no Docker image. Install is via a Nix flake.

The licence is FSL-1.1-MIT: you can use and modify it for anything except a competing commercial product, and each release becomes MIT two years after it ships.

HypoDJ is made by Familiar Tools and Abicoca Labs together; I am the author.
```

---

## Mastodon / Bluesky

Bluesky has a 300-character limit; the Bluesky text below fits. Mastodon can take the longer one. Add hashtags on Mastodon only (they are how people find posts there): #Navidrome #SelfHosted #Rust #MPD.

Mastodon:
```
I built HypoDJ, a music player for your own library that tries to act like a DJ reading the room.

Ask in plain words, it shows you the plan before it runs. Pause and skip fade instead of cutting. Sleep and wind-down built in. What you asked it to do, you can undo.

Plays from Navidrome. Any MPD client works.

https://github.com/FamiliarTools/hypodj

A Familiar Tools and Abicoca Labs project.

#Navidrome #SelfHosted #Rust #MPD
```

Bluesky:
```
I built HypoDJ: a player for your own Navidrome that acts like a DJ reading the room. Plain-words requests, shown before they run. Fades instead of cuts. Undo for what you asked. Any MPD client works. A Familiar Tools and Abicoca Labs project.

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

Up here the evenings are long and quiet. I wanted the music to know that. To get calmer as the night goes, to fade out when I fall asleep, to not jump at me when I press pause.

So I built a player that works out of sight. I ask in plain words, "something calmer", "fade out in twenty minutes", and it tells me what it understood before it does it. Nothing cuts, everything fades. If it gets my ask wrong, I undo it.

It plays my own library, from my own machines. When the internet drops, the queue is already on disk.

(HypoDJ is a Familiar Tools and Abicoca Labs project. Source at github.com/FamiliarTools/hypodj.)
```
Image: `Screenshots/dj-view.png`.

