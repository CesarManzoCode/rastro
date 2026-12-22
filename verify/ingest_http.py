#!/usr/bin/env python3
"""INGEST-HTTP: every fixture event through `POST /i/v0/e/` into `rastro.events`.

Contract §7.1 and §9 (INGEST-HTTP row).

1. `scripts/env.py reset` (exit 77 when Docker is not reachable).
2. Sends each `fixtures/events/*.json` as is to `http://127.0.0.1:13010/i/v0/e/`; 200 counts as
   accepted, any other answer (or no answer) as rejected.
3. Waits up to 60 s until the `uuid` of every accepted fixture is an `ok` row.

Prints `INGEST-HTTP total=N aceptados=A rechazados=R` and writes `build/reports/ingest_http.json`
with `events: [{"file","uuid","status"}]`. Exit 0 when A = N, 1 otherwise. Standard library only.
"""

import glob
import json
import os
import sys
import urllib.error
import urllib.request

from lib import ch, service

NAME = "ingest_http"
CAPTURE_URL = "http://127.0.0.1:13010/i/v0/e/"
FIXTURES = os.path.join(service.ROOT, "fixtures", "events")
WAIT_S = 60


# --- Pure helpers (covered by verify/test_service_scripts.py) ---------------------------------


def summary_line(total, accepted, rejected):
    return f"INGEST-HTTP total={total} aceptados={accepted} rechazados={rejected}"


def tally(events):
    """(total, accepted, rejected) of `[{"status"}]`; only HTTP 200 is accepted."""
    accepted = sum(1 for e in events if e["status"] == 200)
    return len(events), accepted, len(events) - accepted


def passes(total, accepted):
    return accepted == total


# --- I/O --------------------------------------------------------------------------------------


def fixture_files(directory=FIXTURES):
    return sorted(glob.glob(os.path.join(directory, "*.json")))


def post(body, url=CAPTURE_URL, timeout=30):
    """HTTP status of one capture request; 0 when no answer arrived."""
    request = urllib.request.Request(url, data=body, method="POST",
                                     headers={"Content-Type": "application/json"})
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            response.read()
            return response.status
    except urllib.error.HTTPError as e:
        return e.code
    except (urllib.error.URLError, OSError):
        return 0


def main():
    try:
        service.prepare()
        files = fixture_files()
        if not files:
            raise service.Failure(f"no fixtures in {service.rel(FIXTURES)}")
        events = []
        for path in files:
            with open(path, "rb") as f:
                body = f.read()
            uuid = json.loads(body).get("uuid")
            events.append({"file": service.rel(path), "uuid": uuid, "status": post(body)})
        accepted_uuids = [e["uuid"] for e in events if e["status"] == 200 and e["uuid"]]
        rows = ch.wait_count(ch.ok_rows_sql(accepted_uuids), len(accepted_uuids), WAIT_S) if accepted_uuids else 0
    except (service.Skip, service.Failure, ch.ClickHouseError, OSError, ValueError) as e:
        return service.abort(NAME, "ingest_http", e)

    total, accepted, rejected = tally(events)
    line = summary_line(total, accepted, rejected)
    exit_code = 0 if passes(total, accepted) else 1
    return service.finish(NAME, [line], exit_code, {"events": events, "ok_rows": rows, "wait_s": WAIT_S})


if __name__ == "__main__":
    sys.exit(main())
