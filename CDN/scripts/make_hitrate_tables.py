#!/usr/bin/env python3
"""Build the paper's cache-behavior tables and figure from simulator output.

Input:  summary_mean_std.csv written by scripts/run_paper_experiments.sh
        (sweep `paper` or `full-grid`; both contain every needed configuration).
Output (in --out-dir, default: next to the input CSV):
  table_aggregate_hitrate.{md,tex}   paper Table "aggregate-hitrate"
  table_epsilon_hitrate.{md,tex}     paper Table "epsilon-hit-rate-real-values"
  promotion_served.csv / .md         Appendix figure data (tier-level served share)
  promotion_served.pdf               Appendix stacked-bar figure (needs matplotlib)
  comparison.md                      every value side by side with the paper,
                                     with a relative difference and a 5% check

Usage:
  python3 scripts/make_hitrate_tables.py results/paper_experiments/paper/summary_mean_std.csv
"""

from __future__ import annotations

import argparse
import csv
import itertools
import statistics
import sys
from pathlib import Path

INSTS = (("pir-full", r"\cacheI", "Cache-I"), ("pir-subset", r"\cacheII", "Cache-II"))
TOPOS = (("single", "single-tier"), ("3tier", "three-tier"))
KS = (5000, 15000)
FMISS = ("0.001", "0.01", "0.02", "0.03")
EPSILONS = ("1", "2", "3", "4", "5")
BETAS = (30, 50, 100)
CS = (10, 30)
TIERS = (("edge", "S1"), ("regional", "S2"), ("parent", "S3"))

# ---- Values reported in the paper ------------------------------------------
# Table aggregate-hitrate: (topology, mode, K) -> (baseline, f_miss=0.001, 0.01, 0.02, 0.03)
PAPER_AGG = {
    ("single", "pir-full", 5000): (66.24, 69.56, 61.47, 59.30, 58.27),
    ("single", "pir-subset", 5000): (66.24, 69.46, 61.18, 59.01, 57.92),
    ("single", "pir-full", 15000): (77.91, 71.63, 65.07, 64.09, 63.11),
    ("single", "pir-subset", 15000): (77.91, 71.51, 65.10, 63.90, 62.83),
    ("3tier", "pir-full", 5000): (64.52, 68.86, 63.66, 61.09, 60.15),
    ("3tier", "pir-subset", 5000): (64.52, 71.20, 64.57, 62.42, 61.21),
    ("3tier", "pir-full", 15000): (76.45, 73.41, 67.06, 65.82, 65.50),
    ("3tier", "pir-subset", 15000): (76.45, 74.71, 67.76, 66.49, 65.98),
}
# Table epsilon-hit-rate: (topology, mode, K) -> eps = 1..5
PAPER_EPS = {
    ("single", "pir-full", 5000): (60.94, 61.24, 61.47, 61.42, 61.33),
    ("single", "pir-subset", 5000): (60.80, 60.78, 61.18, 61.59, 61.53),
    ("3tier", "pir-full", 5000): (64.42, 64.10, 63.66, 61.97, 61.30),
    ("3tier", "pir-subset", 5000): (64.71, 64.57, 64.57, 64.37, 63.00),
    ("single", "pir-full", 15000): (64.86, 64.92, 65.07, 65.03, 65.01),
    ("single", "pir-subset", 15000): (64.68, 64.89, 65.10, 65.03, 65.17),
    ("3tier", "pir-full", 15000): (67.82, 67.56, 67.06, 66.17, 65.37),
    ("3tier", "pir-subset", 15000): (67.92, 68.06, 67.76, 67.85, 67.12),
}
# Section Q4 (cross-tier updates), percentage points.
PAPER_Q4 = {
    "c: mean Δ aggregate": 0.32,
    "c: max Δ aggregate": 0.94,
    "c: max Δ edge (S1)": 3.13,
    "c: max Δ regional (S2)": 2.64,
    "beta: mean range aggregate": 1.18,
    "beta: max range aggregate": 2.71,
    "beta: max range edge (S1)": 2.23,
    "beta: max range S3": 2.22,
}


