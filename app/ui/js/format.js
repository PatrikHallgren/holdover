// Pure formatting, escaping, translation, and figure-parsing helpers.

export function tFrom(strings, key) {
  return (strings && strings[key]) || key;
}

export function tfFrom(strings, key, vars) {
  let text = tFrom(strings, key);
  const data = vars || {};
  text = text.replace(/\{\s*\$(\w+)\s*->\s*\[one\]\s*((?:[^{}]|\{[^{}]*\})*?)\s*\*\[other\]\s*((?:[^{}]|\{[^{}]*\})*?)\s*\}/g, (_, name, one, other) => {
    const count = Number(data[name]);
    return Math.abs(count) === 1 ? one : other;
  });
  return text.replace(/\{\s*\$(\w+)\s*\}/g, (_, name) => (data[name] == null ? "" : String(data[name])));
}

export function esc(value) {
  return String(value ?? "").replace(/[&<>"']/g, (ch) => ({
    "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;",
  })[ch]);
}

export function csvCell(value) {
  let text = value == null ? "" : String(value);
  const trimmed = text.replace(/^[\x00-\x20]+/, "");
  const isBareNumber = /^[+-]?(?:\d+(?:\.\d+)?|\.\d+)$/.test(text);
  if (
    (/^[\t\r\n]/.test(text) || (/^[=+\-@]/.test(trimmed) && !(trimmed.length === text.length && isBareNumber)))
  ) {
    text = `'${text}`;
  }
  return /[",\r\n]/.test(text) ? `"${text.replace(/"/g, '""')}"` : text;
}

export function parsePercent(text) {
  const raw = String(text ?? "").trim().replace("−", "-").replace(",", ".");
  if (!raw) return { percent: 0 };
  const match = raw.match(/^([+\-]?(?:\d+(?:\.\d+)?|\.\d+))\s*(%)?$/);
  if (!match) return null;
  const value = Number(match[1]);
  if (!Number.isFinite(value)) return null;
  const percent = match[2] || Math.abs(value) > 1 ? value : value * 100;
  return { percent };
}

export function parseCount(text) {
  const raw = String(text ?? "").trim().replace("−", "-").replace(",", ".");
  if (!/^[+\-]?(?:\d+(?:\.\d+)?|\.\d+)$/.test(raw)) return null;
  const value = Number(raw);
  return Number.isFinite(value) ? value : null;
}

export function localDate(iso) {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return String(iso || "");
  return date.toLocaleDateString(undefined, { year: "numeric", month: "short", day: "numeric" });
}

export function editionDate() {
  return new Date().toLocaleDateString(undefined, { year: "numeric", month: "short", day: "numeric" });
}

export function prettyPhrase(text) {
  return String(text || "")
    .replace(/\bmps\b/g, "m/s")
    .replace(/(^|\s)C\b/g, "$1°C")
    .replace(/(^|\s)F\b/g, "$1°F");
}

export function fixedDisplay(text, digits) {
  const number = Number(String(text ?? "").replace(",", "."));
  if (!Number.isFinite(number)) return text == null || text === "" ? "—" : String(text);
  return Math.abs(number).toFixed(digits);
}

export function groupDigits(value, digits) {
  const number = Number(value);
  if (!Number.isFinite(number)) return value == null || value === "" ? "—" : String(value);
  const text = digits == null ? String(Math.round(number * 10000) / 10000) : number.toFixed(digits);
  const neg = text.startsWith("-");
  const body = neg ? text.slice(1) : text;
  const parts = body.split(".");
  const grouped = parts[0].replace(/\B(?=(\d{3})+(?!\d))/g, "\u202f");
  const frac = parts.length > 1 ? `.${parts[1]}` : "";
  return `${neg ? "−" : ""}${grouped}${frac}`;
}

export function fmtNum(value, digits) {
  const number = Number(value);
  if (!Number.isFinite(number)) return "—";
  return digits == null ? String(Math.round(number * 10000) / 10000) : number.toFixed(digits);
}

export function signed(value) {
  if (!Number.isFinite(Number(value))) return "—";
  const number = Number(value);
  const abs = Math.abs(number);
  const text = abs >= 100 ? String(Math.round(abs * 10) / 10) : String(Math.round(abs * 1000) / 1000);
  return number < -1e-9 ? `−${text}` : text;
}

export function fmtSigned(value, digits) {
  const number = Number(value);
  if (!Number.isFinite(number)) return "—";
  const abs = Math.abs(number);
  const text = digits == null
    ? (abs >= 100 ? String(Math.round(abs * 10) / 10) : String(Math.round(abs * 1000) / 1000))
    : abs.toFixed(digits);
  if (number < -1e-9) return `−${text}`;
  if (number > 1e-9) return `+${text}`;
  return text;
}

export function figureParts(hold) {
  const primary = (hold && hold.primary) || "—";
  // The hyphen is escaped. An unescaped "-" between "+" and "−" is a range
  // that includes the digits, so the optional sign group ate the first digit.
  const match = String(primary).match(/^([+\-\u2212]?)(\d+(?:[.,]\d+)?)\s*(.*)$/);
  if (!match) return { sign: "", num: primary, unit: "" };
  return { sign: match[1] || "", num: match[2], unit: match[3] || "" };
}

export function figureDigits(unit) {
  const text = String(unit || "").toLowerCase();
  if (!text || text === "clicks") return 0;
  if (text.includes("cm/100") || text.includes("cm@100")) return 1;
  return 2;
}

export function figureShown(hold) {
  const parts = figureParts(hold);
  const number = Number(String(parts.num).replace(",", "."));
  if (!Number.isFinite(number)) return { num: parts.num, unit: parts.unit };
  return { num: Math.abs(number).toFixed(figureDigits(parts.unit)), unit: parts.unit };
}

export function dirGlyph(direction) {
  return { UP: "▲", DOWN: "▼", LEFT: "◀", RIGHT: "▶" }[direction] || "";
}

export function figureSign(hold) {
  const sign = figureParts(hold).sign;
  // A direction word already carries the sign. Clicks mode stores a signed
  // count, so "-1" next to LEFT would read as a second minus.
  return (hold && hold.direction) ? "" : (sign === "+" ? "" : sign);
}

export function isoAgeSeconds(text, nowMs = Date.now()) {
  const match = String(text ?? "").match(
    /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})(?:\.(\d{1,9}))?Z$/,
  );
  if (!match) return NaN;
  const year = Number(match[1]);
  const month = Number(match[2]);
  const day = Number(match[3]);
  const hour = Number(match[4]);
  const minute = Number(match[5]);
  const second = Number(match[6]);
  if (month < 1 || month > 12 || day < 1 || day > 31 || hour > 23 || minute > 59 || second > 59) {
    return NaN;
  }
  const ms = match[7] ? Number(match[7].slice(0, 3).padEnd(3, "0")) : 0;
  const utc = Date.UTC(year, month - 1, day, hour, minute, second, ms);
  if (!Number.isFinite(utc)) return NaN;
  return Math.max(0, Math.floor((nowMs - utc) / 1000));
}

export function errorText(error) {
  if (typeof error === "string") return error;
  if (error && typeof error.message === "string" && error.message) return error.message;
  try {
    const text = JSON.stringify(error);
    return text == null ? String(error) : text;
  } catch {
    return String(error);
  }
}
