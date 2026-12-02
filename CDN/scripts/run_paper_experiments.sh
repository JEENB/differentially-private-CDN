#!/usr/bin/env bash
# Trace-driven cache-behavior experiments (paper Tables aggregate-hitrate,
# epsilon-hit-rate and Appendix Figure promotion-served-stacked).
#
# Usage: scripts/run_paper_experiments.sh {paper|full-grid|full-grid-smoke}
#   paper            only the configurations that appear in the paper (88 per seed)
#   full-grid        the complete sweep (564 configurations per seed)
#   full-grid-smoke  6 configurations x 1,000 requests (sanity check, ~1 min)
#
# Environment:
#   RUNS="1 2 ..."     seeds to run (default: 1, the seed used for the paper tables)
#   JOBS=N             run N simulations in parallel (default: number of CPUs)
#   RESULTS_DIR=...    output root (default: CDN/results/paper_experiments)
#   MAX_REQUESTS=...   replayed requests per run (paper: 200000)
# Parallel and sequential execution produce identical CSV rows in identical order.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"

TRACE="${TRACE:-$ROOT_DIR/data/twitter_cluster52_rank.csv}"
TRACE_ITEM_COLUMN="${TRACE_ITEM_COLUMN:-}"
TRACE_ITEM_COLUMN_INDEX="${TRACE_ITEM_COLUMN_INDEX:-}"
RESULTS_DIR="${RESULTS_DIR:-$ROOT_DIR/results/paper_experiments}"
MAX_REQUESTS="${MAX_REQUESTS:-200000}"
CHECKPOINT_INTERVAL="${CHECKPOINT_INTERVAL:-10000}"
RUNS="${RUNS:-1}"   # paper tables: seed 1
JOBS="${JOBS:-$(nproc 2>/dev/null || echo 1)}"
SIM_BIN="${SIM_BIN:-}"   # prebuilt cdn_simulator; empty = build and use target/release
PAPER_EPSILON="${PAPER_EPSILON:-3.0}"
MISS_BATCH_FRACTION="${MISS_BATCH_FRACTION:-0.01}"
SUBSET_ROUNDS="${SUBSET_ROUNDS:-10}"
PROMOTION_THRESHOLD="${PROMOTION_THRESHOLD:-30}"
PROMOTION_BATCH_SIZE="${PROMOTION_BATCH_SIZE:-10}"
ITEM_SIZE="${ITEM_SIZE:-23040}"
REPORT_MODE="${REPORT_MODE:-oue}"
MODE="${1:-paper}"

FULL_GRID_CACHE_SIZES=(5000 15000)
FULL_GRID_3TIER_SPLITS=(
  "5000 1000:1500:2500"
  "15000 3000:4500:7500"
)
FULL_GRID_EPSILONS=(1 2 3 4 5)
FULL_GRID_MISS_BATCH_FRACTIONS=(0.001 0.01 0.02 0.03)
FULL_GRID_PROMOTION_THRESHOLDS=(30 50 100)
FULL_GRID_PROMOTION_BATCH_SIZES=(10 30)
mkdir -p "$RESULTS_DIR"
tmpdir="$(mktemp -d)"
trap 'rm -rf "$tmpdir"' EXIT

# Per-sweep output state — set by begin_sweep, consumed by run_sim_case and end_sweep.
SWEEP_RAW_SUMMARY="${SWEEP_RAW_SUMMARY:-}"
SWEEP_RAW_CHECKPOINTS="${SWEEP_RAW_CHECKPOINTS:-}"
JOB_QUEUE=""
JOB_COUNT=0

ensure_sim_bin() {
  if [[ -z "$SIM_BIN" ]]; then
    (cd "$ROOT_DIR" && cargo build --release --quiet --bin cdn_simulator)
    SIM_BIN="$ROOT_DIR/target/release/cdn_simulator"
  fi
  export SIM_BIN
}

