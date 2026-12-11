//! TEXT TO THE ROOM: the DJ's spoken line rendered by gpud and handed to the voice
//! deck ([`crate::voice`]) chunk by chunk as it is rendered.
//!
//! gpud (the machine's shared local GPU inference worker) answers a `speak` request
//! with one `part` frame per rendered piece of a sentence, then `done`. The first
//! part arrives about a second after the ask on a warm model and the rest stream at
//! about real time, so the line starts playing long before it is fully rendered.
//!
//! The wire client below is hypodj's own, written from gpud's published protocol
//! (the frame, the hello, `speak`, `cancel`, the error kinds); no gpud code is
//! linked, the same choice `hypodj-nl`'s generate client made.
//!
//! CANCEL is the receiver: dropping the [`SpeechStream`] closes the connection, which
//! gpud polls for (a hangup drops what is left of the request), and the client
//! also sends an explicit `cancel` for the request's own job id on a second
//! connection, which halts it at the next frame. No orphan rendering either way.
//!
//! There is NO fallback voice, by decision: gpud absent, busy, or failing is an error
//! the caller reports, and nothing else is played.

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

/// The voice model gpud serves.
pub const MODEL: &str = "qwen3-tts-0.6b";
/// The protocol version spoken in the hello.
const PROTOCOL: u64 = 1;
/// How long gpud may HOLD the request (memory gate, queue) before it answers `busy`.
/// A DJ line that waits longer than this is stale; gpud only answers `busy` to a
/// request that carries a deadline.
pub const SPEAK_DEADLINE: Duration = Duration::from_secs(8);
/// How long the ask waits for its FIRST part, connect and hello included. A model
/// that has to load (an idle eviction) fits; the first-ever pack does not, and is
/// answered as unavailable rather than waited on.
pub const FIRST_PART_TIMEOUT: Duration = Duration::from_secs(30);
/// Between two parts: a silent worker past this is treated as gone.
pub const PART_GAP_TIMEOUT: Duration = Duration::from_secs(30);
/// The most JSON one reply frame may carry.
const MAX_JSON_PART: usize = 1 << 20;
/// The most audio one part may carry: a minute of f32 mono at 48 kHz.
const MAX_BINARY_PART: usize = 48_000 * 60 * 4;

/// What one line asks for.
#[derive(Debug, Clone, PartialEq)]
pub struct SpeakAsk {
    pub text: String,
    /// The model's language word: `en`, `pt` or `auto`.
    pub lang: String,
    /// A voice of the model, or `auto` (by language).
    pub voice: String,
}

/// One rendered piece of the line, mono f32 at `rate`.
#[derive(Debug, Clone, PartialEq)]
pub struct SpeechPart {
    pub rate: u32,
    pub samples: Vec<f32>,
}

/// Why a line could not be (fully) rendered. Every variant is reported as-is; none is
/// answered with another voice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TtsError {
    /// No socket, or nothing listening on it.
    Unavailable(String),
    /// gpud held the request past its deadline.
    Busy { retry_after_s: u64, why: String },
    /// Any other refusal or failure (input, paused, device lost, protocol).
    Failed(String),
}

impl std::fmt::Display for TtsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TtsError::Unavailable(m) => write!(f, "gpud unavailable: {m}"),
            TtsError::Busy { retry_after_s, why } => write!(f, "gpud busy (retry after {retry_after_s} s): {why}"),
            TtsError::Failed(m) => write!(f, "gpud failed: {m}"),
        }
    }
}

/// The parts of one line, in order; `None` after the last. Dropping it cancels the
/// rendering.
pub type SpeechStream = mpsc::Receiver<Result<SpeechPart, TtsError>>;

/// Something that renders a line to speech, streamed. The daemon's is [`GpudTts`];
/// tests use a canned one.
pub trait SpeechSource: Send + Sync {
    fn speak(&self, ask: SpeakAsk) -> SpeechStream;
}

