#!/usr/bin/env bash
# Single entry point for the artifact. Run `./artifact.sh help` for usage.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CDN="$ROOT/CDN"
RUNS_DIR="${RUNS_DIR:-$CDN/results/runs}"
NETEM_DELAY_MS="${NETEM_DELAY_MS:-60}"   # paper: 60 ms, added once; set 0 to disable
export CMAKE_PREFIX_PATH="$ROOT/.local/seal${CMAKE_PREFIX_PATH:+:$CMAKE_PREFIX_PATH}"

usage() {
  cat <<'EOF'
Usage: ./artifact.sh <command> [args]

Setup and checks
  setup                 Build SEAL-For-OnionPIR, the Rust binaries and an OnionPIR check build
  test                  Unit tests (Rust crates + retrieval-script self-test)
  smoke                 Trace-simulator smoke run (6 configs x 1,000 requests) + retrieval dry run

Cache behavior (trace-driven simulator; Tables aggregate-hitrate, epsilon-hit-rate, Q4 appendix figure)
  hitrate paper         Configurations reported in the paper (88 simulations, seed 1)
  hitrate full-grid     Full parameter grid (564 simulations, seed 1)
                        RUNS="1 2 3 ..." adds seeds (tables then show mean ± std)
  tables [summary.csv]  Rebuild tables/figure + comparison with the paper
                        (default: newest CDN/results/runs/*/summary_mean_std.csv)

Retrieval cost (live cryptographic system; Tables cacheI-cost, cacheII-latency)
  retrieval quick       K=5000 only, 1 run per case
  retrieval paper       All cases, 10 runs per case
                        Both add a 60 ms tc/netem delay (sudo); NETEM_DELAY_MS=0 disables it.

Distant-origin baseline (Table baseline-http-retrieval; optional, needs remote relay hosts)
  baseline LABEL=URL... Fetch a 22.5KB object from relay servers (origin-baseline/README.md)

Environment: JOBS (parallel simulations, default nproc), RUNS (seed list), RUNS_DIR.
EOF
}

latest_summary() {
  ls -t "$RUNS_DIR"/*/summary_mean_std.csv 2>/dev/null | head -1
}

cmd_test() {
  (cd "$CDN" && cargo test --release --locked)
  (cd "$ROOT/frequency-estimation" && cargo test --release --locked)
  python3 "$CDN/scripts/run_retrieval_tables.py" --self-test
}

cmd_smoke() {
  RESULTS_DIR="$RUNS_DIR" RUNS=1 "$CDN/scripts/run_paper_experiments.sh" full-grid-smoke
  python3 "$CDN/scripts/run_retrieval_tables.py" --dry-run --output-dir "$CDN/results/retrieval_tables/dry_run"
}

cmd_hitrate() {
  local which="${1:-paper}"
  case "$which" in
    paper)     RESULTS_DIR="$RUNS_DIR" "$CDN/scripts/run_paper_experiments.sh" paper ;;
    full-grid) RESULTS_DIR="$RUNS_DIR" "$CDN/scripts/run_paper_experiments.sh" full-grid ;;
    *) usage; exit 2 ;;
  esac
  local sweep="paper"
  [[ "$which" == "full-grid" ]] && sweep="full_grid"
  python3 "$CDN/scripts/make_hitrate_tables.py" "$RUNS_DIR/$sweep/summary_mean_std.csv"
}

cmd_tables() {
  local summary="${1:-$(latest_summary)}"
  [[ -n "$summary" ]] || { echo "no summary_mean_std.csv found; run ./artifact.sh hitrate first" >&2; exit 1; }
  python3 "$CDN/scripts/make_hitrate_tables.py" "$summary"
}

cmd_retrieval() {
  local which="${1:-quick}"
  local args=()
  if [[ "$NETEM_DELAY_MS" != "0" ]]; then
    args+=(--netem-delay-ms "$NETEM_DELAY_MS")
  fi
  case "$which" in
    quick) args+=(--k 5000 --runs 1) ;;
    paper) ;;
    *) usage; exit 2 ;;
  esac
  python3 "$CDN/scripts/run_retrieval_tables.py" "${args[@]}"
}

case "${1:-help}" in
  setup)     "$ROOT/setup.sh" ;;
  test)      cmd_test ;;
  smoke)     cmd_smoke ;;
  hitrate)   shift; cmd_hitrate "$@" ;;
  tables)    shift; cmd_tables "$@" ;;
  retrieval) shift; cmd_retrieval "$@" ;;
  baseline)  shift; "$ROOT/origin-baseline/measure_origin_baseline.sh" "$@" ;;
  help|-h|--help) usage ;;
  *) usage; exit 2 ;;
esac
