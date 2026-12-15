// Chart, PBR axis, target face, impact, and reticle SVG rendering helpers.
import { csvCell, esc } from "./format.js";
import { downloadSvg } from "./io.js";
import { formatLocal, toSi } from "./units.js";

export { downloadSvg };

export const DASH = ["none", "7 4", "2 3", "9 3 2 3", "12 4", "1 3"];

export function legendItems(chartData, t) {
  const series = ((chartData && chartData.series) || []).map((item, index) =>
    `<span><i class="swatch swatch-${index % 6}"></i>${esc(item.label)}</span>`).join("");
  const shade = chartData && chartData.transonic != null && chartData.transonic !== ""
    ? `<span><i class="swatch transonic-swatch" title="${esc(t("chart-transonic"))}"></i>${esc(t("chart-transonic"))}</span>`
    : "";
  return series + shade;
}

export function xLabelStride(count, plotW) {
  if (count <= 2) return 1;
  return Math.max(1, Math.ceil(52 / (plotW / (count - 1))));
}

export function renderScaledChart(kind, chartData, width, t) {
  const spec = chartData[kind];
  const xAxis = chartData.x;
  const yAxis = spec.axis;
  const height = width < 520 ? 248 : 286;
  const padL = width < 420 ? 50 : 62;
  const padR = 12;
  const padT = 16;
  const padB = 26;
  const plotW = Math.max(40, width - padL - padR);
  const plotH = Math.max(40, height - padT - padB);
  const xSpan = (xAxis.max - xAxis.min) || 1;
  const ySpan = (yAxis.max - yAxis.min) || 1;
  const xOf = (value) => padL + (value - xAxis.min) / xSpan * plotW;
  const yOf = (value) => padT + (yAxis.max - value) / ySpan * plotH;
  const geom = {
    padL, padT, plotW, plotH, width, height,
    xMin: xAxis.min, xMax: xAxis.max, yMin: yAxis.min, yMax: yAxis.max,
  };
  const yKey = kind === "drop" ? "path" : kind === "wind" ? "windage" : kind;
  const stride = xLabelStride(xAxis.ticks.length, plotW);
  const last = xAxis.ticks.length - 1;
  let marks = `<rect class="frame" x="${padL}" y="${padT}" width="${plotW.toFixed(1)}" height="${plotH.toFixed(1)}" fill="none" />`;
  const transonic = chartData.transonic;
  if (transonic !== null && transonic !== undefined && Number.isFinite(Number(transonic))) {
    const x0 = Math.min(width - padR, Math.max(padL, xOf(Number(transonic))));
    marks += `<rect class="transonic" x="${x0.toFixed(1)}" y="${padT}" width="${Math.max(0, width - padR - x0).toFixed(1)}" height="${plotH.toFixed(1)}" />`;
  }
  yAxis.ticks.forEach((tick, index) => {
    const y = yOf(tick);
    marks += `<line class="grid" x1="${padL}" x2="${(width - padR).toFixed(1)}" y1="${y.toFixed(1)}" y2="${y.toFixed(1)}" />`;
    marks += `<text class="tick" fill="var(--text-secondary)" x="${padL - 8}" y="${(y + 4).toFixed(1)}" text-anchor="end">${esc(yAxis.labels[index])}</text>`;
  });
  xAxis.ticks.forEach((tick, index) => {
    const x = xOf(tick);
    marks += `<line class="grid" y1="${padT}" y2="${(height - padB).toFixed(1)}" x1="${x.toFixed(1)}" x2="${x.toFixed(1)}" />`;
    const crowded = index === last - 1 && last % stride !== 0 && stride > 1;
    if ((index % stride === 0 || index === last) && !crowded) {
      const anchor = index === last ? "end" : index === 0 ? "start" : "middle";
      const labelX = index === 0 ? padL : index === last ? width - padR : x;
      marks += `<text class="tick" fill="var(--text-secondary)" x="${labelX.toFixed(1)}" y="${height - 6}" text-anchor="${anchor}">${esc(xAxis.labels[index])}</text>`;
    }
  });
  const zeroY = yOf(0);
  if (zeroY >= padT - 1 && zeroY <= height - padB + 1) {
    marks += `<line class="zero" x1="${padL}" x2="${(width - padR).toFixed(1)}" y1="${zeroY.toFixed(1)}" y2="${zeroY.toFixed(1)}" />`;
    if (spec.zero === "los" && width >= 420) {
      marks += `<text class="zero-label" fill="var(--text-secondary)" x="${(width - padR - 4).toFixed(1)}" y="${Math.max(padT + 12, zeroY - 5).toFixed(1)}" text-anchor="end">${esc(t("chart-los"))}</text>`;
    }
  }
  const paths = (chartData.series || []).map((item, index) => {
    const d = (item.points || []).map((point, i) =>
      `${i ? "L" : "M"}${xOf(point.range).toFixed(1)},${yOf(point[yKey]).toFixed(1)}`).join(" ");
    return `<path d="${d}" fill="none" stroke="var(--chart-${index % 6})" stroke-width="2" stroke-dasharray="${DASH[index % DASH.length]}" /><circle class="dot hidden" data-dot="${index}" r="3.5" fill="var(--chart-${index % 6})" cx="0" cy="0" />`;
  }).join("");
  const title = kind === "drop" ? t("chart-drop") : kind === "wind" ? t("chart-wind") : t(kind);
  const yTitle = kind === "drop"
    ? `${spec.unit}, ${t("chart-above-los")}`
    : kind === "wind"
      ? `${spec.unit}, ${t("chart-wind-sign")}`
      : `${spec.unit}`;
  const clicks = spec.clicks_axis ? `<p class="hint">${esc(t("chart-clicks-axis"))}</p>` : "";
  const html = `<section class="chart-block">
    <h3>${esc(title)}</h3>
    <p class="legend">${legendItems(chartData, t)}</p>
    <p class="axis-title">${esc(yTitle)}</p>
    <svg class="chart" data-chart="${kind}" data-ykey="${yKey}" viewBox="0 0 ${width} ${height}" role="img" tabindex="0" aria-label="${esc(title)}, ${esc(yTitle)}">
      ${marks}${paths}<line class="cursor hidden" x1="0" x2="0" y1="${padT}" y2="${padT + plotH}" />
    </svg>
    <p class="axis-title">${esc(t("range"))} (${esc(xAxis.unit)})</p>
    ${clicks}
    <p class="readout" data-readout="${kind}"></p>
  </section>`;
  return { html, geom };
}

