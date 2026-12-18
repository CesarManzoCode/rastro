"""Build the JVM sample app, obfuscate it with R8 and capture its ground truth.

Contract §4.1, §4.3, §9 (JVM truth, `source` normalization, artifacts) and D08–D09. For the app
`fixtures/jvm/ledger/v1/`:

- `build/jvm/ledger/v1/app.jar`: `javac --release 17 -g` of `src/`, zipped.
- `build/jvm/ledger/v1/obf.jar` and `mapping.txt`: R8 9.5.34 in classfile mode with `rules.pro`
  (only `Driver.main` kept, `SourceFile` and `LineNumberTable` attributes kept); `--lib` is the
  `JAVA_HOME` of the `javac` link. The mapping is copied to `build/symbols/jvm/<pg_map_id>.txt`.

Every case runs with every param through `dev.rastro.ledger.Driver` from both jars, and:

- `build/jvm/events.jsonl`: one raw `$exception` event (§3) per (case, param), `platform: "java"`,
  with the app frames of the obfuscated run from the outermost to the innermost; events alternate
  between frames with `map_id` and frames with only a `r8-map-id-<pg_map_id>` `filename`.
- `build/jvm/truth.json`: by event `uuid`, the case, its original frames (`Throwable.getStackTrace()`
  of `app.jar`) and its obfuscated frames, both from the outermost to the innermost.
- `build/jvm/cases.json`: the cases of the app and its pairs of bugs with the same type and message.

`build()` raises `MissingTool` when `javac`, `java` or the R8 jar is missing, so callers can exit 77.
"""

import concurrent.futures
import json
import os
import re
import shutil
import subprocess
import sys
import uuid
import zipfile

try:
    from . import js_build
except ImportError:  # run as a script: verify/lib is sys.path[0]
    import js_build

ROOT = js_build.ROOT
SKIP_EXIT = js_build.SKIP_EXIT
MissingTool = js_build.MissingTool
BuildError = js_build.BuildError

APP = "ledger"
VERSION = "v1"
VARIANT = "r8"
PACKAGE = "dev.rastro.ledger"
DRIVER = f"{PACKAGE}.Driver"
PARAMS = (1, 2, 3)
PLATFORM = "java"
DISTINCT_ID = "rastro-jvm-fixtures"
R8_VERSION = "9.5.34"
MAP_ID_PREFIX = "r8-map-id-"
# Fixed namespace for the deterministic event uuids (uuid5).
UUID_NAMESPACE = uuid.UUID("2d7e4b1a-9c3f-5a60-8e2d-7b1c4f9a3e58")

MAP_ID_HEADER = re.compile(r"^#\s*pg_map_id:\s*(\S+)\s*$")
CLASS_LINE = re.compile(r"^(\S+) -> (\S+):\s*$")


class Layout:
    """Paths used by the build, all derived from the repository root."""

    def __init__(self, root=ROOT):
        self.root = root
        self.app_dir = os.path.join(root, "fixtures", "jvm", APP, VERSION)
        self.src = os.path.join(self.app_dir, "src")
        self.rules = os.path.join(self.app_dir, "rules.pro")
        self.r8_jar = os.path.join(root, ".cache", "tools", f"r8-{R8_VERSION}.jar")
        self.build_jvm = os.path.join(root, "build", "jvm")
        self.out = os.path.join(self.build_jvm, APP, VERSION)
        self.classes = os.path.join(self.out, "classes")
        self.app_jar = os.path.join(self.out, "app.jar")
        self.obf_jar = os.path.join(self.out, "obf.jar")
        self.mapping = os.path.join(self.out, "mapping.txt")
        self.symbols_jvm = os.path.join(root, "build", "symbols", "jvm")
        self.events = os.path.join(self.build_jvm, "events.jsonl")
        self.truth = os.path.join(self.build_jvm, "truth.json")
        self.cases = os.path.join(self.build_jvm, "cases.json")

    def store_mapping(self, map_id):
        return os.path.join(self.symbols_jvm, f"{map_id}.txt")

    def rel(self, path):
        return os.path.relpath(path, self.root)


class Tools:
    def __init__(self, javac, java, java_home, r8_jar):
        self.javac = javac
        self.java = java
        self.java_home = java_home
        self.r8_jar = r8_jar


# --- Pure helpers (covered by verify/test_jvm.py) --------------------------------------------


