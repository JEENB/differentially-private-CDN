# CDN System with Three Run Modes

An end-to-end CDN with one CDN layer (single- or multi-tier), multiple origin servers, and user clients. Each **origin** declares one of three run modes; the CDN enforces that each request is only served against the endpoints compatible with that mode, so experiments can run without cross-mode contamination.

## The three modes

| Mode | Cache | DP | Client path |
|---|---|---|---|
| **`plain`** | LRU or LFU | none | `GET /<origin>/item/<id>` |
| **`pir-full`** | DPLFU (OUE) | explicit OUE reports via `POST /report/<origin>` | `POST /pir/query/<origin>/full` + separate `/report` |
| **`pir-subset`** | DPLFU (OUE, `rounds`-parameterised) | subset query bits are the DP report | `POST /pir/query/<origin>/subset` (sent `pir_subset_rounds` times per query) |

**Plain mode.** Single- and multi-tier caching in plaintext. In multi-tier, a miss forwards to the upstream CDN; tiers cache on the return path (edge caches whether the item came from regional or from origin).

**PIR-Full mode.** Client first downloads `/pir/meta/<origin>` and finds the target in `item_to_pir_index`. If present, it issues a full PIR query via `/pir/setup` + `/pir/query/.../full`. If absent, it uses the encrypted-miss path (`POST /miss/encrypted/<origin>`), which proxies to the origin; origins buffer unique misses and, when `miss_batch_fraction * catalog_size` have accumulated, POST the batch to the CDN, evicting the least-frequent resident items. Clients emit one OUE report per request to `/report/<origin>`.

**PIR-Subset mode.** Same top-level flow as PIR-Full but queries go to `/pir/query/.../subset`. The subset's indices are packed into an OUE bitvector and ingested as the DP report; no separate `/report` endpoint is accepted. The server's OUE is built with `OUE::new_with_rounds(epsilon, domain_size, pir_subset_rounds)` so the debiasing math matches the client's perturbation. The client sends `rounds` reports per subset query to track the aggregated p/q.

The CDN refuses cross-mode requests with HTTP 400. You can mix modes across origins (one PIR-Subset origin and one Plain origin in the same CDN) but a single origin runs only one mode at a time.

## Structure

```
CDN/
├── configs/                  # live-system configs used by scripts/run.sh (see configs/README.md)
│   └── keys/                 # TEST-ONLY origin key pair for encrypted misses
├── data/                     # Twitter cluster52 trace (see data/README.md)
├── results/reference/        # reference results behind the paper's hit-rate tables/figure
├── scripts/
│   ├── run.sh                        # manual launcher for the live system
│   ├── run_paper_experiments.sh      # simulator experiments (hit-rate tables, appendix figure)
│   ├── make_hitrate_tables.py        # tables / figure / comparison with the paper
│   └── run_retrieval_tables.py       # live retrieval-cost experiments (Tables cacheI-cost, cacheII-latency)
└── src/
    ├── bin/cdn_simulator.rs  # trace-driven simulator (same cache logic, PIR/network stubbed)
    ├── cdn/                  # cdn_server: handlers/, dp_cache.rs (DP-LFU), lfu.rs, lru.rs,
    │                         #   promotion.rs (cross-tier updates), freq_est_wrapper.rs (OUE
    │                         #   aggregation), index_mapper.rs, topology.rs, wire.rs, stats.rs
    ├── origin/main.rs        # origin_server: encrypted-miss decryption, batched origin updates
    ├── user/                 # user_client: plain requests, OUE reports, encrypted misses
    ├── config.rs             # config parsing (per-origin mode, tiers)
    ├── encrypted_request.rs  # encrypted-miss protocol, origin-update batch size
    ├── pir.rs                # PIR metadata, slot assignment, sidecar client protocol
    └── pir_sidecar.rs        # starts/builds the OnionPIR gateway sidecar per tier
```

## Configuration

### CDN — single tier (`configs/cdn.conf`)

```ini
[cdn]
listen_host=127.0.0.1
listen_port=50003
max_cache_entries=8
default_ttl_seconds=500000

[origin1]
host=127.0.0.1
port=50001
mode=pir-full            # REQUIRED: plain | pir-full | pir-subset
cache_type=DPLFU         # DPLFU for PIR modes; LRU/LFU for plain
cache_capacity=2500
dp_epsilon=5.0
pir_catalog_size=3504
pir_item_size=23040
pir_sidecar_host=127.0.0.1
pir_sidecar_port=9091
request_on_miss=encrypted_request
miss_batch_fraction=0.001
origin_public_key_path=/path/to/origin1.pub.hex
batch_update_token=<secret>

[origin2]
host=127.0.0.1
port=50002
mode=plain
cache_type=LFU
cache_capacity=8
```