def norm_num(value: str) -> str:
    """Canonical string for numeric CSV fields ('3.0' -> '3', '0.0100' -> '0.01')."""
    if value == "":
        return ""
    f = float(value)
    return str(int(f)) if f.is_integer() else repr(f)


class Data:
    def __init__(self, path: Path):
        self.rows: dict[tuple, dict] = {}
        with path.open(newline="") as fh:
            for r in csv.DictReader(fh):
                key = (
                    r["topology"], r["mode"], int(r["total_cache_size"]), r["node"],
                    norm_num(r["epsilon"]), norm_num(r["miss_batch_fraction"]),
                    norm_num(r["promotion_threshold"]), norm_num(r["promotion_batch_size"]),
                )
                self.rows[key] = r

    def get(self, topo, mode, k, node="aggregate", eps="", fmiss="", beta="", c="") -> dict | None:
        if mode == "plain":
            eps = fmiss = beta = c = ""
        elif topo == "single":
            beta = c = ""
        return self.rows.get((topo, mode, k, node, eps, fmiss, str(beta), str(c)))

    def hit(self, *args, **kw) -> tuple[float, float, int] | None:
        r = self.get(*args, **kw)
        if r is None:
            return None
        return float(r["hit_rate_percent_mean"]), float(r["hit_rate_percent_std"]), int(r["runs"])


def fmt(v, std=None, runs=1) -> str:
    if v is None:
        return "n/a"
    return f"{v:.2f}" if std is None or runs < 2 else f"{v:.2f} ± {std:.2f}"


class Comparison:
    def __init__(self):
        self.lines: list[tuple[str, float, float | None]] = []

    def add(self, label: str, paper: float, ours: float | None):
        self.lines.append((label, paper, ours))

    def render(self) -> str:
        out = ["| Quantity | Paper | Artifact | Rel. diff | Within 5% |", "|---|---:|---:|---:|:---:|"]
        ok = total = 0
        for label, paper, ours in self.lines:
            if ours is None:
                out.append(f"| {label} | {paper:.2f} | n/a | | |")
                continue
            total += 1
            rel = abs(ours - paper) / abs(paper) * 100 if paper else 0.0
            good = rel <= 5.0
            ok += good
            out.append(f"| {label} | {paper:.2f} | {ours:.2f} | {rel:.2f}% | {'yes' if good else 'NO'} |")
        out.insert(0, f"{ok}/{total} values within 5% of the paper.\n")
        return "\n".join(out) + "\n"


def table_aggregate(d: Data, cmp: Comparison) -> tuple[str, str]:
    md = ["| Topology | Instantiation | K | Baseline | f_miss=0.001 | 0.01 | 0.02 | 0.03 |",
          "|---|---|---:|---:|---:|---:|---:|---:|"]
    tex = []
    for topo, topo_label in TOPOS:
        if tex:
            tex.append(r"\midrule")
        for k in KS:
            for mode, tex_inst, inst in INSTS:
                base = d.hit(topo, "plain", k)
                vals = [d.hit(topo, mode, k, eps="3", fmiss=f, beta=30, c=10) for f in FMISS]
                paper = PAPER_AGG[(topo, mode, k)]
                cmp.add(f"agg-hitrate {topo_label} {inst} K={k} baseline", paper[0], base and base[0])
                for f, v, p in zip(FMISS, vals, paper[1:]):
                    cmp.add(f"agg-hitrate {topo_label} {inst} K={k} f_miss={f}", p, v and v[0])
                cells = [fmt(*base) if base else "n/a"] + [fmt(*v) if v else "n/a" for v in vals]
                md.append(f"| {topo_label} | {inst} | {k:,} | " + " | ".join(cells) + " |")
                tcells = [f"${x[0]:.2f}$" if x else "--" for x in [base, *vals]]
                tex.append(f"{topo_label} & {tex_inst} & ${k:,}$".replace(",", "{,}") + " & " + " & ".join(tcells) + r" \\")
    return "\n".join(md) + "\n", "\n".join(tex) + "\n"


