#!/usr/bin/env python3
"""Run a fresh instance of each framework for every route/repetition using run.py's client and checks."""
import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import random
import signal
import socket
import subprocess

import run


@contextmanager
def server_process(name, args):
    process, startup = run.start(name, args.workers, args.server_cpus)
    try:
        yield startup
    finally:
        process.send_signal(signal.SIGTERM)
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", required=True)
    parser.add_argument("--servers", default="steelwake-tpc,hyper-tpc,hyper,axum,actix,fiber,fastify")
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--port", type=int, default=28081)
    parser.add_argument("--workers", type=int, default=2)
    parser.add_argument("--connections", type=int, default=96)
    parser.add_argument("--loadgen-threads", type=int, default=6)
    parser.add_argument("--server-cpus", default="8-9")
    parser.add_argument("--loadgen-cpus", default="10-15")
    parser.add_argument("--duration", type=float, default=4.0)
    parser.add_argument("--warmup", type=float, default=1.0)
    parser.add_argument("--seed", type=int, default=1)
    args = parser.parse_args()
    if min(args.runs, args.workers, args.connections, args.loadgen_threads, args.duration) <= 0 or args.warmup < 0:
        parser.error("counts and duration must be positive and warm-up must be nonnegative")
    servers = args.servers.split(",")
    if len(set(servers)) != len(servers):
        parser.error("server names must be unique")
    run.PORT = args.port
    os.environ.pop("THREAD_PER_CORE", None)
    for server in servers:
        run.server_cmd(server, args.workers)
    with socket.socket() as probe:
        probe.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        probe.bind(("127.0.0.1", args.port))
    for name in servers:
        with server_process(name, args):
            run.verify(name)
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    rng = random.Random(args.seed)
    with (out / "raw.jsonl").open("x") as raw:
        env = run.environment(args)
        (out / "environment.json").write_text(json.dumps(env, indent=2) + "\n")
        for trial in range(1, args.runs + 1):
            for route, spec in run.ROUTES.items():
                order = servers.copy()
                rng.shuffle(order)
                for position, name in enumerate(order, 1):
                    with server_process(name, args) as startup:
                        semantics = run.verify(name)
                        result = run.loadgen(route, args)
                        if result["requests"] == 0 or result["errors"] or result["statuses"] != {str(spec["status"]): result["requests"]}:
                            raise RuntimeError(f"unexpected load response for {name}/{route}: {result}")
                        row = dict(run=trial, position=position, server=name, route=route,
                                   startup_s=startup, semantics=semantics[route], **result)
                        raw.write(json.dumps(row) + "\n")
                        raw.flush()
                        print(f"{trial} {route} {name} {result['rps']:.0f} req/s", flush=True)


if __name__ == "__main__":
    main()
