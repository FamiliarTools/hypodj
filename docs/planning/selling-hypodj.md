# Selling HypoDJ

Status: draft
Created: 2026-11-30
Updated: 2026-11-30

## Context

HypoDJ is sold as a support stream for ongoing work: experimentation, research, and keeping it at the front of music players and OpenSubsonic daemons. In Guilherme's words: "Freedom to listen to your music, should not mean you don't get the latest and greatest of experience."

## Decisions so far (Guilherme, 2026-11-30)

| Question | Answer |
| --- | --- |
| Price shape | Both: a one-off pay-what-you-want purchase (floor plus slider) and a monthly supporter tier |
| Seller on invoices | Familiar Tools, one Polar.sh organisation for all his apps |
| Where | hypodj.familiartools.tech, a Familiar Tools & Abicoca Labs co-production |

## What the buyer pays for

- The work: the built app, the updates, the research. Not permission.
- Source stays open to read and run under FSL-1.1-MIT; each release becomes MIT two years later. FSL forbids competing commercial use, which is the real moat.
- The mood-analysis models (Essentia, CC BY-NC-SA) are never in the paid bundle. They stay a separate optional download under their own licence.
- The local model engine (`spirivia-gpud`, AGPL) is a separate install, never bundled (see [ADR 0003](../decisions/0003-local-model-through-shared-engine.md)).

## Payments

- Polar.sh is merchant of record for cards: it collects and remits EU VAT and issues invoices.
- Anything off Polar (crypto, bank transfer) leaves the VAT to Guilherme.
- Reuse Spirivia's site pieces by copying (slider, waitlist, server-side checkout, Cloudflare Workers). No third-party requests from the page.

## Copy rules

- Stories, not feature lists: the page should change the reader.
- Never ship internal names. "mir" becomes "it listens to your library and learns how each song sounds"; the journal becomes "it tells you why it played that, and you can undo it".

## Open questions

- Floor price and monthly amount (the site draft proposes them).
- Whether a personal user downloading the non-commercial models from a paid app is fine.
- Polar org, products, DNS and deploy are Guilherme's steps.
