#!/usr/bin/env python3
"""Turns raw.jsonl into a Markdown table (median over runs, with min-max range of requests/s). Computes nothing that is not in
the raw data; ratios are plain quotients of medians."""
import json, statistics, sys
from collections import defaultdict
from pathlib import Path

d = Path(sys.argv[1])
rows = [json.loads(l) for l in open(d / "raw.jsonl") if l.strip()]
errors = [r for r in rows if "error" in r]
rows = [r for r in rows if "error" not in r]
by = defaultdict(list)
for r in rows:
    by[(r["route"], r["server"])].append(r)
servers = sorted({r["server"] for r in rows}, key=["hyper", "hyper-tpc", "axum", "actix", "steelwake", "steelwake-tpc", "fastify", "fiber"].index)
routes = list(dict.fromkeys(r["route"] for r in rows))
out = [f"# Benchmark results: {d.name}", "", "Environment: see environment.json. Raw measurements: raw.jsonl. Median of runs; range is min-max.", ""]
for route in routes:
    out += [f"## {route}", "", "| server | req/s median | req/s range | p50 µs | p95 µs | p99 µs | errors | peak RSS MiB | vs hyper-raw | vs axum |", "|---|---|---|---|---|---|---|---|---|---|"]
    med = {s: statistics.median(x["rps"] for x in by[(route, s)]) for s in servers if by[(route, s)]}
    for s in servers:
        xs = by[(route, s)]
        if not xs: continue
        m = lambda f: statistics.median(f(x) for x in xs)
        rps = [x["rps"] for x in xs]
        out.append(f"| {s} | {med[s]:,.0f} | {min(rps):,.0f}–{max(rps):,.0f} | {m(lambda x: x['latency_us']['p50']):.0f} | {m(lambda x: x['latency_us']['p95']):.0f} | {m(lambda x: x['latency_us']['p99']):.0f} | {sum(x['errors'] for x in xs)} | {m(lambda x: x['rss_peak_kb'])/1024:.1f} | {med[s]/med['hyper']:.2f}x" + (f" | {med[s]/med['axum']:.2f}x |" if 'axum' in med else " | n/a |") if 'hyper' in med else f"| {s} | {med[s]:,.0f} | {min(rps):,.0f}–{max(rps):,.0f} | {m(lambda x: x['latency_us']['p50']):.0f} | {m(lambda x: x['latency_us']['p95']):.0f} | {m(lambda x: x['latency_us']['p99']):.0f} | {sum(x['errors'] for x in xs)} | {m(lambda x: x['rss_peak_kb'])/1024:.1f} | n/a | n/a |")
    out.append("")
st = defaultdict(list)
for r in rows: st[r["server"]].append(r["startup_s"])
out += ["## Startup (spawn to first 200 on `/`)", "", "| server | median ms | samples |", "|---|---|---|"]
for s in servers: out.append(f"| {s} | {statistics.median(st[s])*1000:.0f} | {len(st[s])} |")
if errors:
    out += ["", "## Failures", ""] + [f"* {e['server']} run {e['run']}: {e['error']}" for e in errors]
(d / "results.md").write_text("\n".join(out) + "\n")
print("\n".join(out))