/// The language a line is spoken in, when `lang auto`: Portuguese by its letters or
/// its commonest words, English by its commonest words, else left to the model. It
/// only picks the voice and the model's language row; it never widens what is said.
pub fn guess_lang(text: &str) -> &'static str {
    let lower = text.to_lowercase();
    if lower.chars().any(|c| matches!(c, 'ã' | 'õ' | 'ç' | 'â' | 'ê' | 'ô' | 'à')) {
        return "pt";
    }
    let words: Vec<&str> = lower.split(|c: char| !c.is_alphabetic()).filter(|w| !w.is_empty()).collect();
    let count = |set: &[&str]| words.iter().filter(|w| set.contains(w)).count();
    let pt = count(&["que", "não", "nao", "uma", "para", "com", "isto", "agora", "os", "as", "um", "de", "da", "do", "é", "e", "boa", "noite"]);
    let en = count(&["the", "and", "that", "was", "is", "it", "for", "with", "this", "now", "a", "of", "to", "while", "good", "evening"]);
    if pt > en {
        "pt"
    } else if en > pt {
        "en"
    } else {
        "auto"
    }
}

/// gpud over its Unix socket.
pub struct GpudTts {
    socket: PathBuf,
}

impl GpudTts {
    pub fn new(socket: PathBuf) -> Self {
        Self { socket }
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// The socket a `[voice].gpud_socket` of `configured` resolves to: that, else
    /// `$HYPODJ_GPU_SOCKET`, else `$XDG_RUNTIME_DIR/gpud/gpud.sock`. `None` when none
    /// is usable: fail closed, never a shared directory such as /tmp.
    pub fn resolve_socket(configured: Option<&Path>) -> Option<PathBuf> {
        socket_from(
            configured.map(Path::to_path_buf),
            std::env::var_os("HYPODJ_GPU_SOCKET").map(PathBuf::from),
            std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from),
        )
    }
}

fn socket_from(configured: Option<PathBuf>, env: Option<PathBuf>, runtime: Option<PathBuf>) -> Option<PathBuf> {
    let usable = |p: &PathBuf| p.is_absolute();
    configured
        .filter(usable)
        .or_else(|| env.filter(usable))
        .or_else(|| runtime.filter(usable).map(|d| d.join("gpud/gpud.sock")))
}

/// A job id of this process's own, so a `cancel` can name exactly this request.
fn job_id() -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    format!("hypodj-voice-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed))
}

/// The `speak` request frame for `ask` under `job`.
pub fn speak_request(ask: &SpeakAsk, job: &str) -> Value {
    json!({
        "op": "speak",
        "job": job,
        "model": MODEL,
        "text": ask.text,
        "voice": ask.voice,
        "lang": ask.lang,
        "format": "f32",
        "class": "interactive",
        "deadline_s": SPEAK_DEADLINE.as_secs_f64(),
        "guest": "hypodj",
    })
}

async fn write_frame<W: AsyncWriteExt + Unpin>(w: &mut W, j: &Value) -> std::io::Result<()> {
    let body = serde_json::to_vec(j)?;
    let mut buf = Vec::with_capacity(8 + body.len());
    buf.extend_from_slice(&(body.len() as u32).to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&body);
    w.write_all(&buf).await?;
    w.flush().await
}

async fn read_frame<R: AsyncReadExt + Unpin>(r: &mut R) -> std::io::Result<(Value, Vec<u8>)> {
    let bad = |m: String| std::io::Error::new(std::io::ErrorKind::InvalidData, m);
    let mut head = [0u8; 8];
    r.read_exact(&mut head).await?;
    let jl = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
    let bl = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
    if jl > MAX_JSON_PART || bl > MAX_BINARY_PART {
        return Err(bad(format!("frame part over the limit ({jl}, {bl})")));
    }
    let mut body = vec![0u8; jl];
    r.read_exact(&mut body).await?;
    let mut bin = vec![0u8; bl];
    r.read_exact(&mut bin).await?;
    let j = serde_json::from_slice(&body).map_err(|e| bad(format!("frame JSON: {e}")))?;
    Ok((j, bin))
}

