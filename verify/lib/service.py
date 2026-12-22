"""Shared plumbing of the verification scripts that need services (contract §8 and §9).

Docker reachability (exit 77 when absent), `scripts/env.py reset`, the rastro binary and the JSON
report with `lines`, `exit_code` and `generated_at`. Standard library only.
"""

import datetime
import json
import os
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
REPORTS = os.path.join(ROOT, "build", "reports")
RASTRO = os.path.join(ROOT, "target", "release", "rastro")
ENV_SCRIPT = os.path.join(ROOT, "scripts", "env.py")
KAFKA_BROKERS = "127.0.0.1:19092"
KAFKA_TOPIC = "exceptions"
SKIP_EXIT = 77


class Skip(Exception):
    """A tool, Docker or a permission is missing: the script exits 77."""


class Failure(Exception):
    """The verification cannot finish: the script exits 1."""


def now_iso():
    return datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds").replace("+00:00", "Z")


def run_stamp():
    return datetime.datetime.now(datetime.timezone.utc).strftime("%Y%m%dT%H%M%SZ")


def rel(path):
    return os.path.relpath(path, ROOT)


def report(name, lines, exit_code, data=None, reports_dir=REPORTS):
    """Writes `build/reports/<name>.json` with the printed lines, the exit code and `data`."""
    body = {"lines": list(lines), "exit_code": exit_code, "generated_at": now_iso()}
    body.update(data or {})
    os.makedirs(reports_dir, exist_ok=True)
    path = os.path.join(reports_dir, f"{name}.json")
    with open(path, "w", encoding="utf-8") as f:
        json.dump(body, f, ensure_ascii=False, indent=1)
        f.write("\n")
    return path


def docker_reachable():
    try:
        return subprocess.run(["docker", "info"], capture_output=True).returncode == 0
    except FileNotFoundError:
        return False


def require_docker():
    if not docker_reachable():
        raise Skip("Docker is not reachable (`docker info` failed)")


def reset_env(symbol_cache_bytes=None):
    """`scripts/env.py reset`: empty tables and a fresh `rastro` container.

    `symbol_cache_bytes` sets `RASTRO_SYMBOL_CACHE_BYTES` of the recreated container (default of
    `scripts/env.py` when None).
    """
    cmd = [sys.executable, ENV_SCRIPT, "reset"]
    if symbol_cache_bytes is not None:
        cmd += ["--symbol-cache-bytes", str(symbol_cache_bytes)]
    result = subprocess.run(cmd, capture_output=True, text=True)
    if result.returncode == SKIP_EXIT:
        raise Skip("scripts/env.py reset: Docker is not reachable")
    if result.returncode != 0:
        detail = (result.stderr or result.stdout).strip()[-1000:]
        raise Failure(f"scripts/env.py reset exited {result.returncode}: {detail}")


def prepare(symbol_cache_bytes=None):
    """What every service script does first: check Docker, then reset the environment."""
    require_docker()
    reset_env(symbol_cache_bytes)


def require_rastro(path=RASTRO):
    if not os.access(path, os.X_OK):
        raise Skip(f"{rel(path)} missing; run `cargo build --release --locked`")


def loadgen(file, run_id, report_path, rastro=RASTRO):
    """`rastro loadgen --file` to the host listener of Kafka; returns its JSON report."""
    require_rastro(rastro)
    cmd = [rastro, "loadgen", "--brokers", KAFKA_BROKERS, "--topic", KAFKA_TOPIC,
           "--run-id", run_id, "--report", report_path, "--file", file]
    result = subprocess.run(cmd, capture_output=True, text=True)
    if result.returncode != 0:
        detail = (result.stderr or result.stdout).strip()[-1000:]
        raise Failure(f"rastro loadgen exited {result.returncode}: {detail}")
    with open(report_path, encoding="utf-8") as f:
        return json.load(f)


def write_jsonl(path, lines):
    """Writes already serialized lines (str) or objects (compact JSON), one per line."""
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as f:
        for line in lines:
            text = line if isinstance(line, str) else json.dumps(line, ensure_ascii=False, separators=(",", ":"))
            if "\n" in text:
                raise ValueError("a JSONL line cannot contain a newline")
            f.write(text + "\n")


def finish(name, lines, exit_code, data=None):
    for line in lines:
        print(line, flush=True)
    report(name, lines, exit_code, data)
    return exit_code


def abort(name, script, error, data=None):
    """Reports a run that stopped early: 77 for `Skip`, 1 otherwise."""
    code = SKIP_EXIT if isinstance(error, Skip) else 1
    print(f"{script}: {error}", file=sys.stderr, flush=True)
    report(name, [], code, dict(data or {}, error=str(error)))
    return code
