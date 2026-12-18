#!/usr/bin/env python3
"""SYMB-JS and SYMB-JS-BORDES: JavaScript symbolication against the V8 ground truth.

Contract §9 (SYMB-JS and SYMB-JS-BORDES rows, frame record format, artifacts) and §4.2.

1. `verify/lib/js_build.py` builds the sample apps, the symbol store, `build/js/events.jsonl` and
   `build/js/truth.json` (exit 77 when Node or `fixtures/js/node_modules` is missing).
2. Indexed edge: two real minified bundles are concatenated into `build/js/edge/indexed/bundle.js`
   with an index map (`sections` embedding both maps at their `offset`), registered in the store as
   `build/symbols/js/edge-indexed.{map,min.js}`; cases of both halves run with Node and their events
   go to `build/js/edge/events.jsonl`.
3. `target/release/rastro symbolicate --symbols build/symbols` resolves both event files.
4. Frames are aligned from the innermost against the truth; frames that do not align are failures.
   UTF-16 edge: every frame whose minified line has a character outside the BMP before `colno`.

Prints `SYMB-JS total=N ok=K exactitud=X` and `SYMB-JS-BORDES indexados_ok=0|1 utf16_ok=0|1` and
writes `build/reports/symb_js.json`. Exit 0 if X >= 0.90 and both edges are 1, 1 otherwise, 77 when
a tool is missing. No network; standard library only.
"""

import datetime
import json
import os
import re
import subprocess
import sys
import uuid

from lib import js_build

ROOT = js_build.ROOT
THRESHOLD = 0.90
KEYS = ("source", "line", "column", "function")
SKIP_EXIT = js_build.SKIP_EXIT

EDGE_ID = "edge-indexed"
EDGE_FILENAME = "app:///edge/indexed/bundle.js"
EDGE_PARAM = 1
# The two halves of the indexed edge: (prefix of their case ids, app, version, minifier).
EDGE_HALVES = (("a", "shop", "v1", "esbuild"), ("b", "notes", "v2", "terser"))

# ECMAScript line terminators (§4.2 reads every text by them).
LINE_BREAK = re.compile("\r\n|[\n\r  ]")
SOURCE_MAPPING_URL = re.compile(r"^\s*//[#@] sourceMappingURL=")


class Paths:
    def __init__(self, root=ROOT):
        self.root = root
        self.rastro = os.path.join(root, "target", "release", "rastro")
        self.symbols = os.path.join(root, "build", "symbols")
        self.events = os.path.join(root, "build", "js", "events.jsonl")
        self.truth = os.path.join(root, "build", "js", "truth.json")
        self.cases = os.path.join(root, "build", "js", "cases.json")
        self.edge_dir = os.path.join(root, "build", "js", "edge")
        self.edge_events = os.path.join(self.edge_dir, "events.jsonl")
        self.edge_truth = os.path.join(self.edge_dir, "truth.json")
        self.edge_bundle = os.path.join(self.edge_dir, "indexed", "bundle.js")
        self.edge_map = os.path.join(self.edge_dir, "indexed", "bundle.js.map")
        self.reports = os.path.join(root, "build", "reports")

    def rel(self, path):
        return os.path.relpath(path, self.root)

    def store_map(self, chunk_id):
        return os.path.join(self.symbols, "js", f"{chunk_id}.map")

    def store_min(self, chunk_id):
        return os.path.join(self.symbols, "js", f"{chunk_id}.min.js")


# --- Pure helpers (covered by verify/test_symb_js.py) ----------------------------------------


def align(truth_len, minified_len):
    """Pairs (truth index | None, minified index | None) aligned from the innermost frame.

    Both stacks go from the outermost to the innermost; the result keeps that order. A position
    present in only one stack pairs with None and counts as a failure.
    """
    pairs = []
    for k in range(max(truth_len, minified_len)):
        ti = truth_len - 1 - k
        mi = minified_len - 1 - k
        pairs.append((ti if ti >= 0 else None, mi if mi >= 0 else None))
    pairs.reverse()
    return pairs


def same(a, b, keys=KEYS):
    return a is not None and b is not None and all(a.get(k) == b.get(k) for k in keys)


def truth_view(frame):
    return {"source": frame.get("source"), "line": frame.get("line"), "column": frame.get("column"),
            "function": frame.get("function")}


