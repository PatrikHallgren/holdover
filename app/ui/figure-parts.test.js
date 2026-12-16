// Imports figureParts, figureShown, figureSign directly from js/format.js.
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { figureParts, figureShown, figureSign } from "./js/format.js";

const here = path.dirname(fileURLToPath(import.meta.url));
const app = fs.readFileSync(path.join(here, "app.js"), "utf8");
const formatSrc = fs.readFileSync(path.join(here, "js/format.js"), "utf8");

test("hold figures keep every digit at 10 and above", () => {
  assert.deepEqual(figureParts({ primary: "17" }), { sign: "", num: "17", unit: "" });
  assert.deepEqual(figureParts({ primary: "54" }), { sign: "", num: "54", unit: "" });
  assert.deepEqual(figureParts({ primary: "12.35 MOA" }), { sign: "", num: "12.35", unit: "MOA" });
  assert.deepEqual(figureParts({ primary: "10.2 mrad" }), { sign: "", num: "10.2", unit: "mrad" });
  assert.deepEqual(figureParts({ primary: "18.6138 MOA" }), { sign: "", num: "18.6138", unit: "MOA" });
  assert.deepEqual(figureParts({ primary: "54 clicks" }), { sign: "", num: "54", unit: "clicks" });
});

test("negative holds keep the digits and the sign", () => {
  assert.deepEqual(figureParts({ primary: "-17.5 mrad" }), { sign: "-", num: "17.5", unit: "mrad" });
  assert.deepEqual(figureParts({ primary: "−8.25 mrad" }), { sign: "−", num: "8.25", unit: "mrad" });
  assert.deepEqual(figureParts({ primary: "-54" }), { sign: "-", num: "54", unit: "" });
  assert.deepEqual(figureParts({ primary: "+12.35 MOA" }), { sign: "+", num: "12.35", unit: "MOA" });
});

test("the big figure rounds and keeps a click count whole", () => {
  assert.equal(figureShown({ primary: "17" }).num, "17");
  assert.equal(figureShown({ primary: "54" }).num, "54");
  assert.equal(figureShown({ primary: "54 clicks" }).num, "54");
  assert.equal(figureShown({ primary: "12.35 MOA" }).num, "12.35");
  assert.equal(figureShown({ primary: "10.2 mrad" }).num, "10.20");
  assert.equal(figureShown({ primary: "18.6138 MOA" }).num, "18.61");
  assert.equal(figureShown({ primary: "12.36 cm/100 m" }).num, "12.4");
  assert.equal(figureShown({ primary: "-17.5 mrad" }).num, "17.50");
  assert.equal(figureParts({ primary: "-54" }).sign, "-");
});

test("a directed hold does not repeat the sign on the big figure", () => {
  assert.equal(figureSign({ primary: "-1", direction: "LEFT" }), "");
  assert.equal(figureSign({ primary: "−1", direction: "LEFT" }), "");
  assert.equal(figureSign({ primary: "-54", direction: "DOWN" }), "");
  assert.equal(figureSign({ primary: "-1" }), "-");
  assert.equal(figureSign({ primary: "−8.25 mrad" }), "−");
  assert.equal(figureSign({ primary: "+12.35 MOA" }), "");
});

test("a missing hold stays a dash and is not parsed as a number", () => {
  assert.deepEqual(figureParts(null), { sign: "", num: "—", unit: "" });
  assert.deepEqual(figureParts({ primary: "no scope" }), { sign: "", num: "no scope", unit: "" });
});

function characterClasses(source) {
  const found = [];
  for (let i = 0; i < source.length; i += 1) {
    if (source[i] !== "[" || source[i + 1] === "[") continue;
    let j = i + 1;
    let body = "";
    while (j < source.length && source[j] !== "]" && source[j] !== "\n") {
      if (source[j] === "\\") {
        body += source[j] + (source[j + 1] || "");
        j += 2;
        continue;
      }
      body += source[j];
      j += 1;
    }
    if (source[j] === "]") found.push(body);
    i = j;
  }
  return found;
}

