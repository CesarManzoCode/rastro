#!/usr/bin/env python3
"""DLQ: a mixed batch where valid events are written once and every bad one is a dead row.

Contract §4.1, §7.3 and §9 (DLQ row).

1. `scripts/env.py reset` (exit 77 when Docker is not reachable).
2. Writes a corrupt JavaScript symbol set (`build/symbols/js/dlq-corrupt.map`, not JSON, with its
   `.min.js`) and builds `build/dlq/events.jsonl`, a deterministic mix of valid events taken from
   `build/js/events.jsonl` (left by `verify/symb_js.py`), giant exceptions (more than 1 MiB and
   less than 4 MiB), lines that are not JSON, events with an invalid schema and events whose
   frames point at the corrupt symbol set. `build/dlq/manifest.json` lists the valid `uuid` and,
   for each bad line, its `$rastro_seq` and expected reason.
3. Produces it with `rastro loadgen --file --run-id <run_id>`, waits up to 60 s for one row per
   line and counts `ok` rows and `dead` rows by reason.

Prints `DLQ validos=V escritos=W muertos=M esperados_muertos=X` and writes
`build/reports/dlq.json` with `run_id`. Exit 0 when W = V and M = X, 1 otherwise; 77 when Docker
or the rastro binary is missing. Standard library only.
"""

import json
import os
import random
import sys
import uuid as uuidlib

from lib import ch, service

NAME = "dlq"
WORK = os.path.join(service.ROOT, "build", "dlq")
VALID_SOURCE = os.path.join(service.ROOT, "build", "js", "events.jsonl")
SYMBOL_DIR = os.path.join(service.ROOT, "build", "symbols", "js")
CORRUPT_CHUNK = "dlq-corrupt"
WAIT_S = 60
SEED = 20261221
VALID_COUNT = 40

MIB = 1024 * 1024
OVERSIZED_LIMIT = MIB
MESSAGE_LIMIT = 4 * MIB
GIANT_VALUE_BYTES = (int(1.5 * MIB), int(2.5 * MIB))

DEAD_REASONS = ("invalid_json", "invalid_schema", "oversized", "corrupt_symbol_set")

NOT_JSON = (
    "this line is not JSON",
    '{"event": "$exception", "properties": {"$exception_list": [',
    "{'event': '$exception'}",
)

CORRUPT_MAP = '{"version": 3, "sources": ["src/app.js"], "mappings": "AAAA'
CORRUPT_MIN_JS = "function a(){throw new Error(\"dlq\")}a();\n"


# --- Pure helpers (covered by verify/test_service_scripts.py) ---------------------------------


def case_uuid(run_id, index):
    return str(uuidlib.uuid5(uuidlib.NAMESPACE_URL, f"rastro-dlq:{run_id}:{index}"))


def exception_event(event_uuid, exceptions, distinct_id="rastro-dlq"):
    return {"event": "$exception", "uuid": event_uuid, "distinct_id": distinct_id,
            "properties": {"$exception_list": exceptions}}


def giant_event(event_uuid, value_bytes):
    return exception_event(event_uuid, [{"type": "GiantError", "value": "x" * value_bytes}])


def invalid_schema_events(uuids):
    """One event per invalid-schema rule of §3 (plus a JSON value that is not an object)."""
    a, b, c, d = uuids
    not_exception = exception_event(a, [{"type": "Error", "value": "wrong event"}])
    not_exception["event"] = "$pageview"
    no_list = {"event": "$exception", "uuid": b, "distinct_id": "rastro-dlq", "properties": {}}
    empty_list = exception_event(c, [])
    no_type = exception_event(d, [{"value": "exception without type"}])
    return [not_exception, no_list, empty_list, no_type, [1, 2, 3]]


def corrupt_symbol_event(event_uuid, chunk_id=CORRUPT_CHUNK):
    frame = {"platform": "web:javascript", "filename": f"app:///dlq/{chunk_id}.min.js", "function": "a",
             "lineno": 1, "colno": 23, "chunk_id": chunk_id, "in_app": True}
    return exception_event(event_uuid, [{"type": "Error", "value": "dlq",
                                         "stacktrace": {"type": "raw", "frames": [frame]}}])


