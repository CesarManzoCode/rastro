"""Build the JavaScript sample apps with real minifiers and capture their ground truth.

Contract §9 (JavaScript truth, `source` normalization, artifacts) and D08–D09. For each app and
version under `fixtures/js/apps/`:

- `build/js/<app>/<version>/esbuild/bundle.js`: esbuild bundles and minifies the app.
- `build/js/<app>/<version>/terser/bundle.js`: an unminified esbuild bundle minified by terser,
  which composes esbuild's map as its input map.
- Each build copies the app's `src/` next to its bundle and bundles that copy, so the maps list
  `src/<file>.js` as a real project's build does, the same in every version (the fixture path
  `<app>/<version>/` would make every version a different source for grouping).
- Each bundle and its map are copied to the symbol store as `build/symbols/js/<id>.min.js` and
  `<id>.map`, with `<id>` = `<app>-<version>-<minifier>` (§4.1).

Then every case runs with every param from the original sources (truth) and from each bundle
(minified) through `verify/js/capture.mjs`, and the results become:

- `build/js/events.jsonl`: one raw `$exception` event (§3) per (app, version, minifier, case,
  param), with the app frames of the minified run from the outermost to the innermost.
- `build/js/truth.json`: by event `uuid`, the case, its original frames (with `source`
  normalized by §9) and its minified frames (with `file` relative to the repository).
- `build/js/cases.json`: the cases of each app and its pairs of bugs with the same type and
  message (`twins`).

`build()` raises `MissingTool` when Node or `fixtures/js/node_modules` is missing, so callers can
exit 77.
"""

import concurrent.futures
import json
import os
import shutil
import subprocess
import sys
import uuid

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))

APPS = ("shop", "notes")
VERSIONS = ("v1", "v2")
MINIFIERS = ("esbuild", "terser")
PARAMS = (1, 2, 3, 4, 5, 6)
PLATFORM = "web:javascript"
DISTINCT_ID = "rastro-js-fixtures"
# Fixed namespace for the deterministic event uuids (uuid5).
UUID_NAMESPACE = uuid.UUID("6f1c2a8e-4b7d-5e39-9a0c-3d5e7f9b1c24")
SKIP_EXIT = 77


class MissingTool(Exception):
    """Node or the pinned Node dependencies are not available."""


class BuildError(Exception):
    """A minifier or a capture failed."""


class Layout:
    """Paths used by the build, all derived from the repository root."""

    def __init__(self, root=ROOT):
        self.root = root
        self.fixtures = os.path.join(root, "fixtures", "js")
        self.apps = os.path.join(self.fixtures, "apps")
        self.bin = os.path.join(self.fixtures, "node_modules", ".bin")
        self.capture = os.path.join(root, "verify", "js", "capture.mjs")
        self.build_js = os.path.join(root, "build", "js")
        self.symbols_js = os.path.join(root, "build", "symbols", "js")

    def entry(self, app, version):
        return os.path.join(self.apps, app, version, "src", "index.js")

    def src_dir(self, app, version):
        return os.path.join(self.apps, app, version, "src")

    def out_dir(self, app, version, minifier):
        return os.path.join(self.build_js, app, version, minifier)

    def bundle(self, app, version, minifier):
        return os.path.join(self.out_dir(app, version, minifier), "bundle.js")

    def tool(self, name):
        return os.path.join(self.bin, name)


# --- Pure helpers (covered by verify/test_js_build.py) ---------------------------------------


def symbol_id(app, version, minifier):
    return f"{app}-{version}-{minifier}"


def bundle_filename(app, version, minifier):
    return f"app:///{app}/{version}/{minifier}/bundle.js"


def event_uuid(app, version, minifier, case, param):
    return str(uuid.uuid5(UUID_NAMESPACE, f"js/{app}/{version}/{minifier}/{case}/{param}"))


def normalize_source(source, app, version):
    """§9: what follows the last `/<app>/<version>/`; otherwise without a leading `./`."""
    if source is None:
        return None
    marker = f"/{app}/{version}/"
    index = source.rfind(marker)
    if index >= 0:
        return source[index + len(marker):]
    return source[2:] if source.startswith("./") else source


def frame_path(frame):
    """Filesystem path of a captured frame (`file://` URLs are reduced to their path)."""
    file = frame.get("file") or ""
    return file[len("file://"):] if file.startswith("file://") else file


