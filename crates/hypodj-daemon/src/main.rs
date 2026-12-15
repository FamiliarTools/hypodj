//! hypodj daemon entrypoint.
//!
//! FOUNDATION wiring: load config, build the Subsonic client and greet the server,
//! then start the MPD server bound to config.mpd.bind.
//!
//! OFFLINE-TOLERANT STARTUP: the server greet is a WARN, never fatal (see
//! [`greet_server`]) - hypodj's own MPD surface does not depend on the music
//! server being awake.
//!
//! Default bind is 127.0.0.1:6600, the standard MPD port (`[mpd].bind`).

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use hypodj_core::config::Config;
use hypodj_core::handler::HypodjHandler;
use hypodj_core::mpd::MpdServer;
use hypodj_core::subsonic::SubsonicClient;

const USAGE: &str = "\
hypodj - MPD-speaking OpenSubsonic client daemon

USAGE:
    hypodj [CONFIG]

ARGS:
    CONFIG    Path to the TOML config (default: ./hypodj.toml when it exists,
              else $XDG_CONFIG_HOME/hypodj/config.toml, else
              ~/.config/hypodj/config.toml; `djc setup` writes the latter)

    The [server] password is read from, in order: a plain `password`, a
    `password_file` (mode 0600), or the OS keyring when
    `password_source = \"keyring\"` (service \"hypodj\", account
    \"<username>@<url>\").

ENV:
    HYPODJ_AUDIO    \"null\" (default, headless ao=null) or \"device\" (real output)
    HYPODJ_SIMILAR_ON   the old opt-in to ListenBrainz similar picks (sends
                        MusicBrainz ids to labs.api.listenbrainz.org); still
                        honoured, but `djc egress enable listenbrainz` is the switch
    HYPODJ_SIMILAR_OFF  similar sources to skip: navidrome,embedding,listenbrainz
                        (wins over HYPODJ_SIMILAR_ON and the consent file)
    HYPODJ_EGRESS_DIR   directory of the egress consent file (egress.toml);
                        default: next to the default config.toml

EGRESS:
    Nothing leaves the machine except to your own servers and the places you
    choose until you turn a path on: `djc egress` lists them, and the `egress`
    MPD command reports what this running daemon may reach.
    RUST_LOG        tracing filter (default: info)

OPTIONS:
    -h, --help       Print this help and exit
    -V, --version    Print version and exit";

/// The config path when none is given: `./hypodj.toml` when it exists (the
/// historical default, kept for dev checkouts), else the per-user path `djc setup`
/// writes and the packaged service units read.
fn default_config_path() -> PathBuf {
    let legacy = PathBuf::from("hypodj.toml");
    if legacy.exists() {
        return legacy;
    }
    hypodj_setup::paths::default_config_path_from_env().unwrap_or(legacy)
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> anyhow::Result<()> {
    // Tiny hand-rolled flag handling: keep argv[1] as the config path, but treat
    // the standard --help/--version flags specially. No arg-parser dependency.
    if let Some(arg) = std::env::args().nth(1) {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            "-V" | "--version" => {
                // Enriched display version: base semver + commits-since-tag +
                // git short hash on source builds (bare semver otherwise).
                println!(
                    "hypodj {}",
                    hypodj_build_info::version(
                        env!("CARGO_PKG_VERSION"),
                        option_env!("HYPODJ_BUILD_INFO"),
                    )
                );
                return Ok(());
            }
            _ => {}
        }
    }

    // `opensubsonic` logs every request URL at DEBUG ("GET http://..?u=..&t=..&s=.."),
    // auth query included, and the HTTP stack (`reqwest`, `hyper`, ...) may echo
    // URLs at DEBUG/TRACE too. Appending `target=info` directives to the EnvFilter
    // is NOT enough: a more specific user directive (`opensubsonic::client=debug`)
    // wins over it. So the cap is a separate per-layer filter that no RUST_LOG can
    // reach. Our own errors are redacted at `subsonic.rs`.
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| "info".into());
    tracing_subscriber::util::SubscriberInitExt::init(log_subscriber(filter, std::io::stderr));

    let cfg_path = std::env::args().nth(1).map(PathBuf::from).unwrap_or_else(default_config_path);
    let cfg = match Config::load(&cfg_path) {
        Ok(c) => c,
        Err(hypodj_core::config::ConfigError::Io(p, e)) if e.kind() == std::io::ErrorKind::NotFound => {
            anyhow::bail!("no config at {p}; run `djc setup` (or `dj-gui`) to write one");
        }
        Err(e) => return Err(e.into()),
    };

    // `connect` is pure construction (URL + auth + a bounded HTTP client) and never
    // touches the network, so it fails only on genuinely broken config.
    let mut client = SubsonicClient::connect(&cfg.server)?;
    let server_online = greet_server(&mut client, &cfg.server.url).await;
    let client = std::sync::Arc::new(client);

    // Spawn the real mpv-backed player actor behind the same PlayerHandle.
    //
    // AudioOut is chosen from HYPODJ_AUDIO: "null" (default) keeps playback
    // fully headless (ao=null) - what the Phase-2 dev/validation run uses so the
    // user's speakers are never touched while mopidy still owns real output;
    // "device" opens the real device (Phase-4 cutover). If libmpv is missing at
    // runtime, spawn() logs and falls back to a NullPlayer actor rather than
    // panicking.
    use hypodj_core::player::{AudioOut, MpvPlayer};
    let audio = match std::env::var("HYPODJ_AUDIO").as_deref() {
        Ok("device") => AudioOut::Device,
        // `file:<path>` decodes to a WAV (headless proof path; no device). Any
        // other value (incl. "null"/unset) stays fully headless via ao=null.
        Ok(v) if v.starts_with("file:") => {
            AudioOut::File(PathBuf::from(v.trim_start_matches("file:")))
        }
        // `pipewire:<remote>` pins every deck (the music pair and the voice) to ONE
        // named PipeWire remote with no fallback: a private graph whose only sink is
        // recorded, so a live proof hears the real mix without a speaker anywhere. A
        // remote that does not exist fails closed.
        Ok(v) if v.starts_with("pipewire:") => {
            AudioOut::Pipewire(v.trim_start_matches("pipewire:").to_string())
        }
        _ => AudioOut::Null,
    };
    // A PAIR of decks, so a skip can actually overlap the two songs instead of ducking
    // between them. Costs a second idle mpv context; buys the only thing one context
    // cannot do at any volume. Degrades to a single deck on its own if the second
    // context will not build, and the handler then takes the dip path - so asking for
    // the pair is never a risk to playback.
    let (player, player_events) = MpvPlayer::spawn_pair(audio.clone());

    let handler = Arc::new(HypodjHandler::with_fade_config(
        client.clone(),
        player.clone(),
        cfg.fade.clone(),
    ));
    // End-of-queue continuation radio: register the configured station (a Navidrome
    // station name or an http(s) URL), or None to leave the feature off. The runtime
    // `continuation on|off` toggle (default OFF, persisted) still gates whether it fires.
    // The DJ voice: a third mpv context on the same output, with its own gain.
    if cfg.voice.enable {
        let voice = hypodj_core::voice::MpvVoice::spawn(&audio, cfg.voice.gain_db);
        handler.set_voice(voice, cfg.voice.clone());
        // Text lines are rendered by gpud. Resolved once; a socket that is absent now
        // is answered per line ("gpud unavailable"), never with another voice.
        match hypodj_core::tts::GpudTts::resolve_socket(cfg.voice.gpud_socket.as_deref()) {
            Some(sock) => {
                tracing::info!(socket = %sock.display(), "voice lines render with gpud");
                handler.set_speech(std::sync::Arc::new(hypodj_core::tts::GpudTts::new(sock)));
            }
            None => tracing::warn!("no gpud socket can be resolved; `voice say text` will refuse"),
        }
    }
    handler.set_continuation_station(cfg.continuation.station.clone());
    // End-of-queue continuation MODE (radio | autofill) + the autofill refill count.
    // Defaults to radio (back-compat: the station handoff above), so this is a no-op
    // unless `[continuation].mode = "autofill"` is set. Shares the ONE `continuation
    // on|off` arming toggle - mode only selects which mechanism fires at the drain.
    handler.set_continuation_mode(cfg.continuation.mode, cfg.continuation.autofill_count);
    handler.set_lookahead(cfg.continuation.lookahead);
    // Auto-identify (task bspk8v5): plumb the `[recognize]` config (auto toggle +
    // floor-clamped re-identify interval). Recognition sends an audio fingerprint to
    // Shazam, so it is the catalogued third-party path `identify`, OFF until turned on
    // (egress consent, or an explicit `auto = true`, mapped below). `auto` unset means
    // "auto-identify whenever identify is on"; `auto = false` keeps it to asks only.
    // ICY still wins when present, and the backoff + single-flight keep the Shazam
    // endpoint safe. The plan-timer wheel it arms on is wired below.
    handler.set_recognize_config(cfg.recognize.auto != Some(false), cfg.recognize.interval_secs);
    handler.set_stream_configs(cfg.streams.clone());
    handler.set_discovery(&cfg.discovery);
    handler.set_mood_volume(cfg.mood_volume.clone());
    // The handler's own Arc, WEAKLY: the `mark` gesture's no-ICY branch spawns a
    // one-shot recognition, and `tokio::spawn` needs an owned 'static handle the &self
    // MPD dispatch does not have. Weak so it can never keep the handler alive (the same
    // posture the store's server-back hook takes below).
    handler.set_self_ref(Arc::downgrade(&handler));
    handler.set_announce_config(cfg.announce.clone());
    // SERVER REACHABILITY on `status` (`X-Server`): seeded by the greet just made,
    // then kept current by a bounded heartbeat ping so a server that drops mid-song
    // is named within seconds, and one that returns is noticed without a restart.
    {
        use hypodj_core::reach::{self, Reach, ServerReach};
        let now = tokio::time::Instant::now();
        let slot = Arc::new(ServerReach::new(now));
        if server_online {
            slot.record(Reach::Online, now);
        }
        handler.set_server_reach(slot.clone());
        let probe_client = client.clone();
        tokio::spawn(reach::run(slot, hypodj_core::clock::TokioClock, move || {
            let c = probe_client.clone();
            async move { c.probe_reach().await }
        }));
    }

    // The fuzzy name index behind the searchall typo fallback: built in the
    // background (searchall is server-only until it lands), then rebuilt after a
    // rescan moves getScanStatus's count or every few hours.
    tokio::spawn(hypodj_core::fuzzy::run(
        handler.fuzzy_slot(),
        client.clone(),
        hypodj_core::clock::TokioClock,
    ));

    // The background scrobbler (feature 1) shares the SAME client. The director
    // spine feeds it every player event alongside the inline queue-advance.
    let scrobbler = Arc::new(hypodj_core::scrobble::Scrobbler::new(client.clone()));

    // P1 event/trigger substrate. `director::run` consumes the LOSSLESS player
    // event channel as its single spine consumer (scrobble + advance run inline
    // on it), and re-publishes the strictly-downstream DjEvent stream + the
    // level-triggered QueueSnapshot watch + the wall-clock timer source. The
    // returned runtime is held for the whole daemon lifetime; the P2 executor
    // will subscribe to its lossless edge triggers.
    let mut runtime = hypodj_core::director::run(
        hypodj_core::clock::TokioClock,
        handler.clone(),
        scrobbler.clone(),
        client.clone(),
        player_events,
    );

    // P2 plan executor. It consumes the LOSSLESS edge/WallClock trigger stream +
    // the lossy `Tick` broadcast (for live TimeRemaining arming), owns the shared
    // wall-clock timer source, and maps a fired plan action onto the P0 fade
    // primitive + the handler. Registered on the handler so the `plan` MPD command
    // arms/lists/cancels through it. The task runs for the daemon lifetime.
    {
        use hypodj_core::executor::Executor;
        use hypodj_core::plan::PlanId;
        let triggers = runtime.subscribe_triggers();
        let ticks = runtime.events.subscribe();
        let (imm_tx, imm_rx) = tokio::sync::mpsc::unbounded_channel::<PlanId>();
        handler.set_plan_timers(runtime.timers.clone());
        handler.set_plan_immediate_sink(imm_tx);
        Executor::spawn(
            handler.clone(),
            runtime.timers.clone(),
            hypodj_core::clock::TokioClock,
            triggers,
            ticks,
            imm_rx,
        );
        tracing::info!("P2 plan executor started");
    }

    // P3 OPTIONAL natural-language translator. Injected as a `dyn Translator` so
    // hypodj-core stays model-free. With the `llm` feature off (default) or no
    // model file present, the hybrid degrades to the deterministic Rules path +
    // a loud NotUnderstood (the offline / optional north star). If this injection
    // were skipped, `nl` would ACK NotAvailable.
    {
        use hypodj_core::nl::Translator;
        // `llm-llama` builds consult a local GGUF named by HYPODJ_NL_MODEL, and only
        // for asks the rules miss; an unset variable or a missing file stays
        // rules-only rather than failing the daemon.
        // `llm-gpud` builds ask the shared local GPU inference worker (gpud); it holds the
        // model, so the daemon loads nothing. Wired when its socket exists
        // (socket activation starts the worker on the first ask).
        // The meaning search asks the same gpud for query expansion and text
        // embeddings; unwired, it stays literal only.
        #[cfg(feature = "llm-gpud")]
        if let Some(b) = hypodj_nl::gpud::GpudBackend::open() {
            handler.set_meaning_brain(Arc::new(b));
            tracing::info!("meaning search: gpud");
        }
        #[cfg(feature = "llm-gpud")]
        let model = match hypodj_nl::gpud::GpudBackend::open() {
            Some(b) => {
                tracing::info!(socket = %b.socket().display(), "NL model: gpud");
                Some(Box::new(hypodj_nl::LlmTranslator::new(b)) as Box<dyn Translator>)
            }
            None => {
                tracing::warn!("gpud socket absent (or neither HYPODJ_GPU_SOCKET nor XDG_RUNTIME_DIR set); NL stays rules-only");
                None
            }
        };
        #[cfg(all(feature = "llm-llama", not(feature = "llm-gpud")))]
        // The model loads and evaluates its fixed prompt prefix on a side thread
        // at startup, so the first ask the rules miss is answered from the warm
        // cache instead of paying the load and the prefix (it queues behind the
        // warm-up if it arrives first).
        let model = std::env::var_os("HYPODJ_NL_MODEL").and_then(|p| {
            let backend = hypodj_nl::llama::LlamaBackend::open(&p);
            if backend.is_none() {
                tracing::warn!(path = ?p, "HYPODJ_NL_MODEL is not a file; NL stays rules-only");
            }
            backend.map(|b| {
                let b = Arc::new(b);
                let warm = hypodj_nl::LlmTranslator::new(b.clone());
                std::thread::spawn(move || match warm.warm() {
                    Ok(()) => tracing::info!("NL model loaded and prompt prefix cached"),
                    Err(e) => tracing::warn!(error = %e, "NL model warm-up failed; asks retry cold"),
                });
                Box::new(hypodj_nl::LlmTranslator::new(b)) as Box<dyn Translator>
            })
        });
        #[cfg(not(any(feature = "llm-llama", feature = "llm-gpud")))]
        let model: Option<Box<dyn Translator>> = None;
        let with_model = model.is_some();
        let translator: Arc<dyn Translator> = Arc::new(hypodj_nl::HybridTranslator::new(model));
        handler.set_translator(translator);
        tracing::info!(with_model, "P3 NL translator injected (rules fast-path, local model behind it when wired)");
    }

    // MPRIS (org.mpris.MediaPlayer2.hypodj) on the session bus: desktops get
    // now-playing + cover art + controls. Registered under the `.hypodj` bus name
    // so it NEVER conflicts with a running mopidy's `.mopidy`. If mpris.enable is
    // false, or there is no session bus (headless / no DBUS_SESSION_BUS_ADDRESS),
    // we log and skip - never fatal, and the MPD serve loop is unaffected.
    if cfg.mpris.enable {
        match hypodj_core::mpris::serve(
            handler.clone(),
            client.clone(),
            cfg.mpris.raise_command.clone(),
        )
        .await
        {
            Ok(server) => {
                tracing::info!("MPRIS server on org.mpris.MediaPlayer2.hypodj");
                tokio::spawn(hypodj_core::mpris::run_property_updates(server));
            }
            Err(e) => {
                tracing::warn!(error = %e, "MPRIS unavailable (no session bus?); skipping");
            }
        }
    } else {
        tracing::info!("MPRIS disabled by config");
    }

    // SMOOTH-RESTART wiring. Resolve the persistent state dir: an explicit
    // [restart].state_dir wins, else systemd's $STATE_DIRECTORY (set by
    // StateDirectory=), else resume is disabled (safe cold start). This is NEVER
    // the RuntimeDirectory (/run tmpfs is wiped on stop, defeating SIGKILL
    // resume).
    let state_dir: Option<PathBuf> = cfg
        .restart
        .state_dir
        .clone()
        .or_else(|| {
            std::env::var_os("STATE_DIRECTORY").and_then(|v| {
                // STATE_DIRECTORY may be a colon-separated list; take the first.
                let s = v.to_string_lossy();
                let first = s.split(':').next().unwrap_or("");
                if first.is_empty() {
                    None
                } else {
                    Some(PathBuf::from(first))
                }
            })
        });
    let resume_enabled = state_dir.is_some();

    // MEASURED AUDIO FEATURES. Read-only: the offline `hypodj-mir` batch writes
    // `<dir>/<song_id>.json`; the daemon only loads them (and re-reads on change),
    // so a song never analysed keeps the metadata heuristic.
    if cfg.features.enable {
        if let Some(dir) =
            cfg.features.dir.clone().or_else(|| state_dir.as_ref().map(|d| d.join("features")))
        {
            // The first scan reads every file: off the runtime's workers.
            let d = dir.clone();
            let fs = tokio::task::spawn_blocking(move || {
                hypodj_core::features::FileFeatureStore::open(d)
            })
            .await?;
            tracing::info!(dir = %dir.display(), measured = fs.count(), "audio features");
            handler.set_feature_store(Arc::new(fs));
        }
    }

    // THE SIMILAR LADDER (hypodj_core::similar): rung 3 is ListenBrainz, cached per
    // seed under <state_dir>/listenbrainz. It is the one rung that sends data off the
    // machine (a MusicBrainz id per ask), so it is a catalogued third-party path
    // (`listenbrainz`, docs/design/egress.md): the rung passes the egress gate at
    // every ask, so `djc egress enable listenbrainz` reaches this process without a
    // restart. The client is always built (building it sends nothing).
    // HYPODJ_SIMILAR_ON=listenbrainz is the OLD opt-in: honoured, reported as "on
    // (from environment)". HYPODJ_SIMILAR_OFF switches rungs off (`navidrome`,
    // `embedding`, `listenbrainz`) and wins over everything, the consent file included.
    let (off, unknown) =
        hypodj_core::similar::Off::parse(&std::env::var("HYPODJ_SIMILAR_OFF").unwrap_or_default());
    if !unknown.is_empty() {
        tracing::warn!(?unknown, "HYPODJ_SIMILAR_OFF: unknown rung names ignored");
    }
    let (on, unknown) =
        hypodj_core::similar::On::parse(&std::env::var("HYPODJ_SIMILAR_ON").unwrap_or_default());
    if !unknown.is_empty() {
        tracing::warn!(?unknown, "HYPODJ_SIMILAR_ON: only `listenbrainz` can be opted in; others ignored");
    }
    {
        use hypodj_setup::egress::{self, Source};
        let mut legacy = egress::Legacy::default();
        if off.listenbrainz {
            legacy.off.insert(egress::LISTENBRAINZ, Source::Environment);
        } else if on.listenbrainz {
            legacy.on.insert(egress::LISTENBRAINZ, Source::Environment);
        }
        // `[recognize] auto = true` written OUT LOUD is an old opt-in to identify;
        // the old default (no `[recognize]`, or no `auto` key) is not.
        if cfg.recognize.auto == Some(true) {
            legacy.on.insert(egress::IDENTIFY, Source::Config);
        }
        // The paths that exist only when configured: the daemon alone reads the config,
        // so its view is the one every surface shows.
        let mut configured = std::collections::BTreeMap::new();
        configured.insert(egress::TRASH_DOOR, hypodj_core::trash::Door::from_config(&cfg.acquire.door).is_some());
        let gk = egress::Gatekeeper { file: egress::file_from_env(), legacy, configured };
        let st = gk.status("daemon");
        let on: Vec<&str> = st.rows.iter().filter(|r| r.gated && r.on).map(|r| r.id.as_str()).collect();
        tracing::info!(file = ?st.file, on = ?on, "egress: third-party paths turned on");
        if let Some(e) = &st.error {
            tracing::warn!(error = %e, "egress: consent file unreadable; every third-party path is off");
        }
        handler.set_egress(gk);
    }
    if off != hypodj_core::similar::Off::default() {
        tracing::info!(?off, "similar rungs switched off");
    }
    handler.set_similar_off(off);
    handler.set_listenbrainz(Arc::new(hypodj_core::listenbrainz::ListenBrainz::new(
        state_dir.as_ref().map(|d| d.join("listenbrainz")),
        handler.egress(),
    )));

    // OFFLINE AUDIO STORE. Root: an explicit [store].dir wins, else
    // <state_dir>/store; with neither, the store is disabled with a warn (resume's
    // posture - never fatal). Opened and REGISTERED BEFORE resume::load/restore
    // below, so a restored queue can already resolve to local bytes, and the
    // reconciler is spawned next to the checkpoint loop.
    // `remove` / `restore` find files inside [acquire].library_dir and move them
    // through the NAS door ([acquire.door]); they re-check
    // disjointness from the store dir (configured, whether or not it opens) on
    // every call.
    handler.set_library(
        cfg.acquire.library_dir.clone(),
        cfg.store.dir.clone().or_else(|| state_dir.as_ref().map(|d| d.join("store"))),
        hypodj_core::trash::Door::from_config(&cfg.acquire.door),
    );
    if cfg.store.enable {
        let store_root = cfg
            .store
            .dir
            .clone()
            .or_else(|| state_dir.as_ref().map(|d| d.join("store")));
        match store_root {
            None => tracing::warn!(
                "offline store enabled but no directory resolves (set [store].dir or [restart].state_dir); running without it"
            ),
            Some(root) => {
                match hypodj_core::store::AudioStore::open(root.clone(), cfg.store.clone()) {
                    Ok(store) => {
                        let store = Arc::new(store);
                        handler.set_audio_store(store.clone());
                        // THE SERVER-BACK EDGE: the reconciler fires this after any pass
                        // whose getStarred2 succeeded, which is exactly when the id-only
                        // placeholders an OFFLINE restore installed can finally be filled
                        // in. A Weak so the hook can never keep the handler alive, and a
                        // spawn so the (cosmetic, network-bound) refresh never sits inside
                        // the reconciler's pass.
                        let weak = Arc::downgrade(&handler);
                        store.set_server_back_hook(Arc::new(move || {
                            if let Some(h) = weak.upgrade() {
                                tokio::spawn(async move {
                                    h.refresh_restore_placeholders().await;
                                });
                            }
                        }));
                        // The ONE owner of every store mutation, for the daemon's
                        // lifetime: interval full passes plus light passes on the
                        // handler's kicks (window changes, skip pins, star flips).
                        let source = Arc::new(hypodj_core::store::SubsonicPinSource::new(
                            client.clone(),
                            cfg.store.pin_starred,
                            hypodj_core::clock::TokioClock,
                        ));
                        tokio::spawn(hypodj_core::store::run(
                            store,
                            source,
                            hypodj_core::clock::TokioClock,
                        ));
                    }
                    Err(e) => tracing::warn!(
                        root = %root.display(),
                        error = %e,
                        "offline store unavailable; running without it"
                    ),
                }
            }
        }
    } else {
        tracing::info!("offline store disabled by config");
    }

    // THE COVER STORE: cover-art bytes on disk, a SIBLING of `store/` for the same
    // structural reason the tape is one (the audio store's reconciler deletes
    // everything in its own root that is not a valid cached song). No config section
    // and no enable flag: it is pure derived data with a fixed budget, losing it costs
    // a re-fetch, and the failure posture is the rest of this block's - a warn, then
    // run without it (covers then come from the memory cache and the network, exactly
    // as they did before).
    if let Some(dir) = state_dir.as_ref().map(|d| d.join("covers")) {
        match hypodj_core::cover_store::CoverStore::open(
            dir.clone(),
            hypodj_core::cover_store::DEFAULT_MAX_BYTES,
        ) {
            Ok(covers) => {
                tracing::info!(dir = %dir.display(), bytes = covers.bytes(), "cover store open");
                handler.set_cover_store(Arc::new(covers));
            }
            Err(e) => tracing::warn!(
                dir = %dir.display(),
                error = %e,
                "cover store unavailable; covers will be fetched per session"
            ),
        }
    }

    // THE HEARD LEDGER. Root: an explicit [heard].dir wins, else <state_dir>/heard -
    // the same shape the store root uses, and deliberately NOT inside `store/`, whose
    // reconciler owns its directory exclusively and deletes everything in it that is not
    // a valid cached song. With neither, the ledger is disabled with a warn (resume's
    // posture: never fatal). Spawned BEFORE the MPD bind so the very first ICY title of
    // the session is already recorded.
    if cfg.heard.enable {
        let heard_root = cfg
            .heard
            .dir
            .clone()
            .or_else(|| state_dir.as_ref().map(|d| d.join("heard")));
        match heard_root {
            None => tracing::warn!(
                "heard ledger enabled but no directory resolves (set [heard].dir or [restart].state_dir); listening will not be recorded"
            ),
            Some(root) => {
                let ledger = hypodj_core::heard::spawn_heard_ledger(
                    root.clone(),
                    cfg.heard.keep_sessions,
                    cfg.recognize.interval_secs,
                );
                handler.set_heard_ledger(ledger, root.clone(), cfg.heard.dedupe_window_secs);
                // `tune` rows: one per stream tune-in and one when it is left, with the
                // seconds played and how the stream came to play (saved / suggested /
                // continuation / direct). What `heard report` splits by.
                hypodj_core::handler::HypodjHandler::spawn_tune_tracker(&handler);
                tracing::info!(dir = %root.display(), "heard ledger open");
            }
        }
    } else {
        tracing::info!("heard ledger disabled by config");
    }

    // STATION METADATA (task wxpnbso): what hypodj learned about each saved station (ICY
    // genre/description, heard artists/genres), persisted beside resume state so
    // `searchall` keeps finding a station by what it plays across restarts. With no
    // state dir it stays in memory (learned for this run only).
    // TASTE LANES (hypodj_core::taste): persisted beside the other state so they
    // serve from the first ask after a restart, and offline.
    if let Some(dir) = state_dir.as_ref() {
        handler.set_taste_path(dir.join("taste_lanes.json"));
    }

    if let Some(dir) = state_dir.as_ref() {
        let path = dir.join("station_meta.json");
        handler.set_station_meta(hypodj_core::station_meta::StationMetaStore::open(path.clone()));
        tracing::info!(path = %path.display(), "station metadata open");
    }

    // THE TAPE. Root: an explicit [tape].dir wins, else <state_dir>/tape - the same shape
    // the heard root uses, and a SIBLING of `store/` for the same structural reason: the
    // store's reconciler owns its directory exclusively and deletes everything in it that
    // is not a valid cached song, and its scan is non-recursive so a nested directory would
    // be invisible to the index while still sitting in that root. With neither, the tape is
    // disabled with a warn (resume's posture: never fatal, and `mark` behaves exactly as it
    // did without it).
    if cfg.tape.enable {
        let tape_root = cfg
            .tape
            .dir
            .clone()
            .or_else(|| state_dir.as_ref().map(|d| d.join("tape")));
        match tape_root {
            None => tracing::warn!(
                "tape enabled but no directory resolves (set [tape].dir or [restart].state_dir); marks will keep no audio"
            ),
            // mpv writes the dump file itself, and its flat command syntax C-unescapes
            // inside double quotes - so a root carrying a quote, a backslash or a newline
            // is MANGLED rather than merely risky. One check closes the class; running
            // without the tape beats handing mpv an ambiguous path.
            Some(root) if !hypodj_core::tape::root_is_safe(&root) => tracing::warn!(
                dir = %root.display(),
                "the tape directory contains a quote, backslash or newline, which mpv's command syntax would mangle; running without the tape"
            ),
            // OWNERSHIP, claimed once and before a single press can sweep. The tape's
            // eviction deletes by ABSENCE OF A PAIR, so pointed at a directory that is not
            // its own it destroys the contents on the first `mark`. Same guard, same
            // sentence shape and same non-fatal posture as the offline store's.
            Some(root) => match hypodj_core::tape::claim_ownership(&root) {
                Err(e) => tracing::warn!(
                    dir = %root.display(),
                    error = %e,
                    "the tape directory is not hypodj's to sweep; running without the tape"
                ),
                Ok(()) => {
                    handler.set_tape(
                        root.clone(),
                        cfg.tape.max_bytes,
                        cfg.tape.back_secs,
                        cfg.tape.max_secs,
                    );
                    tracing::info!(
                        dir = %root.display(),
                        max_bytes = cfg.tape.max_bytes,
                        "tape open; a mark keeps the sound"
                    );
                }
            },
        }
    } else {
        tracing::info!("tape disabled by config");
    }

    // PENDING PLANS. Wall-clock and recurring plans (a `wake daily 7:00`, a
    // `sleep 1h`) survive a restart; queue-anchored and short relative plans do
    // not (see hypodj_core::plan_store). Re-armed BEFORE the path is set so the
    // restore's own arms do not rewrite a half-restored file, then written once
    // to drop anything that did not come back.
    if let Some(dir) = &state_dir {
        let path = dir.join("plans.json");
        if let Some(file) = hypodj_core::plan_store::load(&path) {
            let n = handler.restore_plans(file);
            tracing::info!(restored = n, "pending plans restored");
        }
        handler.set_plans_path(path);
        handler.persist_plans();
    }

    if let Some(dir) = &state_dir {
        let path = dir.join("resume.toml");
        handler.set_state_path(path.clone());
        // Restore from the last checkpoint BEFORE serving: a Playing snapshot wakes
        // back into playback (queue rebuilt, seek, wake-ramp from silence); a
        // Paused/Stopped snapshot restores the queue + baseline volume and stays
        // stopped. A missing / corrupt / old file is a clean cold start (load()
        // returns None, never panics).
        if let Some(rs) = hypodj_core::resume::load(&path) {
            tracing::info!("resume state found; restoring");
            if let Err(e) = handler.restore(&rs).await {
                tracing::warn!(error = %e, "resume restore failed; continuing cold");
            }
        }
        // The store's server-back edge refreshes offline-restored rows; with NO store
        // nothing fires it, so a held session would show its saved metadata for the
        // life of the process. A bounded retry: one batch per minute (a batch stops at
        // the first transient failure, so a dead server costs one request), ending the
        // moment nothing is pending.
        if !handler.has_audio_store() && handler.restore_refresh_pending() > 0 {
            let h = handler.clone();
            tokio::spawn(async move {
                while h.restore_refresh_pending() > 0 {
                    tokio::time::sleep(Duration::from_secs(60)).await;
                    h.refresh_restore_placeholders().await;
                }
            });
        }
        // Best-effort checkpoint task: persists on state-EDGE events + a coarse
        // periodic elapsed refresh, so even an ungraceful SIGKILL resumes from the
        // last checkpoint.
        tokio::spawn(checkpoint_loop(
            handler.clone(),
            runtime.events.subscribe(),
            cfg.restart.checkpoint_secs.max(1),
            player.clone(),
        ));
    }

    let bind: SocketAddr = cfg.mpd.bind.parse()?;

    // COSMETIC VIZ side-channel: a dedicated socket at MPD_port + 1 streaming the
    // post-gain audio levels to any HUD client (dj-gui). Best-effort and fully out
    // of band - a bind failure logs and is ignored (clients degrade to the
    // decorative wave), and nothing here can touch playback or the MPD server.
    {
        let viz_bind = SocketAddr::new(bind.ip(), bind.port().saturating_add(1));
        let viz_tx = runtime.viz.clone();
        tokio::spawn(async move {
            if let Err(e) = hypodj_core::viz::serve_viz(viz_bind, viz_tx).await {
                tracing::warn!(error = %e, %viz_bind, "viz socket unavailable; clients will use the fallback wave");
            }
        });
    }

    let server = MpdServer::new(bind);
    // `server_online = false` is a normal startup, not a degraded one: the socket
    // binds, the restored queue is installed, and clients connect. It is logged here
    // so one line says whether the music server answered while MPD came up.
    tracing::info!(%bind, server_online, "starting MPD server");
    // The internal shutdown-fade budget tracks the configured shutdown_fade_secs
    // plus a small headroom for the up-front persist, so raising the fade knob
    // does not silently make the budget reject the fade (immediate exit). The
    // systemd TimeoutStopSec must stay comfortably ABOVE this (the nix module
    // sizes it from the same knob + margin).
    let shutdown_budget = Duration::from_secs(cfg.fade.shutdown_fade_secs.saturating_add(3));
    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    // Serve MPD, but also watch the director spine (if it exits/panics, wind down
    // loudly) AND the termination signals (SIGTERM/SIGINT): on a signal, persist
    // resume state, fade out, then exit(0) - a graceful, click-free shutdown.
    tokio::select! {
        r = server.serve(handler.clone()) => r?,
        joined = runtime.join() => match joined {
            Ok(()) => tracing::error!("director spine exited (player gone); shutting down"),
            Err(e) => {
                tracing::error!(error = %e, "director spine panicked; aborting for a clean restart");
                std::process::abort();
            }
        },
        _ = sigterm.recv() => graceful_shutdown(handler.clone(), resume_enabled, shutdown_budget).await,
        _ = tokio::signal::ctrl_c() => graceful_shutdown(handler.clone(), resume_enabled, shutdown_budget).await,
    }
    Ok(())
}