export function chartCsv(chartData) {
  const series = (chartData && chartData.series) || [];
  const header = ["Range"];
  series.forEach((item) => {
    ["path", "windage", "velocity", "energy", "tof", "mach"].forEach((key) => header.push(`${item.label} ${key}`));
  });
  const count = series[0] && series[0].points ? series[0].points.length : 0;
  const lines = [header.map(csvCell).join(",")];
  for (let index = 0; index < count; index += 1) {
    const cells = [series[0].points[index].range];
    series.forEach((item) => {
      const point = item.points[index] || {};
      cells.push(point.path, point.windage, point.velocity, point.energy, point.tof, point.mach);
    });
    lines.push(cells.map(csvCell).join(","));
  }
  return lines.join("\n");
}

export function pbrExtent(data) {
  const samples = data.samples || [];
  if (!samples.length) {
    const x = data.x || { min: 0, max: 1 };
    return { min: Number(x.min) || 0, max: Number(x.max) || 1 };
  }
  const min = Number(samples[0].range) || 0;
  const max = Number(samples[samples.length - 1].range) || min + 1;
  return { min, max: Math.max(max, min + 1e-6) };
}

export function pbrPresetWindow(data, pbrSpan) {
  const extent = pbrExtent(data);
  if (pbrSpan === "zone") {
    const unit = (data.x && data.x.unit) || data.length_unit || "m";
    const factor = toSi(1, "length", unit) || 1;
    const near = Number(data.near_m);
    const far = Number(data.far_m);
    if (Number.isFinite(near) && Number.isFinite(far) && far > near) {
      const pad = (far - near) * 0.08;
      const min = Math.max(0, near - pad) / factor;
      const max = (far + pad) / factor;
      return { min: Math.max(extent.min, min), max: Math.min(extent.max, Math.max(min + 1, max)) };
    }
  }
  if (pbrSpan !== "300" && pbrSpan !== "800") return extent;
  const unit = (data.x && data.x.unit) || "m";
  const shown = Number(pbrSpan) / (toSi(1, "length", unit) || 1);
  return { min: extent.min, max: Math.min(extent.max, Math.max(extent.min + 1, shown)) };
}