def under_dir(directory):
    prefix = os.path.join(os.path.realpath(directory), "")
    return lambda frame: os.path.realpath(frame_path(frame)).startswith(prefix) if frame_path(frame) else False


def is_file(path):
    target = os.path.realpath(path)
    return lambda frame: bool(frame_path(frame)) and os.path.realpath(frame_path(frame)) == target


def app_frames(frames, keep):
    """App frames of a V8 stack (innermost first), returned from the outermost to the innermost."""
    return [frame for frame in reversed(frames) if keep(frame)]


def js_frame(frame, app, version, minifier):
    return {
        "platform": PLATFORM,
        "filename": bundle_filename(app, version, minifier),
        "function": frame["function"],
        "lineno": frame["line"],
        "colno": frame["column"],
        "chunk_id": symbol_id(app, version, minifier),
        "in_app": True,
    }


def make_event(app, version, minifier, case, param, captured, frames):
    """Raw `$exception` event (§3) for a minified run; `frames` go outermost to innermost."""
    return {
        "event": "$exception",
        "uuid": event_uuid(app, version, minifier, case, param),
        "distinct_id": DISTINCT_ID,
        "properties": {
            "$exception_list": [
                {
                    "type": captured["type"],
                    "value": captured["message"],
                    "mechanism": {"handled": False, "synthetic": False, "type": "generic"},
                    "stacktrace": {
                        "type": "raw",
                        "frames": [js_frame(frame, app, version, minifier) for frame in frames],
                    },
                }
            ]
        },
    }


def truth_frame(frame, app, version):
    return {
        "source": normalize_source(frame_path(frame), app, version),
        "line": frame["line"],
        "column": frame["column"],
        "function": frame.get("function_name"),
        "display": frame["function"],
    }


def minified_frame(frame, root):
    return {
        "file": os.path.relpath(frame_path(frame), root),
        "lineno": frame["line"],
        "colno": frame["column"],
        "function": frame["function"],
    }


# --- Tools and processes ---------------------------------------------------------------------


def require_tools(layout):
    """Path to `node`; raises MissingTool if Node or the pinned dependencies are missing."""
    node = shutil.which("node")
    if node is None:
        raise MissingTool("node not found in PATH")
    for name in ("esbuild", "terser"):
        if not os.access(layout.tool(name), os.X_OK):
            raise MissingTool(f"{os.path.relpath(layout.tool(name), layout.root)} missing; run `make fetch`")
    return node


def node_env():
    env = dict(os.environ)
    # Source-map support or preloads from the caller's environment would change the stacks.
    env.pop("NODE_OPTIONS", None)
    return env


def run(cmd, cwd):
    result = subprocess.run(cmd, cwd=cwd, capture_output=True, text=True, env=node_env())
    if result.returncode != 0:
        detail = (result.stderr or result.stdout).strip()
        raise BuildError(f"`{' '.join(cmd)}` exited {result.returncode}: {detail}")
    return result.stdout


def build_esbuild(layout, app, version):
    out = layout.out_dir(app, version, "esbuild")
    run([layout.tool("esbuild"), STAGED_ENTRY, "--bundle", "--minify", "--sourcemap",
         "--platform=node", "--format=cjs", "--charset=utf8", "--outfile=bundle.js"], cwd=out)


def build_terser(layout, app, version):
    out = layout.out_dir(app, version, "terser")
    run([layout.tool("esbuild"), STAGED_ENTRY, "--bundle", "--sourcemap",
         "--platform=node", "--format=cjs", "--charset=utf8", "--outfile=unminified.js"], cwd=out)
    run([layout.tool("terser"), "unminified.js", "-c", "-m",
         "--source-map", "content='unminified.js.map',includeSources,url='bundle.js.map'",
         "-o", "bundle.js"], cwd=out)


BUILDERS = {"esbuild": build_esbuild, "terser": build_terser}

# Entry of the copy of `src/` that each build bundles, relative to its output directory.
STAGED_ENTRY = os.path.join("src", "index.js")


def capture(layout, node, module, case, param):
    return json.loads(run([node, layout.capture, module, case, str(param)], cwd=layout.root))


def list_cases(layout, node, module):
    return json.loads(run([node, layout.capture, "--list", module], cwd=layout.root))


# --- Build -----------------------------------------------------------------------------------