begin_sweep() {
  local name="$1"
  local sweep_dir="$RESULTS_DIR/$name"
  mkdir -p "$sweep_dir"
  SWEEP_RAW_SUMMARY="$sweep_dir/raw_summary.csv"
  SWEEP_RAW_CHECKPOINTS="$sweep_dir/raw_checkpoints.csv"
  rm -f "$SWEEP_RAW_SUMMARY" "$SWEEP_RAW_CHECKPOINTS"
  JOB_QUEUE="$tmpdir/jobs_${name}"
  JOB_COUNT=0
  mkdir -p "$JOB_QUEUE"
  ensure_sim_bin
}

# Run all queued cases with up to $JOBS workers, then merge their CSVs in queue
# order so the raw CSVs are identical to a sequential run.
run_job_queue() {
  (( JOB_COUNT > 0 )) || return 0
  echo "[paper] running $JOB_COUNT simulations with JOBS=$JOBS"
  local failed=0
  find "$JOB_QUEUE" -name '*.args' | sort | \
    xargs -P "$JOBS" -I{} bash -c 'set -euo pipefail; mapfile -t a < "$1"; \
      SWEEP_RAW_SUMMARY="${1%.args}_summary.csv" SWEEP_RAW_CHECKPOINTS="${1%.args}_checkpoints.csv" \
      bash "$2" __run-case "${a[@]}"' _ {} "$SCRIPT_DIR/$(basename "${BASH_SOURCE[0]}")" || failed=1
  if (( failed )); then
    echo "[paper] one or more simulations failed" >&2
    return 1
  fi
  local args
  for args in $(find "$JOB_QUEUE" -name '*.args' | sort); do
    append_csv "${args%.args}_summary.csv" "$SWEEP_RAW_SUMMARY"
    append_csv "${args%.args}_checkpoints.csv" "$SWEEP_RAW_CHECKPOINTS"
  done
}

end_sweep() {
  local name="$1"
  local sweep_dir="$RESULTS_DIR/$name"
  run_job_queue
  aggregate_csvs \
    "$SWEEP_RAW_SUMMARY"      "$sweep_dir/summary_mean_std.csv" \
    "$SWEEP_RAW_CHECKPOINTS"  "$sweep_dir/checkpoints_mean_std.csv"
  echo "[paper] $name  raw summary:           $SWEEP_RAW_SUMMARY"
  echo "[paper] $name  aggregate summary:     $sweep_dir/summary_mean_std.csv"
  echo "[paper] $name  raw checkpoints:       $SWEEP_RAW_CHECKPOINTS"
  echo "[paper] $name  aggregate checkpoints: $sweep_dir/checkpoints_mean_std.csv"
}

