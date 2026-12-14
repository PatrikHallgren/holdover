// Unit tables, conversions, formatting, and stepper rules (shared with ho-stepper.js).

export const CYCLES = {
  length: ["m", "yd", "ft", "cm", "mm", "in"],
  mass: ["g", "gr", "kg", "lb", "oz"],
  velocity: ["mps", "fps", "mph", "km/h", "kn"],
  temperature: ["C", "F", "K"],
  pressure: ["hPa", "inHg", "mmHg", "psi", "mbar"],
  angle: ["mrad", "MOA", "IPHY", "cm@100m", "deg"],
  energy: ["J", "ftlb"],
};

export const ANGULAR = ["mrad", "MOA", "IPHY", "cm@100m", "clicks"];
export const PRESETS = ["metric", "us", "custom"];

const SI_FACTORS = {
  m: 1, mm: 0.001, cm: 0.01, in: 0.0254, ft: 0.3048, yd: 0.9144,
  g: 0.001, kg: 1, gr: 0.00006479891, lb: 0.45359237, oz: 0.028349523125,
  mps: 1, "m/s": 1, fps: 0.3048, mph: 0.44704, "km/h": 1000 / 3600, kn: 1852 / 3600,
  hpa: 100, mbar: 100, inhg: 3386.389, mmhg: 3386.389 / 25.4, psi: 6894.757293168361, pa: 1,
  mrad: 0.001, mil: 0.001, moa: Math.PI / (180 * 60), deg: Math.PI / 180,
  iphy: 0.001 / 3.6, "cm@100m": 0.0001, "cm/100m": 0.0001,
  j: 1, ftlb: 0.3048 * 0.45359237 * 9.80665,
};

export const HO_STEP_RULES = {
  // dim, step source, modifiers, clamp — values in SI unless noted.
  range:          { dim: "length",      step: (s) => s.rangeStepSi ?? 10, shift: 4, ctrl: 0.1, min: 1 },
  wind_speed:     { dim: "velocity",    step: (s) => s.windStepSi ?? 1,   shift: 1, ctrl: 1,   min: 0 },
  wind_direction: { clock: true },
  // Approved unit-aware steps. The SI delta is formatted in the field's unit.
  inclination:    { dim: "angle",       step: () => Math.PI / 180, shift: 4, ctrl: 0.1, min: -Math.PI / 2, max: Math.PI / 2 },
  temperature:    { dim: "temperature", step: () => 1,             shift: 4, ctrl: 0.1 },
  pressure:       { dim: "pressure",    step: () => 100,           shift: 4, ctrl: 0.1, min: 0 },
  humidity:       { percent: true,      step: () => 5,             shift: 4, ctrl: 0.1, min: 0, max: 100 },
  target_speed:   { dim: "velocity",    step: () => 0.5,           shift: 4, ctrl: 0.1, min: 0 },
  magnification:  { count: true,        step: () => 1,             shift: 1, ctrl: 1,   min: 1 },
};
HO_STEP_RULES.zero_range = HO_STEP_RULES.range;
HO_STEP_RULES["compare-range"] = HO_STEP_RULES.range;
HO_STEP_RULES["reticle-range"] = HO_STEP_RULES.range;
HO_STEP_RULES["impact-range"]  = HO_STEP_RULES.range;
HO_STEP_RULES["observe_range"] = HO_STEP_RULES.range;
HO_STEP_RULES["compare-wind"]  = HO_STEP_RULES.wind_speed;
HO_STEP_RULES["compare-direction"] = HO_STEP_RULES.wind_direction;
HO_STEP_RULES.mag_min = HO_STEP_RULES.magnification;
HO_STEP_RULES.mag_max = HO_STEP_RULES.magnification;
HO_STEP_RULES.calibrated_mag = HO_STEP_RULES.magnification;
HO_STEP_RULES["reticle-mag"] = HO_STEP_RULES.magnification;
HO_STEP_RULES["reticle-cal"] = HO_STEP_RULES.magnification;
HO_STEP_RULES["pbr-zero"] = HO_STEP_RULES.range;
HO_STEP_RULES.from = HO_STEP_RULES.range;
HO_STEP_RULES.to = HO_STEP_RULES.range;
HO_STEP_RULES.step = HO_STEP_RULES.range;

