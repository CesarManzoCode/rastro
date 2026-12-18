#!/usr/bin/env python3
"""GROUPING: issue assignment against the known groups of the real-stack corpus.

Contract §5, §9 (GROUPING row, `labels.json`) and D04, D09–D10.

1. Reuses the outputs of `verify/lib/js_build.py` and `verify/lib/jvm_build.py` when they are newer
   than their fixtures and builders; otherwise builds them (exit 77 when Node, the pinned Node
   dependencies, the JDK or the R8 jar is missing).
2. `verify/lib/grouping_corpus.py` writes `build/grouping/events.jsonl` (without labels) and
   `build/grouping/labels.json`.
3. `target/release/rastro group --symbols build/symbols --rules fixtures/grouping/rules.json` groups
   the events.
4. Item-level BCubed over the events of `labels.groups`, the bugs whose `v1` and `v2` events fall in
   one issue, the separation pairs that share an issue and the priority cases that get the expected
   source and fingerprint.

Prints the four lines of §9 and writes `build/reports/grouping.json`. Exit 0 if precision >= 0.98,
recall >= 0.95, every bug keeps one issue across versions, no pair is fused and every priority
case is correct; 1 otherwise; 77 when a tool is missing. No network; standard library only.
"""

import json
import os
import subprocess
import sys

import symb_js
from lib import grouping_corpus, js_build, jvm_build

ROOT = js_build.ROOT
SKIP_EXIT = js_build.SKIP_EXIT
THRESHOLD_P = 0.98
THRESHOLD_R = 0.95


class Paths:
    def __init__(self, root=ROOT):
        self.root = root
        self.rastro = os.path.join(root, "target", "release", "rastro")
        self.symbols = os.path.join(root, "build", "symbols")
        self.rules = os.path.join(root, "fixtures", "grouping", "rules.json")
        self.reports = os.path.join(root, "build", "reports")
        self.layout = grouping_corpus.Layout(root)

    def rel(self, path):
        return os.path.relpath(path, self.root)


# --- Pure helpers (covered by verify/test_grouping.py) --------------------------------------


def issue_of(out, event_uuid):
    """`issue_id` given by `rastro group` to an event, or None (missing or dead)."""
    return (out.get(event_uuid) or {}).get("issue_id")


def issues_for(groups, out):
    """Issue label of every event of `groups`; a missing issue counts as a singleton."""
    return {u: issue_of(out, u) or f"missing:{u}" for u in groups}


def bcubed(groups, issues):
    """Item-level BCubed precision and recall; `groups` and `issues` map item -> label."""
    if not groups:
        return 0.0, 0.0
    by_group, by_issue = {}, {}
    for item in groups:
        by_group.setdefault(groups[item], set()).add(item)
        by_issue.setdefault(issues[item], set()).add(item)
    precision = recall = 0.0
    for item in groups:
        same_group = by_group[groups[item]]
        same_issue = by_issue[issues[item]]
        both = len(same_group & same_issue)
        precision += both / len(same_issue)
        recall += both / len(same_group)
    return precision / len(groups), recall / len(groups)


def f1(precision, recall):
    return 2 * precision * recall / (precision + recall) if precision + recall else 0.0


def version_results(versions, out):
    """Per bug: the issues of its `v1` and `v2` events and whether they are one and the same."""
    results = []
    for entry in versions:
        uuids = list(entry["uuids_v1"]) + list(entry["uuids_v2"])
        issues = {issue_of(out, u) for u in uuids}
        same = bool(entry["uuids_v1"]) and bool(entry["uuids_v2"]) and None not in issues and len(issues) == 1
        results.append({"bug": entry["bug"], "issues": sorted(i for i in issues if i), "same_issue": same})
    return results


def separation_results(pairs, out):
    """Per pair: the issues of each bug and whether some issue holds events of both."""
    results = []
    for pair in pairs:
        a = {issue_of(out, u) for u in pair["uuids_a"]} - {None}
        b = {issue_of(out, u) for u in pair["uuids_b"]} - {None}
        results.append({"bug_a": pair["bug_a"], "bug_b": pair["bug_b"], "issues_a": sorted(a),
                        "issues_b": sorted(b), "fused": bool(a & b)})
    return results


