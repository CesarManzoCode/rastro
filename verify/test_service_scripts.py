"""Unit tests of the service verification scripts without services: DLQ manifest, Grafana
answers, summary lines and the ClickHouse helpers."""

import json
import os
import tempfile
import unittest

import dlq
import grafana
import iac
import ingest_http
import ingest_kafka
from lib import ch, service

VALID = [
    {"event": "$exception", "uuid": f"00000000-0000-4000-8000-{i:012d}", "distinct_id": "d",
     "properties": {"$exception_list": [{"type": "Error", "value": str(i)}]}}
    for i in range(5)
]


class DlqManifestTest(unittest.TestCase):
    def setUp(self):
        self.lines, self.manifest = dlq.build_batch(VALID, "dlq-test")

    def test_counts_by_reason(self):
        counts = dlq.reason_counts(self.manifest["dead"])
        self.assertEqual(counts, {
            "oversized": len(dlq.GIANT_VALUE_BYTES),
            "invalid_json": len(dlq.NOT_JSON),
            "invalid_schema": 5,
            "corrupt_symbol_set": 2,
        })
        self.assertEqual(set(counts), set(dlq.DEAD_REASONS))
        self.assertEqual(len(self.lines), len(VALID) + sum(counts.values()))

    def test_manifest_shape(self):
        self.assertEqual(set(self.manifest), {"run_id", "valid", "dead"})
        self.assertEqual(self.manifest["run_id"], "dlq-test")
        self.assertEqual(sorted(self.manifest["valid"]), sorted(e["uuid"] for e in VALID))
        for d in self.manifest["dead"]:
            self.assertEqual(set(d), {"seq", "reason"})

    def test_seq_matches_line_kind(self):
        dead = {d["seq"]: d["reason"] for d in self.manifest["dead"]}
        valid = set(self.manifest["valid"])
        for seq, text in enumerate(self.lines):
            if seq in dead:
                continue
            self.assertIn(json.loads(text)["uuid"], valid)
        for seq, reason in dead.items():
            text = self.lines[seq]
            if reason == "invalid_json":
                with self.assertRaises(ValueError):
                    json.loads(text)
            elif reason == "oversized":
                self.assertGreater(len(text.encode("utf-8")), dlq.OVERSIZED_LIMIT)
            elif reason == "corrupt_symbol_set":
                frame = json.loads(text)["properties"]["$exception_list"][0]["stacktrace"]["frames"][0]
                self.assertEqual(frame["chunk_id"], dlq.CORRUPT_CHUNK)

    def test_giant_exception_size(self):
        giants = [self.lines[d["seq"]] for d in self.manifest["dead"] if d["reason"] == "oversized"]
        for text in giants:
            size = len(text.encode("utf-8"))
            # loadgen adds the three $rastro_* properties; leave room for them under 4 MiB.
            self.assertGreater(size, dlq.OVERSIZED_LIMIT)
            self.assertLess(size + 256, dlq.MESSAGE_LIMIT)
            self.assertNotIn("\n", text)

    def test_mixed_and_deterministic(self):
        kinds = ["dead" if seq in {d["seq"] for d in self.manifest["dead"]} else "valid"
                 for seq in range(len(self.lines))]
        self.assertNotEqual(kinds, sorted(kinds))
        self.assertEqual(dlq.build_batch(VALID, "dlq-test"), (self.lines, self.manifest))

    def test_invalid_schema_cases(self):
        texts = [self.lines[d["seq"]] for d in self.manifest["dead"] if d["reason"] == "invalid_schema"]
        values = [json.loads(t) for t in texts]
        self.assertIn([1, 2, 3], values)
        objects = [v for v in values if isinstance(v, dict)]
        self.assertTrue(any(v["event"] != "$exception" for v in objects))
        self.assertTrue(any("$exception_list" not in v["properties"] for v in objects))
        self.assertTrue(any(v["properties"].get("$exception_list") == [] for v in objects))
        self.assertTrue(any(any("type" not in e for e in v["properties"].get("$exception_list", []))
                            for v in objects))

    def test_corrupt_map_is_not_json(self):
        with self.assertRaises(ValueError):
            json.loads(dlq.CORRUPT_MAP)
        with tempfile.TemporaryDirectory() as tmp:
            dlq.write_corrupt_symbol_set(tmp, "c")
            self.assertEqual(sorted(os.listdir(tmp)), ["c.map", "c.min.js"])

    def test_line_and_verdict(self):
        self.assertEqual(dlq.summary_line(5, 5, 12, 12), "DLQ validos=5 escritos=5 muertos=12 esperados_muertos=12")
        self.assertTrue(dlq.passes(5, 5, 12, 12))
        self.assertFalse(dlq.passes(5, 4, 12, 12))
        self.assertFalse(dlq.passes(5, 5, 11, 12))