write_config() {
  local path="$1"
  local topology="$2"
  local mode="$3"
  local total_cache="$4"
  local split="$5"
  local epsilon="$6"
  local miss_batch_fraction="$7"
  local subset_rounds="$8"
  local promotion_threshold="$9"
  local promotion_batch_size="${10}"

  python3 - "$path" "$topology" "$mode" "$total_cache" "$split" "$epsilon" \
    "$miss_batch_fraction" "$subset_rounds" "$promotion_threshold" \
    "$promotion_batch_size" "$ITEM_SIZE" "$ROOT_DIR" <<'PY'
from pathlib import Path
import sys

(path, topology, mode, total_cache, split, epsilon, miss_batch_fraction,
 subset_rounds, promotion_threshold, promotion_batch_size, item_size,
 root_dir) = sys.argv[1:]
total_cache = int(total_cache)
item_size = int(item_size)

def pir_origin(mode_name: str, catalog_size: int) -> str:
    lines = [
        "[origin1]",
        "host=127.0.0.1",
        "port=50001",
        f"mode={mode_name}",
        "cache_type=DPLFU",
        f"cache_capacity={catalog_size}",
        f"dp_epsilon={epsilon}",
    ]
    if mode_name == "pir-subset":
        lines.append(f"pir_subset_rounds={subset_rounds}")
    lines.extend([
        f"pir_catalog_size={catalog_size}",
        f"pir_item_size={item_size}",
        "request_on_miss=encrypted_request",
        f"miss_batch_fraction={miss_batch_fraction}",
        f"origin_public_key_path={root_dir}/configs/keys/origin1.pub.hex",
        "batch_update_token=7f084a547495743ee4a260c31c1e4f3a",
        "pir_promotion_mode=promote-to-edge",
        "reset_frequency_estimator=false",
        "",
    ])
    return "\n".join(lines)

def plain_origin(catalog_size: int) -> str:
    return "\n".join([
        "[origin1]",
        "host=127.0.0.1",
        "port=50001",
        "mode=plain",
        "cache_type=LFU",
        f"cache_capacity={catalog_size}",
        "",
    ])

if topology == "single":
    content = "\n".join([
        "[cdn]",
        "listen_host=127.0.0.1",
        "listen_port=50003",
        f"max_cache_entries={total_cache}",
        "default_ttl_seconds=500000",
        "",
        plain_origin(total_cache) if mode == "plain" else pir_origin(mode, total_cache),
    ])
else:
    edge, regional, parent = [int(part) for part in split.split(":")]
    cache_type = "LFU" if mode == "plain" else "DPLFU"
    sidecar = {
        "edge": 9091,
        "regional": 9092,
        "parent": 9093,
    }
    node_lines = ["[cdn]", "default_ttl_seconds=500000", ""]
    for name, capacity, upstream in [
        ("edge", edge, "regional"),
        ("regional", regional, "parent"),
        ("parent", parent, ""),
    ]:
        node_lines.extend([
            f"[cdn_node.{name}]",
            "listen_host=127.0.0.1",
            f"listen_port={50003 + ['edge', 'regional', 'parent'].index(name)}",
            f"cache_type={cache_type}",
            f"cache_capacity={capacity}",
        ])
        if mode != "plain":
            node_lines.extend([
                "pir_sidecar_host=127.0.0.1",
                f"pir_sidecar_port={sidecar[name]}",
                f"pir_promotion_threshold={promotion_threshold}",
                f"pir_promotion_batch_size={promotion_batch_size}",
            ])
        if upstream:
            node_lines.append(f"upstream_cdn={upstream}")
        node_lines.append("")
    node_lines.append(plain_origin(parent) if mode == "plain" else pir_origin(mode, parent))
    content = "\n".join(node_lines)

Path(path).write_text(content)
PY
}

append_csv() {
  local src="$1"
  local dest="$2"
  if [[ ! -s "$dest" ]]; then
    cp "$src" "$dest"
  else
    tail -n +2 "$src" >> "$dest"
  fi
}

sanitize_id_part() {
  local value="$1"
  value="${value// /_}"
  value="${value//:/-}"
  value="${value//./p}"
  echo "$value"
}

