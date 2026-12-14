// Group-analysis state, HTML rendering, and canvas drawing helpers.
import { esc } from "./format.js";
import { cssColor } from "./io.js";
import { formatLocal } from "./units.js";

export function freshGroup() {
  return {
    id: "",
    label: "Group",
    shotAt: "",
    distanceText: "100",
    distanceUnit: "",
    profileId: "",
    loadId: "",
    chronoId: "",
    targetId: "",
    ringing: "primary",
    notes: "",
    expectedShots: "5",
    measure: "centres",
    diameterText: "7.82",
    diameterUnit: "mm",
    knownText: "200",
    knownUnit: "mm",
    keepLocation: false,
    latitude: null,
    longitude: null,
    photo: null,
    image: null,
    mode: "four",
    corners: [],
    widthText: "200",
    heightText: "280",
    useCentre: true,
    poa: null,
    holes: [],
    activeHole: 0,
    tool: "corners",
    tab: "calibrate",
    zoom: 1,
    panX: 0,
    panY: 0,
    threshold: 90,
    analysis: null,
    notice: "",
    error: "",
    drag: null,
    view: null,
  };
}

export function pointObject(value) {
  if (!value) return null;
  if (Array.isArray(value) && value.length >= 2) return { x: Number(value[0]), y: Number(value[1]) };
  if (Number.isFinite(Number(value.x)) && Number.isFinite(Number(value.y))) return { x: Number(value.x), y: Number(value.y) };
  return null;
}

export function groupFromRecord(record, currentUnits) {
  const state = freshGroup();
  const calibration = record.calibration || {};
  state.id = record.id || "";
  state.label = record.label || "Group";
  state.shotAt = record.shot_at || "";
  state.distanceText = Number.isFinite(Number(record.distance_m)) ? formatLocal(Number(record.distance_m), "length", currentUnits.length) : "100";
  state.distanceUnit = currentUnits.length;
  state.profileId = record.profile_id || "";
  state.loadId = record.load_id || "";
  state.chronoId = record.chrono_id || "";
  state.targetId = record.target_id || "";
  state.ringing = record.ringing === "alt" ? "alt" : "primary";
  state.notes = record.notes || "";
  state.expectedShots = String(record.expected_shots || 1);
  state.measure = record.measure === "edges" ? "edges" : "centres";
  if (Number.isFinite(Number(record.bullet_diameter_mm))) {
    state.diameterText = formatLocal(Number(record.bullet_diameter_mm) / 1000, "length", currentUnits.small);
    state.diameterUnit = currentUnits.small;
  }
  state.keepLocation = !!record.keep_location;
  state.latitude = record.latitude == null ? null : record.latitude;
  state.longitude = record.longitude == null ? null : record.longitude;
  state.photo = record.photo || null;
  state.mode = calibration.mode === "two" || calibration.mode === "two-point" ? "two" : "four";
  state.corners = (calibration.image_points || []).map((point) => ({ x: Number(point.x), y: Number(point.y) }));
  state.widthText = calibration.width_mm ? String(calibration.width_mm) : "200";
  state.heightText = calibration.height_mm ? String(calibration.height_mm) : "280";
  if (Number.isFinite(Number(calibration.known_mm))) {
    state.knownText = formatLocal(Number(calibration.known_mm) / 1000, "length", currentUnits.small);
    state.knownUnit = currentUnits.small;
  }
  state.useCentre = !!record.use_rectangle_centre;
  state.poa = pointObject(record.poa_image);
  state.holes = (record.holes || []).map((hole) => ({
    image: pointObject(hole.image) || { x: 0, y: 0 },
    count: Math.min(12, Math.max(1, Number(hole.count) || 1)),
  }));
  state.analysis = record.analysis || null;
  return state;
}

export function groupShotCount(state) {
  return (state.holes || []).reduce((sum, hole) => sum + (Number(hole.count) || 1), 0);
}

export function scoreText(score, t) {
  if (!score || score.available === false) {
    if (score && score.reason) return t("group-" + score.reason);
    return t("group-score-none");
  }
  if (score.total == null) return t("group-rings-without-points");
  const shots = (score.shots || []).map((shot) => shot.miss ? t("group-score-none") : (shot.label || "")).join(" ");
  const possible = score.possible == null ? "" : ` / ${score.possible}`;
  return `${score.total}${possible}${shots ? " · " + shots : ""}`;
}

export function groupBlocked(state, t) {
  const analysis = state.analysis;
  if (!analysis) return t("group-corners-hint");
  if (analysis.reason) return t("group-reason-" + analysis.reason);
  if (!analysis.can_save) {
    if (!state.distanceText) return t("group-reason-distance");
    return t("group-reason-count");
  }
  return t("group-ready");
}

