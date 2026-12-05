//! The shared-engine backend (feature = "llm-gpud"): asks spirivia-gpud, the
//! machine's one local inference worker, instead of loading a model in-process.
//!
//! The daemon holds no weights and no model runtime. Each ask the rules miss is
//! one `generate` request over gpud's Unix socket (socket-activated, so the first
//! connection starts the worker): the same few-shot chat as the llama backend,
//! decoded GREEDILY with a fixed seed, so the same ask decodes the same text.
//!
//! The wire client below is hypodj's own, written from spirivia's protocol spec
//! (docs/design/spirivia-infer.md, "Wire protocol" and "Text generation"); no
//! spirivia code is linked. It speaks only what this backend needs: the frame,
//! the hello, one `generate`, and the error kinds.
//!
//! gpud has no grammar sampler, so the text is unconstrained. That changes
//! nothing about safety: the translator only ever returns what survives
//! [`crate::llm::parse_llm_flat`], [`crate::llm::grounded`] and the IR conversion,
//! and the plan still crosses `validate()` and the human confirm before it arms.
//! Anything else - prose, a fenced block that does not parse, an invented number -
//! is refused.
//!
//! The WHOLE ask, handshake included, is bounded by one deadline ([`DEADLINE`]):
//! every socket read and write waits only for what is left of it. The deadline
//! is what the client's `nl` wait is sized against (hypodj-client's
//! `NL_TIMEOUT`), so it must stay well under that. Absent socket, `busy`,
//! `paused`, a lost device or a timeout on a loaded model are all
//! [`GenError::Failed`]: the hybrid answers what the rules answered
//! (NotUnderstood). Before the generate the ask reads gpud's `status`; when the
//! model was not loaded and the ask times out, the load is what it waited on
//! (an idle reload, or the first-ever pack of about a minute), so the answer is
//! [`GenError::Warming`] - "ask again" - rather than a misleading "not
//! understood". gpud keeps loading after the ask hangs up, so the next ask is
//! warm. Never a hang and never a guess.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::llm::{ChatTurn, GenError, LlmBackend};

/// The text model gpud serves.
pub const MODEL: &str = "granite-4.2-3b";
/// The protocol version this client speaks in the hello.
const PROTOCOL: u64 = 1;
/// The most JSON a reply frame may carry (the spec allows 1 GiB per part; this
/// client does not). A plan reply, `hello` and `status` are a few KB, so 1 MiB is
/// generous, and it stops a corrupt or hostile length from allocating a gigabyte.
const MAX_JSON_PART: usize = 1 << 20;
/// The most binary a reply frame may carry. This client never uses it: it is read
/// through to a sink (never allocated) and the bound only ends a runaway stream.
const MAX_BINARY_PART: usize = 16 << 20;
/// Max tokens one plan may take; the longest plan object is well under this.
const MAX_TOKENS: u32 = 96;
/// Ceiling for the whole ask. Measured on bubble-gum (2026-12-01): a warm
/// generate is 3.5 to 8 s, a reload of the packed blob after idle eviction
/// about 9.5 s more, the first-ever pack 57 s more. So a warm or reloading
/// model answers inside it, and only the first pack runs past it, which is
/// answered with ask-again. The client waits longer than this plus the
/// daemon's grounding budget for any `nl` reply.
pub const DEADLINE: Duration = Duration::from_secs(25);
/// The seed is irrelevant to a greedy decode but fixed so the request is fully
/// determined.
const SEED: u64 = 0;
/// The job the cost is charged to in gpud's accounting.
const JOB: &str = "hypodj-nl";

/// One answered generate: the text and what it cost the worker.
#[derive(Clone, Debug)]
pub struct Answer {
    pub text: String,
    pub cpu_s: f64,
    pub gpu_s: f64,
}

/// Write one frame: u32 LE JSON length, u32 LE binary length, JSON, binary.
/// This client never sends a binary part.
fn write_frame(w: &mut impl Write, j: &Value) -> std::io::Result<()> {
    let body = serde_json::to_vec(j)?;
    let mut buf = Vec::with_capacity(8 + body.len());
    buf.extend_from_slice(&(body.len() as u32).to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&body);
    w.write_all(&buf)?;
    w.flush()
}

