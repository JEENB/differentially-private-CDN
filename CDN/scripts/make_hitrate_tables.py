#!/usr/bin/env python3
"""Build the paper's cache-behavior tables and figure from simulator output.

Input:  summary_mean_std.csv written by scripts/run_paper_experiments.sh
        (sweep `paper` or `full-grid`; both contain every needed configuration).
Output (in --out-dir, default: next to the input CSV):
  table_aggregate_hitrate.{md,tex}   paper Table 6 (aggregate hit rate)
  table_epsilon_hitrate.{md,tex}     paper Table 7 (aggregate hit rate vs. epsilon)
  promotion_served.csv / .md         paper Figure 5 data (requests served per tier)
                                     and the Section Q4 statistics
  promotion_served.{pdf,png}         paper Figure 5 (needs matplotlib)
All tables, the Figure 5 data and the Section Q4 statistics are also printed.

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

FIG5_SETTINGS = tuple(itertools.product(BETAS, CS))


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


def table_aggregate(d: Data) -> tuple[str, str]:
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
                cells = [fmt(*base) if base else "n/a"] + [fmt(*v) if v else "n/a" for v in vals]
                md.append(f"| {topo_label} | {inst} | {k:,} | " + " | ".join(cells) + " |")
                tcells = [f"${x[0]:.2f}$" if x else "--" for x in [base, *vals]]
                tex.append(f"{topo_label} & {tex_inst} & ${k:,}$".replace(",", "{,}") + " & " + " & ".join(tcells) + r" \\")
    return "\n".join(md) + "\n", "\n".join(tex) + "\n"


def table_epsilon(d: Data) -> tuple[str, str]:
    md = ["| K | Topology | Instantiation | eps=1 | eps=2 | eps=3 | eps=4 | eps=5 |",
          "|---:|---|---|---:|---:|---:|---:|---:|"]
    tex = []
    for k in KS:
        tex.append(r"\midrule" + "\n" + rf"\multicolumn{{7}}{{c}}{{\textbf{{$K={k:,}$}}}} \\".replace(",", "{,}"))
        for topo, topo_label in TOPOS:
            for mode, tex_inst, inst in INSTS:
                vals = [d.hit(topo, mode, k, eps=e, fmiss="0.01", beta=30, c=10) for e in EPSILONS]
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
                shares["origin"] = round(100.0 - shares["aggregate"], 2)  # misses at every tier
                out[(mode, k, beta, c)] = shares
    return out


def promotion_stats(shares) -> str:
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
        lines.append(f"| {label} | {'n/a' if value is None else f'{value:.2f}'} |")
    return "\n".join(lines) + "\n"


def figure5_table(shares) -> str:
    """Figure 5 as text: one block per panel, segment values as in the figure."""
    names = {m: n for m, _, n in INSTS}
    head = "| Tier | " + " | ".join(f"β={b}, c={c}" for b, c in FIG5_SETTINGS) + " |"
    rule = "|---|" + "---:|" * len(FIG5_SETTINGS)
    out = []
    for k in KS:
        for mode, _, _ in INSTS:
            out += [f"K = {k}, {names[mode]}", "", head, rule]
            for tier, label in (("S1", "S1"), ("S2", "S2"), ("S3", "S3"), ("origin", "Origin")):
                cells = []
                for b, c in FIG5_SETTINGS:
                    s = shares.get((mode, k, b, c))
                    v = None if s is None else s[tier]
                    cells.append("n/a" if v is None else f"{v:.1f}")
                out.append(f"| {label} | " + " | ".join(cells) + " |")
            out.append("")
    return "\n".join(out)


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
    # Same layout as the paper's appendix figure: rows = K, columns = instantiation,
    # stacked S1/S2/S3/origin shares with the value printed in each segment.
    fig, axes = plt.subplots(len(KS), len(INSTS), figsize=(10, 7), sharey=True, squeeze=False)
    parts = (("S1", "S1"), ("S2", "S2"), ("S3", "S3"), ("origin", "Origin"))
    colors = {"S1": "#4C72B0", "S2": "#55A868", "S3": "#C44E52", "origin": "#8C8C8C"}
    for row, k in enumerate(KS):
        for col, (mode, _, inst) in enumerate(INSTS):
            ax = axes[row][col]
            keys = [(mode, k, b, c) for b in BETAS for c in CS if (mode, k, b, c) in shares]
            labels = [f"β = {b}\nc = {c}" for (_, _, b, c) in keys]
            bottom = [0.0] * len(keys)
            for part, name in parts:
                vals = [shares[key][part] for key in keys]
                bars = ax.bar(range(len(keys)), vals, bottom=bottom, color=colors[part],
                              label=name, edgecolor="white", linewidth=0.5)
                ax.bar_label(bars, labels=[f"{v:.1f}" for v in vals], label_type="center",
                             fontsize=7, color="white")
                bottom = [b + v for b, v in zip(bottom, vals)]
            ax.set_xticks(range(len(keys)), labels, fontsize=7)
            ax.set_ylim(0, 100)
            ax.set_title(f"K = {k}, {inst}", fontsize=10)
            if col == 0:
                ax.set_ylabel("Requests served (%)")
            if row == len(KS) - 1:
                ax.set_xlabel("Promotion setting")
    handles, names = axes[0][0].get_legend_handles_labels()
    fig.legend(handles, names, loc="lower center", ncol=len(parts), frameon=False)
    fig.suptitle("Served-load breakdown by promotion parameters (ε = 3, $f_{miss}$ = 0.001)", fontsize=11)
    fig.tight_layout(rect=(0, 0.04, 1, 1))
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

    md, tex = table_aggregate(d)
    (out / "table_aggregate_hitrate.md").write_text(md)
    (out / "table_aggregate_hitrate.tex").write_text(tex)
    md_e, tex_e = table_epsilon(d)
    (out / "table_epsilon_hitrate.md").write_text(md_e)
    (out / "table_epsilon_hitrate.tex").write_text(tex_e)
    shares = served_shares(d)
    md_p = write_promotion(shares, out)
    fig5 = figure5_table(shares)
    stats = promotion_stats(shares)
    (out / "promotion_served.md").write_text(md_p + "\n" + fig5 + "\n" + stats)

    print("## Results: aggregate hit rate (%), eps=3, beta=30, c=10 (should be consistent with Table 6 in the paper)\n")
    print(md)
    print("## Results: aggregate hit rate (%) vs. epsilon, f_miss=0.01, beta=30, c=10 (should be consistent with Table 7 in the paper)\n")
    print(md_e)
    print("## Results: requests served (%) by S1/S2/S3/origin, three-tier, eps=3, f_miss=0.001 (should be consistent with Figure 5 in the paper)\n")
    print(fig5)
    print("## Results: effect of beta and c, computed from the Figure 5 results (should be consistent with Section Q4 in the paper)\n")
    print(stats)
    print(f"[tables] wrote outputs to {out}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