function hyphenIsRange(body) {
  // An unescaped hyphen is literal at either end of a class. Between "+" and
  // "−" it is a range that includes the digits. An escaped "\-" is literal.
  const tokens = [];
  for (let i = 0; i < body.length; i += 1) {
    if (body[i] === "\\") {
      if (body[i + 1] === "u" && /^[0-9a-fA-F]{4}/.test(body.slice(i + 2, i + 6))) {
        const code = Number.parseInt(body.slice(i + 2, i + 6), 16);
        tokens.push(code === 0x2212 ? "minus" : "other");
        i += 5;
        continue;
      }
      tokens.push("other");
      i += 1;
      continue;
    }
    if (body[i] === "+") tokens.push("plus");
    else if (body[i] === "−") tokens.push("minus");
    else if (body[i] === "-") tokens.push("hyphen");
    else tokens.push("other");
  }
  const at = tokens.indexOf("hyphen");
  if (at <= 0 || at === tokens.length - 1) return false;
  return tokens.includes("plus") && tokens.includes("minus");
}

test("no other UI character class uses an unescaped +-− range", () => {
  const jsFiles = [
    ...fs.readdirSync(here).filter((name) => name.endsWith(".js")).map((name) => path.join(here, name)),
    ...fs.readdirSync(path.join(here, "js")).filter((name) => name.endsWith(".js")).map((name) => path.join(here, "js", name)),
  ];
  const bad = [];
  jsFiles.forEach((fullPath) => {
    const source = fs.readFileSync(fullPath, "utf8");
    const rel = path.relative(here, fullPath);
    characterClasses(source).forEach((body) => {
      if (hyphenIsRange(body)) bad.push(`${rel}: [${body}]`);
    });
  });
  assert.deepEqual(bad, []);
  assert.match(formatSrc, /\[\+\\-\\u2212\]/);
});

