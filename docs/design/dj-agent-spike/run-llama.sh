#!/usr/bin/env bash
# One candidate through llama.cpp v1.1.1 built CPU only (llama/default.nix), run with
# 4 threads at nice 10, then the harness, then the server is killed.
# llama.cpp Vulkan is not used: gpud's design measured a 159 ms single submission
# from its warm-up graph, over gpud's 50 ms hard slice, which stalls the desktop.
# usage: run-llama.sh NAME GGUF [extra llama-server args]
set -euo pipefail
name=$1 gguf=$2; shift 2
here=$(cd "$(dirname "$0")" && pwd)
llama=${LLAMA:-/nix/store/9lhgll0yj5824va5q9bhcddda3495nwr-llama-cpp-cpu-1.1.1/bin/llama-server}
port=8091
log=$here/results/$name.server.log
t0=$(date +%s.%N)
nice -n 10 "$llama" -m "$gguf" -t 4 -tb 4 -c 4096 -np 1 --jinja \
  --host 127.0.0.1 --port $port --no-webui "$@" >"$log" 2>&1 &
pid=$!
trap 'kill $pid 2>/dev/null; wait $pid 2>/dev/null || true' EXIT
until curl -sf http://127.0.0.1:$port/health >/dev/null; do
  kill -0 $pid || { echo "server died"; tail -20 "$log"; exit 1; }
  sleep 0.5
done
curl -sf http://127.0.0.1:$port/v1/chat/completions -H 'Content-Type: application/json' \
  -d '{"messages":[{"role":"user","content":"hi"}],"max_tokens":1}' >/dev/null
t1=$(date +%s.%N)
cold=$(python3 -c "print(round($t1-$t0,2))")
echo "cold load + first token: ${cold}s"
python3 -I "$here/harness.py" --backend llama --port $port --model "$name${SUFFIX:-}" --out "$here/results/$name${SUFFIX:-}.llama" ${HARNESS_ARGS:-}
rss=$(awk '/VmHWM/{print $2}' /proc/$pid/status)
python3 - "$here/results/$name${SUFFIX:-}.llama.summary.json" "$cold" "$rss" <<'EOF'
import json, sys
p, cold, rss = sys.argv[1], float(sys.argv[2]), int(sys.argv[3])
s = json.load(open(p)); s["cold_load_s"] = cold; s["peak_rss_mb"] = rss // 1024
json.dump(s, open(p, "w"), indent=1)
print("cold", cold, "peak rss MB", rss // 1024)
EOF