class GrafanaTest(unittest.TestCase):
    HEALTH = {"commit": "abc", "database": "ok", "version": "13.2.7"}
    SEARCH = [
        {"id": 1, "uid": "rastro", "title": "rastro", "type": "dash-db", "tags": []},
        {"id": 2, "uid": "other", "title": "rastro copy", "type": "dash-db"},
        {"id": 3, "uid": "rastro", "title": "rastro", "type": "dash-folder"},
    ]

    def test_health(self):
        self.assertEqual(grafana.health_status(self.HEALTH), "ok")
        self.assertEqual(grafana.health_status({"database": "failing"}), "failing")
        self.assertEqual(grafana.health_status({}), "error")
        self.assertEqual(grafana.health_status([]), "error")

    def test_dashboards(self):
        self.assertEqual(grafana.rastro_dashboards(self.SEARCH), 1)
        self.assertEqual(grafana.rastro_dashboards([]), 0)
        self.assertEqual(grafana.rastro_dashboards(self.SEARCH + self.SEARCH[:1]), 2)
        self.assertEqual(grafana.rastro_dashboards({"message": "unauthorized"}), 0)

    def test_line_and_verdict(self):
        self.assertEqual(grafana.summary_line("ok", 1), "GRAFANA salud=ok tablero_rastro=1")
        self.assertTrue(grafana.passes("ok", 1))
        self.assertFalse(grafana.passes("ok", 0))
        self.assertFalse(grafana.passes("ok", 2))
        self.assertFalse(grafana.passes("failing", 1))


class SummaryLinesTest(unittest.TestCase):
    def test_ingest_http(self):
        events = [{"status": 200}, {"status": 200}, {"status": 400}, {"status": 0}]
        total, accepted, rejected = ingest_http.tally(events)
        self.assertEqual(ingest_http.summary_line(total, accepted, rejected),
                         "INGEST-HTTP total=4 aceptados=2 rechazados=2")
        self.assertFalse(ingest_http.passes(total, accepted))
        self.assertTrue(ingest_http.passes(3, 3))

    def test_ingest_kafka(self):
        self.assertEqual(ingest_kafka.summary_line(12, 12), "INGEST-KAFKA total=12 filas=12")
        self.assertTrue(ingest_kafka.passes(12, 12))
        self.assertFalse(ingest_kafka.passes(12, 11))

    def test_ingest_kafka_jsonl_keeps_uuid(self):
        lines, uuids = ingest_kafka.jsonl_lines([json.dumps(VALID[0], indent=2)])
        self.assertEqual(uuids, [VALID[0]["uuid"]])
        self.assertNotIn("\n", lines[0])
        self.assertEqual(json.loads(lines[0]), VALID[0])
        with self.assertRaises(ValueError):
            ingest_kafka.jsonl_lines(['{"event": "$exception"}'])

    def test_iac(self):
        self.assertEqual(iac.summary_line(0, 0), "IAC validate=0 plan=0")
        self.assertTrue(iac.passes(0, 0))
        self.assertFalse(iac.passes(0, 1))
        plan = iac.plan_command("tofu", "/repo")
        self.assertEqual(plan[:3], ["tofu", "-chdir=deploy/tofu", "plan"])
        for flag in ("-input=false", "-lock=false", "-no-color", "-var=repo_root=/repo"):
            self.assertIn(flag, plan)
        self.assertEqual(iac.validate_command("tofu"), ["tofu", "-chdir=deploy/tofu", "validate", "-no-color"])


class ServiceHelpersTest(unittest.TestCase):
    def test_report_fields(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = service.report("x", ["A b=1"], 0, {"run_id": "r"}, reports_dir=tmp)
            with open(path, encoding="utf-8") as f:
                data = json.load(f)
        self.assertEqual(data["lines"], ["A b=1"])
        self.assertEqual(data["exit_code"], 0)
        self.assertEqual(data["run_id"], "r")
        self.assertTrue(data["generated_at"].endswith("Z"))

    def test_uuid_list(self):
        self.assertEqual(ch.uuid_list(["0a-1b"]), "('0a-1b')")
        with self.assertRaises(ValueError):
            ch.uuid_list(["x'; DROP"])

    def test_wait_count_times_out(self):
        clock = iter(range(100))
        calls = []
        original = ch.count
        ch.count = lambda sql, **kw: calls.append(sql) or 3
        try:
            got = ch.wait_count("q", 5, 2, clock=lambda: next(clock), sleep=lambda s: None)
        finally:
            ch.count = original
        self.assertEqual(got, 3)
        self.assertGreaterEqual(len(calls), 2)


if __name__ == "__main__":
    unittest.main()