test("a selected target row uses aria-selected and the badge uses the text colour", () => {
  const css = fs.readFileSync(path.join(here, "app.css"), "utf8");
  assert.match(app, /data-target-list=.*aria-selected/);
  assert.match(app, /ho-badge warn/);
  assert.doesNotMatch(css, /\.ho-list \[aria-selected="true"\] \.ho-badge[^{]*\{[^}]*var\(--warning\)/);
  assert.match(css, /\.ho-list \[aria-selected="true"\] \.ho-badge[^{]*\{[^}]*color:\s*var\(--text\)/);
  assert.match(css, /\.ho-badge\.warn \{[^}]*color:\s*var\(--warning\)/);
});

function extractFunction(source, signature) {
  const start = source.indexOf(signature);
  assert.ok(start >= 0, `could not find ${signature}`);
  const open = source.indexOf("{", start);
  let depth = 0;
  for (let i = open; i < source.length; i += 1) {
    if (source[i] === "{") depth += 1;
    else if (source[i] === "}") {
      depth -= 1;
      if (depth === 0) return source.slice(start, i + 1);
    }
  }
  throw new Error(`unclosed function ${signature}`);
}

test("cycleChip parses dirty edited input and treats empty data-si as absent", async () => {
  const units = await import("./js/units.js");
  const fnSrc = extractFunction(app, "function cycleChip(chip)");
  let currentInput = null;
  const factory = new Function(
    "CYCLES", "parseLocal", "formatLocal", "shownUnit", "document", "showPreview",
    "moving", "page", "scheduleSolve", "scheduleReticle", "buildImpact", "paintTarget",
    "rememberCompareNumbers", "scheduleCompare", "rememberGroupFields", "scheduleGroup", "runPbr",
    `${fnSrc}; return cycleChip;`,
  );
  const noop = () => {};
  const cycleChip = factory(
    units.CYCLES,
    units.parseLocal,
    units.formatLocal,
    units.shownUnit,
    { getElementById: () => currentInput, querySelectorAll: () => [] },
    noop,
    {},
    "equipment",
    noop, noop, noop, noop, noop, noop, noop, noop, noop,
  );

  // Case 1: User typed 300 over initial 100 m (dirty = "1", stale data-si = "100").
  currentInput = {
    id: "range",
    value: "300",
    dataset: { dim: "length", unit: "m", si: "100", text: "100", dirty: "1" },
  };
  const chip = { dataset: { for: "range" }, textContent: "m" };
  cycleChip(chip);
  assert.equal(currentInput.dataset.unit, "yd");
  assert.ok(Math.abs(Number(currentInput.dataset.si) - 300) < 1e-6);
  assert.ok(Number(currentInput.value) > 320 && Number(currentInput.value) < 335, `expected ~328 yd, got ${currentInput.value}`);

  // Case 2: Initially empty input with data-si="" must NOT turn into 0 yd.
  currentInput = {
    id: "zero_offset",
    value: "",
    dataset: { dim: "length", unit: "m", si: "", text: "", dirty: "" },
  };
  const chip2 = { dataset: { for: "zero_offset" }, textContent: "m" };
  cycleChip(chip2);
  assert.equal(currentInput.dataset.unit, "yd");
  assert.equal(currentInput.value, "");
});

test("an older in-flight solve cannot clear a newer invalid-input state", async () => {
  const fnSrc = extractFunction(app, "async function runSolve()");
  let resolveFirst;
  const firstPromise = new Promise((res) => { resolveFirst = res; });
  let invalidNow = false;
  const inputs = {
    range: { id: "range", value: "300" },
  };
  const state = {
    page: "solve",
    solveSeq: 0,
    lastSolve: null,
    stale: false,
    solveError: "",
  };
  const factory = new Function(
    "state", "document", "fieldIsInvalid", "markInvalid", "staleSentence", "paintSolve",
    "solveBody", "t", "call", "rememberGood", "leadHold", "paintLeadFace",
    `let page = state.page, solveSeq = state.solveSeq, lastSolve = state.lastSolve, stale = state.stale, solveError = state.solveError;
     ${fnSrc};
     return {
       runSolve,
       snapshot: () => ({ solveSeq, lastSolve, stale, solveError }),
     };`,
  );
  const harness = factory(
    state,
    { getElementById: (id) => (id === "hold" ? {} : inputs[id] || null) },
    () => invalidNow,
    () => {},
    () => "invalid range",
    () => {},
    () => ({ profile_id: "p1" }),
    (k) => k,
    () => firstPromise,
    () => {},
    () => "",
    () => {},
  );

  // Start a valid solve that stays in flight.
  const firstRun = harness.runSolve();
  // User enters an invalid value before the first solve resolves.
  invalidNow = true;
  await harness.runSolve();
  assert.equal(harness.snapshot().stale, true);
  assert.equal(harness.snapshot().solveError, "invalid range");

  // Older valid solve now resolves; it must NOT clear stale or install an old result.
  resolveFirst({ elevation: { primary: "1.50 mrad" } });
  await firstRun;
  assert.equal(harness.snapshot().stale, true);
  assert.equal(harness.snapshot().solveError, "invalid range");
  assert.equal(harness.snapshot().lastSolve, null);
});

test("bundleConflictsOpen does not treat __proto__ as resolved", () => {
  const ownSrc = extractFunction(app, "function own(map, key)");
  const fnSrc = extractFunction(app, "function bundleConflictsOpen()");
  const factory = new Function(
    "bundlePreview", "bundleChoices",
    `${ownSrc}; ${fnSrc}; return bundleConflictsOpen;`,
  );
  const preview = { rows: [{ id: "__proto__", status: "conflict" }] };
  assert.equal(factory(preview, Object.create(null))(), true);
  assert.equal(factory(preview, {})(), true);
  const resolved = Object.create(null);
  resolved["__proto__"] = "keep-mine";
  assert.equal(factory(preview, resolved)(), false);
});

test("equipment and import mutations refresh library and clear derived caches", () => {
  for (const sig of [
    "async function saveEquipment()",
    "async function deleteEquipment()",
    "async function commitLibrary(policy)",
    "async function applyBundle()",
  ]) {
    const body = extractFunction(app, sig);
    assert.match(body, /refreshLibrary\(\)/, `${sig} must call refreshLibrary()`);
  }
});

test("AndroidManifest disables Auto Backup", () => {
  const manifest = fs.readFileSync(
    path.join(here, "../src-tauri/gen/android/app/src/main/AndroidManifest.xml"),
    "utf8",
  );
  assert.match(manifest, /android:allowBackup="false"/);
});
