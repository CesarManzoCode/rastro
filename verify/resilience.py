#!/usr/bin/env python3
"""RESILIENCE: no loss and no duplicates while Kafka restarts and rastro is killed with SIGKILL.

Contract §7.4, §7.7 and §9 (RESILIENCE row) and D16.

1. Builds `build/perf/corpus.jsonl` (as `verify/perf.py`) and runs `scripts/env.py reset`.
2. `target/release/rastro loadgen --corpus` at 10 000 events/s for 180 s; meanwhile
   `docker restart rastro-kafka` at 45 s, `docker kill --signal=KILL rastro` at 105 s and
   `docker start rastro` 5 s later.
3. Waits up to 600 s until the run has `acked` rows and counts rows and duplicates by
   `$rastro_seq`.

Prints `RESILIENCE enviados=N filas=F duplicados=D reinicios=K` (K = restarts done: a successful
`restart` or `start`) and writes `build/reports/resilience.json` with `run_id`, `acked` and
`restarts` (`[{"target","action","at_s"}]`). Exit 0 when F = N, D = 0 and K >= 2, 1 otherwise;
77 when Docker, a build tool or the rastro binary is missing. Standard library only.
"""

import os
import subprocess
import sys

from lib import ch, load, service

NAME = "resilience"
RATE = 10000
DURATION_S = 180
WAIT_S = 600
MIN_RESTARTS = 2

# (at_s, target, action, docker command)
PLAN = (
    (45, "rastro-kafka", "restart", ["docker", "restart", "rastro-kafka"]),
    (105, "rastro", "kill", ["docker", "kill", "--signal=KILL", "rastro"]),
    (110, "rastro", "start", ["docker", "start", "rastro"]),
)
RESTART_ACTIONS = ("restart", "start")


# --- Pure helpers (covered by verify/test_perf.py) --------------------------------------------


def due_actions(plan, done, elapsed):
    """Indexes of the plan whose time has come and that were not run yet, in order."""
    return [i for i, step in enumerate(plan) if i not in done and elapsed >= step[0]]


def restarts_done(restarts):
    """K: successful `restart` or `start` actions."""
    return sum(1 for r in restarts if r["action"] in RESTART_ACTIONS and r.get("ok"))


def summary_line(sent, rows, duplicates, restarts):
    return f"RESILIENCE enviados={sent} filas={rows} duplicados={duplicates} reinicios={restarts}"


def passes(sent, rows, duplicates, restarts):
    return rows == sent and duplicates == 0 and restarts >= MIN_RESTARTS


# --- I/O --------------------------------------------------------------------------------------


def run_load(run_id):
    """Runs the generator and the restart plan; returns (loadgen report, restarts)."""
    report_path = os.path.join(load.PERF_DIR, f"{run_id}.loadgen.json")
    gen = load.Generator(load.loadgen_command(run_id, report_path, RATE, DURATION_S),
                         os.path.join(load.PERF_DIR, f"{run_id}.loadgen.log"))
    restarts, done = [], set()
    try:
        while True:
            for i in due_actions(PLAN, done, gen.elapsed()):
                _, target, action, cmd = PLAN[i]
                at_s = round(gen.elapsed(), 3)
                result = subprocess.run(cmd, capture_output=True, text=True)
                restarts.append({"target": target, "action": action, "at_s": at_s,
                                 "ok": result.returncode == 0,
                                 "detail": (result.stderr or result.stdout).strip()[-300:]})
                done.add(i)
            if gen.wait(0.5) and len(done) == len(PLAN):
                break
    except BaseException:
        gen.kill()
        raise
    if gen.exit_code != 0:
        raise service.Failure(f"rastro loadgen exited {gen.exit_code}: {gen.tail()}")
    return load.read_loadgen_report(report_path), restarts


def main():
    run_id = f"resilience-{service.run_stamp()}"
    data = {"run_id": run_id, "rate": RATE, "duration_s": DURATION_S, "restarts": []}
    try:
        service.require_docker()
        service.require_rastro()
        data["corpus"] = {"path": service.rel(load.CORPUS), "lines": load.build_corpus()}
        service.reset_env()
        produced, restarts = run_load(run_id)
        acked = int(produced["acked"])
        data.update(acked=acked, loadgen=produced, restarts=restarts)
        load.wait_rows(run_id, acked, WAIT_S)
        rows = ch.count(load.rows_sql(run_id))
        duplicates = int(ch.scalar(load.duplicates_sql(run_id))) if rows else 0
    except (service.Skip, service.Failure, ch.ClickHouseError, OSError, ValueError, KeyError) as e:
        return service.abort(NAME, "resilience", e, data)

    k = restarts_done(restarts)
    data.update(rows=rows, duplicates=duplicates, wait_s=WAIT_S)
    exit_code = 0 if passes(acked, rows, duplicates, k) else 1
    return service.finish(NAME, [summary_line(acked, rows, duplicates, k)], exit_code, data)


if __name__ == "__main__":
    sys.exit(main())
