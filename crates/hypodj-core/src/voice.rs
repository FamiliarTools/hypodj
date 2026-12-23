//! THE VOICE DECK: the resident DJ's voice, mixed over the music on its own mpv
//! context.
//!
//! ## Why a deck of its own
//!
//! One mpv context has one gain, and the music decks' gain belongs to the fade slot
//! (glides, the pause ramp, wind-down, the skip dip, the crossfade envelope) and to
//! the transport (the gapless advance replaces the playlist, a skip reloads it). A
//! voice played on a music deck would ride every one of those: duck the music and the
//! voice ducks with it, advance gaplessly and the voice is cut with the track. So the
//! voice gets a THIRD mpv context, owned by this actor and by nothing else: its gain
//! is its own (`[voice].gain_db`), no playlist operation on the music reaches it, no
//! fade drives it, and it never emits a [`crate::player::PlayerEvent`] - it cannot
//! move the playhead, become a queue row, trigger EOF / autofill / scrobble, or be
//! captured by the tape and identify paths (both read the MUSIC deck's demuxer
//! cache, and the viz tap sits on the music deck's filter chain).
//!
//! The music's dip under the voice is NOT done here: it is a ramp through the one
//! fade slot, driven by the handler ([`crate::handler::HypodjHandler::speak`]).
//!
//! ## Streaming
//!
//! A line is a sequence of chunks (the voice daemon's `speak` op streams sentence by
//! sentence). [`VoiceHandle::say`] while the deck is speaking APPENDS: each chunk is
//! one mpv playlist entry played back to back with `gapless-audio`, so a chunk that
//! arrives before the previous one ends joins without a seam. In-memory PCM is written
//! to a private temp WAV the actor deletes when the chunk ends or is cut.
//!
//! A line rendered while it plays (`voice say text`, see [`crate::tts`]) can run
//! dry between chunks when the renderer is about as fast as speech. So such a line
//! HOLDS the deck ([`VoiceHandle::hold`]): while held, a drained queue is a pause in
//! the line, not its end, and the deck keeps reading `speaking` (the duck stays
//! down, the watcher does not release it). Releasing the hold on a drained queue
//! ends the line; a cut ([`VoiceHandle::stop`]) drops the hold with everything else.

use crate::player::{AudioOut, PlayerError};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, watch};

/// What the voice deck is doing, as every reader sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VoiceState {
    #[default]
    Idle,
    Speaking,
}

impl VoiceState {
    /// The `status` word.
    pub fn word(self) -> &'static str {
        match self {
            VoiceState::Idle => "idle",
            VoiceState::Speaking => "speaking",
        }
    }
}

/// Interleaved samples of one chunk.
#[derive(Debug, Clone, PartialEq)]
pub enum PcmSamples {
    F32(Vec<f32>),
    S16(Vec<i16>),
}

impl PcmSamples {
    fn len(&self) -> usize {
        match self {
            PcmSamples::F32(v) => v.len(),
            PcmSamples::S16(v) => v.len(),
        }
    }
}

/// One chunk of speech.
#[derive(Debug, Clone, PartialEq)]
pub enum VoiceAudio {
    /// A file mpv can decode. The caller owns it; the deck never deletes it.
    File(PathBuf),
    /// In-memory PCM, interleaved.
    Pcm { rate: u32, channels: u16, samples: PcmSamples },
}

impl VoiceAudio {
    /// Refuse what cannot be played before anything is touched.
    fn validate(&self) -> Result<(), PlayerError> {
        match self {
            VoiceAudio::File(p) => {
                let s = p.to_string_lossy();
                if s.is_empty() || s.contains('"') || s.contains('\n') || s.contains('\r') {
                    return Err(PlayerError::Backend(format!("unplayable voice path {s:?}")));
                }
                Ok(())
            }
            VoiceAudio::Pcm { rate, channels, samples } => {
                if *rate == 0 || *rate > 384_000 || *channels == 0 || *channels > 8 {
                    return Err(PlayerError::Backend(format!("bad pcm shape {rate} Hz x {channels}")));
                }
                if samples.len() == 0 || samples.len() % *channels as usize != 0 {
                    return Err(PlayerError::Backend("pcm sample count is not whole frames".into()));
                }
                Ok(())
            }
        }
    }

    /// How long this chunk plays, when it can be told without decoding. The null
    /// deck "speaks" for exactly this long, which is what lets the fake-clock tests
    /// see a line end.
    pub fn duration(&self) -> Option<Duration> {
        match self {
            VoiceAudio::Pcm { rate, channels, samples } => {
                let frames = samples.len() / (*channels).max(1) as usize;
                Some(Duration::from_secs_f64(frames as f64 / (*rate).max(1) as f64))
            }
            VoiceAudio::File(p) => std::fs::read(p).ok().and_then(|b| wav_duration(&b)),
        }
    }
}

