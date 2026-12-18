// Runs one case of a JavaScript sample app and prints the V8 structured stack of the error it
// throws (contract §9, JavaScript truth).
//
//   node capture.mjs <module> <case-id> <param>
//     -> {"type","message","frames":[{"file","line","column","function","function_name"}]}
//   node capture.mjs --list <module>
//     -> {"cases":[{"id","bug"}],"twins":[[bug, bug], ...]}
//
// <module> is either the app's original `src/index.js` or a bundle built from it; both export
// `cases` (and optionally `twins`). Frames go from the innermost to the outermost, as V8 gives
// them. `line` and `column` are 1-based; columns count UTF-16 code units. `function` is the name
// as V8 prints it in `error.stack` (what an SDK parsing the stack sends); `function_name` is the
// bare `getFunctionName()`. Exit codes: 0 ok, 1 the case did not throw, 2 usage or load error.

import { createRequire } from "node:module";
import path from "node:path";
import process from "node:process";

const require = createRequire(import.meta.url);

// Mirrors how V8 formats a call site in `error.stack` (method calls, constructors, async).
function displayName(site) {
  const functionName = site.getFunctionName();
  let name;
  if (site.isConstructor()) {
    name = `new ${functionName || "<anonymous>"}`;
  } else if (site.isToplevel()) {
    name = functionName || "<anonymous>";
  } else {
    const typeName = site.getTypeName();
    const methodName = site.getMethodName();
    if (functionName) {
      name = typeName && !functionName.startsWith(typeName) ? `${typeName}.${functionName}` : functionName;
      if (methodName && !functionName.endsWith(methodName)) {
        name += ` [as ${methodName}]`;
      }
    } else {
      name = `${typeName || "<anonymous>"}.${methodName || "<anonymous>"}`;
    }
  }
  return site.isAsync() ? `async ${name}` : name;
}

function toFrame(site) {
  return {
    file: site.getFileName() ?? site.getScriptNameOrSourceURL() ?? null,
    line: site.getLineNumber(),
    column: site.getColumnNumber(),
    function: displayName(site),
    function_name: site.getFunctionName() || null,
  };
}

// Calls `run` and returns the thrown error as {type, message, frames}, or null if it returned.
// The previous `prepareStackTrace` and `stackTraceLimit` are restored in every case.
function capture(run) {
  const previousPrepare = Error.prepareStackTrace;
  const previousLimit = Error.stackTraceLimit;
  Error.stackTraceLimit = Infinity;
  Error.prepareStackTrace = (_error, sites) => sites.map(toFrame);
  try {
    run();
    return null;
  } catch (error) {
    // Reading `stack` here formats it with our prepareStackTrace, before it is restored.
    const frames = error instanceof Error && Array.isArray(error.stack) ? error.stack : [];
    return {
      type: error instanceof Error ? error.name : typeof error,
      message: error instanceof Error ? error.message : String(error),
      frames,
    };
  } finally {
    Error.prepareStackTrace = previousPrepare;
    Error.stackTraceLimit = previousLimit;
  }
}

function loadApp(modulePath) {
  const app = require(path.resolve(process.cwd(), modulePath));
  if (!app || !Array.isArray(app.cases)) {
    throw new Error(`${modulePath} does not export a \`cases\` list`);
  }
  return app;
}

function parseParam(raw) {
  return /^-?\d+$/.test(raw) ? Number(raw) : raw;
}

function usage(message) {
  process.stderr.write(`capture: ${message}\n`);
  process.stderr.write("usage: capture.mjs <module> <case-id> <param> | capture.mjs --list <module>\n");
  process.exit(2);
}

function main(argv) {
  if (argv[0] === "--list") {
    if (argv.length !== 2) usage("--list takes one module");
    const app = loadApp(argv[1]);
    const cases = app.cases.map(({ id, bug }) => ({ id, bug }));
    return { cases, twins: app.twins ?? [] };
  }
  if (argv.length !== 3) usage("expected <module> <case-id> <param>");
  const [modulePath, caseId, rawParam] = argv;
  const app = loadApp(modulePath);
  const found = app.cases.find((c) => c.id === caseId);
  if (!found) usage(`no case ${caseId} in ${modulePath}`);
  const param = parseParam(rawParam);
  const result = capture(() => found.run(param));
  if (result === null) {
    process.stderr.write(`capture: case ${caseId} with param ${rawParam} did not throw\n`);
    process.exit(1);
  }
  return result;
}

let output;
try {
  output = main(process.argv.slice(2));
} catch (error) {
  process.stderr.write(`capture: ${error && error.stack ? error.stack : error}\n`);
  process.exit(2);
}
process.stdout.write(`${JSON.stringify(output)}\n`);
