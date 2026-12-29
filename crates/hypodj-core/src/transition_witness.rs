//! TRANSITION WITNESS: a live-libmpv recorder of what every head change SOUNDS like.
//!
//! This is the verification harness for the one-transition-engine redesign. For each
//! cause that can move the head (skip, previous, natural EOF, a jump, a delete of the
//! playing row, a full queue swap, a plan action, radio, undo...) it drives the REAL
//! handler over a REAL two-deck mpv pair (`ao=null`, so the room stays silent) wired to
//! the real director spine, and samples every deck's actual mpv state (`path`,
//! `core-idle`, `volume`) every few milliseconds through the test-only
//! [`PlayerHandle::witness_probe`]. The samples are then classified into the audible
//! SHAPE of the transition:
//!
//! - `CROSSFADE`: the old and new sources were audible at the same instant (two decks).
//! - `DIP`: one source at a time, but the old one ducked and/or the new one rose.
//! - `CUT`: the switch happened at full level with no measurable gap.
//! - `SILENCE-START`: a gap of nothing audible between the old source and the new.
//! - `NONE`: the audible source did not change (e.g. moving the playing row).
//! - `STOP`: the old source went away and nothing new became audible.
//!
//! It RECORDS, it asserts nothing about the desired shape. `transition_witness_record`
//! prints the table and writes it to `$HYPODJ_WITNESS_OUT` (default: a temp file);
//! `HYPODJ_WITNESS_BLESS=1` writes the committed baseline
//! `tests/fixtures/transition-baseline.tsv` instead. `transition_witness_diff` compares
//! a recorded run against that baseline, cause by cause.
//!
//! Self-contained: the Subsonic `stream` endpoint is a tiny loopback HTTP server serving
//! generated tone WAVs, so nothing touches the user's daemon, port 6600, Navidrome, the
//! offline store, or a speaker.

use super::*;
use crate::player::{DeckProbe, MpvPlayer};
use crate::plan::{Action, QueueSelector};
use std::collections::HashMap as Map;
use std::io::{BufRead, BufReader, Write};

const SAMPLE_MS: u64 = 10;
const PRE_MS: u64 = 400;
const POST_MS: u64 = 3500;
/// `clear` fades out over the configured clear fade (5 s by default, deliberately
/// long), plus the audio path's lead: its window has to hold the whole fade.
const CLEAR_POST_MS: u64 = 6500;

/// How long after the trigger a cause is recorded and judged.
fn post_ms(cause: &str) -> u64 {
    if cause == "clear" { CLEAR_POST_MS } else { POST_MS }
}
/// A source counts as AUDIBLE above this mpv softvol (cubic: 2 is about -102 dB, i.e.
/// anything the fade driver did not deliberately park at zero).
const AUDIBLE_VOL: f64 = 0.5;
/// A gap shorter than this is a CUT: the sampler cannot resolve it, and neither can an ear.
const GAP_MS: u64 = 60;

// ── fixtures ────────────────────────────────────────────────────────────────

fn tone_wav(freq: f64, secs: f64) -> Vec<u8> {
    let sr = 22050u32;
    let n = (sr as f64 * secs) as usize;
    let mut pcm: Vec<u8> = Vec::with_capacity(n * 2);
    for i in 0..n {
        let t = i as f64 / sr as f64;
        let s = (2.0 * std::f64::consts::PI * freq * t).sin() * 0.4;
        pcm.extend_from_slice(&((s * i16::MAX as f64) as i16).to_le_bytes());
    }
    let data_len = pcm.len() as u32;
    let mut wav = Vec::with_capacity(44 + pcm.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&sr.to_le_bytes());
    wav.extend_from_slice(&(sr * 2).to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    wav.extend_from_slice(&pcm);
    wav
}

/// The witness library: id -> (album id, track, seconds).
fn library() -> Vec<(&'static str, &'static str, u32, u32)> {
    vec![
        ("A", "alb-1", 1, 8),
        ("B", "alb-2", 1, 8),
        ("C", "alb-3", 1, 8),
        ("D", "alb-4", 1, 8),
        ("E", "alb-5", 1, 8),
        ("R", "alb-6", 1, 8),
        // Short pair for the natural-EOF causes.
        ("X", "alb-7", 1, 3),
        ("Y", "alb-8", 1, 8),
        ("P", "alb-9", 1, 3),
        ("Q", "alb-9", 2, 8),
        // A longer follower for the paused-restore-past-the-end proof.
        ("L", "alb-10", 1, 30),
        // Long enough for the audibility proof's whole gesture sequence on each.
        ("M", "alb-11", 1, 90),
        ("N", "alb-12", 1, 90),
        ("O", "alb-13", 1, 90),
        ("K", "alb-14", 1, 90),
    ]
}

fn song(id: &str) -> Song {
    let (_, alb, track, secs) =
        library().into_iter().find(|(i, ..)| *i == id).expect("witness song");
    serde_json::from_value(serde_json::json!({
        "id": id,
        "title": format!("Tone {id}"),
        "album": alb,
        "album_id": alb,
        "artist": "Witness",
        "track": track,
        "duration_secs": secs,
    }))
    .expect("witness song json")
}

/// A loopback Subsonic `stream` endpoint: `GET /rest/stream?id=X` answers X's tone WAV
/// (honouring a `Range: bytes=N-` so mpv may seek); everything else is a 404, which
/// the scrobbler and the autofill simply log.
fn serve_tones() -> u16 {
    serve_tones_delayed().0
}

/// [`serve_tones`] whose `stream` answers wait the returned delay (milliseconds, live
/// adjustable) before the first byte: a cold Navidrome transcode, slower to open than a
/// crossfade is long.
fn serve_tones_delayed() -> (u16, Arc<std::sync::atomic::AtomicU64>) {
    let delay = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let delay_srv = delay.clone();
    let meta: Arc<Map<String, String>> = Arc::new(
        library()
            .into_iter()
            .map(|(id, alb, track, secs)| {
                let song = serde_json::json!({
                    "id": id, "isDir": false, "title": format!("Tone {id}"), "album": alb,
                    "albumId": alb, "artist": "Witness", "track": track, "duration": secs,
                });
                let body = serde_json::json!({"subsonic-response": {
                    "status": "ok", "version": "1.16.1", "type": "witness",
                    "serverVersion": "0", "openSubsonic": true, "song": song,
                }});
                (id.to_string(), body.to_string())
            })
            .collect(),
    );
    let lib: Arc<Map<String, Vec<u8>>> = Arc::new(
        library()
            .into_iter()
            .enumerate()
            .map(|(i, (id, _, _, secs))| (id.to_string(), tone_wav(220.0 + 110.0 * i as f64, secs as f64)))
            .collect(),
    );
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind tone server");
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            let lib = lib.clone();
            let meta = meta.clone();
            let delay = delay_srv.clone();
            std::thread::spawn(move || {
                let mut rd = BufReader::new(conn.try_clone().expect("clone"));
                let mut line = String::new();
                if rd.read_line(&mut line).is_err() {
                    return;
                }
                let mut range_from = 0usize;
                loop {
                    let mut h = String::new();
                    if rd.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                        break;
                    }
                    let lower = h.to_ascii_lowercase();
                    if let Some(r) = lower.strip_prefix("range: bytes=") {
                        range_from = r.split('-').next().and_then(|s| s.trim().parse().ok()).unwrap_or(0);
                    }
                }
                let path = line.split_whitespace().nth(1).unwrap_or("");
                let id = path
                    .split(['?', '&'])
                    .find_map(|kv| kv.strip_prefix("id="))
                    .unwrap_or("");
                let mut c = conn;
                // `getSong`, so a restore can re-resolve a saved queue against this
                // server exactly as it does against Navidrome.
                if path.contains("/rest/getSong") {
                    if let Some(body) = meta.get(id) {
                        let _ = write!(
                            c,
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        return;
                    }
                }
                match lib.get(id).filter(|_| path.contains("/rest/stream")) {
                    Some(body) => {
                        let wait = delay.load(std::sync::atomic::Ordering::Relaxed);
                        if wait > 0 {
                            std::thread::sleep(Duration::from_millis(wait));
                        }
                        let from = range_from.min(body.len());
                        let status = if range_from > 0 { "206 Partial Content" } else { "200 OK" };
                        let _ = write!(
                            c,
                            "HTTP/1.1 {status}\r\nContent-Type: audio/wav\r\nContent-Length: {}\r\n\
                             Accept-Ranges: bytes\r\nContent-Range: bytes {from}-{}/{}\r\nConnection: close\r\n\r\n",
                            body.len() - from,
                            body.len().saturating_sub(1),
                            body.len()
                        );
                        let _ = c.write_all(&body[from..]);
                    }
                    None => {
                        let _ = write!(c, "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    }
                }
            });
        }
    });
    (port, delay)
}

// ── sampling + classification ───────────────────────────────────────────────

/// One deck at one instant: the source it is playing (song id) if AUDIBLE, and its volume.
#[derive(Debug, Clone)]
pub(crate) struct DeckSample {
    pub src: Option<String>,
    pub vol: f64,
}

#[derive(Debug, Clone)]
pub(crate) struct Sample {
    /// Milliseconds relative to the trigger (negative = before).
    pub t: i64,
    pub decks: Vec<DeckSample>,
    pub head: Option<String>,
}

fn src_of(p: &DeckProbe) -> Option<String> {
    if p.core_idle || p.vol_silent() {
        return None;
    }
    let path = p.path.as_deref()?;
    path.split(['?', '&']).find_map(|kv| kv.strip_prefix("id=")).map(str::to_string)
}

impl DeckProbe {
    fn vol_silent(&self) -> bool {
        self.volume <= AUDIBLE_VOL
    }
}

/// The classified shape of one transition, one TSV row.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Row {
    pub cause: String,
    pub shape: String,
    pub overlap_ms: i64,
    pub gap_ms: i64,
    /// Lowest volume the OLD source reached while still audible after the trigger.
    pub old_min_vol: f64,
    /// The NEW source's volume the first time it was audible.
    pub new_first_vol: f64,
    /// Trigger to the new source first audible.
    pub switch_ms: i64,
    /// Max deviation of summed POWER from the baseline during the overlap, percent.
    pub power_dev_pct: f64,
    pub src_before: String,
    pub src_after: String,
    pub head_before: String,
    pub head_after: String,
}

pub(crate) const HEADER: &str = "cause\tshape\toverlap_ms\tgap_ms\told_min_vol\tnew_first_vol\tswitch_ms\tpower_dev_pct\tsrc_before\tsrc_after\thead_before\thead_after";

impl Row {
    pub(crate) fn tsv(&self) -> String {
        format!(
            "{}\t{}\t{}\t{}\t{:.1}\t{:.1}\t{}\t{:.0}\t{}\t{}\t{}\t{}",
            self.cause,
            self.shape,
            self.overlap_ms,
            self.gap_ms,
            self.old_min_vol,
            self.new_first_vol,
            self.switch_ms,
            self.power_dev_pct,
            self.src_before,
            self.src_after,
            self.head_before,
            self.head_after
        )
    }
}

fn audible(s: &Sample, src: &str) -> Option<f64> {
    s.decks
        .iter()
        .filter(|d| d.src.as_deref() == Some(src))
        .map(|d| d.vol)
        .fold(None, |a: Option<f64>, v| Some(a.map_or(v, |a| a.max(v))))
}

/// The loudest audible source in a sample.
fn dominant(s: &Sample) -> Option<String> {
    s.decks
        .iter()
        .filter(|d| d.src.is_some())
        .max_by(|a, b| a.vol.total_cmp(&b.vol))
        .and_then(|d| d.src.clone())
}

/// `HYPODJ_WITNESS_DUMP=1` prints every sample (t, per-deck src@vol, head), for reading
/// a classification back against the raw timeline.
fn dump(cause: &str, samples: &[Sample]) {
    if !std::env::var("HYPODJ_WITNESS_DUMP").is_ok_and(|v| v == "1") {
        return;
    }
    for s in samples {
        let decks: Vec<String> = s
            .decks
            .iter()
            .map(|d| format!("{}@{:.1}", d.src.as_deref().unwrap_or("."), d.vol))
            .collect();
        eprintln!("dump {cause}\t{}\t{}\t{}", s.t, decks.join(" "), s.head.as_deref().unwrap_or("-"));
    }
}

