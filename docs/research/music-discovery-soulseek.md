# Music discovery into Soulseek

Date: 2026-11-30
Status: complete

## Summary

The tool Guilherme remembered is almost certainly Explo (github.com/LumePart/Explo, MIT, in nixpkgs): it takes ListenBrainz weekly recommendations, downloads them through slskd or YouTube, and builds Navidrome playlists. It is now deployed on canned (os-configurations PR #283).

## Candidates

| Tool | Discovers from | Downloads via | nixpkgs |
| --- | --- | --- | --- |
| Explo | ListenBrainz Weekly Exploration, Jams, Fresh Releases | slskd, YouTube, Lidarr | yes |
| Soularr | Lidarr wanted list (no discovery) | slskd | no |
| navidrome-listenbrainz-jams | ListenBrainz feeds | slskd, yt-dlp | no |
| Soulbeet, SoulSync, re-command, Octo | Last.fm / ListenBrainz | slskd and others | no |

## Finding that matters more

Explo is only as fresh as ListenBrainz. Guilherme's last listen there is 2026-02-03: hypodj scrobbles to Navidrome fine, but Navidrome stopped forwarding, most likely because its per-user ListenBrainz link was lost in the host move. Re-link it in Navidrome's Personal settings.

## Recommendations

- Re-link ListenBrainz in Navidrome before judging Explo's picks.
- New downloads reach hypodj's similar-song and audio-feature picks with no hypodj change.
