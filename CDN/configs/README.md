# Live-system configs

These configs are used by `scripts/run.sh` for interactive runs of the live system with small demo catalogs. They are **not** used by the paper's experiments: `scripts/run_paper_experiments.sh` and `scripts/run_retrieval_tables.py` generate their own configs with the paper's parameters.

`cdn.conf` is a single-tier example with one PIR origin and one plain origin. It is also the default config for `run.sh rebuild-onion`. `keys/` holds a **test-only** origin key pair.

## CDN Config Matrix

| Topology | Plain | PIR Full | PIR Subset |
|---|---|---|---|
| single tier | `cdn_single_plain.conf` | `cdn_single_pir_full.conf` | `cdn_single_pir_subset.conf` |
| 2 tier | `cdn_2tier_plain.conf` | `cdn_2tier_pir_full.conf` | `cdn_2tier_pir_subset.conf` |
| 3 tier | `cdn_3tier_plain.conf` | `cdn_3tier_pir_full.conf` | `cdn_3tier_pir_subset.conf` |

## Origin Configs

| Topology | Origin config |
|---|---|
| plain modes | `origin1_plain.conf` |
| single-tier PIR modes | `origin1_single_pir.conf` |
| 2-tier PIR modes | `origin1_2tier_pir.conf` |
| 3-tier PIR modes | `origin1_3tier_pir.conf` |

The PIR origin configs keep encrypted-miss batch size at 2 unique
misses by scaling `miss_batch_fraction` with the terminal tier size:

| Topology | Terminal tier | `pir_catalog_size` | `miss_batch_fraction` | batch size |
|---|---:|---:|---:|---:|
| single | 8 | 8 | 0.25 | 2 |
| 2 tier | 16 | 16 | 0.125 | 2 |
| 3 tier | 32 | 32 | 0.0625 | 2 |

## Runner Names

```bash
#======================================
#===============CMDS===================
#======================================
./scripts/run.sh rebuild #rebuilds rust
./scripts/run.sh rebuild-onion #rebuilds Onion PIR
./scripts/run.sh rebuild-all ##rebuilds both binaries


#======================================
#======STARTING CDN SERVERS============
#======================================
./scripts/run.sh start single-plain
./scripts/run.sh start single-pir-full
./scripts/run.sh start single-pir-subset
./scripts/run.sh start multi-2tier-plain
./scripts/run.sh start multi-2tier-pir-full
./scripts/run.sh start multi-2tier-pir-subset
./scripts/run.sh start multi-3tier-plain
./scripts/run.sh start multi-3tier-pir-full
./scripts/run.sh start multi-3tier-pir-subset
./scripts/run.sh stop # stops all existing servers


#======================================
#======Client Commands ================
#======================================
./scripts/run.sh populate #fills the init database
./scripts/run.sh client-plain <key> #requests a key in plain mode
./scripts/run.sh client-pir-full <key> 
./scripts/run.sh client-pir-subset <key> --rounds <should be same as in config> 


./scripts/run.sh meta 
./scripts/run.sh stats

```
