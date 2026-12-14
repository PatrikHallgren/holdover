import assert from "node:assert/strict";
import test from "node:test";
import { attachSteppers } from "./ho-stepper.js";
import { formatLocal, parseLocal } from "./js/units.js";

function makeElement(tag, opts = {}) {
  const listeners = new Map();
  const attrs = new Map();
  const classes = new Set(opts.classes || []);
  const el = {
    tag,
    id: opts.id || "",
    value: opts.value ?? "",
    disabled: false,
    isConnected: true,
    dataset: { ...(opts.dataset || {}) },
    children: opts.children || [],
    classList: {
      add: (c) => classes.add(c),
      remove: (c) => classes.delete(c),
      toggle: (c, force) => (force ? classes.add(c) : classes.delete(c)),
      contains: (c) => classes.has(c),
    },
    setAttribute: (k, v) => attrs.set(k, String(v)),
    getAttribute: (k) => attrs.get(k),
    addEventListener: (name, fn) => {
      if (!listeners.has(name)) listeners.set(name, []);
      listeners.get(name).push(fn);
    },
    dispatch: (name, event = {}) => {
      const ev = { preventDefault() {}, shiftKey: false, ctrlKey: false, ...event };
      for (const fn of listeners.get(name) || []) fn(ev);
    },
    blur() {},
    querySelector(sel) {
      return this.querySelectorAll(sel)[0] || null;
    },
    querySelectorAll(sel) {
      const out = [];
      const walk = (node) => {
        for (const child of node.children || []) {
          if (matches(child, sel)) out.push(child);
          walk(child);
        }
      };
      walk(this);
      return out;
    },
  };
  return el;
}

function matches(el, sel) {
  if (sel === "input") return el.tag === "input";
  if (sel === ".ho-field[data-stepper]") return el.classList.contains("ho-field") && Boolean(el.dataset.stepper);
  if (sel === ".ho-step") return el.classList.contains("ho-step");
  if (sel === '.ho-step[data-dir="-1"]') return el.classList.contains("ho-step") && el.dataset.dir === "-1";
  if (sel === '.ho-step[data-dir="1"]') return el.classList.contains("ho-step") && el.dataset.dir === "1";
  if (sel === ".ho-clock button[data-hour]") return el.tag === "button" && Boolean(el.dataset.hour);
  return false;
}

function makeField(stepper, value, unit, extraChildren = []) {
  const input = makeElement("input", { id: stepper, value, dataset: { unit: unit || "" } });
  const down = makeElement("button", { classes: ["ho-step"], dataset: { dir: "-1" } });
  const up = makeElement("button", { classes: ["ho-step"], dataset: { dir: "1" } });
  const field = makeElement("div", {
    classes: ["ho-field"],
    dataset: { stepper },
    children: [input, down, up, ...extraChildren],
  });
  const root = makeElement("div", { children: [field] });
  return { root, field, input, down, up };
}

test("attachSteppers sets initial bounds, steps with modifiers, and distinguishes typed input", () => {
  const { root, field, input, down, up } = makeField("wind_speed", "0", "mps");
  const events = [];
  attachSteppers(root, {
    parse: parseLocal,
    format: formatLocal,
    settings: () => ({ rangeStepSi: 25, windStepSi: 1 }),
    changed: (inp, meta) => events.push({ value: inp.value, typed: meta.typed }),
  });

  // At min = 0, down button is disabled initially.
  assert.equal(down.disabled, true);
  assert.equal(up.disabled, false);

  // Clicking up steps by 1 m/s and marks typed: false.
  up.dispatch("pointerdown");
  up.dispatch("pointerup");
  assert.equal(input.value, "1");
  assert.equal(down.disabled, false);
  assert.deepEqual(events.at(-1), { value: "1", typed: false });

  // Clicking down clamps at 0 and re-disables down.
  down.dispatch("pointerdown");
  down.dispatch("pointerup");
  assert.equal(input.value, "0");
  assert.equal(down.disabled, true);

  // Typing fires typed: true and flags invalid input.
  input.value = "bad";
  input.dispatch("input");
  assert.equal(field.classList.contains("invalid"), true);
  assert.equal(input.getAttribute("aria-invalid"), "true");
  assert.deepEqual(events.at(-1), { value: "bad", typed: true });
});

test("range stepper honors shift and ctrl modifiers and clamps at min", () => {
  const { root, input, down, up } = makeField("range", "100", "m");
  attachSteppers(root, {
    parse: parseLocal,
    format: formatLocal,
    settings: () => ({ rangeStepSi: 25, windStepSi: 1 }),
    changed: () => {},
  });

  // Shift = 4x (25 * 4 = 100 m)
  input.dispatch("keydown", { key: "ArrowUp", shiftKey: true });
  assert.equal(input.value, "200");

  // Ctrl = 0.1x (25 * 0.1 = 2.5 m)
  input.dispatch("keydown", { key: "ArrowDown", ctrlKey: true });
  assert.equal(input.value, "197.5");

  // Clamping at min = 1 m
  input.value = "10";
  down.dispatch("pointerdown");
  down.dispatch("pointerup");
  assert.equal(input.value, "1");
  assert.equal(down.disabled, true);
});

test("clock stepper wraps 1..12 and syncs radio buttons", () => {
  const b1 = makeElement("button", { dataset: { hour: "1" } });
  const b12 = makeElement("button", { dataset: { hour: "12" } });
  const { root, input, down, up } = makeField("wind_direction", "12 o'clock", "", [b1, b12]);
  attachSteppers(root, {
    parse: parseLocal,
    format: formatLocal,
    settings: () => ({ rangeStepSi: 10, windStepSi: 1 }),
    changed: () => {},
  });

  up.dispatch("pointerdown");
  up.dispatch("pointerup");
  assert.equal(input.value, "1 o'clock");
  assert.equal(b1.getAttribute("aria-checked"), "true");
  assert.equal(b12.getAttribute("aria-checked"), "false");

  down.dispatch("pointerdown");
  down.dispatch("pointerup");
  assert.equal(input.value, "12 o'clock");
  assert.equal(b12.getAttribute("aria-checked"), "true");
});

test("percent and count steppers clamp within bounds", () => {
  const hum = makeField("humidity", "98%", "");
  attachSteppers(hum.root, {
    parse: parseLocal,
    format: formatLocal,
    settings: () => ({}),
    changed: () => {},
  });
  hum.up.dispatch("pointerdown");
  hum.up.dispatch("pointerup");
  assert.equal(hum.input.value, "100%");
  assert.equal(hum.up.disabled, true);

  const mag = makeField("magnification", "1", "");
  attachSteppers(mag.root, {
    parse: parseLocal,
    format: formatLocal,
    settings: () => ({}),
    changed: () => {},
  });
  assert.equal(mag.down.disabled, true);
  mag.up.dispatch("pointerdown");
  mag.up.dispatch("pointerup");
  assert.equal(mag.input.value, "2");
  assert.equal(mag.down.disabled, false);
});
