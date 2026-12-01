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
//! Every socket operation is bounded by the timeout ([`TIMEOUT`]), the
//! handshake included. Absent socket, `busy`, `paused`, a lost device or a
//! timeout are all an `Err`: the hybrid answers what the rules answered
//! (NotUnderstood) and the reason is logged, never a hang and never a guess.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::llm::{ChatTurn, LlmBackend};

/// The text model gpud serves.
pub const MODEL: &str = "granite-4.2-3b";
/// The protocol version this client speaks in the hello.
const PROTOCOL: u64 = 1;
/// The spec's per-part frame limit (1 GiB). A reply of a plan is a few hundred
/// bytes; the limit only stops a corrupt length from allocating.
const MAX_PART: usize = 1 << 30;
/// Max tokens one plan may take; the longest plan object is well under this.
const MAX_TOKENS: u32 = 96;
/// Ceiling for each socket read and write. A warm call is about 6 s of wall
/// time; a reload after idle eviction adds a few seconds. Past this the ask
/// falls back to the rules answer.
pub const TIMEOUT: Duration = Duration::from_secs(25);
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
    let bad = |m: String| std::io::Error::new(std::io::ErrorKind::InvalidData, m);
    let mut head = [0u8; 8];
    r.read_exact(&mut head)?;
    let jl = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
    let bl = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
    if jl > MAX_PART || bl > MAX_PART {
        return Err(bad(format!("frame part over 1 GiB ({jl}, {bl})")));
    }
    let mut body = vec![0u8; jl];
    r.read_exact(&mut body)?;
    std::io::copy(&mut r.take(bl as u64), &mut std::io::sink())?;
    serde_json::from_slice(&body).map_err(|e| bad(format!("frame JSON: {e}")))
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
/// `$XDG_RUNTIME_DIR/spirivia/gpu.sock` (the spec's default).
pub fn default_socket() -> PathBuf {
    if let Some(p) = std::env::var_os("SPIRIVIA_GPU_SOCKET") {
        return PathBuf::from(p);
    }
    let run = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    run.join("spirivia/gpu.sock")
}

/// A spirivia-gpud client backend. Holds only the socket path; it connects per
/// ask, so a worker that exited on idle is restarted by the socket unit on the
/// next connection.
pub struct GpudBackend {
    socket: PathBuf,
    timeout: Duration,
}

impl GpudBackend {
    pub fn new(socket: PathBuf) -> Self {
        Self { socket, timeout: TIMEOUT }
    }

    pub fn from_env() -> Self {
        Self::new(default_socket())
    }

    /// `Some` only when the socket exists, so a caller wires the model path only
    /// when gpud is installed and otherwise stays rules-only.
    pub fn open() -> Option<Self> {
        let b = Self::from_env();
        b.socket.exists().then_some(b)
    }

    /// Shorten or lengthen the per-operation bound (tests use a short one).
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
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

    /// One bounded `generate` round trip: hello, request, the final frame.
    pub fn ask(&self, chat: &[ChatTurn]) -> Result<Answer, String> {
        let started = Instant::now();
        let mut s = UnixStream::connect(&self.socket).map_err(|e| format!("gpud {}: {e}", self.socket.display()))?;
        s.set_read_timeout(Some(self.timeout)).map_err(|e| e.to_string())?;
        s.set_write_timeout(Some(self.timeout)).map_err(|e| e.to_string())?;
        let io = |e: std::io::Error| format!("gpud socket after {:?}: {e}", started.elapsed());

        write_frame(&mut s, &json!({"op": "hello", "version": PROTOCOL})).map_err(io)?;
        let h = read_frame(&mut s).map_err(io)?;
        if h["type"] != "hello" {
            return Err(fail(&h));
        }
        if h["version"].as_u64() != Some(PROTOCOL) {
            return Err(format!("gpud speaks protocol {}, not {PROTOCOL}", h["version"]));
        }

        write_frame(&mut s, &Self::request(chat)).map_err(io)?;
        loop {
            // Each read is bounded by the timeout; the whole ask by twice that.
            if started.elapsed() > self.timeout * 2 {
                return Err(format!("gpud generate exceeded {:?}", self.timeout * 2));
            }
            let r = read_frame(&mut s).map_err(io)?;
            match r["type"].as_str() {
                Some("part") => continue,
                Some("error") => return Err(fail(&r)),
                Some("done") => {
                    let text = r["text"].as_str().ok_or("gpud done frame without text")?.to_string();
                    return Ok(Answer {
                        text,
                        cpu_s: r["cost"]["cpu_s"].as_f64().unwrap_or(0.0),
                        gpu_s: r["cost"]["gpu_s"].as_f64().unwrap_or(0.0),
                    });
                }
                other => return Err(format!("gpud unexpected frame type {other:?}")),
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
    fn generate(&self, chat: &[ChatTurn], _gbnf: &str) -> Result<String, String> {
        match self.ask(chat) {
            Ok(a) => {
                tracing::debug!(cpu_s = a.cpu_s, gpu_s = a.gpu_s, "NL asked spirivia-gpud");
                Ok(plan_text(&a.text).to_string())
            }
            Err(e) => {
                tracing::warn!(error = %e, "spirivia-gpud did not answer; NL falls back to the rules answer");
                Err(e)
            }
        }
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

    /// A fake worker that speaks the spec: answers the hello, checks the
    /// generate request, then replies with `reply` (after one `part`).
    fn fake_worker(p: &Path, reply: Value) -> std::thread::JoinHandle<Value> {
        let l = UnixListener::bind(p).unwrap();
        std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let h = read_frame(&mut s).unwrap();
            assert_eq!(h, json!({"op": "hello", "version": 1}));
            write_frame(&mut s, &json!({"type": "hello", "version": 1, "pid": 7})).unwrap();
            let req = read_frame(&mut s).unwrap();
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
    fn speaks_the_spec_to_a_fake_worker() {
        let (dir, p) = private_socket("ok");
        let w = fake_worker(
            &p,
            json!({"type": "done", "text": "```json\n{\"type\":\"stop\",\"once\":true}\n```", "finish_reason": "stop",
                   "tokens": [1, 2], "prompt_tokens": 40, "backend": "fake", "model": MODEL,
                   "cost": {"cpu_s": 0.15, "gpu_s": 5.0}}),
        );
        let b = GpudBackend::new(p).with_timeout(Duration::from_secs(5));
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
            let e = GpudBackend::new(p).with_timeout(Duration::from_secs(5)).generate(&chat(), "").unwrap_err();
            assert!(e.contains(want), "{e}");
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
        let b = GpudBackend::new(p).with_timeout(Duration::from_millis(200));
        let t = Instant::now();
        let e = b.ask(&chat()).unwrap_err();
        assert!(t.elapsed() < Duration::from_secs(2), "{e}");
        drop(held.join());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