run_sim_case() {
  local experiment="$1"
  local topology="$2"
  local mode="$3"
  local total_cache="$4"
  local split="$5"
  local epsilon="$6"
  local miss_batch_fraction="$7"
  local subset_rounds="$8"
  local promotion_threshold="$9"
  local promotion_batch_size="${10}"
  local seed="${11}"

  if [[ "$mode" == "plain" ]]; then
    epsilon=""
    miss_batch_fraction=""
  fi
  if [[ "$topology" != "3tier" || "$mode" == "plain" ]]; then
    promotion_threshold=""
    promotion_batch_size=""
  fi

  local safe_split
  safe_split="$(sanitize_id_part "$split")"
  local run_id="${experiment}_${topology}_${mode}_cache${total_cache}_split${safe_split}"
  if [[ -n "$epsilon" ]]; then
    run_id+="_eps$(sanitize_id_part "$epsilon")"
  fi
  if [[ -n "$miss_batch_fraction" ]]; then
    run_id+="_mbf$(sanitize_id_part "$miss_batch_fraction")"
  fi
  if [[ -n "$promotion_threshold" && -n "$promotion_batch_size" ]]; then
    run_id+="_pt${promotion_threshold}_pbs${promotion_batch_size}"
  fi
  run_id+="_seed${seed}"

  local config="$tmpdir/${run_id}.conf"
  local summary="$tmpdir/${run_id}_summary.csv"
  local checkpoints="$tmpdir/${run_id}_checkpoints.csv"

  write_config "$config" "$topology" "$mode" "$total_cache" "$split" "$epsilon" \
    "$miss_batch_fraction" "$subset_rounds" "$promotion_threshold" \
    "$promotion_batch_size"

  echo "[paper] $experiment topology=$topology mode=$mode total_cache=$total_cache split=$split epsilon=${epsilon:-baseline} miss_batch=${miss_batch_fraction:-baseline} promotion=${promotion_threshold:-none}/${promotion_batch_size:-none} seed=$seed"
  local cmd=(
    "$SIM_BIN"
    --config "$config" \
    --trace "$TRACE" \
    --max-requests "$MAX_REQUESTS" \
    --preload trace-head \
    --report-mode "$REPORT_MODE" \
    --checkpoint-interval "$CHECKPOINT_INTERVAL" \
    --checkpoint-output "$checkpoints" \
    --output "$summary" \
    --seed "$seed" \
    --run-id "$run_id" \
    --experiment-id "$experiment" \
    --topology "$topology" \
    --total-cache-size "$total_cache" \
    --cache-split "$split" \
    --modeled-item-size "$ITEM_SIZE"
  )

  if [[ -n "$TRACE_ITEM_COLUMN" ]]; then
    cmd+=(--item-column "$TRACE_ITEM_COLUMN")
  fi
  if [[ -n "$TRACE_ITEM_COLUMN_INDEX" ]]; then
    cmd+=(--item-column-index "$TRACE_ITEM_COLUMN_INDEX")
  fi

  if [[ -n "$promotion_threshold" && -n "$promotion_batch_size" ]]; then
    cmd+=(--promotion-threshold "$promotion_threshold")
    cmd+=(--promotion-batch-size "$promotion_batch_size")
  fi

  local stderr_log="$tmpdir/${run_id}_stderr.log"
  if ! RUST_LOG="${RUST_LOG:-off}" "${cmd[@]}" >/dev/null 2>"$stderr_log"; then
    cat "$stderr_log" >&2
    return 1
  fi

  append_csv "$summary"    "$SWEEP_RAW_SUMMARY"
  append_csv "$checkpoints" "$SWEEP_RAW_CHECKPOINTS"
}

run_for_seeds() {
  local experiment="$1"
  local topology="$2"
  local mode="$3"
  local total_cache="$4"
  local split="$5"
  local epsilon="$6"
  local miss_batch_fraction="$7"
  local subset_rounds="$8"
  local promotion_threshold="$9"
  local promotion_batch_size="${10}"
  local seed
  for seed in $RUNS; do
    # Queue the case; run_job_queue (called from end_sweep) executes it.
    JOB_COUNT=$((JOB_COUNT + 1))
    printf '%s\n' "$experiment" "$topology" "$mode" "$total_cache" "$split" "$epsilon" \
      "$miss_batch_fraction" "$subset_rounds" "$promotion_threshold" \
      "$promotion_batch_size" "$seed" "$MAX_REQUESTS" "$CHECKPOINT_INTERVAL" > "$JOB_QUEUE/$(printf '%06d' "$JOB_COUNT").args"
  done
}