/// Read one frame and return its JSON part; a binary part is read and dropped.
fn read_frame(r: &mut impl Read) -> std::io::Result<Value> {
    read_frame_bin(r, false).map(|(j, _)| j)
}

/// Read one frame: its JSON part and, when `keep`, its binary part (an embedding
/// reply's f32 LE vectors). Otherwise the binary part is drained and dropped.
fn read_frame_bin(r: &mut impl Read, keep: bool) -> std::io::Result<(Value, Vec<u8>)> {
    let bad = |m: String| std::io::Error::new(std::io::ErrorKind::InvalidData, m);
    let mut head = [0u8; 8];
    r.read_exact(&mut head)?;
    let jl = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
    let bl = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
    if jl > MAX_JSON_PART || bl > MAX_BINARY_PART {
        return Err(bad(format!("frame part over the limit ({jl}, {bl})")));
    }
    let mut body = vec![0u8; jl];
    r.read_exact(&mut body)?;
    let mut bin = Vec::new();
    if keep {
        bin.resize(bl, 0);
        r.read_exact(&mut bin)?;
    } else {
        std::io::copy(&mut r.take(bl as u64), &mut std::io::sink())?;
    }
    let j = serde_json::from_slice(&body).map_err(|e| bad(format!("frame JSON: {e}")))?;
    Ok((j, bin))
}

/// An `error` frame as one line: its kind, and for `busy` the suggested delay.
fn fail(v: &Value) -> String {
    let kind = v["kind"].as_str().unwrap_or("unknown");
    let msg = v["message"].as_str().unwrap_or("");
    match v["retry_after_s"].as_u64() {
        Some(s) if kind == "busy" => format!("spirivia-gpud busy (retry after {s} s): {msg}"),
        _ => format!("spirivia-gpud {kind}: {msg}"),
    }
}

/// The socket path: `$SPIRIVIA_GPU_SOCKET`, else
/// `$XDG_RUNTIME_DIR/spirivia/gpu.sock` (the spec's default). `None` when neither
/// is set to a usable (absolute) path: the client fails closed, with no fallback
/// to a shared directory such as /tmp where another user could plant a socket.
pub fn default_socket() -> Option<PathBuf> {
    socket_from(
        std::env::var_os("SPIRIVIA_GPU_SOCKET").map(PathBuf::from),
        std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from),
    )
}

fn socket_from(explicit: Option<PathBuf>, runtime_dir: Option<PathBuf>) -> Option<PathBuf> {
    if let Some(p) = explicit.filter(|p| !p.as_os_str().is_empty()) {
        return Some(p);
    }
    runtime_dir.filter(|d| d.is_absolute()).map(|d| d.join("spirivia/gpu.sock"))
}

/// A spirivia-gpud client backend. Holds only the socket path; it connects per
/// ask, so a worker that exited on idle is restarted by the socket unit on the
/// next connection.
pub struct GpudBackend {
    socket: PathBuf,
    deadline: Duration,
}

impl GpudBackend {
    pub fn new(socket: PathBuf) -> Self {
        Self { socket, deadline: DEADLINE }
    }

    /// `None` when no socket path can be derived from the environment (fail closed).
    pub fn from_env() -> Option<Self> {
        default_socket().map(Self::new)
    }

    /// `Some` only when the socket exists, so a caller wires the model path only
    /// when gpud is installed and otherwise stays rules-only.
    pub fn open() -> Option<Self> {
        let b = Self::from_env()?;
        b.socket.exists().then_some(b)
    }

