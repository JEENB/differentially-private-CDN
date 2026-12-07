#!/usr/bin/env bash
#
# Orchestrates the CDN, origins, and the C++ OnionPIR client from one
# shell. Designed for local smoke-testing the three run modes (plain,
# pir-full, pir-subset) plus multi-tier topologies.
#
# Quick start:
#   ./scripts/run.sh rebuild                # rebuild Rust binaries into target/release/
#   ./scripts/run.sh rebuild-onion <conf>   # rebuild OnionPIR variants for a CDN config
#   ./scripts/run.sh rebuild-all <conf>     # rebuild Rust + matching OnionPIR variants
#   ./scripts/run.sh start pir-full         # start origins + CDN + OnionPIR sidecar
#   ./scripts/run.sh populate               # fill every tier's cache with disjoint id ranges
#   ./scripts/run.sh client-pir-full 3      # auto-resolves to the tier that has item "3"
#   ./scripts/run.sh client-pir-subset 3    # likewise, but issues a subset PIR query
#   ./scripts/run.sh stop
#
# Protocol notes:
#
# * `populate` assigns sequential item ids to each tier in topology
#   order: if edge has catalog_size=8, edge holds ids 1..8 and
#   regional holds ids 9..16 (and so on). It talks directly to each
#   tier's /internal/cdn-batch-update/<origin> endpoint with a
#   hand-built CdnPromotionBatch, bypassing the origin miss-batch
#   path so each tier caches a different item set.
#
# * `client-pir-full <id>` queries /pir/meta on each tier's port to
#   find which tier has the item resident, then invokes the C++
#   Onion-PIR-HTTP-Client with --tier <resolved>. If no tier has it,
#   it falls back to the encrypted-miss flow and then retries.
#
# * `client-pir-subset <id> [--rounds N] [--epsilon E]` does the same
#   tier resolution, then lets the C++ client draw the OUE subset
#   internally from the target id, epsilon, and server subset_rounds.

set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"   # config files use paths relative to CDN/
PID_DIR="${ROOT_DIR}/scripts/.pids"
LOG_DIR="${ROOT_DIR}/logs"
STATE_DIR="${ROOT_DIR}/scripts/.state"
CDN_BIN="${ROOT_DIR}/target/release/cdn_server"
ORIGIN_BIN="${ROOT_DIR}/target/release/origin_server"
USER_CLIENT="${ROOT_DIR}/target/release/user_client"

# OnionPIR C++ HTTP client variants directory. Each (catalog, item_size)
# pair has its own build; we pick the one that matches the tier's meta
# at query time.
ONION_ROOT="${ROOT_DIR}/../OnionPIRv2"
PIR_VARIANT_DIR="${ONION_ROOT}/build_variants"

mkdir -p "$PID_DIR" "$LOG_DIR" "$STATE_DIR"

###############################################################################
# Process lifecycle
###############################################################################

