#!/usr/bin/env bash
# Build all dependencies and binaries for the artifact (bare metal or Docker).
#
#   1. SEAL-For-OnionPIR (pinned commit) -> .deps/ (source), .local/seal (install)
#   2. Rust CDN, origin, client and trace-driven simulator (CDN/target/release)
#   3. One OnionPIR build as a compile check. The experiment scripts build the
#      per-catalog-size OnionPIR variants they need on demand.
#
# Requirements: gcc/g++ >= 11 (paper: GCC 11.4), cmake >= 3.13, git, make,
# python3 >= 3.10, Rust 1.90.0 via rustup (rust-toolchain.toml).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SEAL_REPO="https://github.com/helloboyxxx/SEAL-For-OnionPIR.git"
SEAL_COMMIT="6947c46e313264d9e1a8ce828e9393d06afc5cc5"
SEAL_SRC="$ROOT/.deps/SEAL-For-OnionPIR"
SEAL_PREFIX="$ROOT/.local/seal"
JOBS="${JOBS:-$(nproc 2>/dev/null || echo 4)}"

log() { echo "[setup] $*"; }

for tool in git cmake make g++ python3 cargo; do
  command -v "$tool" >/dev/null || { echo "[setup] missing required tool: $tool" >&2; exit 1; }
done

# ---- 1. SEAL-For-OnionPIR ---------------------------------------------------
if [[ -f "$SEAL_PREFIX/lib/cmake/SEAL-4.1/SEALConfig.cmake" ]]; then
  log "SEAL already installed at $SEAL_PREFIX"
else
  if [[ ! -d "$SEAL_SRC/.git" ]]; then
    log "cloning SEAL-For-OnionPIR"
    git clone --quiet "$SEAL_REPO" "$SEAL_SRC"
  fi
  git -C "$SEAL_SRC" checkout --quiet "$SEAL_COMMIT"
  log "building SEAL-For-OnionPIR @ ${SEAL_COMMIT:0:8}"
  cmake -S "$SEAL_SRC" -B "$SEAL_SRC/build-local" \
    -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_INSTALL_PREFIX="$SEAL_PREFIX" \
    -DBUILD_SHARED_LIBS=OFF \
    -DSEAL_BUILD_DEPS=OFF \
    -DSEAL_USE_INTEL_HEXL=OFF \
    -DSEAL_USE_MSGSL=OFF -DSEAL_USE_ZLIB=OFF -DSEAL_USE_ZSTD=OFF \
    -DSEAL_BUILD_TESTS=OFF -DSEAL_BUILD_EXAMPLES=OFF -DSEAL_BUILD_BENCH=OFF >/dev/null
  cmake --build "$SEAL_SRC/build-local" --parallel "$JOBS" >/dev/null
  cmake --install "$SEAL_SRC/build-local" >/dev/null
  log "SEAL installed at $SEAL_PREFIX"
fi

# ---- 2. Rust binaries -------------------------------------------------------
log "building Rust binaries (cargo build --release --locked)"
(cd "$ROOT/CDN" && cargo build --release --locked)

# ---- 3. OnionPIR compile check ---------------------------------------------
CHECK_DIR="$ROOT/CDN/.eval-build/onion_check"
log "compile check: OnionPIR gateway + client"
cmake -S "$ROOT/OnionPIRv2" -B "$CHECK_DIR" -DCMAKE_PREFIX_PATH="$SEAL_PREFIX" \
  -DUSE_HEXL=OFF -DONION_PIR_NUM_ENTRIES=1000 -DONION_PIR_ENTRY_SIZE=23040 >/dev/null
cmake --build "$CHECK_DIR" --target Onion-PIR-Gateway Onion-PIR-HTTP-Client --parallel "$JOBS" >/dev/null

log "done. Next: ./artifact.sh test"
