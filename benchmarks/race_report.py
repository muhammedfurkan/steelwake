"""Summarize a five-repetition, seven-server run of race.py: python3 race_report.py <run directory>."""

import json
import sys
from html import escape
from collections import Counter
from pathlib import Path
from statistics import median

d = Path(sys.argv[1])
labels = {
    "steelwake-tpc": "Steelwake TPC",
    "hyper-tpc": "Hyper TPC",
    "hyper": "Hyper",
    "axum": "Axum",
    "actix": "Actix Web",
    "fiber": "Fiber",
    "fastify": "Fastify",
}
routes = {
    "plaintext": ("GET /", 200),
    "json": ("GET /json", 200),
    "path_query": ("GET /users/42?verbose=true", 200),
    "post_valid": ("POST /items (201)", 201),
    "post_invalid": ("POST /items (422)", 422),
    "not_found": ("GET /nope (404)", 404),
}
rows = [json.loads(line) for line in (d / "raw.jsonl").read_text().splitlines()]
if len(rows) != len(routes) * len(labels) * 5:
    raise ValueError(
        "Expected five complete repetitions of all seven servers and six routes"
    )
cells = {}
for row in rows:
    key = (row["run"], row["route"], row["server"])
    expected_status = str(routes[row["route"]][1])
    if (
        key in cells
        or row["errors"]
        or row["requests"] <= 0
        or row["statuses"] != {expected_status: row["requests"]}
    ):
        raise ValueError(f"Invalid measurement: {key}")
    cells[key] = row
rankings = []
wins = Counter()
duels = Counter()
route_table = [
    "| Route | Steelwake req/s | Fastest rival (median req/s) | Difference | First-place finishes | Ranks across repetitions |",
    "|---|---:|---|---:|---:|---|",
]
shortfalls = [
    "| Route | Largest increase needed to tie | Rival | Round |",
    "|---|---:|---|---:|",
]
full = [
    "| Route | " + " | ".join(labels.values()) + " |",
    "|---|" + "---:|" * len(labels),
]
latency = [full[0], full[1]]
for route, (label, _) in routes.items():
    positions = []
    medians = {
        n: median(cells[i, route, n]["rps"] for i in range(1, 6)) for n in labels
    }
    rivals = [n for n in labels if n != "steelwake-tpc"]
    leader = max(rivals, key=medians.get)
    count = 0
    deficits = []
    for trial in range(1, 6):
        rates = {n: cells[trial, route, n]["rps"] for n in labels}
        steelwake_rate = rates["steelwake-tpc"]
        fastest = max(rivals, key=rates.get)
        deficits.append((rates[fastest] / steelwake_rate - 1, fastest, trial))
        rank = 1 + sum(rates[n] > steelwake_rate for n in rivals)
        positions.append(str(rank))
        winner = max(rates, key=rates.get)
        tied = [n for n in rates if rates[n] == rates[winner]]
        if len(tied) == 1:
            wins[winner] += 1
        if all(steelwake_rate > rates[n] for n in rivals):
            count += 1
        for n in rivals:
            duels[n] += steelwake_rate > rates[n]
        rankings.append(
            f"| {label} | {trial} | {', '.join(labels[n] for n in tied)} | {rates[winner]:,.0f} | {rank} | {steelwake_rate:,.0f} |"
        )
    deficit, fastest, trial = max(deficits)
    shortfalls.append(
        f"| {label} | {max(0, deficit):.1%} | {labels[fastest]} | {trial} |"
    )
    vm = medians["steelwake-tpc"]
    hm = medians[leader]
    route_table.append(
        f"| {label} | {vm:,.0f} | {labels[leader]} ({hm:,.0f}) | {vm / hm - 1:+.1%} | {count}/5 | {' · '.join(positions)} |"
    )
    full.append(
        "| " + label + " | " + " | ".join(f"{medians[n]:,.0f}" for n in labels) + " |"
    )
    latency.append(
        "| "
        + label
        + " | "
        + " | ".join(
            f"{median(cells[i, route, n]['latency_us']['p99'] for i in range(1, 6)):,.0f}"
            for n in labels
        )
        + " |"
    )