def table_epsilon(d: Data, cmp: Comparison) -> tuple[str, str]:
    md = ["| K | Topology | Instantiation | eps=1 | eps=2 | eps=3 | eps=4 | eps=5 |",
          "|---:|---|---|---:|---:|---:|---:|---:|"]
    tex = []
    for k in KS:
        tex.append(r"\midrule" + "\n" + rf"\multicolumn{{7}}{{c}}{{\textbf{{$K={k:,}$}}}} \\".replace(",", "{,}"))
        for topo, topo_label in TOPOS:
            for mode, tex_inst, inst in INSTS:
                vals = [d.hit(topo, mode, k, eps=e, fmiss="0.01", beta=30, c=10) for e in EPSILONS]
                for e, v, p in zip(EPSILONS, vals, PAPER_EPS[(topo, mode, k)]):
                    cmp.add(f"eps-hitrate {topo_label} {inst} K={k} eps={e}", p, v and v[0])
                md.append(f"| {k:,} | {topo_label} | {inst} | " + " | ".join(fmt(*v) if v else "n/a" for v in vals) + " |")
                tex.append(f"{topo_label} & {tex_inst} & " + " & ".join(f"{v[0]:.2f}" if v else "--" for v in vals) + r" \\")
    return "\n".join(md) + "\n", "\n".join(tex) + "\n"


def served_shares(d: Data) -> dict[tuple, dict[str, float]]:
    """Share (%) of all requests served by S1/S2/S3/origin, rounded to 2 decimals
    (as reported in the paper), for eps=3, f_miss=0.001, every (beta, c)."""
    out = {}
    for mode, _, _ in INSTS:
        for k in KS:
            for beta, c in itertools.product(BETAS, CS):
                agg = d.get("3tier", mode, k, eps="3", fmiss="0.001", beta=beta, c=c)
                if agg is None:
                    continue
                total = float(agg["requests_mean"])
                shares = {"aggregate": round(float(agg["hit_rate_percent_mean"]), 2)}
                for node, label in TIERS:
                    r = d.get("3tier", mode, k, node=node, eps="3", fmiss="0.001", beta=beta, c=c)
                    shares[label] = round(100.0 * float(r["hits_mean"]) / total, 2)
                shares["origin"] = round(100.0 - shares["S1"] - shares["S2"] - shares["S3"], 2)
                out[(mode, k, beta, c)] = shares
    return out


def promotion_stats(shares, cmp: Comparison) -> str:
    c_diffs = {n: [] for n in ("aggregate", "S1", "S2", "S3")}
    for (mode, k, beta, c), s in shares.items():
        other = shares.get((mode, k, beta, 30))
        if c == 10 and other:
            for n in c_diffs:
                c_diffs[n].append(abs(other[n] - s[n]))
    b_range = {n: [] for n in c_diffs}
    for mode, k, c in {(m, k, c) for (m, k, _, c) in shares}:
        group = [s for (m2, k2, _, c2), s in shares.items() if (m2, k2, c2) == (mode, k, c)]
        for n in b_range:
            vals = [s[n] for s in group]
            b_range[n].append(max(vals) - min(vals))
    ours = {
        "c: mean Δ aggregate": statistics.mean(c_diffs["aggregate"]) if c_diffs["aggregate"] else None,
        "c: max Δ aggregate": max(c_diffs["aggregate"], default=None),
        "c: max Δ edge (S1)": max(c_diffs["S1"], default=None),
        "c: max Δ regional (S2)": max(c_diffs["S2"], default=None),
        "beta: mean range aggregate": statistics.mean(b_range["aggregate"]) if b_range["aggregate"] else None,
        "beta: max range aggregate": max(b_range["aggregate"], default=None),
        "beta: max range edge (S1)": max(b_range["S1"], default=None),
        "beta: max range S3": max(b_range["S3"], default=None),
    }
    lines = ["| Statistic (percentage points) | Artifact |", "|---|---:|"]
    for label, value in ours.items():
        cmp.add(f"Q4 {label}", PAPER_Q4[label], value)
        lines.append(f"| {label} | {'n/a' if value is None else f'{value:.2f}'} |")
    return "\n".join(lines) + "\n"


