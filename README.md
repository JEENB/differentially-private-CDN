# Differentially Private Content Delivery Network

This repository is the artifact for the PoPETs 2027 paper *Differentially Private Content Delivery Network* by Jenish Bajracharya, Pubali Datta, Tiantian Gong, Adam O'Neill, and Arkady Yerukhimovich.

Clients fetch objects from CDN tiers with single-server PIR (OnionPIRv2), so the CDN never sees which object was requested. Caches are managed from locally differentially private (OUE) frequency reports with an LFU controller. There are two instantiations:

- **Cache-I:** PIR over the full catalog of the serving tier.
- **Cache-II:** SD-PIR, which runs PIR over a private, OUE-induced sub-database.

Both instantiations support single-tier and three-tier deployments.

**For artifact evaluation, see [ARTIFACT-APPENDIX.md](ARTIFACT-APPENDIX.md).**

## Quick start

```bash
docker build -t pcdn-artifact .
docker run --rm -it --cap-add NET_ADMIN pcdn-artifact bash

./artifact.sh test               # unit tests
./artifact.sh smoke              # short end-to-end sanity runs
./artifact.sh hitrate paper      # cache-behavior tables + appendix figure (~6 min on 10 cores)
./artifact.sh retrieval quick    # live PIR retrieval cost, K=5,000 (needs sudo for tc netem)
./artifact.sh help               # all commands
```

To build without Docker, run `./setup.sh`. It needs Ubuntu 22.04, GCC ≥ 11, CMake, Python ≥ 3.10 and Rust 1.90.0.

## Repository layout

| Path | Contents |
|---|---|
| `CDN/src/cdn/` | CDN tier server (`cdn_server`): plain, PIR and report handlers, DP-LFU cache, cross-tier updates |
| `CDN/src/origin/` | Origin server (`origin_server`): decrypts encrypted misses and pushes batched origin updates |
| `CDN/src/user/` | Plain/DP client (`user_client`) |
| `CDN/src/bin/cdn_simulator.rs` | Trace-driven simulator that uses the same cache-management code |
| `CDN/scripts/` | Experiment drivers and table generators |
| `CDN/results/reference/` | Reference results behind the paper's hit-rate tables and figure |
| `CDN/data/` | Twitter `cluster52` trace (CC BY 4.0) |
| `OnionPIRv2/` | Modified OnionPIRv2: PIR gateway sidecar and HTTP client (see `UPSTREAM.md`) |
| `frequency-estimation/` | LDP frequency oracles (OUE, GRR, OLH, RUE) |
| `origin-baseline/` | HTTP relay and measurement script for the distant-origin baseline |

`CDN/README.md` describes the live system's run modes, configuration format and manual launcher.

## License

The code written for this artifact is released under the MIT license (`LICENSE`). Third-party code and data keep their own terms; see `THIRD_PARTY_NOTICES.md`.