export function clampPbrWindow(min, max, extent) {
  const full = Math.max(extent.max - extent.min, 1e-6);
  let span = max - min;
  const minSpan = Math.max(full * 0.02, 1e-3);
  if (!Number.isFinite(span) || span < minSpan) span = minSpan;
  if (span > full) span = full;
  let start = min;
  if (start < extent.min) start = extent.min;
  if (start + span > extent.max) start = extent.max - span;
  return { min: start, max: start + span };
}

export function pbrVisible(data, pbrWindow, pbrSpan) {
  const extent = pbrExtent(data);
  if (pbrWindow) return clampPbrWindow(pbrWindow.min, pbrWindow.max, extent);
  return clampPbrWindow(pbrPresetWindow(data, pbrSpan).min, pbrPresetWindow(data, pbrSpan).max, extent);
}

export function tickDecimals(step) {
  let scaled = step;
  let decimals = 0;
  while (decimals < 8 && Math.abs(scaled - Math.round(scaled)) > 1e-6) {
    scaled *= 10;
    decimals += 1;
  }
  return decimals;
}

export function snapTick(value, step) {
  const scale = 10 ** tickDecimals(step);
  return Math.round(value * scale) / scale;
}

export function formatTick(value, step) {
  const snapped = snapTick(value, step);
  if (!Number.isFinite(snapped) || Math.abs(snapped) < Math.max(Math.abs(step), 1) * 1e-9) return "0";
  let text = snapped.toFixed(tickDecimals(step));
  if (text.includes(".")) text = text.replace(/0+$/, "").replace(/\.$/, "");
  return text;
}

export function niceStep(span, maxTicks) {
  const raw = Math.abs(span) / Math.min(12, Math.max(2, maxTicks));
  if (!Number.isFinite(raw) || raw === 0) return 1;
  const exp = Math.floor(Math.log10(raw));
  const base = 10 ** exp;
  const frac = raw / base;
  const nice = [1, 2, 2.5, 5, 10].find((step) => step + 1e-9 >= frac) || 10;
  return nice * base;
}

export function niceAxis(dataMin, dataMax, maxTicks, includeZero) {
  let lo = Math.min(dataMin, dataMax);
  let hi = Math.max(dataMin, dataMax);
  if (!Number.isFinite(lo) || !Number.isFinite(hi)) {
    lo = 0;
    hi = 1;
  }
  if (includeZero) {
    lo = Math.min(lo, 0);
    hi = Math.max(hi, 0);
  }
  if (hi - lo < 1e-9) {
    lo -= 1;
    hi += 1;
  }
  const step = niceStep(hi - lo, maxTicks);
  const start = snapTick(Math.floor(lo / step) * step, step);
  const end = snapTick(Math.ceil(hi / step) * step, step);
  const ticks = [];
  const labels = [];
  let value = start;
  for (let guard = 0; value <= end + step * 1e-6 && guard < 48; guard += 1) {
    const snapped = snapTick(value, step);
    if (!ticks.length || Math.abs(snapped - ticks[ticks.length - 1]) > step * 1e-6) {
      ticks.push(snapped);
      labels.push(formatTick(snapped, step));
    }
    value += step;
  }
  if (!ticks.length) {
    ticks.push(0);
    labels.push("0");
  }
  return { min: ticks[0], max: ticks[ticks.length - 1], ticks, labels };
}

export function pathStyle(path) {
  if (!path.placeholder) return { dash: "", stroke: "var(--text)" };
  if (path.role === "silhouette") return { dash: 'stroke-dasharray="2 7"', stroke: "var(--text-secondary)" };
  if (path.role === "hit_area") return { dash: 'stroke-dasharray="10 4"', stroke: "var(--warning)" };
  return { dash: 'stroke-dasharray="4 3"', stroke: "var(--accent-text)" };
}

