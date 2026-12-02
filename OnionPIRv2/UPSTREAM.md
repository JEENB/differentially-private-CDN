# OnionPIRv2: upstream attribution

This directory has a modified copy of **OnionPIRv2**, the PIR backend used by this artifact.

- **Upstream repository:** https://github.com/chenyue42/OnionPIRv2, forked from https://github.com/nocrizwang/OnionPIR
- **Base commit:** `f026d42ef307705860be5d63d2a7ab143da0f4e7` ("delayed_mod bug fix", 2025-07-19)
- **Paper:** Yue Chen and Ling Ren. *OnionPIRv2: Efficient Single-Server PIR.* IACR ePrint 2025/1142. https://eprint.iacr.org/2025/1142
- **Copyright:** The OnionPIRv2 code belongs to its original authors. The upstream repository does not include a license file.

OnionPIRv2 depends on **SEAL-For-OnionPIR**, the OnionPIR authors' modified fork of Microsoft SEAL (MIT license):
https://github.com/helloboyxxx/SEAL-For-OnionPIR, pinned to commit `6947c46e313264d9e1a8ce828e9393d06afc5cc5`.

## Changes in this artifact

**New files (written for this artifact):**
- `src/pir_gateway_main.cpp`: PIR gateway sidecar used by the Rust CDN tiers (`CDN/src/pir_sidecar.rs`, `CDN/src/pir.rs`).
- `src/pir_http_client_main.cpp`: client that does full-catalog PIR and SD-PIR (subset) retrieval against the CDN.
- `src/socket_transport.cpp`, `src/includes/socket_transport.h`, `src/socket_server_main.cpp`, `src/socket_client_main.cpp`: TCP transport and standalone socket client and server.

**Modified upstream files:**
- `src/server.cpp`, `src/client.cpp`, `src/pir.cpp`, `src/gsw_eval.cpp`, `src/tests.cpp`, `src/matrix.cpp` and `src/utils.cpp`, plus the matching headers in `src/includes/`.
  - These changes add subset (sub-database) queries and entry updates.
  - `database_constants.h` now accepts the catalog size and entry size as compile-time options: `-DONION_PIR_NUM_ENTRIES` and `-DONION_PIR_ENTRY_SIZE`.
- `CMakeLists.txt`: builds the extra targets and exposes those compile options. It also has opt-in or opt-out switches for `-march=native` and `-pg`. Both are on by default, matching the build used for the paper.

The cryptographic parameters are the upstream defaults (n=4096, 120-bit q, 46-bit t, 57-bit q', l=8 / l=4, N0=256), with HEXL disabled.

To list every change, diff this directory against the base commit:

```
git clone https://github.com/chenyue42/OnionPIRv2 && cd OnionPIRv2
git checkout f026d42ef307705860be5d63d2a7ab143da0f4e7
diff -ru src /path/to/artifact/OnionPIRv2/src
```
