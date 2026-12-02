# Trace data

## `twitter_cluster52_rank.csv`

This is the request trace used by the trace-driven simulator (`CDN/src/bin/cdn_simulator.rs`) for every cache-behavior result in the paper.

- **Source:** the `cluster52` trace from the Twitter production cache traces, https://github.com/twitter/cache-trace
- **Paper:** Juncheng Yang, Yao Yue, and K. V. Rashmi. *A large scale analysis of hundreds of in-memory cache clusters at Twitter.* 14th USENIX Symposium on Operating Systems Design and Implementation (OSDI 20), 2020.
- **License:** Twitter releases the trace data and its documentation under the [Creative Commons Attribution 4.0 International (CC BY 4.0)](https://creativecommons.org/licenses/by/4.0/) license. This file is redistributed under the same license.
- **Changes from the original:** This file is a derived version of `cluster52`. It holds 1,000,000 requests over 143,542 unique keys, in CSV format with these columns:
  `# timestamp, item_id, rank, size, next_access_vtime`
  The simulator reads the `item_id` column.

To print the trace statistics:

```
python3 CDN/data/twitter_analysis.py
```