export function targetLegend(spec, t) {
  const roles = new Set((spec.paths || []).filter((path) => path.placeholder).map((path) => path.role));
  const items = [];
  if (roles.has("hit_area")) items.push(`<span><i class="swatch dash-hit"></i>${esc(t("legend-hit"))}</span>`);
  if (roles.has("silhouette")) items.push(`<span><i class="swatch dash-sil"></i>${esc(t("legend-silhouette"))}</span>`);
  if ([...roles].some((role) => role !== "hit_area" && role !== "silhouette")) items.push(`<span><i class="swatch dash-other"></i>${esc(t("legend-outline"))}</span>`);
  if (!items.length) return "";
  return `<p class="legend">${items.join("")}</p>`;
}

export function flagHtml(flags, t) {
  return (flags || []).map((flag) => {
    const kind = t("badge-" + (flag.kind || "placeholder"));
    const detail = t(flag.detail || ("flag-" + flag.code));
    const cls = flag.kind === "verified" || flag.kind === "ok" ? "ok" : "warn";
    return `<p><span class="ho-badge ${cls}">${esc(kind)} · ${esc(flag.code || "")}</span> ${esc(detail)}</p>`;
  }).join("");
}

export function ringLabelPoint(px, radiusCm, ringing) {
  if (ringing === "alt") return px(radiusCm, 0);
  const diagonal = radiusCm * Math.SQRT1_2;
  return px(diagonal, diagonal);
}

