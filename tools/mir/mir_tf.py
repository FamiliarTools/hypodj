# SPDX-License-Identifier: AGPL-3.0-or-later
# AGPL because it imports the AGPL-3.0 essentia module in-process.
"""hypodj-mir TensorFlow heads helper.

usage: python3 -I mir_tf.py <models-dir> <audio-file>

Prints ONE JSON line: voice, relaxed, danceable (probabilities 0..1), arousal and
valence (DEAM, 1..9), the mean-pooled discogs-effnet embedding, and the model
stems used. Needs the `essentia-tensorflow` wheel and the MTG model files
(CC BY-NC-SA 4.0, fetched by the user, never shipped; see docs/mir.md).
Run by `hypodj-mir`, which owns validity, headroom and the atomic write.

Memory still grows with the track (measured about 0.2 MiB per second of audio,
64 KB of it the decoded mono 16 kHz track), so hypodj-mir caps the track length
and kills the worker over its memory budget; this helper only keeps the constant
and the transient peak down. The decoded track is run through the models one
SEGMENT at a time (HYPODJ_MIR_SEGMENT_S, default 60 s, at least 10 s), keeping a
running sum of the per-patch outputs rather than every patch's activations or a
Python list of them. Tracks longer than HYPODJ_MIR_TF_MAX_S (default 7200 s) are
sampled: evenly spaced segments across the whole track, HYPODJ_MIR_TF_MAX_S of
audio in all (docs/mir.md). The means differ from a whole-track call by a few
patches at each segment edge (embedding cosine 0.9997 and 0.9999 on two real tracks).
"""
import json
import os
import sys

os.environ.setdefault("TF_CPP_MIN_LOG_LEVEL", "3")

SEGMENT_S = 60.0
MAX_S = 7200.0
# The shortest segment worth running: a model patch is a few seconds.
MIN_SEGMENT_S = 10.0
# A tail shorter than this (or half a segment, if smaller) is folded into the
# segment before it: a sliver would yield no patches at all.
MIN_TAIL_S = 30.0


def _float_env(name, default):
    try:
        v = float(os.environ.get(name, "") or default)
    except ValueError:
        return default
    return v if v > 0 else default


