#!/usr/bin/env python3
"""Benchmark orchestrator. Starts each server fresh, checks that every route answers with the same semantics, then runs the
closed-loop load generator for several repetitions (server order shuffled per repetition) and appends one raw JSON line per
measurement to results/<stamp>/raw.jsonl together with environment.json. Nothing is summarised here: see summarize.py.

  python3 run.py --servers hyper,axum,actix,steelwake,fastify,fiber --runs 5 --duration 10 --warmup 3 --connections 64
"""
import argparse, json, os, platform, random, signal, subprocess, sys, threading, time, urllib.request, urllib.error
from pathlib import Path

HERE = Path(__file__).resolve().parent
TARGET = HERE / "target" / "release"
PORT = 18080

ROUTES = {
    "plaintext":     dict(method="GET",  path="/",                       body=None, status=200),
    "json":          dict(method="GET",  path="/json",                   body=None, status=200),
    "path_query":    dict(method="GET",  path="/users/42?verbose=true",  body=None, status=200),
    "post_valid":    dict(method="POST", path="/items",                  body='{"name":"widget","qty":7}', status=201),
    "post_invalid":  dict(method="POST", path="/items",                  body='{"name":"","qty":7}',       status=422),
    "not_found":     dict(method="GET",  path="/nope",                   body=None, status=404),
}

def pinned(cmd, cpus):
    """Prefix `cmd` with taskset on Linux when a CPU list is given (macOS cannot pin)."""
    if cpus and platform.system() == "Linux":
        return ["taskset", "-c", cpus] + cmd
    return cmd

def server_cmd(name, workers):
    env = dict(os.environ, PORT=str(PORT), WORKERS=str(workers), GOMAXPROCS=str(workers))
    if name == "hyper":   return [str(TARGET / "hyper-raw")], env
    if name == "axum":    return [str(TARGET / "axum-app")], env
    if name == "actix":   return [str(TARGET / "actix-app")], env
    if name == "steelwake":   return [str(TARGET / "steelwake-app")], env
    # Thread-per-core variants: one single-threaded runtime per worker, no work stealing (Actix always works this way).
    if name == "hyper-tpc":     return [str(TARGET / "hyper-raw-tpc")], env
    if name == "steelwake-tpc": return [str(TARGET / "steelwake-app")], dict(env, THREAD_PER_CORE="1")
    if name == "fastify": return ["node", str(HERE / "fastify" / "server.js")], env
    if name == "fiber":   return [str(HERE / "fiber" / "fiber-bench")], env
    raise SystemExit(f"unknown server {name}")

def http(method, path, body=None, timeout=3):
    req = urllib.request.Request(f"http://127.0.0.1:{PORT}{path}", data=body.encode() if body else None, method=method,
                                 headers={"content-type": "application/json"} if body else {})
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            return r.status, r.read().decode(errors="replace"), dict(r.headers)
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode(errors="replace"), dict(e.headers)

def rss_kb(pid):
    out = subprocess.run(["ps", "-o", "rss=", "-p", str(pid)], capture_output=True, text=True).stdout.strip()
    return int(out) if out else 0

def children_rss_kb(pid):
    # include child processes (node may spawn none; fiber/go none) - sum of the process tree
    out = subprocess.run(["ps", "-A", "-o", "pid=,ppid=,rss="], capture_output=True, text=True).stdout.split("\n")
    rows = [tuple(map(int, l.split())) for l in out if l.strip()]
    tree, frontier = {pid}, [pid]
    while frontier:
        cur = frontier.pop()
        for p, pp, _ in rows:
            if pp == cur and p not in tree:
                tree.add(p); frontier.append(p)
    return sum(r for p, _, r in rows if p in tree)

