"""Unit tests for verify/lib/js_build.py (no Node needed)."""

import unittest
import uuid

from lib import js_build


def captured_frame(file, line, column, function, function_name=None):
    return {"file": file, "line": line, "column": column, "function": function, "function_name": function_name}


class NormalizeSourceTest(unittest.TestCase):
    def test_absolute_path(self):
        source = "/home/dev/rastro/fixtures/js/apps/shop/v1/src/cart.js"
        self.assertEqual(js_build.normalize_source(source, "shop", "v1"), "src/cart.js")

    def test_file_url(self):
        source = "file:///home/dev/rastro/fixtures/js/apps/notes/v2/src/store.js"
        self.assertEqual(js_build.normalize_source(source, "notes", "v2"), "src/store.js")

    def test_relative_with_parent_segments(self):
        source = "../../../../../fixtures/js/apps/shop/v2/src/orders.js"
        self.assertEqual(js_build.normalize_source(source, "shop", "v2"), "src/orders.js")

    def test_last_occurrence_wins(self):
        source = "/srv/shop/v1/checkout/fixtures/js/apps/shop/v1/src/util.js"
        self.assertEqual(js_build.normalize_source(source, "shop", "v1"), "src/util.js")

    def test_without_marker_strips_leading_dot_slash(self):
        self.assertEqual(js_build.normalize_source("./src/cart.js", "shop", "v1"), "src/cart.js")
        self.assertEqual(js_build.normalize_source("src/cart.js", "shop", "v1"), "src/cart.js")

    def test_other_version_is_not_stripped(self):
        source = "/repo/fixtures/js/apps/shop/v2/src/cart.js"
        self.assertEqual(js_build.normalize_source(source, "shop", "v1"), source)


class EventTest(unittest.TestCase):
    def test_event_from_minified_frame(self):
        captured = {"type": "NotFoundError", "message": "product SKU-91 not found", "frames": []}
        frame = captured_frame("/repo/build/js/shop/v1/esbuild/bundle.js", 1, 2817, "Ge.find", "find")
        event = js_build.make_event("shop", "v1", "esbuild", "catalog-find-missing", 1, captured, [frame])

        self.assertEqual(event["event"], "$exception")
        self.assertEqual(event["uuid"], js_build.event_uuid("shop", "v1", "esbuild", "catalog-find-missing", 1))
        exceptions = event["properties"]["$exception_list"]
        self.assertEqual(len(exceptions), 1)
        self.assertEqual(exceptions[0]["type"], "NotFoundError")
        self.assertEqual(exceptions[0]["value"], "product SKU-91 not found")
        self.assertEqual(exceptions[0]["stacktrace"]["type"], "raw")
        self.assertEqual(exceptions[0]["stacktrace"]["frames"], [{
            "platform": "web:javascript",
            "filename": "app:///shop/v1/esbuild/bundle.js",
            "function": "Ge.find",
            "lineno": 1,
            "colno": 2817,
            "chunk_id": "shop-v1-esbuild",
            "in_app": True,
        }])

    def test_truth_and_minified_frames(self):
        original = captured_frame("/repo/fixtures/js/apps/notes/v2/src/store.js", 30, 13, "NoteStore.get", "get")
        self.assertEqual(js_build.truth_frame(original, "notes", "v2"), {
            "source": "src/store.js", "line": 30, "column": 13, "function": "get", "display": "NoteStore.get",
        })
        minified = captured_frame("/repo/build/js/notes/v2/terser/bundle.js", 1, 400, "r.get", "get")
        self.assertEqual(js_build.minified_frame(minified, "/repo"), {
            "file": "build/js/notes/v2/terser/bundle.js", "lineno": 1, "colno": 400, "function": "r.get",
        })


class UuidTest(unittest.TestCase):
    def test_deterministic_uuid5(self):
        first = js_build.event_uuid("notes", "v2", "terser", "tags-rename", 3)
        self.assertEqual(first, js_build.event_uuid("notes", "v2", "terser", "tags-rename", 3))
        self.assertEqual(uuid.UUID(first).version, 5)

    def test_each_coordinate_changes_the_uuid(self):
        base = ("shop", "v1", "esbuild", "orders-lookup", 1)
        variants = [
            ("notes", "v1", "esbuild", "orders-lookup", 1),
            ("shop", "v2", "esbuild", "orders-lookup", 1),
            ("shop", "v1", "terser", "orders-lookup", 1),
            ("shop", "v1", "esbuild", "shipping-track", 1),
            ("shop", "v1", "esbuild", "orders-lookup", 2),
        ]
        uuids = {js_build.event_uuid(*base)} | {js_build.event_uuid(*v) for v in variants}
        self.assertEqual(len(uuids), len(variants) + 1)


class AppFramesTest(unittest.TestCase):
    def test_filters_and_orders_outer_to_inner(self):
        src = "/repo/fixtures/js/apps/shop/v1/src"
        v8_stack = [  # innermost first, as V8 gives it
            captured_frame(f"{src}/catalog.js", 15, 13, "Catalog.find", "find"),
            captured_frame(f"{src}/cart.js", 17, 34, "Cart.add", "add"),
            captured_frame(None, None, None, "Array.map", "map"),
            captured_frame(f"{src}/index.js", 59, 42, "Object.run", "run"),
            captured_frame("/repo/verify/js/capture.mjs", 110, 42, "<anonymous>"),
            captured_frame("node:internal/modules/run_main", 1, 1, "runEntryPoint", "runEntryPoint"),
        ]
        frames = js_build.app_frames(v8_stack, js_build.under_dir(src))
        self.assertEqual([f["function"] for f in frames], ["Object.run", "Cart.add", "Catalog.find"])

    def test_minified_keeps_only_the_bundle(self):
        bundle = "/repo/build/js/shop/v1/terser/bundle.js"
        v8_stack = [
            captured_frame(bundle, 1, 900, "t.find"),
            captured_frame("/repo/build/js/shop/v1/terser/unminified.js", 3, 1, "x"),
            captured_frame("file://" + bundle, 1, 120, "Object.run"),
            captured_frame("/repo/verify/js/capture.mjs", 110, 42, "<anonymous>"),
        ]
        frames = js_build.app_frames(v8_stack, js_build.is_file(bundle))
        self.assertEqual([(f["function"], f["column"]) for f in frames], [("Object.run", 120), ("t.find", 900)])


if __name__ == "__main__":
    unittest.main()