pub(crate) fn classify(cause: &str, samples: &[Sample]) -> Row {
    let dash = || "-".to_string();
    let before: Vec<&Sample> = samples.iter().filter(|s| s.t < 0).collect();
    let after: Vec<&Sample> = samples.iter().filter(|s| s.t >= 0).collect();
    let old = before.iter().rev().find_map(|s| dominant(s));
    let base_vol = before
        .iter()
        .rev()
        .find_map(|s| old.as_deref().and_then(|o| audible(s, o)))
        .unwrap_or(100.0);
    // The new source is what is dominant at the END of the window.
    let new = after.iter().rev().take(20).find_map(|s| dominant(s));
    let head_before = before.last().and_then(|s| s.head.clone()).unwrap_or_else(dash);
    let head_after = after.last().and_then(|s| s.head.clone()).unwrap_or_else(dash);
    let mut row = Row {
        cause: cause.to_string(),
        shape: String::new(),
        overlap_ms: 0,
        gap_ms: 0,
        old_min_vol: base_vol,
        new_first_vol: 0.0,
        switch_ms: -1,
        power_dev_pct: 0.0,
        src_before: old.clone().unwrap_or_else(dash),
        src_after: new.clone().unwrap_or_else(dash),
        head_before,
        head_after,
    };
    let Some(n) = new.clone().filter(|n| Some(n) != old.as_ref()) else {
        row.shape = if new.is_none() { "STOP" } else { "NONE" }.to_string();
        if let Some(o) = &old {
            row.old_min_vol =
                after.iter().filter_map(|s| audible(s, o)).fold(base_vol, f64::min);
        }
        return row;
    };
    // Each sample stands for the time until the NEXT one, measured, never the nominal
    // SAMPLE_MS: a probe is a round trip to every deck actor, so the real cadence is
    // slower and varies. Counting samples times SAMPLE_MS under-read a 1.5 s overlap
    // as ~300 ms.
    let span = |i: usize| -> i64 {
        after.get(i + 1).map(|n| n.t - after[i].t).unwrap_or(SAMPLE_MS as i64).max(0)
    };
    let g = |v: f64| (v / 100.0).powi(3);
    let first_new = after.iter().position(|s| audible(s, &n).is_some());
    if let Some(i) = first_new {
        row.switch_ms = after[i].t;
        row.new_first_vol = audible(after[i], &n).unwrap_or(0.0);
    }
    let last_old = old
        .as_deref()
        .and_then(|o| after.iter().rposition(|s| audible(s, o).is_some()));
    if let Some(o) = old.as_deref() {
        let upto = last_old.map(|i| i + 1).unwrap_or(0);
        row.old_min_vol =
            after[..upto].iter().filter_map(|s| audible(s, o)).fold(base_vol, f64::min);
        let mut dev: f64 = 0.0;
        for (i, s) in after.iter().enumerate() {
            if let (Some(vo), Some(vn)) = (audible(s, o), audible(s, &n)) {
                row.overlap_ms += span(i);
                let p = g(vo).powi(2) + g(vn).powi(2);
                let pb = g(base_vol).powi(2).max(1e-9);
                dev = dev.max(((p - pb) / pb).abs() * 100.0);
            }
        }
        row.power_dev_pct = dev;
    }
    // Gap: samples between the old source's last audible one and the new one's first
    // with nothing audible at all.
    let gap_from = last_old.map(|i| i + 1).unwrap_or(0);
    let gap_to = first_new.unwrap_or(after.len());
    if gap_to > gap_from {
        row.gap_ms = (gap_from..gap_to)
            .filter(|&i| after[i].decks.iter().all(|d| d.src.is_none()))
            .map(span)
            .sum();
    }
    let ducked = row.old_min_vol < 0.8 * base_vol || row.new_first_vol < 0.8 * base_vol;
    row.shape = if row.overlap_ms > 0 {
        "CROSSFADE"
    } else if ducked {
        "DIP"
    } else if row.gap_ms >= GAP_MS as i64 {
        "SILENCE-START"
    } else {
        "CUT"
    }
    .to_string();
    row
}

// ── the rig ─────────────────────────────────────────────────────────────────

struct Rig {
    h: Arc<HypodjHandler>,
    _runtime: crate::director::DjRuntime,
    /// Set when the decks play into the private PipeWire graph being recorded.
    listen: Option<Arc<Listen>>,
}

// ── the audio capture (transition listen) ───────────────────────────────────

/// The node every deck links to inside the private graph `scripts/transition-listen`
/// builds; the only sink that graph has.
const LISTEN_SINK: &str = "hypodj-listen-sink";

/// One cause's capture: a `pw-record` of the private null sink's monitor, i.e. the two
/// decks AFTER PipeWire summed them - the signal a speaker would have been fed.
pub(crate) struct Listen {
    remote: String,
    wav: PathBuf,
    /// The child and the instant its first captured frame corresponds to.
    cap: std::sync::Mutex<Option<(std::process::Child, std::time::Instant)>>,
    /// Wall-clock instant of every trigger, in record order (one per witness row).
    triggers: std::sync::Mutex<Vec<std::time::Instant>>,
}

impl Listen {
    fn new(remote: &str, wav: PathBuf) -> Listen {
        Listen { remote: remote.to_string(), wav, cap: Default::default(), triggers: Default::default() }
    }

    /// Start recording and wait until frames are landing, so the first frame's instant
    /// is MEASURED (file growth back-dated by its own byte count), not assumed.
    fn start(&self) {
        let _ = std::fs::remove_file(&self.wav);
        let child = std::process::Command::new("pw-record")
            .args(["--remote", &self.remote, "--target", LISTEN_SINK])
            .args(["-P", "{ stream.capture.sink = true }"])
            .args(["--rate", "48000", "--channels", "2", "--format", "f32"])
            .arg(&self.wav)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::inherit())
            .spawn()
            .expect("spawn pw-record (run under scripts/transition-listen)");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let first = loop {
            let len = std::fs::metadata(&self.wav).map(|m| m.len()).unwrap_or(0);
            if len > 4096 {
                // ~80 bytes of header; 8 bytes per stereo f32 frame at 48 kHz.
                let secs = (len - 80) as f64 / (8.0 * crate::handler::listen::FS as f64);
                break std::time::Instant::now() - Duration::from_secs_f64(secs);
            }
            assert!(std::time::Instant::now() < deadline, "pw-record produced no audio frames");
            std::thread::sleep(Duration::from_millis(1));
        };
        *self.cap.lock().unwrap() = Some((child, first));
    }

    /// Stop (SIGINT lets pw-record finalise the header) and return the first frame's instant.
    fn stop(&self) -> Option<std::time::Instant> {
        let (mut child, first) = self.cap.lock().unwrap().take()?;
        let _ = std::process::Command::new("kill").args(["-INT", &child.id().to_string()]).status();
        let _ = child.wait();
        Some(first)
    }

    fn mark(&self, at: std::time::Instant) {
        self.triggers.lock().unwrap().push(at);
    }
}