    /// Shorten or lengthen the whole-ask bound (tests use a short one).
    pub fn with_deadline(mut self, deadline: Duration) -> Self {
        self.deadline = deadline;
        self
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// The `generate` request one ask sends: greedy chat generation, fixed seed.
    pub fn request(chat: &[ChatTurn]) -> Value {
        let messages: Vec<Value> = chat.iter().map(|t| json!({"role": t.role, "content": t.content})).collect();
        json!({
            "op": "generate",
            "job": JOB,
            "model": MODEL,
            "messages": messages,
            "max_tokens": MAX_TOKENS,
            "temperature": 0.0,
            "seed": SEED,
        })
    }

    /// One bounded `generate` round trip: hello, status, request, the final
    /// frame, all inside [`DEADLINE`].
    pub fn ask(&self, chat: &[ChatTurn]) -> Result<Answer, GenError> {
        let started = Instant::now();
        let mut s = UnixStream::connect(&self.socket).map_err(|e| format!("gpud {}: {e}", self.socket.display()))?;
        // Whether the model was resident before this ask; `None` until status
        // answers. Decides what a timeout means.
        let mut cold: Option<bool> = None;
        let r = self.exchange(&mut s, chat, started, &mut cold);
        r.map_err(|(e, timed_out)| match (timed_out, cold) {
            (true, Some(true)) => GenError::Warming(e),
            _ => GenError::Failed(e),
        })
    }

    /// The frames of one ask. An error carries whether it was the deadline.
    fn exchange(
        &self,
        s: &mut UnixStream,
        chat: &[ChatTurn],
        started: Instant,
        cold: &mut Option<bool>,
    ) -> Result<Answer, (String, bool)> {
        let left = |what: &str| -> Result<Duration, (String, bool)> {
            match self.deadline.checked_sub(started.elapsed()) {
                Some(d) if !d.is_zero() => Ok(d),
                _ => Err((format!("gpud {what}: deadline {:?} passed", self.deadline), true)),
            }
        };
        let io = |e: std::io::Error| {
            let timed_out = matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut);
            (format!("gpud socket after {:?}: {e}", started.elapsed()), timed_out)
        };
        let send = |s: &mut UnixStream, j: &Value| -> Result<(), (String, bool)> {
            s.set_write_timeout(Some(left("write")?)).map_err(|e| (e.to_string(), false))?;
            write_frame(s, j).map_err(io)
        };
        let recv = |s: &mut UnixStream| -> Result<Value, (String, bool)> {
            s.set_read_timeout(Some(left("read")?)).map_err(|e| (e.to_string(), false))?;
            read_frame(s).map_err(io)
        };

        send(s, &json!({"op": "hello", "version": PROTOCOL}))?;
        let h = recv(s)?;
        if h["type"] != "hello" {
            return Err((fail(&h), false));
        }
        if h["version"].as_u64() != Some(PROTOCOL) {
            return Err((format!("gpud speaks protocol {}, not {PROTOCOL}", h["version"]), false));
        }

        send(s, &json!({"op": "status"}))?;
        let st = recv(s)?;
        if st["type"] == "status" {
            let loaded = st["loaded"].as_array().is_some_and(|l| l.iter().any(|m| m == MODEL));
            *cold = Some(!loaded);
        }

        send(s, &Self::request(chat))?;
        loop {
            let r = recv(s)?;
            match r["type"].as_str() {
                Some("part") => continue,
                Some("error") => return Err((fail(&r), false)),
                Some("done") => {
                    let text = r["text"].as_str().ok_or(("gpud done frame without text".to_string(), false))?.to_string();
                    return Ok(Answer {
                        text,
                        cpu_s: r["cost"]["cpu_s"].as_f64().unwrap_or(0.0),
                        gpu_s: r["cost"]["gpu_s"].as_f64().unwrap_or(0.0),
                    });
                }
                other => return Err((format!("gpud unexpected frame type {other:?}"), false)),
            }
        }
    }
}

/// The plan object inside a reply: from the first `{` to the last `}`. A model
/// without a grammar may fence its JSON or add a word around it; what is cut out
/// still has to parse and ground, so this widens nothing.
pub fn plan_text(text: &str) -> &str {
    match (text.find('{'), text.rfind('}')) {
        (Some(a), Some(b)) if a < b => &text[a..=b],
        _ => text.trim(),
    }
}

impl LlmBackend for GpudBackend {
    /// `gbnf` is ignored: gpud has no grammar sampler, and the translator
    /// refuses whatever does not parse and ground.
    /// The outcome is logged once by the translator; this adds only the cost.
    fn generate(&self, chat: &[ChatTurn], _gbnf: &str) -> Result<String, GenError> {
        let a = self.ask(chat)?;
        tracing::debug!(cpu_s = a.cpu_s, gpu_s = a.gpu_s, "NL asked spirivia-gpud");
        Ok(plan_text(&a.text).to_string())
    }
}

