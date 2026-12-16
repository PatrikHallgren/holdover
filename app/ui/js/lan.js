// LAN / Tailscale phone-sync pairing and preview HTML rendering helpers.
import { esc, tFrom, tfFrom } from "./format.js";

function resolveStrings(deps) {
  if (!deps) return { t: (k) => k, tf: (k) => k };
  if (typeof deps === "function") return { t: deps, tf: (k, v) => tfFrom(null, deps(k), v) };
  if (deps.t && deps.tf) return deps;
  const strings = deps.strings || deps;
  return {
    t: (k) => tFrom(strings, k),
    tf: (k, v) => tfFrom(strings, k, v),
  };
}

// qrcode 0.14 starts the picture with <?xml ...?>. A check for "<svg" at the
// first character drops the picture and leaves only the text.
export function pairingSvg(raw) {
  let text = String(raw || "").replace(/^\uFEFF/, "").trim();
  text = text.replace(/^<\?xml\b[^?]*\?>\s*/i, "");
  text = text.replace(/^<!doctype\b[^>]*>\s*/i, "");
  if (!/^<svg\b[^>]*>[\s\S]*<\/svg>$/i.test(text)) return "";
  if ((text.match(/<svg\b/gi) || []).length !== 1) return "";
  if (/<script\b|<\/script|foreignObject|<\?|<!|javascript:|on[a-z]+\s*=/i.test(text)) return "";
  const tags = text.match(/<\/?[a-zA-Z0-9:-]+/g) || [];
  const names = tags.map((tag) => tag.replace(/^<\/?/, "").toLowerCase());
  if (names.some((name) => name !== "svg" && name !== "rect" && name !== "path")) return "";
  return text;
}

export function lanNow() {
  return Math.floor(Date.now() / 1000);
}