/// A RIFF/WAVE file's length from its header (PCM or float, any channel count).
pub(crate) fn wav_duration(b: &[u8]) -> Option<Duration> {
    if b.len() < 12 || &b[0..4] != b"RIFF" || &b[8..12] != b"WAVE" {
        return None;
    }
    let u16_at = |i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
    let u32_at = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    let mut i = 12;
    let mut bytes_per_sec: Option<u32> = None;
    while i + 8 <= b.len() {
        let size = u32_at(i + 4) as usize;
        let body = i + 8;
        if &b[i..i + 4] == b"fmt " && body + 16 <= b.len() {
            bytes_per_sec = Some(u32_at(body + 8)).filter(|r| *r > 0);
            let _ = u16_at(body);
        } else if &b[i..i + 4] == b"data" {
            let len = size.min(b.len() - body);
            return bytes_per_sec.map(|r| Duration::from_secs_f64(len as f64 / r as f64));
        }
        i = body.saturating_add(size + (size & 1));
    }
    None
}

/// Encode in-memory PCM as a WAV (16-bit PCM or 32-bit IEEE float).
pub fn pcm_wav(rate: u32, channels: u16, samples: &PcmSamples) -> Vec<u8> {
    let (tag, bits, data): (u16, u16, Vec<u8>) = match samples {
        PcmSamples::S16(v) => (1, 16, v.iter().flat_map(|s| s.to_le_bytes()).collect()),
        PcmSamples::F32(v) => (3, 32, v.iter().flat_map(|s| s.to_le_bytes()).collect()),
    };
    let block = channels as u32 * bits as u32 / 8;
    let mut w = Vec::with_capacity(44 + data.len());
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&16u32.to_le_bytes());
    w.extend_from_slice(&tag.to_le_bytes());
    w.extend_from_slice(&channels.to_le_bytes());
    w.extend_from_slice(&rate.to_le_bytes());
    w.extend_from_slice(&(rate * block).to_le_bytes());
    w.extend_from_slice(&(block as u16).to_le_bytes());
    w.extend_from_slice(&bits.to_le_bytes());
    w.extend_from_slice(b"data");
    w.extend_from_slice(&(data.len() as u32).to_le_bytes());
    w.extend_from_slice(&data);
    w
}

/// A chunk as the actor plays it: a path, and whether the actor owns (and so deletes)
/// the file.
struct Chunk {
    path: PathBuf,
    owned: bool,
}

impl Chunk {
    fn materialize(audio: VoiceAudio) -> Result<Chunk, PlayerError> {
        audio.validate()?;
        match audio {
            VoiceAudio::File(path) => Ok(Chunk { path, owned: false }),
            VoiceAudio::Pcm { rate, channels, samples } => {
                static N: AtomicU64 = AtomicU64::new(0);
                let path = std::env::temp_dir().join(format!(
                    "hypodj-voice-{}-{}.wav",
                    std::process::id(),
                    N.fetch_add(1, Ordering::Relaxed)
                ));
                std::fs::write(&path, pcm_wav(rate, channels, &samples))
                    .map_err(|e| PlayerError::Backend(format!("voice chunk: {e}")))?;
                Ok(Chunk { path, owned: true })
            }
        }
    }

