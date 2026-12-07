#!/usr/bin/env bash
# Quick sanity-check runs using the same parameter values as run_paper_experiments.sh.
# This is NOT the paper experiment runner — it runs a small number of requests and
# prints human-readable stdout. For structured CSV output use run_paper_experiments.sh.

set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

MAX_REQUESTS="${MAX_REQUESTS:-10000}"
TRACE="${TRACE:-data/twitter_cluster52_rank.csv}"
TRACE_ITEM_COLUMN="${TRACE_ITEM_COLUMN:-}"
TRACE_ITEM_COLUMN_INDEX="${TRACE_ITEM_COLUMN_INDEX:-}"
PAPER_EPSILON="${PAPER_EPSILON:-3.0}"
MISS_BATCH_FRACTION="${MISS_BATCH_FRACTION:-0.01}"
SUBSET_ROUNDS="${SUBSET_ROUNDS:-10}"
REPORT_MODE="${REPORT_MODE:-oue}"

print_run_info() {
  local label="$1"
  local config="$2"
  echo
  echo "[runner] experiment=${label}"
  echo "[runner] pwd=$(pwd)"
  echo "[runner] config=${config}"
  awk '
    /^mode=/ || /^cache_type=/ || /^cache_capacity=/ || /^dp_epsilon=/ ||
    /^pir_subset_rounds=/ || /^miss_batch_fraction=/ ||
    /^reset_frequency_estimator=/ {
      print "[runner] " $0
    }
  ' "$config"
  if [[ -x target/release/cdn_simulator ]]; then
    stat -c "[runner] target/release/cdn_simulator mtime=%y size=%s" target/release/cdn_simulator
  else
    echo "[runner] target/release/cdn_simulator does not exist yet"
  fi
  stat -c "[runner] src/bin/cdn_simulator.rs mtime=%y size=%s" src/bin/cdn_simulator.rs
}

# Generate a temporary single-tier config matching paper experiment parameters.
tmpdir="$(mktemp -d)"
trap 'rm -rf "$tmpdir"' EXIT

generate_single_config() {
  local mode="$1"
  local out="$tmpdir/single_${mode}.conf"
  python3 - "$out" "$mode" "$PAPER_EPSILON" "$MISS_BATCH_FRACTION" "$SUBSET_ROUNDS" \
    "$SCRIPT_DIR" <<'PY'
from pathlib import Path
import sys
out, mode, epsilon, miss_batch_fraction, subset_rounds, root_dir = sys.argv[1:]

if mode == "plain":
    content = f"""[cdn]
listen_host=127.0.0.1
listen_port=50003
max_cache_entries=3500
default_ttl_seconds=500000

[origin1]
host=127.0.0.1
port=50001
mode=plain
cache_type=LFU
cache_capacity=3500
"""
else:
    subset_line = f"pir_subset_rounds={subset_rounds}\n" if mode == "pir-subset" else ""
    content = f"""[cdn]
listen_host=127.0.0.1
listen_port=50003
max_cache_entries=3500
default_ttl_seconds=500000

[origin1]
host=127.0.0.1
port=50001
mode={mode}
cache_type=DPLFU
cache_capacity=3500
dp_epsilon={epsilon}
{subset_line}pir_catalog_size=3500
pir_item_size=23040
pir_sidecar_host=127.0.0.1
pir_sidecar_port=9091
request_on_miss=encrypted_request
miss_batch_fraction={miss_batch_fraction}
origin_public_key_path={root_dir}/configs/keys/origin1.pub.hex
batch_update_token=7f084a547495743ee4a260c31c1e4f3a
pir_promotion_mode=promote-to-edge
reset_frequency_estimator=false
"""
Path(out).write_text(content)
PY
  echo "$out"
}

cd "$SCRIPT_DIR"

for mode in plain pir-full pir-subset; do
  cfg="$(generate_single_config "$mode")"
  print_run_info "single-${mode}" "$cfg"
  cmd=(
    cargo run --release --bin cdn_simulator --
    --config "$cfg"
    --trace "$TRACE"
    --max-requests "$MAX_REQUESTS"
    --preload trace-head
    --report-mode "$REPORT_MODE"
  )
  if [[ -n "$TRACE_ITEM_COLUMN" ]]; then
    cmd+=(--item-column "$TRACE_ITEM_COLUMN")
  fi
  if [[ -n "$TRACE_ITEM_COLUMN_INDEX" ]]; then
    cmd+=(--item-column-index "$TRACE_ITEM_COLUMN_INDEX")
  fi
  "${cmd[@]}"
done
