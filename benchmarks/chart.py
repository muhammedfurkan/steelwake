#!/usr/bin/env python3
"""Draws a grouped bar chart (requests/s, median of the repetitions) from results/<run>/raw.jsonl as a standalone SVG.
Standard library only. Usage: python3 chart.py results/<run> [out.svg]"""
import json, statistics, sys, collections, pathlib

run = pathlib.Path(sys.argv[1])
out = pathlib.Path(sys.argv[2]) if len(sys.argv) > 2 else run / "throughput.svg"
rows = [json.loads(l) for l in (run / "raw.jsonl").read_text().splitlines() if l.strip()]
data = collections.defaultdict(list)
for r in rows:
    data[(r["server"], r["route"])].append(r["rps"])
med = {k: statistics.median(v) for k, v in data.items()}
servers = [s for s in ["hyper", "hyper-tpc", "axum", "actix", "steelwake", "steelwake-tpc", "fiber", "fastify"] if any(k[0] == s for k in med)]
routes = [r for r in ["plaintext", "json", "path_query", "post_valid", "post_invalid", "not_found"] if any(k[1] == r for k in med)]
labels = {"plaintext": "GET /", "json": "GET /json", "path_query": "GET /users/42?verbose=true", "post_valid": "POST /items (valid)",
          "post_invalid": "POST /items (invalid, 422)", "not_found": "GET /nope (404)"}
colors = {"hyper": "#8b9bb4", "axum": "#6f87a8", "actix": "#a3b3c9", "hyper-tpc": "#5d7391", "steelwake": "#0f766e", "steelwake-tpc": "#14b8a6", "fiber": "#c9b28a", "fastify": "#d6a5a5"}
peak = max(med.values())
W, left, right, top = 980, 250, 90, 70
bar_h, gap, group_gap = 14, 3, 16
group_h = len(servers) * (bar_h + gap) + group_gap
H = top + len(routes) * group_h + 40
plot_w = W - left - right
svg = [f'<svg xmlns="http://www.w3.org/2000/svg" width="{W}" height="{H}" viewBox="0 0 {W} {H}" font-family="-apple-system,Segoe UI,Helvetica,Arial,sans-serif" font-size="12">',
       f'<rect width="{W}" height="{H}" fill="#ffffff"/>',
       f'<text x="{left}" y="26" font-size="16" font-weight="600" fill="#111827">Requests per second (higher is better)</text>',
       f'<text x="{left}" y="46" fill="#4b5563">median of {len(next(iter(data.values())))} runs, 64 keep-alive connections, loopback, one machine (see benchmarks/README.md for the limits)</text>']
# legend
x = left
for s in servers:
    svg.append(f'<rect x="{x}" y="54" width="10" height="10" fill="{colors[s]}"/><text x="{x+14}" y="63" fill="#374151">{s}</text>')
    x += 14 + 8 * len(s) + 18
for gi, route in enumerate(routes):
    y0 = top + 20 + gi * group_h
    svg.append(f'<text x="{left-10}" y="{y0 + (len(servers)*(bar_h+gap))/2:.0f}" text-anchor="end" fill="#111827" dominant-baseline="middle">{labels[route]}</text>')
    for si, s in enumerate(servers):
        v = med.get((s, route), 0)
        w = plot_w * v / peak
        y = y0 + si * (bar_h + gap)
        svg.append(f'<rect x="{left}" y="{y}" width="{w:.1f}" height="{bar_h}" rx="2" fill="{colors[s]}"/>')
        weight = ' font-weight="600"' if s == "steelwake" else ""
        svg.append(f'<text x="{left + w + 6:.1f}" y="{y + bar_h - 3}" fill="#374151"{weight}>{v/1000:,.1f}k</text>')
svg.append("</svg>")
out.write_text("\n".join(svg) + "\n")
print("wrote", out)