def priority_results(cases, out):
    """Per case: what `rastro group` gave and whether source and fingerprint are the expected."""
    results = []
    for case in cases:
        record = out.get(case["uuid"]) or {}
        source = record.get("fingerprint_source")
        fingerprint = record.get("fingerprint")
        ok = source == case["expected_source"] and (
            case["expected_fingerprint"] is None or fingerprint == case["expected_fingerprint"])
        results.append(dict(case, source=source, fingerprint=fingerprint, ok=ok))
    return results


def grouping_line(events, groups, issues, precision, recall):
    return (f"GROUPING eventos={events} grupos={groups} issues={issues} "
            f"bcubed_p={symb_js.fraction(precision)} bcubed_r={symb_js.fraction(recall)} "
            f"bcubed_f1={symb_js.fraction(f1(precision, recall))}")


def versions_line(bugs, same):
    return f"GROUPING-VERSIONES bugs={bugs} mismo_issue={same}"


def separation_line(pairs, fused):
    return f"GROUPING-SEPARACION pares={pairs} fusionados={fused}"


def priority_line(cases, correct):
    return f"PRIORIDAD casos={cases} correctos={correct}"


def passes(precision, recall, bugs, same, fused, cases, correct):
    return (precision >= THRESHOLD_P and recall >= THRESHOLD_R and same == bugs and fused == 0
            and correct == cases)


def newest_mtime(paths):
    newest = 0.0
    for path in paths:
        if os.path.isdir(path):
            for directory, _, files in os.walk(path):
                for name in files:
                    newest = max(newest, os.path.getmtime(os.path.join(directory, name)))
        elif os.path.exists(path):
            newest = max(newest, os.path.getmtime(path))
    return newest


def is_fresh(outputs, inputs):
    """Every output exists and is newer than every input file."""
    if not outputs or not all(os.path.isfile(p) for p in outputs):
        return False
    return min(os.path.getmtime(p) for p in outputs) > newest_mtime(inputs)


# --- Steps -----------------------------------------------------------------------------------


def js_outputs(root):
    layout = js_build.Layout(root)
    outputs = [os.path.join(layout.build_js, name) for name in ("events.jsonl", "truth.json", "cases.json")]
    for app in js_build.APPS:
        for version in js_build.VERSIONS:
            for minifier in js_build.MINIFIERS:
                sid = js_build.symbol_id(app, version, minifier)
                outputs += [os.path.join(layout.symbols_js, f"{sid}.map"),
                            os.path.join(layout.symbols_js, f"{sid}.min.js")]
    inputs = [layout.apps, os.path.join(layout.fixtures, "package-lock.json"), layout.capture,
              os.path.join(root, "verify", "lib", "js_build.py")]
    return outputs, inputs


def jvm_outputs(root):
    layout = jvm_build.Layout(root)
    outputs = [layout.events, layout.truth, layout.cases]
    if os.path.isfile(layout.truth):
        map_ids = {entry.get("map_id") for entry in symb_js.read_json(layout.truth).values()}
        outputs += [layout.store_mapping(m) for m in sorted(m for m in map_ids if m)] or [""]
    inputs = [layout.app_dir, layout.r8_jar, os.path.join(root, "verify", "lib", "jvm_build.py")]
    return outputs, inputs


def ensure_builds(root):
    """Checks every tool (exit 77 even when reusing) and builds what is stale. Returns which
    builds were reused."""
    js_build.require_tools(js_build.Layout(root))
    jvm_build.require_tools(jvm_build.Layout(root))
    reused = {}
    for name, outputs_of, build in (("js", js_outputs, js_build.build), ("jvm", jvm_outputs, jvm_build.build)):
        outputs, inputs = outputs_of(root)
        reused[name] = is_fresh(outputs, inputs)
        if not reused[name]:
            build(root)
    return reused