def start(name, workers, cpus=None):
    cmd, env = server_cmd(name, workers)
    cmd = pinned(cmd, cpus)
    t0 = time.perf_counter()
    proc = subprocess.Popen(cmd, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    while True:
        if proc.poll() is not None:
            raise RuntimeError(f"{name} exited early with {proc.returncode}")
        try:
            status, _, _ = http("GET", "/", timeout=0.5)
            if status == 200:
                return proc, time.perf_counter() - t0
        except Exception:
            pass
        if time.perf_counter() - t0 > 20:
            proc.kill(); raise RuntimeError(f"{name} did not become ready")
        time.sleep(0.005)

def verify(name):
    """Every server must give the same status for every route and the same JSON content where JSON is returned."""
    seen = {}
    for route, r in ROUTES.items():
        status, body, headers = http(r["method"], r["path"], r["body"])
        if status != r["status"]:
            raise RuntimeError(f"{name}/{route}: expected {r['status']}, got {status}: {body[:100]}")
        if route == "json":
            assert json.loads(body) == {"message": "Hello, World!"}, body
        if route == "path_query":
            assert json.loads(body) == {"id": 42, "verbose": True}, body
        if route == "post_valid":
            assert json.loads(body) == {"id": 1, "name": "widget", "qty": 7}, body
        if route == "plaintext":
            assert body == "Hello, World!", body
        seen[route] = {"status": status, "bytes": len(body), "response_headers": sorted(k.lower() for k in headers)}
    return seen

def loadgen(route, a):
    r = ROUTES[route]
    cmd = pinned([str(TARGET / "loadgen")], a.loadgen_cpus) + ["--port", str(PORT), "--path", r["path"], "--method", r["method"],
           "--connections", str(a.connections), "--duration", str(a.duration), "--warmup", str(a.warmup), "--threads", str(a.loadgen_threads)]
    if r["body"]:
        cmd += ["--body", r["body"]]
    out = subprocess.run(cmd, capture_output=True, text=True, timeout=a.duration + a.warmup + 60)
    if out.returncode != 0:
        raise RuntimeError(out.stderr[-500:])
    return json.loads(out.stdout)

def environment(a):
    def sh(*c):
        try: return subprocess.run(c, capture_output=True, text=True, timeout=20).stdout.strip()
        except Exception as e: return f"unavailable: {e}"
    meta = {}
    try:
        m = json.loads(subprocess.run(["cargo", "metadata", "--format-version", "1", "--locked"], cwd=HERE, capture_output=True, text=True).stdout)
        meta = {p["name"]: p["version"] for p in m["packages"] if p["name"] in ("axum", "actix-web", "hyper", "tokio", "steelwake", "steelwake-core", "serde_json")}
    except Exception as e:
        meta = {"error": str(e)}
    linux = platform.system() == "Linux"
    if linux:
        def read(p):
            try: return Path(p).read_text().strip()
            except Exception: return "unavailable"
        mem_kb = next((l.split()[1] for l in read("/proc/meminfo").splitlines() if l.startswith("MemTotal")), "unavailable")
        machine = {"platform": platform.platform(), "kernel": platform.release(),
                   "cpu": next((l.split(":", 1)[1].strip() for l in read("/proc/cpuinfo").splitlines() if l.startswith("model name")), sh("lscpu")),
                   "logical_cpus": str(os.cpu_count()), "memory_bytes": str(int(mem_kb) * 1024) if mem_kb.isdigit() else mem_kb,
                   "cpu_governor": read("/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor"),
                   "virtualisation": sh("systemd-detect-virt") or "none",
                   "load_average_before": os.getloadavg(),
                   "tcp": {k: read(f"/proc/sys/net/{k}") for k in ("core/somaxconn", "ipv4/ip_local_port_range", "ipv4/tcp_tw_reuse")},
                   "ulimit_n": sh("sh", "-c", "ulimit -n")}
        power = "n/a (Linux server)"
    else:
        machine = {"platform": platform.platform(), "cpu": sh("sysctl", "-n", "machdep.cpu.brand_string"),
                   "logical_cpus": sh("sysctl", "-n", "hw.ncpu"), "memory_bytes": sh("sysctl", "-n", "hw.memsize"),
                   "load_average_before": os.getloadavg()}
        power = sh("pmset", "-g", "batt")
    pinning = bool(a.server_cpus or a.loadgen_cpus) and linux
    return {
        "timestamp_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "machine": machine,
        "power": power,
        "toolchain": {"rustc": sh("rustc", "-V"), "node": sh("node", "--version"), "go": sh("go", "version")},
        "rust_crate_versions": meta,
        "fastify_version": sh("node", "-p", "require('./fastify/node_modules/fastify/package.json').version"),
        "fiber_version": sh("sh", "-c", "cd fiber && go list -m github.com/gofiber/fiber/v2"),
        "parameters": vars(a),
        "caveats": [
            (f"Server and load generator share one machine; CPUs pinned with taskset (server {a.server_cpus}, load generator {a.loadgen_cpus})."
             if pinning else "Server and load generator share one machine and CPUs are not pinned (macOS cannot pin)."),
            "Closed loop: percentiles are service time under N concurrent keep-alive connections, not latency at a fixed arrival rate.",
            "Fastify is one Node process (single event-loop thread); Fiber uses GOMAXPROCS=4; the Rust servers use 4 runtime workers.",
            "Responses differ in headers (Steelwake adds x-request-id and date; see response_headers in raw.jsonl) and in error bodies (Steelwake: problem+json; others: empty).",
            "Debug builds are not used: all Rust binaries are release (thin LTO, codegen-units=1).",
        ],
    }

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--servers", default="hyper,axum,actix,steelwake,fastify,fiber")
    ap.add_argument("--routes", default=",".join(ROUTES))
    ap.add_argument("--runs", type=int, default=5)
    ap.add_argument("--duration", type=float, default=10)
    ap.add_argument("--warmup", type=float, default=3)
    ap.add_argument("--connections", type=int, default=64)
    ap.add_argument("--loadgen-threads", type=int, default=4)
    ap.add_argument("--workers", type=int, default=4)
    ap.add_argument("--server-cpus", default=None, help="Linux only: CPU list for the server (taskset -c), e.g. 0-3")
    ap.add_argument("--loadgen-cpus", default=None, help="Linux only: CPU list for the load generator, e.g. 4-7")
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--out", default=None)
    a = ap.parse_args()
    servers = a.servers.split(","); routes = a.routes.split(",")
    out = Path(a.out or HERE / "results" / time.strftime("%Y%m%d-%H%M%S"))
    out.mkdir(parents=True, exist_ok=True)
    (out / "environment.json").write_text(json.dumps(environment(a), indent=2))
    rng = random.Random(a.seed)
    raw = open(out / "raw.jsonl", "a")
    for run in range(1, a.runs + 1):
        order = servers[:]; rng.shuffle(order)
        for name in order:
            try:
                proc, startup = start(name, a.workers, a.server_cpus)
            except Exception as e:
                raw.write(json.dumps({"server": name, "run": run, "error": str(e)}) + "\n"); raw.flush(); continue
            try:
                semantics = verify(name)
                for route in routes:
                    peak = [0]; stop = threading.Event()
                    def sample():
                        while not stop.is_set():
                            peak[0] = max(peak[0], children_rss_kb(proc.pid)); time.sleep(0.25)
                    t = threading.Thread(target=sample, daemon=True); t.start()
                    try:
                        result = loadgen(route, a)
                    finally:
                        stop.set(); t.join()
                    rec = dict(server=name, run=run, route=route, startup_s=startup, rss_peak_kb=peak[0],
                               rss_after_kb=children_rss_kb(proc.pid), semantics=semantics[route], **result)
                    raw.write(json.dumps(rec) + "\n"); raw.flush()
                    print(f"run {run} {name:8s} {route:12s} {result['rps']:10.0f} rps  p99 {result['latency_us']['p99']:6d}us  errors {result['errors']}", flush=True)
                    time.sleep(1)
            finally:
                proc.send_signal(signal.SIGTERM)
                try: proc.wait(5)
                except subprocess.TimeoutExpired: proc.kill()
            time.sleep(2)
    print("raw data:", out / "raw.jsonl")

if __name__ == "__main__":
    main()
