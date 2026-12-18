#!/usr/bin/env python3
"""SYMB-JVM: JVM frame retracing against the `getStackTrace()` ground truth.

Contract §9 (SYMB-JVM row, frame record format, JVM truth, artifacts) and §4.3.

1. `verify/lib/jvm_build.py` compiles `fixtures/jvm/ledger/v1`, obfuscates it with R8, fills
   `build/symbols/jvm/<pg_map_id>.txt` and writes `build/jvm/events.jsonl` and
   `build/jvm/truth.json` (exit 77 when `javac`, `java` or the R8 jar is missing).
2. `target/release/rastro symbolicate --symbols build/symbols` resolves the events.
3. The resolved frames of each event (every inline frame of an expansion counts as one frame) are
   aligned from the innermost against the truth; frames that do not align are failures. A frame
   is ok when `module`, `function`, `source` and `line` match.

Prints `SYMB-JVM total=N ok=K exactitud=X` and writes `build/reports/symb_jvm.json` with `frames`
and `mapping_file`. Exit 0 if X >= 0.95, 1 otherwise, 77 when a tool is missing. No network;
standard library only.
"""

import os
import sys

import symb_js
from lib import js_build, jvm_build

ROOT = jvm_build.ROOT
THRESHOLD = 0.95
KEYS = ("module", "function", "source", "line")
SKIP_EXIT = jvm_build.SKIP_EXIT


class Paths:
    def __init__(self, root=ROOT):
        self.root = root
        self.rastro = os.path.join(root, "target", "release", "rastro")
        self.symbols = os.path.join(root, "build", "symbols")
        self.reports = os.path.join(root, "build", "reports")

    def rel(self, path):
        return os.path.relpath(path, self.root)


# --- Pure helpers (covered by verify/test_jvm.py) --------------------------------------------


def align(*lengths):
    """Tuples of indices (or None) of stacks of `lengths`, aligned from the innermost frame.

    Every stack goes from the outermost to the innermost; the result keeps that order. A
    position missing in some stack pairs with None there.
    """
    rows = []
    for k in range(max(lengths, default=0)):
        rows.append(tuple(n - 1 - k if n - 1 - k >= 0 else None for n in lengths))
    rows.reverse()
    return rows


def same(a, b):
    return symb_js.same(a, b, KEYS)


def truth_view(frame):
    return {k: frame.get(k) for k in KEYS}


def rastro_view(frame):
    """§9: `function` is the resolved name, `module` the original class, `source` normalized."""
    return {"module": frame.get("module"), "function": frame.get("resolved_name"),
            "source": js_build.normalize_source(frame.get("source"), jvm_build.APP, jvm_build.VERSION),
            "line": frame.get("line")}


def accuracy(ok, total):
    return ok / total if total else 0.0


def summary_line(total, ok):
    return f"SYMB-JVM total={total} ok={ok} exactitud={symb_js.fraction(accuracy(ok, total))}"


def minified_view(entry, raw_index):
    """§9 `minified` of the obfuscated frame `raw_index` (the jar that ran, its line, no column)."""
    obfuscated = entry["obfuscated"]
    if raw_index is None or not 0 <= raw_index < len(obfuscated):
        return None
    frame = obfuscated[raw_index]
    return {"file": frame["file"], "lineno": frame["lineno"], "colno": None, "module": frame["module"],
            "function": frame["function"]}


def frame_records(entry, event_uuid, resolved):
    """Report records of one event: resolved frames (inline expansions included) aligned from the
    innermost against the truth (§9 frame record)."""
    truth = entry["truth"]
    resolved = resolved or []
    records = []
    for ti, ri in align(len(truth), len(resolved)):
        raw = resolved[ri] if ri is not None else None
        t = truth_view(truth[ti]) if ti is not None else None
        r = rastro_view(raw) if raw is not None else None
        records.append({
            "app": entry["app"],
            "version": entry["version"],
            "variant": entry["variant"],
            "case": entry["case"],
            "uuid": event_uuid,
            "frame": ri,
            "minified": minified_view(entry, raw.get("raw_index")) if raw is not None else None,
            "truth": t,
            "rastro": r,
            "ok": same(t, r),
        })
    return records


def public(record):
    keys = ("app", "version", "variant", "case", "uuid", "frame", "minified", "truth", "rastro")
    return {k: record[k] for k in keys}


# --- Steps -----------------------------------------------------------------------------------


def collect(root=ROOT):
    """Builds everything, symbolicates and returns {"frames", "truth", "resolved", "mapping_file",
    "layout"}. Raises jvm_build.MissingTool (exit 77) and jvm_build.BuildError."""
    paths = Paths(root)
    if not os.access(paths.rastro, os.X_OK):
        raise jvm_build.MissingTool(f"{paths.rel(paths.rastro)} missing; run `cargo build --release --locked`")
    summary = jvm_build.build(root)
    layout = jvm_build.Layout(root)
    truth = symb_js.read_json(layout.truth)
    resolved = symb_js.symbolicate(paths, layout.events)
    frames = []
    for event_uuid, entry in truth.items():
        frames += frame_records(entry, event_uuid, resolved.get(event_uuid))
    return {"frames": frames, "truth": truth, "resolved": resolved, "mapping_file": summary["mapping_file"],
            "layout": layout}


def main():
    paths = Paths()
    try:
        collected = collect(paths.root)
    except jvm_build.MissingTool as e:
        print(f"symb_jvm: {e}", file=sys.stderr)
        symb_js.write_report(paths, "symb_jvm", {"lines": [], "exit_code": SKIP_EXIT})
        return SKIP_EXIT
    except jvm_build.BuildError as e:
        print(f"symb_jvm: {e}", file=sys.stderr)
        symb_js.write_report(paths, "symb_jvm", {"lines": [], "exit_code": 1})
        return 1

    frames = collected["frames"]
    total = len(frames)
    ok = sum(1 for r in frames if r["ok"])
    line = summary_line(total, ok)
    print(line)
    exit_code = 0 if accuracy(ok, total) >= THRESHOLD else 1
    symb_js.write_report(paths, "symb_jvm", {
        "lines": [line],
        "exit_code": exit_code,
        "generated_at": symb_js.now_iso(),
        "threshold": THRESHOLD,
        "total": total,
        "ok": ok,
        "exactitud": round(accuracy(ok, total), 4),
        "mapping_file": collected["mapping_file"],
        "frames": [public(r) for r in frames],
    })
    return exit_code


if __name__ == "__main__":
    sys.exit(main())
