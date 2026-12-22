#!/usr/bin/env python3
"""THROUGHPUT, METRICS and MEM (warm) or THROUGHPUT-FRIO (cold) under corpus load.

Contract §7.7, §7.8, §9 (rows THROUGHPUT, METRICS, MEM and THROUGHPUT-FRIO), D10 and D16.

1. Builds `build/perf/corpus.jsonl` from `build/js/events.jsonl` and `build/jvm/events.jsonl`
   (building them when missing).
2. `scripts/env.py reset` (cold: `--symbol-cache-bytes 0`; warm: the default 1 GiB cache).
3. `target/release/rastro loadgen --corpus --rate --duration`: warm 20 000 events/s for 300 s,
   cold 2 500 events/s for 120 s. While it runs, every 2 s, the `VmHWM` of every process of each
   container (PIDs from `docker top`, `/proc/<pid>/status`); at the end the generator's own peak
   RSS (`ru_maxrss` of its `wait4`).
4. Waits up to 600 s until the run has `acked` rows, then reads rows, duplicates by
   `$rastro_seq`, R and p99 from ClickHouse and scrapes `http://127.0.0.1:13011/metrics`.

Warm prints `THROUGHPUT ...`, `METRICS dif=X` and `MEM rss_max_total_mib=Y limite_mib=14336` and
writes `build/reports/perf_warm.json` (`run_id`, `acked`, `mem.components`, `mem.total_mib`).
Cold prints `THROUGHPUT-FRIO eventos_min=R` and writes `build/reports/perf_cold.json`.
Exit 0 when the thresholds of the mode hold, 1 otherwise; 77 when Docker, a build tool or the
rastro binary is missing. Standard library only.
"""

import argparse
import os
import sys

from lib import ch, load, service

WAIT_S = 600
SAMPLE_EVERY_S = 2
MEM_LIMIT_MIB = 14336

MODES = {
    "warm": {"rate": 20000, "duration_s": 300, "symbol_cache_bytes": None, "name": "perf_warm"},
    "cold": {"rate": 2500, "duration_s": 120, "symbol_cache_bytes": 0, "name": "perf_cold"},
}

# D10
WARM_MIN_EVENTS_PER_MIN = 1_000_000
WARM_MAX_P99_MS = 5000
COLD_MIN_EVENTS_PER_MIN = 100_000


# --- Pure helpers (covered by verify/test_perf.py) --------------------------------------------


def throughput_line(sent, stats):
    return (f"THROUGHPUT enviados={sent} filas={stats['rows']} duplicados={stats['duplicates']} "
            f"eventos_min={int(round(stats['events_per_min']))} p99_ms={int(round(stats['p99_ms']))}")


def metrics_line(dif):
    return f"METRICS dif={int(round(dif))}"


def mem_line(total):
    return f"MEM rss_max_total_mib={load.mib_ceil(total)} limite_mib={MEM_LIMIT_MIB}"


def cold_line(stats):
    return f"THROUGHPUT-FRIO eventos_min={int(round(stats['events_per_min']))}"


def warm_passes(sent, stats, dif, mem_total):
    return (stats["rows"] == sent and stats["duplicates"] == 0
            and stats["events_per_min"] >= WARM_MIN_EVENTS_PER_MIN
            and stats["p99_ms"] <= WARM_MAX_P99_MS
            and dif == 0 and load.mib_ceil(mem_total) < MEM_LIMIT_MIB)


def cold_passes(stats):
    return stats["events_per_min"] >= COLD_MIN_EVENTS_PER_MIN


# --- I/O --------------------------------------------------------------------------------------


def run_load(run_id, rate, duration_s, sampler):
    """Runs the generator while sampling memory every 2 s; returns (generator, loadgen report)."""
    report_path = os.path.join(load.PERF_DIR, f"{run_id}.loadgen.json")
    gen = load.Generator(load.loadgen_command(run_id, report_path, rate, duration_s),
                         os.path.join(load.PERF_DIR, f"{run_id}.loadgen.log"))
    try:
        while True:
            if sampler is not None:
                sampler.sample()
            gen.sample_self()
            if gen.wait(SAMPLE_EVERY_S):
                break
    except BaseException:
        gen.kill()
        raise
    if gen.exit_code != 0:
        raise service.Failure(f"rastro loadgen exited {gen.exit_code}: {gen.tail()}")
    return gen, load.read_loadgen_report(report_path)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--mode", choices=sorted(MODES), required=True)
    args = parser.parse_args(argv)
    mode = MODES[args.mode]
    name = mode["name"]
    run_id = f"perf-{args.mode}-{service.run_stamp()}"
    data = {"run_id": run_id, "mode": args.mode, "rate": mode["rate"], "duration_s": mode["duration_s"]}
    try:
        service.require_docker()
        service.require_rastro()
        data["corpus"] = {"path": service.rel(load.CORPUS), "lines": load.build_corpus()}
        service.reset_env(mode["symbol_cache_bytes"])
        sampler = load.MemorySampler() if args.mode == "warm" else None
        gen, produced = run_load(run_id, mode["rate"], mode["duration_s"], sampler)
        acked = int(produced["acked"])
        data.update(acked=acked, loadgen=produced)
        load.wait_rows(run_id, acked, WAIT_S)
        stats = load.run_stats(run_id)
        data["stats"] = stats
        if args.mode == "warm":
            exposition = load.scrape()
            counts = load.status_counts()
            dif = load.metrics_dif(exposition, counts["ok"], counts["dead"])
            components = sampler.components_mib(gen.peak_kib())
            total = load.total_mib(components)
            data["metrics"] = {
                "dif": dif,
                "rastro_events_written_total": load.metric_sum(exposition, "rastro_events_written_total"),
                "rastro_events_dead_total": load.metric_sum(exposition, "rastro_events_dead_total"),
                "rows": counts,
            }
            data["mem"] = {"components": components, "total_mib": total, "limit_mib": MEM_LIMIT_MIB,
                           "samples": sampler.samples, "sample_every_s": SAMPLE_EVERY_S}
    except (service.Skip, service.Failure, ch.ClickHouseError, OSError, ValueError, KeyError) as e:
        return service.abort(name, f"perf --mode {args.mode}", e, data)

    if args.mode == "warm":
        lines = [throughput_line(acked, stats), metrics_line(dif), mem_line(total)]
        exit_code = 0 if warm_passes(acked, stats, dif, total) else 1
    else:
        lines = [cold_line(stats)]
        exit_code = 0 if cold_passes(stats) else 1
    data["wait_s"] = WAIT_S
    return service.finish(name, lines, exit_code, data)


if __name__ == "__main__":
    sys.exit(main())