/// Greet the metadata server once at startup WITHOUT making its reachability a
/// precondition for the daemon existing. Returns whether the server answered.
///
/// This used to be `client.ping().await?`, and that `?` exited the process before
/// the MPD bind and before the resume restore: a music server that was merely
/// asleep took hypodj's own MPD surface down with it, and the unit's
/// `Restart=on-failure` / `RestartSec=5` turned that into a crash-loop which could
/// never serve a client. Now a failed greet only WARNS - the daemon binds MPD,
/// restores its saved queue, and serves; the first metadata call that succeeds
/// afterwards is the "server is back" edge, with no restart needed.
///
/// The extension probe runs only when the greet SUCCEEDED. It swallows its own
/// errors and an empty extension set already degrades conservatively (every shipped
/// feature is core Subsonic; a `supports()` miss only sends `similar` down its
/// documented `getSimilarSongs2` fallback), so a second round trip into a dead
/// address would buy nothing but startup latency. It has to happen here regardless,
/// while we still hold `&mut`, before the client is shared into the handler +
/// scrobbler (feature 9).
/// Targets whose DEBUG/TRACE events can carry the Subsonic auth query (u/t/s).
const URL_ECHOING_TARGETS: &[&str] =
    &["opensubsonic", "reqwest", "hyper", "hyper_util", "h2", "rustls", "tower"];