def group(paths):
    """uuid -> record of `rastro group` for `build/grouping/events.jsonl`."""
    with open(paths.layout.events, "rb") as stdin:
        result = subprocess.run([paths.rastro, "group", "--symbols", paths.symbols, "--rules", paths.rules],
                                stdin=stdin, capture_output=True, cwd=paths.root)
    if result.returncode != 0:
        raise js_build.BuildError(f"rastro group exited {result.returncode}: "
                                  f"{result.stderr.decode('utf-8', 'replace').strip()}")
    out = {}
    for line in result.stdout.decode("utf-8").splitlines():
        if line.strip():
            record = json.loads(line)
            out[record.get("uuid")] = record
    return out


def measure(labels, out):
    groups = labels["groups"]
    issues = issues_for(groups, out)
    precision, recall = bcubed(groups, issues)
    versions = version_results(labels["versions"], out)
    separation = separation_results(labels["separation"], out)
    priority = priority_results(labels["priority"], out)
    counts = {
        "events": len(groups),
        "groups": len(set(groups.values())),
        "issues": len(set(issues.values())),
        "precision": precision,
        "recall": recall,
        "bugs": len(versions),
        "same_issue": sum(1 for v in versions if v["same_issue"]),
        "pairs": len(separation),
        "fused": sum(1 for s in separation if s["fused"]),
        "cases": len(priority),
        "correct": sum(1 for p in priority if p["ok"]),
    }
    lines = [
        grouping_line(counts["events"], counts["groups"], counts["issues"], precision, recall),
        versions_line(counts["bugs"], counts["same_issue"]),
        separation_line(counts["pairs"], counts["fused"]),
        priority_line(counts["cases"], counts["correct"]),
    ]
    events = [{"uuid": u, "group": g, "issue_id": issue_of(out, u),
               "fingerprint": (out.get(u) or {}).get("fingerprint"),
               "fingerprint_source": (out.get(u) or {}).get("fingerprint_source"),
               "dead_reason": (out.get(u) or {}).get("dead_reason")}
              for u, g in groups.items()]
    return {"counts": counts, "lines": lines, "events": events, "versions": versions,
            "separation": separation, "priority": priority}


def fail(paths, message, code):
    print(f"grouping: {message}", file=sys.stderr)
    symb_js.write_report(paths, "grouping", {"lines": [], "exit_code": code})
    return code


def main():
    paths = Paths()
    try:
        if not os.access(paths.rastro, os.X_OK):
            raise js_build.MissingTool(f"{paths.rel(paths.rastro)} missing; run `cargo build --release --locked`")
        reused = ensure_builds(paths.root)
        corpus = grouping_corpus.generate(paths.root)
        out = group(paths)
    except js_build.MissingTool as e:
        return fail(paths, e, SKIP_EXIT)
    except js_build.BuildError as e:
        return fail(paths, e, 1)

    result = measure(corpus["labels"], out)
    counts = result["counts"]
    for line in result["lines"]:
        print(line)
    exit_code = 0 if passes(counts["precision"], counts["recall"], counts["bugs"], counts["same_issue"],
                            counts["fused"], counts["cases"], counts["correct"]) else 1
    symb_js.write_report(paths, "grouping", {
        "lines": result["lines"],
        "exit_code": exit_code,
        "generated_at": symb_js.now_iso(),
        "thresholds": {"bcubed_p": THRESHOLD_P, "bcubed_r": THRESHOLD_R},
        "inputs": {"events": paths.rel(paths.layout.events), "labels": paths.rel(paths.layout.labels),
                   "rules": paths.rel(paths.rules), "reused_builds": reused},
        "bcubed": {"p": round(counts["precision"], 4), "r": round(counts["recall"], 4),
                   "f1": round(f1(counts["precision"], counts["recall"]), 4)},
        "coverage": corpus["coverage"],
        "events": result["events"],
        "versions": result["versions"],
        "separation": result["separation"],
        "priority": result["priority"],
    })
    return exit_code


if __name__ == "__main__":
    sys.exit(main())
