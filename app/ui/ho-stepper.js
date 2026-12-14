// ho-stepper.js — framework-free stepper + typed input for Holdover (app/ui).
// Pairs with app.css (.ho-field/.ho-stepper/.ho-step/.ho-chip).
import { parseCount, parsePercent } from "./js/format.js";
import { HO_STEP_RULES } from "./js/units.js";

export { HO_STEP_RULES, parseCount, parsePercent };

/**
 * attachSteppers(root, deps)
 *   deps.parse(text, dim, unit) -> {si} | null     (parseLocal)
 *   deps.format(si, dim, unit)  -> string          (formatLocal)
 *   deps.settings()             -> {rangeStepSi, windStepSi}
 *   deps.changed(input, meta)   -> void            (meta: { typed: boolean })
 */
export function attachSteppers(root, deps) {
  root.querySelectorAll(".ho-field[data-stepper]").forEach((field) => {
    const input = field.querySelector("input");
    const rule = HO_STEP_RULES[field.dataset.stepper] || HO_STEP_RULES[input && input.id];
    if (!input || !rule) return;

    const apply = (sign, mods) => {
      if (rule.clock) {
        const m = String(input.value).match(/(\d+)/);
        let hour = m ? Number(m[1]) : 12;
        hour = (hour + sign + 12) % 12 || 12;
        input.value = `${hour} o'clock`;
        syncClock(field, hour);
      } else if (rule.percent) {
        const parsed = parsePercent(input.value);
        if (!parsed || parsed.percent < 0 || parsed.percent > 100) { flagInvalid(field, true); return; }
        let factor = 1;
        if (mods.shift) factor *= rule.shift;
        if (mods.ctrl) factor *= rule.ctrl;
        let next = parsed.percent + rule.step(deps.settings()) * factor * sign;
        next = Math.max(rule.min, Math.min(rule.max, next));
        input.value = `${next}%`;
        input.dataset.text = input.value;
        input.dataset.dirty = "1";
        setBounds(field, next, rule);
      } else if (rule.count) {
        const parsed = parseCount(input.value);
        if (parsed == null) { flagInvalid(field, true); return; }
        let factor = 1;
        if (mods.shift) factor *= rule.shift;
        if (mods.ctrl) factor *= rule.ctrl;
        let next = parsed + rule.step(deps.settings()) * factor * sign;
        if (rule.min != null) next = Math.max(rule.min, next);
        if (rule.max != null) next = Math.min(rule.max, next);
        input.value = String(Math.round(next * 10000) / 10000);
        input.dataset.dirty = "1";
        setBounds(field, next, rule);
      } else {
        const parsed = deps.parse(input.value, rule.dim, input.dataset.unit);
        if (!parsed) { flagInvalid(field, true); return; }
        let factor = 1;
        if (mods.shift) factor *= rule.shift;
        if (mods.ctrl) factor *= rule.ctrl;
        let next = parsed.si + rule.step(deps.settings()) * factor * sign;
        if (rule.min != null) next = Math.max(rule.min, next);
        if (rule.max != null) next = Math.min(rule.max, next);
        input.value = deps.format(next, rule.dim, input.dataset.unit);
        input.dataset.si = String(next);
        input.dataset.text = `${input.value} ${input.dataset.unit || ""}`.trim();
        input.dataset.dirty = "1";
        setBounds(field, next, rule);
      }
      flagInvalid(field, false);
      deps.changed(input, { typed: false });
    };

    // Set initial button disabled states based on current value bounds.
    if (rule.percent) {
      const parsed = parsePercent(input.value);
      if (parsed) setBounds(field, parsed.percent, rule);
    } else if (rule.count) {
      const parsed = parseCount(input.value);
      if (parsed != null) setBounds(field, parsed, rule);
    } else if (!rule.clock) {
      const parsed = deps.parse(input.value, rule.dim, input.dataset.unit);
      if (parsed) setBounds(field, parsed.si, rule);
    }

    // Buttons: click = one step, Shift/Ctrl-click = modified step,
    // press-and-hold repeats (400 ms delay, then every 80 ms).
    field.querySelectorAll(".ho-step").forEach((button) => {
      const sign = Number(button.dataset.dir) || 1;
      let delay = 0, timer = 0;
      const stop = () => { clearTimeout(delay); clearInterval(timer); delay = 0; timer = 0; button.classList.remove("repeating"); };
      button.addEventListener("pointerdown", (event) => {
        if (button.disabled) return;
        event.preventDefault();
        const mods = { shift: event.shiftKey, ctrl: event.ctrlKey };
        apply(sign, mods);
        delay = setTimeout(() => {
          if (!button.isConnected || button.disabled) { stop(); return; }
          button.classList.add("repeating");
          timer = setInterval(() => {
            if (!button.isConnected || button.disabled) { stop(); return; }
            apply(sign, mods);
          }, 80);
        }, 400);
      });
      ["pointerup", "pointerleave", "pointercancel", "blur"].forEach((name) => button.addEventListener(name, stop));
    });

    // Keyboard inside the field (spinbutton behaviour).
    input.addEventListener("keydown", (event) => {
      if (event.key === "ArrowUp" || event.key === "ArrowDown") {
        event.preventDefault();
        apply(event.key === "ArrowUp" ? 1 : -1, { shift: event.shiftKey, ctrl: event.ctrlKey });
      } else if (event.key === "PageUp" || event.key === "PageDown") {
        event.preventDefault();
        apply(event.key === "PageUp" ? 1 : -1, { shift: true, ctrl: false });
      } else if (event.key === "Escape") {
        input.blur();
      }
    });

    // Typed input validates and updates bounds.
    input.addEventListener("input", () => {
      if (rule.clock) {
        flagInvalid(field, !/^\s*\d{1,2}\s*(?:oc|o['’]?clock)?\s*$/i.test(input.value) && !/deg/i.test(input.value));
        deps.changed(input, { typed: true });
        return;
      }
      if (rule.percent) {
        const parsed = parsePercent(input.value);
        const bad = !parsed || parsed.percent < 0 || parsed.percent > 100;
        flagInvalid(field, bad);
        if (!bad) setBounds(field, parsed.percent, rule);
        deps.changed(input, { typed: true });
        return;
      }
      if (rule.count) {
        const parsed = parseCount(input.value);
        flagInvalid(field, parsed == null);
        if (parsed != null) setBounds(field, parsed, rule);
        deps.changed(input, { typed: true });
        return;
      }
      const parsed = deps.parse(input.value, rule.dim, input.dataset.unit);
      flagInvalid(field, !parsed);
      if (parsed) setBounds(field, parsed.si, rule);
      deps.changed(input, { typed: true });
    });

    // Clock picker buttons (role=radio inside role=radiogroup).
    field.querySelectorAll(".ho-clock button[data-hour]").forEach((button) => {
      button.addEventListener("click", () => {
        input.value = `${button.dataset.hour} o'clock`;
        syncClock(field, Number(button.dataset.hour));
        deps.changed(input, { typed: false });
      });
    });
  });

  function setBounds(field, si, rule) {
    const down = field.querySelector('.ho-step[data-dir="-1"]');
    const up = field.querySelector('.ho-step[data-dir="1"]');
    if (down) down.disabled = rule.min != null && si <= rule.min;
    if (up) up.disabled = rule.max != null && si >= rule.max;
  }
  function flagInvalid(field, bad) {
    field.classList.toggle("invalid", bad);
    const input = field.querySelector("input");
    if (input) input.setAttribute("aria-invalid", bad ? "true" : "false");
  }
  function syncClock(field, hour) {
    field.querySelectorAll(".ho-clock button[data-hour]").forEach((b) =>
      b.setAttribute("aria-checked", String(Number(b.dataset.hour) === hour)));
  }
}

if (typeof window !== "undefined") window.attachSteppers = attachSteppers;
