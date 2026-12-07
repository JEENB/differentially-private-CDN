# Artifact Appendix

Paper title: **Differentially Private Content Delivery Network**

Requested Badge(s):
  - [x] **Available**
  - [x] **Functional**
  - [x] **Reproduced**

## Description

Paper: *Differentially Private Content Delivery Network.* Jenish Bajracharya (University of Massachusetts Amherst), Pubali Datta (University of Massachusetts Amherst), Tiantian Gong (Nanyang Technological University), Adam O'Neill (University of Massachusetts Amherst), and Arkady Yerukhimovich (George Washington University). Proceedings on Privacy Enhancing Technologies (PoPETs), 2027.

This artifact contains the full implementation and evaluation pipeline of the private CDN described in the paper. Clients retrieve objects from CDN tiers with single-server PIR (OnionPIRv2). The CDN manages its caches using locally differentially private (OUE) frequency reports, aggregated by an LFU cache controller. The artifact has these parts:

- **Live cryptographic system** (Rust + C++, `CDN/`, `OnionPIRv2/`):
  - The CDN tier server (`cdn_server`), the origin (`origin_server`) and the PIR gateway sidecars (`Onion-PIR-Gateway`).
  - A PIR client (`Onion-PIR-HTTP-Client`) supporting **Cache-I** (full-catalog PIR) and **Cache-II** (SD-PIR over an OUE-induced sub-database).
  - Origin updates (encrypted misses, batched with threshold α) and cross-tier updates (threshold β, update size c).
  - Single-tier and three-tier (S1/S2/S3) deployments.
- **Trace-driven simulator** (`CDN/src/bin/cdn_simulator.rs`): replays the Twitter `cluster52` trace through the same cache-management code as the live system with network and PIR transport stubbed out.
- **OUE frequency-estimation library** (`frequency-estimation/`).
- **Experiment drivers** that produce every table and figure of the evaluation (Tables 4–7 and Figure 5).

Repository layout:

```
artifact.sh                  single entry point (./artifact.sh help)
setup.sh, Dockerfile         build environment (Ubuntu 22.04, GCC 11.4, Rust 1.90.0)
CDN/                         Rust: CDN tiers, origin, simulator, experiment scripts
  scripts/run_paper_experiments.sh   cache-behavior experiments (simulator)
  scripts/make_hitrate_tables.py     Tables 6 and 7, Figure 5, Q4 statistics
  scripts/run_retrieval_tables.py    Tables 4 and 5 (live system)
  data/twitter_cluster52_rank.csv    request trace (CC BY 4.0, see data/README.md)
OnionPIRv2/                  modified OnionPIRv2 (see OnionPIRv2/UPSTREAM.md)
frequency-estimation/        OUE (and GRR/OLH/RUE) LDP frequency oracles
origin-baseline/             distant-origin HTTP baseline (optional)
```

### Security/Privacy Issues and Ethical Concerns

- **Network delay emulation:** the retrieval-latency experiments emulate the paper's 60 ms network delay with `sudo tc qdisc add dev lo root netem delay 60ms`.
  - While the experiment runs, this slows **all loopback traffic** on the machine.
  - The script removes the qdisc when it finishes. If a run is interrupted, remove it manually with `sudo tc qdisc del dev lo root`.
  - Inside Docker, the delay only affects the container (run it with `--cap-add NET_ADMIN`).
  - Set `NETEM_DELAY_MS=0` to skip the delay entirely.
- **Test-only keys:** `CDN/configs/keys/origin1.{pub,priv}.hex` and the `batch_update_token` in the configs are test-only keys. They protect only local experiment traffic and must not be used in a real deployment.
- **Local processes:** the live experiments start local servers on 127.0.0.1, using ports 50001–50005 and 9091–9093. Stale experiment processes are cleaned up with `fuser`/`pkill`.
- **Data:** the trace is a public, anonymized production cache trace released by Twitter under CC BY 4.0. It contains no user data beyond hashed keys. No user study was involved.

We do not identify any system critical security/privacy issues with this repository. 


## Basic Requirements

### Hardware Requirements

