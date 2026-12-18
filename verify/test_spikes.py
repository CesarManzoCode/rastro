"""Unit tests for verify/spikes.py and verify/alerts.py (no rastro binary)."""

import unittest

import alerts
import spikes


def spike(issue_id, bucket_start):
    return {"kind": "spike", "issue_id": issue_id, "bucket_start": bucket_start, "count": 30, "baseline": 1.0}


class GenerateTest(unittest.TestCase):
    def test_same_seed_same_series(self):
        a = spikes.generate(seed=7, hours=13)
        b = spikes.generate(seed=7, hours=13)
        self.assertEqual(a, b)

    def test_other_seed_other_series(self):
        self.assertNotEqual(spikes.generate(seed=7, hours=13)["events"],
                            spikes.generate(seed=8, hours=13)["events"])

    def test_shape(self):
        series = spikes.generate()
        self.assertGreaterEqual(series["issues"], 50)
        self.assertGreaterEqual(series["buckets"] * 300, 12 * 3600)
        injected = series["injected"]
        self.assertGreaterEqual(len(injected), 40)
        self.assertEqual({i["kind"] for i in injected}, {"single", "ramp", "new_issue"})
        self.assertGreater(len({i["multiplier"] for i in injected if i["multiplier"]}), 1)
        for i in injected:
            self.assertLessEqual(i["from"], i["to"])
            self.assertEqual(i["from"] % 300, 0)
            if i["kind"] == "ramp":
                self.assertGreater(i["to"], i["from"])
        ts = [e["ts"] for e in series["events"]]
        self.assertEqual(ts, sorted(ts))

    def test_storm_is_deterministic(self):
        self.assertEqual(alerts.generate(seed=3, issues=5), alerts.generate(seed=3, issues=5))


class MatchTest(unittest.TestCase):
    INJECTED = [{"issue_id": "a", "from": 600, "to": 600},
                {"issue_id": "b", "from": 900, "to": 1500},
                {"issue_id": "c", "from": 300, "to": 300}]

    def test_detected_and_false(self):
        found = [spike("a", 600), spike("b", 1200), spike("a", 900), spike("d", 300)]
        detected, false = spikes.match_injected(self.INJECTED, found)
        self.assertEqual(detected, [True, True, False])
        self.assertEqual([(s["issue_id"], s["bucket_start"]) for s in false], [("a", 900), ("d", 300)])

    def test_bounds_are_inclusive(self):
        detected, false = spikes.match_injected(self.INJECTED, [spike("b", 900), spike("b", 1500)])
        self.assertEqual(detected, [False, True, False])
        self.assertEqual(false, [])

    def test_spike_of_another_issue_does_not_count(self):
        detected, false = spikes.match_injected(self.INJECTED, [spike("b", 600)])
        self.assertEqual(detected, [False, False, False])
        self.assertEqual(len(false), 1)

    def test_passes(self):
        self.assertTrue(spikes.passes(40, 38, 2, 3, 3))
        self.assertFalse(spikes.passes(40, 37, 0, 3, 3))
        self.assertFalse(spikes.passes(40, 40, 3, 3, 3))
        self.assertFalse(spikes.passes(40, 40, 0, 3, 2))
        self.assertFalse(spikes.passes(0, 0, 0, 0, 0))

    def test_case_ok(self):
        expect = [{"issue_id": "a", "bucket_start": 300}]
        self.assertTrue(spikes.case_ok(expect, [spike("a", 300)]))
        self.assertFalse(spikes.case_ok(expect, [spike("a", 300), spike("a", 600)]))
        self.assertFalse(spikes.case_ok(expect, []))
        self.assertTrue(spikes.case_ok([], []))


class ExpandTest(unittest.TestCase):
    def test_counts_to_events(self):
        events = spikes.expand_counts(3000, {"b": [2, 0, 1], "a": [1]})
        self.assertEqual(events, [
            {"ts": 3_000_000, "issue_id": "a"},
            {"ts": 3_000_000, "issue_id": "b"},
            {"ts": 3_150_000, "issue_id": "b"},
            {"ts": 3_600_000, "issue_id": "b"},
        ])

    def test_counts_stay_in_their_bucket(self):
        events = spikes.expand_counts(0, {"x": [7, 13]})
        self.assertEqual(sum(1 for e in events if e["ts"] < 300_000), 7)
        self.assertTrue(all(e["ts"] < 600_000 for e in events))

    def test_events_case_is_sorted(self):
        case = {"events": [{"ts": 5, "issue_id": "a"}, {"ts": 1, "issue_id": "b"}]}
        self.assertEqual([e["ts"] for e in spikes.case_events(case)], [1, 5])

    def test_cases_fixture_covers_every_prefix(self):
        import json
        with open(spikes.Paths().cases, encoding="utf-8") as f:
            cases = json.load(f)
        for prefix in ("new_issue", "ramp", "below_min", "no_data", "snooze"):
            self.assertTrue(any(c["name"].startswith(prefix) for c in cases), prefix)
        for case in cases:
            self.assertTrue(case["why"])
            self.assertTrue(("events" in case) != ("counts" in case), case["name"])


class StormSummaryTest(unittest.TestCase):
    OUTPUTS = [
        spike("a", 3600), {"kind": "alert", "issue_id": "a", "bucket_start": 3600, "window_start": 3900,
                           "status": "emitted"},
        {"kind": "notification", "window_start": 3900, "issue_ids": ["a"], "digest": False},
        spike("b", 3600), {"kind": "alert", "issue_id": "b", "bucket_start": 3600, "window_start": 3900,
                           "status": "suppressed"},
        spike("c", 3600), {"kind": "alert", "issue_id": "c", "bucket_start": 3600, "window_start": 3900,
                           "status": "suppressed"},
        {"kind": "notification", "window_start": 3900, "issue_ids": ["b", "c"], "digest": True},
    ]

    def test_summary(self):
        summary = alerts.summarize(self.OUTPUTS)
        self.assertEqual(summary["fired"], 3)
        self.assertEqual(summary["emitted"], 1)
        self.assertEqual(summary["suppressed"], 2)
        self.assertEqual(summary["max_per_window"], 2)
        self.assertEqual(summary["digests"], 1)
        self.assertEqual(summary["max_spikes_per_bucket"], 3)
        self.assertEqual(alerts.alerts_line(summary),
                         "ALERTS disparadas=3 emitidas=1 suprimidas=2 max_por_ventana=2")
        self.assertTrue(alerts.passes(summary, 10))
        self.assertFalse(alerts.passes(summary, 1))

    def test_lost_alert_fails(self):
        summary = alerts.summarize(self.OUTPUTS[:-3] + [spike("c", 3600)])
        self.assertEqual(summary["fired"], 3)
        self.assertFalse(alerts.passes(summary, 10))

    def test_empty(self):
        summary = alerts.summarize([])
        self.assertEqual((summary["fired"], summary["max_per_window"]), (0, 0))


if __name__ == "__main__":
    unittest.main()