stop_all() {
    if [[ -d "$PID_DIR" ]]; then
        for pidfile in "$PID_DIR"/*.pid; do
            [[ -e "$pidfile" ]] || continue
            local pid
            pid=$(cat "$pidfile" 2>/dev/null || true)
            if [[ -n "$pid" ]] && kill -0 "$pid" 2>/dev/null; then
                kill "$pid" 2>/dev/null || true
            fi
            rm -f "$pidfile"
        done
    fi
    pkill -f "target/release/origin_server" 2>/dev/null || true
    pkill -f "target/release/cdn_server" 2>/dev/null || true
    pkill -f "Onion-PIR-Gateway" 2>/dev/null || true
    rm -f "$STATE_DIR/active_config" "$STATE_DIR/active_mode"
    sleep 0.5
}

spawn_named() {
    local name="$1"; shift
    local log="$LOG_DIR/${name}.log"
    : > "$log"
    nohup "$@" >>"$log" 2>&1 &
    local pid=$!
    echo "$pid" >"$PID_DIR/${name}.pid"
    echo "  started $name (pid=$pid, log=$log)"
}

wait_for_port() {
    local host="$1"; local port="$2"; local timeout="$3"; local label="$4"
    local deadline=$(( $(date +%s) + timeout ))
    while (( $(date +%s) < deadline )); do
        if command -v nc >/dev/null 2>&1; then
            if nc -z "$host" "$port" 2>/dev/null; then
                echo "  ${label}: ready on ${host}:${port}"
                return 0
            fi
        elif curl -sS -o /dev/null --max-time 1 "http://${host}:${port}/" >/dev/null 2>&1; then
            echo "  ${label}: ready on ${host}:${port}"
            return 0
        fi
        sleep 0.3
    done
    echo "  ${label}: ${host}:${port} never came up in ${timeout}s" >&2
    return 1
}

wait_for_meta() {
    local port="$1"; local origin="$2"; local timeout="$3"
    local waited=0
    while true; do
        local status
        status=$(curl -s -o /dev/null -w '%{http_code}' --max-time 2 \
            "http://127.0.0.1:${port}/pir/meta/${origin}" || echo 000)
        if [[ "$status" == "200" ]]; then
            echo "  PIR meta ready for origin '${origin}' on port ${port}"
            return 0
        fi
        sleep 0.5
        waited=$((waited + 1))
        if (( waited >= timeout * 2 )); then
            echo "  PIR meta for '${origin}' never returned 200 (last=${status})" >&2
            return 1
        fi
    done
}

cmd_rebuild() {
    # cargo on this box redirects CARGO_TARGET_DIR to /scratch, so a
    # vanilla cargo build leaves target/release/* stale. Unset the
    # override so output lands where the rest of the tooling expects.
    (cd "$ROOT_DIR" && env -u CARGO_TARGET_DIR cargo build --release)
    ls -la "$ROOT_DIR/target/release/cdn_server" \
           "$ROOT_DIR/target/release/origin_server" \
           "$ROOT_DIR/target/release/user_client"
}

onion_variant_specs_from_config() {
    local cfg="$1"
    python3 - "$cfg" <<'PY'
import configparser
import sys

cfg_path = sys.argv[1]
cp = configparser.ConfigParser()
cp.read(cfg_path)

origin_sections = [s for s in cp.sections() if s.startswith("origin")]
pir_origins = []
for sec in origin_sections:
    mode = cp.get(sec, "mode", fallback="plain").strip().lower()
    if mode in {"plain", ""}:
        continue
    if not cp.has_option(sec, "pir_item_size"):
        raise SystemExit(f"{sec} is PIR-enabled but has no pir_item_size")
    origin_cap = cp.getint(sec, "cache_capacity", fallback=0)
    item_size = cp.getint(sec, "pir_item_size")
    pir_origins.append((sec, origin_cap, item_size))

if not pir_origins:
    sys.exit(0)

node_sections = [s for s in cp.sections() if s.startswith("cdn_node.")]
specs = set()
if node_sections:
    for node_sec in node_sections:
        node_cap = cp.getint(node_sec, "cache_capacity")
        for _origin, origin_cap, item_size in pir_origins:
            catalog = node_cap if origin_cap <= 0 else min(node_cap, origin_cap)
            specs.add((catalog, item_size))
else:
    cdn_cap = cp.getint("cdn", "max_cache_entries", fallback=1024)
    for _origin, origin_cap, item_size in pir_origins:
        catalog = cdn_cap if origin_cap <= 0 else min(cdn_cap, origin_cap)
        specs.add((catalog, item_size))

for catalog, item_size in sorted(specs):
    print(f"{catalog} {item_size}")
PY
}

build_onion_variant() {
    local catalog="$1"
    local item_size="$2"
    local build_dir="${PIR_VARIANT_DIR}/entries_${catalog}_item_${item_size}"

    mkdir -p "$build_dir"
    echo "[rebuild-onion] configuring entries=${catalog} item_size=${item_size}"
    cmake -S "$ONION_ROOT" -B "$build_dir" \
        -DUSE_HEXL=OFF \
        -DONION_PIR_NUM_ENTRIES="$catalog" \
        -DONION_PIR_ENTRY_SIZE="$item_size"
    echo "[rebuild-onion] building entries=${catalog} item_size=${item_size}"
    cmake --build "$build_dir" \
        --target Onion-PIR-Gateway Onion-PIR-HTTP-Client \
        --parallel
    alias_onion_variant_by_effective_shape "$build_dir" "$catalog" "$item_size"
}

client_effective_shape() {
    local client="$1"
    "$client" --print-params 2>/dev/null | awk -F= '
        $1 == "catalog_size" { catalog = $2 }
        $1 == "item_size" { item = $2 }
        END {
            if (catalog != "" && item != "") {
                print catalog, item
            }
        }
    '
}

alias_onion_variant_by_effective_shape() {
    local build_dir="$1"
    local requested_catalog="$2"
    local requested_item_size="$3"
    local client="${build_dir}/Onion-PIR-HTTP-Client"
    [[ -x "$client" ]] || return 0

    local effective_catalog effective_item_size
    read -r effective_catalog effective_item_size < <(client_effective_shape "$client")
    [[ -n "${effective_catalog:-}" && -n "${effective_item_size:-}" ]] || return 0
    [[ "$effective_item_size" == "$requested_item_size" ]] || return 0
    [[ "$effective_catalog" == "$requested_catalog" ]] && return 0

    local alias_dir="${PIR_VARIANT_DIR}/entries_${effective_catalog}_item_${effective_item_size}"
    if [[ ! -e "$alias_dir" ]]; then
        ln -s "$build_dir" "$alias_dir"
        echo "[rebuild-onion] aliased padded shape entries=${effective_catalog} item_size=${effective_item_size} -> entries=${requested_catalog}"
    fi
}

cmd_rebuild_onion() {
    local cfg="${1:-}"
    if [[ -z "$cfg" ]]; then
        cfg=$(active_config)
    fi
    if [[ -z "$cfg" ]]; then
        cfg="$ROOT_DIR/configs/cdn.conf"
    fi
    if [[ ! -f "$cfg" ]]; then
        echo "config not found: $cfg" >&2
        exit 2
    fi

    local specs
    specs=$(onion_variant_specs_from_config "$cfg")
    if [[ -z "$specs" ]]; then
        echo "[rebuild-onion] no PIR-enabled origins found in $cfg"
        return 0
    fi

    echo "[rebuild-onion] config: $cfg"
    while read -r catalog item_size; do
        [[ -z "$catalog" ]] && continue
        build_onion_variant "$catalog" "$item_size"
    done <<< "$specs"
    echo "[rebuild-onion] done"
}

cmd_rebuild_all() {
    local cfg="${1:-}"
    cmd_rebuild
    cmd_rebuild_onion "$cfg"
}

assert_binaries() {
    for b in "$CDN_BIN" "$ORIGIN_BIN" "$USER_CLIENT"; do
        if [[ ! -x "$b" ]]; then
            echo "missing binary: $b" >&2
            echo "Run './scripts/run.sh rebuild' first." >&2
            exit 1
        fi
    done
}

###############################################################################
# Tier discovery
###############################################################################

# Emit "node_name port" pairs for every tier in the config, in the
# order we want to populate them (entry tier first). For single-tier
# configs the only row is "cdn <listen_port>".
list_tiers_from_config() {
    local cfg="$1"
    python3 - "$cfg" <<'PY'
import configparser, sys
cfg_path = sys.argv[1]
cp = configparser.ConfigParser()
cp.read(cfg_path)
nodes = [s[len("cdn_node."):] for s in cp.sections() if s.startswith("cdn_node.")]
if not nodes:
    # single-tier
    if cp.has_section("cdn"):
        print(f"cdn {cp.getint('cdn', 'listen_port')}")
    sys.exit(0)
# Multi-tier: order starting from the entry node (the one no one
# lists as upstream) walking DOWN the chain.
upstream_of = {n: cp.get(f"cdn_node.{n}", "upstream_cdn", fallback=None) for n in nodes}
referenced = {v for v in upstream_of.values() if v}
entries = [n for n in nodes if n not in referenced]
if len(entries) != 1:
    # Bail out with a flat list; users can populate any order.
    for n in nodes:
        print(f"{n} {cp.getint(f'cdn_node.{n}', 'listen_port')}")
    sys.exit(0)
order = []
current = entries[0]
seen = set()
while current and current not in seen:
    seen.add(current)
    order.append(current)
    current = upstream_of.get(current)
for n in order:
    print(f"{n} {cp.getint(f'cdn_node.{n}', 'listen_port')}")
PY
}

# Emit "tier_name port catalog_size item_size" for each tier that
# currently has a live PIR meta endpoint.
list_tier_meta() {
    local cfg="$1"
    local origin="${2:-origin1}"
    while read -r tier port; do
        local meta
        meta=$(curl -s --max-time 2 "http://127.0.0.1:${port}/pir/meta/${origin}" || true)
        if [[ -z "$meta" ]]; then continue; fi
        local catalog item_size
        catalog=$(echo "$meta" | grep -oE '"catalog_size":[0-9]+' | grep -oE '[0-9]+' || true)
        item_size=$(echo "$meta" | grep -oE '"item_size":[0-9]+' | grep -oE '[0-9]+' || true)
        if [[ -z "$catalog" || -z "$item_size" ]]; then continue; fi
        echo "$tier $port $catalog $item_size"
    done < <(list_tiers_from_config "$cfg")
}

pick_pir_client_for_catalog() {
    local catalog="$1"
    local item_size="$2"
    local variant="${PIR_VARIANT_DIR}/entries_${catalog}_item_${item_size}/Onion-PIR-HTTP-Client"
    if [[ -x "$variant" ]]; then
        echo "$variant"
        return 0
    fi

    local candidate effective_catalog effective_item_size
    for candidate in "$PIR_VARIANT_DIR"/entries_*_item_"$item_size"/Onion-PIR-HTTP-Client; do
        [[ -x "$candidate" ]] || continue
        read -r effective_catalog effective_item_size < <(client_effective_shape "$candidate")
        if [[ "$effective_catalog" == "$catalog" && "$effective_item_size" == "$item_size" ]]; then
            echo "$candidate"
            return 0
        fi
    done

    echo "error: missing PIR client variant: $variant" >&2
    echo "       available:" >&2
    ls "$PIR_VARIANT_DIR" 2>&1 | sed 's/^/         /' >&2
    return 1
}

# Origin's (host, port) from the active config. We always use origin1
# for PIR work. Reads from the config file so we don't hard-code.
origin_host_port() {
    local cfg="$1"
    local origin="${2:-origin1}"
    python3 - "$cfg" "$origin" <<'PY'
import configparser, sys
cp = configparser.ConfigParser()
cp.read(sys.argv[1])
s = f"[{sys.argv[2]}]"
# configparser strips the brackets.
sec = sys.argv[2]
host = cp.get(sec, "host", fallback="127.0.0.1")
port = cp.getint(sec, "port")
print(f"{host} {port}")
PY
}

active_config() {
    cat "$STATE_DIR/active_config" 2>/dev/null || echo ""
}

record_active() {
    local cfg="$1"; local mode="$2"
    echo "$cfg" > "$STATE_DIR/active_config"
    echo "$mode" > "$STATE_DIR/active_mode"
}

###############################################################################
# start scenarios
###############################################################################

cmd_start_plain() {
    stop_all
    assert_binaries
    spawn_named origin1 "$ORIGIN_BIN" "$ROOT_DIR/configs/origin1_plain.conf"
    wait_for_port 127.0.0.1 50001 5 "origin1"
    spawn_named cdn "$CDN_BIN" "$ROOT_DIR/configs/cdn_single_plain.conf"
    wait_for_port 127.0.0.1 50003 30 "cdn"
    record_active "$ROOT_DIR/configs/cdn_single_plain.conf" "single-plain"
    echo "Single-tier plain mode up. Try: ./scripts/run.sh client-plain 3"
}

cmd_start_pir_full() {
    stop_all
    assert_binaries
    spawn_named origin1 "$ORIGIN_BIN" "$ROOT_DIR/configs/origin1_single_pir.conf"
    wait_for_port 127.0.0.1 50001 5 "origin1"
    spawn_named cdn "$CDN_BIN" "$ROOT_DIR/configs/cdn_single_pir_full.conf"
    wait_for_port 127.0.0.1 50003 30 "cdn"
    wait_for_meta 50003 origin1 60
    record_active "$ROOT_DIR/configs/cdn_single_pir_full.conf" "single-pir-full"
    echo "Single-tier PIR-Full mode up. Try: ./scripts/run.sh populate && ./scripts/run.sh client-pir-full 3"
}

cmd_start_pir_subset() {
    stop_all
    assert_binaries
    spawn_named origin1 "$ORIGIN_BIN" "$ROOT_DIR/configs/origin1_single_pir.conf"
    wait_for_port 127.0.0.1 50001 5 "origin1"
    spawn_named cdn "$CDN_BIN" "$ROOT_DIR/configs/cdn_single_pir_subset.conf"
    wait_for_port 127.0.0.1 50003 30 "cdn"
    wait_for_meta 50003 origin1 60
    record_active "$ROOT_DIR/configs/cdn_single_pir_subset.conf" "single-pir-subset"
    echo "Single-tier PIR-Subset mode up. Try: ./scripts/run.sh populate && ./scripts/run.sh client-pir-subset 3 --rounds 4"
}

cmd_start_multi_2tier() {
    stop_all
    assert_binaries
    spawn_named origin1 "$ORIGIN_BIN" "$ROOT_DIR/configs/origin1_2tier_pir.conf"
    wait_for_port 127.0.0.1 50001 5 "origin1"

    # The CDN auto-builds its OnionPIR sidecar for each tier's (catalog,
    # item_size) on first startup; a fresh variant can take 30-60 s to
    # configure and compile, so give each tier a generous timeout.
    spawn_named cdn-regional "$CDN_BIN" \
        "$ROOT_DIR/configs/cdn_2tier_pir_full.conf" --cdn-node regional
    wait_for_port 127.0.0.1 50004 180 "cdn-regional"
    spawn_named cdn-edge "$CDN_BIN" \
        "$ROOT_DIR/configs/cdn_2tier_pir_full.conf" --cdn-node edge
    wait_for_port 127.0.0.1 50003 180 "cdn-edge"
    wait_for_meta 50004 origin1 60
    wait_for_meta 50003 origin1 60
    record_active "$ROOT_DIR/configs/cdn_2tier_pir_full.conf" "2tier-pir-full"
    echo "2-tier PIR-Full mode up. Try: ./scripts/run.sh populate && ./scripts/run.sh client-pir-full 3"
}

cmd_start_multi_2tier_subset() {
    stop_all
    assert_binaries
    spawn_named origin1 "$ORIGIN_BIN" "$ROOT_DIR/configs/origin1_2tier_pir.conf"
    wait_for_port 127.0.0.1 50001 5 "origin1"

    spawn_named cdn-regional "$CDN_BIN" \
        "$ROOT_DIR/configs/cdn_2tier_pir_subset.conf" --cdn-node regional
    wait_for_port 127.0.0.1 50004 180 "cdn-regional"
    spawn_named cdn-edge "$CDN_BIN" \
        "$ROOT_DIR/configs/cdn_2tier_pir_subset.conf" --cdn-node edge
    wait_for_port 127.0.0.1 50003 180 "cdn-edge"
    wait_for_meta 50004 origin1 60
    wait_for_meta 50003 origin1 60
    record_active "$ROOT_DIR/configs/cdn_2tier_pir_subset.conf" "2tier-pir-subset"
    echo "2-tier PIR-Subset mode up. Try: ./scripts/run.sh populate && ./scripts/run.sh client-pir-subset 3 --rounds 4"
}

cmd_start_multi_3tier() {
    stop_all
    assert_binaries
    spawn_named origin1 "$ORIGIN_BIN" "$ROOT_DIR/configs/origin1_3tier_pir.conf"
    wait_for_port 127.0.0.1 50001 5 "origin1"

    # The CDN auto-builds its OnionPIR sidecar for each tier's (catalog,
    # item_size) on first startup; a fresh variant can take 30-60 s to
    # configure and compile, so give each tier a generous timeout.
    spawn_named cdn-parent "$CDN_BIN" \
        "$ROOT_DIR/configs/cdn_3tier_pir_full.conf" --cdn-node parent
    wait_for_port 127.0.0.1 50005 180 "cdn-parent"
    spawn_named cdn-regional "$CDN_BIN" \
        "$ROOT_DIR/configs/cdn_3tier_pir_full.conf" --cdn-node regional
    wait_for_port 127.0.0.1 50004 180 "cdn-regional"
    spawn_named cdn-edge "$CDN_BIN" \
        "$ROOT_DIR/configs/cdn_3tier_pir_full.conf" --cdn-node edge
    wait_for_port 127.0.0.1 50003 180 "cdn-edge"
    wait_for_meta 50005 origin1 60
    wait_for_meta 50004 origin1 60
    wait_for_meta 50003 origin1 60
    record_active "$ROOT_DIR/configs/cdn_3tier_pir_full.conf" "3tier-pir-full"
    echo "3-tier PIR-Full mode up. Try: ./scripts/run.sh populate && ./scripts/run.sh client-pir-full 3"
}

cmd_start_multi_3tier_subset() {
    stop_all
    assert_binaries
    spawn_named origin1 "$ORIGIN_BIN" "$ROOT_DIR/configs/origin1_3tier_pir.conf"
    wait_for_port 127.0.0.1 50001 5 "origin1"

    spawn_named cdn-parent "$CDN_BIN" \
        "$ROOT_DIR/configs/cdn_3tier_pir_subset.conf" --cdn-node parent
    wait_for_port 127.0.0.1 50005 180 "cdn-parent"
    spawn_named cdn-regional "$CDN_BIN" \
        "$ROOT_DIR/configs/cdn_3tier_pir_subset.conf" --cdn-node regional
    wait_for_port 127.0.0.1 50004 180 "cdn-regional"
    spawn_named cdn-edge "$CDN_BIN" \
        "$ROOT_DIR/configs/cdn_3tier_pir_subset.conf" --cdn-node edge
    wait_for_port 127.0.0.1 50003 180 "cdn-edge"
    wait_for_meta 50005 origin1 60
    wait_for_meta 50004 origin1 60
    wait_for_meta 50003 origin1 60
    record_active "$ROOT_DIR/configs/cdn_3tier_pir_subset.conf" "3tier-pir-subset"
    echo "3-tier PIR-Subset mode up. Try: ./scripts/run.sh populate && ./scripts/run.sh client-pir-subset 3 --rounds 4"
}

cmd_start_multi_3tier_plain() {
    stop_all
    assert_binaries
    spawn_named origin1 "$ORIGIN_BIN" "$ROOT_DIR/configs/origin1_plain.conf"
    wait_for_port 127.0.0.1 50001 5 "origin1"

    spawn_named cdn-parent "$CDN_BIN" \
        "$ROOT_DIR/configs/cdn_3tier_plain.conf" --cdn-node parent
    wait_for_port 127.0.0.1 50005 180 "cdn-parent"
    spawn_named cdn-regional "$CDN_BIN" \
        "$ROOT_DIR/configs/cdn_3tier_plain.conf" --cdn-node regional
    wait_for_port 127.0.0.1 50004 180 "cdn-regional"
    spawn_named cdn-edge "$CDN_BIN" \
        "$ROOT_DIR/configs/cdn_3tier_plain.conf" --cdn-node edge
    wait_for_port 127.0.0.1 50003 180 "cdn-edge"
    record_active "$ROOT_DIR/configs/cdn_3tier_plain.conf" "3tier-plain"
    echo "3-tier plain mode up. Try: ./scripts/run.sh client-plain 3"
}


cmd_start_multi_2tier_plain() {
    stop_all
    assert_binaries
    spawn_named origin1 "$ORIGIN_BIN" "$ROOT_DIR/configs/origin1_plain.conf"
    wait_for_port 127.0.0.1 50001 5 "origin1"
    spawn_named cdn-regional "$CDN_BIN" \
        "$ROOT_DIR/configs/cdn_2tier_plain.conf" --cdn-node regional
    wait_for_port 127.0.0.1 50004 180 "cdn-regional"
    spawn_named cdn-edge "$CDN_BIN" \
        "$ROOT_DIR/configs/cdn_2tier_plain.conf" --cdn-node edge
    wait_for_port 127.0.0.1 50003 180 "cdn-edge"
    record_active "$ROOT_DIR/configs/cdn_2tier_plain.conf" "2tier-plain"
    echo "2-tier plain mode up. Try: ./scripts/run.sh client-plain 3"
}


cmd_status() {
    local any=0
    for pidfile in "$PID_DIR"/*.pid; do
        [[ -e "$pidfile" ]] || continue
        any=1
        local name pid state
        name=$(basename "$pidfile" .pid)
        pid=$(cat "$pidfile")
        if kill -0 "$pid" 2>/dev/null; then state="running"; else state="dead (pid $pid)"; fi
        echo "  $name: $state"
    done
    if (( any == 0 )); then
        echo "  (no daemons tracked by scripts/.pids/)"
    fi
    echo
    echo "  PIR gateway procs:"
    pgrep -af "Onion-PIR-Gateway" | sed 's/^/    /' || echo "    (none)"
    echo
    echo "  Active config: $(active_config)"
    echo "  Active mode:   $(cat "$STATE_DIR/active_mode" 2>/dev/null || echo '(none)')"
}

###############################################################################
# populate: fill each tier's cache with disjoint contiguous item ids
###############################################################################

cmd_populate() {
    local cfg
    cfg=$(active_config)
    if [[ -z "$cfg" ]]; then
        echo "no active CDN; run './scripts/run.sh start <scenario>' first" >&2
        exit 2
    fi

    # Only makes sense for PIR-enabled configs. Plain mode has no
    # pir_state to push a promotion batch into; the /internal/
    # cdn-batch-update endpoint would fail the DPLFU-vs-LRU check.
    # Detect by probing meta on any tier's port.
    local mode
    mode=$(cat "$STATE_DIR/active_mode" 2>/dev/null || echo "")
    local origin="origin1"
    if [[ "$mode" == *"plain" ]]; then
        # Plain mode fills through normal GET requests; there is no PIR
        # metadata endpoint or sidecar catalog to preload.
        echo "plain mode doesn't use PIR-resident caches; issue client-plain calls instead." >&2
        return 0
    fi

    # Resolve origin host/port for fetching raw items.
    read -r origin_host origin_port < <(origin_host_port "$cfg" "$origin")

    # Each tier gets a disjoint id range. Start the first tier's range
    # at 1 (matches human expectation; origin serves ids 0..num_items-1
    # so id 1 = second item, which is fine — we stay well below num_items).
    local next_start=1
    local tiers
    tiers=$(list_tier_meta "$cfg" "$origin")
    if [[ -z "$tiers" ]]; then
        echo "no tier exposes /pir/meta/${origin} yet; wait for startup, then re-run." >&2
        return 2
    fi

    while read -r tier port catalog item_size; do
        [[ -z "$tier" ]] && continue
        local range_start=$next_start
        local range_end=$(( next_start + catalog - 1 ))
        echo "[populate] tier '${tier}' on port ${port}: ids ${range_start}..${range_end} (catalog=${catalog}, item_size=${item_size})"
        populate_one_tier \
            "$tier" "$port" "$origin" "$catalog" "$item_size" \
            "$origin_host" "$origin_port" \
            "$range_start" "$range_end"
        next_start=$(( range_end + 1 ))
    done <<< "$tiers"

    echo "[populate] done. ./run.sh meta [options] on each tier will now list the items it holds. ./scripts/run.sh client-pir-full/subset 3 "
}

# Fetch `count` items from the origin and push them into `tier` via
# /internal/cdn-batch-update/<origin>. Uses a hand-rolled
# CdnPromotionBatch (see cdn::wire) so we don't depend on routing,
# promotion tracking, or the origin miss-batch flow.
populate_one_tier() {
    local tier="$1"; local tier_port="$2"; local origin="$3"
    local catalog="$4"; local item_size="$5"
    local origin_host="$6"; local origin_port="$7"
    local start_id="$8"; local end_id="$9"

    python3 - \
        "$tier" "$tier_port" "$origin" "$catalog" "$item_size" \
        "$origin_host" "$origin_port" "$start_id" "$end_id" <<'PY'
import socket, struct, sys, time

(tier_name, tier_port, origin, catalog, item_size,
 origin_host, origin_port, start_id, end_id) = sys.argv[1:]
tier_port   = int(tier_port)
catalog     = int(catalog)
item_size   = int(item_size)
origin_port = int(origin_port)
start_id    = int(start_id)
end_id      = int(end_id)

def http_get_item(origin_host, origin_port, item_id):
    """Fetch /item/<id> directly from the origin and return the raw body."""
    with socket.create_connection((origin_host, origin_port), timeout=10) as s:
        req = (f"GET /item/{item_id} HTTP/1.1\r\n"
               f"Host: {origin_host}:{origin_port}\r\n"
               f"Connection: close\r\n\r\n").encode()
        s.sendall(req)
        buf = bytearray()
        while True:
            chunk = s.recv(65536)
            if not chunk:
                break
            buf.extend(chunk)
    header_end = buf.index(b"\r\n\r\n") + 4
    head = buf[:header_end].decode("latin-1")
    status_line = head.split("\r\n", 1)[0]
    if " 200 " not in status_line and not status_line.endswith(" 200"):
        raise RuntimeError(f"origin returned non-200 for /item/{item_id}: {status_line}")
    # We read to close, so the remainder is the body.
    return bytes(buf[header_end:])

def encode_promotion_batch(batch_id, origin, source_node, target_node, items):
    """Big-endian framing matching cdn::wire::encode_cdn_promotion_batch."""
    def wstr(s):
        b = s.encode()
        return struct.pack(">I", len(b)) + b
    out = bytearray()
    out += struct.pack(">Q", batch_id)
    out += wstr(origin)
    out += wstr(source_node)
    out += wstr(target_node)
    out += struct.pack(">I", len(items))
    for key, value in items:
        out += wstr(key)
        out += struct.pack(">I", len(value)) + value
    return bytes(out)

def post_batch(tier_host, tier_port, origin, body):
    path = f"/internal/cdn-batch-update/{origin}"
    head = (f"POST {path} HTTP/1.1\r\n"
            f"Host: {tier_host}:{tier_port}\r\n"
            f"Content-Type: application/octet-stream\r\n"
            f"Content-Length: {len(body)}\r\n"
            f"Connection: close\r\n\r\n").encode()
    with socket.create_connection((tier_host, tier_port), timeout=30) as s:
        s.sendall(head + body)
        buf = bytearray()
        while True:
            chunk = s.recv(65536)
            if not chunk:
                break
            buf.extend(chunk)
    header_end = buf.index(b"\r\n\r\n") + 4
    head = buf[:header_end].decode("latin-1")
    status_line = head.split("\r\n", 1)[0]
    body = buf[header_end:].decode("latin-1", errors="replace")
    return status_line, body

# Fetch items from the origin. For large catalogs this is where the
# wall-clock time goes; each item is item_size bytes (~23 kB default).
items = []
for item_id in range(start_id, end_id + 1):
    payload = http_get_item(origin_host, origin_port, str(item_id))
    # Sanity-check: make sure the payload length matches the tier's
    # declared item_size so the PIR sidecar will accept it.
    if len(payload) != item_size:
        raise RuntimeError(
            f"origin /item/{item_id} returned {len(payload)} bytes, "
            f"but tier '{tier_name}' expects item_size={item_size}")
    items.append((str(item_id), payload))

batch_id = int(time.time() * 1000) & ((1 << 63) - 1)
body = encode_promotion_batch(
    batch_id=batch_id,
    origin=origin,
    source_node="preload",
    target_node=tier_name,
    items=items,
)
status, resp_body = post_batch("127.0.0.1", tier_port, origin, body)
if "200" not in status:
    sys.exit(f"[populate] tier '{tier_name}' rejected batch: {status}\n{resp_body}")
print(f"  pushed {len(items)} items to tier '{tier_name}' (batch_id={batch_id}): {status}")
PY
}

###############################################################################
# tier resolution helpers for smart client commands
###############################################################################

# Print the first tier (in topology order) whose /pir/meta/<origin>
# lists the requested item id. Output line: "tier port catalog item_size".
# Prints nothing if the item is not resident in any tier.
resolve_tier_for_item() {
    local cfg="$1"
    local origin="$2"
    local item="$3"
    python3 - "$cfg" "$origin" "$item" <<'PY'
import configparser, json, re, socket, sys, urllib.request

cfg_path, origin, item = sys.argv[1:]
cp = configparser.ConfigParser()
cp.read(cfg_path)

nodes = [s[len("cdn_node."):] for s in cp.sections() if s.startswith("cdn_node.")]
if not nodes:
    tiers = [("cdn", cp.getint("cdn", "listen_port"))]
else:
    upstream_of = {n: cp.get(f"cdn_node.{n}", "upstream_cdn", fallback=None) for n in nodes}
    referenced = {v for v in upstream_of.values() if v}
    entries = [n for n in nodes if n not in referenced]
    order = []
    if len(entries) == 1:
        current = entries[0]
        seen = set()
        while current and current not in seen:
            seen.add(current)
            order.append(current)
            current = upstream_of.get(current)
    else:
        order = nodes
    tiers = [(n, cp.getint(f"cdn_node.{n}", "listen_port")) for n in order]

for tier, port in tiers:
    try:
        req = urllib.request.Request(f"http://127.0.0.1:{port}/pir/meta/{origin}")
        with urllib.request.urlopen(req, timeout=2) as r:
            body = r.read().decode()
    except Exception:
        continue
    try:
        meta = json.loads(body)
    except Exception:
        continue
    idx = meta.get("item_to_pir_index", {}).get(str(item))
    if idx is not None:
        print(f"{tier} {port} {meta['catalog_size']} {meta['item_size']}")
        sys.exit(0)
# No tier has it.
sys.exit(3)
PY
}

entry_port() {
    # The port clients talk to (entry tier). For single-tier it's the
    # only CDN. For multi-tier it's the unique node with no upstream
    # reference (populated at start-time).
    local cfg="$1"
    python3 - "$cfg" <<'PY'
import configparser, sys
cp = configparser.ConfigParser()
cp.read(sys.argv[1])
nodes = [s[len("cdn_node."):] for s in cp.sections() if s.startswith("cdn_node.")]
if not nodes:
    print(cp.getint("cdn", "listen_port"))
    sys.exit(0)
upstream_of = {n: cp.get(f"cdn_node.{n}", "upstream_cdn", fallback=None) for n in nodes}
referenced = {v for v in upstream_of.values() if v}
entries = [n for n in nodes if n not in referenced]
if len(entries) != 1:
    # Fall back to the first node's port.
    print(cp.getint(f"cdn_node.{nodes[0]}", "listen_port"))
    sys.exit(0)
print(cp.getint(f"cdn_node.{entries[0]}", "listen_port"))
PY
}

###############################################################################
# client commands
###############################################################################

cmd_client_plain() {
    local id="${1:-42}"
    local origin="${2:-origin1}"
    local cfg; cfg=$(active_config)
    local port=50003
    if [[ -n "$cfg" ]]; then
        port=$(entry_port "$cfg")
    fi
    "$USER_CLIENT" 127.0.0.1 "$port" "/${origin}/item/${id}"
}

cmd_client_miss() {
    local id="${1:-42}"
    "$USER_CLIENT" 127.0.0.1 50003 \
        --mode encrypted-request --origin origin1 --item-id "$id"
}

cmd_client_pir_full() {
    local item="${1:-}"
    [[ -z "$item" ]] && { echo "usage: $0 client-pir-full <item_id> [--no-report]" >&2; exit 2; }
    shift
    local cfg; cfg=$(active_config)
    [[ -z "$cfg" ]] && { echo "no active CDN; start one first" >&2; exit 2; }

    local origin="origin1"
    local port; port=$(entry_port "$cfg")
    local resolved
    resolved=$(resolve_tier_for_item "$cfg" "$origin" "$item" || true)

    if [[ -z "$resolved" ]]; then
        echo "[client-pir-full] item '$item' not resident in any tier; running encrypted-miss instead"
        cmd_client_miss "$item"
        echo "[client-pir-full] miss complete."
        resolved=$(resolve_tier_for_item "$cfg" "$origin" "$item" || true)
        if [[ -z "$resolved" ]]; then
            echo "[client-pir-full] still not resident after miss (need more misses to fill the batch_size threshold?); exiting" >&2
            return 1
        fi
        return 1
    fi
    read -r tier tier_port catalog item_size <<< "$resolved"
    echo "[client-pir-full] item '$item' found in tier '${tier}' (port ${tier_port}, catalog ${catalog})"

    local pir_client
    pir_client=$(pick_pir_client_for_catalog "$catalog" "$item_size")

    local extra_args=()
    if [[ "$tier" != "cdn" ]]; then
        extra_args+=(--tier "$tier")
    fi
    extra_args+=(--metrics)
    # extra_args+=(--report-epsilon 0.1)
    # Pass through any extra flags (--no-report, --report-epsilon, etc.)
    "$pir_client" 127.0.0.1 "$port" "$origin" full "$item" "${extra_args[@]}" "$@"
}

cmd_client_pir_subset() {
    local item=""
    local rounds=""
    local epsilon=""
    local positional=()
    while (( $# > 0 )); do
        case "$1" in
            --rounds)  rounds="$2"; shift 2;;
            --epsilon) epsilon="$2"; shift 2;;
            -h|--help)
                cat <<USAGE
usage: $0 client-pir-subset <item_id> [--rounds N] [--epsilon E]

Resolves which tier holds <item_id>, then lets the C++ client generate the
OUE subset internally from the target PIR index, epsilon, and the tier's
configured subset_rounds.

  --rounds   Assert the tier's subset_rounds equals this value.
             (The server decides the effective rounds at startup;
              this flag only catches client/server mismatches.)
  --epsilon  Override the client's report epsilon (default 5.0).
USAGE
                return 0;;
            --*) echo "unknown flag: $1" >&2; exit 2;;
            *) positional+=("$1"); shift;;
        esac
    done
    if (( ${#positional[@]} >= 1 )); then item="${positional[0]}"; fi
    [[ -z "$item" ]] && { echo "usage: $0 client-pir-subset <item_id> [--rounds N] [--epsilon E]" >&2; exit 2; }

    local cfg; cfg=$(active_config)
    [[ -z "$cfg" ]] && { echo "no active CDN; start one first" >&2; exit 2; }

    local origin="origin1"
    local port; port=$(entry_port "$cfg")

    local resolved
    resolved=$(resolve_tier_for_item "$cfg" "$origin" "$item" || true)
    if [[ -z "$resolved" ]]; then
        echo "[client-pir-subset] item '$item' not resident in any tier; running encrypted-miss then retrying"
        cmd_client_miss "$item"
        resolved=$(resolve_tier_for_item "$cfg" "$origin" "$item" || true)
        if [[ -z "$resolved" ]]; then
            echo "[client-pir-subset] still not resident after miss; exiting" >&2
            return 1
        fi
    fi
    read -r tier tier_port catalog item_size <<< "$resolved"
    echo "[client-pir-subset] item '$item' found in tier '${tier}' (port ${tier_port}, catalog ${catalog})"

    # Fetch the tier's meta so we can (a) get its item_to_pir_index
    # for the target, (b) read subset_rounds, (c) cross-check --rounds.
    local meta
    meta=$(curl -s --max-time 2 "http://127.0.0.1:${tier_port}/pir/meta/${origin}")
    local server_rounds target_pir_idx
    server_rounds=$(echo "$meta" | grep -oE '"subset_rounds":[0-9]+' | grep -oE '[0-9]+')
    target_pir_idx=$(python3 - "$meta" "$item" <<'PY'
import json, sys
meta = json.loads(sys.argv[1])
print(meta["item_to_pir_index"][sys.argv[2]])
PY
)

    if [[ -n "$rounds" && "$rounds" != "$server_rounds" ]]; then
        cat >&2 <<EOM
[client-pir-subset] WARNING: --rounds ${rounds} does not match the tier's
    configured subset_rounds=${server_rounds}. The server's OUE debiasing
    uses its own compounded (p, q); if they disagree, estimates will be
    biased. Either restart the CDN with pir_subset_rounds=${rounds} in its
    config, or drop --rounds.
EOM
    fi

    echo "[client-pir-subset] target pir_index=${target_pir_idx}; C++ client will generate the OUE subset"

    local pir_client
    pir_client=$(pick_pir_client_for_catalog "$catalog" "$item_size")
    local extra_args=(--metrics)
    if [[ "$tier" != "cdn" ]]; then
        extra_args+=(--tier "$tier")
    fi
    if [[ -n "$epsilon" ]]; then
        extra_args+=(--report-epsilon "$epsilon")
    fi

    "$pir_client" 127.0.0.1 "$port" "$origin" subset "$item" "${extra_args[@]}"
}

cmd_stats() {
    local origin="${1:-origin1}"
    local cfg; cfg=$(active_config)
    if [[ -z "$cfg" ]]; then
        curl -s "http://127.0.0.1:50003/internal/stats/${origin}" | python3 -m json.tool
        return 0
    fi
    # Print stats for every tier so multi-tier experiments can see
    # how much of each cache is resident.
    while read -r tier port; do
        echo "--- tier ${tier} (port ${port}) ---"
        curl -s "http://127.0.0.1:${port}/internal/stats/${origin}" | python3 -m json.tool || true
    done < <(list_tiers_from_config "$cfg")
}

cmd_meta() {
    local origin="${1:-origin1}"
    local cfg; cfg=$(active_config)
    if [[ -z "$cfg" ]]; then
        curl -s "http://127.0.0.1:50003/pir/meta/${origin}" | python3 -m json.tool
        return 0
    fi
    while read -r tier port; do
        echo "--- tier ${tier} (port ${port}) ---"
        curl -s "http://127.0.0.1:${port}/pir/meta/${origin}" | python3 -m json.tool || true
    done < <(list_tiers_from_config "$cfg")
}

case "${1:-}" in
    start)
        case "${2:-}" in
            plain)        cmd_start_plain ;;
            pir-full)     cmd_start_pir_full ;;
            pir-subset)   cmd_start_pir_subset ;;
            single-plain)       cmd_start_plain ;;
            single-pir-full)    cmd_start_pir_full ;;
            single-pir-subset)  cmd_start_pir_subset ;;
            multi-2tier-pir-full)  cmd_start_multi_2tier ;;
            multi-2tier-pir-subset)  cmd_start_multi_2tier_subset ;;
            multi-2tier)  cmd_start_multi_2tier ;;
            multi-2tier-plain)  cmd_start_multi_2tier_plain ;;
            multi-3tier-pir-full)  cmd_start_multi_3tier ;;
            multi-3tier-pir-subset)  cmd_start_multi_3tier_subset ;;
            multi-3tier)  cmd_start_multi_3tier ;;
            multi-3tier-plain)  cmd_start_multi_3tier_plain ;;

            *) echo "usage: $0 start {single-plain|single-pir-full|single-pir-subset|multi-2tier-plain|multi-2tier-pir-full|multi-2tier-pir-subset|multi-3tier-plain|multi-3tier-pir-full|multi-3tier-pir-subset}" >&2; exit 2 ;;
        esac ;;
    stop)               stop_all ;;
    status)             cmd_status ;;
    rebuild)            cmd_rebuild ;;
    rebuild-onion)      shift; cmd_rebuild_onion "$@" ;;
    rebuild-all)        shift; cmd_rebuild_all "$@" ;;
    populate)           cmd_populate ;;
    client-plain)       shift; cmd_client_plain "$@" ;;
    client-miss)        shift; cmd_client_miss "$@" ;;
    client-pir-full)    shift; cmd_client_pir_full "$@" ;;
    client-pir-subset)  shift; cmd_client_pir_subset "$@" ;;
    stats)              shift; cmd_stats "$@" ;;
    meta)               shift; cmd_meta "$@" ;;
    *)
        sed -n '1,35p' "$0"
        exit 2 ;;
esac