export function faceSvg(spec, opts, deps) {
  const options = opts || {};
  const { t, smallUnit } = deps;
  const unit = smallUnit || "cm";
  const lengthLabel = (cm) => `${formatLocal(Number(cm) / 100, "length", unit)} ${unit}`;
  const showSilhouette = options.showSilhouette !== false;
  const rings = (spec.rings || []).filter((ring) => Number(ring.diameter_cm) > 0);
  const paths = (spec.paths || []).filter((path) => showSilhouette || path.role !== "silhouette");
  const pois = options.pois || [];
  let half = 8;
  rings.forEach((ring) => { half = Math.max(half, Number(ring.diameter_cm) / 2); });
  paths.forEach((path) => (path.points || []).forEach((point) => {
    half = Math.max(half, Math.abs(Number(point[0]) || 0), Math.abs(Number(point[1]) || 0));
  }));
  if (spec.width_cm) half = Math.max(half, Number(spec.width_cm) / 2, Number(spec.height_cm) / 2);
  pois.forEach((poi) => {
    half = Math.max(half, Math.abs(Number(poi.path_cm) || 0) + 4, Math.abs(Number(poi.windage_cm) || 0) + 4);
    half = Math.max(half, Math.abs(Number(poi.wind_left_cm) || 0) + 4, Math.abs(Number(poi.wind_right_cm) || 0) + 4);
  });
  if (options.markCm) half = Math.max(half, Math.abs(options.markCm.x) + 2, Math.abs(options.markCm.y) + 2);
  (options.measured || []).forEach((mark) => {
    half = Math.max(half, Math.abs(Number(mark.x_cm) || 0) + 2, Math.abs(Number(mark.y_cm) || 0) + 2);
  });
  if (!Number.isFinite(half) || half > 800) half = 800;
  const size = 1100;
  const pad = 80;
  const scale = (size - pad * 2) / (half * 2);
  const cx = size / 2;
  const cy = size / 2;
  const px = (x, y) => [cx + x * scale, cy - y * scale];
  const ink = "var(--text)";
  const axis = "var(--text-secondary)";
  let body = "";
  if (spec.cell_cm && spec.width_cm && spec.height_cm) {
    const cell = Number(spec.cell_cm);
    const w = Number(spec.width_cm) / 2;
    const h = Number(spec.height_cm) / 2;
    if (Number.isFinite(cell) && cell > 0 && Number.isFinite(w) && w > 0 && Number.isFinite(h) && h > 0) {
      let count = 0;
      for (let x = -w; x <= w + 1e-6 && count < 200; x += cell, count += 1) {
        const [x1, y1] = px(x, -h);
        const [x2, y2] = px(x, h);
        body += `<line stroke="var(--border)" stroke-width="1" x1="${x1.toFixed(1)}" y1="${y1.toFixed(1)}" x2="${x2.toFixed(1)}" y2="${y2.toFixed(1)}" />`;
      }
      count = 0;
      for (let y = -h; y <= h + 1e-6 && count < 200; y += cell, count += 1) {
        const [x1, y1] = px(-w, y);
        const [x2, y2] = px(w, y);
        body += `<line stroke="var(--border)" stroke-width="1" x1="${x1.toFixed(1)}" y1="${y1.toFixed(1)}" x2="${x2.toFixed(1)}" y2="${y2.toFixed(1)}" />`;
      }
    }
  }
  paths.forEach((path) => {
    const points = path.points || [];
    if (!points.length) return;
    const style = pathStyle(path);
    const dashed = style.dash;
    const stroke = style.stroke;
    if (path.closed === false) {
      let d = "";
      for (let i = 0; i + 1 < points.length; i += 2) {
        const a = px(Number(points[i][0]), Number(points[i][1]));
        const b = px(Number(points[i + 1][0]), Number(points[i + 1][1]));
        d += `M ${a[0].toFixed(1)} ${a[1].toFixed(1)} L ${b[0].toFixed(1)} ${b[1].toFixed(1)} `;
      }
      body += `<path d="${d}" fill="none" stroke="${stroke}" stroke-width="2" ${dashed} />`;
      return;
    }
    const d = points.map((point, index) => {
      const at = px(Number(point[0]), Number(point[1]));
      return `${index === 0 ? "M" : "L"} ${at[0].toFixed(1)} ${at[1].toFixed(1)}`;
    }).join(" ") + " Z";
    body += `<path d="${d}" fill="none" stroke="${stroke}" stroke-width="2.5" ${dashed} />`;
  });
  rings.forEach((ring) => {
    const radius = Number(ring.diameter_cm) / 2 * scale;
    const alt = options.ringing === "alt" && ring.label_alt;
    const label = alt || ring.label_primary || lengthLabel(ring.diameter_cm);
    const stroke = ring.verified === false ? axis : ink;
    const dash = ring.verified === false ? 'stroke-dasharray="6 4"' : "";
    const [lx, ly] = ringLabelPoint(px, Number(ring.diameter_cm) / 2, options.ringing);
    body += `<circle cx="${cx.toFixed(1)}" cy="${cy.toFixed(1)}" r="${radius.toFixed(1)}" fill="none" stroke="${stroke}" stroke-width="2" ${dash} />
      <text fill="${ink}" x="${(lx + 8).toFixed(1)}" y="${(ly - 6).toFixed(1)}">${esc(label)}</text>`;
  });
  if (!rings.length && !paths.length) {
    body += `<text fill="${ink}" x="${cx.toFixed(1)}" y="${cy.toFixed(1)}" text-anchor="middle">${esc(t("target-no-size"))}</text>`;
  }
  pois.forEach((poi, index) => {
    const color = `var(--chart-${index % 6})`;
    const [x, y] = px(Number(poi.windage_cm) || 0, Number(poi.path_cm) || 0);
    const low = px(Number(poi.windage_cm) || 0, Number(poi.mv_low_cm));
    const high = px(Number(poi.windage_cm) || 0, Number(poi.mv_high_cm));
    const left = px(Number(poi.wind_left_cm) || 0, Number(poi.path_cm) || 0);
    const right = px(Number(poi.wind_right_cm) || 0, Number(poi.path_cm) || 0);
    body += `<line stroke="${color}" stroke-width="2" x1="${x.toFixed(1)}" x2="${x.toFixed(1)}" y1="${low[1].toFixed(1)}" y2="${high[1].toFixed(1)}" />
      <line stroke="${color}" stroke-width="2" x1="${left[0].toFixed(1)}" x2="${right[0].toFixed(1)}" y1="${y.toFixed(1)}" y2="${y.toFixed(1)}" />
      <circle cx="${x.toFixed(1)}" cy="${y.toFixed(1)}" r="7" fill="${color}" />`;
    (poi.brackets || []).forEach((item) => {
      const at = px(Number(item.windage_cm) || 0, Number(poi.path_cm) || 0);
      body += `<circle cx="${at[0].toFixed(1)}" cy="${at[1].toFixed(1)}" r="10" fill="none" stroke="${color}" stroke-width="2" />
        <text fill="${ink}" x="${(at[0] + 12).toFixed(1)}" y="${(at[1] - 8).toFixed(1)}">${esc(item.label || "")}</text>`;
    });
  });
  if (options.markCm) {
    const at = px(options.markCm.x, options.markCm.y);
    body += `<circle cx="${at[0].toFixed(1)}" cy="${at[1].toFixed(1)}" r="8" fill="var(--accent)" />
      <text fill="${ink}" x="${(at[0] + 12).toFixed(1)}" y="${(at[1] - 10).toFixed(1)}">${esc(t("lead"))}</text>`;
  }
  (options.measured || []).forEach((mark) => {
    const at = px(Number(mark.x_cm) || 0, Number(mark.y_cm) || 0);
    const count = Number(mark.count) > 1 ? String(mark.count) : "";
    body += `<circle cx="${at[0].toFixed(1)}" cy="${at[1].toFixed(1)}" r="6" fill="none" stroke="var(--warning)" stroke-width="2" />
      <text fill="${ink}" x="${(at[0] + 8).toFixed(1)}" y="${(at[1] - 8).toFixed(1)}">${esc(count)}</text>`;
  });
  const barCm = half > 30 ? 10 : 5;
  const bar0 = px(-barCm / 2, 0);
  const bar1 = px(barCm / 2, 0);
  const step = half > 80 ? 20 : half > 40 ? 10 : 5;
  const axisY = size - pad + 6;
  let ticks = "";
  for (let cm = Math.ceil(-half / step) * step; cm <= half; cm += step) {
    const [x] = px(cm, 0);
    ticks += `<line stroke="${axis}" x1="${x.toFixed(1)}" x2="${x.toFixed(1)}" y1="${(axisY - 8).toFixed(1)}" y2="${axisY.toFixed(1)}" />
      <text fill="${ink}" x="${x.toFixed(1)}" y="${(axisY + 16).toFixed(1)}" text-anchor="middle">${esc(lengthLabel(cm))}</text>`;
  }
  return `<svg class="target-face" viewBox="0 0 ${size} ${size}" role="img" aria-label="${esc(options.label || spec.name || t("nav-targets"))}">
    <rect width="${size}" height="${size}" fill="var(--background)" />
    <line stroke="${axis}" x1="${pad}" x2="${size - pad}" y1="${cy}" y2="${cy}" />
    <line stroke="${axis}" x1="${cx}" x2="${cx}" y1="${pad}" y2="${size - pad}" />
    ${ticks}${body}
    <line stroke="${ink}" stroke-width="3" x1="${bar0[0].toFixed(1)}" x2="${bar1[0].toFixed(1)}" y1="${(size - 36).toFixed(1)}" y2="${(size - 36).toFixed(1)}" />
    <text fill="${ink}" x="${cx}" y="${(size - 16).toFixed(1)}" text-anchor="middle">${esc(lengthLabel(barCm))}</text>
  </svg>`;
}

