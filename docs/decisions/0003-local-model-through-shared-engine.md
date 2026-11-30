# 0003. The natural-language fallback runs on the shared local engine, not inside the daemon

Status: accepted (2026-11-30); wiring waits on the engine's client crate

## Context

- The deterministic rules answer most requests; a local model only sees what they miss.
- The in-process backend (`feature = "llm-llama"`, Qwen2.5-1.5B Q4_K_M) works end to end: 11/11 nonsense refused, about 1 s per miss, but about 1.9 GB resident at all times and about 3 CPU-seconds per ask (measured live 2026-11-30, Memoria t:01m86cpf).
- Guilherme: "enable it, have it sleep", and build one shared local inference engine (Abicoca Labs) instead of one per tool.
- Spirivia already runs one: `spirivia-gpud` (own Rust raw-Vulkan runtime), socket-activated on `/run/user/1000/spirivia/gpu.sock`, evicts idle models, sizes itself from free memory. Granite-4.2-3b on it costs 0.15-0.18 CPU-seconds per call against 60-70 for CPU llama.cpp.

## Options considered

- Client of `spirivia-gpud` `generate` (chosen) - one engine that sleeps, about 400x less CPU, and every tool shares the model and the memory budget.
- Keep llama.cpp in-process and add idle unload - duplicates the engine per tool and still burns CPU per ask.
- Port Qwen's decoder into gpud - unnecessary; Granite is the shared model.

## Decision

hypodj's NL fallback becomes a client of gpud's generic `generate` through the thin `spirivia-infer-client` crate (std, serde, socket only). The in-process backend stays off until then.

The seed: a resource that sleeps and is shared belongs to the machine, not to each program that uses it. A tool borrows inference the way it borrows the network.

## Consequences

- `Busy` from gpud means retry later, not failure; the first call after idle eviction pays a few CPU-seconds of reload.
- gpud is AGPL and installed separately; hypodj (FSL-1.1-MIT) talks to it over a local socket and never bundles it.
- Bubble-gum limits learned from Spirivia: GPU submissions must stay at or under 50 ms (the 860M also drives the desktop), never ROCm/HIP.
- Contract: `docs/design/spirivia-infer.md` "Wire protocol" in the spirivia repo, once `agents/granite-lm` merges.