# Only the configurations reported in the paper (subset of the full grid; every
# case is run with exactly the same parameters as in full-grid).
#   Table aggregate-hitrate : eps=3, f_miss in {0.001,0.01,0.02,0.03}, beta=30, c=10
#   Table epsilon-hit-rate  : f_miss=0.01, eps in {1..5},            beta=30, c=10
#   Appendix figure         : eps=3, f_miss=0.001, beta in {30,50,100}, c in {10,30}
run_paper_sweep() {
  begin_sweep "paper"
  local total split mode epsilon miss_batch threshold batch_size
  for total in "${FULL_GRID_CACHE_SIZES[@]}"; do
    run_for_seeds "full_grid" "single" "plain" "$total" "$total" "" "" "$SUBSET_ROUNDS" "" ""
    for mode in pir-full pir-subset; do
      for epsilon in "${FULL_GRID_EPSILONS[@]}"; do
        for miss_batch in "${FULL_GRID_MISS_BATCH_FRACTIONS[@]}"; do
          [[ "$epsilon" == "3" || "$miss_batch" == "0.01" ]] || continue
          run_for_seeds "full_grid" "single" "$mode" "$total" "$total" \
            "$epsilon" "$miss_batch" "$SUBSET_ROUNDS" "" ""
        done
      done
    done
  done
  for total_split in "${FULL_GRID_3TIER_SPLITS[@]}"; do
    read -r total split <<< "$total_split"
    run_for_seeds "full_grid" "3tier" "plain" "$total" "$split" "" "" "$SUBSET_ROUNDS" "" ""
    for mode in pir-full pir-subset; do
      for epsilon in "${FULL_GRID_EPSILONS[@]}"; do
        for miss_batch in "${FULL_GRID_MISS_BATCH_FRACTIONS[@]}"; do
          for threshold in "${FULL_GRID_PROMOTION_THRESHOLDS[@]}"; do
            for batch_size in "${FULL_GRID_PROMOTION_BATCH_SIZES[@]}"; do
              (( threshold < batch_size )) && continue
              if [[ "$threshold" == "30" && "$batch_size" == "10" ]]; then
                [[ "$epsilon" == "3" || "$miss_batch" == "0.01" ]] || continue
              else
                [[ "$epsilon" == "3" && "$miss_batch" == "0.001" ]] || continue
              fi
              run_for_seeds "full_grid" "3tier" "$mode" "$total" "$split" \
                "$epsilon" "$miss_batch" "$SUBSET_ROUNDS" "$threshold" "$batch_size"
            done
          done
        done
      done
    done
  done
  end_sweep "paper"
}

run_full_grid_sweep() {
  begin_sweep "full_grid"

  for total in "${FULL_GRID_CACHE_SIZES[@]}"; do
    run_for_seeds "full_grid" "single" "plain" "$total" "$total" \
      "" "" "$SUBSET_ROUNDS" "" ""

    for mode in pir-full pir-subset; do
      for epsilon in "${FULL_GRID_EPSILONS[@]}"; do
        for miss_batch in "${FULL_GRID_MISS_BATCH_FRACTIONS[@]}"; do
          run_for_seeds "full_grid" "single" "$mode" "$total" "$total" \
            "$epsilon" "$miss_batch" "$SUBSET_ROUNDS" "" ""
        done
      done
    done
  done

  for total_split in "${FULL_GRID_3TIER_SPLITS[@]}"; do
    read -r total split <<< "$total_split"
    run_for_seeds "full_grid" "3tier" "plain" "$total" "$split" \
      "" "" "$SUBSET_ROUNDS" "" ""

    for mode in pir-full pir-subset; do
      for epsilon in "${FULL_GRID_EPSILONS[@]}"; do
        for miss_batch in "${FULL_GRID_MISS_BATCH_FRACTIONS[@]}"; do
          for threshold in "${FULL_GRID_PROMOTION_THRESHOLDS[@]}"; do
            for batch_size in "${FULL_GRID_PROMOTION_BATCH_SIZES[@]}"; do
              if (( threshold < batch_size )); then
                continue
              fi
              run_for_seeds "full_grid" "3tier" "$mode" "$total" "$split" \
                "$epsilon" "$miss_batch" "$SUBSET_ROUNDS" "$threshold" "$batch_size"
            done
          done
        done
      done
    done
  done

  end_sweep "full_grid"
}

run_full_grid_smoke() {
  begin_sweep "full_grid_smoke"
  local old_max="$MAX_REQUESTS"
  local old_runs="$RUNS"
  local old_checkpoint_interval="$CHECKPOINT_INTERVAL"
  MAX_REQUESTS="${SMOKE_REQUESTS:-1000}"
  RUNS="${SMOKE_RUNS:-1}"
  CHECKPOINT_INTERVAL="${SMOKE_CHECKPOINT_INTERVAL:-1000}"

  run_for_seeds "full_grid_smoke" "single" "plain" 5000 5000 \
    "" "" "$SUBSET_ROUNDS" "" ""
  run_for_seeds "full_grid_smoke" "single" "pir-full" 5000 5000 \
    1 0.001 "$SUBSET_ROUNDS" "" ""
  run_for_seeds "full_grid_smoke" "single" "pir-subset" 5000 5000 \
    5 0.03 "$SUBSET_ROUNDS" "" ""

  run_for_seeds "full_grid_smoke" "3tier" "plain" 5000 1000:1500:2500 \
    "" "" "$SUBSET_ROUNDS" "" ""
  run_for_seeds "full_grid_smoke" "3tier" "pir-full" 5000 1000:1500:2500 \
    1 0.001 "$SUBSET_ROUNDS" 30 10
  run_for_seeds "full_grid_smoke" "3tier" "pir-subset" 5000 1000:1500:2500 \
    5 0.03 "$SUBSET_ROUNDS" 50 50

  MAX_REQUESTS="$old_max"
  RUNS="$old_runs"
  CHECKPOINT_INTERVAL="$old_checkpoint_interval"
  end_sweep "full_grid_smoke"
}

