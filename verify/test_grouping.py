"""Unit tests for verify/grouping.py and verify/lib/grouping_corpus.py (no Node, JDK or rastro)."""

import unittest

import grouping
from lib import grouping_corpus


def out_of(issues):
    """`rastro group` records for uuid -> issue_id."""
    return {u: {"uuid": u, "issue_id": i, "fingerprint": f"v1:{i}", "fingerprint_source": "generated"}
            for u, i in issues.items()}


def event(event_uuid, exc_type="Error", value="boom"):
    return {"event": "$exception", "uuid": event_uuid, "distinct_id": "t",
            "properties": {"$exception_list": [{"type": exc_type, "value": value,
                                                "mechanism": {"handled": False},
                                                "stacktrace": {"type": "raw", "frames": []}}]}}


def entry(event_uuid, app, version, bug, variant="esbuild", case=None, param=1, value="boom"):
    return {"event": event(event_uuid, value=value), "uuid": event_uuid, "app": app, "version": version,
            "variant": variant, "bug": bug, "case": case or bug, "param": param}


class BCubedTest(unittest.TestCase):
    GROUPS = {"a": "g1", "b": "g1", "c": "g2", "d": "g2"}

    def test_all_together(self):
        p, r = grouping.bcubed(self.GROUPS, {k: "i" for k in self.GROUPS})
        self.assertAlmostEqual(p, 0.5)
        self.assertAlmostEqual(r, 1.0)

    def test_all_separate(self):
        p, r = grouping.bcubed(self.GROUPS, {k: k for k in self.GROUPS})
        self.assertAlmostEqual(p, 1.0)
        self.assertAlmostEqual(r, 0.5)

    def test_perfect(self):
        p, r = grouping.bcubed(self.GROUPS, {"a": "x", "b": "x", "c": "y", "d": "y"})
        self.assertEqual((p, r), (1.0, 1.0))
        self.assertEqual(grouping.f1(p, r), 1.0)

    def test_mixed_by_hand(self):
        # Groups g1={a,b,c}, g2={d}; issues i1={a,b}, i2={c,d}.
        # Precision: a 2/2, b 2/2, c 1/2, d 1/2 -> 0.75. Recall: a 2/3, b 2/3, c 1/3, d 1/1 -> 2/3.
        groups = {"a": "g1", "b": "g1", "c": "g1", "d": "g2"}
        issues = {"a": "i1", "b": "i1", "c": "i2", "d": "i2"}
        p, r = grouping.bcubed(groups, issues)
        self.assertAlmostEqual(p, 0.75)
        self.assertAlmostEqual(r, 2 / 3)
        self.assertAlmostEqual(grouping.f1(p, r), 2 * 0.75 * (2 / 3) / (0.75 + 2 / 3))

    def test_missing_issue_is_a_singleton(self):
        groups = {"a": "g1", "b": "g1"}
        issues = grouping.issues_for(groups, out_of({"a": "i1"}))
        self.assertEqual(issues, {"a": "i1", "b": "missing:b"})
        p, r = grouping.bcubed(groups, issues)
        self.assertEqual((p, r), (1.0, 0.5))

    def test_empty(self):
        self.assertEqual(grouping.bcubed({}, {}), (0.0, 0.0))


class VersionsAndSeparationTest(unittest.TestCase):
    def test_versions_count_only_one_issue_across_versions(self):
        versions = [
            {"bug": "shop:x", "uuids_v1": ["a1", "a2"], "uuids_v2": ["a3"]},
            {"bug": "shop:y", "uuids_v1": ["b1"], "uuids_v2": ["b2"]},
            {"bug": "shop:z", "uuids_v1": ["c1"], "uuids_v2": ["c2"]},
            {"bug": "shop:w", "uuids_v1": ["d1"], "uuids_v2": []},
        ]
        out = out_of({"a1": "i", "a2": "i", "a3": "i", "b1": "j", "b2": "k", "c1": "l", "d1": "m"})
        results = grouping.version_results(versions, out)
        self.assertEqual([r["same_issue"] for r in results], [True, False, False, False])
        self.assertEqual(results[1]["issues"], ["j", "k"])

    def test_fused_pairs(self):
        pairs = [
            {"bug_a": "a", "bug_b": "b", "uuids_a": ["a1", "a2"], "uuids_b": ["b1"]},
            {"bug_a": "c", "bug_b": "d", "uuids_a": ["c1", "c2"], "uuids_b": ["d1", "d2"]},
            {"bug_a": "e", "bug_b": "f", "uuids_a": ["e1"], "uuids_b": ["f1"]},
        ]
        out = out_of({"a1": "i", "a2": "i", "b1": "j", "c1": "k", "c2": "l", "d1": "m", "d2": "l", "e1": "n"})
        results = grouping.separation_results(pairs, out)
        self.assertEqual([r["fused"] for r in results], [False, True, False])

    def test_lines_and_verdict(self):
        self.assertEqual(grouping.grouping_line(10, 3, 4, 1.0, 0.95),
                         "GROUPING eventos=10 grupos=3 issues=4 bcubed_p=1.0000 bcubed_r=0.9500 bcubed_f1=0.9744")
        self.assertEqual(grouping.versions_line(31, 31), "GROUPING-VERSIONES bugs=31 mismo_issue=31")
        self.assertEqual(grouping.separation_line(7, 0), "GROUPING-SEPARACION pares=7 fusionados=0")
        self.assertEqual(grouping.priority_line(7, 7), "PRIORIDAD casos=7 correctos=7")
        self.assertTrue(grouping.passes(0.98, 0.95, 3, 3, 0, 6, 6))
        self.assertFalse(grouping.passes(0.979, 1.0, 3, 3, 0, 6, 6))
        self.assertFalse(grouping.passes(1.0, 0.949, 3, 3, 0, 6, 6))
        self.assertFalse(grouping.passes(1.0, 1.0, 3, 2, 0, 6, 6))
        self.assertFalse(grouping.passes(1.0, 1.0, 3, 3, 1, 6, 6))
        self.assertFalse(grouping.passes(1.0, 1.0, 3, 3, 0, 6, 5))