body = (
    f"Seven implementations competed on six routes in five repetitions. Steelwake finished strictly ahead of every rival in **{wins['steelwake-tpc']}/30 races**. Each participant ran in a fresh process, with a shuffled order for each race. See [environment.json](environment.json) for build versions and CPU assignments.\n\n"
    + "\n".join(route_table)
    + "\n\nThe rival column compares medians. Ranks and first-place counts use individual repetitions."
)
doc = [
    "# Full-field HTTP/1.1 results",
    "",
    body.strip(),
    "",
    "## Throughput medians (req/s)",
    "",
    *full,
    "",
    "## Median p99 latency (µs)",
    "",
    "Closed-loop latency at 96 connections. Rankings above score throughput.",
    "",
    *latency,
    "",
    "## Head-to-head counts",
    "",
    "| Rival | Steelwake wins in 30 pairs | Rival's sole first-place finishes |",
    "|---|---:|---:|",
]
for key, label in labels.items():
    if key != "steelwake-tpc":
        doc.append(f"| {label} | {duels[key]}/30 | {wins[key]}/30 |")
doc.extend(
    [
        "",
        "## Worst observed gap by route",
        "",
        "For each route this is the throughput uplift needed to tie the fastest rival in the most unfavorable repetition, holding the rival's measured rate fixed. A strictly higher rate is required for a win.",
        "",
        *shortfalls,
        "",
        "## Each race",
        "",
        "| Route | Round | Winner | Winner req/s | Steelwake rank | Steelwake req/s |",
        "|---|---:|---|---:|---:|---:|",
        *rankings,
        "",
        "All 210 samples reported the expected status for every measured response, with zero load-generator errors. Each server also passed the existing benchmark's route checks before measurement. Per-sample latency distributions, server order, status counts and startup time are in [raw.jsonl](raw.jsonl). See [environment.json](environment.json) for settings and versions.",
        "",
        "Reproduce on the Linux host from the benchmark workspace with the locked release binaries, installed Fastify dependencies and the built Fiber binary. Run `python3 race.py --out results/<new-directory>`. Build all Rust binaries with `cargo build --release --locked`, install Fastify with `npm ci` in fastify/ and build Fiber with `go build -mod=readonly -o fiber-bench .` in fiber/. The default runner settings reproduce this full-field protocol.",
        "",
    ]
)
(d / "results.md").write_text("\n".join(doc))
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
    svg.append(
        f'<text x="{246 + (run - 1) * 148}" y="83" text-anchor="middle">Repetition {run}</text>'
    )
for i, (route, (label, _)) in enumerate(routes.items()):
    y = 94 + i * 51
    svg.append(f'<text x="18" y="{y + 26}">{escape(label)}</text>')
    for run in range(1, 6):
        sample = {server: cells[run, route, server]["rps"] for server in labels}
        rival = max(
            (name for name in labels if name != "steelwake-tpc"), key=sample.get
        )
        delta = (sample["steelwake-tpc"] / sample[rival] - 1) * 100
        bg, ink = (
            ("#d9f1e8", "#135341")
            if delta > 0
            else ("#f9e1db", "#8b3527")
            if delta < 0
            else ("#e8e9ed", "#374151")
        )
        x = 175 + (run - 1) * 148
        svg.extend(
            [
                f'<rect x="{x}" y="{y}" width="141" height="45" rx="3" fill="{bg}"/>',
                f'<text x="{x + 70}" y="{y + 19}" text-anchor="middle" font-weight="600" fill="{ink}">{delta:+.1f}%</text>',
                f'<text x="{x + 70}" y="{y + 36}" text-anchor="middle" font-size="12" fill="{ink}">vs {labels[rival]}</text>',
            ]
        )
svg.append("</g></svg>")
(d / "races.svg").write_text("\n".join(svg) + "\n")

print("\n".join(route_table))
print("\n".join(shortfalls))
print(
    "First places:",
    dict(wins),
    "Paired wins:",
    dict(duels),
    "requests",
    sum(r["requests"] for r in rows),
)