def write_promotion(shares, out_dir: Path) -> str:
    with (out_dir / "promotion_served.csv").open("w", newline="") as fh:
        w = csv.writer(fh)
        w.writerow(["mode", "K", "beta", "c", "S1", "S2", "S3", "origin", "aggregate"])
        for (mode, k, beta, c), s in sorted(shares.items()):
            w.writerow([mode, k, beta, c, s["S1"], s["S2"], s["S3"], s["origin"], s["aggregate"]])
    md = ["| Instantiation | K | beta | c | S1 | S2 | S3 | origin | aggregate |", "|---|---:|---:|---:|---:|---:|---:|---:|---:|"]
    names = {m: n for m, _, n in INSTS}
    for (mode, k, beta, c), s in sorted(shares.items()):
        md.append(f"| {names[mode]} | {k:,} | {beta} | {c} | {s['S1']:.2f} | {s['S2']:.2f} | {s['S3']:.2f} | {s['origin']:.2f} | {s['aggregate']:.2f} |")
    try:
        import matplotlib
        matplotlib.use("Agg")
        import matplotlib.pyplot as plt
    except ImportError:
        print("[tables] matplotlib not installed; skipping promotion_served.pdf", file=sys.stderr)
        return "\n".join(md) + "\n"
    fig, axes = plt.subplots(1, len(KS) * len(INSTS), figsize=(12, 3.2), sharey=True)
    colors = {"S1": "#4C72B0", "S2": "#55A868", "S3": "#C44E52", "origin": "#8C8C8C"}
    for ax, (k, (mode, _, inst)) in zip(axes, itertools.product(KS, INSTS)):
        keys = [(mode, k, b, c) for b in BETAS for c in CS if (mode, k, b, c) in shares]
        labels = [f"β={b}\nc={c}" for (_, _, b, c) in keys]
        bottom = [0.0] * len(keys)
        for part in ("S1", "S2", "S3", "origin"):
            vals = [shares[key][part] for key in keys]
            ax.bar(range(len(keys)), vals, bottom=bottom, color=colors[part], label=part)
            bottom = [b + v for b, v in zip(bottom, vals)]
        ax.set_xticks(range(len(keys)), labels, fontsize=7)
        ax.set_title(f"{inst}, K={k:,}", fontsize=9)
    axes[0].set_ylabel("Requests served (%)")
    axes[-1].legend(loc="lower right", fontsize=7)
    fig.tight_layout()
    fig.savefig(out_dir / "promotion_served.pdf")
    fig.savefig(out_dir / "promotion_served.png", dpi=150)
    return "\n".join(md) + "\n"


def main(argv):
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("summary_csv", type=Path)
    ap.add_argument("--out-dir", type=Path)
    args = ap.parse_args(argv)
    out = args.out_dir or args.summary_csv.parent / "tables"
    out.mkdir(parents=True, exist_ok=True)
    d = Data(args.summary_csv)
    cmp = Comparison()

    md, tex = table_aggregate(d, cmp)
    (out / "table_aggregate_hitrate.md").write_text(md)
    (out / "table_aggregate_hitrate.tex").write_text(tex)
    md_e, tex_e = table_epsilon(d, cmp)
    (out / "table_epsilon_hitrate.md").write_text(md_e)
    (out / "table_epsilon_hitrate.tex").write_text(tex_e)
    shares = served_shares(d)
    md_p = write_promotion(shares, out)
    stats = promotion_stats(shares, cmp)
    (out / "promotion_served.md").write_text(md_p + "\n" + stats)
    report = cmp.render()
    (out / "comparison.md").write_text(report)

    print("## Table aggregate-hitrate (aggregate hit rate %, eps=3, beta=30, c=10)\n")
    print(md)
    print("## Table epsilon-hit-rate (aggregate hit rate %, f_miss=0.01, beta=30, c=10)\n")
    print(md_e)
    print("## Section Q4 / Appendix: cross-tier update effects (eps=3, f_miss=0.001)\n")
    print(stats)
    print("## Comparison with the paper\n")
    print(report.splitlines()[0])
    print(f"\n[tables] wrote outputs to {out}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
