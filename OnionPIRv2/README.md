# OnionPIR version 2

> **Artifact note:** this is a modified copy of upstream OnionPIRv2. See [UPSTREAM.md](UPSTREAM.md) for the base commit, attribution, and list of changes.

### Preliminaries

We ran our code on AWS c5n.9xlarge machine, which runs Ubuntu 22.04. This machine uses `Intel(R) Xeon(R) Platinum 8124M CPU @ 3.00GHz`, which allows us to use AVX2 and AVX512 to boost NTT related computation. 

We use c++20 and `GCC 11.4.0` for compilation.

### Installation

1. OnionPIR v2 is using Microsoft SEAL library with some modification of their implementations. Hence, we forked their repository and applied changes. To run OnionPIRv2, you need to install  **[SEAL-For-OnionPIR](https://github.com/helloboyxxx/SEAL-For-OnionPIR)** first. Installation should be easy. You can run the following commands to build and install SEAL globally on your machine.

```
git clone https://github.com/helloboyxxx/SEAL-For-OnionPIR.git
cd SEAL-For-OnionPIR/
mkdir build && cmake ..
sudo make install
```

2. Optionally, you can install Eigen3 since we did some test on matrix-matrix multiplication using this third party. You can install is by `sudo apt install libeigen3-dev`.
3. You can use -DUSE_HEXL=OFF to turn off HEXL related tests.
4. After installation, set `CMAKE_PREFIX_PATH` to the library's location. Separate versions of the library can be used for debugging and benchmarking. To run as a debug build, set -DCMAKE_BUILD_TYPE=Debug as a cmake option. To run benchmarks, set -DCMAKE_BUILD_TYPE=Benchmark. The benchmark build type is used by default. (It is fine to keep this CMAKE_PREFIX_PATH unchanged. ) Now, you can build and run OnionPIRv2 using: 

```
mkdir build && cd build
cmake ..
make && ./Onion-PIR
```

### Socket client/server mode

The project now also builds two binaries that keep the same PIR flow but run
the client and server over TCP sockets:

- `Onion-PIR-Socket-Server`
- `Onion-PIR-Socket-Client`

Build:

```
mkdir build && cd build
cmake ..
make
```

Run server:

```
./Onion-PIR-Socket-Server 127.0.0.1 9090
```

Run full mode client (persistent session; interactive multiple queries):

```
./Onion-PIR-Socket-Client 127.0.0.1 9090 full
```

Run subset mode client (persistent session; choose subset size per query):

```
./Onion-PIR-Socket-Client 127.0.0.1 9090 subset
```

In subset mode, for each query the client now asks for:
- desired global index
- explicit subset indices (space/comma separated)

The desired index must be included in the provided subset.
Subset size may vary per query.

Run plain subset mode client (no PIR query; server returns concatenated raw entries):

```
./Onion-PIR-Socket-Client 127.0.0.1 9090 plain
```

In plain mode, each query sends only subset indices and receives all entries
for those indices in one payload.

Client behavior:
- Connection/session stays alive until you type `q`.
- You can submit multiple desired indices in one session.
- In subset mode, subset size is entered per query (not fixed at setup).
- Per query, client prints success/failure and round-trip time (RTT).
- At exit, client prints final aggregated results.

If you want to turn on the debug mode and read detailed output or use the profiling tools, you can run:

```
mkdir build && cd build
cmake .. -DCMAKE_BUILD_TYPE=Debug 
make && ./Onion-PIR
```



### Tips

- Currently, most of the parameters can be adjusted in `src/includes/database_constants.h`. 
- You can use `clangd` when reading the code. The `compile_commands.json` file will be automatically generated after cmake.
- You can install the [Better Comments](https://marketplace.visualstudio.com/items?itemName=aaron-bond.better-comments) extension to highlight the TODO or remarked comments.
- The code also runs for clang, but we use GCC unroll in some places. Please change those lines if you want to test optimal throughput.
