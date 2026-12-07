#!/usr/bin/env python3
"""Live cryptographic retrieval experiments (paper Tables 4 and 5).

Generates CDN/origin configs, starts the live Rust CDN tiers + OnionPIR gateway
sidecars + origin, preloads each tier, issues PIR retrievals with the OnionPIR
HTTP client, and writes raw/summary CSVs plus LaTeX table fragments.

Internal table ids:
  tab:single-vs-three-tier  -> paper Table 4 (Cache-I, full-catalog PIR)
  tab:rtt-epsilon-tier      -> paper Table 5 (Cache-II, SD-PIR vs epsilon)

Parameters default to the paper's settings (PAPER_PARAMS below). They can be
overridden with --params-json, or parsed from the paper's LaTeX with --tex.
Network delay (paper: 60 ms, added once) is emulated with tc/netem
(--netem-delay-ms 60, requires sudo). All generated files live under CDN/.
"""

from __future__ import annotations

import argparse
import contextlib
import csv
import json
import math
import os
import re
import socket
import statistics
import struct
import subprocess
import sys
import tempfile
import time
import unittest
from dataclasses import dataclass, field
from datetime import datetime
from pathlib import Path
from typing import Iterable, Sequence

ORIGIN = "origin1"
HOST = "127.0.0.1"
BATCH_TOKEN = "7f084a547495743ee4a260c31c1e4f3a"
DEFAULT_BASE_PORT = 50003
DEFAULT_SIDECAR_PORT = 9091
TIER_NAMES = ("edge", "regional", "parent")
TIER_LABELS = {"edge": "S1", "regional": "S2", "parent": "S3"}
TABLE_SINGLE_VS_THREE = "tab:single-vs-three-tier"
TABLE_RTT_EPSILON = "tab:rtt-epsilon-tier"


