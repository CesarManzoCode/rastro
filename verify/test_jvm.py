"""Unit tests for verify/lib/jvm_build.py, verify/symb_jvm.py and verify/ref_jvm.py (no JDK needed)."""

import unittest

import ref_jvm
import symb_jvm
from lib import jvm_build

MAPPING = """# compiler: R8
# compiler_version: 9.5.34
# common_typos_disable
# {"id":"com.android.tools.r8.mapping","version":"2.2"}
# pg_map_id: 7c3d9e2
# pg_map_hash: SHA-256 7c3d9e2fa1b04e58
dev.rastro.ledger.Account -> a.a:
# {"id":"sourceFile","fileName":"Account.java"}
    1:4:void withdraw(dev.rastro.ledger.Money):39:42 -> a
dev.rastro.ledger.Driver -> dev.rastro.ledger.Driver:
    1:1:void main(java.lang.String[]):64:64 -> main
"""

RETRACE_OUTPUT = """dev.rastro.ledger.LedgerException: insufficient funds in account 2: balance 1000, requested 5000
\tat dev.rastro.ledger.Account.withdraw(Account.java:40)
\tat dev.rastro.ledger.Ledger.transfer(Ledger.java:31)
\tat dev.rastro.ledger.Driver.run(Driver.java:93)
\tat dev.rastro.ledger.Driver.main(Driver.java:64)
java.lang.IllegalStateException: ledger is locked
\tat dev.rastro.ledger.Ledger.ensureUnlocked(Ledger.java:88)
\t<OR> at dev.rastro.ledger.Ledger.adjust(Ledger.java:50)
\t<OR> at dev.rastro.ledger.Ledger.lock(Ledger.java:24)
\tat dev.rastro.ledger.Driver.main(Unknown Source)
\t... 2 more
"""


def truth_frame(module, function, source, line):
    return {"module": module, "function": function, "source": source, "line": line}


def resolved_frame(raw_index, module, name, source, line):
    return {"raw_index": raw_index, "lang": "java", "resolved": True, "resolve_failure": None, "in_app": True,
            "mangled_name": "a", "resolved_name": name, "source": source, "line": line, "column": None,
            "module": module, "context_line": None, "synthetic": False}


def entry(truth, obfuscated):
    return {"app": "ledger", "version": "v1", "variant": "r8", "case": "insufficient-funds", "truth": truth,
            "obfuscated": obfuscated, "obfuscated_type": "a.b", "obfuscated_message": "insufficient funds"}


def obf(module, function, lineno, filename="r8-map-id-7c3d9e2"):
    return {"file": "build/jvm/ledger/v1/obf.jar", "module": module, "function": function, "filename": filename,
            "lineno": lineno}


# Outermost to innermost: Driver.main -> Ledger.transfer (inlined into a.a.b) -> Account.withdraw.
TRUTH = [
    truth_frame("dev.rastro.ledger.Driver", "main", "Driver.java", 64),
    truth_frame("dev.rastro.ledger.Ledger", "transfer", "Ledger.java", 31),
    truth_frame("dev.rastro.ledger.Account", "withdraw", "Account.java", 40),
]
OBFUSCATED = [obf("dev.rastro.ledger.Driver", "main", 1), obf("a.a", "b", 3)]
# Raw frame 1 expands to two inline frames with the same raw_index.
RESOLVED = [
    resolved_frame(0, "dev.rastro.ledger.Driver", "main", "Driver.java", 64),
    resolved_frame(1, "dev.rastro.ledger.Ledger", "transfer", "Ledger.java", 31),
    resolved_frame(1, "dev.rastro.ledger.Account", "withdraw", "Account.java", 40),
]


class MapIdTest(unittest.TestCase):
    def test_reads_pg_map_id_from_header(self):
        self.assertEqual(jvm_build.read_map_id(MAPPING), "7c3d9e2")

    def test_missing_header_is_none(self):
        self.assertIsNone(jvm_build.read_map_id("# compiler: R8\na.B -> a.a:\n"))

    def test_ignores_map_id_after_first_class_line(self):
        self.assertIsNone(jvm_build.read_map_id("a.B -> a.a:\n# pg_map_id: 1234\n"))

    def test_obfuscated_classes(self):
        self.assertEqual(jvm_build.obfuscated_classes(MAPPING), {"a.a", "dev.rastro.ledger.Driver"})


