# Decisions

Architecture Decision Records. Numbered, write-once, never deleted - superseded
by a later ADR instead.

- [0001. The user sets the offline cache size from the app, not from config](0001-user-settable-cache-limit.md) - proposed. Why a runtime limit beats a config key, and what it costs in reproducibility.
- [0002. The continuation walk matches the shape of what is playing](0002-album-shaped-continuation.md) - accepted. Why album mode is derived from the queue's own shape instead of a setting or a flag.
- [0003. The natural-language fallback runs on the shared local engine](0003-local-model-through-shared-engine.md) - accepted. Why hypodj borrows the shared local GPU inference daemon (gpud) instead of holding its own model.
- [0004. The cover store keeps only what the server says may be kept](0004-cover-store-honours-server-cacheability.md) - accepted. Why the "no art" placeholder never reaches disk, and why rekeying by coverArt id would not have fixed it.
- [0005. Natural language announces, then acts](0005-announce-then-act.md) - proposed. Why the daemon says what it will do and when and then does it, with a no from any surface winning, instead of waiting for a confirm.
