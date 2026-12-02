# Third-party components and data

| Component | Location | Origin | License |
|---|---|---|---|
| OnionPIRv2 (modified) | `OnionPIRv2/` | https://github.com/chenyue42/OnionPIRv2 @ `f026d42e`; paper: Chen & Ren, IACR ePrint 2025/1142 | No license file upstream; see `OnionPIRv2/UPSTREAM.md` |
| SEAL-For-OnionPIR | fetched at build time | https://github.com/helloboyxxx/SEAL-For-OnionPIR @ `6947c46e` (fork of Microsoft SEAL) | MIT |
| Twitter cache trace `cluster52` (derived) | `CDN/data/twitter_cluster52_rank.csv` | https://github.com/twitter/cache-trace; Yang, Yue, Rashmi, OSDI 2020 | CC BY 4.0; see `CDN/data/README.md` |
| Artifact code (CDN/, frequency-estimation/, scripts) | this repository | written for this artifact | MIT (see `LICENSE`) |
| Rust crates (tokio, clap, rand, serde, chacha20poly1305, x25519-dalek, ...) | fetched by Cargo, versions in `CDN/Cargo.lock` | crates.io | MIT and/or Apache-2.0 |