def build(root=ROOT, jobs=None):
    """Build bundles, the symbol store, events and truth. Returns a summary dict."""
    layout = Layout(root)
    node = require_tools(layout)

    corpus = {}
    for app in APPS:
        listed = {version: list_cases(layout, node, layout.entry(app, version)) for version in VERSIONS}
        first = listed[VERSIONS[0]]
        for version in VERSIONS[1:]:
            if listed[version]["cases"] != first["cases"]:
                raise BuildError(f"{app} {version} does not have the same case ids and bugs as {VERSIONS[0]}")
        corpus[app] = first

    os.makedirs(layout.symbols_js, exist_ok=True)
    for app in APPS:
        for version in VERSIONS:
            for minifier in MINIFIERS:
                out = layout.out_dir(app, version, minifier)
                shutil.rmtree(out, ignore_errors=True)
                os.makedirs(out)
                shutil.copytree(layout.src_dir(app, version), os.path.join(out, "src"))
                BUILDERS[minifier](layout, app, version)
                sid = symbol_id(app, version, minifier)
                shutil.copyfile(os.path.join(out, "bundle.js.map"), os.path.join(layout.symbols_js, f"{sid}.map"))
                shutil.copyfile(os.path.join(out, "bundle.js"), os.path.join(layout.symbols_js, f"{sid}.min.js"))

    truth_runs = [(app, version, c["id"], param)
                  for app in APPS for version in VERSIONS for c in corpus[app]["cases"] for param in PARAMS]
    minified_runs = [(app, version, minifier, c["id"], param)
                     for app in APPS for version in VERSIONS for minifier in MINIFIERS
                     for c in corpus[app]["cases"] for param in PARAMS]

    with concurrent.futures.ThreadPoolExecutor(max_workers=jobs or os.cpu_count() or 4) as pool:
        truth_futures = {key: pool.submit(capture, layout, node, layout.entry(key[0], key[1]), key[2], key[3])
                         for key in truth_runs}
        minified_futures = {key: pool.submit(capture, layout, node, layout.bundle(key[0], key[1], key[2]),
                                             key[3], key[4])
                            for key in minified_runs}
        truths = {key: future.result() for key, future in truth_futures.items()}
        minified = {key: future.result() for key, future in minified_futures.items()}

    events = []
    truth = {}
    for app, version, minifier, case, param in minified_runs:
        bug = next(c["bug"] for c in corpus[app]["cases"] if c["id"] == case)
        original = truths[(app, version, case, param)]
        run_min = minified[(app, version, minifier, case, param)]
        original_frames = app_frames(original["frames"], under_dir(layout.src_dir(app, version)))
        minified_frames = app_frames(run_min["frames"], is_file(layout.bundle(app, version, minifier)))
        event = make_event(app, version, minifier, case, param, run_min, minified_frames)
        events.append(event)
        truth[event["uuid"]] = {
            "app": app,
            "version": version,
            "minifier": minifier,
            "case": case,
            "bug": bug,
            "param": param,
            "type": original["type"],
            "message": original["message"],
            "truth": [truth_frame(frame, app, version) for frame in original_frames],
            "minified": [minified_frame(frame, layout.root) for frame in minified_frames],
        }

    os.makedirs(layout.build_js, exist_ok=True)
    with open(os.path.join(layout.build_js, "events.jsonl"), "w", encoding="utf-8") as f:
        for event in events:
            f.write(json.dumps(event, ensure_ascii=False) + "\n")
    with open(os.path.join(layout.build_js, "truth.json"), "w", encoding="utf-8") as f:
        json.dump(truth, f, ensure_ascii=False, indent=1)
        f.write("\n")
    with open(os.path.join(layout.build_js, "cases.json"), "w", encoding="utf-8") as f:
        json.dump(corpus, f, ensure_ascii=False, indent=1)
        f.write("\n")

    return {
        "events": len(events),
        "cases": {app: len(corpus[app]["cases"]) for app in APPS},
        "symbols": [symbol_id(a, v, m) for a in APPS for v in VERSIONS for m in MINIFIERS],
    }


def main():
    try:
        summary = build()
    except MissingTool as e:
        print(f"js_build: {e}", file=sys.stderr)
        return SKIP_EXIT
    except BuildError as e:
        print(f"js_build: {e}", file=sys.stderr)
        return 1
    print(f"js_build: {summary['events']} events, {len(summary['symbols'])} symbol sets")
    return 0


if __name__ == "__main__":
    sys.exit(main())
