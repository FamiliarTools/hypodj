# 0004. The cover store keeps only what the server says may be kept

Status: accepted

## Context

Observed 2026-12-03: the on-disk cover store (`cover_store.rs`) persisted
Navidrome's "no art" placeholder (69228-byte WEBP, sha1 prefix f6ca6db40f46). An
album fetched while it had no art stayed blank forever after cover.jpg was added
and Navidrome rescanned, because nothing ever revalidates a disk entry.

All Navidrome cover keys go through one function, `cover_bytes`, as
`cover/<id>`; the shapes differ only because the id is whatever the server put in
`coverArt`: `mf-<song>[_<hex>]` for songs, `al-<album>_<hex>` for albums,
`dc-<album>:<disc>` for multi-disc albums, and the bare song id when a song has
NO `coverArt` (the `unwrap_or(song id)` fallback in `albumart` and the prefetch).

## Premise tested: "the coverArt id is versioned by the art"

NOT VERIFIED, live against navidrome.skyisnt.blue on 2026-12-03:

- "Chamber Music Society" had cover.jpg rewritten and rescanned at ~20:10. At
  20:28 `getAlbum` still returns song coverArt
  `mf-38aMF3TGRPMWu9ddL2Ped2_b00a9ed42829dd58`, byte-identical to the stale cache
  key. The `_<hex>` is shared by many songs of the album, and some songs carry no
  suffix at all (`mf-1IJVj99q4dOYlOkbISlpxc`). The id did not change with the art.
- `getCoverArt` for that same id now returns real art (173225-byte JPEG), so the
  server serves new bytes under the old id.
- Of the entries left on disk, 21 were the placeholder: 18 bare song ids (songs
  with `coverArt: null`) and 3 `dc-` ids. `dc-7fID4WotECBxqirttbyMK9:2` was the
  placeholder on disk but is real art on the server now (148185 bytes).

So rekeying by coverArt id would change nothing: it already is the key.

What the server DOES say, on every response:

- real art: `cache-control: public, max-age=31536000, immutable`, an `etag`
- the placeholder: `cache-control: no-store`

## Decision

Honour the server's own `Cache-Control`. `SubsonicClient::cover_art_fetch`
returns the bytes plus `cacheable` (false for `no-store`, `no-cache`,
`max-age=0`; true when the header is absent, keeping the old behaviour for other
servers). `cover_bytes` writes only cacheable bytes to memory-for-10-minutes and
disk; a `no-store` answer goes to a separate 16-entry, 30-second memory cache
that exists only so one client's run of `albumart` offset chunks does not refetch
per chunk. Third-party (`remote/`) covers keep their old path.

The disk format magic goes from `HDJCOVER1` to `HDJCOVER2`. Nothing in a v1 file
says whether it is a placeholder, so every v1 entry becomes a miss: each cover is
refetched once and rewritten in place (same key, same filename, overwritten by the
rename). A v1 file whose key is never asked for again ages out through the budget
sweep (256 MiB, oldest first, `.cov` only), as any cold entry does.

## Rejected

- **Rekey by coverArt id.** Already the key; the id is not versioned (above).
- **Sniff the placeholder by size or hash.** Breaks on any Navidrome upgrade
  that changes the image, and is a guess where the server states the answer.
- **A TTL / revalidation on every disk entry.** Spends a request per cover per
  period to catch what is, per the server's own `immutable`, the placeholder
  case only; the header removes the case at the source.
- **Purge only the known-placeholder v1 entries.** Needs the sniff above.

## Still open

Real art REPLACED by different real art under the same id: Navidrome labels the
old bytes `immutable` with the same id and etag, so neither hypodj nor a browser
can notice. That is a Navidrome versioning gap, not something this store can fix
without per-entry revalidation, and it is not the reported bug.

## Gates (2026-12-03)

- red first: the new test with the `no-store` branch disabled failed with
  `assertion left == right failed: the placeholder never reached disk`
- `nix develop --command cargo build -j4 --workspace`:
  `Finished dev profile [unoptimized + debuginfo] target(s) in 12m 23s`
- `nix develop --command cargo test -j4 --workspace`: every suite `ok`,
  hypodj-core `1228 passed; 0 failed; 48 ignored`
- `nix build .#hypodj --cores 4 --max-jobs 1`: built; its sandbox doCheck ran
  `test result: ok. 1228 passed; 0 failed; 48 ignored` and reached installPhase
- live, isolated daemon on 127.0.0.1:6697 (`HYPODJ_AUDIO=null`, MPRIS off,
  store off, throwaway state dir), MPD `albumart`:
  - `song/38aMF3TGRPMWu9ddL2Ped2` (Chacarera): 173225 bytes, JPEG `ffd8ffe0`,
    sha1 579ad0310f99; second request 1ms
  - `song/6OWWmlcU6kQJWtmVf6E0vA` (no art): 69228 bytes, placeholder
    f6ca6db40f46, served but NOT written: the covers dir held only one file,
    whose header is `HDJCOVER2` / `cover/mf-38aMF3TGRPMWu9ddL2Ped2_b00a9ed42829dd58`
  - after a daemon restart: `cover store open ... bytes=173284`, the same 173225
    bytes served, and the entry's atime advanced (1796331677 to 1796331692),
    which `CoverStore::get` sets only on a decoded hit: a disk hit