class EventTest(unittest.TestCase):
    def test_half_of_the_events_carry_map_id(self):
        flags = [jvm_build.with_map_id(i) for i in range(6)]
        self.assertEqual(flags.count(True), 3)

    def test_java_frame_with_map_id_keeps_the_file_name(self):
        frame = jvm_build.java_frame({"module": "a.a", "function": "b", "source": "SourceFile", "line": 3},
                                     "7c3d9e2", True)
        self.assertEqual(frame, {"platform": "java", "module": "a.a", "function": "b", "filename": "SourceFile",
                                 "map_id": "7c3d9e2", "lineno": 3, "in_app": True})

    def test_java_frame_without_map_id_uses_r8_file_name(self):
        frame = jvm_build.java_frame({"module": "a.a", "function": "b", "source": "SourceFile", "line": 3},
                                     "7c3d9e2", False)
        self.assertNotIn("map_id", frame)
        self.assertEqual(frame["filename"], "r8-map-id-7c3d9e2")

    def test_app_frames_are_outermost_first(self):
        frames = [{"module": "a.a"}, {"module": "java.util.HashMap"}, {"module": "dev.rastro.ledger.Driver"}]
        kept = jvm_build.app_frames(frames, lambda m: m in {"a.a", "dev.rastro.ledger.Driver"})
        self.assertEqual([f["module"] for f in kept], ["dev.rastro.ledger.Driver", "a.a"])

    def test_truth_class_filter(self):
        self.assertTrue(jvm_build.is_app_class("dev.rastro.ledger.Journal$Cursor"))
        self.assertFalse(jvm_build.is_app_class("java.util.ArrayList"))
        self.assertFalse(jvm_build.is_app_class(None))


class AlignTest(unittest.TestCase):
    def test_two_stacks(self):
        self.assertEqual(symb_jvm.align(3, 2), [(0, None), (1, 0), (2, 1)])

    def test_three_stacks(self):
        self.assertEqual(symb_jvm.align(1, 3, 2), [(None, 0, None), (None, 1, 0), (0, 2, 1)])

    def test_empty(self):
        self.assertEqual(symb_jvm.align(0, 0), [])

    def test_inline_expansion_counts_every_frame(self):
        records = symb_jvm.frame_records(entry(TRUTH, OBFUSCATED), "u1", RESOLVED)
        self.assertEqual(len(records), 3)
        self.assertTrue(all(r["ok"] for r in records))
        self.assertEqual([r["frame"] for r in records], [0, 1, 2])
        # Both inline frames point at the same obfuscated frame.
        self.assertEqual(records[1]["minified"], records[2]["minified"])
        self.assertEqual(records[2]["minified"]["lineno"], 3)
        self.assertIsNone(records[2]["minified"]["colno"])

    def test_missing_inline_frame_is_a_failure(self):
        records = symb_jvm.frame_records(entry(TRUTH, OBFUSCATED), "u1", [RESOLVED[0], RESOLVED[2]])
        self.assertEqual([r["ok"] for r in records], [False, False, True])
        self.assertIsNone(records[0]["rastro"])
        self.assertIsNone(records[0]["frame"])

    def test_dead_event_fails_every_truth_frame(self):
        records = symb_jvm.frame_records(entry(TRUTH, OBFUSCATED), "u1", None)
        self.assertEqual([r["ok"] for r in records], [False, False, False])

    def test_wrong_line_is_a_failure(self):
        wrong = RESOLVED[:2] + [resolved_frame(1, "dev.rastro.ledger.Account", "withdraw", "Account.java", 41)]
        records = symb_jvm.frame_records(entry(TRUTH, OBFUSCATED), "u1", wrong)
        self.assertEqual([r["ok"] for r in records], [True, True, False])

    def test_accuracy_and_line(self):
        self.assertEqual(symb_jvm.accuracy(2, 3), 2 / 3)
        self.assertEqual(symb_jvm.accuracy(0, 0), 0.0)
        self.assertEqual(symb_jvm.summary_line(3, 2), "SYMB-JVM total=3 ok=2 exactitud=0.6667")
        self.assertEqual(symb_jvm.summary_line(20, 19), "SYMB-JVM total=20 ok=19 exactitud=0.9500")