/// An `error` frame as a [`TtsError`].
fn worker_error(v: &Value) -> TtsError {
    let kind = v["kind"].as_str().unwrap_or("unknown");
    let msg = v["message"].as_str().unwrap_or("").to_string();
    match kind {
        "busy" => TtsError::Busy { retry_after_s: v["retry_after_s"].as_u64().unwrap_or(0), why: msg },
        "unavailable" => TtsError::Unavailable(msg),
        k => TtsError::Failed(format!("{k}: {msg}")),
    }
}

/// One `part` frame's samples as f32 (f32 LE or s16 LE on the wire).
fn part_samples(j: &Value, bin: &[u8]) -> Result<SpeechPart, TtsError> {
    let rate = j["sample_rate"].as_u64().filter(|r| *r > 0 && *r <= 384_000).ok_or_else(|| {
        TtsError::Failed(format!("speak part without a usable sample_rate: {}", j["sample_rate"]))
    })? as u32;
    let samples: Vec<f32> = match j["format"].as_str().unwrap_or("f32") {
        "f32" => bin.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect(),
        "s16" => bin.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32767.0).collect(),
        f => return Err(TtsError::Failed(format!("speak part format {f}"))),
    };
    if j["samples"].as_u64() != Some(samples.len() as u64) {
        return Err(TtsError::Failed(format!("speak part: {} samples announced, {} sent", j["samples"], samples.len())));
    }
    Ok(SpeechPart { rate, samples })
}

/// The whole request on one connection: hello, speak, then every frame to `tx`, in
/// order, until `done`, an error, or the receiver hangs up.
async fn run(socket: PathBuf, ask: SpeakAsk, job: String, tx: &mpsc::Sender<Result<SpeechPart, TtsError>>) -> Result<(), TtsError> {
    let mut s = tokio::net::UnixStream::connect(&socket)
        .await
        .map_err(|e| TtsError::Unavailable(format!("{}: {e}", socket.display())))?;
    let io = |e: std::io::Error| TtsError::Failed(format!("socket: {e}"));
    write_frame(&mut s, &json!({"op": "hello", "version": PROTOCOL})).await.map_err(io)?;
    let (h, _) = read_frame(&mut s).await.map_err(io)?;
    if h["type"] != "hello" {
        return Err(worker_error(&h));
    }
    write_frame(&mut s, &speak_request(&ask, &job)).await.map_err(io)?;
    let mut first = true;
    loop {
        let wait = if first { FIRST_PART_TIMEOUT } else { PART_GAP_TIMEOUT };
        let frame = tokio::select! {
            f = tokio::time::timeout(wait, read_frame(&mut s)) => f,
            // The listener hung up: drop the connection now (gpud's hangup poll
            // then drops the rest of the request).
            _ = tx.closed() => return Ok(()),
        };
        let (j, bin) = match frame {
            Err(_) if first => return Err(TtsError::Unavailable(format!("no audio within {} s", wait.as_secs()))),
            Err(_) => return Err(TtsError::Failed(format!("silent for {} s mid-line", wait.as_secs()))),
            Ok(r) => r.map_err(io)?,
        };
        match j["type"].as_str() {
            Some("part") => {
                first = false;
                let p = part_samples(&j, &bin)?;
                if p.samples.is_empty() {
                    continue;
                }
                if tx.send(Ok(p)).await.is_err() {
                    return Ok(());
                }
            }
            Some("waiting") => {}
            Some("done") => return Ok(()),
            Some("error") => return Err(worker_error(&j)),
            other => return Err(TtsError::Failed(format!("speak: unexpected frame {other:?}"))),
        }
    }
}

/// Ask gpud to stop `job` at its next frame, on a connection of its own. Best effort:
/// the closed request connection already drops the work.
async fn cancel(socket: PathBuf, job: String) {
    let go = async {
        let mut s = tokio::net::UnixStream::connect(&socket).await?;
        write_frame(&mut s, &json!({"op": "hello", "version": PROTOCOL})).await?;
        read_frame(&mut s).await?;
        write_frame(&mut s, &json!({"op": "cancel", "job": job})).await?;
        read_frame(&mut s).await?;
        Ok::<(), std::io::Error>(())
    };
    if let Err(e) = tokio::time::timeout(Duration::from_secs(2), go).await.unwrap_or(Ok(())) {
        tracing::debug!(error = %e, "gpud cancel not delivered; the hangup drops the request");
    }
}

