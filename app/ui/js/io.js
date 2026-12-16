// Browser & Tauri I/O helpers: invoke wrapper, base64 file reading, downloads, CSS colors.

export async function call(command, args) {
  if (!window.__TAURI__ || !window.__TAURI__.core) {
    throw new Error("This window is not running inside Holdover.");
  }
  // Argument names are camelCase. Tauri 2 renames bytes_base64 to bytesBase64.
  // Fields inside body stay snake_case; that object is the library JSON.
  return window.__TAURI__.core.invoke(command, args || {});
}

export function readFileBase64(file) {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => {
      const text = String(reader.result || "");
      const comma = text.indexOf(",");
      resolve(comma >= 0 ? text.slice(comma + 1) : text);
    };
    reader.onerror = () => reject(reader.error || new Error("bundle-corrupt"));
    reader.readAsDataURL(file);
  });
}

export function downloadText(name, text, type) {
  const blob = new Blob([text], { type });
  const url = URL.createObjectURL(blob);
  const link = document.createElement("a");
  link.href = url;
  link.download = name;
  link.click();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

export function downloadBase64(name, encoded) {
  const raw = atob(encoded);
  const bytes = new Uint8Array(raw.length);
  for (let i = 0; i < raw.length; i += 1) bytes[i] = raw.charCodeAt(i);
  const blob = new Blob([bytes], { type: "application/pdf" });
  const url = URL.createObjectURL(blob);
  const link = document.createElement("a");
  link.href = url;
  link.download = name;
  link.click();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

function svgStyleText() {
  const vars = [
    "--background", "--surface", "--text", "--text-secondary", "--border",
    "--accent", "--warning", "--error", "--ok", "--font-ui", "--font-num",
    "--chart-0", "--chart-1", "--chart-2", "--chart-3", "--chart-4", "--chart-5",
  ];
  const style = typeof document !== "undefined" && document.documentElement
    ? getComputedStyle(document.documentElement)
    : null;
  const decls = vars
    .map((name) => {
      const value = style ? style.getPropertyValue(name).trim() : "";
      return value ? `${name}: ${value};` : "";
    })
    .filter(Boolean)
    .join(" ");
  const font = (style && style.getPropertyValue("--font-ui").trim()) || "sans-serif";
  return `:root { ${decls} }
    svg { background: var(--background, #ffffff); color: var(--text, #111111); font-family: ${font}; }
    .frame, .grid { stroke: var(--border, #cccccc); stroke-width: 1; }
    .zero { stroke: var(--text-secondary, #666666); stroke-width: 1.25; stroke-dasharray: 4 3; }
    .band, .zone { stroke: var(--warning, #d4763a); stroke-width: 1.5; stroke-dasharray: 6 4; }
    text, .tick, .zero-label { fill: var(--text-secondary, #555555); font-size: 12px; font-family: ${font}; }
    .cursor { stroke: var(--accent, #d4763a); stroke-width: 1.25; }
    .transonic { fill: var(--warning, #d4763a); opacity: 0.16; }
    .impact .tick-mark { stroke: var(--border, #cccccc); stroke-width: 1; }`;
}

export function styledSvgClone(svg) {
  const clone = svg.cloneNode(true);
  clone.setAttribute("xmlns", "http://www.w3.org/2000/svg");
  const styleEl = document.createElementNS("http://www.w3.org/2000/svg", "style");
  styleEl.textContent = svgStyleText();
  clone.insertBefore(styleEl, clone.firstChild);
  return clone;
}

export function downloadSvg(name) {
  const host = document.getElementById("chart-body") || document.getElementById("impact-body");
  if (!host) return;
  const svgs = [...host.querySelectorAll("svg")];
  if (!svgs.length) return;
  const serializer = new XMLSerializer();
  if (svgs.length === 1) {
    const clone = styledSvgClone(svgs[0]);
    downloadText(name, serializer.serializeToString(clone), "image/svg+xml");
    return;
  }
  let y = 0;
  let maxW = 0;
  const parts = svgs.map((node) => {
    const box = node.viewBox && node.viewBox.baseVal;
    const w = (box && box.width) || node.clientWidth || 640;
    const h = (box && box.height) || node.clientHeight || 286;
    maxW = Math.max(maxW, w);
    const clone = node.cloneNode(true);
    clone.setAttribute("x", "0");
    clone.setAttribute("y", String(y));
    clone.setAttribute("width", String(w));
    clone.setAttribute("height", String(h));
    y += h + 16;
    return serializer.serializeToString(clone);
  });
  const totalH = Math.max(1, y - 16);
  const styleBlock = `<style>${svgStyleText()}</style>`;
  downloadText(
    name,
    `<svg xmlns="http://www.w3.org/2000/svg" width="${maxW}" height="${totalH}" viewBox="0 0 ${maxW} ${totalH}">${styleBlock}${parts.join("")}</svg>`,
    "image/svg+xml",
  );
}

export function downloadPng(name, selector) {
  const svg = document.querySelector(selector || "#chart-body svg");
  if (!svg) return;
  const xml = new XMLSerializer().serializeToString(styledSvgClone(svg));
  const blob = new Blob([xml], { type: "image/svg+xml" });
  const url = URL.createObjectURL(blob);
  const image = new Image();
  image.onload = () => {
    const canvas = document.createElement("canvas");
    const box = svg.viewBox.baseVal;
    canvas.width = Math.max(1, box.width || svg.clientWidth || 800);
    canvas.height = Math.max(1, box.height || svg.clientHeight || 400);
    const context = canvas.getContext("2d");
    const bg = cssColor("--background");
    context.fillStyle = bg && bg !== "currentColor" ? bg : "#ffffff";
    context.fillRect(0, 0, canvas.width, canvas.height);
    context.drawImage(image, 0, 0, canvas.width, canvas.height);
    URL.revokeObjectURL(url);
    const link = document.createElement("a");
    link.href = canvas.toDataURL("image/png");
    link.download = name;
    link.click();
  };
  image.onerror = () => {
    URL.revokeObjectURL(url);
  };
  image.src = url;
}

export function cssColor(name) {
  return getComputedStyle(document.documentElement).getPropertyValue(name).trim() || "currentColor";
}
