#!/usr/bin/env bash
# Distant-origin baseline (paper Table baseline-http-retrieval).
#
# Fetches a fixed 22.5KB (23040-byte) object over HTTP from relay servers running
# relay_size_server.py, and reports the mean wall-clock retrieval time per relay.
#
# Usage:
#   origin-baseline/measure_origin_baseline.sh LABEL=http://HOST:PORT [LABEL=URL ...]
#   e.g. measure_origin_baseline.sh us-east=http://203.0.113.10:8080 \
#                                   us-lax=http://203.0.113.20:8080 \
#                                   ap-southeast=http://203.0.113.30:8080
# Environment: RUNS (default 10), OBJECT_BYTES (default 23040), OUT (CSV path).
set -euo pipefail

RUNS="${RUNS:-10}"
OBJECT_BYTES="${OBJECT_BYTES:-23040}"
OUT="${OUT:-origin_baseline_$(date +%Y%m%d_%H%M%S).csv}"

if (( $# == 0 )); then
  sed -n '2,13p' "$0"
  exit 2
fi

echo "label,url,run,time_total_s,time_connect_s,time_starttransfer_s,size_download" > "$OUT"
for spec in "$@"; do
  label="${spec%%=*}"
  base="${spec#*=}"
  url="${base%/}/${OBJECT_BYTES}"
  for run in $(seq 1 "$RUNS"); do
    line="$(curl -o /dev/null -s --fail \
      -w '%{time_total},%{time_connect},%{time_starttransfer},%{size_download}' "$url")"
    echo "${label},${url},${run},${line}" >> "$OUT"
  done
done

python3 - "$OUT" <<'PY'
import csv, statistics, sys
rows = list(csv.DictReader(open(sys.argv[1])))
print(f"{'Relay':<16}{'runs':>6}{'mean (ms)':>12}{'std (ms)':>10}")
for label in dict.fromkeys(r["label"] for r in rows):
    t = [float(r["time_total_s"]) * 1000 for r in rows if r["label"] == label]
    sd = statistics.stdev(t) if len(t) > 1 else 0.0
    print(f"{label:<16}{len(t):>6}{statistics.mean(t):>12.1f}{sd:>10.1f}")
print(f"\nraw measurements: {sys.argv[1]}")
PY