export function shownUnit(unit) {
  const raw = String(unit || "");
  const key = raw.toLowerCase();
  if (key === "mps") return "m/s";
  if (key === "c") return "°C";
  if (key === "f") return "°F";
  return raw;
}

export function stripTrailingUnit(text, unit) {
  const raw = String(text || "").trim();
  const parts = raw.split(/\s+/);
  if (parts.length < 2) return raw;
  const tail = parts[parts.length - 1];
  const aliases = new Set([String(unit || ""), shownUnit(unit), "mps", "m/s", "C", "°C", "F", "°F", "deg", "°"].filter(Boolean));
  if (!aliases.has(tail)) return raw;
  return parts.slice(0, -1).join(" ");
}

export function toSi(value, dim, unit) {
  const u = String(unit || "").toLowerCase();
  if (dim === "temperature") {
    if (u === "f") return (value - 32) * 5 / 9;
    if (u === "k") return value - 273.15;
    if (u === "c" || u === "") return value;
    return NaN;
  }
  if (!Object.prototype.hasOwnProperty.call(SI_FACTORS, u)) return NaN;
  return value * SI_FACTORS[u];
}

export function parseLocal(text, dim, unit) {
  const raw = String(text || "").trim().replace("−", "-");
  if (!raw) return null;
  const match = raw.match(/^([+\-]?(?:\d+(?:[.,]\d+)?|\d*[.,]\d+))\s*(.*)$/);
  if (!match) return null;
  const value = Number(match[1].replace(",", "."));
  if (!Number.isFinite(value)) return null;
  const suffix = (match[2] || "").replace(/[°·\s]/g, "").toLowerCase();
  const si = toSi(value, dim, suffix || unit);
  if (!Number.isFinite(si)) return null;
  return { si, bare: !suffix };
}

export function formatLocal(si, dim, unit) {
  let shown = si;
  const u = String(unit || "").toLowerCase();
  if (dim === "temperature") {
    if (u === "f") shown = si * 9 / 5 + 32;
    else if (u === "k") shown = si + 273.15;
  } else {
    const back = toSi(1, dim, unit);
    if (back) shown = si / back;
  }
  return String(Math.round(shown * 10000) / 10000);
}

export function formatDelta(si, dim, unit) {
  if (dim === "temperature") {
    const shown = String(unit || "").toLowerCase() === "f" ? si * 9 / 5 : si;
    return String(Math.round(shown * 10000) / 10000);
  }
  return formatLocal(si, dim, unit);
}

export function stepAmount(step, unit, settings) {
  const rule = HO_STEP_RULES[step];
  if (!rule) return "1×";
  if (rule.percent) return `${rule.step(settings)} %`;
  if (rule.count) return `${rule.step(settings)}×`;
  if (rule.clock) return "1 h";
  const si = rule.step(settings);
  const formatted = (step === "inclination" || step === "temperature")
    ? formatDelta(si, rule.dim, unit)
    : formatLocal(si, rule.dim, unit);
  return `${formatted} ${shownUnit(unit)}`;
}

export function toCm(value, unit) {
  const metres = toSi(Number(value), "length", unit || "cm");
  return Number.isFinite(metres) ? metres * 100 : NaN;
}

export function mmNumber(text) {
  const value = Number(String(text == null ? "" : text).replace(",", "."));
  return Number.isFinite(value) ? value : 0;
}

export function directed(value, positive, negative, unit) {
  const number = Number(value);
  if (!Number.isFinite(number)) return "—";
  const digits = Math.abs(number) >= 100 ? 1 : 2;
  const text = Math.abs(number).toFixed(digits);
  const word = Math.abs(number) < 1e-9 ? "" : (number > 0 ? positive : negative);
  return `${word} ${text} ${shownUnit(unit)}`.trim();
}
