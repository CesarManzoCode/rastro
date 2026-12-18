#!/usr/bin/env python3
"""SPIKES: injected spikes over a Poisson series and the hand-derived spike cases.

Contract §6 and §9 (SPIKES and SPIKES-CASOS rows, `build/spikes/`).

1. Generates a deterministic series (fixed seed): background issues with Poisson noise per bucket
   for several hours, plus injected spikes with varied multipliers, some on new issues and some as
   ramps over several buckets. Writes `build/spikes/series.jsonl` (`{"ts","issue_id"}` sorted by
   `ts`) and `build/spikes/injected.json` (`[{"issue_id","from","to"}]`, bucket starts, inclusive).
2. `target/release/rastro spikes --config fixtures/spikes/config.json` over the series. An injected
   interval is detected when its issue has a spike with `bucket_start` in `[from, to]`; a spike
   outside every injected interval of its issue is false.
3. Expands every case of `fixtures/spikes/cases.json` to `build/spikes/cases/<name>.jsonl`, runs
   rastro on it and compares its spikes with `expect`.

Prints the two lines of §9 and writes `build/reports/spikes.json`. Exit 0 if detected/injected >=
0.95, false <= 0.05 × injected and every case is correct; 1 otherwise; 77 when the rastro binary is
missing. No network; standard library only.
"""

import json
import math
import os
import random
import subprocess
import sys

import symb_js
from lib import js_build

ROOT = js_build.ROOT
SKIP_EXIT = js_build.SKIP_EXIT
DETECTION_THRESHOLD = 0.95
FALSE_FRACTION = 0.05

SEED = 20261218
START = 1_800_000_000  # Unix seconds, aligned to 300 s
BACKGROUND_ISSUES = 60
HOURS = 16
WARMUP_BUCKETS = 16  # no injection before the baseline is full
SINGLE_SPIKES = 27
RAMP_SPIKES = 10
NEW_ISSUE_SPIKES = 8
MULTIPLIERS = (4, 5, 6, 8, 10, 15, 20)
RAMP_SHAPE = (0.15, 0.35, 0.65, 1.0)
NEW_ISSUE_COUNTS = (25, 30, 40, 60, 80)


class Paths:
    def __init__(self, root=ROOT):
        self.root = root
        self.rastro = os.path.join(root, "target", "release", "rastro")
        self.config = os.path.join(root, "fixtures", "spikes", "config.json")
        self.cases = os.path.join(root, "fixtures", "spikes", "cases.json")
        self.out = os.path.join(root, "build", "spikes")
        self.series = os.path.join(self.out, "series.jsonl")
        self.injected = os.path.join(self.out, "injected.json")
        self.case_dir = os.path.join(self.out, "cases")
        self.reports = os.path.join(root, "build", "reports")

    def rel(self, path):
        return os.path.relpath(path, self.root)


# --- Pure helpers (covered by verify/test_spikes.py) ----------------------------------------


def poisson(rng, lam):
    """Knuth's Poisson sampler; fine for the small rates used here."""
    limit, k, p = math.exp(-lam), 0, 1.0
    while True:
        p *= rng.random()
        if p <= limit:
            return k
        k += 1