def read_map_id(text):
    """`# pg_map_id` of an R8 mapping header, or None. The header ends at the first class line."""
    for line in text.splitlines():
        if not line.startswith("#"):
            if line.strip():
                break
            continue
        match = MAP_ID_HEADER.match(line)
        if match:
            return match.group(1)
    return None


def obfuscated_classes(text):
    """Obfuscated names of every class line (`original -> obfuscated:`) of a mapping."""
    names = set()
    for line in text.splitlines():
        if line.startswith((" ", "\t", "#")):
            continue
        match = CLASS_LINE.match(line)
        if match:
            names.add(match.group(2))
    return names


def is_app_class(module):
    return module is not None and module.startswith(PACKAGE + ".")


def app_frames(frames, keep):
    """App frames of a `getStackTrace()` (innermost first), from the outermost to the innermost."""
    return [frame for frame in reversed(frames) if keep(frame.get("module"))]


def event_uuid(case, param):
    return str(uuid.uuid5(UUID_NAMESPACE, f"jvm/{APP}/{VERSION}/{VARIANT}/{case}/{param}"))


def with_map_id(index):
    """Half of the events carry `map_id`; the other half only the `r8-map-id-` file name."""
    return index % 2 == 0


def java_frame(frame, map_id, use_map_id):
    filename = frame.get("source")
    out = {"platform": PLATFORM, "module": frame["module"], "function": frame["function"]}
    if use_map_id:
        out["filename"] = filename
        out["map_id"] = map_id
    else:
        out["filename"] = filename if (filename or "").startswith(MAP_ID_PREFIX) else MAP_ID_PREFIX + map_id
    out["lineno"] = frame["line"]
    out["in_app"] = True
    return out


def make_event(case, param, captured, frames, map_id, use_map_id):
    """Raw `$exception` event (§3) for an obfuscated run; `frames` go outermost to innermost."""
    return {
        "event": "$exception",
        "uuid": event_uuid(case, param),
        "distinct_id": DISTINCT_ID,
        "properties": {
            "$exception_list": [
                {
                    "type": captured["type"],
                    "value": captured.get("message") or "",
                    "mechanism": {"handled": False, "synthetic": False, "type": "generic"},
                    "stacktrace": {
                        "type": "raw",
                        "frames": [java_frame(frame, map_id, use_map_id) for frame in frames],
                    },
                }
            ]
        },
    }


def truth_frame(frame):
    return {
        "module": frame["module"],
        "function": frame["function"],
        "source": js_build.normalize_source(frame.get("source"), APP, VERSION),
        "line": frame["line"],
    }


def obfuscated_frame(frame, jar):
    return {"file": jar, "module": frame["module"], "function": frame["function"],
            "filename": frame.get("source"), "lineno": frame["line"]}


# --- Tools and processes ---------------------------------------------------------------------


def require_tools(layout):
    """`javac`, `java`, `JAVA_HOME` (from the resolved `javac` link) and the R8 jar."""
    javac = shutil.which("javac")
    if javac is None:
        raise MissingTool("javac not found in PATH")
    java_home = os.path.dirname(os.path.dirname(os.path.realpath(javac)))
    java = os.path.join(java_home, "bin", "java")
    if not os.access(java, os.X_OK):
        raise MissingTool(f"{java} missing")
    if not os.path.isfile(layout.r8_jar):
        raise MissingTool(f"{layout.rel(layout.r8_jar)} missing; run `make fetch`")
    return Tools(javac, java, java_home, layout.r8_jar)


def run(cmd, cwd):
    result = subprocess.run(cmd, cwd=cwd, capture_output=True, text=True)
    if result.returncode != 0:
        detail = (result.stderr or result.stdout).strip()
        raise BuildError(f"`{' '.join(cmd)}` exited {result.returncode}: {detail}")
    return result.stdout


def java_sources(layout):
    sources = []
    for directory, _, files in os.walk(layout.src):
        sources += [os.path.join(directory, name) for name in files if name.endswith(".java")]
    return sorted(sources)


def compile_app(layout, tools):
    shutil.rmtree(layout.out, ignore_errors=True)
    os.makedirs(layout.classes)
    run([tools.javac, "--release", "17", "-g", "-d", layout.classes] + java_sources(layout), cwd=layout.root)
    with zipfile.ZipFile(layout.app_jar, "w", zipfile.ZIP_DEFLATED) as jar:
        for directory, _, files in os.walk(layout.classes):
            for name in sorted(files):
                path = os.path.join(directory, name)
                jar.write(path, os.path.relpath(path, layout.classes).replace(os.sep, "/"))