aggregate_csvs() {
  local raw_summary="$1"
  local agg_summary="$2"
  local raw_checkpoints="$3"
  local agg_checkpoints="$4"
  python3 - "$raw_summary" "$agg_summary" "$raw_checkpoints" "$agg_checkpoints" <<'PY'
import csv
import math
import sys
from collections import defaultdict
from pathlib import Path

summary_in, summary_out, checkpoints_in, checkpoints_out = sys.argv[1:]

def mean(values):
    return sum(values) / len(values) if values else 0.0

def stdev(values):
    if len(values) < 2:
        return 0.0
    m = mean(values)
    return math.sqrt(sum((v - m) ** 2 for v in values) / (len(values) - 1))

def aggregate(path_in, path_out, group_fields, metric_fields):
    with open(path_in, newline="") as f:
        rows = list(csv.DictReader(f))
    groups = defaultdict(list)
    for row in rows:
        groups[tuple(row.get(field, "") for field in group_fields)].append(row)
    with open(path_out, "w", newline="") as f:
        fieldnames = group_fields + ["runs"]
        for metric in metric_fields:
            fieldnames.extend([f"{metric}_mean", f"{metric}_std"])
        writer = csv.DictWriter(f, fieldnames=fieldnames)
        writer.writeheader()
        for key, group in sorted(groups.items()):
            out = {field: value for field, value in zip(group_fields, key)}
            out["runs"] = len({row.get("seed", row.get("run_id", "")) for row in group})
            for metric in metric_fields:
                values = [float(row[metric]) for row in group if row.get(metric, "") != ""]
                out[f"{metric}_mean"] = f"{mean(values):.6f}"
                out[f"{metric}_std"] = f"{stdev(values):.6f}"
            writer.writerow(out)

if Path(summary_in).exists():
    aggregate(
        summary_in,
        summary_out,
        [
            "experiment_id", "topology", "total_cache_size", "cache_split",
            "mode", "origin", "node", "epsilon", "miss_batch_fraction",
            "subset_rounds", "promotion_threshold", "promotion_batch_size",
        ],
        [
            "requests", "hits", "misses", "hit_rate_percent", "evictions",
            "resident_entries", "promotions_sent", "promotion_items",
            "eviction_spill_items", "miss_batches", "miss_batch_items",
            "total_modeled_bytes", "bytes_per_request", "sim_elapsed_ms",
        ],
    )
if Path(checkpoints_in).exists():
    aggregate(
        checkpoints_in,
        checkpoints_out,
        [
            "experiment_id", "topology", "total_cache_size", "cache_split",
            "mode", "origin", "epsilon", "miss_batch_fraction", "subset_rounds",
            "requests",
        ],
        ["aggregate_hits", "aggregate_misses", "aggregate_hit_rate_percent"],
    )
PY
}

case "$MODE" in
  __run-case)
    # Internal: one simulation (used by run_job_queue workers).
    shift
    MAX_REQUESTS="${12}"
    CHECKPOINT_INTERVAL="${13}"
    run_sim_case "${@:1:11}"
    ;;
  paper)      run_paper_sweep ;;
  full-grid)  run_full_grid_sweep ;;
  full-grid-smoke) run_full_grid_smoke ;;
  *)
    echo "usage: $0 {paper|full-grid|full-grid-smoke}" >&2
    exit 2
    ;;
esac