impl Drop for Listen {
    fn drop(&mut self) {
        if let Some((mut c, _)) = self.cap.lock().unwrap().take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

fn head_of(h: &HypodjHandler) -> Option<String> {
    let st = h.state.lock().unwrap();
    st.current().and_then(|i| st.queue.get(i)).map(|it| match &it.entry {
        QueueEntry::Song(s) => s.id.0.clone(),
        QueueEntry::Stream { url, .. } => url.clone(),
    })
}

fn qid_at(h: &HypodjHandler, pos: usize) -> u64 {
    h.state.lock().unwrap().queue[pos].id
}

impl Rig {
    async fn new(port: u16, songs: &[&str]) -> Rig {
        Rig::with(port, None, songs).await
    }

    async fn with(port: u16, listen: Option<Arc<Listen>>, songs: &[&str]) -> Rig {
        let cfg = crate::config::ServerConfig {
            url: format!("http://127.0.0.1:{port}"),
            username: "witness".to_string(),
            password: "witness".to_string(),
            client_name: "hypodj-witness".to_string(),
        };
        let client = Arc::new(SubsonicClient::connect(&cfg).expect("subsonic client"));
        let out = match &listen {
            Some(l) => crate::player::AudioOut::Pipewire(l.remote.clone()),
            None => crate::player::AudioOut::Null,
        };
        let (player, events) = MpvPlayer::spawn_pair(out);
        assert!(player.can_crossfade(), "the witness needs the real two-deck pair");
        let h = Arc::new(HypodjHandler::with_fade_config(
            client.clone(),
            player,
            FadeConfig::default(),
        ));
        h.set_self_ref(Arc::downgrade(&h));
        let scrobbler = Arc::new(crate::scrobble::Scrobbler::new(client.clone()));
        let runtime =
            crate::director::run(TokioClock, h.clone(), scrobbler, client, events);
        // As the daemon does: the timers are what arm the gapless warm of the next row
        // ahead of a natural EOF. Without them every EOF here was a cold load, a gap
        // the daemon never plays.
        h.set_plan_timers(runtime.timers.clone());
        for s in songs {
            h.enqueue_song_for_test(song(s)).await;
        }
        if let Some(l) = &listen {
            l.start();
        }
        Rig { h, _runtime: runtime, listen }
    }

    async fn sample(&self, t0: tokio::time::Instant) -> Sample {
        let (probes, _active) = self.h.player.witness_probe().await;
        let t = t0.elapsed().as_millis() as i64 - PRE_MS as i64;
        Sample {
            t,
            decks: probes.iter().map(|p| DeckSample { src: src_of(p), vol: p.volume }).collect(),
            head: head_of(&self.h),
        }
    }

    /// Sample PRE_MS, run `trigger`, sample POST_MS after it returns-or-not (the trigger
    /// is raced against the sampler so a long-running gesture is observed DURING itself).
    async fn record<F>(&self, trigger: F) -> Vec<Sample>
    where
        F: std::future::Future<Output = ()>,
    {
        self.record_for(trigger, POST_MS).await
    }

    async fn record_for<F>(&self, trigger: F, post: u64) -> Vec<Sample>
    where
        F: std::future::Future<Output = ()>,
    {
        let t0 = tokio::time::Instant::now();
        let mut out = Vec::new();
        while t0.elapsed() < Duration::from_millis(PRE_MS) {
            out.push(self.sample(t0).await);
            tokio::time::sleep(Duration::from_millis(SAMPLE_MS)).await;
        }
        let end = t0 + Duration::from_millis(PRE_MS + post);
        if let Some(l) = &self.listen {
            l.mark(std::time::Instant::now());
        }
        tokio::pin!(trigger);
        let mut done = false;
        while tokio::time::Instant::now() < end {
            if !done {
                tokio::select! {
                    _ = &mut trigger => { done = true; }
                    _ = tokio::time::sleep(Duration::from_millis(SAMPLE_MS)) => {}
                }
            } else {
                tokio::time::sleep(Duration::from_millis(SAMPLE_MS)).await;
            }
            out.push(self.sample(t0).await);
        }
        out
    }

    /// For a cause with no gesture (natural EOF): sample until the HEAD moves, then
    /// re-base time so the head change is t = 0.
    async fn record_until_head_moves(&self, limit: Duration) -> Vec<Sample> {
        let t0 = tokio::time::Instant::now();
        let start_head = head_of(&self.h);
        let mut out = Vec::new();
        let mut moved_at: Option<i64> = None;
        loop {
            let s = self.sample(t0).await;
            if moved_at.is_none() && s.head != start_head {
                moved_at = Some(s.t);
            }
            let stop = match moved_at {
                Some(m) => s.t >= m + POST_MS as i64,
                None => t0.elapsed() >= limit,
            };
            out.push(s);
            if stop {
                break;
            }
            tokio::time::sleep(Duration::from_millis(SAMPLE_MS)).await;
        }
        let m = moved_at.unwrap_or(i64::MAX / 2);
        if let (Some(l), Some(mv)) = (&self.listen, moved_at) {
            let at = t0.into_std() + Duration::from_millis((mv + PRE_MS as i64).max(0) as u64);
            l.mark(at);
        }
        for s in &mut out {
            s.t -= m;
        }
        out
    }

    async fn play(&self, pos: usize) {
        self.h.handle(MpdCommand::Play(Some(pos))).await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
    }
}

pub(crate) const CAUSES: &[&str] = &[
    "next",
    "previous",
    "eof-other-album",
    "eof-same-album",
    // A natural EOF on the deck a crossfade just landed on: its gain arrived by the
    // engine's ramp, and the gapless advance must carry it into the next file.
    "eof-after-crossfade",
    "play-n-while-playing",
    "playid",
    "delete-playing-row",
    "clear-add-play",
    "move-playing-row",
    "plan-play",
    "radio-start-while-playing",
    // Also emits the `undo-head-change` row: the undo of this same edit.
    "plan-remove-current",
    // Seeks within the playing track: the level must come straight back.
    "seek-forward",
    "seek-back",
    "seek-relative",
    "seek-during-fade",
    "seek-during-xf",
    // A volume glide that settles while the music plays (the 0/9 knob): down, rest,
    // back up, rest. Nothing about the source changes; the line coming to rest twice
    // must leave no click (live, 2026-12-23: "after the volume stops changing the
    // music crackles a bit").
    "volume-glide",
    "pause",
    "stop",
    "clear",
];

/// The seek causes (and the volume glide), boxed out of [`run_cause`] so its future
/// stays within the test
/// thread's stack.
async fn run_seek_cause(port: u16, cause: &str, lx: Option<Arc<Listen>>) -> Vec<Row> {
    let row = |s: &[Sample]| {
        dump(cause, s);
        classify(cause, s)
    };
    match cause {
        "seek-forward" => {
            let r = Rig::with(port, lx.clone(), &["A", "B", "C"]).await;
            r.play(0).await;
            vec![row(&r.record(async { Box::pin(r.h.handle(MpdCommand::SeekCur { secs: 4.0, relative: false })).await; }).await)]
        }
        "seek-back" => {
            let r = Rig::with(port, lx.clone(), &["A", "B", "C"]).await;
            r.play(0).await;
            tokio::time::sleep(Duration::from_millis(1500)).await;
            vec![row(&r.record(async { Box::pin(r.h.handle(MpdCommand::Seek { song_pos: 0, secs: 0.2 })).await; }).await)]
        }
        "seek-relative" => {
            let r = Rig::with(port, lx.clone(), &["A", "B", "C"]).await;
            r.play(0).await;
            vec![row(&r.record(async { Box::pin(r.h.handle(MpdCommand::SeekCur { secs: 2.0, relative: true })).await; }).await)]
        }
        // A seek while a volume glide (down and back up) is still moving the level.
        "seek-during-fade" => {
            let r = Rig::with(port, lx.clone(), &["A", "B", "C"]).await;
            r.play(0).await;
            vec![row(&r.record(async {
                Box::pin(r.h.handle(MpdCommand::SetVol(60))).await;
                tokio::time::sleep(Duration::from_millis(150)).await;
                Box::pin(r.h.handle(MpdCommand::SetVol(100))).await;
                Box::pin(r.h.handle(MpdCommand::SeekCur { secs: 3.0, relative: false })).await;
            }).await)]
        }
        "seek-during-xf" => {
            let r = Rig::with(port, lx.clone(), &["A", "B", "C"]).await;
            r.play(0).await;
            r.h.handle(MpdCommand::Next).await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            vec![row(&r.record(async { Box::pin(r.h.handle(MpdCommand::SeekCur { secs: 2.0, relative: false })).await; }).await)]
        }
        "volume-glide" => {
            let r = Rig::with(port, lx.clone(), &["A", "B", "C"]).await;
            r.play(0).await;
            vec![row(&r.record(async {
                Box::pin(r.h.handle(MpdCommand::SetVol(70))).await;
                tokio::time::sleep(Duration::from_millis(1200)).await;
                Box::pin(r.h.handle(MpdCommand::SetVol(100))).await;
            }).await)]
        }
        other => panic!("unknown witness cause {other}"),
    }
}

async fn run_cause(port: u16, cause: &str, lx: Option<Arc<Listen>>) -> Vec<Row> {
    let row = |s: &[Sample]| {
        dump(cause, s);
        classify(cause, s)
    };
    match cause {
        "next" => {
            let r = Rig::with(port, lx.clone(), &["A", "B", "C"]).await;
            r.play(0).await;
            vec![row(&r.record(async { r.h.handle(MpdCommand::Next).await; }).await)]
        }
        "previous" => {
            let r = Rig::with(port, lx.clone(), &["A", "B", "C"]).await;
            r.play(1).await;
            vec![row(&r.record(async { r.h.handle(MpdCommand::Previous).await; }).await)]
        }
        "eof-other-album" => {
            let r = Rig::with(port, lx.clone(), &["X", "Y"]).await;
            r.h.handle(MpdCommand::Play(Some(0))).await;
            vec![row(&r.record_until_head_moves(Duration::from_secs(8)).await)]
        }
        "eof-same-album" => {
            let r = Rig::with(port, lx.clone(), &["P", "Q"]).await;
            r.h.handle(MpdCommand::Play(Some(0))).await;
            vec![row(&r.record_until_head_moves(Duration::from_secs(8)).await)]
        }
        "eof-after-crossfade" => {
            let r = Rig::with(port, lx.clone(), &["A", "X", "Y"]).await;
            r.play(0).await;
            r.h.handle(MpdCommand::Next).await;
            // Let the overlap land on X (3 s) before its natural end.
            tokio::time::sleep(Duration::from_millis(2100)).await;
            vec![row(&r.record_until_head_moves(Duration::from_secs(8)).await)]
        }
        "play-n-while-playing" => {
            let r = Rig::with(port, lx.clone(), &["A", "B", "C"]).await;
            r.play(0).await;
            vec![row(&r.record(async { r.h.handle(MpdCommand::Play(Some(2))).await; }).await)]
        }
        "playid" => {
            let r = Rig::with(port, lx.clone(), &["A", "B", "C"]).await;
            r.play(0).await;
            let id = qid_at(&r.h, 2);
            vec![row(&r.record(async { r.h.handle(MpdCommand::PlayId(Some(id))).await; }).await)]
        }
        "delete-playing-row" => {
            let r = Rig::with(port, lx.clone(), &["A", "B", "C"]).await;
            r.play(0).await;
            vec![row(
                &r.record(async { r.h.handle(MpdCommand::Delete(Some("0".into()))).await; })
                    .await,
            )]
        }
        "clear-add-play" => {
            let r = Rig::with(port, lx.clone(), &["A", "B"]).await;
            r.play(0).await;
            vec![row(
                &r.record(async {
                    r.h.handle(MpdCommand::Clear).await;
                    r.h.enqueue_song_for_test(song("D")).await;
                    r.h.enqueue_song_for_test(song("E")).await;
                    r.h.handle(MpdCommand::Play(Some(0))).await;
                })
                .await,
            )]
        }
        "move-playing-row" => {
            let r = Rig::with(port, lx.clone(), &["A", "B", "C"]).await;
            r.play(0).await;
            vec![row(
                &r.record(async {
                    r.h.handle(MpdCommand::Move { start: 0, end: Some(1), to: crate::mpd::QueuePos::Abs(2) }).await;
                })
                .await,
            )]
        }
        "plan-play" => {
            let r = Rig::with(port, lx.clone(), &["A", "B", "C"]).await;
            r.play(0).await;
            let act = Action::Play { sel: QueueSelector::Position(3) };
            vec![row(&r.record(async { r.h.run_action_outcome(&act, "mcp:witness").await; }).await)]
        }
        "radio-start-while-playing" => {
            let r = Rig::with(port, lx.clone(), &["A", "B"]).await;
            r.play(0).await;
            r.h.push_radio_songs(Ok(vec![song("R")]));
            r.h.push_autofill_batch(Ok(vec![]));
            vec![row(
                &r.record(async {
                    r.h.handle(MpdCommand::Radio(crate::mpd::RadioCmd::Start(
                        crate::mpd::RadioSeed::Uri("song/R".into()),
                    )))
                    .await;
                })
                .await,
            )]
        }
        // One rig, two transitions: the plan edit that moves the head, then its undo.
        "plan-remove-current" => {
            let r = Rig::with(port, lx.clone(), &["A", "B", "C"]).await;
            r.play(0).await;
            let act = Action::Remove { sel: QueueSelector::Current };
            let first = row(
                &r.record(async { r.run_plan(&act).await; }).await,
            );
            let undo = classify(
                "undo-head-change",
                &r.record(async { r.h.handle(MpdCommand::Undo(None)).await; }).await,
            );
            vec![first, undo]
        }
        c if c.starts_with("seek-") => Box::pin(run_seek_cause(port, c, lx)).await,
        "volume-glide" => Box::pin(run_seek_cause(port, cause, lx)).await,
        // Deliberate stops: the listen harness judges these as fade-outs.
        "pause" => {
            let r = Rig::with(port, lx.clone(), &["A", "B", "C"]).await;
            r.play(0).await;
            vec![row(&r.record(async { r.h.handle(MpdCommand::Pause(Some(true))).await; }).await)]
        }
        "stop" => {
            let r = Rig::with(port, lx.clone(), &["A", "B", "C"]).await;
            r.play(0).await;
            vec![row(&r.record(async { r.h.handle(MpdCommand::Stop).await; }).await)]
        }
        "clear" => {
            let r = Rig::with(port, lx.clone(), &["A", "B", "C"]).await;
            r.play(0).await;
            vec![row(&r.record_for(async { r.h.handle(MpdCommand::Clear).await; }, CLEAR_POST_MS).await)]
        }
        other => panic!("unknown witness cause {other}"),
    }
}

impl Rig {
    async fn run_plan(&self, act: &Action) {
        self.h.run_action_outcome(act, "mcp:witness").await;
    }
}

pub(crate) fn parse_tsv(text: &str) -> Vec<Vec<String>> {
    text.lines()
        .filter(|l| !l.is_empty() && !l.starts_with("cause\t") && !l.starts_with('#'))
        .map(|l| l.split('\t').map(str::to_string).collect())
        .collect()
}

fn baseline_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/transition-baseline.tsv")
}

fn latest_path() -> PathBuf {
    std::env::var_os("HYPODJ_WITNESS_OUT")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("hypodj-transition-witness.tsv"))
}

// Run: nix develop --command cargo test -j1 -p hypodj-core -- --ignored transition_witness_record --nocapture
// Optional: HYPODJ_WITNESS_BLESS=1 (rewrite the committed baseline), HYPODJ_WITNESS_ONLY=next,eof-same-album
#[test]
#[ignore = "needs a real libmpv runtime; records the audible shape of every head change"]
fn transition_witness_record() {
    let port = serve_tones();
    let only: Option<Vec<String>> = std::env::var("HYPODJ_WITNESS_ONLY")
        .ok()
        .map(|v| v.split(',').map(str::to_string).collect());
    let mut rows = Vec::new();
    for cause in CAUSES {
        if only.as_ref().is_some_and(|o| !o.iter().any(|c| c == cause)) {
            continue;
        }
        // A fresh runtime per cause: dropping it tears down the director, the fades and
        // (through the last handle) both mpv decks, so no cause inherits another's deck.
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("tokio rt");
        let got = rt.block_on(run_cause(port, cause, None));
        rt.shutdown_timeout(Duration::from_secs(2));
        for r in got {
            eprintln!("witness {}", r.tsv());
            rows.push(r);
        }
    }
    let mut text = String::new();
    text.push_str(HEADER);
    text.push('\n');
    for r in &rows {
        text.push_str(&r.tsv());
        text.push('\n');
    }
    println!("\n{text}");
    let out = if std::env::var("HYPODJ_WITNESS_BLESS").is_ok_and(|v| v == "1") {
        baseline_path()
    } else {
        latest_path()
    };
    if let Some(dir) = out.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    std::fs::write(&out, &text).expect("write witness table");
    println!("witness table written to {}", out.display());
}

/// Old vs new, cause by cause: the baseline's shape and overlap against a recorded run.
/// Prints; never fails (the redesign decides what it WANTS to change).
// Run: nix develop --command cargo test -j1 -p hypodj-core -- --ignored transition_witness_diff --nocapture
#[test]
#[ignore = "diffs a recorded witness run against the committed baseline"]
fn transition_witness_diff() {
    let base = std::fs::read_to_string(baseline_path()).expect("baseline tsv");
    let latest = std::fs::read_to_string(latest_path())
        .unwrap_or_else(|_| panic!("no recorded run at {}", latest_path().display()));
    print!("{}", diff_tables(&base, &latest));
}

