#!/usr/bin/env python3
"""ALERTS: alert storm against the per-window notification cap.

Contract §6 and §9 (ALERTS row, `build/alerts/storm.jsonl`).

1. Generates a deterministic storm (fixed seed): many issues with one hour of low Poisson history
   that all spike in the same bucket. Writes `build/alerts/storm.jsonl` (`{"ts","issue_id"}`).
2. `target/release/rastro spikes --config fixtures/spikes/config.json` over the storm.
3. Counts fired alerts (one per spike), emitted and suppressed alerts and the most notifications
   (individual and digest) of one window.

Prints the line of §9 and writes `build/reports/alerts.json`. Exit 0 if emitted + suppressed equals
the fired alerts and no window has more notifications than `alerts.max_notifications_per_window`;
1 otherwise; 77 when the rastro binary is missing. No network; standard library only.
"""

import json
import os
import random
import sys

import spikes
import symb_js
from lib import js_build

ROOT = js_build.ROOT
SKIP_EXIT = js_build.SKIP_EXIT

SEED = 20261219
START = spikes.START
ISSUES = 160
HISTORY_BUCKETS = 12
HISTORY_RATE = 3
STORM_COUNTS = (40, 50, 60, 80)


class Paths(spikes.Paths):
    def __init__(self, root=ROOT):
        super().__init__(root)
        self.storm = os.path.join(root, "build", "alerts", "storm.jsonl")


# --- Pure helpers (covered by verify/test_spikes.py) ----------------------------------------


def generate(seed=SEED, start=START, issues=ISSUES, bucket_seconds=300):
    """Storm events, sorted by `ts`: `issues` issues with `HISTORY_BUCKETS` buckets of Poisson
    history, then all of them spiking in the next bucket."""
    rng = random.Random(seed)
    storm_bucket = start + HISTORY_BUCKETS * bucket_seconds
    events = []
    for i in range(issues):
        issue = f"storm-{i:03d}"
        for b in range(HISTORY_BUCKETS):
            base_ms = (start + b * bucket_seconds) * 1000
            events.extend({"ts": base_ms + rng.randrange(bucket_seconds * 1000), "issue_id": issue}
                          for _ in range(spikes.poisson(rng, HISTORY_RATE)))
        events.extend({"ts": storm_bucket * 1000 + rng.randrange(bucket_seconds * 1000), "issue_id": issue}
                      for _ in range(rng.choice(STORM_COUNTS)))
    events.sort(key=lambda e: (e["ts"], e["issue_id"]))
    return {"events": events, "storm_bucket": storm_bucket}


def summarize(outputs):
    """Fired alerts (one per spike), emitted and suppressed alerts, alerts by status, notifications
    per window and the most issues spiking in one bucket."""
    spike_list = [o for o in outputs if o.get("kind") == "spike"]
    alerts = [o for o in outputs if o.get("kind") == "alert"]
    per_window = {}
    for o in outputs:
        if o.get("kind") == "notification":
            per_window[o["window_start"]] = per_window.get(o["window_start"], 0) + 1
    per_bucket = {}
    for s in spike_list:
        per_bucket[s["bucket_start"]] = per_bucket.get(s["bucket_start"], 0) + 1
    return {
        "fired": len(spike_list),
        "alerts": len(alerts),
        "emitted": sum(1 for a in alerts if a.get("status") == "emitted"),
        "suppressed": sum(1 for a in alerts if a.get("status") == "suppressed"),
        "max_per_window": max(per_window.values(), default=0),
        "notifications_per_window": {str(k): v for k, v in sorted(per_window.items())},
        "digests": sum(1 for o in outputs if o.get("kind") == "notification" and o.get("digest")),
        "max_spikes_per_bucket": max(per_bucket.values(), default=0),
    }


def alerts_line(summary):
    return (f"ALERTS disparadas={summary['fired']} emitidas={summary['emitted']} "
            f"suprimidas={summary['suppressed']} max_por_ventana={summary['max_per_window']}")


def passes(summary, cap):
    return (summary["emitted"] + summary["suppressed"] == summary["fired"]
            and summary["max_per_window"] <= cap)


# --- I/O --------------------------------------------------------------------------------------


def fail(paths, message, code):
    print(f"alerts: {message}", file=sys.stderr)
    symb_js.write_report(paths, "alerts", {"lines": [], "exit_code": code})
    return code


def main():
    paths = Paths()
    try:
        spikes.check_rastro(paths)
        with open(paths.config, encoding="utf-8") as f:
            config = json.load(f)
        storm = generate(bucket_seconds=config["bucket_seconds"])
        spikes.write_jsonl(paths.storm, storm["events"])
        outputs = spikes.run_rastro(paths, paths.storm)
    except js_build.MissingTool as e:
        return fail(paths, e, SKIP_EXIT)
    except js_build.BuildError as e:
        return fail(paths, e, 1)

    cap = config["alerts"]["max_notifications_per_window"]
    summary = summarize(outputs)
    line = alerts_line(summary)
    print(line)
    exit_code = 0 if passes(summary, cap) else 1
    symb_js.write_report(paths, "alerts", {
        "lines": [line],
        "exit_code": exit_code,
        "generated_at": symb_js.now_iso(),
        "max_notifications_per_window": cap,
        "inputs": {"storm": paths.rel(paths.storm), "config": paths.rel(paths.config)},
        "storm": {"seed": SEED, "issues": ISSUES, "storm_bucket": storm["storm_bucket"],
                  "events": len(storm["events"])},
        "summary": summary,
        "alerts": [o for o in outputs if o.get("kind") == "alert"],
        "notifications": [o for o in outputs if o.get("kind") == "notification"],
    })
    return exit_code


if __name__ == "__main__":
    sys.exit(main())