export function overlayDot(at, color, label) {
  return `<circle cx="${at[0].toFixed(1)}" cy="${at[1].toFixed(1)}" r="6" fill="${color}" />
    <text fill="var(--text)" font-size="12" text-anchor="middle" x="${at[0].toFixed(1)}" y="${(at[1] + 20).toFixed(1)}">${esc(label)}</text>`;
}

export function gridLine(at, c, size, vertical) {
  if (vertical) return `<line stroke="var(--border)" stroke-width="1" x1="${at.toFixed(1)}" x2="${at.toFixed(1)}" y1="0" y2="${size}" />`;
  return `<line stroke="var(--border)" stroke-width="1" y1="${at.toFixed(1)}" y2="${at.toFixed(1)}" x1="0" x2="${size}" />`;
}

export function holdMarks(scene, px, showHold, t) {
  if (!showHold) return "";
  const bits = [];
  const wind = Number(scene.windage_mrad) || 0;
  const lead = Number(scene.lead_mrad) || 0;
  if (Math.abs(wind) > 0.02) bits.push(overlayDot(px(wind, 0), "var(--chart-1)", t("reticle-wind-dot")));
  if (Math.abs(lead) > 0.02) bits.push(overlayDot(px(lead, 0), "var(--chart-2)", t("reticle-lead-point")));
  return bits.join("");
}