impl SpeechSource for GpudTts {
    fn speak(&self, ask: SpeakAsk) -> SpeechStream {
        // Bounded and awaited: a part is never dropped, the renderer only waits.
        let (tx, rx) = mpsc::channel(64);
        let socket = self.socket.clone();
        let job = job_id();
        tokio::spawn(async move {
            let r = run(socket.clone(), ask, job.clone(), &tx).await;
            match r {
                Ok(()) if tx.is_closed() => cancel(socket, job).await,
                Ok(()) => {}
                Err(e) => {
                    let _ = tx.send(Err(e)).await;
                }
            }
        });
        rx
    }
}

/// A canned renderer for tests: answers every ask with `script`, each step after its
/// delay on the tokio clock. Records the asks and whether each stream was dropped
/// before its end (a cancel).
pub struct CannedTts {
    pub script: Vec<(Duration, Result<SpeechPart, TtsError>)>,
    pub asks: std::sync::Mutex<Vec<SpeakAsk>>,
    pub cancelled: Arc<AtomicU64>,
    pub finished: Arc<AtomicU64>,
}

impl CannedTts {
    pub fn new(script: Vec<(Duration, Result<SpeechPart, TtsError>)>) -> Arc<Self> {
        Arc::new(Self { script, asks: Default::default(), cancelled: Default::default(), finished: Default::default() })
    }
}