    fn discard(self) {
        if self.owned {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

enum VoiceCmd {
    /// Play `chunk` now, or after what is already speaking.
    Say { chunk: Chunk, dur: Option<Duration>, reply: oneshot::Sender<Result<(), PlayerError>> },
    /// Cut everything at once (the hold too).
    Stop { reply: oneshot::Sender<Result<(), PlayerError>> },
    /// Hold the line open across a drained queue (`true`), or let it end (`false`).
    Hold(bool),
}

/// The cloneable handle to the voice actor.
#[derive(Clone)]
pub struct VoiceHandle {
    tx: mpsc::Sender<VoiceCmd>,
    state: watch::Receiver<VoiceState>,
    waker: Option<crate::player::MpvWaker>,
}

impl VoiceHandle {
    /// Speak `audio`: at once when idle, appended after the current chunk when
    /// already speaking (a streamed line arrives this way, sentence by sentence).
    pub async fn say(&self, audio: VoiceAudio) -> Result<(), PlayerError> {
        let dur = audio.duration();
        let chunk = Chunk::materialize(audio)?;
        let (reply, rx) = oneshot::channel();
        if let Err(mpsc::error::SendError(VoiceCmd::Say { chunk, .. })) =
            self.tx.send(VoiceCmd::Say { chunk, dur, reply }).await
        {
            chunk.discard();
            return Err(PlayerError::Gone);
        }
        self.wake();
        rx.await.map_err(|_| PlayerError::Gone)?
    }

    /// Cut the voice: everything queued is dropped and the deck is idle when this
    /// returns.
    pub async fn stop(&self) -> Result<(), PlayerError> {
        let (reply, rx) = oneshot::channel();
        self.tx.send(VoiceCmd::Stop { reply }).await.map_err(|_| PlayerError::Gone)?;
        self.wake();
        rx.await.map_err(|_| PlayerError::Gone)?
    }

    /// Hold the line open (see the module doc): a drained queue does not end it until
    /// `hold(false)`. Commands are served in order, so a hold sent before the first
    /// chunk is in force before that chunk can end.
    pub async fn hold(&self, on: bool) -> Result<(), PlayerError> {
        self.tx.send(VoiceCmd::Hold(on)).await.map_err(|_| PlayerError::Gone)?;
        self.wake();
        Ok(())
    }

    pub fn state(&self) -> VoiceState {
        *self.state.borrow()
    }

    pub fn subscribe(&self) -> watch::Receiver<VoiceState> {
        self.state.clone()
    }

    fn wake(&self) {
        if let Some(w) = &self.waker {
            w.wake();
        }
    }
}

/// A voice deck with no audio path: "speaks" each chunk for its measured length on the
/// tokio clock, so fake-clock tests see lines start, queue, end and get cut exactly as
/// the mpv deck reports them.
pub struct NullVoice;

impl NullVoice {
    pub fn spawn() -> VoiceHandle {
        let (tx, mut rx) = mpsc::channel::<VoiceCmd>(16);
        let (state_tx, state_rx) = watch::channel(VoiceState::Idle);
        tokio::spawn(async move {
            let mut queue: std::collections::VecDeque<(Chunk, Duration)> = Default::default();
            let mut until: Option<tokio::time::Instant> = None;
            let mut held = false;
            let mut speaking = false;
            loop {
                let cmd = match until {
                    Some(at) => tokio::select! {
                        c = rx.recv() => c,
                        _ = tokio::time::sleep_until(at) => {
                            if let Some((c, _)) = queue.pop_front() {
                                c.discard();
                            }
                            until = queue.front().map(|(_, d)| tokio::time::Instant::now() + *d);
                            if until.is_none() && !held {
                                speaking = false;
                                let _ = state_tx.send(VoiceState::Idle);
                            }
                            continue;
                        }
                    },
                    None => rx.recv().await,
                };
                let Some(cmd) = cmd else { break };
                match cmd {
                    VoiceCmd::Say { chunk, dur, reply } => {
                        let d = dur.unwrap_or(Duration::from_secs(2));
                        queue.push_back((chunk, d));
                        if until.is_none() {
                            until = Some(tokio::time::Instant::now() + d);
                            speaking = true;
                            let _ = state_tx.send(VoiceState::Speaking);
                        }
                        let _ = reply.send(Ok(()));
                    }
                    VoiceCmd::Stop { reply } => {
                        for (c, _) in queue.drain(..) {
                            c.discard();
                        }
                        until = None;
                        held = false;
                        speaking = false;
                        let _ = state_tx.send(VoiceState::Idle);
                        let _ = reply.send(Ok(()));
                    }
                    VoiceCmd::Hold(on) => {
                        held = on;
                        if !on && until.is_none() && speaking {
                            speaking = false;
                            let _ = state_tx.send(VoiceState::Idle);
                        }
                    }
                }
            }
            for (c, _) in queue.drain(..) {
                c.discard();
            }
        });
        VoiceHandle { tx, state: state_rx, waker: None }
    }
}

/// The mpv-backed voice deck.
pub struct MpvVoice;

/// The voice deck's own output buffer, seconds: what a cut can still let through. One
/// sound-server quantum sits behind it.
const VOICE_AUDIO_BUFFER_SECS: f64 = 0.05;

impl MpvVoice {
    /// Spawn the voice actor on `out`. An encode target ([`AudioOut::File`]) is the
    /// music deck's alone (two contexts would clobber one file), so the voice goes to
    /// `ao=null` there. A voice that cannot be built degrades to [`NullVoice`] with a
    /// warning: the music never depends on it.
    pub fn spawn(out: &AudioOut, gain_db: f64) -> VoiceHandle {
        let out = match out {
            AudioOut::File(_) => {
                tracing::info!("encode output is the music deck's; the voice deck runs silent (ao=null)");
                AudioOut::Null
            }
            o => o.clone(),
        };
        let mpv = match build(&out, gain_db) {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!(error = %e, "voice deck unavailable; voice lines will be silent");
                return NullVoice::spawn();
            }
        };
        let (tx, rx) = mpsc::channel::<VoiceCmd>(16);
        let (state_tx, state_rx) = watch::channel(VoiceState::Idle);
        let waker = crate::player::MpvWaker::new(&mpv);
        let actor_waker = waker.clone();
        std::thread::Builder::new()
            .name("mpv-voice".into())
            .spawn(move || voice_actor(mpv, rx, state_tx, actor_waker))
            .expect("spawn mpv voice thread");
        VoiceHandle { tx, state: state_rx, waker: Some(waker) }
    }
}

fn build(out: &AudioOut, gain_db: f64) -> Result<libmpv2::Mpv, libmpv2::Error> {
    let m = libmpv2::Mpv::with_initializer(|init| {
        init.set_property("vid", "no")?;
        init.set_property("video", "no")?;
        init.set_property("terminal", "no")?;
        init.set_property("idle", "yes")?;
        init.set_property("keep-open", "no")?;
        // Streamed chunks of one line join without a seam.
        init.set_property("gapless-audio", "yes")?;
        // Its own stream in the sound server, named so it reads as the voice.
        init.set_property("audio-client-name", "hypodj-voice")?;
        // The voice plays local files; should it ever be handed an https URL, that is
        // checked exactly as a music stream is.
        crate::player::require_verified_tls(&init, crate::player::system_ca_file().as_deref())?;
        match out {
            AudioOut::Null | AudioOut::File(_) => init.set_property("ao", "null")?,
            AudioOut::Device => {}
            AudioOut::Pipewire(remote) => {
                init.set_property("ao", "pipewire")?;
                init.set_property("pipewire-remote", remote.as_str())?;
            }
        }
        Ok(())
    })?;
    let _ = m.set_property("audio-buffer", VOICE_AUDIO_BUFFER_SECS);
    let _ = m.set_property("volume", crate::player::db_to_mpv_volume(gain_db));
    Ok(m)
}

fn voice_actor(
    mut mpv: libmpv2::Mpv,
    mut rx: mpsc::Receiver<VoiceCmd>,
    state_tx: watch::Sender<VoiceState>,
    waker: crate::player::MpvWaker,
) {
    use libmpv2::events::Event;
    // Chunks loaded and not yet ended, in play order. mpv reports an entry's end with
    // reason Eof or Error; a Stop end is only ever OUR cut, whose chunks were already
    // dropped here, so it is ignored (a late one can never end a newer line).
    let mut live: std::collections::VecDeque<Chunk> = Default::default();
    let mut held = false;
    let mut speaking = false;
    loop {
        match rx.try_recv() {
            Ok(VoiceCmd::Say { chunk, reply, .. }) => {
                let p = chunk.path.to_string_lossy().into_owned();
                let r = mpv
                    .command("loadfile", &[&format!("\"{p}\""), "append-play"])
                    .map_err(|e| PlayerError::Backend(e.to_string()));
                match r {
                    Ok(()) => {
                        live.push_back(chunk);
                        speaking = true;
                        let _ = state_tx.send(VoiceState::Speaking);
                        let _ = reply.send(Ok(()));
                    }
                    Err(e) => {
                        chunk.discard();
                        let _ = reply.send(Err(e));
                    }
                }
                continue;
            }
            Ok(VoiceCmd::Stop { reply }) => {
                // `stop` drops the playlist and the decoded audio in one command; what
                // still sounds is the output buffer (VOICE_AUDIO_BUFFER_SECS).
                let r = mpv.command("stop", &[]).map_err(|e| PlayerError::Backend(e.to_string()));
                for c in live.drain(..) {
                    c.discard();
                }
                held = false;
                speaking = false;
                let _ = state_tx.send(VoiceState::Idle);
                let _ = reply.send(r);
                continue;
            }
            Ok(VoiceCmd::Hold(on)) => {
                held = on;
                if !on && live.is_empty() && speaking {
                    speaking = false;
                    let _ = state_tx.send(VoiceState::Idle);
                }
                continue;
            }
            Err(mpsc::error::TryRecvError::Disconnected) => break,
            Err(mpsc::error::TryRecvError::Empty) => {}
        }
        let ectx = mpv.event_context_mut();
        if let Some(Ok(Event::EndFile(reason))) = ectx.wait_event(0.1) {
            // mpv end-file reasons: 0 eof, 1 stop, 2 quit, 3 error, 4 redirect.
            if reason == 0 || reason == 3 {
                if let Some(c) = live.pop_front() {
                    c.discard();
                }
                if live.is_empty() && !held {
                    speaking = false;
                    let _ = state_tx.send(VoiceState::Idle);
                }
            }
        }
    }
    for c in live.drain(..) {
        c.discard();
    }
    waker.retire();
}

/// Whether `p` is a path the wire verb may hand the deck: absolute and present.
pub fn wire_path_ok(p: &Path) -> bool {
    p.is_absolute() && p.is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pcm_round_trips_through_a_wav_header() {
        let s = PcmSamples::S16(vec![0; 22050 * 2]);
        let w = pcm_wav(22050, 2, &s);
        assert_eq!(wav_duration(&w), Some(Duration::from_secs(1)));
        let f = PcmSamples::F32(vec![0.0; 48000]);
        let w = pcm_wav(24000, 1, &f);
        assert_eq!(wav_duration(&w), Some(Duration::from_secs(2)));
        let a = VoiceAudio::Pcm { rate: 24000, channels: 1, samples: f };
        assert_eq!(a.duration(), Some(Duration::from_secs(2)));
    }

    #[test]
    fn malformed_audio_is_refused_before_anything_is_touched() {
        let bad = [
            VoiceAudio::Pcm { rate: 0, channels: 1, samples: PcmSamples::S16(vec![1]) },
            VoiceAudio::Pcm { rate: 22050, channels: 2, samples: PcmSamples::S16(vec![1, 2, 3]) },
            VoiceAudio::Pcm { rate: 22050, channels: 1, samples: PcmSamples::F32(vec![]) },
            VoiceAudio::File(PathBuf::from("/tmp/a\"b.wav")),
        ];
        for a in bad {
            assert!(a.validate().is_err(), "{a:?}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn null_deck_speaks_queues_ends_and_cuts_on_the_tokio_clock() {
        let v = NullVoice::spawn();
        let one = || VoiceAudio::Pcm { rate: 1000, channels: 1, samples: PcmSamples::S16(vec![0; 1000]) };
        v.say(one()).await.unwrap();
        assert_eq!(v.state(), VoiceState::Speaking);
        // A second chunk while speaking appends: the line lasts both.
        v.say(one()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(v.state(), VoiceState::Speaking, "the appended chunk is still playing");
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert_eq!(v.state(), VoiceState::Idle, "both chunks played out");
        // A cut is immediate.
        v.say(one()).await.unwrap();
        v.stop().await.unwrap();
        assert_eq!(v.state(), VoiceState::Idle);
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(v.state(), VoiceState::Idle, "a cut line never comes back");
    }

    #[tokio::test(start_paused = true)]
    async fn a_held_line_survives_a_drained_queue_and_ends_on_release() {
        let v = NullVoice::spawn();
        let one = || VoiceAudio::Pcm { rate: 1000, channels: 1, samples: PcmSamples::S16(vec![0; 1000]) };
        v.hold(true).await.unwrap();
        v.say(one()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(v.state(), VoiceState::Speaking, "drained but held: a pause in the line");
        v.say(one()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(1100)).await;
        assert_eq!(v.state(), VoiceState::Speaking);
        v.hold(false).await.unwrap();
        tokio::time::sleep(Duration::from_millis(1)).await;
        assert_eq!(v.state(), VoiceState::Idle, "released on a drained queue: the line ends");
        // A cut drops the hold with everything else.
        v.hold(true).await.unwrap();
        v.say(one()).await.unwrap();
        v.stop().await.unwrap();
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(v.state(), VoiceState::Idle);
        v.say(one()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(1100)).await;
        assert_eq!(v.state(), VoiceState::Idle, "the next line is not held by the cut one");
    }

    #[test]
    fn owned_pcm_chunks_are_deleted_and_caller_files_are_not() {
        let c = Chunk::materialize(VoiceAudio::Pcm { rate: 1000, channels: 1, samples: PcmSamples::S16(vec![0; 10]) })
            .unwrap();
        let p = c.path.clone();
        assert!(c.owned && p.is_file());
        c.discard();
        assert!(!p.exists(), "the deck's own temp chunk is removed");
        let keep = std::env::temp_dir().join(format!("hypodj-voice-keep-{}.wav", std::process::id()));
        std::fs::write(&keep, pcm_wav(1000, 1, &PcmSamples::S16(vec![0; 10]))).unwrap();
        let c = Chunk::materialize(VoiceAudio::File(keep.clone())).unwrap();
        c.discard();
        assert!(keep.is_file(), "a caller's file is never deleted");
        let _ = std::fs::remove_file(&keep);
    }
}
