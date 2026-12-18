#!/usr/bin/env python3
"""REF-JS: rastro against Mozilla's `source-map` 0.8.0 on every SYMB-JS position.

Contract §9 (REF-JS row and `positions`). Rebuilds the SYMB-JS records through
`verify/symb_js.py` (which uses `verify/lib/js_build.py`), and for each frame of SYMB-JS and of
both edges that has a minified position, asks `verify/js/mozilla_ref.mjs` for the same position
(line base 1, column base 0, answered in base 1). A position is equal when Mozilla and rastro give
the same `source`, `line` and `column`; a difference is explained when rastro matches the truth.

Prints `REF-JS total=N iguales=I distintos=D sin_explicar=U` and writes
`build/reports/ref_js.json`. Exit 0 if U = 0, 1 otherwise, 77 when Node, `node_modules` or the
rastro binary is missing. No network; standard library only.
"""

import json
import os
import shutil
import subprocess
import sys
import tempfile

import symb_js
from lib import js_build

POS_KEYS = ("source", "line", "column")


# --- Pure helpers (covered by verify/test_symb_js.py) ----------------------------------------


def position(view):
    return {k: view.get(k) for k in POS_KEYS} if view is not None else None


def classify(truth, mozilla, rastro):
    """`iguales` when Mozilla matches rastro; otherwise `distintos`, or `sin_explicar` when
    rastro does not match the truth either."""
    if symb_js.same(mozilla, rastro, POS_KEYS):
        return "iguales"
    if symb_js.same(truth, rastro, POS_KEYS):
        return "distintos"
    return "sin_explicar"


def tally(classes):
    """(total, iguales, distintos, sin_explicar); unexplained differences are also distintos."""
    same_n = sum(1 for c in classes if c == "iguales")
    unexplained = sum(1 for c in classes if c == "sin_explicar")
    return len(classes), same_n, len(classes) - same_n, unexplained


def summary_line(total, same_n, diff_n, unexplained):
    return f"REF-JS total={total} iguales={same_n} distintos={diff_n} sin_explicar={unexplained}"


def unique_positions(records):
    """Records with a minified position and a resolved frame, once per (uuid, frame)."""
    seen = set()
    out = []
    for record in records:
        key = (record["uuid"], record["frame"])
        if record["frame"] is None or record["minified"] is None or record["rastro"] is None or key in seen:
            continue
        seen.add(key)
        out.append(record)
    return out


def mozilla_query(record):
    minified = record["minified"]
    return {"map_file": record["map_file"], "line": minified["lineno"], "column": minified["colno"] - 1}


def mozilla_view(answer, app, version):
    return {"source": js_build.normalize_source(answer.get("source"), app, version),
            "line": answer.get("line"), "column": answer.get("column")}


# --- Steps -----------------------------------------------------------------------------------


def ask_mozilla(root, queries):
    node = shutil.which("node")
    if node is None:
        raise js_build.MissingTool("node not found in PATH")
    if not os.path.isdir(os.path.join(root, "fixtures", "js", "node_modules", "source-map")):
        raise js_build.MissingTool("fixtures/js/node_modules/source-map missing; run `make fetch`")
    with tempfile.NamedTemporaryFile("w", suffix=".json", encoding="utf-8", delete=False) as f:
        json.dump(queries, f)
        query_path = f.name
    try:
        result = subprocess.run([node, os.path.join(root, "verify", "js", "mozilla_ref.mjs"), query_path],
                                capture_output=True, text=True, cwd=root, env=js_build.node_env())
    finally:
        os.unlink(query_path)
    if result.returncode != 0:
        raise js_build.BuildError(f"mozilla_ref.mjs exited {result.returncode}: {result.stderr.strip()}")
    answers = json.loads(result.stdout)
    if len(answers) != len(queries):
        raise js_build.BuildError(f"mozilla_ref.mjs answered {len(answers)} of {len(queries)} positions")
    return answers


def main():
    paths = symb_js.Paths()
    try:
        records = symb_js.collect(paths.root)
        rows = unique_positions(records["frames"] + records["indexed"] + records["utf16"])
        answers = ask_mozilla(paths.root, [mozilla_query(r) for r in rows])
    except js_build.MissingTool as e:
        print(f"ref_js: {e}", file=sys.stderr)
        symb_js.write_report(paths, "ref_js", {"lines": [], "exit_code": js_build.SKIP_EXIT})
        return js_build.SKIP_EXIT
    except js_build.BuildError as e:
        print(f"ref_js: {e}", file=sys.stderr)
        symb_js.write_report(paths, "ref_js", {"lines": [], "exit_code": 1})
        return 1

    positions = []
    classes = []
    for record, answer in zip(rows, answers):
        truth = position(record["truth"])
        mozilla = mozilla_view(answer, record["app"], record["version"])
        rastro = position(record["rastro"])
        classes.append(classify(truth, mozilla, rastro))
        positions.append({"uuid": record["uuid"], "frame": record["frame"], "truth": truth, "mozilla": mozilla,
                          "rastro": rastro})
    counts = tally(classes)
    line = summary_line(*counts)
    print(line)
    exit_code = 0 if counts[3] == 0 else 1
    symb_js.write_report(paths, "ref_js", {
        "lines": [line],
        "exit_code": exit_code,
        "generated_at": symb_js.now_iso(),
        "positions": positions,
    })
    return exit_code


if __name__ == "__main__":
    sys.exit(main())