export function markSvg(mark, px, pxPerMrad) {
  const ink = "var(--text)";
  const scale = pxPerMrad || 20;
  if (mark.kind === "line") {
    const a = px(mark.x1, mark.y1);
    const b = px(mark.x2, mark.y2);
    const width = Math.max(1, Math.min(8, Math.abs(mark.weight || 0.04) * scale));
    return `<line stroke="${ink}" stroke-width="${width.toFixed(2)}" stroke-linecap="round" x1="${a[0].toFixed(1)}" y1="${a[1].toFixed(1)}" x2="${b[0].toFixed(1)}" y2="${b[1].toFixed(1)}" />`;
  }
  if (mark.kind === "hash") {
    const angle = Number(mark.angle || 0) * Math.PI / 180;
    const len = Number(mark.length || 0.2) / 2;
    const a = px(mark.x - Math.cos(angle) * len, mark.y - Math.sin(angle) * len);
    const b = px(mark.x + Math.cos(angle) * len, mark.y + Math.sin(angle) * len);
    return `<line stroke="${ink}" stroke-width="1.5" x1="${a[0].toFixed(1)}" y1="${a[1].toFixed(1)}" x2="${b[0].toFixed(1)}" y2="${b[1].toFixed(1)}" />`;
  }
  if (mark.kind === "dot" || mark.kind === "circle") {
    const at = px(mark.x, mark.y);
    const radius = Math.max(1, Number(mark.diameter || 0.2) / 2 * scale);
    const fill = mark.kind === "dot" ? `fill="${ink}"` : `fill="none"`;
    return `<circle cx="${at[0].toFixed(1)}" cy="${at[1].toFixed(1)}" r="${radius.toFixed(1)}" ${fill} stroke="${ink}" stroke-width="1.5" />`;
  }
  if (mark.kind === "polyline") {
    const d = (mark.points || []).map((point, index) => {
      const at = px(point[0], point[1]);
      return `${index === 0 ? "M" : "L"} ${at[0].toFixed(1)} ${at[1].toFixed(1)}`;
    }).join(" ");
    return `<path d="${d}${mark.closed ? " Z" : ""}" fill="none" stroke="${ink}" stroke-width="1.5" />`;
  }
  if (mark.kind === "text") {
    const at = px(mark.x, mark.y);
    return `<text fill="${ink}" x="${at[0].toFixed(1)}" y="${at[1].toFixed(1)}">${esc(mark.text || "")}</text>`;
  }
  return "";
}

