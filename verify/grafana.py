#!/usr/bin/env python3
"""GRAFANA: Grafana is healthy and serves exactly one provisioned `rastro` dashboard.

Contract §8 and §9 (GRAFANA row).

1. `scripts/env.py reset` (exit 77 when Docker is not reachable).
2. `GET http://127.0.0.1:13000/api/health` and `GET /api/search?query=rastro` (anonymous
   read-only access), retrying for up to 60 s while Grafana does not answer.

Prints `GRAFANA salud=<database> tablero_rastro=<n>` and writes `build/reports/grafana.json` with
both responses. Exit 0 when `database` is `ok` and exactly one dashboard has uid `rastro`.
"""

import json
import sys
import time
import urllib.error
import urllib.request

from lib import service

NAME = "grafana"
GRAFANA_URL = "http://127.0.0.1:13000"
HEALTH_PATH = "/api/health"
SEARCH_PATH = "/api/search?query=rastro"
DASHBOARD_UID = "rastro"
WAIT_S = 60
POLL_INTERVAL_S = 1.0


# --- Pure helpers (covered by verify/test_service_scripts.py) ---------------------------------


def health_status(health):
    """`database` of /api/health, or `error` when the answer has none."""
    value = health.get("database") if isinstance(health, dict) else None
    return value if isinstance(value, str) and value and " " not in value else "error"


def rastro_dashboards(search, uid=DASHBOARD_UID):
    """Dashboards (`type` `dash-db`) of an /api/search answer whose uid is `uid`."""
    if not isinstance(search, list):
        return 0
    return sum(1 for item in search
               if isinstance(item, dict) and item.get("uid") == uid and item.get("type") == "dash-db")


def summary_line(status, dashboards):
    return f"GRAFANA salud={status} tablero_rastro={dashboards}"


def passes(status, dashboards):
    return status == "ok" and dashboards == 1


# --- I/O --------------------------------------------------------------------------------------


def get_json(path, timeout=10):
    with urllib.request.urlopen(GRAFANA_URL + path, timeout=timeout) as response:
        return json.loads(response.read().decode("utf-8"))


def fetch_with_retry(path, wait_s=WAIT_S):
    deadline = time.monotonic() + wait_s
    while True:
        try:
            return get_json(path)
        except (urllib.error.URLError, OSError, ValueError) as e:
            if time.monotonic() >= deadline:
                raise service.Failure(f"GET {path}: {e}") from e
            time.sleep(POLL_INTERVAL_S)


def main():
    try:
        service.prepare()
        health = fetch_with_retry(HEALTH_PATH)
        search = fetch_with_retry(SEARCH_PATH)
    except (service.Skip, service.Failure) as e:
        return service.abort(NAME, "grafana", e)

    status, dashboards = health_status(health), rastro_dashboards(search)
    line = summary_line(status, dashboards)
    exit_code = 0 if passes(status, dashboards) else 1
    return service.finish(NAME, [line], exit_code, {
        "responses": {"health": health, "search": search},
        "urls": {"health": GRAFANA_URL + HEALTH_PATH, "search": GRAFANA_URL + SEARCH_PATH},
    })


if __name__ == "__main__":
    sys.exit(main())
