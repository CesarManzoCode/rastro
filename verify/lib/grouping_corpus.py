"""Generate the grouping corpus with known groups from the real events of the sample apps.

Contract §5, §9 (GROUPING row, `labels.json`) and D09. Inputs are the outputs of
`verify/lib/js_build.py` (`build/js/events.jsonl`, `truth.json`, `cases.json`) and of
`verify/lib/jvm_build.py` (`build/jvm/...`); no stack is synthetic:

- Every JS event (both apps, both versions, both minifiers, every case and param) and every JVM
  event of `ledger` goes to the corpus unchanged. Its true group is `<app>:<bug>`.
- `versions`: one entry per JS bug with its `v1` and `v2` events.
- `separation`: one entry per pair of distinct bugs with the same type and message (`twins` of
  each app), with every event of each bug.
- `priority`: copies of real events with a new `uuid` and the properties that select each
  priority case of §5, checked against `fixtures/grouping/rules.json`. They stay out of `groups`:
  a client or rule fingerprint is not the bug's group by design.

`generate()` writes `build/grouping/events.jsonl` (without labels) and `build/grouping/labels.json`
exactly as §9 and returns the labels plus a per-group coverage summary.
"""

import copy
import json
import os
import re
import uuid

try:
    from . import js_build
except ImportError:  # run as a script: verify/lib is sys.path[0]
    import js_build

ROOT = js_build.ROOT
BuildError = js_build.BuildError

JS_VERSIONS = ("v1", "v2")
MIN_SEPARATION_PAIRS = 5
# Fixed namespace for the uuids of the priority events (uuid5).
UUID_NAMESPACE = uuid.UUID("8a4e2c71-3f9b-5d06-b1e7-5c2a9d8f4e13")

# Rules of fixtures/grouping/rules.json the priority cases rely on.
RULE_LEVEL = "fatal-level"
RULE_COMBINED = "cart-handled-warning"


class Layout:
    """Paths of the inputs and outputs, all derived from the repository root."""

    def __init__(self, root=ROOT):
        self.root = root
        self.js = os.path.join(root, "build", "js")
        self.jvm = os.path.join(root, "build", "jvm")
        self.rules = os.path.join(root, "fixtures", "grouping", "rules.json")
        self.out = os.path.join(root, "build", "grouping")
        self.events = os.path.join(self.out, "events.jsonl")
        self.labels = os.path.join(self.out, "labels.json")


# --- Pure helpers (covered by verify/test_grouping.py) ---------------------------------------


def group_label(app, bug):
    return f"{app}:{bug}"


def priority_uuid(case):
    return str(uuid.uuid5(UUID_NAMESPACE, f"grouping/priority/{case}"))


def entries(events, truth):
    """Corpus entries `{"event","uuid","app","version","variant","bug","case","param"}` of the
    events that have truth, in event order."""
    out = []
    for event in events:
        meta = truth.get(event.get("uuid"))
        if meta is None:
            continue
        out.append({
            "event": event,
            "uuid": event["uuid"],
            "app": meta["app"],
            "version": meta["version"],
            "variant": meta.get("minifier") or meta.get("variant"),
            "bug": meta["bug"],
            "case": meta["case"],
            "param": meta["param"],
        })
    return out


def groups_of(corpus):
    return {e["uuid"]: group_label(e["app"], e["bug"]) for e in corpus}


def versions_of(corpus, versions=JS_VERSIONS):
    """One entry per bug present in more than one version, with the uuids of each version."""
    by_bug = {}
    for e in corpus:
        by_bug.setdefault(group_label(e["app"], e["bug"]), {}).setdefault(e["version"], []).append(e["uuid"])
    out = []
    for bug, by_version in by_bug.items():
        if all(v in by_version for v in versions):
            out.append({"bug": bug, "uuids_v1": by_version[versions[0]], "uuids_v2": by_version[versions[1]]})
    return out


