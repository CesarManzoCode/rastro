"""Unit tests for the pure builders of scripts/env.py (imported by path; no Docker)."""

import importlib.util
import json
import os
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
_spec = importlib.util.spec_from_file_location("rastro_env", os.path.join(ROOT, "scripts", "env.py"))
env = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(env)


class TopicCommandTest(unittest.TestCase):
    def test_create_exceptions_topic(self):
        cmd = env.topic_create_command()
        self.assertEqual(cmd[:4], ["docker", "exec", "rastro-kafka", "/opt/kafka/bin/kafka-topics.sh"])
        self.assertIn("--create", cmd)
        self.assertIn("--if-not-exists", cmd)
        self.assertEqual(cmd[cmd.index("--topic") + 1], "exceptions")
        self.assertEqual(cmd[cmd.index("--partitions") + 1], "12")
        self.assertEqual(cmd[cmd.index("--config") + 1], "max.message.bytes=4194304")
        self.assertEqual(cmd[cmd.index("--bootstrap-server") + 1], "rastro-kafka:29092")

    def test_list_probes_the_same_broker(self):
        cmd = env.topic_list_command()
        self.assertEqual(cmd[-1], "--list")
        self.assertEqual(cmd[cmd.index("--bootstrap-server") + 1], "rastro-kafka:29092")


class EmptyTopicTest(unittest.TestCase):
    def test_offsets_command_reads_high_watermarks(self):
        cmd = env.topic_offsets_command()
        self.assertEqual(cmd[:4], ["docker", "exec", "rastro-kafka", "/opt/kafka/bin/kafka-get-offsets.sh"])
        self.assertEqual(cmd[cmd.index("--topic") + 1], "exceptions")
        self.assertEqual(cmd[cmd.index("--time") + 1], "latest")
        self.assertEqual(cmd[cmd.index("--bootstrap-server") + 1], "rastro-kafka:29092")

    def test_parse_offsets_of_the_topic_only(self):
        text = "exceptions:0:2\nexceptions:11:0\nexceptions:8:7301542\nother:1:9\nnoise\n"
        self.assertEqual(env.parse_topic_offsets(text), {0: 2, 11: 0, 8: 7301542})
        self.assertEqual(env.parse_topic_offsets(""), {})

    def test_delete_records_json_skips_empty_partitions(self):
        payload = json.loads(env.delete_records_json({8: 7301542, 1: 0, 0: 2}))
        self.assertEqual(payload, {"version": 1, "partitions": [
            {"topic": "exceptions", "partition": 0, "offset": 2},
            {"topic": "exceptions", "partition": 8, "offset": 7301542},
        ]})
        self.assertIsNone(env.delete_records_json({0: 0, 1: 0}))

    def test_delete_records_command_reads_its_file_from_stdin(self):
        cmd = env.delete_records_command()
        self.assertEqual(cmd[:6], ["docker", "exec", "-i", "rastro-kafka", "sh", "-c"])
        self.assertIn("cat > /tmp/rastro-delete-records.json && /opt/kafka/bin/kafka-delete-records.sh", cmd[6])
        self.assertIn("--offset-json-file /tmp/rastro-delete-records.json", cmd[6])
        self.assertIn("--bootstrap-server rastro-kafka:29092", cmd[6])


class TofuVarsTest(unittest.TestCase):
    def test_vars(self):
        self.assertEqual(env.tofu_vars("/repo", 0), ["-var=repo_root=/repo", "-var=symbol_cache_bytes=0"])
        self.assertEqual(env.tofu_vars("/repo"), ["-var=repo_root=/repo", "-var=symbol_cache_bytes=1073741824"])

    def test_rejects_relative_root_and_bad_cache(self):
        with self.assertRaises(ValueError):
            env.tofu_vars("repo")
        for bad in (-1, 1.5, True, "10"):
            with self.assertRaises(ValueError):
                env.tofu_vars("/repo", bad)

    def test_apply_with_targets_and_replace(self):
        cmd = env.tofu_command("apply", "/repo", 5, targets=["docker_container.kafka"],
                               replace=["docker_container.rastro"])
        self.assertEqual(cmd[2], "apply")
        self.assertIn("-auto-approve", cmd)
        self.assertIn("-var=symbol_cache_bytes=5", cmd)
        self.assertIn("-target=docker_container.kafka", cmd)
        self.assertIn("-replace=docker_container.rastro", cmd)

    def test_destroy_and_unknown_action(self):
        self.assertEqual(env.tofu_command("destroy", "/repo")[2], "destroy")
        with self.assertRaises(ValueError):
            env.tofu_command("plan", "/repo")


class SqlTest(unittest.TestCase):
    def test_schema_statements_skip_comments(self):
        sql = "-- header; with semicolon\nCREATE DATABASE x;\n\nCREATE TABLE x.t (a UInt8)\n  ENGINE = Memory;\n"
        self.assertEqual(env.schema_statements(sql),
                         ["CREATE DATABASE x", "CREATE TABLE x.t (a UInt8)\n  ENGINE = Memory"])

    def test_repository_schema_has_its_tables(self):
        with open(env.SCHEMA, encoding="utf-8") as f:
            statements = env.schema_statements(f.read())
        self.assertTrue(statements[0].startswith("CREATE DATABASE"))
        self.assertTrue(any("rastro.events" in s for s in statements))

    def test_truncate_the_three_tables(self):
        self.assertEqual(env.truncate_statements(), [
            "TRUNCATE TABLE IF EXISTS rastro.events",
            "TRUNCATE TABLE IF EXISTS rastro.issues",
            "TRUNCATE TABLE IF EXISTS rastro.alerts",
        ])


if __name__ == "__main__":
    unittest.main()
