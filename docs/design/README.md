# Design

Living documents: architecture, system specs, technical exploration. Updated as
understanding evolves, unlike the dated snapshots in `../research/`.

- [hypodj offline store: final design](offline-audio-store.md) - the on-disk audio store: validity model, commit protocol, reconciler, eviction.
- [A question gets an answer](questions.md) - why questions route to the daemon before any translator, and the offline album view.
- [The offline store's user-facing surface](offline-store-user-surface.md) - what the badge and `dj store` may say, and the width constraint that governs it.
- [Attention and detail: the hint and info system](attention-and-detail.md) - dwell-driven cover peek and the `i` detail card; depth as a derived value, not an event.
- [Implementation plan: the hint and info system](attention-and-detail-plan.md) - the nine sequenced steps, each independently shippable, with the observation that proves each one landed.
- [Audio capture from a stream: rewind, do not record](audio-capture.md) - the tape, and why it is a rewind buffer rather than a recorder.
- [Continuous identification](continuous-identify.md) - why the always-on layer is substrate and the press is the feature.
- [Beyond: reaching past the shelf](discovery-beyond.md) - discovery outside the owned library.
- [LibSearch: a first-class Find tab for the HypoDJ TUI](tui-find-tab.md) - the Find tab design.
- [Waveform visualizer](waveform-visualizer.md) - the music-responsive HUD wave.
- [Smart lists: shelves the library already knows](smart-lists/README.md) - fixed system-named shelves (offline, arcs, lanes) replacing the raw getAlbumList2 lists; synthesis of three candidates.
- [Support and feedback: how HypoDJ asks](support-and-feedback.md) - one mention ever, honour-system supporters, feedback drafted locally and sent by the person's own mail or browser.