- **Minimal:** any x86-64 Linux machine with at least 4 cores, 16 GB RAM and 5 GB of free disk. No special hardware is required; the experiments can run on a laptop.
  - One simulation uses less than 100 MB of RAM.
  - The live PIR experiments (Experiment 1) need **at least 8 GB of RAM available to the container or VM**. They run up to three OnionPIR servers plus the CDN tiers at once, and peak at about 4.5 GB at K=15,000.
  - **Docker Desktop (macOS/Windows) limits containers to its VM's memory, often 2–4 GB by default.** Raise it to at least 8 GB under *Settings → Resources → Memory*. Otherwise the CDN and PIR processes are killed for lack of memory during the K=15,000 cases. The symptom is a `ValueError: subsection not found` raised from `preload_tier`.
  - More cores make the cache-behavior experiments proportionally faster, because simulations run in parallel.
- **Hardware used for the paper:** Intel Xeon Platinum 8352Y (32 cores at 2.20 GHz), 128 GB RAM, Ubuntu 22.04.3. 
- **Hardware sensitivity:** the **retrieval latencies** (Tables 4 and 5) depend on the CPU, because OnionPIR's server computation dominates them. The binaries are compiled with `-march=native`, so AVX2/AVX-512 are used when available. All other results are hardware-independent: communication sizes, hit rates and tier distributions.


### Software Requirements

1. **OS:** Ubuntu 22.04, the same as the paper. Other recent x86-64 Linux distributions also work; the artifact was also built and tested on Ubuntu 24.04 (GCC 13.3). Using the Docker image is recommended.
2. **OS packages:** `build-essential` (GCC 11.4 on Ubuntu 22.04), `cmake` (≥ 3.13), `git`, `curl`, `python3` (≥ 3.10), `iproute2` (`tc`), `psmisc`, `procps`, `netcat-openbsd`, `sudo`. The `Dockerfile` installs all of these.
3. **Packaging:** a `Dockerfile` (base image `ubuntu:22.04`). Any recent Docker works (Docker ≥ 20.10).
4. **Languages:**
   - Rust 1.90.0, pinned in `rust-toolchain.toml`. Dependencies are pinned in `CDN/Cargo.lock` and `frequency-estimation/Cargo.lock`, and the build uses `--locked`.
   - C++20 with GCC.
   - Python ≥ 3.10.
5. **Libraries:**
   - SEAL-For-OnionPIR (a fork of Microsoft SEAL 4.1) at commit `6947c46e313264d9e1a8ce828e9393d06afc5cc5`. `setup.sh` downloads and builds it automatically.
   - Python: standard library only. The exception is `matplotlib==3.8.4` (`requirements.txt`), which is needed only to render the appendix figure.
6. **ML models:** none.
7. **Datasets:** the Twitter `cluster52` cache trace (1,000,000 requests, 143,542 unique keys). It is included as `CDN/data/twitter_cluster52_rank.csv` (39 MB). Its source, license and attribution are in `CDN/data/README.md`.

### Estimated Time and Storage Consumption

| Step | Human time | Compute time |
|---|---|---|
| Docker build / `./artifact.sh setup` | 2 min | 10–15 min |
| `./artifact.sh test` + `smoke` | 2 min | 3 min |
| E1: retrieval cost, quick / full | 5 min | ~10 min / ~30–45 min |
| E2: cache behavior, paper configurations | 5 min | ~6 min on 10 cores (≈ 1 CPU-hour) |
| E3: distant-origin baseline (optional) | 30 min | 2 min |

Disk space is about 2 GB in total: the source plus trace (80 MB), the Rust build (~0.9 GB), SEAL (~0.1 GB), the OnionPIR builds (~0.3 GB), and the results (< 100 MB).

## Environment

### Accessibility

- **Repository:** https://github.com/JEENB/differentially-private-CDN/tree/main
- **Archive:** TODO: Zenodo DOI of the tagged release.

The code written for this artifact is MIT-licensed (`LICENSE`). Third-party components and data keep their own terms (`THIRD_PARTY_NOTICES.md`):
- OnionPIRv2: see `OnionPIRv2/UPSTREAM.md`.
- SEAL-For-OnionPIR: MIT.
- The Twitter trace: CC BY 4.0.

