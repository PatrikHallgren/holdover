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

export function downloadSvg(name) {
  const host = document.getElementById("chart-body") || document.getElementById("impact-body");
  if (!host) return;
  const svgs = [...host.querySelectorAll("svg")];
  if (!svgs.length) return;
  const serializer = new XMLSerializer();
  if (svgs.length === 1) {
    const clone = svgs[0].cloneNode(true);
    clone.setAttribute("xmlns", "http://www.w3.org/2000/svg");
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
  downloadText(
    name,
    `<svg xmlns="http://www.w3.org/2000/svg" width="${maxW}" height="${totalH}" viewBox="0 0 ${maxW} ${totalH}">${parts.join("")}</svg>`,
    "image/svg+xml",
  );
}

export function downloadPng(name, selector) {
  const svg = document.querySelector(selector || "#chart-body svg");
  if (!svg) return;
  const xml = new XMLSerializer().serializeToString(svg);
  const blob = new Blob([xml], { type: "image/svg+xml" });
  const url = URL.createObjectURL(blob);
  const image = new Image();
  image.onload = () => {
    const canvas = document.createElement("canvas");
    const box = svg.viewBox.baseVal;
    canvas.width = Math.max(1, box.width || svg.clientWidth || 800);
    canvas.height = Math.max(1, box.height || svg.clientHeight || 400);
    const context = canvas.getContext("2d");
    context.fillStyle = "#ffffff";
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