export function lanClock(unix) {
  const date = new Date(Number(unix) * 1000);
  const pad = (value) => String(value).padStart(2, "0");
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}`;
}

export function lanExpiryLine(expires, nowSec, deps) {
  const { t, tf } = resolveStrings(deps);
  const left = Number(expires) - Number(nowSec);
  if (!(Number(expires) > 0) || left <= 0) return t("lan-pair-expired");
  const minutes = Math.max(1, Math.ceil(left / 60));
  return tf("lan-expires", { time: lanClock(expires), minutes });
}

export function lanMessageFor(view, deps) {
  const { t } = resolveStrings(deps);
  const code = view && view.code;
  if (!code) return (view && view.mode === "done") ? t("lan-applied") : "";
  const key = "lan-" + String(code).replace(/_/g, "-");
  const text = t(key);
  let message = text === key ? String(code) : text;
  const detail = view && view.detail ? String(view.detail) : "";
  if (detail) message += " " + detail;
  return message;
}

export function lanStatusText(view, deps) {
  const { t, tf } = resolveStrings(deps);
  const current = view || {};
  if (current.mode === "done" && !current.code) return t("lan-applied");
  const failure = lanMessageFor(current, { t, tf });
  if (failure) return failure;
  if (current.mode === "joining") return t(current.message === "awaiting" ? "lan-awaiting" : "lan-reaching");
  if (current.mode === "paired") return tf("lan-paired", { name: current.message || "" });
  if (current.message === "sync-reaching") return t("lan-sync-reaching");
  if (current.message === "sync-serving") return t("lan-sync-serving");
  if (current.message === "sync-applying") return t("lan-sync-applying");
  if (current.mode === "listen") return "";
  if (current.message === "reading") return t("lan-reading");
  if (current.message === "photo-ready") return t("lan-photo-ready");
  return "";
}

export function lanSelf(view, deps) {
  const { t, tf } = resolveStrings(deps);
  const tails = (view && view.tailscale) || [];
  const port = String((view && view.listen_port) || 43720);
  if (!tails.length) {
    const key = view && view.tailscale_ipv6 ? "lan-tailscale-ipv6" : "lan-no-tailscale";
    return `<p class="error" role="alert" data-lan-self>${esc(t(key))}</p>`;
  }
  if (!(view && view.listening)) return "";
  const name = (view && view.name) || "";
  const where = name ? name + "/" + tails.join(", ") : tails.join(", ");
  return `<p class="ho-hint" data-lan-self>${esc(tf("lan-ready", { where, port }))}</p>`;
}

export function lanErrorCode(text) {
  const raw = String(text || "");
  const match = raw.match(/[a-z0-9-]+/);
  return (match ? match[0] : raw).replace(/^lan-/, "");
}

export function lanStatusBlock(view, deps) {
  const resolved = resolveStrings(deps);
  const text = lanStatusText(view, resolved);
  if (!text) return "";
  const failure = view && view.mode !== "done" && lanMessageFor(view, resolved);
  const role = failure ? "alert" : "status";
  return `<p class="${failure ? "error" : "ho-hint"}" data-lan-status="${role}" role="${role}">${esc(text)}</p>`;
}

export function lanLiveCode(fieldValue) {
  return String(fieldValue == null ? "" : fieldValue).trim();
}

export function lanMergeStatus(hub, hold) {
  const next = Object.assign({}, hub || {});
  if (!hold || !hold.token) return next;
  if (next.code || next.message || next.mode === "joining" || next.mode === "paired") return next;
  if (hold.kind === "code") next.code = hold.token;
  else next.message = hold.token;
  return next;
}

export function lanPairCard(view, nowSec, deps) {
  const resolved = resolveStrings(deps);
  const { t } = resolved;
  const current = view || {};
  const url = String(current.offer_url || "");
  const svg = pairingSvg(current.offer_svg);
  const expires = Number(current.expires) || 0;
  const now = Number(nowSec) || 0;
  const failure = current.mode === "done" ? "" : lanMessageFor(current, resolved);
  const expired = current.code === "pair-expired" || (url && expires > 0 && now >= expires);
  if (expired) {
    return `<section class="ho-pair" aria-labelledby="lan-qr-title"><h2 id="lan-qr-title">${esc(t("lan-qr"))}</h2><p class="error" role="alert">${esc(failure || t("lan-pair-expired"))}</p></section>`;
  }
  if (!url && !svg) return "";
  const picture = svg
    ? `<div class="ho-qr"><img class="pair-qr-img" src="data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}" alt="${esc(t("lan-qr"))}" /></div>`
    : `<p class="error" role="alert">${esc(t("lan-qr-failed"))}</p>`;
  const alert = failure ? `<p class="error" role="alert">${esc(failure)}</p>` : "";
  const expiry = expires
    ? `<p class="ho-hint" id="lan-expiry">${esc(lanExpiryLine(expires, now, resolved))}</p>`
    : `<p class="ho-hint" id="lan-expiry">${esc(t("lan-pair-tip"))}</p>`;
  const fallback = url
    ? `<div class="ho-field"><div class="head"><label for="lan-offer-text">${esc(t("lan-text-code"))}</label></div><p class="ho-hint">${esc(t("lan-text-fallback"))}</p><textarea id="lan-offer-text" class="ho-pair-fallback" readonly rows="3" spellcheck="false" autocomplete="off">${esc(url)}</textarea></div><button type="button" class="ho-btn" id="lan-copy-code">${esc(t("lan-copy"))}</button>`
    : "";
  return `<section class="ho-pair" aria-labelledby="lan-qr-title"><h2 id="lan-qr-title">${esc(t("lan-qr"))}</h2>${expiry}${alert}${picture}${fallback}</section>`;
}

function own(obj, key) {
  return obj != null && Object.prototype.hasOwnProperty.call(obj, key) ? obj[key] : undefined;
}

export function lanChoiceReady(row, lanChoices) {
  const choice = own(lanChoices, row.id);
  if (!choice) return false;
  if ((row.conflicts || []).length) {
    return (row.conflicts || []).every((field) => !!own(choice.fields, field.field));
  }
  return !!choice.choice;
}

export function lanRail(state, deps) {
  const resolved = resolveStrings(deps);
  const { t } = resolved;
  const view = (state && state.lan) || {};
  const lanName = (state && state.lanName) || "";
  const lanCode = (state && state.lanCode) || "";
  const lanHost = (state && state.lanHost) || "";
  const lanInclude = !!(state && state.lanInclude);
  const peers = (view.peers || []).map((peer) => `<li><span>${esc(peer.name || peer.device_id || "")}</span> <button type="button" class="ho-btn" data-lan-use="${esc(peer.spki)}">${esc(t("lan-sync"))}</button> <button type="button" class="ho-btn" data-lan-forget="${esc(peer.spki)}">${esc(t("lan-forget"))}</button></li>`).join("");
  const pending = view.pending_name
    ? `<p>${esc(t("lan-pending"))}: ${esc(view.pending_name)}</p>
       <p class="ho-hint">${esc(t("lan-fingerprint"))}: ${esc(view.pending_fingerprint || "")}</p>
       <div class="btnrow">
         <button type="button" class="ho-btn primary" id="lan-accept">${esc(t("lan-accept"))}</button>
         <button type="button" class="ho-btn" id="lan-reject">${esc(t("lan-reject"))}</button>
       </div>`
    : "";
  return `${pending}
    ${lanSelf(view, resolved)}
    ${lanStatusBlock(view, resolved)}
    ${peers ? `<section class="ho-peers"><h3>${esc(t("lan-peers"))}</h3><ul class="ho-list">${peers}</ul></section>` : ""}
    <div class="ho-field"><div class="head"><label for="lan-name">${esc(t("lan-name"))}</label></div>
      <input id="lan-name" value="${esc(lanName || view.name || "")}" maxlength="40" title="${esc(t("lan-name-tip"))}" />
    </div>
    <button type="button" class="ho-btn" id="lan-save-name" title="${esc(t("lan-name-tip"))}">${esc(t("lan-save-name"))}</button>
    <button type="button" class="ho-btn primary" id="lan-pair" title="${esc(t("lan-pair-tip"))}">${esc(t("lan-pair"))}</button>
    ${view.offer_url && pairingSvg(view.offer_svg) ? `<p class="ho-hint">${esc(t("lan-code-shown"))}</p>` : ""}
    <div class="ho-field"><div class="head"><label for="lan-code">${esc(t("lan-code"))}</label></div>
      <input id="lan-code" value="${esc(lanCode)}" title="${esc(t("lan-code-tip"))}" />
    </div>
    <button type="button" class="ho-btn" id="lan-join">${esc(t("lan-join"))}</button>
    <div class="ho-field" title="${esc(t("lan-photo-tip"))}"><div class="head"><label id="lan-photo-label">${esc(t("lan-photo"))}</label></div>
      <p class="ho-hint">${esc(t("lan-photo-tip"))}</p>
      <div class="btnrow">
        <button type="button" class="ho-btn" id="lan-photo-open">${esc(t("lan-photo-choose"))}</button>
        <button type="button" class="ho-btn" id="lan-photo-camera">${esc(t("lan-photo-camera"))}</button>
      </div>
      <input id="lan-photo" class="ho-file-hidden" type="file" accept="image/jpeg,image/png,.jpg,.jpeg,.png" aria-labelledby="lan-photo-label" />
      <input id="lan-photo-capture" class="ho-file-hidden" type="file" accept="image/*" capture="environment" aria-label="${esc(t("lan-photo-camera"))}" />
    </div>
    <div class="ho-field"><div class="head"><label for="lan-host">${esc(t("lan-address"))}</label></div>
      <input id="lan-host" value="${esc(lanHost)}" title="${esc(t("lan-address-tip"))}" />
    </div>
    <label class="ho-check"><input type="checkbox" id="lan-include" title="${esc(t("lan-include-tip"))}" ${lanInclude ? "checked" : ""} /> ${esc(t("lan-include"))}</label>
    ${view.mode === "preview" ? "" : `<button type="button" class="ho-btn" id="lan-stop">${esc(t("lan-stop"))}</button>`}`;
}

export function lanPreviewActions(state, deps) {
  const { t } = resolveStrings(deps);
  const lan = state && state.lan;
  const lanChoices = (state && state.lanChoices) || {};
  const rows = (lan && lan.preview && lan.preview.rows) || [];
  const unresolved = rows.some((row) => row.status === "conflict" && !lanChoiceReady(row, lanChoices));
  return `<button type="button" class="ho-btn" id="lan-stop">${esc(t("lan-stop"))}</button>
    <button type="button" class="ho-btn primary" id="lan-apply" title="${esc(t("lan-apply-tip"))}" ${unresolved ? "disabled" : ""}>${esc(t("lan-apply"))}</button>`;
}

export function lanMain(state, deps) {
  const resolved = resolveStrings(deps);
  const { t } = resolved;
  const lan = state && state.lan;
  const lanChoices = (state && state.lanChoices) || {};
  const nowSec = state && state.nowSec != null ? state.nowSec : lanNow();
  const rows = (lan && lan.preview && lan.preview.rows) || [];
  if (!rows.length && !(lan && lan.mode === "preview")) {
    const card = lanPairCard(lan || {}, nowSec, resolved);
    const status = lanStatusBlock(lan, resolved);
    if (card) {
      if (status && !card.includes('role="alert"') && !card.includes('role="status"')) return status + card;
      return card;
    }
    return status || `<p class="ho-hint">${esc(t("lan-intro"))}</p>`;
  }
  const body = rows.map((row) => {
    const conflicts = row.conflicts || [];
    const choice = own(lanChoices, row.id) || {};
    let controls = "";
    if (row.status === "conflict" && conflicts.length) {
      controls = conflicts.map((field) => {
        const picked = own(choice.fields, field.field);
        return `<div><span>${esc(field.field)}</span>
          <button type="button" data-lan-field="${esc(field.field)}" data-id="${esc(row.id)}" data-side="mine" aria-pressed="${picked === "mine"}">${esc(t("sync-keep-mine"))}: ${esc(field.local)}</button>
          <button type="button" data-lan-field="${esc(field.field)}" data-id="${esc(row.id)}" data-side="theirs" aria-pressed="${picked === "theirs"}">${esc(t("sync-take-theirs"))}: ${esc(field.remote)}</button>
        </div>`;
      }).join("");
    } else if (row.status === "conflict") {
      controls = ["keep-mine", "take-theirs"].concat(row.keep_both ? ["keep-both"] : []).map((id) => {
        return `<button type="button" data-lan-choice="${esc(id)}" data-id="${esc(row.id)}" aria-pressed="${choice.choice === id}">${esc(t("sync-" + id))}</button>`;
      }).join("");
    } else if (row.push) {
      controls = esc(t("lan-send"));
    } else if (row.status === "new") {
      controls = esc(t("lan-receive"));
    }
    return `<tr><td class="text">${esc(t("equip-" + row.kind) === "equip-" + row.kind ? row.kind : t("equip-" + row.kind))}</td><td class="text">${esc(t("sync-status-" + row.status))}</td><td class="text">${esc(row.label || "")}</td><td class="text">${controls}</td></tr>`;
  }).join("");
  const unresolved = rows.some((row) => row.status === "conflict" && !lanChoiceReady(row, lanChoices));
  return `<table class="ho-table"><thead><tr><th class="text">${esc(t("archive-kind"))}</th><th class="text">${esc(t("sync-filter"))}</th><th class="text">${esc(t("label"))}</th><th class="text"></th></tr></thead><tbody>${body}</tbody></table>
    ${unresolved ? `<p class="ho-hint">${esc(t("lan-unresolved"))}</p>` : rows.length ? "" : `<p class="ho-hint">${esc(t("lan-nothing"))}</p>`}`;
}