class PriorityTest(unittest.TestCase):
    CASES = [
        {"case": "client", "uuid": "p1", "expected_source": "client", "expected_fingerprint": "fp"},
        {"case": "rule", "uuid": "p2", "expected_source": "rule", "expected_fingerprint": "rule:r"},
        {"case": "generated", "uuid": "p3", "expected_source": "generated", "expected_fingerprint": None},
        {"case": "wrong_rule", "uuid": "p4", "expected_source": "rule", "expected_fingerprint": "rule:r"},
        {"case": "missing", "uuid": "p5", "expected_source": "client", "expected_fingerprint": "x"},
    ]

    def test_evaluation(self):
        out = {
            "p1": {"uuid": "p1", "issue_id": "i", "fingerprint": "fp", "fingerprint_source": "client"},
            "p2": {"uuid": "p2", "issue_id": "j", "fingerprint": "rule:r", "fingerprint_source": "rule"},
            "p3": {"uuid": "p3", "issue_id": "k", "fingerprint": "v1:ab", "fingerprint_source": "generated"},
            "p4": {"uuid": "p4", "issue_id": "l", "fingerprint": "rule:other", "fingerprint_source": "rule"},
        }
        results = grouping.priority_results(self.CASES, out)
        self.assertEqual([r["ok"] for r in results], [True, True, True, False, False])
        self.assertEqual(results[3]["fingerprint"], "rule:other")
        self.assertIsNone(results[4]["source"])


class CorpusTest(unittest.TestCase):
    def corpus(self):
        return [
            entry("u1", "shop", "v1", "shop.a", param=1, value="m 1"),
            entry("u2", "shop", "v2", "shop.a", variant="terser", param=2, value="m 2"),
            entry("u3", "shop", "v1", "shop.b", param=1, value="m 1"),
            entry("u4", "shop", "v2", "shop.b", param=2, value="other"),
            entry("u5", "notes", "v1", "notes.c"),
        ]

    def test_groups_and_versions(self):
        corpus = self.corpus()
        groups = grouping_corpus.groups_of(corpus)
        self.assertEqual(groups["u1"], "shop:shop.a")
        self.assertEqual(groups["u5"], "notes:notes.c")
        versions = grouping_corpus.versions_of(corpus)
        self.assertEqual(versions, [
            {"bug": "shop:shop.a", "uuids_v1": ["u1"], "uuids_v2": ["u2"]},
            {"bug": "shop:shop.b", "uuids_v1": ["u3"], "uuids_v2": ["u4"]},
        ])

    def test_separation_pairs_share_type_and_message(self):
        corpus = self.corpus()
        pairs = grouping_corpus.separation_of(corpus, [("shop", "shop.a", "shop.b")])
        self.assertEqual(pairs, [{"bug_a": "shop:shop.a", "bug_b": "shop:shop.b",
                                  "uuids_a": ["u1", "u2"], "uuids_b": ["u3", "u4"]}])
        by_uuid = {e["uuid"]: e["event"] for e in corpus}
        self.assertTrue(grouping_corpus.shared_type_and_message(by_uuid, pairs[0]))
        lonely = {"bug_a": "x", "bug_b": "y", "uuids_a": ["u2"], "uuids_b": ["u4"]}
        self.assertFalse(grouping_corpus.shared_type_and_message(by_uuid, lonely))
        with self.assertRaises(grouping_corpus.BuildError):
            grouping_corpus.separation_of(corpus, [("shop", "shop.a", "shop.missing")])

    def test_priority_copy_keeps_the_stack(self):
        original = event("u1")
        copy = grouping_corpus.with_properties(original, "case", {"$exception_level": "warning"}, handled=True)
        self.assertEqual(copy["uuid"], grouping_corpus.priority_uuid("case"))
        self.assertNotEqual(copy["uuid"], "u1")
        self.assertTrue(copy["properties"]["$exception_list"][0]["mechanism"]["handled"])
        self.assertEqual(copy["properties"]["$exception_level"], "warning")
        self.assertFalse(original["properties"]["$exception_list"][0]["mechanism"]["handled"])
        self.assertNotIn("$exception_level", original["properties"])
        self.assertEqual(copy["properties"]["$exception_list"][0]["stacktrace"],
                         original["properties"]["$exception_list"][0]["stacktrace"])

    def test_coverage(self):
        summary = grouping_corpus.coverage(self.corpus())
        self.assertEqual(summary["shop:shop.a"], {"events": 2, "params": 2, "messages": 2, "cases": 1,
                                                  "variants": ["esbuild", "terser"], "versions": ["v1", "v2"]})


if __name__ == "__main__":
    unittest.main()
