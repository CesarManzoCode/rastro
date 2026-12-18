#!/usr/bin/env python3
"""REF-JVM: rastro against R8's own retrace on every SYMB-JVM event.

Contract §9 (REF-JVM row and `frames`) and D08. Rebuilds the SYMB-JVM records through
`verify/symb_jvm.py` (which uses `verify/lib/jvm_build.py`), writes the obfuscated stack of every
event in the standard Java format (`<type>: <message>` and `\tat <class>.<method>(<file>:<line>)`,
innermost first) to `build/jvm/ref/stacks.txt`, and runs
`java -cp .cache/tools/r8-9.5.34.jar com.android.tools.r8.retrace.Retrace <mapping> <stacks>`.

The retraced frames of each stack are aligned from the innermost with the truth and with rastro's
resolved frames. When retrace prints alternatives (`<OR>` lines), the first one is taken and the
frame is annotated with `retrace_alternatives`. A frame is equal when retrace and rastro give the
same `module`, `function`, `source` and `line`; a difference is explained when rastro matches
the truth. Positions where neither retrace nor rastro has a frame are not compared.

Prints `REF-JVM total=N iguales=I distintos=D sin_explicar=U` and writes
`build/reports/ref_jvm.json`. Exit 0 if U = 0, 1 otherwise, 77 when `javac`, `java`, the R8 jar or
the rastro binary is missing. No network; standard library only.
"""

import os
import re
import subprocess
import sys

import symb_js
import symb_jvm
from lib import js_build, jvm_build

RETRACE_MAIN = "com.android.tools.r8.retrace.Retrace"
FRAME_LINE = re.compile(r"^\s*(?P<alt><OR>\s*(?:#\d+:?\s*)?)?at\s+(?P<method>[^\s(]+)\((?P<location>[^)]*)\)\s*$")
LOCATION = re.compile(r"^(?P<source>.*):(?P<line>-?\d+)$")
NO_SOURCE = ("Unknown Source", "Native Method")


# --- Pure helpers (covered by verify/test_jvm.py) --------------------------------------------


def single_line(text):
    return " ".join((text or "").splitlines())


def stack_text(entry):
    """Standard Java stack of the obfuscated run of one event (innermost frame first)."""
    header = entry["obfuscated_type"]
    message = single_line(entry.get("obfuscated_message"))
    lines = [f"{header}: {message}" if message else header]
    for frame in reversed(entry["obfuscated"]):
        source = frame.get("filename") or "Unknown Source"
        location = f"{source}:{frame['lineno']}" if frame.get("lineno") is not None and frame["lineno"] >= 0 \
            else source
        lines.append(f"\tat {frame['module']}.{frame['function']}({location})")
    return "\n".join(lines) + "\n"


def parse_location(location):
    match = LOCATION.match(location)
    if match:
        return match.group("source") or None, int(match.group("line"))
    return (None if location in NO_SOURCE or not location else location), None


def parse_frame(match):
    method = match.group("method")
    module, _, function = method.rpartition(".")
    source, line = parse_location(match.group("location"))
    return {"module": module or None, "function": function, "source": source, "line": line,
            "alternatives": 0}


def parse_retrace(text):
    """Stacks of a retrace output: [{"header", "frames"}] with frames innermost first.

    Every line that is not indented and not a frame starts a stack. An `<OR>` line is an
    alternative of the frame before it: it is dropped and counted in that frame's `alternatives`
    (the first alternative wins). Other indented lines (`... n more`) are ignored."""
    stacks = []
    for line in text.splitlines():
        if not line.strip():
            continue
        match = FRAME_LINE.match(line)
        if match is None:
            if line[0].isspace() or line.lstrip().startswith("<OR>"):
                continue
            stacks.append({"header": line, "frames": []})
            continue
        if not stacks:
            stacks.append({"header": None, "frames": []})
        frames = stacks[-1]["frames"]
        if match.group("alt"):
            if frames:
                frames[-1]["alternatives"] += 1
            continue
        frames.append(parse_frame(match))
    return stacks


def retrace_view(frame):
    return {"module": frame.get("module"), "function": frame.get("function"),
            "source": js_build.normalize_source(frame.get("source"), jvm_build.APP, jvm_build.VERSION),
            "line": frame.get("line")}


def agree(a, b):
    """Two views agree when both are missing or both have the same four fields."""
    return (a is None and b is None) or symb_jvm.same(a, b)


def classify(truth, retrace, rastro):
    """`iguales` when retrace matches rastro; otherwise `distintos`, or `sin_explicar` when
    rastro does not match the truth either (a missing frame matches a missing frame)."""
    if agree(retrace, rastro):
        return "iguales"
    if agree(truth, rastro):
        return "distintos"
    return "sin_explicar"