def generate(seed=SEED, start=START, issues=BACKGROUND_ISSUES, hours=HOURS, bucket_seconds=300):
    """The series and its injected spikes: {"events": [{"ts","issue_id"}], "injected": [...]}.

    `counts[issue][bucket]` is Poisson noise at the issue's rate plus the injected extra; every
    injected item keeps `issue_id`, `from`, `to` (bucket starts), `kind`, `multiplier` and `counts`.
    Each background issue gets at most one injection, so the snooze of one spike never hides
    another."""
    rng = random.Random(seed)
    buckets = hours * 3600 // bucket_seconds
    rates = {f"bg-{i:03d}": rng.choice((1, 2, 3, 4, 5, 6, 7, 8)) for i in range(issues)}
    counts = {issue: [poisson(rng, lam) for _ in range(buckets)] for issue, lam in rates.items()}
    last = buckets - len(RAMP_SHAPE) - 1
    targets = rng.sample(sorted(rates), SINGLE_SPIKES + RAMP_SPIKES)
    injected = []
    for n, issue in enumerate(targets):
        lam = rates[issue]
        multiplier = rng.choice(MULTIPLIERS)
        first = rng.randint(WARMUP_BUCKETS, last)
        if n < SINGLE_SPIKES:
            extra = [max(25, multiplier * lam)]
            kind = "single"
        else:
            peak = max(40, multiplier * lam)
            extra = [round(f * peak) for f in RAMP_SHAPE]
            kind = "ramp"
        for offset, value in enumerate(extra):
            counts[issue][first + offset] += value
        injected.append({"issue_id": issue, "from": start + first * bucket_seconds,
                         "to": start + (first + len(extra) - 1) * bucket_seconds, "kind": kind,
                         "multiplier": multiplier, "counts": extra})
    for n in range(NEW_ISSUE_SPIKES):
        issue = f"new-{n:03d}"
        first = rng.randint(WARMUP_BUCKETS, last)
        value = rng.choice(NEW_ISSUE_COUNTS)
        series = [0] * buckets
        series[first] = value
        for b in range(first + 1, buckets):
            series[b] = poisson(rng, 1)
        counts[issue] = series
        injected.append({"issue_id": issue, "from": start + first * bucket_seconds,
                         "to": start + first * bucket_seconds, "kind": "new_issue",
                         "multiplier": None, "counts": [value]})
    events = []
    for issue in sorted(counts):
        for b, count in enumerate(counts[issue]):
            base_ms = (start + b * bucket_seconds) * 1000
            events.extend({"ts": base_ms + rng.randrange(bucket_seconds * 1000), "issue_id": issue}
                          for _ in range(count))
    events.sort(key=lambda e: (e["ts"], e["issue_id"]))
    injected.sort(key=lambda i: (i["from"], i["issue_id"]))
    return {"events": events, "injected": injected, "issues": len(counts), "buckets": buckets}


