"""ClickHouse over HTTP for the service verification scripts (contract §7.2 and §8).

Queries go to `127.0.0.1:18123` as user `rastro`. `wait_count` polls a `count()` query until it
reaches a target or a deadline passes. Standard library only.
"""

import json
import time
import urllib.error
import urllib.request

URL = "http://127.0.0.1:18123/"
USER = "rastro"
PASSWORD = "rastro"
POLL_INTERVAL_S = 0.5


class ClickHouseError(Exception):
    pass


def uuid_list(uuids):
    """SQL tuple of UUID literals; only hex digits and dashes are accepted."""
    items = []
    for u in uuids:
        text = str(u)
        if not text or any(c not in "0123456789abcdefABCDEF-" for c in text):
            raise ValueError(f"not a UUID: {u!r}")
        items.append(f"'{text}'")
    return "(" + ",".join(items) + ")" if items else "('00000000-0000-0000-0000-000000000000')"


def query(sql, url=URL, user=USER, password=PASSWORD, timeout=30):
    """Runs `sql` and returns its rows as dicts (`FORMAT JSON`); 64-bit integers come as strings."""
    body = (sql.rstrip().rstrip(";") + " FORMAT JSON").encode("utf-8")
    request = urllib.request.Request(url, data=body, method="POST", headers={
        "X-ClickHouse-User": user,
        "X-ClickHouse-Key": password,
        "Content-Type": "text/plain; charset=utf-8",
    })
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            payload = response.read().decode("utf-8")
    except urllib.error.HTTPError as e:
        detail = e.read().decode("utf-8", "replace").strip()[:500]
        raise ClickHouseError(f"HTTP {e.code}: {detail}") from e
    except (urllib.error.URLError, OSError) as e:
        raise ClickHouseError(f"ClickHouse unreachable: {e}") from e
    return json.loads(payload).get("data", [])


def scalar(sql, **kwargs):
    rows = query(sql, **kwargs)
    if not rows:
        raise ClickHouseError(f"no rows for {sql!r}")
    return next(iter(rows[0].values()))


def count(sql, **kwargs):
    return int(scalar(sql, **kwargs))


def wait_count(sql, target, timeout_s, clock=time.monotonic, sleep=time.sleep, **kwargs):
    """Polls `sql` (one integer column) until it is at least `target` or `timeout_s` passes.

    Returns the last value read. A transient error while polling is retried until the deadline.
    """
    deadline = clock() + timeout_s
    last = 0
    while True:
        try:
            last = count(sql, **kwargs)
        except ClickHouseError:
            if clock() >= deadline:
                raise
        else:
            if last >= target:
                return last
        if clock() >= deadline:
            return last
        sleep(POLL_INTERVAL_S)


def ok_rows_sql(uuids):
    return f"SELECT count() FROM rastro.events WHERE status = 'ok' AND uuid IN {uuid_list(uuids)}"
