"""Unit tests for verify/symb_js.py and verify/ref_js.py (no Node needed)."""

import unittest

import ref_js
import symb_js


def entry(truth, minified):
    return {"app": "shop", "version": "v1", "minifier": "esbuild", "case": "cart-add", "truth": truth,
            "minified": minified}


def truth_frame(line, function):
    return {"source": "src/cart.js", "line": line, "column": 3, "function": function, "display": function}


def minified_frame(colno, function):
    return {"file": "build/js/shop/v1/esbuild/bundle.js", "lineno": 1, "colno": colno, "function": function}


def resolved_frame(raw_index, line, name, source="../../fixtures/js/apps/shop/v1/src/cart.js"):
    return {"raw_index": raw_index, "lang": "javascript", "resolved": True, "resolve_failure": None,
            "in_app": True, "mangled_name": "x", "resolved_name": name, "source": source, "line": line,
            "column": 3, "module": None, "context_line": None, "synthetic": False}


class AlignTest(unittest.TestCase):
    def test_same_length(self):
        self.assertEqual(symb_js.align(3, 3), [(0, 0), (1, 1), (2, 2)])

    def test_truth_longer_leaves_outer_truth_unaligned(self):
        self.assertEqual(symb_js.align(4, 2), [(0, None), (1, None), (2, 0), (3, 1)])

    def test_minified_longer_leaves_outer_minified_unaligned(self):
        self.assertEqual(symb_js.align(1, 3), [(None, 0), (None, 1), (0, 2)])

    def test_empty(self):
        self.assertEqual(symb_js.align(0, 0), [])


class FrameRecordsTest(unittest.TestCase):
    def test_unaligned_frames_count_as_failures(self):
        # The minifier inlined `outer`: three original frames, two minified ones.
        e = entry([truth_frame(10, "outer"), truth_frame(20, "middle"), truth_frame(30, "inner")],
                  [minified_frame(100, "a"), minified_frame(200, "b")])
        resolved = [resolved_frame(0, 20, "middle"), resolved_frame(1, 30, "inner")]
        records = symb_js.frame_records(e, "u1", resolved, "build/symbols/js/shop-v1-esbuild.map")

        self.assertEqual([r["frame"] for r in records], [None, 0, 1])
        self.assertEqual([r["ok"] for r in records], [False, True, True])
        self.assertIsNone(records[0]["rastro"])
        self.assertIsNone(records[0]["minified"])
        self.assertEqual(records[2]["rastro"], {"source": "src/cart.js", "line": 30, "column": 3, "function": "inner"})
        self.assertEqual(records[2]["minified"], {"file": "build/js/shop/v1/esbuild/bundle.js", "lineno": 1,
                                                  "colno": 200})

    def test_compares_every_field(self):
        t = {"source": "src/cart.js", "line": 3, "column": 5, "function": "add"}
        self.assertTrue(symb_js.same(t, dict(t)))
        for key, value in (("source", "src/util.js"), ("line", 4), ("column", 6), ("function", "remove")):
            self.assertFalse(symb_js.same(t, dict(t, **{key: value})), key)
        self.assertFalse(symb_js.same(t, None))
        self.assertFalse(symb_js.same(None, None))

    def test_wrong_function_name_fails(self):
        e = entry([truth_frame(30, "inner")], [minified_frame(200, "b")])
        records = symb_js.frame_records(e, "u1", [resolved_frame(0, 30, "b")], "m.map")
        self.assertFalse(records[0]["ok"])

    def test_dead_event_has_no_rastro_frame(self):
        e = entry([truth_frame(30, "inner")], [minified_frame(200, "b")])
        records = symb_js.frame_records(e, "u1", None, "m.map")
        self.assertIsNone(records[0]["frame"])
        self.assertFalse(records[0]["ok"])

    def test_public_record_keeps_map_file_only_for_edges(self):
        e = entry([truth_frame(30, "inner")], [minified_frame(200, "inner")])
        record = symb_js.frame_records(e, "u1", [resolved_frame(0, 30, "inner")], "m.map")[0]
        self.assertNotIn("map_file", symb_js.public(record, False))
        self.assertEqual(symb_js.public(record, True)["map_file"], "m.map")
        self.assertNotIn("ok", symb_js.public(record, True))


class AccuracyTest(unittest.TestCase):
    def test_four_decimals(self):
        self.assertEqual(symb_js.summary_line(3, 2), "SYMB-JS total=3 ok=2 exactitud=0.6667")
        self.assertEqual(symb_js.summary_line(10, 9), "SYMB-JS total=10 ok=9 exactitud=0.9000")
        self.assertEqual(symb_js.summary_line(0, 0), "SYMB-JS total=0 ok=0 exactitud=0.0000")

    def test_edges_line_and_verdict(self):
        self.assertEqual(symb_js.edges_line(1, 0), "SYMB-JS-BORDES indexados_ok=1 utf16_ok=0")
        self.assertEqual(symb_js.edge_verdict([]), 0)
        self.assertEqual(symb_js.edge_verdict([{"ok": True}, {"ok": True}]), 1)
        self.assertEqual(symb_js.edge_verdict([{"ok": True}, {"ok": False}]), 0)