def separation_of(corpus, twins):
    """`twins`: [(app, bug_a, bug_b)]. One entry per pair with every event of each bug."""
    by_bug = {}
    for e in corpus:
        by_bug.setdefault(group_label(e["app"], e["bug"]), []).append(e["uuid"])
    out = []
    for app, bug_a, bug_b in twins:
        a, b = group_label(app, bug_a), group_label(app, bug_b)
        if a not in by_bug or b not in by_bug:
            raise BuildError(f"twin pair {a}/{b} has no events")
        out.append({"bug_a": a, "bug_b": b, "uuids_a": by_bug[a], "uuids_b": by_bug[b]})
    return out


def shared_type_and_message(events_by_uuid, pair):
    """Whether some event of each side of a separation pair has the same type and message."""
    def keys(uuids):
        out = set()
        for u in uuids:
            exc = events_by_uuid[u]["properties"]["$exception_list"][0]
            out.add((exc.get("type"), exc.get("value", "")))
        return out
    return bool(keys(pair["uuids_a"]) & keys(pair["uuids_b"]))


def coverage(corpus):
    """Per group: number of events, params, distinct messages, cases (call paths), variants and
    versions."""
    out = {}
    for e in corpus:
        g = out.setdefault(group_label(e["app"], e["bug"]),
                           {"events": 0, "params": set(), "messages": set(), "cases": set(),
                            "variants": set(), "versions": set()})
        exc = e["event"]["properties"]["$exception_list"][0]
        g["events"] += 1
        g["params"].add(e["param"])
        g["messages"].add(exc.get("value", ""))
        g["cases"].add(e["case"])
        g["variants"].add(e["variant"])
        g["versions"].add(e["version"])
    return {k: {"events": v["events"], "params": len(v["params"]), "messages": len(v["messages"]),
                "cases": len(v["cases"]), "variants": sorted(v["variants"]), "versions": sorted(v["versions"])}
            for k, v in sorted(out.items())}


def with_properties(event, case, properties, handled=None):
    """Copy of a real event with a new uuid, extra properties and, optionally, another
    `mechanism.handled` on its first exception. The stack is not touched."""
    out = copy.deepcopy(event)
    out["uuid"] = priority_uuid(case)
    out["properties"].update(properties)
    if handled is not None:
        out["properties"]["$exception_list"][0].setdefault("mechanism", {})["handled"] = handled
    return out


def rule_ids(rules):
    return [rule["id"] for rule in rules.get("rules", [])]


def first(corpus, predicate, what):
    for e in corpus:
        if predicate(e):
            return e
    raise BuildError(f"no corpus event for {what}")


def priority_cases(js_corpus, jvm_corpus, js_truth, rules):
    """Priority events (§5) and their labels: `[(event, {"case","uuid","expected_source",
    "expected_fingerprint"})]`. `expected_fingerprint` is None for `generated`."""
    ids = rule_ids(rules)
    for needed in (RULE_LEVEL, RULE_COMBINED):
        if needed not in ids:
            raise BuildError(f"fixtures/grouping/rules.json has no rule {needed!r}")
    combined = next(r for r in rules["rules"] if r["id"] == RULE_COMBINED)["filters"]
    value_regex = re.compile(combined["exception_values_regex"])

    def matches_combined_except_properties(e):
        exc = e["event"]["properties"]["$exception_list"][0]
        sources = [f.get("source") or "" for f in js_truth[e["uuid"]]["truth"]]
        return (e["variant"] == "esbuild" and exc.get("type") in combined["exception_types"]
                and value_regex.search(exc.get("value", "")) is not None
                and any(combined["exception_sources_contains"] in s for s in sources))

    cart = first(js_corpus, matches_combined_except_properties, RULE_COMBINED)
    shop = first(js_corpus, lambda e: e["app"] == "shop" and e["uuid"] != cart["uuid"], "a shop event")
    notes = first(js_corpus, lambda e: e["app"] == "notes", "a notes event")
    ledger = first(jvm_corpus, lambda e: True, "a ledger event")
    ledger_other = first(jvm_corpus, lambda e: e["bug"] != ledger["bug"], "a second ledger event")

    specs = [
        ("client_over_matching_rule", notes,
         {"$exception_fingerprint": "client-notes-checkout", "$exception_level": "fatal"}, None,
         "client", "client-notes-checkout"),
        ("rule_over_generated", shop, {"$exception_level": "fatal"}, None, "rule", f"rule:{RULE_LEVEL}"),
        ("rule_over_generated_jvm", ledger, {"$exception_level": "fatal"}, None, "rule", f"rule:{RULE_LEVEL}"),
        ("client_without_rule", ledger_other, {"$exception_fingerprint": "ledger-client"}, None,
         "client", "ledger-client"),
        ("rule_combined_filters", cart, {"$exception_level": "warning"}, True, "rule", f"rule:{RULE_COMBINED}"),
        # Every filter of the combined rule matches but `exception_handled`; the level rule does not.
        ("no_rule_matches", cart, {"$exception_level": "warning"}, False, "generated", None),
        ("client_list", notes, {"$exception_fingerprint": ["notes", "sync", "client"]}, None,
         "client", "notes:sync:client"),
    ]
    out = []
    for case, entry, properties, handled, source, fingerprint in specs:
        event = with_properties(entry["event"], case, properties, handled)
        out.append((event, {"case": case, "uuid": event["uuid"], "expected_source": source,
                            "expected_fingerprint": fingerprint}))
    return out