def rastro_view(frame, app, version):
    """§9: `function` is the resolved name and `source` the normalized resolved path."""
    return {"source": js_build.normalize_source(frame.get("source"), app, version), "line": frame.get("line"),
            "column": frame.get("column"), "function": frame.get("resolved_name")}


def resolved_index(resolved, raw_index):
    """Index in the resolved frames of the first one coming from raw frame `raw_index`."""
    if resolved is None or raw_index is None:
        return None
    for i, frame in enumerate(resolved):
        if frame.get("raw_index") == raw_index:
            return i
    return None


def accuracy(ok, total):
    return ok / total if total else 0.0


def fraction(value):
    return f"{value:.4f}"


def summary_line(total, ok):
    return f"SYMB-JS total={total} ok={ok} exactitud={fraction(accuracy(ok, total))}"


def edges_line(indexed_ok, utf16_ok):
    return f"SYMB-JS-BORDES indexados_ok={indexed_ok} utf16_ok={utf16_ok}"


def edge_verdict(records):
    """1 when the edge has frames and every one matches its truth."""
    return 1 if records and all(r["ok"] for r in records) else 0


def split_lines(text):
    return LINE_BREAK.split(text)


def has_astral_before(line_text, colno):
    """True if a code point above U+FFFF starts before the 1-based UTF-16 column `colno`."""
    units = 0
    for ch in line_text:
        if units >= colno - 1:
            return False
        if ord(ch) > 0xFFFF:
            return True
        units += 1
    return False


def strip_bundle(text):
    """Bundle text without its trailing line terminators and `sourceMappingURL` comment; the
    rest of the text is kept byte for byte."""
    while True:
        stripped = text.rstrip("\r\n  ")
        start = max(stripped.rfind(c) for c in "\r\n  ") + 1
        if not SOURCE_MAPPING_URL.match(stripped[start:]):
            return stripped
        text = stripped[:start]


def build_indexed(chunks, glue, file=None):
    """Concatenate `chunks` ([(code, map)]) between single-line `glue` strings.

    `glue` has one more element than `chunks`: glue[0], chunk 0, glue[1], chunk 1, ..., glue[-1],
    each starting on its own line. Returns (code, index map) where every section embeds the
    chunk's map at the 0-based line where the chunk starts (column 0).
    """
    if len(glue) != len(chunks) + 1:
        raise ValueError("glue needs one more line than chunks")
    pieces = []
    sections = []
    line = 0
    for (code, source_map), before in zip(chunks, glue):
        if len(split_lines(before)) != 1:
            raise ValueError("glue strings must be single lines")
        pieces.append(before)
        line += 1
        sections.append({"offset": {"line": line, "column": 0}, "map": source_map})
        pieces.append(code)
        line += len(split_lines(code))
    pieces.append(glue[-1])
    index_map = {"version": 3}
    if file is not None:
        index_map["file"] = file
    index_map["sections"] = sections
    return "\n".join(pieces) + "\n", index_map


def edge_glue(prefixes):
    """Glue that runs each half as its own CommonJS module and exports the cases of all of them,
    with ids prefixed by `<prefix>/`. Case `run` functions are the halves' own (no wrapper frame)."""
    parts = "__rastroParts"
    n = len(prefixes)
    open_part = "(function(module,exports){"

    def close_part(i):
        return f"}}).call(this,{parts}[{i}],{parts}[{i}].exports);"

    glue = [f"var {parts}=[" + ",".join(["{exports:{}}"] * n) + "];" + open_part]
    for i in range(n - 1):
        glue.append(close_part(i) + open_part)
    lists = ",".join(
        f"{parts}[{i}].exports.cases.map(function(c){{return Object.assign({{}},c,{{id:{json.dumps(p + '/')}+c.id}});}})"
        for i, p in enumerate(prefixes))
    glue.append(close_part(n - 1) + f"module.exports={{cases:[].concat({lists})}};")
    return glue


def edge_uuid(app, version, minifier, case, param):
    return str(uuid.uuid5(js_build.UUID_NAMESPACE, f"js-edge/indexed/{app}/{version}/{minifier}/{case}/{param}"))