class IndexedMapTest(unittest.TestCase):
    MAP_A = {"version": 3, "sources": ["a.js"], "names": [], "mappings": "AAAA"}
    MAP_B = {"version": 3, "sources": ["b.js"], "names": [], "mappings": "AAAA;AACA"}

    def test_offsets_follow_each_chunk(self):
        code, index_map = symb_js.build_indexed(
            [("a1\na2", self.MAP_A), ("b1\r\nb2 b3", self.MAP_B)], ["g0", "g1", "g2"], file="bundle.js")

        self.assertEqual(code, "g0\na1\na2\ng1\nb1\r\nb2 b3\ng2\n")
        self.assertEqual(index_map["version"], 3)
        self.assertEqual(index_map["file"], "bundle.js")
        self.assertNotIn("mappings", index_map)
        sections = index_map["sections"]
        self.assertEqual([s["offset"] for s in sections], [{"line": 1, "column": 0}, {"line": 4, "column": 0}])
        self.assertEqual([s["map"] for s in sections], [self.MAP_A, self.MAP_B])
        lines = symb_js.split_lines(code)
        self.assertEqual(lines[1], "a1")
        self.assertEqual(lines[4], "b1")

    def test_glue_must_match_chunks(self):
        with self.assertRaises(ValueError):
            symb_js.build_indexed([("a", self.MAP_A)], ["g0"])
        with self.assertRaises(ValueError):
            symb_js.build_indexed([("a", self.MAP_A)], ["g0\nx", "g1"])

    def test_strip_bundle(self):
        text = "x=1;\ny=2;\n//# sourceMappingURL=bundle.js.map\n"
        self.assertEqual(symb_js.strip_bundle(text), "x=1;\ny=2;")
        self.assertEqual(symb_js.strip_bundle("a\r\nb\n\n"), "a\r\nb")
        self.assertEqual(symb_js.strip_bundle("//# sourceMappingURL=x.map"), "")

    def test_edge_glue_lines(self):
        glue = symb_js.edge_glue(["a", "b"])
        self.assertEqual(len(glue), 3)
        for line in glue:
            self.assertEqual(len(symb_js.split_lines(line)), 1)
        self.assertIn('"a/"', glue[2])
        self.assertIn('"b/"', glue[2])


class AstralTest(unittest.TestCase):
    def test_astral_before_column(self):
        self.assertTrue(symb_js.has_astral_before("a\U0001F525b", 4))
        self.assertTrue(symb_js.has_astral_before("\U0001F525x", 3))

    def test_astral_at_or_after_column(self):
        self.assertFalse(symb_js.has_astral_before("ab\U0001F525", 3))
        self.assertFalse(symb_js.has_astral_before("ab\U0001F525", 2))

    def test_bmp_only(self):
        self.assertFalse(symb_js.has_astral_before("añé€x", 5))


class RefClassifyTest(unittest.TestCase):
    POS = {"source": "src/a.js", "line": 3, "column": 5}

    def test_equal(self):
        self.assertEqual(ref_js.classify(self.POS, dict(self.POS), dict(self.POS)), "iguales")

    def test_explained_difference(self):
        self.assertEqual(ref_js.classify(self.POS, dict(self.POS, column=4), dict(self.POS)), "distintos")

    def test_unexplained_difference(self):
        self.assertEqual(ref_js.classify(dict(self.POS, column=9), dict(self.POS, column=4), dict(self.POS)),
                         "sin_explicar")
        self.assertEqual(ref_js.classify(None, dict(self.POS, column=4), dict(self.POS)), "sin_explicar")

    def test_tally_and_line(self):
        counts = ref_js.tally(["iguales", "distintos", "sin_explicar", "iguales"])
        self.assertEqual(counts, (4, 2, 2, 1))
        self.assertEqual(ref_js.summary_line(*counts), "REF-JS total=4 iguales=2 distintos=2 sin_explicar=1")

    def test_query_and_view(self):
        record = {"map_file": "build/symbols/js/shop-v1-esbuild.map",
                  "minified": {"file": "b.js", "lineno": 1, "colno": 120}}
        self.assertEqual(ref_js.mozilla_query(record),
                         {"map_file": "build/symbols/js/shop-v1-esbuild.map", "line": 1, "column": 119})
        answer = {"source": "../../../fixtures/js/apps/shop/v1/src/cart.js", "line": 7, "column": 4, "name": None}
        self.assertEqual(ref_js.mozilla_view(answer, "shop", "v1"), {"source": "src/cart.js", "line": 7, "column": 4})

    def test_unique_positions(self):
        base = {"uuid": "u", "frame": 0, "minified": {}, "rastro": {}}
        rows = ref_js.unique_positions([base, dict(base), dict(base, frame=None), dict(base, frame=1)])
        self.assertEqual([r["frame"] for r in rows], [0, 1])


if __name__ == "__main__":
    unittest.main()
