"""Unit tests of `verify/perf.py`, `verify/resilience.py` and `verify/lib/load.py` without
services: SQL for one run_id, R, METRICS dif from an exposition text, memory per component."""

import unittest

import perf
import resilience
from lib import load

RUN_ID = "perf-warm-20261221T000000Z"

EXPOSITION = """\
# HELP rastro_events_written Rows with status ok inserted.
# TYPE rastro_events_written counter
rastro_events_written_total 1000
# HELP rastro_events_dead Rows with status dead inserted.
# TYPE rastro_events_dead counter
rastro_events_dead_total{reason="invalid_json"} 3
rastro_events_dead_total{reason="invalid_schema"} 2
rastro_events_dead_total{reason="oversized"} 0
rastro_events_dead_total{reason="corrupt_symbol_set"} 0
# TYPE rastro_events_written_extra counter
rastro_events_written_extra_total 7
# EOF
"""

STATUS = """\
Name:\tclickhouse-server
VmPeak:\t 9000000 kB
VmHWM:\t  204800 kB
VmRSS:\t  102400 kB
"""


class SqlTest(unittest.TestCase):
    def test_filter_selects_the_run(self):
        self.assertEqual(load.run_filter(RUN_ID), f"JSONExtractString(properties, '$rastro_run_id') = '{RUN_ID}'")
        for sql in (load.rows_sql(RUN_ID), load.duplicates_sql(RUN_ID), load.throughput_sql(RUN_ID),
                    load.p99_sql(RUN_ID)):
            self.assertIn("FROM rastro.events WHERE", sql)
            self.assertIn(f"'{RUN_ID}'", sql)

    def test_unsafe_run_id_is_rejected(self):
        with self.assertRaises(ValueError):
            load.run_filter("x' OR 1=1 --")

    def test_duplicates_by_seq(self):
        sql = load.duplicates_sql(RUN_ID)
        self.assertIn("count() - uniqExact(JSONExtractUInt(properties, '$rastro_seq'))", sql)

    def test_throughput_inputs(self):
        sql = load.throughput_sql(RUN_ID)
        self.assertIn("toUnixTimestamp64Milli(max(inserted_at))", sql)
        self.assertIn("min(JSONExtractUInt(properties, '$rastro_sent_at'))", sql)

    def test_p99_of_latency(self):
        sql = load.p99_sql(RUN_ID)
        self.assertIn("quantileExact(0.99)", sql)
        self.assertIn("toUnixTimestamp64Milli(inserted_at) - JSONExtractInt(properties, '$rastro_sent_at')", sql)


class ThroughputTest(unittest.TestCase):
    def test_events_per_minute(self):
        self.assertEqual(load.events_per_minute(6_000_000, 0, 300_000), 1_200_000)
        self.assertEqual(load.events_per_minute(0, 0, 1000), 0.0)
        self.assertEqual(load.events_per_minute(10, 5000, 5000), 0.0)

    def test_run_stats_from_query_results(self):
        answers = {
            load.throughput_sql(RUN_ID): [{"rows": "120000", "last_inserted_ms": "1060000", "first_sent_ms": "1000000"}],
            load.duplicates_sql(RUN_ID): [{"duplicates": "0"}],
            load.p99_sql(RUN_ID): [{"p99_ms": 812.0}],
        }
        stats = load.run_stats(RUN_ID, query=answers.__getitem__)
        self.assertEqual(stats["rows"], 120000)
        self.assertEqual(stats["duplicates"], 0)
        self.assertEqual(stats["events_per_min"], 120000)
        self.assertEqual(stats["p99_ms"], 812.0)

    def test_lines_and_thresholds(self):
        stats = {"rows": 6_000_000, "duplicates": 0, "events_per_min": 1_234_567.4, "p99_ms": 1499.6}
        self.assertEqual(perf.throughput_line(6_000_000, stats),
                         "THROUGHPUT enviados=6000000 filas=6000000 duplicados=0 eventos_min=1234567 p99_ms=1500")
        self.assertTrue(perf.warm_passes(6_000_000, stats, 0, 9000.2))
        self.assertFalse(perf.warm_passes(6_000_000, stats, 1, 9000.2))
        self.assertFalse(perf.warm_passes(6_000_000, stats, 0, 14335.5))
        self.assertFalse(perf.warm_passes(6_000_001, stats, 0, 9000.2))
        self.assertEqual(perf.cold_line({"events_per_min": 150000.2}), "THROUGHPUT-FRIO eventos_min=150000")
        self.assertTrue(perf.cold_passes({"events_per_min": 100000}))
        self.assertFalse(perf.cold_passes({"events_per_min": 99999.9}))


