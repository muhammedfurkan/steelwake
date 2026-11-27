#!/usr/bin/env python3
"""Render five paired throughput measurements per route as an SVG. Usage: paired.py samples.txt chart.svg"""
from collections import defaultdict
from html import escape
from math import ceil, floor
from pathlib import Path
import re
import sys

routes = {
    "plaintext": ("Plaintext", 200),
    "json": ("JSON", 200),
    "path_query": ("Typed path + query", 200),
    "post_valid": ("POST · 201", 201),
    "post_invalid": ("POST · 422", 422),
    "not_found": ("Missing route · 404", 404),
}
rates = defaultdict(list)
for line in Path(sys.argv[1]).read_text().splitlines():
    sample = re.fullmatch(r"(\S+)\s+(\S+)\s+rps=\s*(\d+)\s+user=[\d.]+us sys=[\d.]+us per req\s+status=(\d+):([1-9]\d*) err=0", line)
    if not sample:
        raise ValueError(line)
    server, route, rps, status, _ = sample.groups()
    if server not in ("hyper", "tpc:selected") or int(status) != routes[route][1]:
        raise ValueError(line)
    rates[route, server].append(int(rps))

gaps = {}
for route in routes:
    steelwake, hyper = rates[route, "tpc:selected"], rates[route, "hyper"]
    if len(steelwake) != 5 or len(hyper) != 5:
        raise ValueError(f"Expected five pairs for {route}")
    gaps[route] = [100 * (s / h - 1) for s, h in zip(steelwake, hyper)]

low = min(-5, 5 * floor(min(map(min, gaps.values())) / 5))
high = max(5, 5 * ceil(max(map(max, gaps.values())) / 5))

def x(value):
    return 175 + 590 * (value - low) / (high - low)

svg = [
    '<svg xmlns="http://www.w3.org/2000/svg" width="880" height="350" viewBox="0 0 880 350" role="img" aria-labelledby="title desc">',
    '<title id="title">Steelwake throughput compared with Hyper</title>',
    '<desc id="desc">Each dot is a paired repetition. Dots to the right of zero indicate higher throughput for Steelwake.</desc>',
    '<rect width="100%" height="100%" fill="white"/>',
    '<g font-family="system-ui,sans-serif" font-size="13" fill="#263449">',
    '<text x="18" y="26" font-size="18" font-weight="600">Throughput difference from Hyper</text>',
    '<text x="18" y="48">One dot per paired repetition · 96 keep-alive connections · two server workers</text>',
    '<text x="820" y="78" text-anchor="middle">Wins</text>',
]
for tick in range(low, high + 1, 5):
    stroke = "#35445a" if tick == 0 else "#dce2e8"
    svg.append(f'<path d="M{x(tick):.1f} 87v230" stroke="{stroke}"/>')
    svg.append(f'<text x="{x(tick):.1f}" y="78" text-anchor="middle">{tick:+d}%</text>')
for i, (route, (label, _)) in enumerate(routes.items()):
    y = 108 + i * 38
    svg.append(f'<text x="18" y="{y + 4}">{escape(label)}</text>')
    for j, gap in enumerate(gaps[route]):
        color = "#16745c" if gap > 0 else "#b2472f"
        svg.append(f'<circle cx="{x(gap):.1f}" cy="{y + (j - 2) * 2}" r="4.5" fill="{color}" stroke="white"><title>Pair {j+1}: {gap:+.2f}%</title></circle>')
    wins = sum(delta > 0 for delta in gaps[route])
    svg.append(f'<text x="820" y="{y + 4}" text-anchor="middle">{wins}/5</text>')
svg += ['</g>', '</svg>']
Path(sys.argv[2]).write_text("\n".join(svg) + "\n")