/// True unless `meta` is a below-INFO event from an URL-echoing target.
fn credential_safe(meta: &tracing::Metadata<'_>) -> bool {
    let t = meta.target();
    let echoing = URL_ECHOING_TARGETS.iter().any(|p| {
        t.strip_prefix(p).is_some_and(|rest| rest.is_empty() || rest.starts_with("::"))
    });
    !echoing || *meta.level() <= tracing::Level::INFO
}

/// The daemon's subscriber: the user's EnvFilter AND the fixed credential cap.
fn log_subscriber<W>(
    filter: tracing_subscriber::EnvFilter,
    writer: W,
) -> impl tracing::Subscriber + Send + Sync
where
    W: for<'w> tracing_subscriber::fmt::MakeWriter<'w> + Send + Sync + 'static,
{
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::Layer;
    tracing_subscriber::registry().with(
        tracing_subscriber::fmt::layer()
            .with_writer(writer)
            .with_filter(filter)
            .with_filter(tracing_subscriber::filter::filter_fn(credential_safe)),
    )
}

async fn greet_server(client: &mut SubsonicClient, url: &str) -> bool {
    match client.ping().await {
        Ok(()) => {
            client.probe_extensions().await;
            tracing::info!(%url, "connected");
            true
        }
        Err(e) => {
            tracing::warn!(
                error = %e,
                %url,
                "subsonic server did not answer; starting anyway (MPD serves; server calls retry as they are made)"
            );
            false
        }
    }
}

