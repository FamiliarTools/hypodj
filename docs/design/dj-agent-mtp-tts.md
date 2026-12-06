# DJ voice: does multi-token-prediction TTS buy a cloned, natural, pt-PT voice locally?

Research only, 2026-12-06. Source list: github.com/Xiaohao-Liu/Awesome-Multi-Token-Prediction
(speech entries) plus the papers and repos below, all read on that date. No weights downloaded.

## Decisive constraint

Two facts decide it, and neither is about MTP:

1. **"MTP" means two different things in speech, and only one is cheap.**
   - *Codebook-depth MTP*: a small backbone predicts codebook 0 of a frame, a tiny local
     transformer fills the 15 residual codebooks. Frame rate stays 12.5 Hz, so the big model
     runs 12.5 steps per audio-second. This is what Qwen3-TTS-12Hz calls its "MTP module"
     (arXiv 2601.15621), and what M5-TTS and MOSS-TTS-Nano use. It is the reason small
     codec-LM TTS is now CPU-realtime.
   - *Temporal MTP* (k future tokens per step): VocalNet, VITA-Audio MCTP, MSMTP, KAIST,
     PRIME-Speech, MTP-S2UT. All are bolted onto 1B to 8B speech-dialogue LLMs and report
     1.3x to 5x speedups on H800/A100 class GPUs. On a laptop iGPU an 8B speech LLM is the
     wrong order of magnitude; the speedup does not rescue it.
2. **No candidate is trained on European Portuguese.** Qwen3-TTS (10 langs) and
   MOSS-TTS-Nano (20 langs) list "pt" with Emilia/YODAS-style web data, which is
   predominantly pt-BR. M5-TTS has no Portuguese at all. pt-PT means a fine-tune on pt-PT
   speech (or accepting BR prosody), whatever the architecture.

So the question becomes: which small codebook-depth codec LM clones a British voice well
and can be fine-tuned to pt-PT, at a cost near Kokoro's ~1.3 CPU-s per audio-s.

## Survivors

### 1. M5-TTS (ASLP-lab, arXiv 2611.10162, 6 Nov 2026)
- Released: github.com/ASLP-lab/M5-TTS, inference + SFT + continued-pretraining + GRPO code,
  cloning and speaker checkpoints on HF. Licence per component (codec code Apache-2.0; no
  top-level licence for checkpoints - must be read before shipping).
- Params: LM ~50M (llama-30M backbone + llama-20M local MTP module) + Qwen-TTS-Tokenizer-12Hz
  decoder (causal, windowed transformer + upsampling conv; param count not given).
- Langs: zh (+ Cantonese, Sichuanese), en, de, fr, ja, ko. No pt. Zero-shot cloning yes.
- Speed: RTF 0.653, 225 ms warm first chunk, 4 Xeon Gold 6530 cores, i.e. ~2.6 CPU-s per
  audio-s, about 2x Kokoro and ~10x cheaper than Qwen3-TTS on CPU.
- gpud port: two llama-style decoders (granite path covers it; local one resets its KV
  cache every frame), 16 codebook embedding sum, Qwen 12Hz decoder (causal conv, windowed
  attention, transposed/upsample conv, snake-like activations to confirm).
- Spike: clone VCTK p231 and a bf_emma-like reference, judge naturalness against Kokoro
  af_heart+bf_emma and Qwen3-TTS; measure CPU-s per audio-s on bubble-gum; then the cost of
  a pt-PT continued-pretrain using its released training code.

### 2. MOSS-TTS-Nano (OpenMOSS, released 2026-04-13)
- Released: github.com/OpenMOSS/MOSS-TTS-Nano, weights, ONNX export, finetuning guide,
  community C11 and Rust ports. Licence UNSETTLED: sidebar says Apache-2.0, README says
  "not yet licensed for redistribution" until a root LICENSE lands.
- Params: 0.1B total, codec MOSS-Audio-Tokenizer-Nano ~20M (48 kHz stereo, 12.5 Hz, 16 RVQ).
- Langs: 20 incl. pt (variant unstated, assume BR). Zero-shot and cross-lingual cloning.
- Speed: no numbers, only "4 CPU cores streaming" and "one M4 core smoothly"; M5-TTS beats
  it on quality with half the LM.
- gpud port: autoregressive LLM + codec built from causal transformer blocks (Cat), so
  mostly ops gpud already has; the existing C11 port is a readable op inventory.
- Spike: same listening test, plus listen to its pt output for BR vs PT prosody; this is
  the only candidate where pt might be usable without training.

### 3. Qwen3-TTS-12Hz-0.6B on gpud (the known-acceptable baseline)
- Already judged "ok" cloning p231. Apache-2.0. 0.6B LM + codebook-depth MTP + same 12Hz
  codec as M5. 97 ms first packet on GPU per the report; 20 to 30 CPU-s per audio-s on CPU.
- gpud port shares the codec with M5-TTS, so porting either gets half of the other.
- Spike: measured CPU-s/audio-s on gpud vs CPU; it only stays in if gpud brings it under
  ~3.

## Ruled out (one reason each)
- VocalNet-1B/8B (Apache-2.0 + Llama licence, weights out): a speech-dialogue LLM, no
  voice cloning, plus a CosyVoice2 flow-matching vocoder; far too heavy for one DJ line.
- VITA-Audio (7B, weights out): 7B Qwen2.5 backbone; 10 audio tokens per pass does not
  make 7B fit a 512 MB carve-out laptop budget.
- MSMTP (2612.06192): a training method demonstrated on VocalNet-8B on H800, no release
  stated.
- KAIST codec MTP + speculative decoding (2410.13839): no code or weights.
- PRIME-Speech (2606.30944): frozen speech-to-text LLM plus post-decoder for S2S dialogue,
  no release stated, no cloning.
- GOAT-TTS (2504.12339): no repo listed; dual-branch LLM scale.
- MTP-S2UT (2510.10003): speech-to-speech translation, no repo.
- Fudan SLM-Decoupled-MTP (AAAI 2026): tokenizer study, not a deployable voice.
- Sony "MTP for efficient LLM inference" (ICLR 2025 ws): text LLM, not speech.

## Thread status
- MTP list sweep: CLOSED. Nothing temporal-MTP is laptop-sized.
- Qwen3-TTS uses MTP: CLOSED. Yes, codebook-depth (residual codebooks), not temporal.
- M5-TTS: OPEN. Next drill: read the HF model cards for checkpoint licence and codec
  decoder param count.
- MOSS-TTS-Nano: OPEN. Next drill: watch for the root LICENSE file; read the C11 port for
  the op list.
- pt-PT: OPEN, and decisive. Next drill: find a pt-PT TTS corpus with a usable licence
  (size in hours) to size a fine-tune of M5-TTS or MOSS-Nano.
- Speed on bubble-gum: OPEN. Next drill: the spike above, CPU first, gpud after.

Sources: arxiv.org/abs/2611.10162, arxiv.org/abs/2606.30944, arxiv.org/abs/2612.06192,
arxiv.org/abs/2601.15621, arxiv.org/abs/2504.04060, arxiv.org/abs/2505.03739,
arxiv.org/abs/2410.13839, github.com/ASLP-lab/M5-TTS, github.com/OpenMOSS/MOSS-TTS-Nano,
github.com/SJTU-OmniAgent/VocalNet, github.com/VITA-MLLM/VITA-Audio.