impl SpeechSource for CannedTts {
    fn speak(&self, ask: SpeakAsk) -> SpeechStream {
        self.asks.lock().unwrap().push(ask);
        let (tx, rx) = mpsc::channel(64);
        let script = self.script.clone();
        let (cancelled, finished) = (self.cancelled.clone(), self.finished.clone());
        tokio::spawn(async move {
            for (after, step) in script {
                tokio::select! {
                    _ = tokio::time::sleep(after) => {}
                    _ = tx.closed() => {
                        cancelled.fetch_add(1, Ordering::SeqCst);
                        return;
                    }
                }
                if tx.send(step).await.is_err() {
                    cancelled.fetch_add(1, Ordering::SeqCst);
                    return;
                }
            }
            finished.fetch_add(1, Ordering::SeqCst);
        });
        rx
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_resolution_fails_closed() {
        let p = |s: &str| Some(PathBuf::from(s));
        assert_eq!(socket_from(p("/a.sock"), p("/b.sock"), p("/run/u")), p("/a.sock"));
        assert_eq!(socket_from(None, p("/b.sock"), p("/run/u")), p("/b.sock"));
        assert_eq!(socket_from(p("rel.sock"), None, p("/run/u")), p("/run/u/gpud/gpud.sock"));
        assert_eq!(socket_from(None, None, p("run")), None);
    }

    #[test]
    fn auto_language_reads_the_line() {
        assert_eq!(guess_lang("That was Thomas Vaquié. Keeping it slow, for a while."), "en");
        assert_eq!(guess_lang("Boa noite. Agora uma coisa mais lenta, para acabar o dia."), "pt");
        assert_eq!(guess_lang("Canção"), "pt");
        assert_eq!(guess_lang("Vaquié"), "auto");
    }

    #[test]
    fn the_request_names_the_model_a_deadline_and_its_job() {
        let ask = SpeakAsk { text: "Hi.".into(), lang: "en".into(), voice: "auto".into() };
        let r = speak_request(&ask, "j1");
        assert_eq!(r["op"], "speak");
        assert_eq!(r["model"], MODEL);
        assert_eq!(r["job"], "j1");
        assert_eq!(r["deadline_s"], SPEAK_DEADLINE.as_secs_f64());
        assert_eq!(r["class"], "interactive");
    }

    /// A fake gpud on a real Unix socket, speaking the published frames: the client
    /// hands the parts over in order, decodes both sample formats, and maps `busy`.
    async fn fake_gpud(tag: &str, reply: Vec<(Value, Vec<u8>)>) -> (PathBuf, tokio::task::JoinHandle<Vec<Value>>) {
        let dir = std::env::temp_dir().join(format!("hypodj-tts-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("gpud.sock");
        let l = tokio::net::UnixListener::bind(&sock).unwrap();
        let h = tokio::spawn(async move {
            let mut seen = Vec::new();
            let (mut s, _) = l.accept().await.unwrap();
            let (hello, _) = read_frame(&mut s).await.unwrap();
            seen.push(hello);
            write_frame(&mut s, &json!({"type": "hello", "version": 1})).await.unwrap();
            let (req, _) = read_frame(&mut s).await.unwrap();
            seen.push(req);
            for (j, b) in reply {
                let body = serde_json::to_vec(&j).unwrap();
                let mut buf = Vec::new();
                buf.extend_from_slice(&(body.len() as u32).to_le_bytes());
                buf.extend_from_slice(&(b.len() as u32).to_le_bytes());
                buf.extend_from_slice(&body);
                buf.extend_from_slice(&b);
                s.write_all(&buf).await.unwrap();
            }
            seen
        });
        (sock, h)
    }

    fn part(i: usize, v: &[f32]) -> (Value, Vec<u8>) {
        let b: Vec<u8> = v.iter().flat_map(|x| x.to_le_bytes()).collect();
        (json!({"type": "part", "index": i, "last": true, "text": "x", "phonemes": "", "sample_rate": 24000, "samples": v.len(), "format": "f32", "cost": {}}), b)
    }

    #[tokio::test]
    async fn the_wire_client_streams_parts_in_order() {
        let s16: Vec<u8> = [16384i16, -32767].iter().flat_map(|x| x.to_le_bytes()).collect();
        let (sock, h) = fake_gpud(
            "order",
            vec![
                part(0, &[0.1, 0.2]),
                (json!({"type": "part", "index": 1, "sample_rate": 24000, "samples": 2, "format": "s16"}), s16),
                part(2, &[0.3]),
                (json!({"type": "done", "parts": 3}), vec![]),
            ],
        )
        .await;
        let mut rx = GpudTts::new(sock.clone()).speak(SpeakAsk { text: "Hi.".into(), lang: "en".into(), voice: "p231".into() });
        let mut got = Vec::new();
        while let Some(p) = rx.recv().await {
            got.push(p.unwrap().samples);
        }
        assert_eq!(got.len(), 3);
        assert_eq!(got[0], vec![0.1, 0.2]);
        assert!((got[1][0] - 0.5).abs() < 1e-3 && (got[1][1] + 1.0).abs() < 1e-6);
        assert_eq!(got[2], vec![0.3]);
        let seen = h.await.unwrap();
        assert_eq!(seen[1]["text"], "Hi.");
        assert_eq!(seen[1]["voice"], "p231");
        let _ = std::fs::remove_dir_all(sock.parent().unwrap());
    }

    #[tokio::test]
    async fn busy_and_absent_are_errors_never_audio() {
        let (sock, h) = fake_gpud(
            "busy",
            vec![(json!({"type": "error", "kind": "busy", "retry_after_s": 5, "message": "memory PSI"}), vec![])],
        )
        .await;
        let mut rx = GpudTts::new(sock.clone()).speak(SpeakAsk { text: "Hi.".into(), lang: "en".into(), voice: "auto".into() });
        assert_eq!(rx.recv().await, Some(Err(TtsError::Busy { retry_after_s: 5, why: "memory PSI".into() })));
        assert_eq!(rx.recv().await, None);
        h.await.unwrap();
        let _ = std::fs::remove_dir_all(sock.parent().unwrap());

        let mut rx = GpudTts::new(PathBuf::from("/nonexistent/hypodj/gpud.sock"))
            .speak(SpeakAsk { text: "Hi.".into(), lang: "en".into(), voice: "auto".into() });
        assert!(matches!(rx.recv().await, Some(Err(TtsError::Unavailable(_)))));
        assert_eq!(rx.recv().await, None);
    }
}