/// The graceful shutdown path on SIGTERM/SIGINT. ORDERING: PERSIST FIRST (the
/// snapshot is fully known the instant the signal arrives; an up-front atomic
/// write is idempotent with the periodic checkpoint and survives a hung fade / a
/// second SIGKILL), THEN run the bounded sleep-fade-out, THEN `exit(0)`. A SECOND
/// signal or the timeout cuts straight to the exit (already persisted), and the
/// inline fade's own `tokio::time::timeout` guarantees a stuck sink can never
/// block the exit.
async fn graceful_shutdown(handler: Arc<HypodjHandler>, resume_enabled: bool, budget: Duration) -> ! {
    tracing::info!("shutdown signal received; persisting resume state then fading out");
    // Nothing announced acts after a restart: cancel it now, by the daemon, so a
    // surface watching the feed is told before the socket closes.
    handler.announce_shutdown();
    if resume_enabled {
        handler.checkpoint_final(handler.last_elapsed_secs()).await;
    }
    // A second signal (or the budget) cuts straight to exit.
    let second = async {
        let mut term =
            match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
                Ok(s) => s,
                Err(_) => {
                    std::future::pending::<()>().await;
                    unreachable!()
                }
            };
        tokio::select! {
            _ = term.recv() => {},
            _ = tokio::signal::ctrl_c() => {},
        }
    };
    tokio::select! {
        _ = handler.shutdown_fade(budget) => {}
        _ = tokio::time::sleep(budget) => {}
        _ = second => tracing::info!("second shutdown signal; exiting immediately"),
    }
    // The listener served through the checkpoint and the fade; the desk was closed
    // at the start, so this finds nothing, but it is the last word before exit.
    handler.announce_shutdown();
    std::process::exit(0);
}