def obfuscate(layout, tools):
    run([tools.java, "-cp", tools.r8_jar, "com.android.tools.r8.R8", "--classfile", "--release",
         "--lib", tools.java_home, "--pg-conf", layout.rules, "--pg-map-output", layout.mapping,
         "--output", layout.obf_jar, layout.app_jar], cwd=layout.out)


def capture(tools, jar, case, param):
    return json.loads(run([tools.java, "-cp", jar, DRIVER, case, str(param)], cwd=os.path.dirname(jar)))


def list_cases(tools, jar):
    return json.loads(run([tools.java, "-cp", jar, DRIVER, "--list"], cwd=os.path.dirname(jar)))


def write_json(path, data):
    with open(path, "w", encoding="utf-8") as f:
        json.dump(data, f, ensure_ascii=False, indent=1)
        f.write("\n")


# --- Build -----------------------------------------------------------------------------------


def build(root=ROOT, jobs=None):
    """Build both jars, the symbol store, events and truth. Returns a summary dict."""
    layout = Layout(root)
    tools = require_tools(layout)
    compile_app(layout, tools)
    obfuscate(layout, tools)

    with open(layout.mapping, encoding="utf-8") as f:
        mapping_text = f.read()
    map_id = read_map_id(mapping_text)
    if map_id is None:
        raise BuildError(f"{layout.rel(layout.mapping)} has no `# pg_map_id` header")
    os.makedirs(layout.symbols_jvm, exist_ok=True)
    shutil.copyfile(layout.mapping, layout.store_mapping(map_id))
    obfuscated = obfuscated_classes(mapping_text)

    corpus = list_cases(tools, layout.app_jar)
    runs = [(c["id"], param) for c in corpus["cases"] for param in PARAMS]
    with concurrent.futures.ThreadPoolExecutor(max_workers=jobs or os.cpu_count() or 4) as pool:
        truth_futures = {key: pool.submit(capture, tools, layout.app_jar, *key) for key in runs}
        obf_futures = {key: pool.submit(capture, tools, layout.obf_jar, *key) for key in runs}
        truths = {key: future.result() for key, future in truth_futures.items()}
        obfs = {key: future.result() for key, future in obf_futures.items()}

    obf_file = layout.rel(layout.obf_jar)
    events = []
    truth = {}
    for index, (case, param) in enumerate(runs):
        bug = next(c["bug"] for c in corpus["cases"] if c["id"] == case)
        original = truths[(case, param)]
        run_obf = obfs[(case, param)]
        original_frames = app_frames(original["frames"], is_app_class)
        obf_frames = app_frames(run_obf["frames"], lambda module: module in obfuscated)
        use_map_id = with_map_id(index)
        event = make_event(case, param, run_obf, obf_frames, map_id, use_map_id)
        events.append(event)
        truth[event["uuid"]] = {
            "app": APP,
            "version": VERSION,
            "variant": VARIANT,
            "case": case,
            "bug": bug,
            "param": param,
            "type": original["type"],
            "message": original["message"],
            "map_id": map_id,
            "with_map_id": use_map_id,
            "obfuscated_type": run_obf["type"],
            "obfuscated_message": run_obf["message"],
            "truth": [truth_frame(frame) for frame in original_frames],
            "obfuscated": [obfuscated_frame(frame, obf_file) for frame in obf_frames],
        }

    os.makedirs(layout.build_jvm, exist_ok=True)
    with open(layout.events, "w", encoding="utf-8") as f:
        for event in events:
            f.write(json.dumps(event, ensure_ascii=False) + "\n")
    write_json(layout.truth, truth)
    write_json(layout.cases, corpus)

    return {"events": len(events), "cases": len(corpus["cases"]), "map_id": map_id,
            "mapping_file": layout.rel(layout.store_mapping(map_id))}


def main():
    try:
        summary = build()
    except MissingTool as e:
        print(f"jvm_build: {e}", file=sys.stderr)
        return SKIP_EXIT
    except BuildError as e:
        print(f"jvm_build: {e}", file=sys.stderr)
        return 1
    print(f"jvm_build: {summary['events']} events, mapping {summary['mapping_file']}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