### CDN — multi-tier

`[cdn_node.<name>]` sections define each tier; one is designated via `--cdn-node <name>` at startup. `upstream_cdn=<name>` wires the chain. No cycles allowed; validated at load time.

### Origin server (`configs/origin*.conf`)

PIR-enabled origins need `pir_catalog_size`, `pir_item_size`, `request_on_miss=encrypted_request`, `miss_batch_fraction`, `origin_private_key_path`, `batch_update_token`, `cdn_host`, `cdn_port`. Plain origins only need listen host/port, `num_items`, `item_size`.

### Subset-mode specific

```ini
[origin1]
mode=pir-subset
pir_subset_rounds=4      # OUE::new_with_rounds(..., 4)
# ...
```

Both the server-side DPLFU cache *and* the user client must use the same `rounds` value. The client passes `--subset-rounds 4`; the server reads `pir_subset_rounds` from the origin config.

## Multi-tier topologies

- **Cascade-down promotion** (default): when a tier's window reaches `pir_promotion_threshold` reports, its top-K items (`pir_promotion_batch_size`) are pushed to its *direct child*.
- **Promote-to-edge**: same trigger, but the batch goes all the way to the topology's entry tier. If the edge needs to evict, displaced items spill *upward* via `/internal/cdn-eviction-update/<origin>` and cascade until the top tier absorbs or drops them.

Enable via `pir_promotion_mode=cascade-down | promote-to-edge` on the origin section.

## X-From-Node header (fan-out topologies)

When a tier has more than one downstream child, incoming forwarded requests (PIR subset queries that triggered promotion windows, or explicit `/report` forwards) must carry `X-From-Node: <child_tier_name>` so the receiving node knows which child's promotion window to credit. Single-child topologies don't require the header.

## Building

```bash
cargo build --release
```

Produces `target/release/{cdn_server, origin_server, user_client, cdn_simulator}`.

## Running

```bash
# Plain single-tier
./target/release/cdn_server configs/cdn_single_plain.conf

# Multi-tier (one process per tier)
./target/release/cdn_server configs/cdn_2tier_pir_full.conf --cdn-node edge
./target/release/cdn_server configs/cdn_2tier_pir_full.conf --cdn-node regional
```

Run commands from `CDN/`, because config files use paths relative to it.

### Launcher script

`scripts/run.sh` starts the origin, every CDN tier and its OnionPIR sidecar for a given topology and mode. It can also preload the caches and issue PIR queries:

```bash
./scripts/run.sh start single-pir-full      # also: single-plain, multi-3tier-pir-subset, ...
./scripts/run.sh populate                   # fill every tier with disjoint item ranges
./scripts/run.sh client-pir-full 3          # PIR retrieval of item 3 from the tier holding it
./scripts/run.sh client-pir-subset 3        # same, with SD-PIR
./scripts/run.sh stats
./scripts/run.sh stop
```

### Trace-driven simulator

```bash
./target/release/cdn_simulator --config <cdn.conf> --trace data/twitter_cluster52_rank.csv \
  --max-requests 200000 --preload trace-head --report-mode oue --seed 1 --output summary.csv
```

The paper's experiments generate their configs and run the simulator through `scripts/run_paper_experiments.sh` (see `../ARTIFACT-APPENDIX.md`).

### Client

Plain:

```bash
./target/release/user_client 127.0.0.1 50003 /origin1/item/42
```

DP report (PirFull mode):

```bash
./target/release/user_client 127.0.0.1 50003 \
  --mode dp --origin origin1 --protocol OUE --epsilon 5.0 \
  --item-id 42
```

Subset-rounds DP report:

```bash
./target/release/user_client 127.0.0.1 50003 \
  --mode dp --origin origin1 --protocol OUE --epsilon 5.0 \
  --item-id 42 --subset-rounds 4
```

Encrypted-miss request (for items not in PIR metadata):

```bash
./target/release/user_client 127.0.0.1 50003 \
  --mode encrypted-request --origin origin1 --item-id 42
```

PIR Full / Subset queries themselves are issued by the C++ OnionPIR client (`OnionPIRv2/src/pir_http_client_main.cpp`, binary `Onion-PIR-HTTP-Client`); the Rust `user_client` handles DP reports and encrypted-miss requests.

## Testing

```bash
cargo test --release
```

Integration smoke test:

```bash
# With the CDN + origin running:
curl http://127.0.0.1:50003/origin2/item/42          # plain GET; works if origin2.mode=plain
curl http://127.0.0.1:50003/origin1/item/42          # rejected (400) because origin1.mode=pir-full
curl http://127.0.0.1:50003/pir/meta/origin1         # PIR metadata
```
