#!/usr/bin/env python3
"""INGEST-KAFKA: every fixture event through Kafka into `rastro.events`.

Contract §7.7 and §9 (INGEST-KAFKA row).

1. `scripts/env.py reset` (exit 77 when Docker is not reachable).
2. Joins `fixtures/events/*.json` into `build/ingest_kafka/events.jsonl` (one compact line each,
   keeping their `uuid`) and produces it with `target/release/rastro loadgen --file`.
3. Waits up to 60 s until those `uuid` are `ok` rows and counts them.

Prints `INGEST-KAFKA total=N filas=F` and writes `build/reports/ingest_kafka.json` with `run_id`
and `uuids`. Exit 0 when F = N, 1 otherwise; 77 when Docker or the rastro binary is missing.
"""

import json
import os
import sys

import ingest_http
from lib import ch, service

NAME = "ingest_kafka"
WORK = os.path.join(service.ROOT, "build", "ingest_kafka")
WAIT_S = 60


# --- Pure helpers (covered by verify/test_service_scripts.py) ---------------------------------


def summary_line(total, rows):
    return f"INGEST-KAFKA total={total} filas={rows}"


def passes(total, rows):
    return rows == total


def jsonl_lines(texts):
    """Compact one-line JSON of each fixture text and the list of their `uuid`."""
    lines, uuids = [], []
    for text in texts:
        event = json.loads(text)
        if not event.get("uuid"):
            raise ValueError("a fixture event has no uuid")
        lines.append(json.dumps(event, ensure_ascii=False, separators=(",", ":")))
        uuids.append(event["uuid"])
    return lines, uuids


# --- I/O --------------------------------------------------------------------------------------


def main():
    run_id = f"ingest-kafka-{service.run_stamp()}"
    try:
        service.prepare()
        service.require_rastro()
        texts = []
        for path in ingest_http.fixture_files():
            with open(path, encoding="utf-8") as f:
                texts.append(f.read())
        if not texts:
            raise service.Failure("no fixtures in fixtures/events/")
        lines, uuids = jsonl_lines(texts)
        events_path = os.path.join(WORK, "events.jsonl")
        service.write_jsonl(events_path, lines)
        produced = service.loadgen(events_path, run_id, os.path.join(WORK, "loadgen.json"))
        rows = ch.wait_count(ch.ok_rows_sql(uuids), len(uuids), WAIT_S)
    except (service.Skip, service.Failure, ch.ClickHouseError, OSError, ValueError) as e:
        return service.abort(NAME, "ingest_kafka", e, {"run_id": run_id})

    line = summary_line(len(uuids), rows)
    exit_code = 0 if passes(len(uuids), rows) else 1
    return service.finish(NAME, [line], exit_code, {
        "run_id": run_id,
        "uuids": uuids,
        "input": service.rel(events_path),
        "loadgen": produced,
        "wait_s": WAIT_S,
    })


if __name__ == "__main__":
    sys.exit(main())