class RetraceParseTest(unittest.TestCase):
    def test_stacks_and_frames(self):
        stacks = ref_jvm.parse_retrace(RETRACE_OUTPUT)
        self.assertEqual(len(stacks), 2)
        self.assertTrue(stacks[0]["header"].startswith("dev.rastro.ledger.LedgerException:"))
        self.assertEqual(stacks[0]["frames"][0], {"module": "dev.rastro.ledger.Account", "function": "withdraw",
                                                  "source": "Account.java", "line": 40, "alternatives": 0})
        self.assertEqual(len(stacks[0]["frames"]), 4)

    def test_alternatives_keep_the_first(self):
        frames = ref_jvm.parse_retrace(RETRACE_OUTPUT)[1]["frames"]
        self.assertEqual([f["function"] for f in frames], ["ensureUnlocked", "main"])
        self.assertEqual(frames[0]["alternatives"], 2)
        self.assertEqual(frames[1]["alternatives"], 0)

    def test_unknown_source(self):
        frame = ref_jvm.parse_retrace(RETRACE_OUTPUT)[1]["frames"][1]
        self.assertIsNone(frame["source"])
        self.assertIsNone(frame["line"])

    def test_numbered_alternative(self):
        text = "a.b: x\n    at a.c.d(C.java:1)\n    <OR> #1: at a.c.e(C.java:2)\n"
        frames = ref_jvm.parse_retrace(text)[0]["frames"]
        self.assertEqual(len(frames), 1)
        self.assertEqual(frames[0]["alternatives"], 1)

    def test_stack_text(self):
        text = ref_jvm.stack_text(entry(TRUTH, OBFUSCATED))
        self.assertEqual(text, "a.b: insufficient funds\n"
                               "\tat a.a.b(r8-map-id-7c3d9e2:3)\n"
                               "\tat dev.rastro.ledger.Driver.main(r8-map-id-7c3d9e2:1)\n")
        # The written stack parses back into one stack with the same frames.
        parsed = ref_jvm.parse_retrace(text)
        self.assertEqual([f["module"] for f in parsed[0]["frames"]], ["a.a", "dev.rastro.ledger.Driver"])


class RefClassifyTest(unittest.TestCase):
    def test_classify(self):
        t = TRUTH[2]
        other = dict(t, line=99)
        self.assertEqual(ref_jvm.classify(t, t, t), "iguales")
        self.assertEqual(ref_jvm.classify(t, other, t), "distintos")
        self.assertEqual(ref_jvm.classify(t, t, other), "sin_explicar")
        self.assertEqual(ref_jvm.classify(t, None, t), "distintos")
        self.assertEqual(ref_jvm.classify(None, t, None), "distintos")
        self.assertEqual(ref_jvm.classify(t, other, None), "sin_explicar")

    def test_tally_and_line(self):
        counts = ref_jvm.tally(["iguales", "distintos", "sin_explicar", "iguales"])
        self.assertEqual(counts, (4, 2, 2, 1))
        self.assertEqual(ref_jvm.summary_line(*counts), "REF-JVM total=4 iguales=2 distintos=2 sin_explicar=1")

    def test_event_rows_align_retrace_and_rastro(self):
        retraced = ref_jvm.parse_retrace(RETRACE_OUTPUT)[0]["frames"]
        rows = ref_jvm.event_rows("u1", entry(TRUTH, OBFUSCATED), retraced, RESOLVED)
        # Retrace keeps Driver.run, which the truth and rastro do not have: from there outwards
        # retrace is shifted by one frame, and the outermost row has only retrace.
        self.assertEqual(len(rows), 4)
        self.assertEqual(rows[0]["frame"], None)
        self.assertEqual(rows[0]["retrace"]["function"], "main")
        classes = [ref_jvm.classify(r["truth"], r["retrace"], r["rastro"]) for r in rows]
        self.assertEqual(classes, ["distintos", "distintos", "iguales", "iguales"])

    def test_rows_without_retrace_or_rastro_are_skipped(self):
        rows = ref_jvm.event_rows("u1", entry(TRUTH, OBFUSCATED), [], [])
        self.assertEqual(rows, [])


if __name__ == "__main__":
    unittest.main()
