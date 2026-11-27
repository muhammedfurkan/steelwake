#!/usr/bin/env python3
"""Plot the paired throughput margin over the fastest rival from the adjacent raw.jsonl."""
from collections import defaultdict
from html import escape
import json
from pathlib import Path

folder = Path(__file__).resolve().parent
rates = defaultdict(dict)
for line in (folder / "raw.jsonl").read_text().splitlines():
    row = json.loads(line)
    rates[row["route"], row["run"]][row["server"]] = row["rps"]

routes = [
    ("plaintext", "Plaintext"), ("json", "JSON"), ("path_query", "Typed path + query"),
    ("post_valid", "POST · 201"), ("post_invalid", "POST · 422"), ("not_found", "Missing route · 404"),
]
labels = {"hyper-tpc":"Hyper TPC", "hyper":"Hyper", "axum":"Axum", "actix":"Actix Web", "fiber":"Fiber", "fastify":"Fastify"}
svg = [
    '<svg xmlns="http://www.w3.org/2000/svg" width="930" height="410" viewBox="0 0 930 410" role="img" aria-labelledby="title desc">',
    '<title id="title">Steelwake versus the fastest rival in every race</title>',
    '<desc id="desc">Each cell shows the throughput difference and the fastest competing server in that repetition. Positive values are wins.</desc>',
    '<rect width="100%" height="100%" fill="white"/>',
    '<g font-family="system-ui,sans-serif" fill="#233449" font-size="13">',
    '<text x="18" y="29" font-size="19" font-weight="600">Steelwake throughput versus the fastest rival</text>',
    '<text x="18" y="52">Seven servers · two server vCPUs · 96 keep-alive connections</text>',
]
for run in range(1, 6):
    svg.append(f'<text x="{246+(run-1)*148}" y="83" text-anchor="middle">Repetition {run}</text>')
for i, (route, label) in enumerate(routes):
    y = 94+i*51
    svg.append(f'<text x="18" y="{y+26}">{escape(label)}</text>')
    for run in range(1, 6):
        sample = rates[route, run]
        if set(sample) != {*labels, "steelwake-tpc"}:
            raise ValueError((route, run, sample))
        rival = max(labels, key=sample.get)
        delta = (sample["steelwake-tpc"]/sample[rival]-1)*100
        bg, ink = ("#d9f1e8","#135341") if delta>0 else ("#f9e1db","#8b3527") if delta<0 else ("#e8e9ed","#374151")
        x = 175+(run-1)*148
        svg.extend([
            f'<rect x="{x}" y="{y}" width="141" height="45" rx="3" fill="{bg}"/>',
            f'<text x="{x+70}" y="{y+19}" text-anchor="middle" font-weight="600" fill="{ink}">{delta:+.1f}%</text>',
            f'<text x="{x+70}" y="{y+36}" text-anchor="middle" font-size="12" fill="{ink}">vs {labels[rival]}</text>',
        ])
svg.append('</g></svg>')
(folder / "races.svg").write_text("\n".join(svg)+"\n")
