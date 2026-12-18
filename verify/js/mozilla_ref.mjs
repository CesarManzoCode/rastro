// Looks up minified positions with Mozilla's `source-map` 0.8.0 (the reference for REF-JS,
// contract §9).
//
//   node mozilla_ref.mjs <queries.json>
//     queries: [{"map_file", "line", "column"}]  line 1-based, column 0-based (UTF-16 units)
//     -> [{"source", "line", "column", "name"}]   same order; column converted to 1-based
//
// `map_file` is relative to the repository root. `SourceMapConsumer` returns an
// `IndexedSourceMapConsumer` for maps with `sections`. Positions without a mapping give nulls.
// Exit codes: 0 ok, 2 usage or load error.

import { createRequire } from "node:module";
import { readFileSync } from "node:fs";
import path from "node:path";
import process from "node:process";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..", "..");
const require = createRequire(path.join(root, "fixtures", "js", "package.json"));
const { SourceMapConsumer } = require("source-map");

async function main(argv) {
  if (argv.length !== 1) {
    process.stderr.write("usage: mozilla_ref.mjs <queries.json>\n");
    process.exit(2);
  }
  const queries = JSON.parse(readFileSync(argv[0], "utf8"));
  const consumers = new Map();
  const results = [];
  try {
    for (const query of queries) {
      let consumer = consumers.get(query.map_file);
      if (!consumer) {
        const raw = JSON.parse(readFileSync(path.resolve(root, query.map_file), "utf8"));
        consumer = await new SourceMapConsumer(raw);
        consumers.set(query.map_file, consumer);
      }
      const found = consumer.originalPositionFor({ line: query.line, column: query.column });
      results.push({
        source: found.source ?? null,
        line: found.line ?? null,
        column: typeof found.column === "number" ? found.column + 1 : null,
        name: found.name ?? null,
      });
    }
  } finally {
    for (const consumer of consumers.values()) consumer.destroy();
  }
  return results;
}

try {
  const results = await main(process.argv.slice(2));
  process.stdout.write(`${JSON.stringify(results)}\n`);
} catch (error) {
  process.stderr.write(`mozilla_ref: ${error && error.stack ? error.stack : error}\n`);
  process.exit(2);
}
