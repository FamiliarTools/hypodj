//! The shared-engine backend (feature = "llm-gpud"): asks spirivia-gpud, the
//! machine's one local inference worker, instead of loading a model in-process.
//!
//! The daemon holds no weights and no model runtime. Each ask the rules miss is
//! one `generate` request over gpud's Unix socket (socket-activated, so the first
//! connection starts the worker): the same few-shot chat as the llama backend,
//! decoded GREEDILY with a fixed seed, so the same ask decodes the same text.
//!
//! gpud has no grammar sampler, so the text is unconstrained. That changes
//! nothing about safety: the translator only ever returns what survives
//! [`crate::llm::parse_llm_flat`], [`crate::llm::grounded`] and the IR conversion,
//! and the plan still crosses `validate()` and the human confirm before it arms.
//! Anything else - prose, a fenced block that does not parse, an invented number -
//! is refused.
//!
//! Every socket operation is bounded by [`TIMEOUT`], the handshake included (the
//! crate's `Client::connect` reads the hello with no timeout, so this backend
//! opens the stream itself and speaks the same frames). Absent socket, `busy`,
//! `paused`, a lost device or a timeout are all an `Err`: the hybrid answers what
//! the rules answered (NotUnderstood) and the reason is logged, never a hang and
//! never a guess.

use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::json;
use spirivia_infer_client as gpu;

use crate::llm::{ChatTurn, LlmBackend};

/// The text model gpud serves.
pub const MODEL: &str = gpu::GRANITE_LM;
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

    /// `$SPIRIVIA_GPU_SOCKET`, else `$XDG_RUNTIME_DIR/spirivia/gpu.sock`.
    pub fn from_env() -> Self {
        Self::new(gpu::default_socket())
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

    pub fn socket(&self) -> &std::path::Path {
        &self.socket
    }

    /// The request one ask sends: greedy chat generation, fixed seed.
    pub fn request(chat: &[ChatTurn]) -> gpu::GenerateRequest {
        let messages = chat.iter().map(|t| gpu::Message::new(t.role, &t.content)).collect();
        let mut req = gpu::GenerateRequest::chat(MODEL, messages);
        req.max_tokens = MAX_TOKENS;
        req.temperature = 0.0;
        req.seed = SEED;
        req
    }

    /// One bounded `generate` round trip: hello, request, the final frame.
    pub fn ask(&self, chat: &[ChatTurn]) -> Result<Answer, String> {
        let req = Self::request(chat);
        req.validate()?;
        let started = Instant::now();
        let mut s = UnixStream::connect(&self.socket).map_err(|e| format!("gpud {}: {e}", self.socket.display()))?;
        s.set_read_timeout(Some(self.timeout)).map_err(|e| e.to_string())?;
        s.set_write_timeout(Some(self.timeout)).map_err(|e| e.to_string())?;
        let io = |e: std::io::Error| format!("gpud socket after {:?}: {e}", started.elapsed());

        gpu::write_frame(&mut s, &json!({"op": "hello", "version": gpu::PROTOCOL}), &[]).map_err(io)?;
        let (h, _) = gpu::read_frame(&mut s).map_err(io)?;
        if h["type"] != "hello" {
            return Err(fail(&h));
        }

        let mut j = serde_json::to_value(&req).map_err(|e| e.to_string())?;
        j["op"] = json!("generate");
        j["job"] = json!(JOB);
        gpu::write_frame(&mut s, &j, &[]).map_err(io)?;
        loop {
            // Each read is bounded by the timeout; the whole ask by twice that.
            if started.elapsed() > self.timeout * 2 {
                return Err(format!("gpud generate exceeded {:?}", self.timeout * 2));
            }
            let (r, _) = gpu::read_frame(&mut s).map_err(io)?;
            match r["type"].as_str() {
                Some("part") => continue,
                Some("error") => return Err(fail(&r)),
                _ => {
                    let d: gpu::GenerateReply =
                        serde_json::from_value(r).map_err(|e| format!("gpud generate reply: {e}"))?;
                    return Ok(Answer { text: d.out.text, cpu_s: d.cost.cpu_s, gpu_s: d.cost.gpu_s });
                }
            }
        }
    }
}

fn fail(v: &serde_json::Value) -> String {
    gpu::Error::Worker(gpu::Fail::from_json(v)).to_string()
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

    #[test]
    fn plan_text_cuts_fences_and_keeps_garbage_garbage() {
        assert_eq!(plan_text("```json\n{\"type\":\"stop\"}\n```"), "{\"type\":\"stop\"}");
        assert_eq!(plan_text("{\"a\":1}"), "{\"a\":1}");
        assert_eq!(plan_text("  I cannot do that "), "I cannot do that");
    }

    #[test]
    fn request_is_greedy_seeded_and_valid() {
        let chat = [ChatTurn { role: "system", content: "s".into() }, ChatTurn { role: "user", content: "u".into() }];
        let r = GpudBackend::request(&chat);
        assert_eq!(r.model, "granite-4.2-3b");
        assert_eq!(r.temperature, 0.0);
        assert_eq!(r.seed, 0);
        assert!(r.validate().is_ok());
    }

    /// An absent worker is a prompt error, never a hang.
    #[test]
    fn absent_socket_fails_fast() {
        let b = GpudBackend::new("/nonexistent/hypodj-test/gpu.sock".into());
        let t = Instant::now();
        assert!(b.ask(&[ChatTurn { role: "user", content: "x".into() }]).is_err());
        assert!(t.elapsed() < Duration::from_secs(1));
    }

    /// A worker that accepts and then never answers is bounded: the hello read
    /// times out. A private socket in a temp dir, never the real gpud.
    #[test]
    fn silent_worker_is_bounded() {
        let dir = std::env::temp_dir().join(format!("hypodj-gpud-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("gpu.sock");
        let _ = std::fs::remove_file(&p);
        let l = std::os::unix::net::UnixListener::bind(&p).unwrap();
        let held = std::thread::spawn(move || l.accept().map(|(s, _)| s));
        let b = GpudBackend::new(p).with_timeout(Duration::from_millis(200));
        let t = Instant::now();
        let e = b.ask(&[ChatTurn { role: "user", content: "x".into() }]).unwrap_err();
        assert!(t.elapsed() < Duration::from_secs(2), "{e}");
        drop(held.join());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