def compact(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"))


def build_batch(valid_events, run_id, seed=SEED, giant_bytes=GIANT_VALUE_BYTES, corrupt_count=2):
    """Lines of the batch (in production order, so index = `$rastro_seq`) and the manifest.

    `valid_events` are parsed `$exception` events with their own `uuid`.
    """
    counter = iter(range(10 ** 6))
    cases = [("valid", compact(e)) for e in valid_events]
    cases += [("oversized", compact(giant_event(case_uuid(run_id, next(counter)), n))) for n in giant_bytes]
    cases += [("invalid_json", text) for text in NOT_JSON]
    schema_uuids = [case_uuid(run_id, next(counter)) for _ in range(4)]
    cases += [("invalid_schema", compact(e)) for e in invalid_schema_events(schema_uuids)]
    cases += [("corrupt_symbol_set", compact(corrupt_symbol_event(case_uuid(run_id, next(counter)))))
              for _ in range(corrupt_count)]
    random.Random(seed).shuffle(cases)
    lines = [text for _, text in cases]
    valid, dead = [], []
    for seq, (kind, text) in enumerate(cases):
        if kind == "valid":
            valid.append(json.loads(text)["uuid"])
        else:
            dead.append({"seq": seq, "reason": kind})
    return lines, {"run_id": run_id, "valid": valid, "dead": dead}


def reason_counts(dead):
    counts = {}
    for d in dead:
        counts[d["reason"]] = counts.get(d["reason"], 0) + 1
    return counts


def summary_line(valid, written, dead, expected_dead):
    return f"DLQ validos={valid} escritos={written} muertos={dead} esperados_muertos={expected_dead}"


def passes(valid, written, dead, expected_dead):
    return written == valid and dead == expected_dead


# --- I/O --------------------------------------------------------------------------------------


def read_valid_events(path=VALID_SOURCE, limit=VALID_COUNT):
    if not os.path.isfile(path):
        raise service.Failure(f"{service.rel(path)} missing; run `python3 verify/symb_js.py` first")
    events = []
    with open(path, encoding="utf-8") as f:
        for line in f:
            if line.strip():
                events.append(json.loads(line))
            if len(events) == limit:
                break
    if not events:
        raise service.Failure(f"{service.rel(path)} has no events")
    return events


def write_corrupt_symbol_set(directory=SYMBOL_DIR, chunk_id=CORRUPT_CHUNK):
    os.makedirs(directory, exist_ok=True)
    with open(os.path.join(directory, f"{chunk_id}.map"), "w", encoding="utf-8") as f:
        f.write(CORRUPT_MAP)
    with open(os.path.join(directory, f"{chunk_id}.min.js"), "w", encoding="utf-8") as f:
        f.write(CORRUPT_MIN_JS)


def main():
    run_id = f"dlq-{service.run_stamp()}"
    try:
        service.prepare()
        service.require_rastro()
        write_corrupt_symbol_set()
        lines, manifest = build_batch(read_valid_events(), run_id)
        events_path = os.path.join(WORK, "events.jsonl")
        service.write_jsonl(events_path, lines)
        with open(os.path.join(WORK, "manifest.json"), "w", encoding="utf-8") as f:
            json.dump(manifest, f, indent=1)
            f.write("\n")
        produced = service.loadgen(events_path, run_id, os.path.join(WORK, "loadgen.json"))
        total_rows = ch.wait_count("SELECT count() FROM rastro.events", len(lines), WAIT_S)
        written = ch.count("SELECT count() FROM rastro.events WHERE status = 'ok'")
        valid_written = ch.count(ch.ok_rows_sql(manifest["valid"]))
        dead_by_reason = {r["dead_reason"]: int(r["n"]) for r in ch.query(
            "SELECT dead_reason, count() AS n FROM rastro.events WHERE status = 'dead' GROUP BY dead_reason")}
    except (service.Skip, service.Failure, ch.ClickHouseError, OSError, ValueError) as e:
        return service.abort(NAME, "dlq", e, {"run_id": run_id})

    valid, expected_dead = len(manifest["valid"]), len(manifest["dead"])
    dead = sum(dead_by_reason.values())
    line = summary_line(valid, written, dead, expected_dead)
    exit_code = 0 if passes(valid, written, dead, expected_dead) else 1
    return service.finish(NAME, [line], exit_code, {
        "run_id": run_id,
        "manifest": service.rel(os.path.join(WORK, "manifest.json")),
        "input": service.rel(events_path),
        "corrupt_symbol_set": service.rel(os.path.join(SYMBOL_DIR, f"{CORRUPT_CHUNK}.map")),
        "rows": total_rows,
        "valid_written": valid_written,
        "dead_by_reason": dead_by_reason,
        "expected_dead_by_reason": reason_counts(manifest["dead"]),
        "loadgen": produced,
        "wait_s": WAIT_S,
    })


if __name__ == "__main__":
    sys.exit(main())