def labels(js_corpus, jvm_corpus, twins, priority):
    corpus = js_corpus + jvm_corpus
    return {
        "groups": groups_of(corpus),
        "versions": versions_of(js_corpus),
        "separation": separation_of(corpus, twins),
        "priority": [label for _, label in priority],
    }


def twins_of(js_cases, jvm_cases, jvm_app):
    out = []
    for app, cases in js_cases.items():
        out += [(app, a, b) for a, b in cases.get("twins", [])]
    out += [(jvm_app, a, b) for a, b in jvm_cases.get("twins", [])]
    return out


# --- Generation ------------------------------------------------------------------------------


def read_json(path):
    with open(path, encoding="utf-8") as f:
        return json.load(f)


def read_jsonl(path):
    with open(path, encoding="utf-8") as f:
        return [json.loads(line) for line in f if line.strip()]


def generate(root=ROOT):
    """Writes `build/grouping/events.jsonl` and `labels.json`; returns {"labels","coverage"}."""
    layout = Layout(root)
    js_truth = read_json(os.path.join(layout.js, "truth.json"))
    jvm_truth = read_json(os.path.join(layout.jvm, "truth.json"))
    js_corpus = entries(read_jsonl(os.path.join(layout.js, "events.jsonl")), js_truth)
    jvm_corpus = entries(read_jsonl(os.path.join(layout.jvm, "events.jsonl")), jvm_truth)
    if not js_corpus or not jvm_corpus:
        raise BuildError("the JS or JVM build produced no events")
    jvm_app = jvm_corpus[0]["app"]
    twins = twins_of(read_json(os.path.join(layout.js, "cases.json")),
                     read_json(os.path.join(layout.jvm, "cases.json")), jvm_app)
    priority = priority_cases(js_corpus, jvm_corpus, js_truth, read_json(layout.rules))
    result = labels(js_corpus, jvm_corpus, twins, priority)

    events = [e["event"] for e in js_corpus + jvm_corpus] + [event for event, _ in priority]
    by_uuid = {event["uuid"]: event for event in events}
    if len(by_uuid) != len(events):
        raise BuildError("duplicate event uuids in the grouping corpus")
    if len(result["separation"]) < MIN_SEPARATION_PAIRS:
        raise BuildError(f"only {len(result['separation'])} separation pairs (< {MIN_SEPARATION_PAIRS})")
    for pair in result["separation"]:
        if not shared_type_and_message(by_uuid, pair):
            raise BuildError(f"pair {pair['bug_a']}/{pair['bug_b']} never shares type and message")

    os.makedirs(layout.out, exist_ok=True)
    with open(layout.events, "w", encoding="utf-8") as f:
        for event in events:
            f.write(json.dumps(event, ensure_ascii=False) + "\n")
    with open(layout.labels, "w", encoding="utf-8") as f:
        json.dump(result, f, ensure_ascii=False, indent=1)
        f.write("\n")
    return {"labels": result, "coverage": coverage(js_corpus + jvm_corpus)}