export function targetMarks(spec, to, ringing, showSilhouette) {
  let body = "";
  (spec.paths || []).forEach((path) => {
    if (!showSilhouette && path.role === "silhouette") return;
    const points = path.points || [];
    if (!points.length) return;
    const stroke = path.placeholder ? "var(--warning)" : "var(--text)";
    const dash = path.placeholder ? 'stroke-dasharray="8 5"' : "";
    if (path.closed === false) {
      let d = "";
      for (let i = 0; i + 1 < points.length; i += 2) {
        const a = to(Number(points[i][0]), Number(points[i][1]));
        const b = to(Number(points[i + 1][0]), Number(points[i + 1][1]));
        d += `M ${a[0].toFixed(1)} ${a[1].toFixed(1)} L ${b[0].toFixed(1)} ${b[1].toFixed(1)} `;
      }
      body += `<path d="${d}" fill="none" stroke="${stroke}" stroke-width="1.5" ${dash} />`;
      return;
    }
    const d = points.map((point, index) => {
      const at = to(Number(point[0]), Number(point[1]));
      return `${index === 0 ? "M" : "L"} ${at[0].toFixed(1)} ${at[1].toFixed(1)}`;
    }).join(" ") + " Z";
    body += `<path d="${d}" fill="none" stroke="${stroke}" stroke-width="1.75" ${dash} />`;
  });
  (spec.rings || []).forEach((ring, index) => {
    const radius = Number(ring.diameter_cm) / 2;
    const turn = ringing === "alt" ? 0 : (-Math.PI / 3) - index * 0.55;
    const edge = to(Math.cos(turn) * radius, Math.sin(turn) * radius);
    const centre = to(0, 0);
    const r = Math.hypot(edge[0] - centre[0], edge[1] - centre[1]);
    const label = (ringing === "alt" && ring.label_alt) || ring.label_primary || "";
    body += `<circle cx="${centre[0].toFixed(1)}" cy="${centre[1].toFixed(1)}" r="${r.toFixed(1)}" fill="none" stroke="var(--text)" stroke-width="1.5" />`;
    if (label) body += `<text fill="var(--text)" font-size="12" x="${(edge[0] + 6).toFixed(1)}" y="${(edge[1] + 4).toFixed(1)}">${esc(label)}</text>`;
  });
  return body;
}

export function reticleSvg(scene, state, t) {
  const size = Number(scene.viewport_px) || 1000;
  const c = size / 2;
  const px = (x, y) => [c + x * scene.px_per_mrad, c - y * scene.px_per_mrad];
  const stepTrue = Math.abs(Number(scene.nominal_one_true_mrad) || 1) * (Number(state.snap) || 1);
  const stepPx = stepTrue * Number(scene.px_per_mrad);
  let grid = "";
  if (stepPx >= 12 && stepPx < size) {
    for (let at = c + stepPx; at < size; at += stepPx) {
      const mirror = 2 * c - at;
      grid += gridLine(at, c, size, true);
      if (mirror > 0 && Math.abs(mirror - at) > 0.5) grid += gridLine(mirror, c, size, true);
    }
    for (let at = c + stepPx; at < size; at += stepPx) {
      const mirror = 2 * c - at;
      grid += gridLine(at, c, size, false);
      if (mirror > 0 && Math.abs(mirror - at) > 0.5) grid += gridLine(mirror, c, size, false);
    }
  }
  let marks = "";
  (scene.elements || []).forEach((mark) => { marks += markSvg(mark, px, scene.px_per_mrad); });
  let target = "";
  if (scene.target) {
    const aim = scene.aim_mrad || { x: 0, y: 0 };
    const cm = Number(scene.cm_per_mrad) || 1;
    const to = (x, y) => px(x / cm + aim.x, y / cm + aim.y);
    target = targetMarks(scene.target, to, state.ringing, state.showSilhouette);
  }
  const centre = `<line stroke="var(--accent)" stroke-width="1.5" x1="${(c - 12).toFixed(1)}" x2="${(c + 12).toFixed(1)}" y1="${c}" y2="${c}" />
    <line stroke="var(--accent)" stroke-width="1.5" y1="${(c - 12).toFixed(1)}" y2="${(c + 12).toFixed(1)}" x1="${c}" x2="${c}" />
    <text fill="var(--text)" x="16" y="28">${esc(t(state.showHold ? "reticle-hold-point" : "reticle-centre"))}</text>`;
  const overlays = holdMarks(scene, px, state.showHold, t);
  return `<svg class="reticle" viewBox="0 0 ${size} ${size}" role="img" aria-label="${esc(t("reticle-title"))}">
    <rect width="${size}" height="${size}" fill="var(--background)" />
    ${grid}${target}${marks}${centre}${overlays}
  </svg>`;
}

export function svgPoint(svg, event) {
  const matrix = svg.getScreenCTM();
  const point = svg.createSVGPoint();
  point.x = event.clientX;
  point.y = event.clientY;
  if (!matrix) return point;
  return point.matrixTransform(matrix.inverse());
}
