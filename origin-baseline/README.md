# Distant-origin baseline (paper Section "Experimental Setup")

The paper's baseline measures how long it takes to fetch the same 22.5KB object over HTTP from relay servers in Akamai/Linode regions at increasing distances:

| Distance | Region | Paper time (ms) |
|---|---|---:|
| Local (~140 mi) | us-east | 67.0 |
| Regional (~2,500 mi) | us-lax | 209.0 |
| Multi-continent (~10,000 mi) | ap-southeast | 594.2 |

To reproduce it:

1. Start `relay_size_server.py` on one VM in each region. The paper used shared Linode 16GB instances.
2. From the client machine, run:

```bash
RUNS=10 ./measure_origin_baseline.sh us-east=http://HOST1:8080 us-lax=http://HOST2:8080 ap-southeast=http://HOST3:8080
```

The script requests `/23040` (22.5KB) `RUNS` times from each relay. It prints the mean and standard deviation of curl's `time_total` per relay and writes every individual measurement to a CSV file.

The absolute numbers depend on where the client and the relays are located.

## Relay server

Run this on the remote host:

```bash
python3 relay_size_server.py --host 0.0.0.0 --port 8080
```

Request an object size from another machine:

```bash
curl -o /dev/null -s -w 'total=%{time_total}s connect=%{time_connect}s starttransfer=%{time_starttransfer}s\n' http://REMOTE_HOST:8080/1024
wget -O /dev/null http://REMOTE_HOST:8080/30KB
```

Supported request forms:

```text
http://REMOTE_HOST:8080/1024
http://REMOTE_HOST:8080/30KB
http://REMOTE_HOST:8080/?size=4096
```

Responses are capped at `30720` bytes. If you request more than that, the server returns `30720` bytes and sets `X-Capped: yes`.
