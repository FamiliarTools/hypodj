#!/usr/bin/env bash
D=/home/guibaeta/familiartools/hypodj/.claude/worktrees/dj-agent-design/docs/design/dj-agent-spike
H=/home/guibaeta/.cache/huggingface/hub
$D/run-llama.sh qwen3.5-4b $H/models--unsloth--Qwen3.5-4B-GGUF/snapshots/*/Qwen3.5-4B-Q4_K_M.gguf
$D/run-llama.sh lfm3-omni-2b $H/models--LiquidAI--LFM3-Omni-2B-GGUF/snapshots/*/LFM3-Omni-2B-Q4_K_M.gguf
$D/run-llama.sh gemma-4-e4b $H/models--unsloth--gemma-4-E4B-it-GGUF/snapshots/*/gemma-4-E4B-it-Q4_K_M.gguf
$D/run-llama.sh granite-4.2-3b $H/models--ibm-granite--granite-4.2-3b-GGUF/snapshots/*/granite-4.2-3b-Q4_K_M.gguf
until ls $H/models--ibm-granite--granite-4.2-8b-GGUF/snapshots/*/granite-4.2-8b-Q4_K_M.gguf >/dev/null 2>&1; do sleep 10; done
$D/run-llama.sh granite-4.2-8b $H/models--ibm-granite--granite-4.2-8b-GGUF/snapshots/*/granite-4.2-8b-Q4_K_M.gguf
echo ALLDONE