export function groupResultsHtml(state, smallUnit, t) {
  const analysis = state.analysis;
  const stats = analysis && analysis.stats;
  if (!stats) return `<p class="ho-hint">${esc(groupBlocked(state, t))}</p>`;
  const linear = (mm) => `${formatLocal(Number(mm) / 1000, "length", smallUnit)} ${smallUnit}`;
  const angle = (mrad, moa) => (Number.isFinite(Number(mrad)) ? `${Number(mrad).toFixed(2)} mrad · ${Number(moa).toFixed(2)} MOA` : t("missing-not-set"));
  const score = scoreText(analysis.score, t);
  const warnings = (analysis.warnings || []).map((code) => t("group-warn-" + code)).filter((item) => item).join(" · ");
  const notes = analysis.score && analysis.score.notes ? analysis.score.notes.map((code) => t("group-" + code)).join(" · ") : "";
  const kv = (label, value) => `<dt>${esc(label)}</dt><dd>${esc(value)}</dd><span class="ho-unit"></span>`;
  return `<h3>${esc(t("group-offset"))}</h3>
    <p class="big">${esc(stats.horizontal || t("missing-not-set"))} <small>${esc(linear(stats.reported_offset_x_mm))} · ${esc(angle(stats.offset_x_mrad, stats.offset_x_moa))}</small></p>
    <p class="big">${esc(stats.vertical || t("missing-not-set"))} <small>${esc(linear(stats.reported_offset_y_mm))} · ${esc(angle(stats.offset_y_mrad, stats.offset_y_moa))}</small></p>
    <dl class="ho-kv">
      ${kv(t("group-shots"), String(analysis.shot_count || stats.n))}
      ${kv(t("group-es"), `${linear(stats.reported_extreme_spread_mm)} · ${angle(stats.es_mrad, stats.es_moa)}`)}
      ${kv(t("group-mr"), linear(stats.reported_mean_radius_mm))}
      ${kv(t("group-score"), score)}
      ${stats.cep_mm == null ? "" : kv(t("group-cep"), linear(stats.cep_mm))}
      ${kv(t("group-sd"), linear(stats.radial_sd_mm))}
    </dl>
    ${warnings ? `<p class="ho-hint">${esc(warnings)}</p>` : ""}
    ${notes ? `<p class="ho-hint">${esc(notes)}</p>` : ""}`;
}

export function groupAimImage(state) {
  if (state.mode === "four" && state.useCentre) return pointObject(state.analysis && state.analysis.poa_image);
  return state.poa;
}

export function imageToScreen(point, view) {
  return { x: view.ox + point.x * view.scale, y: view.oy + point.y * view.scale };
}

export function nearestMarker(state, image) {
  const view = state.view;
  if (!view) return null;
  let best = null;
  let bestPx = 16;
  const click = imageToScreen(image, view);
  const consider = (kind, index, point) => {
    if (!point) return;
    const at = imageToScreen(point, view);
    const dist = Math.hypot(at.x - click.x, at.y - click.y);
    if (dist < bestPx) {
      bestPx = dist;
      best = { kind, index };
    }
  };
  state.corners.forEach((point, index) => consider("corner", index, point));
  state.holes.forEach((hole, index) => consider("hole", index, hole.image));
  if (!(state.mode === "four" && state.useCentre)) consider("aim", 0, state.poa);
  return best;
}

export function markRing(ctx, at, radius, stroke, text, label) {
  ctx.beginPath();
  ctx.arc(at.x, at.y, radius, 0, Math.PI * 2);
  ctx.strokeStyle = stroke;
  ctx.lineWidth = 2;
  ctx.stroke();
  if (label) {
    ctx.fillStyle = text;
    ctx.font = "12px sans-serif";
    ctx.fillText(label, at.x + radius + 2, at.y - 2);
  }
}

export function markCross(ctx, at, size, stroke) {
  ctx.strokeStyle = stroke;
  ctx.lineWidth = 2;
  ctx.beginPath();
  ctx.moveTo(at.x - size, at.y);
  ctx.lineTo(at.x + size, at.y);
  ctx.moveTo(at.x, at.y - size);
  ctx.lineTo(at.x, at.y + size);
  ctx.stroke();
}

export function paintGroupCanvas(canvas, state, t) {
  if (!canvas) return;
  const rect = canvas.getBoundingClientRect();
  if (rect.width < 2 || rect.height < 2) return;
  const dpr = window.devicePixelRatio || 1;
  const pixelWidth = Math.max(1, Math.floor(rect.width * dpr));
  const pixelHeight = Math.max(1, Math.floor(rect.height * dpr));
  if (canvas.width !== pixelWidth || canvas.height !== pixelHeight) {
    canvas.width = pixelWidth;
    canvas.height = pixelHeight;
  }
  const ctx = canvas.getContext("2d");
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.fillStyle = cssColor("--surface");
  ctx.fillRect(0, 0, rect.width, rect.height);
  const img = state.image;
  if (!img || !img.complete || !img.naturalWidth) {
    ctx.fillStyle = cssColor("--text-secondary");
    ctx.font = "14px sans-serif";
    ctx.fillText(t("group-canvas-wait"), 12, 24);
    return;
  }
  const fit = Math.min(rect.width / img.naturalWidth, rect.height / img.naturalHeight);
  const scale = fit * (state.zoom || 1);
  const ox = (rect.width - img.naturalWidth * scale) / 2 + (state.panX || 0);
  const oy = (rect.height - img.naturalHeight * scale) / 2 + (state.panY || 0);
  state.view = { scale, ox, oy };
  ctx.drawImage(img, ox, oy, img.naturalWidth * scale, img.naturalHeight * scale);
  const accent = cssColor("--accent");
  const text = cssColor("--text");
  const focus = cssColor("--focus");
  const warning = cssColor("--warning");
  state.corners.forEach((point, index) => markRing(ctx, imageToScreen(point, state.view), 8, accent, text, String(index + 1)));
  const aim = groupAimImage(state);
  if (aim) markCross(ctx, imageToScreen(aim, state.view), 9, focus);
  state.holes.forEach((hole) => markRing(ctx, imageToScreen(hole.image, state.view), 6, warning, text, hole.count > 1 ? String(hole.count) : ""));
}