/// What each cause is SUPPOSED to sound like (decided here, never read off the capture).
fn expect_of(cause: &str) -> crate::handler::listen::Expect {
    use crate::handler::listen::Expect;
    match cause {
        "move-playing-row" => Expect::Steady,
        "volume-glide" => Expect::Glide,
        "pause" | "stop" | "clear" => Expect::FadeOut,
        c if c.starts_with("seek-") => Expect::Seek,
        _ => Expect::Continue,
    }
}

/// THE LISTENING TEST an agent can judge: every witness cause again, but with the two
/// decks playing into a PRIVATE PipeWire graph whose only sink is a null sink, the
/// summed output recorded, and each transition window analysed against grounded
/// thresholds (see `listen.rs`). Writes `listen.tsv`, and per window `<cause>.wav`,
/// `<cause>.curve.tsv` and `<cause>.png` under `$HYPODJ_LISTEN_DIR`.
///
/// Refuses to run outside the private graph: it needs `PIPEWIRE_REMOTE` naming a socket
/// that exists in a `PIPEWIRE_RUNTIME_DIR` that is not the user's `/run/user/...`.
/// A FAIL verdict is a finding, printed, not a test failure (`HYPODJ_LISTEN_STRICT=1`
/// makes it one); an INVALID window (nothing audible to compare against) always is.
// Run: scripts/transition-listen [OUT_DIR]
#[test]
#[ignore = "needs a real libmpv runtime and the private PipeWire graph of scripts/transition-listen"]
fn transition_listen_record() {
    use crate::handler::listen;
    let remote = std::env::var("PIPEWIRE_REMOTE").expect("PIPEWIRE_REMOTE (run scripts/transition-listen)");
    let rt_dir = std::env::var("PIPEWIRE_RUNTIME_DIR").expect("PIPEWIRE_RUNTIME_DIR (run scripts/transition-listen)");
    for (k, v) in [("PIPEWIRE_RUNTIME_DIR", rt_dir.clone()), ("XDG_RUNTIME_DIR", std::env::var("XDG_RUNTIME_DIR").unwrap_or_default())] {
        assert!(!v.starts_with("/run/user/"), "{k}={v} is the user's session: refusing to play there");
    }
    assert!(
        std::path::Path::new(&rt_dir).join(&remote).exists(),
        "no private PipeWire socket at {rt_dir}/{remote}"
    );
    let dir = std::env::var_os("HYPODJ_LISTEN_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("hypodj-listen"));
    std::fs::create_dir_all(&dir).expect("listen dir");
    let only: Option<Vec<String>> = std::env::var("HYPODJ_WITNESS_ONLY")
        .ok()
        .filter(|v| !v.is_empty())
        .map(|v| v.split(',').map(str::to_string).collect());
    let f_max = 220.0 + 110.0 * (library().len() - 1) as f64;
    let port = serve_tones();
    let mut text = format!("{}\tshape\toverlap_ms\n", listen::AUDIO_HEADER);
    let mut invalid = Vec::new();
    let mut failed = Vec::new();
    for cause in CAUSES {
        if only.as_ref().is_some_and(|o| !o.iter().any(|c| c == cause)) {
            continue;
        }
        let lx = Arc::new(Listen::new(&remote, dir.join(format!("{cause}.wav"))));
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("tokio rt");
        let rows = rt.block_on(run_cause(port, cause, Some(lx.clone())));
        rt.shutdown_timeout(Duration::from_secs(2));
        let first = lx.stop().expect("capture was started");
        let wav = listen::read_wav(&std::fs::read(&lx.wav).expect("read capture")).expect("parse capture");
        let triggers = lx.triggers.lock().unwrap().clone();
        assert_eq!(triggers.len(), rows.len(), "{cause}: one trigger per witness row");
        for (row, at) in rows.iter().zip(triggers) {
            let trigger = (at.saturating_duration_since(first).as_secs_f64() * listen::FS as f64) as usize;
            let win = listen::Window { trigger, pre_ms: PRE_MS as f64, post_ms: post_ms(&row.cause) as f64, f_max };
            let (a, curve) = listen::analyse(&row.cause, expect_of(&row.cause), &wav, &win);
            std::fs::write(dir.join(format!("{}.curve.tsv", row.cause)), listen::curve_tsv(&curve)).expect("curve");
            std::fs::write(dir.join(format!("{}.png", row.cause)), listen::plot_png(&curve, PRE_MS as f64, post_ms(&row.cause) as f64)).expect("png");
            let line = format!("{}\t{}\t{}", a.tsv(), row.shape, row.overlap_ms);
            eprintln!("listen {line}");
            text.push_str(&line);
            text.push('\n');
            match a.verdict {
                "INVALID" => invalid.push(row.cause.clone()),
                "FAIL" => failed.push(row.cause.clone()),
                _ => {}
            }
        }
    }
    let out = dir.join("listen.tsv");
    std::fs::write(&out, &text).expect("write listen table");
    println!("\n{text}\nlisten table written to {}", out.display());
    assert!(invalid.is_empty(), "INVALID windows (no reference signal): {invalid:?}");
    if std::env::var("HYPODJ_LISTEN_STRICT").is_ok_and(|v| v == "1") {
        assert!(failed.is_empty(), "FAIL verdicts: {failed:?}");
    }
}

pub(crate) fn diff_tables(base: &str, latest: &str) -> String {
    let b = parse_tsv(base);
    let l = parse_tsv(latest);
    let find = |t: &[Vec<String>], c: &str| t.iter().find(|r| r[0] == c).cloned();
    let mut causes: Vec<String> = b.iter().map(|r| r[0].clone()).collect();
    for r in &l {
        if !causes.contains(&r[0]) {
            causes.push(r[0].clone());
        }
    }
    let mut out = String::from("cause\told_shape\tnew_shape\told_overlap_ms\tnew_overlap_ms\tchanged\n");
    for c in causes {
        let o = find(&b, &c);
        let n = find(&l, &c);
        let get = |r: &Option<Vec<String>>, i: usize| {
            r.as_ref().and_then(|r| r.get(i).cloned()).unwrap_or_else(|| "-".into())
        };
        let changed = get(&o, 1) != get(&n, 1);
        out.push_str(&format!(
            "{c}\t{}\t{}\t{}\t{}\t{}\n",
            get(&o, 1),
            get(&n, 1),
            get(&o, 2),
            get(&n, 2),
            if changed { "SHAPE" } else { "" }
        ));
    }
    out
}

// The classifier itself is pure, so it is pinned headlessly on synthetic samples.
#[test]
fn classifier_tells_the_shapes_apart() {
    let s = |t: i64, decks: &[(Option<&str>, f64)]| Sample {
        t,
        decks: decks
            .iter()
            .map(|(s, v)| DeckSample { src: s.map(str::to_string), vol: *v })
            .collect(),
        head: None,
    };
    let xf = vec![
        s(-10, &[(Some("A"), 100.0), (None, 0.0)]),
        s(0, &[(Some("A"), 90.0), (Some("B"), 50.0)]),
        s(10, &[(Some("A"), 50.0), (Some("B"), 90.0)]),
        s(20, &[(None, 0.0), (Some("B"), 100.0)]),
    ];
    assert_eq!(classify("x", &xf).shape, "CROSSFADE");
    assert_eq!(classify("x", &xf).overlap_ms, 20);
    let dip = vec![
        s(-10, &[(Some("A"), 100.0)]),
        s(0, &[(Some("A"), 40.0)]),
        s(10, &[(Some("B"), 40.0)]),
        s(20, &[(Some("B"), 100.0)]),
    ];
    assert_eq!(classify("x", &dip).shape, "DIP");
    let cut = vec![s(-10, &[(Some("A"), 100.0)]), s(0, &[(Some("B"), 100.0)])];
    assert_eq!(classify("x", &cut).shape, "CUT");
    let mut gap = vec![s(-10, &[(Some("A"), 100.0)])];
    for t in 0..10 {
        gap.push(s(t * 10, &[(None, 0.0)]));
    }
    gap.push(s(100, &[(Some("B"), 100.0)]));
    assert_eq!(classify("x", &gap).shape, "SILENCE-START");
    let none = vec![s(-10, &[(Some("A"), 100.0)]), s(0, &[(Some("A"), 100.0)])];
    assert_eq!(classify("x", &none).shape, "NONE");
    let d = diff_tables("cause\tshape\toverlap_ms\nnext\tDIP\t0\n", "next\tCROSSFADE\t900\n");
    assert!(d.contains("next\tDIP\tCROSSFADE\t0\t900\tSHAPE"), "{d}");
}

// ── adversarial mid-flight repros (agents/te-adv-1) ─────────────────────────

async fn adv_settled(r: &Rig, label: &str) -> (Vec<Option<String>>, Option<String>, Vec<f64>) {
    tokio::time::sleep(Duration::from_millis(4000)).await;
    let (probes, _) = r.h.player.witness_probe().await;
    let srcs: Vec<Option<String>> = probes.iter().map(src_of).collect();
    let vols: Vec<f64> = probes.iter().map(|p| p.volume).collect();
    let head = head_of(&r.h);
    let st = r.h.state.lock().unwrap();
    eprintln!(
        "ADV {label}: decks={srcs:?} vols={vols:?} paths={:?} idle={:?} head={head:?} playstate={:?} transit={:?} target_vol={}",
        probes.iter().map(|p| p.path.clone()).collect::<Vec<_>>(),
        probes.iter().map(|p| p.core_idle).collect::<Vec<_>>(),
        r.h.player.state(),
        st.transit,
        st.target_volume
    );
    (srcs, head, vols)
}

/// Wait for an engine fade (a clear's fade-out, a pause's fade to silence) to land.
/// Those are one-legged ramps to silence (a clear's runs its configured five seconds,
/// plus the audio path's lead), longer than the fixed settle window `adv_settled`
/// samples at. Bounded: a fade that never lands fails.
async fn adv_fade_landed(r: &Rig, label: &str) {
    for _ in 0..60 {
        if !r.h.state.lock().unwrap().fading {
            return;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("{label}: the engine fade never landed within 15s");
}

fn adv_run(f: impl FnOnce(u16) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()>>>) {
    let port = serve_tones();
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    rt.block_on(async move { f(port).await });
    rt.shutdown_timeout(Duration::from_secs(2));
}

fn audible_count(srcs: &[Option<String>]) -> usize {
    srcs.iter().filter(|s| s.is_some()).count()
}

#[test]
#[ignore = "adversarial live"]
fn adv_triple_skip() {
    adv_run(|port| Box::pin(async move {
        let r = Rig::new(port, &["A", "B", "C", "D", "E"]).await;
        r.play(0).await;
        r.h.handle(MpdCommand::Next).await;
        tokio::time::sleep(Duration::from_millis(150)).await;
        r.h.handle(MpdCommand::Next).await;
        tokio::time::sleep(Duration::from_millis(150)).await;
        r.h.handle(MpdCommand::Next).await;
        let (srcs, head, _) = adv_settled(&r, "triple-skip").await;
        assert_eq!(head.as_deref(), Some("D"));
        assert_eq!(audible_count(&srcs), 1, "exactly one deck audible");
        assert!(srcs.iter().any(|s| s.as_deref() == Some("D")), "head D audible");
    }));
}

#[test]
#[ignore = "adversarial live"]
fn adv_reverse_to_outgoing() {
    adv_run(|port| Box::pin(async move {
        let r = Rig::new(port, &["A", "B", "C"]).await;
        r.play(0).await;
        r.h.handle(MpdCommand::Next).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        r.h.handle(MpdCommand::Previous).await;
        let (srcs, head, _) = adv_settled(&r, "reverse").await;
        assert_eq!(head.as_deref(), Some("A"));
        assert_eq!(audible_count(&srcs), 1);
        assert!(srcs.iter().any(|s| s.as_deref() == Some("A")));
    }));
}

#[test]
#[ignore = "adversarial live"]
fn adv_delete_incoming_row() {
    adv_run(|port| Box::pin(async move {
        let r = Rig::new(port, &["A", "B", "C"]).await;
        r.play(0).await;
        r.h.handle(MpdCommand::Next).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        r.h.handle(MpdCommand::Delete(Some("1".into()))).await;
        let (srcs, head, _) = adv_settled(&r, "delete-incoming").await;
        assert_eq!(audible_count(&srcs), 1);
        assert_eq!(srcs.iter().flatten().next().cloned(), head);
    }));
}

#[test]
#[ignore = "adversarial live"]
fn adv_clear_during_xf() {
    adv_run(|port| Box::pin(async move {
        let r = Rig::new(port, &["A", "B", "C"]).await;
        r.play(0).await;
        r.h.handle(MpdCommand::Next).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        r.h.handle(MpdCommand::Clear).await;
        adv_fade_landed(&r, "clear-during-xf").await;
        let (srcs, _, _) = adv_settled(&r, "clear-during-xf").await;
        assert_eq!(audible_count(&srcs), 0, "nothing audible after clear");
    }));
}

#[test]
#[ignore = "adversarial live"]
fn adv_pause_during_xf() {
    adv_run(|port| Box::pin(async move {
        let r = Rig::new(port, &["A", "B", "C"]).await;
        r.play(0).await;
        r.h.handle(MpdCommand::Next).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        r.h.handle(MpdCommand::Pause(Some(true))).await;
        adv_fade_landed(&r, "pause-during-xf").await;
        let (srcs, _, _) = adv_settled(&r, "pause-during-xf").await;
        assert_eq!(audible_count(&srcs), 0, "nothing audible after pause");
        r.h.handle(MpdCommand::Pause(Some(false))).await;
        let (srcs, head, _) = adv_settled(&r, "resume-after-pause-during-xf").await;
        assert_eq!(audible_count(&srcs), 1);
        assert_eq!(srcs.iter().flatten().next().cloned(), head);
    }));
}

#[test]
#[ignore = "adversarial live"]
fn adv_setvol_during_xf() {
    adv_run(|port| Box::pin(async move {
        let r = Rig::new(port, &["A", "B", "C"]).await;
        r.play(0).await;
        r.h.handle(MpdCommand::Next).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        r.h.handle(MpdCommand::SetVol(40)).await;
        let (srcs, head, vols) = adv_settled(&r, "setvol-during-xf").await;
        assert_eq!(audible_count(&srcs), 1, "one deck after setvol mid-xf");
        assert_eq!(srcs.iter().flatten().next().cloned(), head);
        let v = srcs.iter().zip(&vols).find(|(s, _)| s.is_some()).map(|(_, v)| *v).unwrap();
        assert!((v - 40.0).abs() < 2.0, "audible deck at setvol 40, got {v}");
    }));
}

#[test]
#[ignore = "adversarial live"]
fn adv_stop_during_xf() {
    adv_run(|port| Box::pin(async move {
        let r = Rig::new(port, &["A", "B", "C"]).await;
        r.play(0).await;
        r.h.handle(MpdCommand::Next).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        r.h.handle(MpdCommand::Stop).await;
        let (srcs, _, _) = adv_settled(&r, "stop-during-xf").await;
        assert_eq!(audible_count(&srcs), 0);
        r.h.handle(MpdCommand::Play(None)).await;
        let (srcs, head, _) = adv_settled(&r, "play-after-stop-during-xf").await;
        assert_eq!(audible_count(&srcs), 1);
        assert_eq!(srcs.iter().flatten().next().cloned(), head);
    }));
}

/// X is 3 s long: skip off X with ~0.6 s left so X hits EOF inside the overlap.
/// Intent: head lands on Y (the skip target), never double-advances to C.
#[test]
#[ignore = "adversarial live"]
fn adv_outgoing_eof_inside_window() {
    adv_run(|port| Box::pin(async move {
        let r = Rig::new(port, &["X", "Y", "C"]).await;
        r.h.handle(MpdCommand::Play(Some(0))).await;
        tokio::time::sleep(Duration::from_millis(2400)).await;
        r.h.handle(MpdCommand::Next).await;
        let (srcs, head, _) = adv_settled(&r, "outgoing-eof-in-window").await;
        assert_eq!(head.as_deref(), Some("Y"), "no double advance");
        assert_eq!(audible_count(&srcs), 1);
        assert!(srcs.iter().any(|s| s.as_deref() == Some("Y")));
    }));
}

#[test]
#[ignore = "adversarial live"]
fn adv_churn() {
    adv_run(|port| Box::pin(async move {
        let r = Rig::new(port, &["A", "B", "C", "D"]).await;
        r.play(0).await;
        r.h.handle(MpdCommand::Next).await;
        tokio::time::sleep(Duration::from_millis(80)).await;
        r.h.handle(MpdCommand::Previous).await;
        tokio::time::sleep(Duration::from_millis(80)).await;
        r.h.handle(MpdCommand::Next).await;
        tokio::time::sleep(Duration::from_millis(80)).await;
        r.h.handle(MpdCommand::Next).await;
        tokio::time::sleep(Duration::from_millis(80)).await;
        r.h.handle(MpdCommand::Previous).await;
        let (srcs, head, _) = adv_settled(&r, "churn").await;
        assert_eq!(head.as_deref(), Some("B"));
        assert_eq!(audible_count(&srcs), 1);
        assert!(srcs.iter().any(|s| s.as_deref() == Some("B")));
    }));
}

// ── adversarial protocol-surface repros (te-adv-2) ──────────────────────────

fn kv(r: MpdResponse) -> Map<String, String> {
    match r {
        MpdResponse::Pairs(p) => p.into_iter().collect(),
        other => panic!("not pairs: {other:?}"),
    }
}

/// state/song/songid/elapsed/duration as a client sees them.
async fn snap(h: &HypodjHandler, tag: &str) -> Map<String, String> {
    let s = kv(h.handle(MpdCommand::Status).await);
    let c = kv(h.handle(MpdCommand::CurrentSong).await);
    eprintln!(
        "ADV {tag}: state={} song={:?} songid={:?} elapsed={:?} dur={:?} | cur.Id={:?} cur.Title={:?}",
        s.get("state").map(|x| x.as_str()).unwrap_or("-"),
        s.get("song"), s.get("songid"), s.get("elapsed"), s.get("duration"),
        c.get("Id"), c.get("Title"),
    );
    let mut m = s;
    if let Some(v) = c.get("Id") { m.insert("cur_id".into(), v.clone()); }
    if let Some(v) = c.get("Title") { m.insert("cur_title".into(), v.clone()); }
    m
}

fn el(m: &Map<String, String>) -> f64 {
    m.get("elapsed").and_then(|v| v.parse().ok()).unwrap_or(-1.0)
}

/// After a transition settles, status.songid must equal currentsong.Id and elapsed must advance.
async fn assert_live(h: &HypodjHandler, tag: &str) {
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let a = snap(h, &format!("{tag}-a")).await;
    tokio::time::sleep(Duration::from_millis(700)).await;
    let b = snap(h, &format!("{tag}-b")).await;
    assert_eq!(a.get("state").map(String::as_str), Some("play"), "{tag}: state");
    assert_eq!(a.get("songid"), a.get("cur_id"), "{tag}: status songid vs currentsong Id");
    assert!(el(&b) > el(&a) + 0.3, "{tag}: elapsed frozen {} -> {}", el(&a), el(&b));
}

// Run: ADV=name nix develop --command cargo test -j2 -p hypodj-core -- --ignored adv_ --nocapture --test-threads=1
#[test]
#[ignore = "live libmpv ao=null adversarial protocol run"]
fn adv_scenarios() {
    let port = serve_tones();
    let which = std::env::var("ADV").unwrap_or_default();
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let big = std::thread::Builder::new().stack_size(256 << 20).spawn(move || { rt.block_on(async {
        let run = |n: &str| which.is_empty() || which.split(',').any(|w| w == n);
        if run("baseline") {
            let r = Rig::new(port, &["A", "B", "C"]).await;
            r.play(0).await;
            assert_live(&r.h, "baseline-first-play").await;
            r.h.handle(MpdCommand::Next).await;
            assert_live(&r.h, "baseline-single-next").await;
        }
        if run("next-during-xf") {
            let r = Rig::new(port, &["A", "B", "C", "D"]).await;
            r.play(0).await;
            r.h.handle(MpdCommand::Next).await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            snap(&r.h, "nxf-mid1").await;
            r.h.handle(MpdCommand::Next).await;
            snap(&r.h, "nxf-after2nd").await;
            assert_live(&r.h, "next-during-xf").await;
            let s = snap(&r.h, "nxf-final").await;
            assert_eq!(s.get("song").map(String::as_str), Some("2"), "two nexts -> pos 2");
        }
        if run("seek-during-xf") {
            let r = Rig::new(port, &["A", "B", "C"]).await;
            r.play(0).await;
            r.h.handle(MpdCommand::Next).await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            // 2.0 rather than 4.0: the 8 s tone must not reach its own end inside
            // assert_live's 3.2 s window, which would sample across a track change.
            r.h.handle(MpdCommand::SeekCur { secs: 2.0, relative: false }).await;
            snap(&r.h, "sxf-after-seek").await;
            tokio::time::sleep(Duration::from_millis(500)).await;
            let s = snap(&r.h, "sxf-seek+500ms").await;
            assert!(el(&s) >= 2.3, "seek during xf: elapsed {} 500ms after seekcur 2.0", el(&s));
            assert_live(&r.h, "seek-during-xf").await;
        }
        if run("stop-during-xf") {
            let r = Rig::new(port, &["A", "B", "C"]).await;
            r.play(0).await;
            r.h.handle(MpdCommand::Next).await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            r.h.handle(MpdCommand::Stop).await;
            let s = snap(&r.h, "stxf-after-stop").await;
            assert_eq!(s.get("state").map(String::as_str), Some("stop"));
            tokio::time::sleep(Duration::from_millis(3500)).await;
            let s = snap(&r.h, "stxf-later").await;
            assert_eq!(s.get("state").map(String::as_str), Some("stop"), "stop must stick");
            let (probes, _) = r.h.player.witness_probe().await;
            for p in &probes {
                assert!(src_of(p).is_none(), "deck still audible after stop: {p:?}");
            }
        }
        if run("pause-during-xf") {
            let r = Rig::new(port, &["A", "B", "C"]).await;
            r.play(0).await;
            r.h.handle(MpdCommand::Next).await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            r.h.handle(MpdCommand::Pause(Some(true))).await;
            snap(&r.h, "pxf-imm").await;
            tokio::time::sleep(Duration::from_millis(500)).await;
            snap(&r.h, "pxf-500").await;
            tokio::time::sleep(Duration::from_millis(2000)).await;
            // The playhead honestly moves while the pause ramps down (startle-safe slew,
            // about five seconds from the baseline); "frozen" is asserted once it landed.
            adv_fade_landed(&r, "pause-during-xf").await;
            let a = snap(&r.h, "pxf-a").await;
            tokio::time::sleep(Duration::from_millis(800)).await;
            let b = snap(&r.h, "pxf-b").await;
            assert_eq!(b.get("state").map(String::as_str), Some("pause"));
            assert!((el(&a) - el(&b)).abs() < 0.05, "elapsed moved while paused");
            r.h.handle(MpdCommand::Pause(Some(false))).await;
            assert_live(&r.h, "pause-during-xf-resume").await;
        }
        if run("delete-current-during-xf") {
            let r = Rig::new(port, &["A", "B", "C", "D"]).await;
            r.play(0).await;
            r.h.handle(MpdCommand::Next).await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            snap(&r.h, "dxf-before").await;
            r.h.handle(MpdCommand::Delete(Some("1".into()))).await;
            snap(&r.h, "dxf-after").await;
            let (probes, active) = r.h.player.witness_probe().await;
            eprintln!("ADV dxf decks active={active:?} {probes:?}");
            assert_live(&r.h, "delete-current-during-xf").await;
        }
        if run("delete-outgoing-during-xf") {
            let r = Rig::new(port, &["A", "B", "C", "D"]).await;
            r.play(0).await;
            r.h.handle(MpdCommand::Next).await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            r.h.handle(MpdCommand::Delete(Some("0".into()))).await;
            let s = snap(&r.h, "doxf-after").await;
            assert_eq!(s.get("song").map(String::as_str), Some("0"));
            assert_live(&r.h, "delete-outgoing-during-xf").await;
        }
        if run("consume") {
            let r = Rig::new(port, &["A", "B", "C"]).await;
            r.h.handle(MpdCommand::Consume(true)).await;
            r.play(0).await;
            r.h.handle(MpdCommand::Next).await;
            tokio::time::sleep(Duration::from_millis(2500)).await;
            let s = snap(&r.h, "cons-after-next").await;
            assert_eq!(s.get("playlistlength").map(String::as_str), Some("2"), "consume next evicts A only");
            assert_live(&r.h, "consume").await;
        }
        if run("single-eof") {
            let r = Rig::new(port, &["X", "Y"]).await;
            r.h.handle(MpdCommand::Single(true)).await;
            r.h.handle(MpdCommand::Play(Some(0))).await;
            tokio::time::sleep(Duration::from_millis(6500)).await;
            let s = snap(&r.h, "single-eof").await;
            assert_eq!(s.get("state").map(String::as_str), Some("stop"), "single stops after X");
        }
        if run("single-next") {
            let r = Rig::new(port, &["A", "B"]).await;
            r.h.handle(MpdCommand::Single(true)).await;
            r.play(0).await;
            r.h.handle(MpdCommand::Next).await;
            assert_live(&r.h, "single-next").await;
            let s = snap(&r.h, "single-next").await;
            assert_eq!(s.get("song").map(String::as_str), Some("1"));
        }
        if run("repeat-one") {
            let r = Rig::new(port, &["X", "Y"]).await;
            r.h.handle(MpdCommand::Repeat(true)).await;
            r.h.handle(MpdCommand::Single(true)).await;
            r.h.handle(MpdCommand::Play(Some(0))).await;
            tokio::time::sleep(Duration::from_millis(4500)).await;
            let s = snap(&r.h, "r1-after-eof").await;
            assert_eq!(s.get("song").map(String::as_str), Some("0"), "repeat+single loops X");
            assert_live(&r.h, "repeat-one").await;
        }
        if run("repeat-wrap") {
            let r = Rig::new(port, &["X", "P"]).await;
            r.h.handle(MpdCommand::Repeat(true)).await;
            r.h.handle(MpdCommand::Play(Some(1))).await;
            tokio::time::sleep(Duration::from_millis(4500)).await;
            let s = snap(&r.h, "rw-after-eof").await;
            assert_eq!(s.get("song").map(String::as_str), Some("0"), "repeat wraps");
            assert_live(&r.h, "repeat-wrap").await;
        }
        if run("random") {
            let r = Rig::new(port, &["A", "B", "C", "D", "E"]).await;
            r.h.handle(MpdCommand::Random(true)).await;
            r.play(0).await;
            for i in 0..3 {
                r.h.handle(MpdCommand::Next).await;
                assert_live(&r.h, &format!("random-{i}")).await;
            }
        }
        if run("clear-add-play") {
            let r = Rig::new(port, &["A", "B"]).await;
            r.play(0).await;
            r.h.handle(MpdCommand::Clear).await;
            let s = snap(&r.h, "cap-after-clear").await;
            assert_eq!(s.get("state").map(String::as_str), Some("stop"));
            r.h.enqueue_song_for_test(song("D")).await;
            r.h.handle(MpdCommand::Play(Some(0))).await;
            assert_live(&r.h, "clear-add-play").await;
        }
        if run("clear-only") {
            let r = Rig::new(port, &["A", "B"]).await;
            r.play(0).await;
            r.h.handle(MpdCommand::Clear).await;
            for i in 0..8 {
                tokio::time::sleep(Duration::from_millis(500)).await;
                let (pr, _) = r.h.player.witness_probe().await;
                eprintln!("ADV clear-only t+{}ms decks: {:?}", (i + 1) * 500, pr.iter().map(|p| (p.path.is_some(), p.core_idle, p.volume)).collect::<Vec<_>>());
            }
            tokio::time::sleep(Duration::from_millis(3000)).await;
            let s = snap(&r.h, "clear-only").await;
            assert_eq!(s.get("state").map(String::as_str), Some("stop"));
            let (probes, _) = r.h.player.witness_probe().await;
            for p in &probes {
                assert!(src_of(p).is_none(), "state=stop but deck still audible 3s after clear: {probes:?}");
            }
        }
        if run("clear-end") {
            let r = Rig::new(port, &["A", "B"]).await;
            r.play(0).await;
            r.h.handle(MpdCommand::Clear).await;
            let mut silent_at = None;
            for i in 0..60 {
                tokio::time::sleep(Duration::from_millis(500)).await;
                let (pr, _) = r.h.player.witness_probe().await;
                if pr.iter().all(|p| src_of(p).is_none()) && silent_at.is_none() {
                    silent_at = Some((i + 1) * 500);
                    eprintln!("ADV clear-end silent at {}ms decks {:?}", (i + 1) * 500, pr.iter().map(|p| (p.path.is_some(), p.volume)).collect::<Vec<_>>());
                }
            }
            assert!(silent_at.is_some(), "deck never fell silent after clear (30s)");
            let v = kv(r.h.handle(MpdCommand::Status).await);
            eprintln!("ADV clear-end volume after {:?}", v.get("volume"));
        }
        if run("clear-explicit-stop") {
            let r = Rig::new(port, &["A", "B"]).await;
            r.play(0).await;
            r.h.handle(MpdCommand::Clear).await;
            tokio::time::sleep(Duration::from_millis(500)).await;
            r.h.handle(MpdCommand::Stop).await;
            // The stop takes over the clear's slow fade with its own short one (the
            // pause length plus the audio path's lead), never a cut.
            tokio::time::sleep(Duration::from_millis(1500)).await;
            let (pr, _) = r.h.player.witness_probe().await;
            assert!(pr.iter().all(|p| src_of(p).is_none()), "explicit stop after clear left audio: {pr:?}");
        }
        if run("stop-fade-audible") {
            // a plain stop while playing: reported stopped at once, the deck fades out
            let r = Rig::new(port, &["A", "B"]).await;
            r.play(0).await;
            r.h.handle(MpdCommand::Stop).await;
            let (pr, _) = r.h.player.witness_probe().await;
            eprintln!("ADV stop immediately decks {:?}", pr.iter().map(|p| (p.path.is_some(), p.volume)).collect::<Vec<_>>());
        }
        if run("pause-steady") {
            let r = Rig::new(port, &["A", "B", "C"]).await;
            r.play(0).await;
            r.h.handle(MpdCommand::Pause(Some(true))).await;
            tokio::time::sleep(Duration::from_millis(1500)).await;
            let s = snap(&r.h, "pause-steady").await;
            assert_eq!(s.get("state").map(String::as_str), Some("pause"));
        }
        if run("clear-then-stop") {
            let r = Rig::new(port, &["A", "B"]).await;
            r.play(0).await;
            r.h.handle(MpdCommand::Clear).await;
            r.h.handle(MpdCommand::Play(None)).await;
            // The clear's fade-out is held to the startle-safe slew (about 5 s from the
            // baseline, see clear-end); silence is asserted once it landed.
            adv_fade_landed(&r, "clear-then-stop").await;
            tokio::time::sleep(Duration::from_millis(3000)).await;
            let s = snap(&r.h, "cts").await;
            assert_eq!(s.get("state").map(String::as_str), Some("stop"));
            let (probes, _) = r.h.player.witness_probe().await;
            for p in &probes {
                assert!(src_of(p).is_none(), "state=stop but deck still audible 3s after clear: {probes:?}");
            }
        }
        if run("play-during-xf") {
            let r = Rig::new(port, &["A", "B", "C", "D"]).await;
            r.play(0).await;
            r.h.handle(MpdCommand::Next).await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            r.h.handle(MpdCommand::Play(Some(3))).await;
            snap(&r.h, "pdxf").await;
            assert_live(&r.h, "play-during-xf").await;
            let s = snap(&r.h, "pdxf-final").await;
            assert_eq!(s.get("song").map(String::as_str), Some("3"));
        }
        if run("prev-during-xf") {
            let r = Rig::new(port, &["A", "B", "C"]).await;
            r.play(0).await;
            r.h.handle(MpdCommand::Next).await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            r.h.handle(MpdCommand::Previous).await;
            assert_live(&r.h, "prev-during-xf").await;
        }
    }); rt.shutdown_timeout(Duration::from_secs(2)); }).unwrap();
    big.join().unwrap();
}

/// Review finding on task 01m8jjj: a restored PAUSE whose saved elapsed lies past its
/// track's end (110.5 s on a 3 s track) loaded with an unchecked `start=110.5` and an
/// UNPAUSED deck, so mpv hit EOF at once and the advance played the NEXT track aloud
/// while `status` said `pause`. A paused restore makes no sound, and status matches the
/// deck: polled for 3 s, the player never runs and the head never moves.
#[test]
#[ignore = "live libmpv ao=null: a paused restore past the track end stays silent and put"]
fn adv_paused_restore_saved_elapsed_past_end() {
    adv_run(|port| Box::pin(async move {
        let r = Rig::new(port, &[]).await;
        let s = crate::resume::ResumeState {
            schema_version: crate::resume::RESUME_SCHEMA_VERSION,
            queue: vec![crate::resume::ResumeItem::song("X"), crate::resume::ResumeItem::song("L")],
            current: Some(0),
            elapsed_secs: 110.5,
            volume: 50,
            play_state: crate::resume::ResumePlayState::Paused,
            playlist_version: 1,
            saved_at_unix: 1,
            continuation: false,
            continuation_walk: false,
            excludes: Vec::new(),
        };
        r.h.restore(&s).await.expect("restore resolves against the tone server");
        let t0 = tokio::time::Instant::now();
        while t0.elapsed() < Duration::from_secs(3) {
            let m = snap(&r.h, "paused-restore").await;
            assert_eq!(m.get("state").map(String::as_str), Some("pause"), "status stays paused");
            assert_eq!(m.get("song").map(String::as_str), Some("0"), "the head never moves");
            assert_ne!(r.h.player.state(), PlayState::Playing, "the deck never runs");
            assert!(el(&m) <= 3.0, "status claims no elapsed past the 3 s track: {}", el(&m));
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        // And a play gesture resumes the SAVED row, from the top (the offset was not a
        // position inside it).
        r.h.set_pause(Some(false)).await.expect("resume");
        tokio::time::sleep(Duration::from_millis(800)).await;
        let m = snap(&r.h, "resumed").await;
        assert_eq!(m.get("state").map(String::as_str), Some("play"));
        assert_eq!(m.get("song").map(String::as_str), Some("0"));
        assert!(el(&m) < 2.5, "resumed inside the track, not past it: {}", el(&m));
    }));
}

/// Drive `trigger` against a SETTLED pause of A at ~3 s and return (elapsed at the
/// pause, elapsed 600 ms after the trigger, the audible volume of every sample taken
/// in the first 2 s after it). The pause is settled first (the deck is frozen at
/// silence), which is the state the bare-`play` restart bug was observed in.
async fn adv_start_from_pause<F>(r: &Rig, tag: &str, trigger: F) -> (f64, f64, Vec<f64>)
where
    F: std::future::Future<Output = ()>,
{
    r.play(0).await;
    adv_start_from_pause_at(r, 0, tag, trigger).await
}

/// [`adv_start_from_pause`] over a row the caller already started (`_row` names it
/// for the reader).
async fn adv_start_from_pause_at<F>(r: &Rig, _row: usize, tag: &str, trigger: F) -> (f64, f64, Vec<f64>)
where
    F: std::future::Future<Output = ()>,
{
    tokio::time::sleep(Duration::from_millis(1500)).await;
    r.h.handle(MpdCommand::Pause(Some(true))).await;
    adv_fade_landed(r, &format!("{tag}-pause")).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let before = el(&snap(&r.h, &format!("{tag}-paused")).await);
    assert!(before > 2.0, "{tag}: the pause sits inside the track: {before}");
    trigger.await;
    let t0 = tokio::time::Instant::now();
    let mut vols = Vec::new();
    let mut after = -1.0;
    while t0.elapsed() < Duration::from_millis(2000) {
        let (probes, _) = r.h.player.witness_probe().await;
        let v = probes
            .iter()
            .filter(|p| src_of(p).is_some())
            .map(|p| p.volume)
            .fold(0.0, f64::max);
        vols.push(v);
        if after < 0.0 && t0.elapsed() >= Duration::from_millis(600) {
            after = el(&snap(&r.h, &format!("{tag}-after")).await);
        }
        tokio::time::sleep(Duration::from_millis(SAMPLE_MS)).await;
    }
    eprintln!("ADV {tag}: before={before} after={after} vols[..12]={:?}", &vols[..vols.len().min(12)]);
    (before, after, vols)
}

/// The loudest audible deck volume every sample for 2 s.
async fn adv_sample_vols(r: &Rig) -> Vec<f64> {
    let t0 = tokio::time::Instant::now();
    let mut vols = Vec::new();
    while t0.elapsed() < Duration::from_millis(2000) {
        let (probes, _) = r.h.player.witness_probe().await;
        vols.push(probes.iter().filter(|p| src_of(p).is_some()).map(|p| p.volume).fold(0.0, f64::max));
        tokio::time::sleep(Duration::from_millis(SAMPLE_MS)).await;
    }
    eprintln!("ADV vols[..12]={:?}", &vols[..vols.len().min(12)]);
    vols
}

/// A start out of a pause is startle-safe: the first ~60 ms are far below the level
/// it settles at (a ramp), never a step to the full baseline.
fn assert_ramped(tag: &str, vols: &[f64]) {
    let settled = *vols.last().expect("samples");
    assert!(settled > 50.0, "{tag}: playback settles audible: {settled}");
    let early = vols.iter().take(6).cloned().fold(0.0, f64::max);
    assert!(early < settled * 0.5, "{tag}: a step, not a ramp: early {early} vs settled {settled}");
}

/// t:01m8jrs. A bare MPD `play` while paused RESUMES (MPD semantics), from where it
/// paused, ramping up through the fade slot - it used to reload the track at 0:00 at
/// the full baseline (elapsed 3.749 -> 0.203 at once).
#[test]
#[ignore = "live libmpv ao=null: bare play while paused resumes, ramped"]
fn adv_bare_play_while_paused_resumes() {
    adv_run(|port| Box::pin(async move {
        let r = Rig::new(port, &["A", "B"]).await;
        let (before, after, vols) =
            adv_start_from_pause(&r, "bare-play", async { r.h.handle(MpdCommand::Play(None)).await; }).await;
        assert!(after >= before, "bare play resumed in place, not restarted: {before} -> {after}");
        assert_ramped("bare-play", &vols);
        assert_eq!(snap(&r.h, "bare-play-final").await.get("song").map(String::as_str), Some("0"));
    }));
}

/// Bare `playid` while paused is the same resume.
#[test]
#[ignore = "live libmpv ao=null: bare playid while paused resumes, ramped"]
fn adv_bare_playid_while_paused_resumes() {
    adv_run(|port| Box::pin(async move {
        let r = Rig::new(port, &["A", "B"]).await;
        let (before, after, vols) =
            adv_start_from_pause(&r, "bare-playid", async { r.h.handle(MpdCommand::PlayId(None)).await; }).await;
        assert!(after >= before, "bare playid resumed in place: {before} -> {after}");
        assert_ramped("bare-playid", &vols);
    }));
}

/// An EXPLICIT `play <current pos>` / `playid <current id>` while paused restarts the
/// track, as real MPD does - but the start ramps from silence like every other start.
#[test]
#[ignore = "live libmpv ao=null: explicit play of the paused row restarts it, ramped"]
fn adv_explicit_play_while_paused_restarts_ramped() {
    adv_run(|port| Box::pin(async move {
        let r = Rig::new(port, &["A", "B"]).await;
        let (before, after, vols) =
            adv_start_from_pause(&r, "play-0", async { r.h.handle(MpdCommand::Play(Some(0))).await; }).await;
        assert!(after < before && after < 1.5, "play 0 restarts the row: {before} -> {after}");
        assert_ramped("play-0", &vols);

        let r = Rig::new(port, &["A", "B"]).await;
        let id = qid_at(&r.h, 0);
        let (before, after, vols) =
            adv_start_from_pause(&r, "playid-cur", async { r.h.handle(MpdCommand::PlayId(Some(id))).await; }).await;
        assert!(after < before && after < 1.5, "playid <cur> restarts the row: {before} -> {after}");
        assert_ramped("playid-cur", &vols);

        // A different row out of a pause ramps too.
        let r = Rig::new(port, &["A", "B"]).await;
        let (_, after, vols) =
            adv_start_from_pause(&r, "play-1", async { r.h.handle(MpdCommand::Play(Some(1))).await; }).await;
        assert!(after < 1.5, "play 1 starts B at its top: {after}");
        assert_ramped("play-1", &vols);
    }));
}

/// t:01m8k2v. `next` / `previous` while paused PLAY the target, as real MPD does
/// (`PlayerControl::Play` unpauses a paused player), rising from silence through the
/// fade slot - they used to load it at the full baseline.
#[test]
#[ignore = "live libmpv ao=null: skip while paused plays the target, ramped"]
fn adv_skip_while_paused_plays_ramped() {
    adv_run(|port| Box::pin(async move {
        let r = Rig::new(port, &["A", "B"]).await;
        let (_, after, vols) =
            adv_start_from_pause(&r, "next-paused", async { r.h.handle(MpdCommand::Next).await; }).await;
        assert!(after < 1.5, "next starts B at its top: {after}");
        assert_ramped("next-paused", &vols);
        let st = snap(&r.h, "next-paused-final").await;
        assert_eq!(st.get("state").map(String::as_str), Some("play"));
        assert_eq!(st.get("song").map(String::as_str), Some("1"));

        let r = Rig::new(port, &["A", "B"]).await;
        r.h.handle(MpdCommand::Play(Some(1))).await;
        tokio::time::sleep(Duration::from_millis(1200)).await;
        let (_, after, vols) = adv_start_from_pause_at(&r, 1, "prev-paused", async {
            r.h.handle(MpdCommand::Previous).await;
        })
        .await;
        assert!(after < 1.5, "previous starts A at its top: {after}");
        assert_ramped("prev-paused", &vols);
        assert_eq!(snap(&r.h, "prev-paused-final").await.get("song").map(String::as_str), Some("0"));
    }));
}

/// t:01m8k2v. A start from a STOPPED deck (`play`, `play N`, `next`) rises from silence
/// too: there is no stopped-deck exception to the startle-safe rule.
#[test]
#[ignore = "live libmpv ao=null: play from a stopped deck ramps"]
fn adv_play_from_stopped_ramped() {
    adv_run(|port| Box::pin(async move {
        for (tag, cmd) in [
            ("play-stopped", MpdCommand::Play(None)),
            ("play-1-stopped", MpdCommand::Play(Some(1))),
            ("next-stopped", MpdCommand::Next),
        ] {
            let r = Rig::new(port, &["A", "B", "C"]).await;
            r.play(0).await;
            r.h.handle(MpdCommand::Stop).await;
            adv_fade_landed(&r, &format!("{tag}-stop")).await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert_eq!(snap(&r.h, tag).await.get("state").map(String::as_str), Some("stop"));
            r.h.handle(cmd).await;
            let vols = adv_sample_vols(&r).await;
            assert_ramped(tag, &vols);
            assert_eq!(snap(&r.h, &format!("{tag}-final")).await.get("state").map(String::as_str), Some("play"));
        }
    }));
}

// ── the DJ voice, measured in the mix ───────────────────────────────────────

/// Tone level (dB re a full-scale sine) of `freq` in the 50 ms window centred `t` s into
/// the capture, by Goertzel on the left channel.
fn tone_db(x: &[f32], freq: f64, t: f64) -> f64 {
    let fs = crate::handler::listen::FS as f64;
    let n = (0.05 * fs) as usize;
    let c = (t * fs) as isize - n as isize / 2;
    if c < 0 || c as usize + n > x.len() {
        return f64::NEG_INFINITY;
    }
    let w = 2.0 * std::f64::consts::PI * freq / fs;
    let coeff = 2.0 * w.cos();
    let (mut s1, mut s2) = (0.0f64, 0.0f64);
    for (i, v) in x[c as usize..c as usize + n].iter().enumerate() {
        // Hann window: keeps a neighbouring fixture tone out of this bin.
        let h = 0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / (n - 1) as f64).cos();
        let s0 = *v as f64 * h + coeff * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    let p = s1 * s1 + s2 * s2 - coeff * s1 * s2;
    // A full-scale sine through a Hann window peaks at amplitude n/4.
    let amp = 2.0 * p.max(1e-30).sqrt() / (n as f64 / 2.0);
    20.0 * amp.max(1e-12).log10()
}

/// The DJ voice over the real two-deck pair, summed by a private PipeWire graph and
/// captured to a WAV (never a speaker). Asserts BY MEASUREMENT of the file: both the
/// music and the voice are present; the music sits ~10 dB under while the voice
/// speaks and comes back after; a GAPLESS track change during the voice does not cut
/// it; and a skip mid-voice cuts it within the output buffer while the music returns.
#[test]
#[ignore = "needs a real libmpv runtime and the private PipeWire graph of scripts/private-graph"]
fn voice_layer_live_mix() {
    use crate::handler::listen;
    use crate::voice::{MpvVoice, VoiceAudio};
    let remote = std::env::var("PIPEWIRE_REMOTE").expect("PIPEWIRE_REMOTE (run scripts/private-graph)");
    let rt_dir = std::env::var("PIPEWIRE_RUNTIME_DIR").expect("PIPEWIRE_RUNTIME_DIR (run scripts/private-graph)");
    for (k, v) in [("PIPEWIRE_RUNTIME_DIR", rt_dir.clone()), ("XDG_RUNTIME_DIR", std::env::var("XDG_RUNTIME_DIR").unwrap_or_default())] {
        assert!(!v.starts_with("/run/user/"), "{k}={v} is the user's session: refusing to play there");
    }
    assert!(std::path::Path::new(&rt_dir).join(&remote).exists(), "no private PipeWire socket at {rt_dir}/{remote}");
    let dir = std::env::var_os("HYPODJ_LISTEN_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("hypodj-voice-listen"));
    std::fs::create_dir_all(&dir).expect("listen dir");

    // Fixture frequencies: tone i is 220 + 110 i Hz (see serve_tones).
    let f_of = |id: &str| 220.0 + 110.0 * library().iter().position(|(i, ..)| *i == id).unwrap() as f64;
    let (f_p, f_q, f_a) = (f_of("P"), f_of("Q"), f_of("A"));
    let f_voice = 1750.0;
    let tone_at = |f: f64, secs: f64, name: &str| {
        let p = dir.join(name);
        // tone_wav is mono 22.05 kHz s16, the shape a TTS chunk arrives in.
        std::fs::write(&p, tone_wav(f, secs)).expect("voice fixture");
        p
    };
    let v1 = tone_at(f_voice, 3.5, "voice-1.wav");
    let v2 = tone_at(f_voice, 4.0, "voice-2.wav");

    let port = serve_tones();
    let lx = Arc::new(Listen::new(&remote, dir.join("voice.wav")));
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("rt");
    let (t_say1, t_say2, t_next) = rt.block_on(async {
        // P (3 s) then Q: consecutive tracks of one album, so the advance is gapless.
        let r = Rig::with(port, Some(lx.clone()), &["P", "Q", "A"]).await;
        let voice = MpvVoice::spawn(&crate::player::AudioOut::Pipewire(remote.clone()), 0.0);
        r.h.set_voice(voice, crate::config::VoiceConfig::default());
        r.h.handle(MpdCommand::Play(Some(0))).await;
        tokio::time::sleep(Duration::from_millis(1200)).await;
        let line = |p: &PathBuf| VoiceLine {
            audio: VoiceAudio::File(p.clone()),
            origin: "witness".into(),
            text: Some("voice fixture".into()),
            at: TalkUp::Now,
        };
        // Line 1 starts ~1.2 s into P and runs across the P -> Q gapless boundary.
        let t1 = std::time::Instant::now();
        r.h.speak(line(&v1)).await.expect("speak 1");
        tokio::time::sleep(Duration::from_millis(6500)).await;
        // Line 2 over Q; a skip lands 1.5 s into it.
        let t2 = std::time::Instant::now();
        r.h.speak(line(&v2)).await.expect("speak 2");
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let tn = std::time::Instant::now();
        r.h.handle(MpdCommand::Next).await;
        let status = kv(r.h.handle(MpdCommand::Status).await);
        assert_eq!(status.get("voice").map(String::as_str), Some("idle"), "status after the skip");
        tokio::time::sleep(Duration::from_millis(3000)).await;
        (t1, t2, tn)
    });
    rt.shutdown_timeout(Duration::from_secs(2));
    let first = lx.stop().expect("capture started");
    let wav = listen::read_wav(&std::fs::read(&lx.wav).expect("read capture")).expect("parse capture");
    let x = &wav.l;
    // Anchor on the SIGNAL, never on wall-clock marks: the private graph runs on a
    // timer driver without RT scheduling and the capture measurably drops whole
    // quanta under load, so capture time is not wall time. Every window below is
    // placed relative to an event SEEN in the file.
    let _ = (first, t_say1, t_say2, t_next);
    let end_s = x.len() as f64 / listen::FS as f64;
    let scan = |from: f64, pred: &dyn Fn(f64) -> bool| {
        (0..).map(|k| from + k as f64 * 0.005).take_while(|t| *t < end_s).find(|t| pred(*t))
    };
    let voice_on = |t: f64| tone_db(x, f_voice, t) > -40.0;
    let s1 = scan(0.0, &voice_on).expect("line 1 onset");
    let e1 = scan(s1 + 0.5, &|t| !voice_on(t)).expect("line 1 end");
    let s2 = scan(e1 + 0.2, &voice_on).expect("line 2 onset");
    let cut2 = scan(s2 + 0.2, &|t| !voice_on(t)).expect("line 2 end");
    let music = |t: f64| [f_p, f_q, f_a].iter().map(|f| tone_db(x, *f, t)).fold(f64::NEG_INFINITY, f64::max);
    let median = |a: f64, b: f64, f: &dyn Fn(f64) -> f64| {
        let mut v: Vec<f64> = (0..).map(|k| a + k as f64 * 0.05).take_while(|t| *t <= b).map(f).collect();
        v.sort_by(|p, q| p.partial_cmp(q).unwrap());
        v[v.len() / 2]
    };
    let music_full = median(s1 - 0.5, s1 - 0.05, &music);
    let voice_before = median(s1 - 0.5, s1 - 0.05, &|t| tone_db(x, f_voice, t));
    let voice_level = median(s1 + 0.3, e1 - 0.3, &|t| tone_db(x, f_voice, t));
    let boundary = scan(s1, &|t| tone_db(x, f_q, t) > tone_db(x, f_p, t)).expect("the P -> Q change");
    let music_ducked = median(s1 + 0.4, boundary - 0.1, &music);
    let q_ducked = median(boundary + 0.1, e1 - 0.1, &music);
    let voice_min_across = (0..=20)
        .map(|k| tone_db(x, f_voice, boundary - 0.5 + k as f64 * 0.05))
        .fold(f64::INFINITY, f64::min);
    let restored = median(e1 + 1.0, s2 - 0.05, &music);
    let ducked_2 = median(s2 + 0.4, cut2 - 0.05, &music);
    let line2_secs = cut2 - s2;
    let a_on = scan(cut2 - 0.5, &|t| tone_db(x, f_a, t) > -40.0).expect("A comes in");
    let a_full = median(end_s - 1.2, end_s - 0.2, &|t| tone_db(x, f_a, t));
    // The level curve, for reading by eye.
    let mut curve = String::from("t\tmusic_db\tvoice_db\n");
    let mut t = 0.0;
    while t < end_s {
        curve.push_str(&format!("{t:.2}\t{:.1}\t{:.1}\n", music(t), tone_db(x, f_voice, t)));
        t += 0.05;
    }
    std::fs::write(dir.join("voice.curve.tsv"), curve).expect("curve");

    let table = format!(
        "line1_on_s\t{s1:.3}\nline1_secs\t{:.3}\nmusic_full_db\t{music_full:.2}\nvoice_before_db\t{voice_before:.2}\n\
         voice_level_db\t{voice_level:.2}\nmusic_under_line1_db\t{music_ducked:.2}\nduck_depth_db\t{:.2}\n\
         gapless_change_after_line_start_s\t{:.3}\nvoice_min_across_change_db\t{voice_min_across:.2}\n\
         next_track_under_line1_db\t{q_ducked:.2}\nmusic_after_line1_db\t{restored:.2}\n\
         music_under_line2_db\t{ducked_2:.2}\nline2_secs_heard_of_4\t{line2_secs:.3}\n\
         next_track_onset_after_cut_ms\t{:.0}\nmusic_after_skip_db\t{a_full:.2}\n",
        e1 - s1,
        music_full - music_ducked,
        boundary - s1,
        (a_on - cut2) * 1000.0,
    );
    std::fs::write(dir.join("voice.tsv"), &table).expect("write table");
    println!("\n{table}\ncapture: {}", lx.wav.display());

    assert!(music_full > -20.0, "the music is in the mix: {music_full}");
    assert!(voice_before < music_full - 30.0, "no voice before the line: {voice_before}");
    assert!(voice_level > -20.0, "the voice is in the mix: {voice_level}");
    assert!((music_full - music_ducked - 10.0).abs() < 1.0, "music ~10 dB under the voice: {}", music_full - music_ducked);
    assert!(boundary > s1 + 0.5 && boundary < e1 - 0.5, "the gapless change fell inside line 1: {}", boundary - s1);
    assert!(voice_min_across > voice_level - 1.0, "the gapless change did not cut the voice: {voice_min_across} vs {voice_level}");
    assert!((music_full - q_ducked - 10.0).abs() < 1.0, "the next track stays ducked under the voice: {q_ducked}");
    assert!((restored - music_full).abs() < 1.0, "the music came back to its level: {restored} vs {music_full}");
    assert!((music_full - ducked_2 - 10.0).abs() < 1.0, "line 2 ducks too: {ducked_2}");
    assert!(line2_secs < 2.5, "the skip cut line 2 early: {line2_secs} s of 4");
    assert!((a_full - music_full).abs() < 1.0, "the next track plays at the full level: {a_full}");
}

// ── audibility after skip and seek (t: skip silence) ────────────────────────

/// The head deck's [`crate::player::Audibility`] over `window`, judged on its LOUDEST
/// post-gain reading (one 64-sample frame per reading, so a single sample can land in
/// a zero crossing's neighbourhood; the max over a few hundred ms is the level).
async fn heard(r: &Rig, window: Duration) -> crate::player::Audibility {
    let end = tokio::time::Instant::now() + window;
    let mut best: Option<crate::player::Audibility> = None;
    while tokio::time::Instant::now() < end {
        if let Some(a) = r.h.player.audibility().await {
            let louder = best.as_ref().is_none_or(|b| {
                a.out_db.unwrap_or(f32::NEG_INFINITY) > b.out_db.unwrap_or(f32::NEG_INFINITY)
            });
            if louder {
                best = Some(a);
            }
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    best.unwrap_or_default()
}

/// Settle, then demand the head is AUDIBLE at its level: mpv unpaused, unmuted and
/// decoding, the commanded gain within a dB of the baseline, and the post-gain meter
/// (what the deck actually sends on) carrying the tone, not silence.
async fn assert_audible(r: &Rig, label: &str, settle: Duration) {
    tokio::time::sleep(settle).await;
    let a = heard(r, Duration::from_millis(600)).await;
    let (want_db, fading) = {
        let st = r.h.state.lock().unwrap();
        (mpv_volume_to_db(st.target_volume as f64), st.fading)
    };
    let head = head_of(&r.h);
    eprintln!("AUDIBLE {label}: head={head:?} fading={fading} want_db={want_db:.1} {a}");
    assert!(!a.pause && !a.mute && !a.core_idle, "{label}: the deck is not playing: {a}");
    assert!((a.gain_db - want_db).abs() < 1.0, "{label}: commanded gain is not the baseline: {a}");
    // The tone is -11 dBFS RMS at unity; anything near the baseline is far above -40.
    let out = a.out_db.unwrap_or(f32::NEG_INFINITY);
    assert!(out as f64 > -40.0 + want_db, "{label}: SILENT after the gesture (post-gain meter): {a}");
}

// A stream slower to open than a crossfade is long: the outgoing track stays at full
// level until the incoming one has audio, and the two then overlap. On the old wall
// clock the outgoing deck was silent a second before anything replaced it.
//
// Run (ao=null, silent): cargo test -j1 -p hypodj-core -- --ignored live_cold_skip_never_leaves_a_gap --nocapture
#[test]
#[ignore = "needs a real libmpv runtime (ao=null, silent); proves a slow stream leaves no gap"]
fn live_cold_skip_never_leaves_a_gap() {
    let (port, delay) = serve_tones_delayed();
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    rt.block_on(async {
        let r = Rig::new(port, &["M", "N"]).await;
        r.h.handle(MpdCommand::Play(Some(0))).await;
        assert_audible(&r, "play", Duration::from_millis(1500)).await;
        // mpv asks twice before it plays (the open, then a range), so about twice this.
        delay.store(1500, std::sync::atomic::Ordering::Relaxed);
        r.h.handle(MpdCommand::Next).await;
        let t0 = tokio::time::Instant::now();
        let (mut held, mut overlapped, mut buffering) = (0, 0, 0);
        while t0.elapsed() < Duration::from_millis(6500) {
            let s = r.sample(t0).await;
            // A deck counts when mpv is pushing its audio AND its commanded level is up.
            let power: f64 = s
                .decks
                .iter()
                .filter(|d| d.src.is_some())
                .map(|d| 10f64.powf(mpv_volume_to_db(d.vol) / 10.0))
                .sum();
            let ms = t0.elapsed().as_millis();
            assert!(power > 0.5, "a dip at {ms} ms: {:?}", s.decks);
            let loud = |id: &str| s.decks.iter().any(|d| d.src.as_deref() == Some(id) && d.vol > 1.0);
            held += (loud("M") && !loud("N")) as usize;
            overlapped += (loud("M") && loud("N")) as usize;
            buffering += r.h.buffering().is_some() as usize;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        eprintln!("COLD SKIP: held={held} overlapped={overlapped} buffering={buffering}");
        assert!(held > 0 && overlapped > 0 && buffering > 0);
        assert_eq!(r.h.buffering(), None);
        assert_audible(&r, "after", Duration::from_millis(500)).await;
        assert_eq!(head_of(&r.h).as_deref(), Some("N"));
    });
    rt.shutdown_timeout(Duration::from_secs(2));
}

// Run (ao=null, silent): cargo test -j1 -p hypodj-core -- --ignored live_skip_and_seek_stay_audible --nocapture
#[test]
#[ignore = "needs a real libmpv runtime (ao=null, silent); proves skip and seek end audible"]
fn live_skip_and_seek_stay_audible() {
    let (port, delay) = serve_tones_delayed();
    let cold = |on: bool| delay.store(if on { 2500 } else { 0 }, std::sync::atomic::Ordering::Relaxed);
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    rt.block_on(async {
        let r = Rig::new(port, &["M", "N", "O", "K", "M", "N", "O", "K", "M", "N"]).await;
        r.h.handle(MpdCommand::Play(Some(0))).await;
        assert_audible(&r, "play", Duration::from_millis(1500)).await;

        // 1. A COLD skip: the incoming stream opens slower than the crossfade is long, so
        //    every gain command of the overlap reaches a deck whose filter does not exist
        //    yet. The commanded level must still be what plays once the audio arrives.
        cold(true);
        r.h.handle(MpdCommand::Next).await;
        assert_audible(&r, "cold-skip", Duration::from_millis(5000)).await;
        cold(false);

        // 2. Rapid skips: three heads inside one crossfade.
        for _ in 0..3 {
            r.h.handle(MpdCommand::Next).await;
            tokio::time::sleep(Duration::from_millis(120)).await;
        }
        assert_audible(&r, "rapid-skips", Duration::from_millis(3500)).await;

        // 3. A skip during a fade: a volume glide in flight when the skip lands.
        r.h.handle(MpdCommand::SetVol(60)).await;
        r.h.handle(MpdCommand::Next).await;
        assert_audible(&r, "skip-during-glide", Duration::from_millis(3500)).await;
        r.h.handle(MpdCommand::SetVol(100)).await;

        // 4. A skip during a pause fade.
        r.h.handle(MpdCommand::Pause(Some(true))).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        r.h.handle(MpdCommand::Next).await;
        assert_audible(&r, "skip-during-pause-fade", Duration::from_millis(3500)).await;

        // 5. Seeks: settled, one issued mid-crossfade, one during a cold skip.
        r.h.handle(MpdCommand::SeekCur { secs: 20.0, relative: false }).await;
        assert_audible(&r, "seek", Duration::from_millis(1000)).await;
        r.h.handle(MpdCommand::Next).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        r.h.handle(MpdCommand::SeekCur { secs: 10.0, relative: false }).await;
        assert_audible(&r, "seek-during-crossfade", Duration::from_millis(2500)).await;
        cold(true);
        r.h.handle(MpdCommand::Next).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        r.h.handle(MpdCommand::SeekCur { secs: 15.0, relative: false }).await;
        assert_audible(&r, "seek-during-cold-skip", Duration::from_millis(5500)).await;
    });
    rt.shutdown_timeout(Duration::from_secs(2));
}