def frame_records(entry, event_uuid, resolved, map_file):
    """Report records of one event, aligned from the innermost frame (§9 frame record)."""
    app, version = entry["app"], entry["version"]
    truth, minified = entry["truth"], entry["minified"]
    records = []
    for ti, mi in align(len(truth), len(minified)):
        frame = resolved_index(resolved, mi)
        raw = resolved[frame] if frame is not None else None
        t = truth_view(truth[ti]) if ti is not None else None
        r = rastro_view(raw, app, version) if raw is not None else None
        m = minified[mi] if mi is not None else None
        records.append({
            "app": app,
            "version": version,
            "variant": entry["minifier"],
            "case": entry["case"],
            "uuid": event_uuid,
            "frame": frame,
            "minified": {"file": m["file"], "lineno": m["lineno"], "colno": m["colno"]} if m else None,
            "truth": t,
            "rastro": r,
            "map_file": map_file,
            "ok": same(t, r),
        })
    return records


def public(record, with_map_file):
    keys = ("app", "version", "variant", "case", "uuid", "frame", "minified", "truth", "rastro")
    out = {k: record[k] for k in keys}
    if with_map_file:
        out["map_file"] = record["map_file"]
    return out


def now_iso():
    return datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds").replace("+00:00", "Z")


def write_report(paths, name, data):
    os.makedirs(paths.reports, exist_ok=True)
    data = dict(data)
    data.setdefault("generated_at", now_iso())
    with open(os.path.join(paths.reports, f"{name}.json"), "w", encoding="utf-8") as f:
        json.dump(data, f, ensure_ascii=False, indent=1)
        f.write("\n")


# --- Steps -----------------------------------------------------------------------------------


def read_json(path):
    with open(path, encoding="utf-8") as f:
        return json.load(f)


def read_text(path):
    with open(path, encoding="utf-8", newline="") as f:
        return f.read()


def write_text(path, text):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8", newline="") as f:
        f.write(text)


def write_jsonl(path, items):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as f:
        for item in items:
            f.write(json.dumps(item, ensure_ascii=False) + "\n")


def build_edge_indexed(paths, layout, node, truth, corpus):
    """Builds the indexed edge bundle, registers it in the store, runs both halves' cases and
    writes `build/js/edge/events.jsonl`. Returns the edge entries by event uuid."""
    chunks = []
    for _, app, version, minifier in EDGE_HALVES:
        bundle = layout.bundle(app, version, minifier)
        chunks.append((strip_bundle(read_text(bundle)), read_json(bundle + ".map")))
    code, index_map = build_indexed(chunks, edge_glue([h[0] for h in EDGE_HALVES]), file="bundle.js")
    write_text(paths.edge_bundle, code + "//# sourceMappingURL=bundle.js.map\n")
    map_text = json.dumps(index_map, ensure_ascii=False)
    write_text(paths.edge_map, map_text)
    write_text(paths.store_map(EDGE_ID), map_text)
    write_text(paths.store_min(EDGE_ID), read_text(paths.edge_bundle))

    keep = js_build.is_file(paths.edge_bundle)
    events = []
    entries = {}
    for prefix, app, version, minifier in EDGE_HALVES:
        for case in corpus[app]["cases"]:
            case_id = case["id"]
            captured = js_build.capture(layout, node, paths.edge_bundle, f"{prefix}/{case_id}", EDGE_PARAM)
            frames = js_build.app_frames(captured["frames"], keep)
            event = js_build.make_event(app, version, minifier, case_id, EDGE_PARAM, captured, frames)
            event["uuid"] = edge_uuid(app, version, minifier, case_id, EDGE_PARAM)
            for raw in event["properties"]["$exception_list"][0]["stacktrace"]["frames"]:
                raw["filename"] = EDGE_FILENAME
                raw["chunk_id"] = EDGE_ID
            original = truth[js_build.event_uuid(app, version, minifier, case_id, EDGE_PARAM)]
            entries[event["uuid"]] = {
                "app": app,
                "version": version,
                "minifier": minifier,
                "case": case_id,
                "param": EDGE_PARAM,
                "truth": original["truth"],
                "minified": [js_build.minified_frame(f, paths.root) for f in frames],
            }
            events.append(event)
    write_jsonl(paths.edge_events, events)
    with open(paths.edge_truth, "w", encoding="utf-8") as f:
        json.dump(entries, f, ensure_ascii=False, indent=1)
        f.write("\n")
    return entries