def plan_segments(duration, segment=SEGMENT_S, cap=MAX_S):
    """(start, length) pairs covering `duration` seconds, at most `cap` seconds of
    audio in all. A track within the cap is covered contiguously; a longer one by
    evenly spaced segments across its whole length."""
    if duration <= 0:
        return []
    segment = max(segment, MIN_SEGMENT_S)
    cap = max(cap, segment)
    tail = min(MIN_TAIL_S, segment / 2)
    if duration <= cap:
        segs, t = [], 0.0
        while t < duration:
            n = min(segment, duration - t)
            if n < tail and segs:
                s0, l0 = segs[-1]
                segs[-1] = (s0, l0 + n)
            else:
                segs.append((t, n))
            t += segment
        return segs
    count = max(1, int(cap // segment))
    stride = duration / count
    return [(i * stride, min(segment, stride)) for i in range(count)]


EFFNET = "discogs-effnet-bs64-1"
MUSICNN = "msd-musicnn-1"
HEADS = {
    # name -> (model stem, index of the class we report)
    "voice": ("voice_instrumental-discogs-effnet-1", 1),  # [instrumental, voice]
    "relaxed": ("mood_relaxed-discogs-effnet-1", 1),  # [non_relaxed, relaxed]
    "danceable": ("danceability-discogs-effnet-1", 0),  # [danceable, not_danceable]
}
DEAM = "deam-msd-musicnn-2"  # [valence, arousal]


class Pool:
    """A running sum of per-patch rows: the mean over every patch of every segment,
    without keeping any of them."""

    def __init__(self):
        self.total = None
        self.n = 0

    def add(self, rows):
        import numpy as np

        rows = np.asarray(rows, dtype=np.float64)
        if rows.ndim != 2 or rows.shape[0] == 0:
            return
        s = rows.sum(axis=0)
        self.total = s if self.total is None else self.total + s
        self.n += rows.shape[0]

    def mean(self):
        return (self.total / self.n).tolist() if self.n else []


def pin_cpus():
    """TensorFlow sizes its thread pools from the CPU affinity mask, and unbounded
    it takes every core (measured: 530% CPU on 8). HYPODJ_MIR_CPUS narrows the mask
    BEFORE TensorFlow loads, so the worker uses exactly the cores it was given."""
    cpus = int(os.environ.get("HYPODJ_MIR_CPUS", "0") or 0)
    if cpus > 0:
        mine = sorted(os.sched_getaffinity(0))
        off = int(os.environ.get("HYPODJ_MIR_CPU_OFFSET", "0") or 0) % len(mine)
        os.sched_setaffinity(0, (mine[off:] + mine[:off])[:cpus])


def segments(duration):
    seg = _float_env("HYPODJ_MIR_SEGMENT_S", SEGMENT_S)
    cap = _float_env("HYPODJ_MIR_TF_MAX_S", MAX_S)
    return plan_segments(duration, seg, cap)


def main():
    models, path = sys.argv[1], sys.argv[2]
    pin_cpus()
    from essentia import log

    log.infoActive = False
    log.warningActive = False
    from essentia.standard import (
        MonoLoader,
        TensorflowPredict2D,
        TensorflowPredictEffnetDiscogs,
        TensorflowPredictMusiCNN,
    )

    pb = lambda stem: os.path.join(models, stem + ".pb")  # noqa: E731
    have = lambda stem: os.path.exists(pb(stem))  # noqa: E731
    # Each model graph is loaded ONCE and reused for every segment.
    effnet = None
    heads = {}
    if have(EFFNET):
        effnet = TensorflowPredictEffnetDiscogs(graphFilename=pb(EFFNET), output="PartitionedCall:1")
        for name, (stem, idx) in HEADS.items():
            if have(stem):
                heads[name] = (stem, idx, TensorflowPredict2D(graphFilename=pb(stem), output="model/Softmax"))
    musicnn = None
    if have(MUSICNN) and have(DEAM):
        musicnn = TensorflowPredictMusiCNN(graphFilename=pb(MUSICNN), output="model/dense/BiasAdd")
        deam = TensorflowPredict2D(graphFilename=pb(DEAM), output="model/Identity")

    emb_pool = Pool()
    head_pools = {name: Pool() for name in heads}
    va_pool = Pool()
    rate = 16000
    whole = MonoLoader(filename=path, sampleRate=rate, resampleQuality=4)()
    for start, length in segments(len(whole) / rate):
        audio = whole[int(start * rate) : int((start + length) * rate)]
        if len(audio) == 0:
            continue
        if effnet is not None:
            emb = effnet(audio)
            emb_pool.add(emb)
            for name, (_stem, _idx, head) in heads.items():
                head_pools[name].add(head(emb))
        if musicnn is not None:
            va_pool.add(deam(musicnn(audio)))
        del audio

    if emb_pool.n == 0 and va_pool.n == 0:
        sys.exit("no analysable audio (the track decoded to nothing the models could use)")
    out = {"models": []}
    if effnet is not None:
        out["models"].append(EFFNET)
        out["embedding"] = [round(float(x), 5) for x in emb_pool.mean()]
        for name, (stem, idx, _head) in heads.items():
            out[name] = round(float(head_pools[name].mean()[idx]), 4)
            out["models"].append(stem)
    if musicnn is not None:
        v, a = va_pool.mean()
        out["valence"], out["arousal"] = round(float(v), 4), round(float(a), 4)
        out["models"] += [MUSICNN, DEAM]
    out["models"].sort()
    print(json.dumps(out, separators=(",", ":")))


if __name__ == "__main__":
    main()