/// The job the meaning search's cost is charged to in gpud's accounting.
const MEANING_JOB: &str = "hypodj-meaning";
/// Tokens a query expansion may take: one line of at most a dozen descriptors.
const EXPAND_TOKENS: u32 = 80;
/// Texts per `embed_text` request.
const EMBED_BATCH: usize = 32;

impl GpudBackend {
    /// One bounded request/response on a fresh connection: hello, `req`, then the
    /// final `done` frame (JSON and binary), all inside the deadline.
    fn call(&self, req: &Value) -> Result<(Value, Vec<u8>), String> {
        let started = Instant::now();
        let mut s = UnixStream::connect(&self.socket).map_err(|e| format!("gpud {}: {e}", self.socket.display()))?;
        let left = || -> Result<Duration, String> {
            match self.deadline.checked_sub(started.elapsed()) {
                Some(d) if !d.is_zero() => Ok(d),
                _ => Err(format!("gpud: deadline {:?} passed", self.deadline)),
            }
        };
        let io = |e: std::io::Error| format!("gpud socket after {:?}: {e}", started.elapsed());
        s.set_write_timeout(Some(left()?)).map_err(|e| e.to_string())?;
        write_frame(&mut s, &json!({"op": "hello", "version": PROTOCOL})).map_err(io)?;
        s.set_read_timeout(Some(left()?)).map_err(|e| e.to_string())?;
        let h = read_frame(&mut s).map_err(io)?;
        if h["type"] != "hello" || h["version"].as_u64() != Some(PROTOCOL) {
            return Err(fail(&h));
        }
        s.set_write_timeout(Some(left()?)).map_err(|e| e.to_string())?;
        write_frame(&mut s, req).map_err(io)?;
        loop {
            s.set_read_timeout(Some(left()?)).map_err(|e| e.to_string())?;
            let (r, bin) = read_frame_bin(&mut s, true).map_err(io)?;
            match r["type"].as_str() {
                Some("part") => continue,
                Some("error") => return Err(fail(&r)),
                Some("done") => return Ok((r, bin)),
                other => return Err(format!("gpud unexpected frame type {other:?}")),
            }
        }
    }
}