def symbolicate(paths, events_path):
    """uuid -> resolved frames of `$exception_list[0]` (None for dead events)."""
    with open(events_path, "rb") as stdin:
        result = subprocess.run([paths.rastro, "symbolicate", "--symbols", paths.symbols], stdin=stdin,
                                capture_output=True, cwd=paths.root)
    if result.returncode != 0:
        raise js_build.BuildError(f"rastro symbolicate exited {result.returncode}: "
                                  f"{result.stderr.decode('utf-8', 'replace').strip()}")
    out = {}
    for line in result.stdout.decode("utf-8").splitlines():
        if not line.strip():
            continue
        event = json.loads(line)
        frames = None
        if "dead_reason" not in event:
            try:
                stacktrace = event["properties"]["$exception_list"][0]["stacktrace"]
                if stacktrace.get("type") == "resolved":
                    frames = stacktrace["frames"]
            except (KeyError, IndexError, TypeError):
                frames = None
        out[event.get("uuid")] = frames
    return out


def utf16_records(paths, records):
    """Records whose minified line has a character outside the BMP before `colno`."""
    lines_of = {}
    found = []
    for record in records:
        minified = record["minified"]
        if record["frame"] is None or minified is None:
            continue
        file = minified["file"]
        if file not in lines_of:
            path = os.path.join(paths.root, file)
            lines_of[file] = split_lines(read_text(path)) if os.path.isfile(path) else []
        lines = lines_of[file]
        lineno = minified["lineno"]
        if 1 <= lineno <= len(lines) and has_astral_before(lines[lineno - 1], minified["colno"]):
            found.append(record)
    return found


def collect(root=ROOT):
    """Builds everything and returns the aligned records: {"frames", "indexed", "utf16"}.

    Raises js_build.MissingTool (exit 77) and js_build.BuildError."""
    paths = Paths(root)
    layout = js_build.Layout(root)
    if not os.access(paths.rastro, os.X_OK):
        raise js_build.MissingTool(f"{paths.rel(paths.rastro)} missing; run `cargo build --release --locked`")
    js_build.build(root)
    node = js_build.require_tools(layout)
    truth = read_json(paths.truth)
    corpus = read_json(paths.cases)
    edge = build_edge_indexed(paths, layout, node, truth, corpus)

    resolved = symbolicate(paths, paths.events)
    resolved_edge = symbolicate(paths, paths.edge_events)

    frames = []
    for event_uuid, entry in truth.items():
        chunk = js_build.symbol_id(entry["app"], entry["version"], entry["minifier"])
        frames += frame_records(entry, event_uuid, resolved.get(event_uuid), paths.rel(paths.store_map(chunk)))
    indexed = []
    for event_uuid, entry in edge.items():
        indexed += frame_records(entry, event_uuid, resolved_edge.get(event_uuid), paths.rel(paths.store_map(EDGE_ID)))
    return {"frames": frames, "indexed": indexed, "utf16": utf16_records(paths, frames + indexed)}


def main():
    paths = Paths()
    try:
        records = collect(paths.root)
    except js_build.MissingTool as e:
        print(f"symb_js: {e}", file=sys.stderr)
        write_report(paths, "symb_js", {"lines": [], "exit_code": SKIP_EXIT})
        return SKIP_EXIT
    except js_build.BuildError as e:
        print(f"symb_js: {e}", file=sys.stderr)
        write_report(paths, "symb_js", {"lines": [], "exit_code": 1})
        return 1

    frames = records["frames"]
    total = len(frames)
    ok = sum(1 for r in frames if r["ok"])
    indexed_ok = edge_verdict(records["indexed"])
    utf16_ok = edge_verdict(records["utf16"])
    lines = [summary_line(total, ok), edges_line(indexed_ok, utf16_ok)]
    for line in lines:
        print(line)
    exit_code = 0 if accuracy(ok, total) >= THRESHOLD and indexed_ok == 1 and utf16_ok == 1 else 1
    write_report(paths, "symb_js", {
        "lines": lines,
        "exit_code": exit_code,
        "generated_at": now_iso(),
        "threshold": THRESHOLD,
        "total": total,
        "ok": ok,
        "exactitud": round(accuracy(ok, total), 4),
        "frames": [public(r, False) for r in frames],
        "edges": {
            "indexed": {"ok": indexed_ok, "map_file": paths.rel(paths.store_map(EDGE_ID)),
                        "frames": [public(r, True) for r in records["indexed"]]},
            "utf16": {"ok": utf16_ok, "frames": [public(r, True) for r in records["utf16"]]},
        },
    })
    return exit_code


if __name__ == "__main__":
    sys.exit(main())