def expand_counts(start, counts, bucket_seconds=300):
    """Events of a `counts` case: `counts[issue][k]` events evenly spread over bucket `k` after
    `start`, sorted by `ts` and then `issue_id`."""
    events = []
    for issue, series in counts.items():
        for k, n in enumerate(series):
            base_ms = (start + k * bucket_seconds) * 1000
            events.extend({"ts": base_ms + j * bucket_seconds * 1000 // n, "issue_id": issue}
                          for j in range(n))
    events.sort(key=lambda e: (e["ts"], e["issue_id"]))
    return events


def case_events(case, bucket_seconds=300):
    if "events" in case:
        return sorted(case["events"], key=lambda e: (e["ts"], e["issue_id"]))
    return expand_counts(case["start"], case["counts"], bucket_seconds)


def spikes_of(outputs):
    return [o for o in outputs if o.get("kind") == "spike"]


def match_injected(injected, spikes):
    """Per injected interval whether some spike of its issue falls in it, and the false spikes
    (outside every injected interval of their issue)."""
    detected = [any(s["issue_id"] == i["issue_id"] and i["from"] <= s["bucket_start"] <= i["to"]
                    for s in spikes) for i in injected]
    false = [s for s in spikes
             if not any(s["issue_id"] == i["issue_id"] and i["from"] <= s["bucket_start"] <= i["to"]
                        for i in injected)]
    return detected, false


def case_ok(expect, spikes):
    got = sorted((s["issue_id"], s["bucket_start"]) for s in spikes)
    return got == sorted((e["issue_id"], e["bucket_start"]) for e in expect)


def spikes_line(injected, detected, false):
    return f"SPIKES inyectados={injected} detectados={detected} falsos={false}"


def cases_line(total, correct):
    return f"SPIKES-CASOS total={total} correctos={correct}"


def passes(injected, detected, false, total, correct):
    return (injected > 0 and detected / injected >= DETECTION_THRESHOLD
            and false <= FALSE_FRACTION * injected and correct == total)


# --- I/O --------------------------------------------------------------------------------------


def write_jsonl(path, records):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as f:
        for record in records:
            f.write(json.dumps(record, separators=(",", ":")))
            f.write("\n")


def run_rastro(paths, input_path):
    """Output objects of `rastro spikes` over `input_path`."""
    with open(input_path, "rb") as stdin:
        result = subprocess.run([paths.rastro, "spikes", "--config", paths.config],
                                stdin=stdin, capture_output=True, cwd=paths.root)
    if result.returncode != 0:
        raise js_build.BuildError(f"rastro spikes exited {result.returncode}: "
                                  f"{result.stderr.decode('utf-8', 'replace').strip()}")
    return [json.loads(line) for line in result.stdout.decode("utf-8").splitlines() if line.strip()]


def check_rastro(paths):
    if not os.access(paths.rastro, os.X_OK):
        raise js_build.MissingTool(f"{paths.rel(paths.rastro)} missing; run `cargo build --release --locked`")


def run_cases(paths, bucket_seconds):
    with open(paths.cases, encoding="utf-8") as f:
        cases = json.load(f)
    results = []
    for case in cases:
        path = os.path.join(paths.case_dir, f"{case['name']}.jsonl")
        write_jsonl(path, case_events(case, bucket_seconds))
        spikes = spikes_of(run_rastro(paths, path))
        results.append({"name": case["name"], "input": paths.rel(path), "expect": case["expect"],
                        "got": [{"issue_id": s["issue_id"], "bucket_start": s["bucket_start"],
                                 "count": s["count"], "baseline": s["baseline"]} for s in spikes],
                        "ok": case_ok(case["expect"], spikes)})
    return results


def fail(paths, message, code):
    print(f"spikes: {message}", file=sys.stderr)
    symb_js.write_report(paths, "spikes", {"lines": [], "exit_code": code})
    return code


def main():
    paths = Paths()
    try:
        check_rastro(paths)
        with open(paths.config, encoding="utf-8") as f:
            bucket_seconds = json.load(f)["bucket_seconds"]
        series = generate(bucket_seconds=bucket_seconds)
        write_jsonl(paths.series, series["events"])
        with open(paths.injected, "w", encoding="utf-8") as f:
            json.dump([{"issue_id": i["issue_id"], "from": i["from"], "to": i["to"]}
                       for i in series["injected"]], f, indent=1)
            f.write("\n")
        spikes = spikes_of(run_rastro(paths, paths.series))
        cases = run_cases(paths, bucket_seconds)
    except js_build.MissingTool as e:
        return fail(paths, e, SKIP_EXIT)
    except js_build.BuildError as e:
        return fail(paths, e, 1)

    injected = series["injected"]
    detected, false = match_injected(injected, spikes)
    n, d, f_count = len(injected), sum(detected), len(false)
    total, correct = len(cases), sum(1 for c in cases if c["ok"])
    lines = [spikes_line(n, d, f_count), cases_line(total, correct)]
    for line in lines:
        print(line)
    exit_code = 0 if passes(n, d, f_count, total, correct) else 1
    symb_js.write_report(paths, "spikes", {
        "lines": lines,
        "exit_code": exit_code,
        "generated_at": symb_js.now_iso(),
        "thresholds": {"detected_fraction": DETECTION_THRESHOLD, "false_fraction": FALSE_FRACTION},
        "inputs": {"series": paths.rel(paths.series), "injected": paths.rel(paths.injected),
                   "config": paths.rel(paths.config), "cases": paths.rel(paths.cases)},
        "series": {"seed": SEED, "start": START, "issues": series["issues"], "buckets": series["buckets"],
                   "events": len(series["events"]), "spikes": len(spikes)},
        "injected": [dict(i, detected=ok) for i, ok in zip(injected, detected)],
        "false": false,
        "cases": cases,
    })
    return exit_code


if __name__ == "__main__":
    sys.exit(main())