### Set Up the Environment

**Option A: Docker (recommended).**

```bash
git clone https://github.com/JEENB/differentially-private-CDN.git && cd differentially-private-CDN
docker build -t pcdn-artifact .
docker run --rm -it --cap-add NET_ADMIN pcdn-artifact bash
```

**Option B: bare metal (Ubuntu 22.04).**

```bash
sudo apt-get install -y build-essential cmake git curl python3 python3-pip iproute2 psmisc procps netcat-openbsd
curl -sSf https://sh.rustup.rs | sh -s -- -y --default-toolchain 1.90.0
git clone https://github.com/JEENB/differentially-private-CDN.git && cd differentially-private-CDN
./setup.sh                          # builds SEAL-For-OnionPIR, Rust binaries, OnionPIR check build
pip3 install -r requirements.txt    # optional, only for the appendix figure
```

`setup.sh` ends with `[setup] done. Next: ./artifact.sh test`.

### Testing the Environment

```bash
./artifact.sh test     # unit tests
./artifact.sh smoke    # 6 short simulations + retrieval-experiment dry run
```

Expected output:
- `test`:
  - The CDN crate reports `test result: ok. 159 passed`.
  - The frequency-estimation crate reports `test result: ok. 58 passed; 0 failed; 6 ignored`. The 6 ignored tests are timing benchmarks.
  - The retrieval-script self-test reports `Ran 5 tests ... OK`.
- `smoke`:
  - It writes `CDN/results/runs/full_grid_smoke/summary_mean_std.csv`.
  - It then prints `[dry-run] planned cases: 26`, which is the number of live retrieval cases in the paper.

## Artifact Evaluation

### Main Results and Claims

#### Main Result 1: Retrieval cost of Cache-I (Q1, Table 4)

Table 4 reports the metadata size, LDP report size and end-to-end latency of Cache-I (full-catalog PIR) for single-tier and three-tier deployments. The independent variables are the deployment (single tier vs. three tiers S1/S2/S3) and the total cache size K ∈ {5,000, 15,000}. The dependent variables are:
- metadata size, i.e. the key-to-index mapping (bytes)
- LDP report size (bytes)
- end-to-end retrieval latency (ms)

**Paper claims:**
- Metadata and LDP report sizes grow linearly with the catalog size of the serving tier.
- The PIR query (65,740 B) and response (58,368 B) are fixed by the OnionPIRv2 parameters.
- Latency grows with the catalog size. Every tier of the three-tier deployment answers faster than the single-tier deployment with the same total K: at K=15,000 the single tier takes 610.0 ms, while S1/S2/S3 take 352.9/389.8/493.3 ms.

