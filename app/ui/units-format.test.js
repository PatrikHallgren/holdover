import assert from "node:assert/strict";
import test from "node:test";
import {
  csvCell,
  esc,
  figureParts,
  figureShown,
  figureSign,
  fmtSigned,
  isoAgeSeconds,
  parseCount,
  parsePercent,
  tfFrom,
} from "./js/format.js";
import { lanChoiceReady } from "./js/lan.js";
import {
  directed,
  formatDelta,
  formatLocal,
  parseLocal,
  shownUnit,
  stepAmount,
  stripTrailingUnit,
  toSi,
} from "./js/units.js";

test("esc escapes all HTML special characters", () => {
  assert.equal(esc(`<script>alert("x" & 'y')</script>`), "&lt;script&gt;alert(&quot;x&quot; &amp; &#39;y&#39;)&lt;/script&gt;");
  assert.equal(esc(null), "");
  assert.equal(esc(undefined), "");
});

test("csvCell quotes RFC 4180 special characters and neutralizes spreadsheet formulas", () => {
  assert.equal(csvCell("plain"), "plain");
  assert.equal(csvCell("308, 175 gr"), '"308, 175 gr"');
  assert.equal(csvCell('a "quoted" load'), '"a ""quoted"" load"');
  assert.equal(csvCell("line1\nline2"), '"line1\nline2"');
  assert.equal(csvCell(null), "");
  assert.equal(csvCell("-12.5"), "-12.5");
  assert.equal(csvCell("+3.2"), "+3.2");
  assert.equal(csvCell(-12.5), "-12.5");
  assert.equal(csvCell("=SUM(A1:A2)"), "'=SUM(A1:A2)");
  assert.equal(csvCell("+cmd|' /C calc'!A0"), "'+cmd|' /C calc'!A0");
  assert.equal(csvCell("-1+1"), "'-1+1");
  assert.equal(csvCell("@SUM(1,2)"), `"'@SUM(1,2)"`);
  assert.equal(csvCell("\t=1+1"), "'\t=1+1");
  assert.equal(csvCell(" =1+1"), "' =1+1");
});

test("isoAgeSeconds parses backend millisecond timestamps and stale thresholds", () => {
  const now = Date.UTC(2026, 11, 16, 5, 0, 12, 123);
  // Exact Rust now_iso() millisecond format, 1 hour + 1 second old -> stale at 60 min limit.
  const staleAge = isoAgeSeconds("2026-12-16T04:00:11.123Z", now);
  assert.equal(staleAge, 3601);
  assert.ok(staleAge > 60 * 60);

  // Fresh timestamp with fractional seconds and without fractional seconds.
  assert.equal(isoAgeSeconds("2026-12-16T05:00:00.500Z", now), 11);
  assert.equal(isoAgeSeconds("2026-12-16T05:00:00Z", now), 12);

  // Invalid / out-of-range dates return NaN.
  assert.ok(Number.isNaN(isoAgeSeconds("2026-13-16T04:00:12.123Z", now)));
  assert.ok(Number.isNaN(isoAgeSeconds("not-a-timestamp", now)));
});

test("lanChoiceReady does not collide with Object.prototype keys", () => {
  const choices = Object.create(null);
  assert.equal(lanChoiceReady({ id: "__proto__", status: "conflict", conflicts: [] }, choices), false);
  assert.equal(lanChoiceReady({ id: "constructor", status: "conflict", conflicts: [] }, choices), false);
  assert.equal(lanChoiceReady({ id: "toString", status: "conflict", conflicts: [] }, choices), false);
  // Even with a plain object passed by a caller, prototype keys must not count as resolved.
  assert.equal(lanChoiceReady({ id: "__proto__", status: "conflict", conflicts: [] }, {}), false);
  assert.equal(lanChoiceReady({ id: "toString", status: "conflict", conflicts: [] }, {}), false);
  assert.equal(
    lanChoiceReady(
      { id: "r1", status: "conflict", conflicts: [{ field: "toString" }] },
      { r1: { choice: "fields", fields: {} } },
    ),
    false,
  );
  choices["__proto__"] = { choice: "keep-mine" };
  assert.equal(lanChoiceReady({ id: "__proto__", status: "conflict", conflicts: [] }, choices), true);
  assert.equal(({}).choice, undefined);
});

test("parsePercent and parseCount handle decimals, commas, and invalid inputs", () => {
  assert.deepEqual(parsePercent(""), { percent: 0 });
  assert.deepEqual(parsePercent("50%"), { percent: 50 });
  assert.deepEqual(parsePercent("0.5"), { percent: 50 });
  assert.deepEqual(parsePercent("0,75"), { percent: 75 });
  assert.deepEqual(parsePercent("1%"), { percent: 1 });
  assert.equal(parsePercent("abc"), null);

  assert.equal(parseCount("12"), 12);
  assert.equal(parseCount("−3,5"), -3.5);
  assert.equal(parseCount("12x"), null);
});

test("tfFrom substitutes variables and plural forms", () => {
  const strings = {
    count: "{ $n -> [one] 1 shot *[other] { $n } shots }",
  };
  assert.equal(tfFrom(strings, "count", { n: 1 }), "1 shot");
  assert.equal(tfFrom(strings, "count", { n: 5 }), "5 shots");
});

test("toSi, parseLocal, and formatLocal round-trip metric, imperial, angular, and temperature units", () => {
  assert.ok(Math.abs(toSi(100, "length", "yd") - 91.44) < 1e-9);
  assert.ok(Math.abs(toSi(59, "temperature", "F") - 15) < 1e-9);
  assert.ok(Math.abs(toSi(288.15, "temperature", "K") - 15) < 1e-9);
  assert.ok(Number.isNaN(toSi(10, "length", "furlong")));

  const comma = parseLocal("437,5 m", "length", "yd");
  assert.deepEqual(comma, { si: 437.5, bare: false });

  const bare = parseLocal("−10", "temperature", "C");
  assert.deepEqual(bare, { si: -10, bare: true });
  assert.equal(parseLocal("not a number", "length", "m"), null);

  assert.equal(formatLocal(15, "temperature", "F"), "59");
  assert.equal(formatDelta(1, "temperature", "F"), "1.8");
  assert.equal(formatLocal(91.44, "length", "yd"), "100");
  assert.equal(shownUnit("mps"), "m/s");
  assert.equal(shownUnit("C"), "°C");
  assert.equal(stripTrailingUnit("300 m", "m"), "300");
  assert.equal(stripTrailingUnit("15 °C", "C"), "15");
});

test("stepAmount, directed, fmtSigned, and figure helpers format cleanly", () => {
  assert.equal(stepAmount("range", "m", { rangeStepSi: 25 }), "25 m");
  assert.equal(stepAmount("humidity", "%", {}), "5 %");
  assert.equal(stepAmount("wind_direction", "", {}), "1 h");
  assert.equal(directed(1.25, "UP", "DOWN", "mrad"), "UP 1.25 mrad");
  assert.equal(directed(-0.5, "UP", "DOWN", "mrad"), "DOWN 0.50 mrad");
  assert.equal(fmtSigned(2.5, 1), "+2.5");
  assert.equal(fmtSigned(-2.5, 1), "−2.5");
  assert.deepEqual(figureParts({ primary: "−12.34 mrad" }), { sign: "−", num: "12.34", unit: "mrad" });
  assert.deepEqual(figureShown({ primary: "12.345 mrad" }), { num: "12.35", unit: "mrad" });
  assert.equal(figureSign({ primary: "-2 clicks", direction: "LEFT" }), "");
});