@dataclass(frozen=True)
class PaperParams:
    item_size_bytes: int
    runs: int
    cache_sizes: tuple[int, ...]
    tier_ratio: tuple[int, int, int]
    default_epsilon: int
    sd_pir_epsilons: tuple[int, ...]
    subset_rounds: int
    promotion_threshold: int
    promotion_batch_size: int
    miss_batch_fraction: float = 0.01

    def split_for(self, total_cache: int) -> tuple[int, int, int]:
        ratio_sum = sum(self.tier_ratio)
        raw = [total_cache * part // ratio_sum for part in self.tier_ratio]
        raw[-1] += total_cache - sum(raw)
        return tuple(raw)  # type: ignore[return-value]

    def filtered_cache_sizes(self, k_filter: set[int] | None) -> list[int]:
        return [k for k in self.cache_sizes if not k_filter or k in k_filter]

    def required_catalogs(self, only: str | None, k_filter: set[int] | None) -> list[int]:
        catalogs: set[int] = set()
        for k in self.filtered_cache_sizes(k_filter):
            if only in (None, TABLE_SINGLE_VS_THREE):
                catalogs.add(k)
            if only in (None, TABLE_SINGLE_VS_THREE, TABLE_RTT_EPSILON):
                catalogs.update(self.split_for(k))
        return sorted(catalogs)


@dataclass(frozen=True)
class RuntimePaths:
    repo_root: Path
    cdn_root: Path
    onion_source: Path
    onion_variants: Path
    output_dir: Path
    config_dir: Path
    log_dir: Path
    bin_dir: Path

    @classmethod
    def from_args(cls, args: argparse.Namespace) -> "RuntimePaths":
        cdn_root = Path(__file__).resolve().parents[1]
        repo_root = cdn_root.parent
        output_dir = args.output_dir
        if output_dir is None:
            stamp = datetime.now().strftime("%Y%m%d_%H%M%S")
            output_dir = cdn_root / "results" / "retrieval_tables" / stamp
        output_dir = Path(output_dir).resolve()
        onion_source = Path(args.onion_source or repo_root / "OnionPIRv2").resolve()
        onion_variants = Path(args.onion_variants or cdn_root / ".eval-build" / "onion_variants").resolve()
        return cls(repo_root, cdn_root, onion_source, onion_variants, output_dir, output_dir / "configs", output_dir / "logs", cdn_root / "target" / "release")


@dataclass(frozen=True)
class Case:
    table: str
    topology: str
    mode: str
    total_cache: int
    node_label: str
    node_name: str
    catalog_size: int
    epsilon: int
    runs: int

    @property
    def id(self) -> str:
        return "_".join([
            self.table.replace("tab:", "").replace("-", "_"),
            self.topology,
            self.mode.replace("-", "_"),
            f"k{self.total_cache}",
            self.node_label.lower(),
            f"eps{self.epsilon}",
        ])


@dataclass
class ProcessHandle:
    name: str
    proc: subprocess.Popen[bytes]
    log_path: Path


@dataclass
class RawResult:
    table: str
    topology: str
    mode: str
    total_cache: int
    node_label: str
    node_name: str
    catalog_size: int
    epsilon: int
    run_index: int
    item_id: str
    metadata_download_bytes: int
    ldp_report_bytes: int
    subset_report_upload_bytes: int
    setup_upload_bytes: int
    query_upload_bytes: int
    query_response_download_bytes: int
    query_rtt_ms: float
    report_rtt_ms: float
    subset_size: int
    desired_in_subset: int
    client_log: str


@dataclass
class SummaryResult:
    table: str
    topology: str
    mode: str
    total_cache: int
    node_label: str
    node_name: str
    catalog_size: int
    epsilon: int
    runs: int
    metadata_download_bytes_mean: float
    metadata_download_bytes_std: float
    ldp_report_bytes_mean: float
    ldp_report_bytes_std: float
    subset_report_upload_bytes_mean: float
    subset_report_upload_bytes_std: float
    setup_upload_bytes_mean: float
    setup_upload_bytes_std: float
    query_upload_bytes_mean: float
    query_upload_bytes_std: float
    query_response_download_bytes_mean: float
    query_response_download_bytes_std: float
    query_rtt_ms_mean: float
    query_rtt_ms_std: float
    report_rtt_ms_mean: float
    report_rtt_ms_std: float
    subset_size_mean: float
    subset_size_std: float


@dataclass
class RunningTopology:
    case: Case
    config_path: Path
    origin_config_path: Path
    entry_port: int
    tier_ports: dict[str, int]
    sidecar_ports: dict[str, int]
    processes: list[ProcessHandle] = field(default_factory=list)

    def env(self, paths: RuntimePaths) -> dict[str, str]:
        return command_env(paths)


def command_env(paths: RuntimePaths) -> dict[str, str]:
    env = os.environ.copy()
    env["ONION_PIR_SOURCE_DIR"] = str(paths.onion_source)
    env["ONION_PIR_VARIANT_DIR"] = str(paths.onion_variants)
    local_seal = paths.repo_root / ".local" / "seal"
    if local_seal.exists():
        existing = env.get("CMAKE_PREFIX_PATH")
        env["CMAKE_PREFIX_PATH"] = str(local_seal) if not existing else f"{local_seal}:{existing}"
    return env


def parse_int_tex(raw: str) -> int:
    return int(raw.replace("{", "").replace("}", "").replace(",", ""))


def table_block(tex: str, label: str) -> str:
    label_pos = tex.find(f"\\label{{{label}}}")
    if label_pos < 0:
        raise ValueError(f"missing LaTeX table label {label}")
    begin = tex.rfind("\\begin{table", 0, label_pos)
    end = tex.find("\\end{table", label_pos)
    if begin < 0 or end < 0:
        raise ValueError(f"could not isolate table block for {label}")
    end_line = tex.find("\n", end)
    return tex[begin : len(tex) if end_line < 0 else end_line]


def parse_paper_params(tex_path: Path) -> PaperParams:
    tex = tex_path.read_text()
    if TABLE_SINGLE_VS_THREE not in tex or TABLE_RTT_EPSILON not in tex:
        raise ValueError("impl-and-eval.tex is missing one of the retrieval table labels")
    size_match = re.search(r"object size to\s+([0-9]+(?:\.[0-9]+)?)\s*KB", tex, re.I)
    if not size_match:
        raise ValueError("could not parse object size from LaTeX")
    runs_match = re.search(r"averages across\s+(\d+)\s+runs", tex, re.I)
    if not runs_match:
        raise ValueError("could not parse run count from LaTeX")
    single_table = table_block(tex, TABLE_SINGLE_VS_THREE)
    cache_sizes = tuple(sorted({parse_int_tex(value) for value in re.findall(r"K=([0-9{},]+)", single_table)}))
    if not cache_sizes:
        raise ValueError("could not parse cache sizes from retrieval tables")
    ratio_match = re.search(r"split across\s*\$S_1,S_2,S_3\$\s*in a\s*\$([0-9]+)\{?:\}([0-9]+)\{?:\}([0-9]+)\$\s*ratio", tex)
    ratio = (2, 3, 5) if ratio_match is None else tuple(int(ratio_match.group(i)) for i in range(1, 4))
    default_eps_match = re.search(r"default per-request LDP budget is\s*\$\\varepsilon=([0-9]+)", tex)
    subset_rounds_match = re.search(r"OUE repetition count to\s*\$r=([0-9]+)\$", tex)
    beta_c_match = re.search(r"use\s*\$\\beta=([0-9]+)\$\s*and\s*\$c=([0-9]+)\$", tex)
    if not default_eps_match or not subset_rounds_match or not beta_c_match:
        raise ValueError("could not parse epsilon/rounds/beta/c defaults from LaTeX")
    eps_table = table_block(tex, TABLE_RTT_EPSILON)
    epsilons = tuple(int(value) for value in re.findall(r"^\s*\$([0-9]+)\$\s*&", eps_table, re.M))
    if not epsilons:
        raise ValueError("could not parse SD-PIR epsilon rows from LaTeX")
    return PaperParams(
        item_size_bytes=int(round(float(size_match.group(1)) * 1024)),
        runs=int(runs_match.group(1)),
        cache_sizes=cache_sizes,
        tier_ratio=ratio,  # type: ignore[arg-type]
        default_epsilon=int(default_eps_match.group(1)),
        sd_pir_epsilons=epsilons,
        subset_rounds=int(subset_rounds_match.group(1)),
        promotion_threshold=int(beta_c_match.group(1)),
        promotion_batch_size=int(beta_c_match.group(2)),
    )


# Paper settings (Section "Experimental Setup"): 22.5KB objects, 10 runs,
# K in {5000, 15000}, 2:3:5 split, eps=3 default, SD-PIR eps rows {1,3,5}, r=10,
# beta=30, c=10.
PAPER_PARAMS = PaperParams(
    item_size_bytes=23040,
    runs=10,
    cache_sizes=(5000, 15000),
    tier_ratio=(2, 3, 5),
    default_epsilon=3,
    sd_pir_epsilons=(1, 3, 5),
    subset_rounds=10,
    promotion_threshold=30,
    promotion_batch_size=10,
)


def load_params(args: argparse.Namespace) -> PaperParams:
    if args.tex is not None:
        return parse_paper_params(args.tex)
    if args.params_json is not None:
        data = json.loads(args.params_json.read_text())
        for key in ("cache_sizes", "tier_ratio", "sd_pir_epsilons"):
            if key in data:
                data[key] = tuple(data[key])
        return PaperParams(**{**PAPER_PARAMS.__dict__, **data})
    return PAPER_PARAMS


@contextlib.contextmanager
def netem_delay(delay_ms: float | None, dev: str):
    """Add a single tc/netem delay qdisc on `dev` for the duration of the run.

    Paper setup: one 60 ms netem delay (applied once), i.e. --netem-delay-ms 60.
    """
    if not delay_ms:
        yield
        return
    add = ["sudo", "tc", "qdisc", "add", "dev", dev, "root", "netem", "delay", f"{delay_ms}ms"]
    delete = ["sudo", "tc", "qdisc", "del", "dev", dev, "root"]
    print(f"[netem] {' '.join(add)}")
    subprocess.run(add, check=True)
    try:
        yield
    finally:
        print(f"[netem] {' '.join(delete)}")
        subprocess.run(delete, check=False)


def cases_for(params: PaperParams, only: str | None, k_filter: set[int] | None, eps_filter: set[int] | None, runs_override: int | None) -> list[Case]:
    runs = runs_override or params.runs
    cases: list[Case] = []
    if only in (None, TABLE_SINGLE_VS_THREE):
        for k in params.filtered_cache_sizes(k_filter):
            cases.append(Case(TABLE_SINGLE_VS_THREE, "single", "pir-full", k, "single", "cdn", k, params.default_epsilon, runs))
            for label, node, cap in zip(("S1", "S2", "S3"), TIER_NAMES, params.split_for(k)):
                cases.append(Case(TABLE_SINGLE_VS_THREE, "3tier", "pir-full", k, label, node, cap, params.default_epsilon, runs))
    if only in (None, TABLE_RTT_EPSILON):
        epsilons = [eps for eps in params.sd_pir_epsilons if not eps_filter or eps in eps_filter]
        for k in params.filtered_cache_sizes(k_filter):
            for epsilon in epsilons:
                for label, node, cap in zip(("S1", "S2", "S3"), TIER_NAMES, params.split_for(k)):
                    cases.append(Case(TABLE_RTT_EPSILON, "3tier", "pir-subset", k, label, node, cap, epsilon, runs))
    return cases


def ensure_dirs(paths: RuntimePaths) -> None:
    paths.output_dir.mkdir(parents=True, exist_ok=True)
    paths.config_dir.mkdir(parents=True, exist_ok=True)
    paths.log_dir.mkdir(parents=True, exist_ok=True)
    paths.onion_variants.mkdir(parents=True, exist_ok=True)


def tail_text(path: Path, lines: int = 24) -> str:
    try:
        content = path.read_text(errors="replace").splitlines()
    except OSError:
        return ""
    return "\n".join(content[-lines:])


def run_command(cmd: Sequence[str], *, cwd: Path | None = None, env: dict[str, str] | None = None, log: Path | None = None) -> None:
    if log:
        with log.open("w") as fh:
            proc = subprocess.run(cmd, cwd=cwd, env=env, text=True, stdout=fh, stderr=subprocess.STDOUT)
    else:
        proc = subprocess.run(cmd, cwd=cwd, env=env, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    if proc.returncode != 0:
        if log:
            detail = f"; see {log}"
            tail = tail_text(log)
            if tail:
                detail += f"\n--- log tail ---\n{tail}"
        else:
            detail = f":\n{proc.stdout}"
        raise RuntimeError(f"command failed ({proc.returncode}): {' '.join(cmd)}{detail}")


def build_cdn(paths: RuntimePaths) -> None:
    run_command(["cargo", "build", "--release", "--manifest-path", str(paths.cdn_root / "Cargo.toml")], cwd=paths.repo_root, log=paths.log_dir / "cargo_build.log")


def build_onion_variant(paths: RuntimePaths, catalog: int, item_size: int) -> None:
    build_dir = paths.onion_variants / f"entries_{catalog}_item_{item_size}"
    build_dir.mkdir(parents=True, exist_ok=True)
    env = command_env(paths)
    run_command(["cmake", "-S", str(paths.onion_source), "-B", str(build_dir), "-DUSE_HEXL=OFF", f"-DONION_PIR_NUM_ENTRIES={catalog}", f"-DONION_PIR_ENTRY_SIZE={item_size}"], cwd=paths.cdn_root, env=env, log=paths.log_dir / f"cmake_configure_{catalog}_{item_size}.log")
    run_command(["cmake", "--build", str(build_dir), "--target", "Onion-PIR-Gateway", "Onion-PIR-HTTP-Client", "--parallel"], cwd=paths.cdn_root, env=env, log=paths.log_dir / f"cmake_build_{catalog}_{item_size}.log")


def build_required_variants(paths: RuntimePaths, params: PaperParams, only: str | None, k_filter: set[int] | None) -> None:
    if not paths.onion_source.exists():
        raise RuntimeError(f"OnionPIR source directory not found: {paths.onion_source}")
    for catalog in params.required_catalogs(only, k_filter):
        variant_dir = paths.onion_variants / f"entries_{catalog}_item_{params.item_size_bytes}"
        if (variant_dir / "Onion-PIR-HTTP-Client").exists() and (variant_dir / "Onion-PIR-Gateway").exists():
            continue
        print(f"[retrieval] building OnionPIR variant entries={catalog} item_size={params.item_size_bytes}", flush=True)
        build_onion_variant(paths, catalog, params.item_size_bytes)


def origin_config(case: Case, params: PaperParams, paths: RuntimePaths, origin_port: int, cdn_port: int) -> str:
    key_dir = paths.cdn_root / "configs" / "keys"
    num_items = max(max(params.cache_sizes) + 10, case.total_cache + 10)
    return "\n".join([
        "[origin_server]", f"origin_name={ORIGIN}", f"listen_host={HOST}", f"listen_port={origin_port}", f"num_items={num_items}", f"pir_catalog_size={case.total_cache}", f"item_size={params.item_size_bytes}", f"pir_item_size={params.item_size_bytes}", "request_on_miss=encrypted_request", f"miss_batch_fraction={params.miss_batch_fraction}", f"origin_public_key_path={key_dir / 'origin1.pub.hex'}", f"origin_private_key_path={key_dir / 'origin1.priv.hex'}", f"batch_update_token={BATCH_TOKEN}", f"cdn_host={HOST}", f"cdn_port={cdn_port}", "",
    ])


def cdn_config(case: Case, params: PaperParams, paths: RuntimePaths, base_port: int, sidecar_base: int) -> str:
    key_dir = paths.cdn_root / "configs" / "keys"
    origin_lines = [f"[{ORIGIN}]", f"host={HOST}", f"port={base_port - 2}", f"mode={case.mode}", "cache_type=DPLFU", f"cache_capacity={case.total_cache}", f"dp_epsilon={case.epsilon}"]
    if case.mode == "pir-subset":
        origin_lines.append(f"pir_subset_rounds={params.subset_rounds}")
    origin_lines.extend([f"pir_catalog_size={case.total_cache}", f"pir_item_size={params.item_size_bytes}", f"pir_sidecar_host={HOST}", f"pir_sidecar_port={sidecar_base}", "request_on_miss=encrypted_request", f"miss_batch_fraction={params.miss_batch_fraction}", f"origin_public_key_path={key_dir / 'origin1.pub.hex'}", f"batch_update_token={BATCH_TOKEN}", "pir_promotion_mode=promote-to-edge", "reset_frequency_estimator=false", ""])
    if case.topology == "single":
        return "\n".join(["[cdn]", f"listen_host={HOST}", f"listen_port={base_port}", f"max_cache_entries={case.total_cache}", "default_ttl_seconds=500000", "", *origin_lines])
    lines = ["[cdn]", "default_ttl_seconds=500000", ""]
    for idx, (name, capacity) in enumerate(zip(TIER_NAMES, params.split_for(case.total_cache))):
        lines.extend([f"[cdn_node.{name}]", f"listen_host={HOST}", f"listen_port={base_port + idx}", "cache_type=DPLFU", f"cache_capacity={capacity}", f"pir_sidecar_host={HOST}", f"pir_sidecar_port={sidecar_base + idx}", f"pir_promotion_threshold={params.promotion_threshold}", f"pir_promotion_batch_size={params.promotion_batch_size}"])
        if idx + 1 < len(TIER_NAMES):
            lines.append(f"upstream_cdn={TIER_NAMES[idx + 1]}")
        lines.append("")
    lines.extend(origin_lines)
    return "\n".join(lines)


def write_case_configs(case: Case, params: PaperParams, paths: RuntimePaths, base_port: int, sidecar_base: int) -> tuple[Path, Path]:
    case_dir = paths.config_dir / case.id
    case_dir.mkdir(parents=True, exist_ok=True)
    cdn_path = case_dir / "cdn.conf"
    origin_path = case_dir / "origin.conf"
    origin_cdn_port = base_port if case.topology == "single" else base_port + 2
    cdn_path.write_text(cdn_config(case, params, paths, base_port, sidecar_base))
    origin_path.write_text(origin_config(case, params, paths, base_port - 2, origin_cdn_port))
    return cdn_path, origin_path


def wait_for_port(host: str, port: int, timeout: float, label: str) -> None:
    deadline = time.time() + timeout
    last_error: OSError | None = None
    while time.time() < deadline:
        try:
            with socket.create_connection((host, port), timeout=1.0):
                return
        except OSError as exc:
            last_error = exc
            time.sleep(0.25)
    raise RuntimeError(f"{label} did not become ready on {host}:{port}: {last_error}")


def http_request(host: str, port: int, method: str, path: str, body: bytes = b"", headers: dict[str, str] | None = None, timeout: float = 120.0) -> tuple[int, dict[str, str], bytes]:
    headers = headers or {}
    request = [f"{method} {path} HTTP/1.1", f"Host: {host}:{port}", "Connection: close", f"Content-Length: {len(body)}"]
    request.extend(f"{k}: {v}" for k, v in headers.items())
    raw = ("\r\n".join(request) + "\r\n\r\n").encode() + body
    with socket.create_connection((host, port), timeout=timeout) as sock:
        sock.settimeout(timeout)
        sock.sendall(raw)
        chunks: list[bytes] = []
        while True:
            chunk = sock.recv(65536)
            if not chunk:
                break
            chunks.append(chunk)
    response = b"".join(chunks)
    header_end = response.index(b"\r\n\r\n") + 4
    head = response[:header_end].decode("latin-1")
    body_bytes = response[header_end:]
    status = int(head.splitlines()[0].split()[1])
    out_headers: dict[str, str] = {}
    for line in head.splitlines()[1:]:
        if ":" in line:
            key, value = line.split(":", 1)
            out_headers[key.strip().lower()] = value.strip()
    return status, out_headers, body_bytes


def fetch_json(host: str, port: int, path: str, timeout: float = 120.0) -> dict:
    status, _headers, body = http_request(host, port, "GET", path, timeout=timeout)
    if status != 200:
        raise RuntimeError(f"GET {path} on {port} failed with HTTP {status}: {body[:200]!r}")
    return json.loads(body.decode())


def wait_for_meta(port: int, origin: str, timeout: float) -> None:
    deadline = time.time() + timeout
    while time.time() < deadline:
        try:
            fetch_json(HOST, port, f"/pir/meta/{origin}", timeout=2.0)
            return
        except Exception:
            time.sleep(0.5)
    raise RuntimeError(f"PIR metadata for {origin} did not become ready on port {port}")


def encode_batch(batch_id: int, origin: str, source_node: str, target_node: str, items: Sequence[tuple[str, bytes]]) -> bytes:
    def wstr(value: str) -> bytes:
        encoded = value.encode()
        return struct.pack(">I", len(encoded)) + encoded
    out = bytearray()
    out += struct.pack(">Q", batch_id)
    out += wstr(origin)
    out += wstr(source_node)
    out += wstr(target_node)
    out += struct.pack(">I", len(items))
    for key, value in items:
        out += wstr(key)
        out += struct.pack(">I", len(value)) + value
    return bytes(out)


def payload_for_item(item_id: int, item_size: int) -> bytes:
    prefix = f"retrieval-table-item-{item_id}:".encode()
    if len(prefix) >= item_size:
        return prefix[:item_size]
    return prefix + bytes([item_id % 251]) * (item_size - len(prefix))


def preload_tier(port: int, target_node: str, start_id: int, count: int, item_size: int, log_path: Path) -> None:
    chunk_size = 256
    pushed = 0
    with log_path.open("w") as log:
        for offset in range(0, count, chunk_size):
            current_count = min(chunk_size, count - offset)
            items = [(str(item_id), payload_for_item(item_id, item_size)) for item_id in range(start_id + offset, start_id + offset + current_count)]
            body = encode_batch(int(time.time() * 1000) + offset, ORIGIN, "preload", target_node, items)
            status, _headers, response_body = http_request(HOST, port, "POST", f"/internal/cdn-batch-update/{ORIGIN}", body, {"Content-Type": "application/octet-stream"}, timeout=180.0)
            log.write(f"chunk_start={start_id + offset} count={current_count} status={status} body={response_body[:200]!r}\n")
            if status != 200:
                raise RuntimeError(f"preload failed for {target_node} on port {port}: HTTP {status} {response_body[:200]!r}")
            pushed += current_count
        log.write(f"pushed={pushed}\n")


def start_process(name: str, cmd: Sequence[str], paths: RuntimePaths, env: dict[str, str]) -> ProcessHandle:
    log_path = paths.log_dir / f"{name}.log"
    log_fh = log_path.open("wb")
    proc = subprocess.Popen(cmd, cwd=paths.output_dir, env=env, stdout=log_fh, stderr=subprocess.STDOUT)
    log_fh.close()
    return ProcessHandle(name, proc, log_path)


def assert_alive(handle: ProcessHandle) -> None:
    rc = handle.proc.poll()
    if rc is not None:
        raise RuntimeError(f"process {handle.name} exited early with {rc}; see {handle.log_path}")


def stop_processes(processes: Iterable[ProcessHandle]) -> None:
    handles = list(processes)
    for handle in reversed(handles):
        if handle.proc.poll() is None:
            handle.proc.terminate()
    deadline = time.time() + 8.0
    for handle in reversed(handles):
        while handle.proc.poll() is None and time.time() < deadline:
            time.sleep(0.1)
        if handle.proc.poll() is None:
            handle.proc.kill()
    for handle in reversed(handles):
        with contextlib.suppress(Exception):
            handle.proc.wait(timeout=2)


def start_topology(case: Case, params: PaperParams, paths: RuntimePaths, base_port: int, sidecar_base: int) -> RunningTopology:
    cdn_path, origin_path = write_case_configs(case, params, paths, base_port, sidecar_base)
    tier_ports = {"cdn": base_port, "edge": base_port, "regional": base_port + 1, "parent": base_port + 2}
    sidecar_ports = {"cdn": sidecar_base, "edge": sidecar_base, "regional": sidecar_base + 1, "parent": sidecar_base + 2}
    running = RunningTopology(case, cdn_path, origin_path, base_port, tier_ports, sidecar_ports)
    env = running.env(paths)
    origin = start_process(f"{case.id}_origin", [str(paths.bin_dir / "origin_server"), str(origin_path), "--quiet"], paths, env)
    running.processes.append(origin)
    wait_for_port(HOST, base_port - 2, 15.0, "origin")
    assert_alive(origin)
    if case.topology == "single":
        cdn = start_process(f"{case.id}_cdn", [str(paths.bin_dir / "cdn_server"), str(cdn_path), "--csv-file", str(paths.output_dir / f"{case.id}_cache_stats.csv"), "--quiet"], paths, env)
        running.processes.append(cdn)
        wait_for_port(HOST, base_port, 300.0, "cdn")
        wait_for_meta(base_port, ORIGIN, 180.0)
        assert_alive(cdn)
    else:
        for name in reversed(TIER_NAMES):
            cdn = start_process(f"{case.id}_{name}", [str(paths.bin_dir / "cdn_server"), str(cdn_path), "--cdn-node", name, "--csv-file", str(paths.output_dir / f"{case.id}_{name}_cache_stats.csv"), "--quiet"], paths, env)
            running.processes.append(cdn)
            wait_for_port(HOST, tier_ports[name], 300.0, f"cdn-{name}")
            wait_for_meta(tier_ports[name], ORIGIN, 180.0)
            assert_alive(cdn)
    return running


def preload_case(running: RunningTopology, params: PaperParams, paths: RuntimePaths) -> dict[str, tuple[int, int]]:
    case = running.case
    assignments: dict[str, tuple[int, int]] = {}
    if case.topology == "single":
        preload_tier(running.tier_ports["cdn"], "cdn", 1, case.total_cache, params.item_size_bytes, paths.log_dir / f"{case.id}_preload_cdn.log")
        wait_for_meta(running.tier_ports["cdn"], ORIGIN, 120.0)
        assignments["single"] = (1, case.total_cache)
        return assignments
    next_id = 1
    for node_name, capacity in zip(TIER_NAMES, params.split_for(case.total_cache)):
        preload_tier(running.tier_ports[node_name], node_name, next_id, capacity, params.item_size_bytes, paths.log_dir / f"{case.id}_preload_{node_name}.log")
        wait_for_meta(running.tier_ports[node_name], ORIGIN, 120.0)
        assignments[TIER_LABELS[node_name]] = (next_id, capacity)
        next_id += capacity
    return assignments


def client_for_catalog(paths: RuntimePaths, catalog: int, item_size: int) -> Path:
    client = paths.onion_variants / f"entries_{catalog}_item_{item_size}" / "Onion-PIR-HTTP-Client"
    if not client.exists():
        raise RuntimeError(f"missing OnionPIR HTTP client variant: {client}")
    return client


def parse_metrics_line(output: str) -> dict[str, str]:
    line = next((line for line in output.splitlines() if line.startswith("METRICS ")), None)
    if line is None:
        raise RuntimeError(f"client output did not contain a METRICS line:\n{output[-2000:]}")
    metrics: dict[str, str] = {}
    for token in line.split()[1:]:
        if "=" in token:
            key, value = token.split("=", 1)
            metrics[key] = value
    return metrics


def mean(values: Sequence[float]) -> float:
    return sum(values) / len(values) if values else 0.0


def std(values: Sequence[float]) -> float:
    return statistics.stdev(values) if len(values) > 1 else 0.0


def summarize(raw: Sequence[RawResult]) -> list[SummaryResult]:
    groups: dict[tuple, list[RawResult]] = {}
    for row in raw:
        key = (row.table, row.topology, row.mode, row.total_cache, row.node_label, row.node_name, row.catalog_size, row.epsilon)
        groups.setdefault(key, []).append(row)
    summaries: list[SummaryResult] = []
    for key, rows in sorted(groups.items()):
        summaries.append(SummaryResult(
            table=key[0], topology=key[1], mode=key[2], total_cache=key[3], node_label=key[4], node_name=key[5], catalog_size=key[6], epsilon=key[7], runs=len(rows),
            metadata_download_bytes_mean=mean([r.metadata_download_bytes for r in rows]), metadata_download_bytes_std=std([r.metadata_download_bytes for r in rows]),
            ldp_report_bytes_mean=mean([r.ldp_report_bytes for r in rows]), ldp_report_bytes_std=std([r.ldp_report_bytes for r in rows]),
            subset_report_upload_bytes_mean=mean([r.subset_report_upload_bytes for r in rows]), subset_report_upload_bytes_std=std([r.subset_report_upload_bytes for r in rows]),
            setup_upload_bytes_mean=mean([r.setup_upload_bytes for r in rows]), setup_upload_bytes_std=std([r.setup_upload_bytes for r in rows]),
            query_upload_bytes_mean=mean([r.query_upload_bytes for r in rows]), query_upload_bytes_std=std([r.query_upload_bytes for r in rows]),
            query_response_download_bytes_mean=mean([r.query_response_download_bytes for r in rows]), query_response_download_bytes_std=std([r.query_response_download_bytes for r in rows]),
            query_rtt_ms_mean=mean([r.query_rtt_ms for r in rows]), query_rtt_ms_std=std([r.query_rtt_ms for r in rows]),
            report_rtt_ms_mean=mean([r.report_rtt_ms for r in rows]), report_rtt_ms_std=std([r.report_rtt_ms for r in rows]),
            subset_size_mean=mean([r.subset_size for r in rows]), subset_size_std=std([r.subset_size for r in rows]),
        ))
    return summaries


def oue_subset(domain_size: int, target_idx: int, epsilon: float, rounds: int, seed: int) -> list[int]:
    state = (seed ^ (target_idx << 17) ^ (domain_size << 3)) & ((1 << 64) - 1)
    def rand_byte() -> int:
        nonlocal state
        state = (6364136223846793005 * state + 1442695040888963407) & ((1 << 64) - 1)
        return (state >> 56) & 0xFF
    p0 = 0.5
    q0 = 1.0 / (math.exp(epsilon) + 1.0)
    p = 1.0 - ((1.0 - p0) ** rounds)
    q = 1.0 - ((1.0 - q0) ** rounds)
    thr_p = max(0, min(255, int(p * 256.0)))
    thr_q = max(0, min(255, int(q * 256.0)))
    subset = [idx for idx in range(domain_size) if rand_byte() < (thr_p if idx == target_idx else thr_q)]
    if target_idx not in subset:
        subset.append(target_idx)
    subset.sort()
    return subset


def item_for_case(case: Case, assignments: dict[str, tuple[int, int]], run_index: int) -> int:
    start, count = assignments[case.node_label]
    return start + ((run_index - 1) % count)


def run_client(case: Case, params: PaperParams, paths: RuntimePaths, running: RunningTopology, assignments: dict[str, tuple[int, int]], run_index: int) -> RawResult:
    target_item = item_for_case(case, assignments, run_index)
    tier_arg: list[str] = [] if case.topology == "single" else ["--tier", case.node_name]
    meta_port = running.tier_ports[case.node_name]
    meta = fetch_json(HOST, meta_port, f"/pir/meta/{ORIGIN}", timeout=120.0)
    target_idx = int(meta["item_to_pir_index"][str(target_item)])
    observed_catalog = int(meta["catalog_size"])
    client = client_for_catalog(paths, case.catalog_size, params.item_size_bytes)
    session_file = paths.output_dir / f"{case.id}_{run_index}.session"
    session_file.unlink(missing_ok=True)
    base_cmd = [str(client), HOST, str(running.entry_port), ORIGIN, "full", str(target_item)]
    subset_size = 0
    if case.mode == "pir-subset":
        subset = oue_subset(observed_catalog, target_idx, case.epsilon, params.subset_rounds, seed=run_index + case.total_cache + case.epsilon * 1000 + case.catalog_size)
        subset_size = len(subset)
        base_cmd = [str(client), HOST, str(running.entry_port), ORIGIN, "subset", str(target_item), ",".join(map(str, subset)), "--subset-indices"]
    cmd = [*base_cmd, *tier_arg, "--report-epsilon", str(case.epsilon), "--metrics", "--session-file", str(session_file)]
    log_path = paths.log_dir / f"{case.id}_client_run{run_index}.log"
    proc = subprocess.run(cmd, cwd=paths.output_dir, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    log_path.write_text(proc.stdout)
    if proc.returncode != 0:
        raise RuntimeError(f"client failed for {case.id} run {run_index}; see {log_path}")
    metrics = parse_metrics_line(proc.stdout)
    ldp_report_bytes = int(metrics.get("dp_report_upload_bytes", "0"))
    if case.mode == "pir-subset":
        ldp_report_bytes = int(metrics.get("subset_report_upload_bytes", "0"))
    return RawResult(case.table, case.topology, case.mode, case.total_cache, case.node_label, case.node_name, observed_catalog, case.epsilon, run_index, str(target_item), int(metrics.get("metadata_download_bytes", "0")), ldp_report_bytes, int(metrics.get("subset_report_upload_bytes", "0")), int(metrics.get("setup_upload_bytes", "0")), int(metrics.get("query_upload_bytes", "0")), int(metrics.get("query_response_download_bytes", "0")), float(metrics.get("query_rtt_ms", "0")), float(metrics.get("report_rtt_ms", "0")), subset_size, int(metrics.get("desired_in_subset", "1")), str(log_path))


def run_case(case: Case, params: PaperParams, paths: RuntimePaths, base_port: int, sidecar_base: int) -> list[RawResult]:
    print(f"[retrieval] case {case.id}: topology={case.topology} mode={case.mode} K={case.total_cache} node={case.node_label} epsilon={case.epsilon} runs={case.runs}", flush=True)
    running = start_topology(case, params, paths, base_port, sidecar_base)
    try:
        assignments = preload_case(running, params, paths)
        return [run_client(case, params, paths, running, assignments, run_index) for run_index in range(1, case.runs + 1)]
    finally:
        stop_processes(running.processes)


def write_csvs(paths: RuntimePaths, raw: Sequence[RawResult], summaries: Sequence[SummaryResult]) -> None:
    with (paths.output_dir / "raw_retrieval.csv").open("w", newline="") as fh:
        writer = csv.DictWriter(fh, fieldnames=list(RawResult.__dataclass_fields__.keys()))
        writer.writeheader()
        for row in raw:
            writer.writerow(row.__dict__)
    with (paths.output_dir / "summary_retrieval.csv").open("w", newline="") as fh:
        writer = csv.DictWriter(fh, fieldnames=list(SummaryResult.__dataclass_fields__.keys()))
        writer.writeheader()
        for row in summaries:
            writer.writerow(row.__dict__)


def fmt_int(value: float) -> str:
    return f"{int(round(value)):,}"


def fmt_ms(value: float) -> str:
    return f"{value:.1f}"


def summary_lookup(summaries: Sequence[SummaryResult]) -> dict[tuple[str, int, str, int], SummaryResult]:
    return {(s.table, s.total_cache, s.node_label, s.epsilon): s for s in summaries}


def available_cache_sizes(summaries: Sequence[SummaryResult], table: str) -> list[int]:
    return sorted({s.total_cache for s in summaries if s.table == table})


def available_epsilons(summaries: Sequence[SummaryResult], table: str) -> list[int]:
    return sorted({s.epsilon for s in summaries if s.table == table})


def generated_single_vs_three(params: PaperParams, summaries: Sequence[SummaryResult]) -> str:
    lookup = summary_lookup(summaries)
    ks = available_cache_sizes(summaries, TABLE_SINGLE_VS_THREE)
    row_end = r"\\"
    labels = ("single", "S1", "S2", "S3")

    def cells(metric: str) -> list[str]:
        out = []
        for k in ks:
            for label in labels:
                s = lookup[(TABLE_SINGLE_VS_THREE, k, label, params.default_epsilon)]
                if metric == "metadata":
                    out.append(fmt_int(s.metadata_download_bytes_mean))
                elif metric == "ldp":
                    out.append(fmt_int(s.ldp_report_bytes_mean))
                else:
                    out.append(fmt_ms(s.query_rtt_ms_mean))
        return out

    metadata = cells("metadata")
    ldp = cells("ldp")
    latency = cells("latency")
    align = "l" + "r" * (4 * len(ks))
    group_header = " & ".join(f"\\multicolumn{{4}}{{c}}{{$K={fmt_int(k)}$}}" for k in ks) + f" {row_end}"
    cmidrules = " ".join(f"\\cmidrule(lr){{{2 + 4 * i}-{5 + 4 * i}}}" for i in range(len(ks)))
    metric_header = "\\textbf{Metric}"
    for _ in ks:
        metric_header += " & \\textbf{Single tier} & \\textbf{$S_1$} & \\textbf{$S_2$} & \\textbf{$S_3$}"
    metric_header += f" {row_end}"

    def metric_row(name: str, values: list[str]) -> str:
        return name + " & " + " & ".join(values) + " " + row_end

    return "\n".join([
        "% Generated by CDN/scripts/run_retrieval_tables.py",
        "\\begin{table*}[t]",
        "\\centering",
        "\\small",
        f"\\begin{{tabular}}{{{align}}}",
        "\\toprule",
        "& " + group_header,
        cmidrules,
        metric_header,
        "\\midrule",
        metric_row("Metadata (bytes)", metadata),
        metric_row("LDP report (bytes)", ldp),
        metric_row("Latency (ms)", latency),
        "\\bottomrule",
        "\\end{tabular}",
        "\\small",
        "\\caption{Metadata size, LDP report size, and end-to-end latency for single-tier and three-tier deployments under \\cacheI. In the three-tier setting, costs are reported separately for the serving tier.}",
        f"\\label{{{TABLE_SINGLE_VS_THREE}}}",
        "\\end{table*}",
        "",
    ])


def generated_rtt_epsilon(params: PaperParams, summaries: Sequence[SummaryResult]) -> str:
    lookup = summary_lookup(summaries)
    ks = available_cache_sizes(summaries, TABLE_RTT_EPSILON)
    epsilons = available_epsilons(summaries, TABLE_RTT_EPSILON)
    row_end = r"\\"
    align = "l" + "r" * (3 * len(ks))
    lines = [
        "% Generated by CDN/scripts/run_retrieval_tables.py",
        "\\begin{table}[t]",
        "\\centering",
        "\\small",
        f"\\begin{{tabular}}{{{align}}}",
        "\\toprule",
        "& " + " & ".join(f"\\multicolumn{{3}}{{c}}{{$K={fmt_int(k)}$}}" for k in ks) + f" {row_end}",
        " ".join(f"\\cmidrule(lr){{{2 + 3 * i}-{4 + 3 * i}}}" for i in range(len(ks))),
        "\\textbf{$\\varepsilon$}" + (" & \\textbf{$S_1$} & \\textbf{$S_2$} & \\textbf{$S_3$}" * len(ks)) + f" {row_end}",
        "\\midrule",
    ]
    for eps in epsilons:
        values = []
        for k in ks:
            for label in ("S1", "S2", "S3"):
                values.append(fmt_ms(lookup[(TABLE_RTT_EPSILON, k, label, eps)].query_rtt_ms_mean))
        lines.append(f"${eps}$ & " + " & ".join(values) + " " + row_end)
    lines.extend([
        "\\bottomrule",
        "\\end{tabular}",
        "\\small",
        f"\\caption{{\\cacheII end-to-end latency (ms) as a function of the OUE privacy budget $\\varepsilon$ with $r={params.subset_rounds}$. }}",
        f"\\label{{{TABLE_RTT_EPSILON}}}",
        "\\end{table}",
        "",
    ])
    return "\n".join(lines)

def write_tex_fragments(paths: RuntimePaths, params: PaperParams, summaries: Sequence[SummaryResult], only: str | None) -> None:
    tables = {s.table for s in summaries}
    if TABLE_SINGLE_VS_THREE in tables and only in (None, TABLE_SINGLE_VS_THREE):
        (paths.output_dir / "single-vs-three-tier.generated.tex").write_text(generated_single_vs_three(params, summaries))
    if TABLE_RTT_EPSILON in tables and only in (None, TABLE_RTT_EPSILON):
        (paths.output_dir / "rtt-epsilon-tier.generated.tex").write_text(generated_rtt_epsilon(params, summaries))


def terminal_tables(params: PaperParams, summaries: Sequence[SummaryResult]) -> str:
    """Tables 4 and 5 (this run's results) as Markdown, for the terminal."""
    lookup = summary_lookup(summaries)
    out: list[str] = []
    ks = available_cache_sizes(summaries, TABLE_SINGLE_VS_THREE)
    if ks:
        out += ["## Results: Cache-I metadata size, LDP report size and end-to-end latency (should be consistent with Table 4 in the paper)", ""]
        labels = ("single", "S1", "S2", "S3")
        for k in ks:
            out += [f"K = {k:,}", "", "| Metric | Single tier | S1 | S2 | S3 |", "|---|---:|---:|---:|---:|"]
            for metric, name, field_name, fmt in (
                ("metadata", "Metadata (bytes)", "metadata_download_bytes_mean", fmt_int),
                ("ldp", "LDP report (bytes)", "ldp_report_bytes_mean", fmt_int),
                ("latency", "Latency (ms)", "query_rtt_ms_mean", fmt_ms),
            ):
                cells = []
                for label in labels:
                    s = lookup.get((TABLE_SINGLE_VS_THREE, k, label, params.default_epsilon))
                    cells.append("n/a" if s is None else fmt(getattr(s, field_name)))
                out.append(f"| {name} | " + " | ".join(cells) + " |")
            out.append("")
        pir = [s for s in summaries if s.table == TABLE_SINGLE_VS_THREE]
        if pir:
            q = mean([s.query_upload_bytes_mean for s in pir])
            r = mean([s.query_response_download_bytes_mean for s in pir])
            setup = mean([s.setup_upload_bytes_mean for s in pir])
            out += [f"PIR query: {fmt_int(q)} B; PIR response: {fmt_int(r)} B; "
                    f"one-time PIR setup: {setup / 1e6:.2f} MB", ""]
    ks = available_cache_sizes(summaries, TABLE_RTT_EPSILON)
    if ks:
        epsilons = available_epsilons(summaries, TABLE_RTT_EPSILON)
        out += [f"## Results: Cache-II end-to-end latency (ms) vs. epsilon, r={params.subset_rounds} (should be consistent with Table 5 in the paper)",
                "",
                "| ε | " + " | ".join(f"K={k:,} {t}" for k in ks for t in ("S1", "S2", "S3")) + " |",
                "|---|" + "---:|" * (3 * len(ks))]
        for eps in epsilons:
            cells = []
            for k in ks:
                for label in ("S1", "S2", "S3"):
                    s = lookup.get((TABLE_RTT_EPSILON, k, label, eps))
                    cells.append("n/a" if s is None else fmt_ms(s.query_rtt_ms_mean))
            out.append(f"| {eps} | " + " | ".join(cells) + " |")
        out.append("")
    return "\n".join(out)


def write_manifest(paths: RuntimePaths, params: PaperParams, cases: Sequence[Case], args: argparse.Namespace, dry_run: bool) -> None:
    manifest = {
        "dry_run": dry_run,
        "created_at": datetime.now().isoformat(timespec="seconds"),
        "tex": None if args.tex is None else str(args.tex),
        "netem_delay_ms": args.netem_delay_ms,
        "netem_dev": args.netem_dev,
        "cdn_root": str(paths.cdn_root),
        "onion_source": str(paths.onion_source),
        "onion_variants": str(paths.onion_variants),
        "params": {"item_size_bytes": params.item_size_bytes, "runs": args.runs or params.runs, "cache_sizes": list(params.cache_sizes), "tier_ratio": list(params.tier_ratio), "default_epsilon": params.default_epsilon, "sd_pir_epsilons": list(params.sd_pir_epsilons), "subset_rounds": params.subset_rounds, "promotion_threshold": params.promotion_threshold, "promotion_batch_size": params.promotion_batch_size, "miss_batch_fraction": params.miss_batch_fraction},
        "cases": [case.__dict__ for case in cases],
    }
    (paths.output_dir / "manifest.json").write_text(json.dumps(manifest, indent=2, sort_keys=True) + "\n")


def parse_csv_ints(values: Sequence[str] | None) -> set[int] | None:
    if not values:
        return None
    out: set[int] = set()
    for value in values:
        for part in value.split(","):
            part = part.strip()
            if part:
                out.add(int(part))
    return out


def dry_run(paths: RuntimePaths, params: PaperParams, cases: Sequence[Case], args: argparse.Namespace) -> None:
    ensure_dirs(paths)
    for case in cases:
        write_case_configs(case, params, paths, args.base_port, args.sidecar_base_port)
    write_manifest(paths, params, cases, args, dry_run=True)
    print(f"[dry-run] parsed params: {params}")
    print(f"[dry-run] planned cases: {len(cases)}")
    print(f"[dry-run] wrote configs and manifest under {paths.output_dir}")


def run_all(paths: RuntimePaths, params: PaperParams, cases: Sequence[Case], args: argparse.Namespace, k_filter: set[int] | None) -> None:
    ensure_dirs(paths)
    write_manifest(paths, params, cases, args, dry_run=False)
    build_cdn(paths)
    build_required_variants(paths, params, args.only, k_filter)
    raw: list[RawResult] = []
    for case in cases:
        raw.extend(run_case(case, params, paths, args.base_port, args.sidecar_base_port))
        summaries = summarize(raw)
        write_csvs(paths, raw, summaries)
    summaries = summarize(raw)
    write_csvs(paths, raw, summaries)
    write_tex_fragments(paths, params, summaries, args.only)
    print()
    print(terminal_tables(params, summaries))
    print(f"[retrieval] wrote {paths.output_dir / 'raw_retrieval.csv'}")
    print(f"[retrieval] wrote {paths.output_dir / 'summary_retrieval.csv'}")
    print(f"[retrieval] output dir: {paths.output_dir}")


class ScriptTests(unittest.TestCase):
    SAMPLE = r"""
All reported timings are wall-clock averages across 10 runs. Throughout the evaluation, we fix the object size to 22.5KB.
\begin{table*}[t]
& \multicolumn{4}{c}{$K=5{,}000$} & \multicolumn{4}{c}{$K=15{,}000$} \\
\label{tab:single-vs-three-tier}
\end{table*}
In the three-tier deployment, the same total budget is split across $S_1,S_2,S_3$ in a $2{:}3{:}5$ ratio.
The default per-request LDP budget is $\varepsilon=3$. For SD-PIR, we set the OUE repetition count to $r=10$.
Unless varied in a sensitivity experiment, we use $\beta=30$ and $c=10$.
\begin{table}[t]
$1$ & 1 & 2 & 3 \\
$3$ & 1 & 2 & 3 \\
$5$ & 1 & 2 & 3 \\
\label{tab:rtt-epsilon-tier}
\end{table}
"""

    def test_parse_params(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            path = Path(td) / "impl-and-eval.tex"
            path.write_text(self.SAMPLE)
            params = parse_paper_params(path)
        self.assertEqual(params.item_size_bytes, 23040)
        self.assertEqual(params.runs, 10)
        self.assertEqual(params.cache_sizes, (5000, 15000))
        self.assertEqual(params.split_for(5000), (1000, 1500, 2500))
        self.assertEqual(params.sd_pir_epsilons, (1, 3, 5))

    def test_default_params_match_paper(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            path = Path(td) / "impl-and-eval.tex"
            path.write_text(self.SAMPLE)
            self.assertEqual(parse_paper_params(path), PAPER_PARAMS)

    def test_metrics_parser(self) -> None:
        metrics = parse_metrics_line("hello\nMETRICS mode=full metadata_download_bytes=58109 dp_report_upload_bytes=628 query_rtt_ms=304.8\n")
        self.assertEqual(metrics["metadata_download_bytes"], "58109")
        self.assertEqual(metrics["dp_report_upload_bytes"], "628")
        self.assertEqual(metrics["query_rtt_ms"], "304.8")

    def test_terminal_tables(self) -> None:
        def summary(table: str, k: int, label: str, eps: int, metadata: float, rtt: float) -> SummaryResult:
            vals = dict.fromkeys([f for f in SummaryResult.__dataclass_fields__ if f.endswith(("_mean", "_std"))], 0.0)
            vals.update(metadata_download_bytes_mean=metadata, query_rtt_ms_mean=rtt)
            return SummaryResult(table=table, topology="3tier", mode="pir-full", total_cache=k, node_label=label,
                                 node_name=label, catalog_size=k, epsilon=eps, runs=1, **vals)
        rows = [summary(TABLE_SINGLE_VS_THREE, 5000, "single", 3, 58110, 400.0)]
        rows += [summary(TABLE_RTT_EPSILON, 5000, t, 1, 0, 300.0) for t in ("S1", "S2", "S3")]
        text = terminal_tables(PAPER_PARAMS, rows)
        self.assertIn("consistent with Table 4", text)
        self.assertIn("| Metadata (bytes) | 58,110 |", text)
        self.assertIn("consistent with Table 5", text)
        self.assertIn("| 1 | 300.0 | 300.0 | 300.0 |", text)

    def test_config_generation(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            paths = RuntimePaths(root, root / "CDN", root / "OnionPIRv2", root / "CDN/.eval-build/onion", root / "out", root / "out/configs", root / "out/logs", root / "CDN/target/release")
            params = PaperParams(23040, 10, (5000, 15000), (2, 3, 5), 3, (1, 3, 5), 10, 30, 10)
            case = Case(TABLE_SINGLE_VS_THREE, "3tier", "pir-full", 5000, "S2", "regional", 1500, 3, 10)
            text = cdn_config(case, params, paths, 50003, 9091)
        self.assertIn("cache_capacity=1000", text)
        self.assertIn("cache_capacity=1500", text)
        self.assertIn("cache_capacity=2500", text)
        self.assertIn("pir_promotion_threshold=30", text)
        self.assertIn("pir_promotion_batch_size=10", text)


def parse_args(argv: Sequence[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Run live CDN/PIR retrieval experiments (paper Tables 4 and 5)")
    parser.add_argument("--tex", type=Path, default=None, help="Optional: parse parameters from the paper's LaTeX instead of PAPER_PARAMS")
    parser.add_argument("--params-json", type=Path, default=None, help="Optional: JSON file overriding fields of PAPER_PARAMS")
    parser.add_argument("--netem-delay-ms", type=float, default=None, help="Emulate network delay with tc netem (requires sudo)")
    parser.add_argument("--netem-dev", default="lo", help="Interface for --netem-delay-ms (default: lo)")
    parser.add_argument("--output-dir", type=Path)
    parser.add_argument("--onion-source", type=Path)
    parser.add_argument("--onion-variants", type=Path)
    parser.add_argument("--runs", type=int, help="Override the run count (paper: 10)")
    parser.add_argument("--only", choices=[TABLE_SINGLE_VS_THREE, TABLE_RTT_EPSILON])
    parser.add_argument("--k", action="append", help="Comma-separated K filter, e.g. 5000 or 5000,15000")
    parser.add_argument("--epsilon", action="append", help="Comma-separated epsilon filter for tab:rtt-epsilon-tier")
    parser.add_argument("--base-port", type=int, default=DEFAULT_BASE_PORT)
    parser.add_argument("--sidecar-base-port", type=int, default=DEFAULT_SIDECAR_PORT)
    parser.add_argument("--dry-run", action="store_true")
    parser.add_argument("--self-test", action="store_true")
    return parser.parse_args(argv)


def main(argv: Sequence[str]) -> int:
    args = parse_args(argv)
    if args.self_test:
        suite = unittest.defaultTestLoader.loadTestsFromTestCase(ScriptTests)
        return 0 if unittest.TextTestRunner(verbosity=2).run(suite).wasSuccessful() else 1
    params = load_params(args)
    k_filter = parse_csv_ints(args.k)
    eps_filter = parse_csv_ints(args.epsilon)
    cases = cases_for(params, args.only, k_filter, eps_filter, args.runs)
    if not cases:
        raise SystemExit("no cases selected")
    paths = RuntimePaths.from_args(args)
    if args.dry_run:
        dry_run(paths, params, cases, args)
    else:
        with netem_delay(args.netem_delay_ms, args.netem_dev):
            run_all(paths, params, cases, args, k_filter)
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main(sys.argv[1:]))
    except KeyboardInterrupt:
        raise SystemExit(130)
