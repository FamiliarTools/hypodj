"""Render five DJ links with one voice engine and measure it. Writes WAVs only;
nothing is played. CPU only, 4 threads.

  python3 -I speech.py piper  OUTDIR EN_ONNX PT_ONNX            (CLI, a process per call)
  piper-python speech.py piper-resident OUTDIR EN_ONNX PT_ONNX  (in process, model resident)
  python3 -I speech.py kokoro OUTDIR
  python3 -I speech.py lfm3   OUTDIR LLAMA_TTS GGUF MMPROJ

Per link: wall seconds for the whole link, seconds for its first sentence alone
(time to first audio when the agent streams sentence by sentence), audio
seconds, real-time factor (wall / audio). Peak RSS of the engine process.
"""

import json
import os
import re
import resource
import subprocess
import sys
import time
import wave

LINKS = [
    ("en", "That was Burial, Archangel, rain on a night bus. We're staying down here a while: something slower from Jon Hopkins next."),
    ("en", "Evening, it's just gone nine. The mood turns warmer now, a bit of groove for the kitchen. Here's Khruangbin."),
    ("pt", "Boa noite. Fiquem por aí: a seguir vem Madredeus, O Pastor, para quem ainda está acordado."),
    ("en", "Two skips in a row, so the drums are gone for a while. Nils Frahm, Says. Let it build."),
    ("en", "Late now. Volume down a touch, lights low. This is Bill Evans, Peace Piece, one of the kindest records ever made."),
]


def first_sentence(t):
    return re.split(r"(?<=[.:!?])\s", t, maxsplit=1)[0]


def wav_seconds(p):
    with wave.open(p) as w:
        return w.getnframes() / w.getframerate()


def main():
    eng, out = sys.argv[1], sys.argv[2]
    os.makedirs(out, exist_ok=True)
    tmp = os.path.join(out, ".first.wav")
    if eng == "kokoro":
        import numpy as np
        import soundfile as sf
        import torch
        from kokoro import KPipeline
        torch.set_num_threads(4)
        t = time.monotonic()
        pipes = {"en": KPipeline(lang_code="b", repo_id="hexgrad/Kokoro-82M"),
                 "pt": KPipeline(lang_code="p", repo_id="hexgrad/Kokoro-82M")}
        voices = {"en": "bm_george", "pt": "pm_alex"}
        load = time.monotonic() - t

        def say(lang, text, path):
            audio = [a for _, _, a in pipes[lang](text, voice=voices[lang])]
            sf.write(path, np.concatenate([a.numpy() for a in audio]), 24000)
    elif eng == "piper-resident":
        from piper import PiperVoice
        t = time.monotonic()
        pv = {"en": PiperVoice.load(sys.argv[3]), "pt": PiperVoice.load(sys.argv[4])}
        load = time.monotonic() - t

        def say(lang, text, path):
            with wave.open(path, "wb") as w:
                pv[lang].synthesize_wav(text, w)
    elif eng == "piper":
        en_m, pt_m = sys.argv[3], sys.argv[4]
        load = None

        def say(lang, text, path):
            subprocess.run(["piper", "-m", en_m if lang == "en" else pt_m, "-f", path], input=text.encode(),
                           check=True, capture_output=True)
    elif eng == "lfm3":
        tts, gguf, mm = sys.argv[3], sys.argv[4], sys.argv[5]
        load = None

        def say(lang, text, path):
            r = subprocess.run([tts, "-m", gguf, "-mm", mm, "-t", "4", "--tts-lang", lang, "--tts-voice", "male",
                                "--temp", "0.4", "--repeat-penalty", "1.2", "-p", text, "-o", path],
                               capture_output=True, text=True)
            if r.returncode:
                raise RuntimeError(r.stderr[-2000:])
    else:
        raise SystemExit("unknown engine")
    # warm-up so the first measured link does not carry one-time costs
    t = time.monotonic()
    say("en", "Testing.", tmp)
    warm = time.monotonic() - t
    rows = []
    for i, (lang, text) in enumerate(LINKS, 1):
        path = os.path.join(out, f"link{i}.wav")
        t = time.monotonic()
        say(lang, text, path)
        wall = time.monotonic() - t
        t = time.monotonic()
        say(lang, first_sentence(text), tmp)
        ttfa = time.monotonic() - t
        secs = wav_seconds(path)
        rows.append({"link": i, "lang": lang, "text": text, "wall_s": round(wall, 2), "ttfa_s": round(ttfa, 2),
                     "audio_s": round(secs, 2), "rtf": round(wall / secs, 3) if secs else None})
        print(json.dumps(rows[-1], ensure_ascii=False), flush=True)
    os.remove(tmp)
    rss = max(resource.getrusage(resource.RUSAGE_SELF).ru_maxrss, resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss)
    summ = {"engine": eng, "load_s": load, "first_call_s": round(warm, 2), "peak_rss_mb": rss // 1024, "links": rows,
            "ttfa_p50": sorted(r["ttfa_s"] for r in rows)[2], "rtf_mean": round(sum(r["rtf"] for r in rows) / 5, 3)}
    json.dump(summ, open(os.path.join(out, "metrics.json"), "w"), indent=1, ensure_ascii=False)
    print(json.dumps({k: v for k, v in summ.items() if k != "links"}))


if __name__ == "__main__":
    main()