/// The best-effort resume checkpoint loop. Writes a full checkpoint on state EDGES
/// (track start/end, play-state change, queue resync) plus a coarse periodic
/// refresh while a track is live. NEVER queries mpv; the elapsed is the live
/// atomic the director feeds off the tick stream, so a checkpoint is race-free
/// against shutdown.
async fn checkpoint_loop(
    handler: Arc<HypodjHandler>,
    mut ev: tokio::sync::broadcast::Receiver<hypodj_core::event::DjEvent>,
    checkpoint_secs: u64,
    player: hypodj_core::player::PlayerHandle,
) {
    use hypodj_core::event::DjEventKind;
    use hypodj_core::player::PlayState;
    use tokio::sync::broadcast::error::RecvError;

    let mut interval = tokio::time::interval(Duration::from_secs(checkpoint_secs));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            r = ev.recv() => match r {
                Ok(dj) => match dj.kind {
                    DjEventKind::TrackStart(_) => {
                        handler.checkpoint(handler.last_elapsed_secs()).await;
                    }
                    DjEventKind::TrackEnd(_) => {
                        handler.checkpoint(handler.last_elapsed_secs()).await;
                    }
                    DjEventKind::StateChanged(..) => {
                        handler.checkpoint(handler.last_elapsed_secs()).await;
                    }
                    DjEventKind::Resync => {
                        handler.checkpoint(handler.last_elapsed_secs()).await;
                    }
                    _ => {}
                },
                // A lagged lossy observer just resyncs on the next event; a closed
                // channel means the director is gone, so the loop ends.
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => break,
            },
            _ = interval.tick() => {
                // Coarse periodic elapsed refresh, debounced: skip when no track is
                // live (nothing changed worth persisting).
                if player.state() == PlayState::Playing {
                    handler.checkpoint(handler.last_elapsed_secs()).await;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    /// Regression: `RUST_LOG=opensubsonic::client=debug` (more specific than an
    /// appended `opensubsonic=info`) used to put the u/t/s query in the log.
    #[test]
    fn no_rust_log_reenables_credential_bearing_targets() {
        use std::sync::{Arc as A, Mutex};
        use tracing_subscriber::util::SubscriberInitExt;
        #[derive(Clone, Default)]
        struct Buf(A<Mutex<Vec<u8>>>);
        impl std::io::Write for Buf {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        for directive in [
            "opensubsonic::client=debug",
            "trace",
            "reqwest::connect=trace",
            "hyper_util=trace,hyper=trace,opensubsonic=trace",
        ] {
            let buf = Buf::default();
            let b2 = buf.clone();
            let sub = super::log_subscriber(
                tracing_subscriber::EnvFilter::new(directive),
                move || b2.clone(),
            );
            let _g = sub.set_default();
            tracing::debug!(target: "opensubsonic::client", "GET http://x/rest/ping?u=fixtureuser-q7");
            tracing::trace!(target: "reqwest::connect", "u=fixtureuser-q7");
            tracing::debug!(target: "hyper_util::client", "u=fixtureuser-q7");
            tracing::info!(target: "opensubsonic::client", "info-survives");
            tracing::debug!(target: "hypodj", "own-debug-survives");
            let out = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
            assert!(!out.contains("fixtureuser-q7"), "{directive}: leaked: {out}");
            if directive != "reqwest::connect=trace" {
                assert!(out.contains("info-survives"), "{directive}: {out}");
            }
            if directive == "trace" {
                assert!(out.contains("own-debug-survives"), "{out}");
            }
        }
    }

    use super::*;
    use hypodj_core::config::ServerConfig;

    /// The headline of offline-tolerant startup: an unreachable server makes the
    /// greet report offline, NOT exit the process. Points at loopback port 1 (no
    /// normal process can bind it) so the failure is an instant local
    /// ECONNREFUSED - no network and no wall-clock wait.
    ///
    /// `connect()` builds a real reqwest client, which needs system CA certs; a
    /// network-isolated build sandbox has none and the builder fails, so skip there
    /// (the same guard hypodj-core's tests use).
    #[tokio::test]
    async fn greet_server_reports_offline_instead_of_aborting_startup() {
        let cfg = ServerConfig {
            url: "http://127.0.0.1:1".to_string(),
            username: "u".to_string(),
            password: "p".to_string(),
            client_name: "hypodj-test".to_string(),
        };
        let mut client = match std::panic::catch_unwind(|| SubsonicClient::connect(&cfg)) {
            Ok(Ok(c)) => c,
            _ => {
                eprintln!("skipping: no CA certs (sandbox); connect() not exercisable here");
                return;
            }
        };
        assert!(
            !greet_server(&mut client, &cfg.url).await,
            "an unreachable server must report offline and let startup continue"
        );
    }
}