def tally(classes):
    """(total, iguales, distintos, sin_explicar); unexplained differences are also distintos."""
    same_n = sum(1 for c in classes if c == "iguales")
    unexplained = sum(1 for c in classes if c == "sin_explicar")
    return len(classes), same_n, len(classes) - same_n, unexplained


def summary_line(total, same_n, diff_n, unexplained):
    return f"REF-JVM total={total} iguales={same_n} distintos={diff_n} sin_explicar={unexplained}"


def event_rows(event_uuid, entry, retraced, resolved):
    """Rows of one event: truth, retrace (outermost to innermost) and rastro aligned from the
    innermost; positions without a retrace or a rastro frame are skipped."""
    truth = entry["truth"]
    retrace_frames = list(reversed(retraced))
    resolved = resolved or []
    rows = []
    for ti, xi, ri in symb_jvm.align(len(truth), len(retrace_frames), len(resolved)):
        if xi is None and ri is None:
            continue
        retrace = retrace_frames[xi] if xi is not None else None
        rows.append({
            "uuid": event_uuid,
            "frame": ri,
            "truth": symb_jvm.truth_view(truth[ti]) if ti is not None else None,
            "retrace": retrace_view(retrace) if retrace is not None else None,
            "rastro": symb_jvm.rastro_view(resolved[ri]) if ri is not None else None,
            "retrace_alternatives": retrace["alternatives"] if retrace is not None else 0,
        })
    return rows


# --- Steps -----------------------------------------------------------------------------------


def run_retrace(layout, mapping, entries):
    """Writes the stacks, runs R8 retrace and returns its parsed stacks (one per entry)."""
    tools = jvm_build.require_tools(layout)
    ref_dir = os.path.join(layout.build_jvm, "ref")
    os.makedirs(ref_dir, exist_ok=True)
    stacks_path = os.path.join(ref_dir, "stacks.txt")
    with open(stacks_path, "w", encoding="utf-8") as f:
        for entry in entries:
            f.write(stack_text(entry))
    result = subprocess.run([tools.java, "-cp", tools.r8_jar, RETRACE_MAIN, mapping, stacks_path],
                            capture_output=True, text=True, cwd=layout.root)
    if result.returncode != 0:
        raise jvm_build.BuildError(f"retrace exited {result.returncode}: {result.stderr.strip()}")
    with open(os.path.join(ref_dir, "retraced.txt"), "w", encoding="utf-8") as f:
        f.write(result.stdout)
    stacks = parse_retrace(result.stdout)
    if len(stacks) != len(entries):
        raise jvm_build.BuildError(f"retrace printed {len(stacks)} stacks for {len(entries)} events")
    return stacks


def main():
    paths = symb_jvm.Paths()
    try:
        collected = symb_jvm.collect(paths.root)
        layout = collected["layout"]
        items = list(collected["truth"].items())
        mapping = os.path.join(paths.root, collected["mapping_file"])
        stacks = run_retrace(layout, mapping, [entry for _, entry in items])
    except jvm_build.MissingTool as e:
        print(f"ref_jvm: {e}", file=sys.stderr)
        symb_js.write_report(paths, "ref_jvm", {"lines": [], "exit_code": jvm_build.SKIP_EXIT})
        return jvm_build.SKIP_EXIT
    except jvm_build.BuildError as e:
        print(f"ref_jvm: {e}", file=sys.stderr)
        symb_js.write_report(paths, "ref_jvm", {"lines": [], "exit_code": 1})
        return 1

    rows = []
    for (event_uuid, entry), stack in zip(items, stacks):
        rows += event_rows(event_uuid, entry, stack["frames"], collected["resolved"].get(event_uuid))
    classes = [classify(r["truth"], r["retrace"], r["rastro"]) for r in rows]
    counts = tally(classes)
    line = summary_line(*counts)
    print(line)
    exit_code = 0 if counts[3] == 0 else 1
    symb_js.write_report(paths, "ref_jvm", {
        "lines": [line],
        "exit_code": exit_code,
        "generated_at": symb_js.now_iso(),
        "mapping_file": collected["mapping_file"],
        "retrace_alternatives": {
            "frames": sum(1 for r in rows if r["retrace_alternatives"]),
            "note": "retrace printed <OR> alternatives for these frames; the first one was taken",
        },
        "frames": [dict(r, **{"class": c}) for r, c in zip(rows, classes)],
    })
    return exit_code


if __name__ == "__main__":
    sys.exit(main())