This is reproduced by [Experiment 1](#experiment-1-retrieval-cost-live-cryptographic-system).

#### Main Result 2: Retrieval cost of Cache-II vs. privacy budget (Q2, Table 5)

Table 5 reports the end-to-end latency of Cache-II (SD-PIR). The independent variables are the OUE budget ε ∈ {1, 3, 5} (with r=10), the tier (S1/S2/S3) and K. The dependent variable is the end-to-end latency.

**Paper claims:**
- A larger ε produces smaller private sub-databases and therefore lower latency. For example, at K=15,000 S3 takes 659.2 / 472.4 / 349.7 ms for ε = 1 / 3 / 5.
- SD-PIR is faster than full-catalog PIR (Table 4) at moderate ε.

This is reproduced by [Experiment 1](#experiment-1-retrieval-cost-live-cryptographic-system).

#### Main Result 3: Private cache management preserves aggregate hit rate (Q3, Table 6)

Table 6 reports the aggregate hit rate of single-tier and three-tier deployments. The independent variable is the origin-update fraction f_miss ∈ {0.001, 0.01, 0.02, 0.03}, which sets the origin-update threshold α = ⌈f_miss·K_L⌉. The comparison covers single-tier and three-tier deployments, Cache-I and Cache-II, and K ∈ {5,000, 15,000}, at ε=3, β=30 and c=10. The dependent variable is the aggregate hit rate (%), with the non-private LFU baseline as reference.

**Paper claims:**
- The private configurations are competitive with the LFU baseline, and exceed it at f_miss=0.001 for K=5,000.
- The hit rate drops as f_miss grows.
- Cache-I and Cache-II achieve similar hit rates.

This is reproduced by [Experiment 2](#experiment-2-cache-behavior-trace-driven-simulator).

#### Main Result 4: ε has only a small effect on hit rate (Q4, Table 7)

Table 7 reports the aggregate hit rate as ε varies. The independent variable is ε ∈ {1,…,5}, at f_miss=0.01, β=30 and c=10. The dependent variable is the aggregate hit rate.

**Paper claim:** the hit rate stays within a narrow range across ε, whereas f_miss (Main Result 3) is the dominant parameter. For example, three-tier Cache-II drops from 71.20% to 61.21% as f_miss goes from 0.001 to 0.03 at K=5,000.

This is reproduced by [Experiment 2](#experiment-2-cache-behavior-trace-driven-simulator).

#### Main Result 5: Cross-tier updates reshape tier-level placement (Q4, Figure 5)

Figure 5 shows the distribution of requests by the server (tier) that served them. The independent variables are β ∈ {30, 50, 100} and c ∈ {10, 30}, at ε=3 and f_miss=0.001 in the three-tier deployment. The dependent variables are the shares of requests served by S1, S2, S3 and the origin.

**Paper claims:**
- Changing c from 10 to 30 changes the aggregate hit rate by 0.32 pp on average (0.94 pp at most). It shifts the edge share by up to 3.13 pp and the regional share by up to 2.64 pp.
- Sweeping β changes the aggregate hit rate by 1.18 pp on average (2.71 pp at most). The edge and S3 shares vary by up to 2.23 and 2.22 pp.

This is reproduced by [Experiment 2](#experiment-2-cache-behavior-trace-driven-simulator).

#### Supporting Result: Distant-origin baseline

The paper's experimental setup reports the HTTP retrieval time of the same 22.5KB object from relay servers in three Linode regions, as context for the latencies in Tables 4 and 5. Reproducing it is **optional** (see [Experiment 3](#experiment-3-optional-distant-origin-baseline)).

### Experiments

Every experiment prints its results to the terminal when it finishes. Each result is headed `## Results: …` and names the table or figure of the paper it should be consistent with, for example `(should be consistent with Table 4 in the paper)`. Reviewers can check the results directly against the expected results below, without opening any output files.

#### Experiment 1: Retrieval cost (live cryptographic system)

- Time: 5 human-minutes + ~10 compute-minutes (quick) or ~30–45 compute-minutes (full). The first run also builds one OnionPIR server and client per catalog size, which adds about 1 minute per size.
- Supports: Main Results 1 and 2 (Tables 4 and 5).
- Requires: `sudo` for `tc netem` (or `--cap-add NET_ADMIN` in Docker), and at least 8 GB of RAM (see [Hardware Requirements](#hardware-requirements)).

For each case, the script:
1. Starts the origin, the CDN tier(s) and the OnionPIR gateway sidecars on localhost.
2. Preloads every tier with 22.5KB objects.
3. Issues retrievals with the OnionPIR HTTP client.
4. Records the bytes exchanged (metadata, LDP report, PIR setup/query/response) and the end-to-end latency, averaged over the runs.

A 60 ms network delay is added once with `tc netem` on the loopback interface, as in the paper.

```bash
./artifact.sh retrieval quick    # K=5,000 only, 1 run per case
./artifact.sh retrieval paper    # all 26 cases, 10 runs each (as in the paper)
```

**Terminal output.** When the run finishes, it prints two results, consistent with Tables 4 and 5 of the paper, in the same layout as the expected results below. Below Table 4 it prints the PIR query, response and one-time setup sizes.

**Files.** The outputs go to `CDN/results/retrieval_tables/<timestamp>/`:
- `summary_retrieval.csv`: mean and std per case
- `raw_retrieval.csv`: every run
- `single-vs-three-tier.generated.tex`, `rtt-epsilon-tier.generated.tex`: Tables 4 and 5 in the paper's LaTeX format
- `manifest.json`: the parameters used

**Expected results (as they appear in the paper).**

Table 4 (Cache-I):

| Metric | K=5,000: Single tier | S1 | S2 | S3 | K=15,000: Single tier | S1 | S2 | S3 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Metadata (bytes) | 58,109 | 10,110 | 17,222 | 29,211 | 188,112 | 34,110 | 53,221 | 94,240 |
| LDP report (bytes) | 628 | 125 | 188 | 314 | 1,880 | 376 | 564 | 940 |
| Latency (ms) | 366.5 | 327.1 | 333.5 | 356.1 | 610.0 | 352.9 | 389.8 | 493.3 |

Table 5 (Cache-II latency, ms):

| ε | K=5,000: S1 | S2 | S3 | K=15,000: S1 | S2 | S3 |
|---|---:|---:|---:|---:|---:|---:|
| 1 | 301.8 | 349.5 | 398.1 | 390.6 | 490.3 | 659.2 |
| 3 | 249.1 | 301.5 | 368.6 | 351.3 | 434.8 | 472.4 |
| 5 | 145.6 | 178.1 | 198.0 | 309.1 | 320.9 | 349.7 |

In the text of Section Q1, the PIR query is 65,740 B and the response 58,368 B.

**How to validate.**
- **Communication sizes** (metadata, LDP report, PIR query and response) are hardware-independent and should match the paper, up to a difference of a few bytes.
- **Latencies** depend on the CPU. On a machine comparable to the paper's (Intel Xeon Platinum 8352Y), they should be close to the paper's values. On other hardware, the absolute values differ, but the following trends from the paper should hold:
  - Latency increases with the serving tier's catalog size (S1 < S2 < S3 < single tier, for the same K).
  - Cache-II latency decreases as ε increases.

#### Experiment 2: Cache behavior (trace-driven simulator)

- Time: 5 human-minutes + ~6 compute-minutes on 10 cores (≈ 1 CPU-hour; it scales with the core count).
- Supports: Main Results 3, 4 and 5 (Tables 6 and 7, Figure 5).

The experiment replays the first 200,000 requests of the `cluster52` trace (as in the paper) for each configuration reported in the paper (88 simulations). The simulator is deterministic for a given seed. The paper uses seed 1, which is the default, so the results are identical to the paper.

```bash
./artifact.sh hitrate paper
```

The command runs all simulations in parallel (`JOBS=<n>` sets the number of workers), then calls `CDN/scripts/make_hitrate_tables.py`.

**Terminal output.** When the run finishes, it prints these results:
- Aggregate hit rate vs. f_miss, consistent with Table 6.
- Aggregate hit rate vs. ε, consistent with Table 7.
- Requests served per tier, consistent with Figure 5. It's printed as one table per panel (K × instantiation), with the share of requests served by S1, S2, S3 and the origin for each (β, c) setting. These are the values printed inside the bars of the figure.
- The effect of β and c, computed from the Figure 5 results and consistent with the statistics in Section Q4.

**Files.** The outputs go to `CDN/results/runs/paper/tables/`:
- `table_aggregate_hitrate.{md,tex}`: Table 6
- `table_epsilon_hitrate.{md,tex}`: Table 7
- `promotion_served.{pdf,png}`: Figure 5 (needs matplotlib, which the Docker image includes)
- `promotion_served.{csv,md}`: the Figure 5 data and the Section Q4 statistics

**Expected results (as they appear in the paper).**

Table 6 (aggregate hit rate %, ε=3, β=30, c=10):

| Topology | Instantiation | K | Baseline | f_miss=0.001 | 0.01 | 0.02 | 0.03 |
|---|---|---:|---:|---:|---:|---:|---:|
| single-tier | Cache-I | 5,000 | 66.24 | 69.56 | 61.47 | 59.30 | 58.27 |
| single-tier | Cache-II | 5,000 | 66.24 | 69.46 | 61.18 | 59.01 | 57.92 |
| single-tier | Cache-I | 15,000 | 77.91 | 71.63 | 65.07 | 64.09 | 63.11 |
| single-tier | Cache-II | 15,000 | 77.91 | 71.51 | 65.10 | 63.90 | 62.83 |
| three-tier | Cache-I | 5,000 | 64.52 | 68.86 | 63.66 | 61.09 | 60.15 |
| three-tier | Cache-II | 5,000 | 64.52 | 71.20 | 64.57 | 62.42 | 61.21 |
| three-tier | Cache-I | 15,000 | 76.45 | 73.41 | 67.06 | 65.82 | 65.50 |
| three-tier | Cache-II | 15,000 | 76.45 | 74.71 | 67.76 | 66.49 | 65.98 |

Table 7 (aggregate hit rate %, f_miss=0.01, β=30, c=10):

| K | Topology | Instantiation | ε=1 | ε=2 | ε=3 | ε=4 | ε=5 |
|---:|---|---|---:|---:|---:|---:|---:|
| 5,000 | single-tier | Cache-I | 60.94 | 61.24 | 61.47 | 61.42 | 61.33 |
| 5,000 | single-tier | Cache-II | 60.80 | 60.78 | 61.18 | 61.59 | 61.53 |
| 5,000 | three-tier | Cache-I | 64.42 | 64.10 | 63.66 | 61.97 | 61.30 |
| 5,000 | three-tier | Cache-II | 64.71 | 64.57 | 64.57 | 64.37 | 63.00 |
| 15,000 | single-tier | Cache-I | 64.86 | 64.92 | 65.07 | 65.03 | 65.01 |
| 15,000 | single-tier | Cache-II | 64.68 | 64.89 | 65.10 | 65.03 | 65.17 |
| 15,000 | three-tier | Cache-I | 67.82 | 67.56 | 67.06 | 66.17 | 65.37 |
| 15,000 | three-tier | Cache-II | 67.92 | 68.06 | 67.76 | 67.85 | 67.12 |

Figure 5 (requests served %, three-tier, ε=3, f_miss=0.001; the values printed in the bars):

| Panel | Tier | β=30, c=10 | β=30, c=30 | β=50, c=10 | β=50, c=30 | β=100, c=10 | β=100, c=30 |
|---|---|---:|---:|---:|---:|---:|---:|
| K=5,000, Cache-I | S1 | 42.8 | 42.8 | 42.4 | 41.3 | 43.0 | 41.4 |
| | S2 | 6.0 | 6.2 | 6.9 | 6.8 | 6.8 | 7.8 |
| | S3 | 20.1 | 19.8 | 21.0 | 21.7 | 21.9 | 22.1 |
| | Origin | 31.1 | 31.2 | 29.7 | 30.2 | 28.4 | 28.8 |
| K=5,000, Cache-II | S1 | 38.7 | 38.6 | 40.0 | 39.3 | 40.9 | 39.5 |
| | S2 | 9.5 | 9.6 | 9.5 | 9.2 | 9.0 | 9.2 |
| | S3 | 23.1 | 23.0 | 22.1 | 22.8 | 21.8 | 22.8 |
| | Origin | 28.8 | 28.9 | 28.4 | 28.8 | 28.3 | 28.4 |
| K=15,000, Cache-I | S1 | 49.0 | 48.6 | 49.7 | 48.2 | 50.0 | 47.7 |
| | S2 | 8.7 | 7.5 | 8.1 | 8.6 | 8.1 | 9.6 |
| | S3 | 15.8 | 16.5 | 16.7 | 16.7 | 16.6 | 17.2 |
| | Origin | 26.6 | 27.4 | 25.6 | 26.6 | 25.4 | 25.6 |
| K=15,000, Cache-II | S1 | 45.8 | 44.2 | 47.2 | 44.3 | 47.6 | 44.5 |
| | S2 | 11.9 | 13.1 | 10.6 | 12.8 | 10.2 | 12.8 |
| | S3 | 17.0 | 17.3 | 17.0 | 17.5 | 17.1 | 17.4 |
| | Origin | 25.3 | 25.4 | 25.2 | 25.4 | 25.1 | 25.2 |

Section Q4 statistics (percentage points), derived from the Figure 5 runs:

| Statistic | Paper |
|---|---:|
| c (10 → 30): mean change in aggregate hit rate | 0.32 |
| c: max change in aggregate hit rate | 0.94 |
| c: max change in edge (S1) share | 3.13 |
| c: max change in regional (S2) share | 2.64 |
| β: mean range of aggregate hit rate | 1.18 |
| β: max range of aggregate hit rate | 2.71 |
| β: max range of edge (S1) share | 2.23 |
| β: max range of S3 share | 2.22 |

**How to validate.** Compare the printed tables with the expected results above. With seed 1 (the default), every value is identical to the paper.

**Optional variants:**
- `./artifact.sh hitrate full-grid` runs the complete parameter grid of 564 simulations (~35 min on 10 cores). It contains every configuration above and also ε × f_miss × β × c combinations that the paper doesn't report.
- `RUNS="1 2 3 4 5" ./artifact.sh hitrate paper` repeats every configuration with additional seeds. The tables then report mean ± standard deviation; the values shift by a few tenths of a percentage point, while the trends of Main Results 3–5 hold.
- `./artifact.sh tables [path/to/summary_mean_std.csv]` rebuilds and prints the tables from an earlier run, without simulating anything. By default it uses the most recent run.

#### Experiment 3 (optional): Distant-origin baseline

- Time: about 30 human-minutes to start three cloud VMs, plus 2 compute-minutes.
- Supports: the distant-origin baseline (context for Main Results 1 and 2).

This experiment is **optional**: it needs servers in remote cloud regions, and its results depend on the network path between the client and those regions.

1. Start `origin-baseline/relay_size_server.py` on a VM in each region.
2. Run the measurement from the client:

```bash
./artifact.sh baseline us-east=http://HOST1:8080 us-lax=http://HOST2:8080 ap-southeast=http://HOST3:8080
```

**Terminal output.** The script prints the mean retrieval time of a 22.5KB object over 10 requests per relay.

**Expected results (as they appear in the paper):** 67.0 / 209.0 / 594.2 ms for us-east / us-lax / ap-southeast, measured from a Linode instance. More details are in `origin-baseline/README.md`.

## Limitations

- **Absolute retrieval latencies (Tables 4 and 5)** were measured on an Intel Xeon Platinum 8352Y (32 cores) and depend on the CPU, because the OnionPIR server computation dominates them.
  - On different hardware, the absolute values will differ, and reviewers should check the trends listed in Experiment 1.
  - Communication sizes and all cache-behavior results (Experiment 2) are hardware-independent and reproduce exactly.
- **The distant-origin baseline** depends on cloud regions and Internet paths, which reviewers can't recreate exactly. For that reason Experiment 3 is optional. The paper uses this baseline only as context for interpreting latency.

## Notes on Reusability

- **Other PIR backends:** the CDN talks to the PIR backend through a small sidecar protocol (`CDN/src/pir.rs`, `CDN/src/pir_sidecar.rs`) with these operations:
  - describe
  - load snapshot
  - setup
  - full query and subset query
  - entry update

  Other single-server PIR schemes that need no database-dependent client hints, such as SealPIR or Spiral, can be plugged in by implementing the same gateway interface as `OnionPIRv2/src/pir_gateway_main.cpp`.
- **Other traces:** `run_paper_experiments.sh` accepts any CSV trace through `TRACE=<path>` and `TRACE_ITEM_COLUMN=<column name>`.
- **Other parameters:** cache sizes, tier splits, ε, r, f_miss, β and c are set at the top of `CDN/scripts/run_paper_experiments.sh` (simulator) and in `PAPER_PARAMS` in `CDN/scripts/run_retrieval_tables.py` (live system). The retrieval script also accepts a JSON override (`--params-json`).
- **Other LDP oracles:** `frequency-estimation/` also implements GRR, OLH and RUE behind similar interfaces.
- **Other topologies:** the live system can be launched by hand with `CDN/scripts/run.sh` for interactive experiments (see `CDN/README.md`). It supports single-tier, two-tier and three-tier topologies in plain, pir-full and pir-subset modes.