/// The meaning search's model seam: query expansion on the text model, album and
/// query vectors on gpud's text embedder. Greedy and seeded like the NL ask, so the
/// same query spells out the same way.
impl hypodj_core::meaning::Brain for GpudBackend {
    fn generate(&self, system: &str, user: &str) -> Result<String, String> {
        let req = json!({
            "op": "generate",
            "job": MEANING_JOB,
            "model": MODEL,
            "messages": [{"role": "system", "content": system}, {"role": "user", "content": user}],
            "max_tokens": EXPAND_TOKENS,
            "temperature": 0.0,
            "seed": SEED,
            "stop": ["\n"],
        });
        let (d, _) = self.call(&req)?;
        d["text"].as_str().map(str::to_string).ok_or_else(|| "gpud done frame without text".to_string())
    }

    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, String> {
        let mut out = Vec::with_capacity(texts.len());
        for chunk in texts.chunks(EMBED_BATCH) {
            let (d, bin) = self.call(&json!({"op": "embed_text", "job": MEANING_JOB, "texts": chunk}))?;
            let dim = d["dim"].as_u64().unwrap_or(0) as usize;
            if dim == 0 || bin.len() != dim * 4 * chunk.len() {
                return Err(format!("gpud embed_text: {} bytes for {} texts of dim {dim}", bin.len(), chunk.len()));
            }
            let v: Vec<f32> = bin.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
            out.extend(v.chunks(dim).map(<[f32]>::to_vec));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    fn chat() -> Vec<ChatTurn> {
        vec![ChatTurn { role: "system", content: "s".into() }, ChatTurn { role: "user", content: "stop".into() }]
    }

    /// A private socket in a fresh temp dir, never the real gpud.
    fn private_socket(tag: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("hypodj-gpud-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("gpu.sock");
        (dir, p)
    }

    /// The hello and the status, as a worker with `loaded` resident answers
    /// them; returns the generate request that follows.
    fn handshake(s: &mut UnixStream, loaded: &[&str]) -> Value {
        let h = read_frame(s).unwrap();
        assert_eq!(h, json!({"op": "hello", "version": 1}));
        write_frame(s, &json!({"type": "hello", "version": 1, "pid": 7})).unwrap();
        assert_eq!(read_frame(s).unwrap(), json!({"op": "status"}));
        write_frame(s, &json!({"type": "status", "loaded": loaded, "queued": 0, "resident_mb": 4})).unwrap();
        read_frame(s).unwrap()
    }

    /// A fake worker that speaks the spec: answers the hello and the status,
    /// checks the generate request, then replies with `reply` (after one `part`).
    fn fake_worker(p: &Path, reply: Value) -> std::thread::JoinHandle<Value> {
        let l = UnixListener::bind(p).unwrap();
        std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let req = handshake(&mut s, &[MODEL]);
            // A part frame with a binary payload the client must skip.
            let body = serde_json::to_vec(&json!({"type": "part"})).unwrap();
            let mut f = (body.len() as u32).to_le_bytes().to_vec();
            f.extend_from_slice(&4u32.to_le_bytes());
            f.extend_from_slice(&body);
            f.extend_from_slice(&[1, 2, 3, 4]);
            s.write_all(&f).unwrap();
            write_frame(&mut s, &reply).unwrap();
            req
        })
    }

    #[test]
    fn no_socket_path_without_a_runtime_dir_and_never_tmp() {
        let rt = |s: &str| Some(PathBuf::from(s));
        assert_eq!(socket_from(None, None), None);
        assert_eq!(socket_from(None, rt("relative/run")), None);
        assert_eq!(socket_from(rt(""), None), None);
        assert_eq!(socket_from(None, rt("/run/user/1000")), rt("/run/user/1000/spirivia/gpu.sock"));
        assert_eq!(socket_from(rt("/x/gpu.sock"), rt("/run/user/1000")), rt("/x/gpu.sock"));
    }

    #[test]
    fn oversized_frame_parts_are_refused_before_allocating() {
        let mut head = Vec::new();
        head.extend_from_slice(&((MAX_JSON_PART as u32) + 1).to_le_bytes());
        head.extend_from_slice(&0u32.to_le_bytes());
        assert!(read_frame(&mut head.as_slice()).is_err());
        let mut head = Vec::new();
        head.extend_from_slice(&2u32.to_le_bytes());
        head.extend_from_slice(&((MAX_BINARY_PART as u32) + 1).to_le_bytes());
        assert!(read_frame(&mut head.as_slice()).is_err());
    }

    #[test]
    fn speaks_the_spec_to_a_fake_worker() {
        let (dir, p) = private_socket("ok");
        let w = fake_worker(
            &p,
            json!({"type": "done", "text": "```json\n{\"type\":\"stop\",\"once\":true}\n```", "finish_reason": "stop",
                   "tokens": [1, 2], "prompt_tokens": 40, "backend": "fake", "model": MODEL,
                   "cost": {"cpu_s": 0.15, "gpu_s": 5.0}}),
        );
        let b = GpudBackend::new(p).with_deadline(Duration::from_secs(5));
        let a = b.ask(&chat()).unwrap();
        assert_eq!(a.cpu_s, 0.15);
        assert_eq!(a.gpu_s, 5.0);
        assert_eq!(plan_text(&a.text), "{\"type\":\"stop\",\"once\":true}");
        let req = w.join().unwrap();
        assert_eq!(req["op"], "generate");
        assert_eq!(req["model"], "granite-4.2-3b");
        assert_eq!(req["temperature"], 0.0);
        assert_eq!(req["seed"], 0);
        assert_eq!(req["max_tokens"], MAX_TOKENS);
        assert_eq!(req["messages"][1], json!({"role": "user", "content": "stop"}));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn busy_and_paused_are_errors_not_plans() {
        for (tag, reply, want) in [
            ("busy", json!({"type": "error", "kind": "busy", "retry_after_s": 5, "message": "queue full"}), "busy (retry after 5 s)"),
            ("paused", json!({"type": "error", "kind": "paused", "message": "the job is paused"}), "paused"),
        ] {
            let (dir, p) = private_socket(tag);
            let w = fake_worker(&p, reply);
            let e = GpudBackend::new(p).with_deadline(Duration::from_secs(5)).generate(&chat(), "").unwrap_err();
            assert!(matches!(&e, GenError::Failed(m) if m.contains(want)), "{e:?}");
            w.join().unwrap();
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn plan_text_cuts_fences_and_keeps_garbage_garbage() {
        assert_eq!(plan_text("```json\n{\"type\":\"stop\"}\n```"), "{\"type\":\"stop\"}");
        assert_eq!(plan_text("{\"a\":1}"), "{\"a\":1}");
        assert_eq!(plan_text("  I cannot do that "), "I cannot do that");
    }

    /// An absent worker is a prompt error, never a hang.
    #[test]
    fn absent_socket_fails_fast() {
        let b = GpudBackend::new("/nonexistent/hypodj-test/gpu.sock".into());
        let t = Instant::now();
        assert!(b.ask(&chat()).is_err());
        assert!(t.elapsed() < Duration::from_secs(1));
    }

    /// A worker that accepts and then never answers is bounded: the hello read
    /// times out.
    #[test]
    fn silent_worker_is_bounded() {
        let (dir, p) = private_socket("silent");
        let l = UnixListener::bind(&p).unwrap();
        let held = std::thread::spawn(move || l.accept().map(|(s, _)| s));
        let b = GpudBackend::new(p).with_deadline(Duration::from_millis(200));
        let t = Instant::now();
        let e = b.ask(&chat()).unwrap_err();
        assert!(t.elapsed() < Duration::from_secs(2), "{e:?}");
        // Status never answered: nothing says a load is what it waited on.
        assert!(matches!(e, GenError::Failed(_)), "{e:?}");
        drop(held.join());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A worker that takes the generate and then works past the deadline
    /// (here: never answers), with the model resident or not per `loaded`.
    /// Returns the ask's error and how long it took.
    fn slow_generate(tag: &str, loaded: &'static [&'static str]) -> (GenError, Duration) {
        let (dir, p) = private_socket(tag);
        let l = UnixListener::bind(&p).unwrap();
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let w = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let req = handshake(&mut s, loaded);
            assert_eq!(req["op"], "generate");
            // Hold the socket open, silent, until the ask has given up.
            let _ = rx.recv();
            drop(s);
        });
        let t = Instant::now();
        let e = GpudBackend::new(p).with_deadline(Duration::from_millis(300)).ask(&chat()).unwrap_err();
        let took = t.elapsed();
        tx.send(()).unwrap();
        w.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        (e, took)
    }

    /// The live 05:41 case: the model was not resident (first-ever pack), the
    /// generate outlasted the ask. The answer is ask-again, inside the deadline.
    #[test]
    fn cold_model_past_the_deadline_is_warming() {
        let (e, took) = slow_generate("cold", &[]);
        assert!(matches!(e, GenError::Warming(_)), "{e:?}");
        assert!(took < Duration::from_secs(2), "{took:?}");
    }

    /// A model that was resident and still timed out is a plain failure: the
    /// rules answer stands and nothing promises that asking again helps.
    #[test]
    fn warm_model_past_the_deadline_is_failed() {
        let (e, took) = slow_generate("warm", &["granite-4.2-3b"]);
        assert!(matches!(e, GenError::Failed(_)), "{e:?}");
        assert!(took < Duration::from_secs(2), "{took:?}");
    }

    /// The deadline bounds the WHOLE ask, not each read: a worker that trickles
    /// `part` frames forever still ends inside it.
    #[test]
    fn trickling_worker_is_bounded_by_the_whole_deadline() {
        let (dir, p) = private_socket("trickle");
        let l = UnixListener::bind(&p).unwrap();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop2 = stop.clone();
        let w = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            handshake(&mut s, &[MODEL]);
            while !stop2.load(std::sync::atomic::Ordering::SeqCst) {
                if write_frame(&mut s, &json!({"type": "part"})).is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        let t = Instant::now();
        let e = GpudBackend::new(p).with_deadline(Duration::from_millis(400)).ask(&chat()).unwrap_err();
        assert!(t.elapsed() < Duration::from_secs(2), "{e:?} after {:?}", t.elapsed());
        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        w.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