class MetricsTest(unittest.TestCase):
    def test_metric_sum_matches_exact_names(self):
        self.assertEqual(load.metric_sum(EXPOSITION, "rastro_events_written_total"), 1000)
        self.assertEqual(load.metric_sum(EXPOSITION, "rastro_events_dead_total"), 5)
        self.assertEqual(load.metric_sum(EXPOSITION, "rastro_missing_total"), 0)

    def test_metrics_dif(self):
        self.assertEqual(load.metrics_dif(EXPOSITION, 1000, 5), 0)
        self.assertEqual(load.metrics_dif(EXPOSITION, 998, 6), 3)
        self.assertEqual(perf.metrics_line(0), "METRICS dif=0")


class MemoryTest(unittest.TestCase):
    def test_parsers(self):
        self.assertEqual(load.parse_vm_hwm_kib(STATUS), 204800)
        self.assertIsNone(load.parse_vm_hwm_kib("Name:\tkthreadd\n"))
        self.assertEqual(load.parse_top_pids("PID\n1234\n1290\n\n"), [1234, 1290])

    def test_sum_per_component(self):
        sampler = load.MemorySampler()
        samples = [
            ("rastro", 11, 300 * 1024), ("rastro", 11, 512 * 1024), ("rastro", 11, 400 * 1024),
            ("kafka", 21, 1024 * 1024), ("kafka", 22, 10 * 1024),
            ("clickhouse", 31, 2048 * 1024),
            ("prometheus", 41, 100 * 1024),
            ("grafana", 51, 150 * 1024), ("grafana", 52, 50 * 1024),
        ]
        for component, pid, kib in samples:
            sampler.record(component, pid, kib)
        components = sampler.components_mib(generator_kib=64 * 1024)
        self.assertEqual(components, {
            "rastro": 512, "kafka": 1034, "clickhouse": 2048, "prometheus": 100, "grafana": 200, "loadgen": 64,
        })
        self.assertEqual(load.total_mib(components), 3958)
        self.assertEqual(perf.mem_line(3957.1), "MEM rss_max_total_mib=3958 limite_mib=14336")


class CorpusTest(unittest.TestCase):
    def test_lines_are_compact_and_in_order(self):
        js = '{"event": "$exception", "uuid": "a"}\n\n'
        jvm = '{"event": "$exception", "uuid": "b"}\n'
        self.assertEqual(load.corpus_lines([js, jvm]),
                         ['{"event":"$exception","uuid":"a"}', '{"event":"$exception","uuid":"b"}'])

    def test_loadgen_command(self):
        cmd = load.loadgen_command(RUN_ID, "r.json", 20000, 300, corpus="c.jsonl", rastro="rastro")
        self.assertEqual(cmd[cmd.index("--corpus") + 1], "c.jsonl")
        self.assertEqual(cmd[cmd.index("--rate") + 1], "20000")
        self.assertEqual(cmd[cmd.index("--duration") + 1], "300")
        self.assertEqual(cmd[cmd.index("--run-id") + 1], RUN_ID)


class ResilienceTest(unittest.TestCase):
    def test_plan_matches_the_contract(self):
        self.assertEqual([(s[0], s[1], s[2]) for s in resilience.PLAN],
                         [(45, "rastro-kafka", "restart"), (105, "rastro", "kill"), (110, "rastro", "start")])
        self.assertEqual((resilience.RATE, resilience.DURATION_S, resilience.WAIT_S), (10000, 180, 600))

    def test_due_actions(self):
        plan = resilience.PLAN
        self.assertEqual(resilience.due_actions(plan, set(), 10), [])
        self.assertEqual(resilience.due_actions(plan, set(), 106), [0, 1])
        self.assertEqual(resilience.due_actions(plan, {0, 1}, 111), [2])

    def test_restarts_and_line(self):
        restarts = [
            {"target": "rastro-kafka", "action": "restart", "at_s": 45.0, "ok": True},
            {"target": "rastro", "action": "kill", "at_s": 105.0, "ok": True},
            {"target": "rastro", "action": "start", "at_s": 110.0, "ok": True},
        ]
        self.assertEqual(resilience.restarts_done(restarts), 2)
        self.assertEqual(resilience.summary_line(1_800_000, 1_800_000, 0, 2),
                         "RESILIENCE enviados=1800000 filas=1800000 duplicados=0 reinicios=2")
        self.assertTrue(resilience.passes(10, 10, 0, 2))
        self.assertFalse(resilience.passes(10, 10, 0, 1))
        self.assertFalse(resilience.passes(10, 11, 1, 2))


if __name__ == "__main__":
    unittest.main()
