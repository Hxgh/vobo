import { el, button } from "./dom.js";
import { icon } from "./icons.js";

const MAX_QR_DIM = 1600;

function validHttpUrl(raw) {
  if (typeof raw !== "string") return null;
  const trimmed = raw.trim();
  if (!trimmed) return null;
  try {
    const parsed = new URL(trimmed);
    if (parsed.protocol !== "http:" && parsed.protocol !== "https:") return null;
    if (!parsed.hostname) return null;
    return parsed.href;
  } catch {
    return null;
  }
}

function decodeBase64Url(input) {
  const normalized = input.replace(/-/g, "+").replace(/_/g, "/");
  const padded = normalized + "=".repeat((4 - (normalized.length % 4)) % 4);
  if (typeof globalThis.atob === "function") return globalThis.atob(padded);
  if (typeof Buffer !== "undefined") return Buffer.from(padded, "base64").toString("utf8");
  return "";
}

/**
 * Parse a decoded QR payload into an http(s) subscription URL and optional display name.
 * Rejects non-http(s) schemes such as javascript:, file:, data:, or ftp:.
 * @param {string} raw
 * @returns {{ url: string, name?: string }}
 */
export function parseSubscriptionQr(raw) {
  const text = typeof raw === "string" ? raw.trim() : "";
  if (!text) throw Error("Invalid subscription QR");

  const direct = validHttpUrl(text);
  if (direct) return { url: direct };

  const lower = text.toLowerCase();
  if (lower.startsWith("clash://") || lower.startsWith("clashmeta://")) {
    let parsed;
    try {
      parsed = new URL(text);
    } catch {
      throw Error("Invalid subscription QR");
    }
    const target = parsed.searchParams.get("url") || "";
    const url = validHttpUrl(target);
    if (!url) throw Error("Invalid subscription QR");
    const name = parsed.searchParams.get("name")?.trim();
    return name ? { url, name } : { url };
  }

  if (lower.startsWith("sub://")) {
    const body = text.slice(6).split("#");
    const decoded = decodeBase64Url(body[0].trim()).trim();
    const url = validHttpUrl(decoded);
    if (!url) throw Error("Invalid subscription QR");
    let name = "";
    if (body[1]) {
      try {
        name = decodeURIComponent(body[1]).trim();
      } catch {
        name = body[1].trim();
      }
    }
    return name ? { url, name } : { url };
  }

  throw Error("Invalid subscription QR");
}

function loadImage(blob) {
  if (typeof globalThis.createImageBitmap === "function") {
    return globalThis.createImageBitmap(blob).then((bitmap) => ({
      width: bitmap.width,
      height: bitmap.height,
      draw: (ctx, w, h) => ctx.drawImage(bitmap, 0, 0, w, h),
      release: () => bitmap.close?.(),
    }));
  }
  return new Promise((resolve, reject) => {
    const objectUrl = URL.createObjectURL(blob);
    const img = new Image();
    img.onload = () => {
      resolve({
        width: img.naturalWidth || img.width,
        height: img.naturalHeight || img.height,
        draw: (ctx, w, h) => ctx.drawImage(img, 0, 0, w, h),
        release: () => URL.revokeObjectURL(objectUrl),
      });
    };
    img.onerror = () => {
      URL.revokeObjectURL(objectUrl);
      reject(Error("Image load failed"));
    };
    img.src = objectUrl;
  });
}

/**
 * Decode a local QR image Blob/File offline through the host's decodeQr IPC.
 * @param {Blob} file
 * @param {(width: number, height: number, luma: number[]) => Promise<string>} decodeQrFn
 * @returns {Promise<{ url: string, name?: string }>}
 */
export async function decodeQrFile(file, decodeQrFn) {
  if (!file || typeof decodeQrFn !== "function") throw Error("QR decoder unavailable");
  const img = await loadImage(file);
  try {
    if (!img.width || !img.height) throw Error("Empty image");
    const scale = Math.min(1, MAX_QR_DIM / Math.max(img.width, img.height));
    const width = Math.max(1, Math.round(img.width * scale));
    const height = Math.max(1, Math.round(img.height * scale));
    const canvas = document.createElement("canvas");
    canvas.width = width;
    canvas.height = height;
    const ctx = canvas.getContext("2d", { willReadFrequently: true });
    if (!ctx) throw Error("Canvas unavailable");
    img.draw(ctx, width, height);
    const rgba = ctx.getImageData(0, 0, width, height).data;
    const count = width * height;
    const luma = new Array(count);
    for (let i = 0; i < count; i++) {
      const o = i * 4;
      luma[i] = Math.round(0.299 * rgba[o] + 0.587 * rgba[o + 1] + 0.114 * rgba[o + 2]);
    }
    const raw = await decodeQrFn(width, height, luma);
    return parseSubscriptionQr(raw);
  } finally {
    img.release();
  }
}

/**
 * Render an offline QR upload dropzone (plus optional Android camera button) and
 * wire drag-and-drop and clipboard image paste onto the enclosing form/dialog.
 */
export function attachQrImport({
  t,
  container,
  pasteTarget,
  urlInput,
  nameInput,
  decodeQr,
  canCameraScan = false,
  onNotice,
  onError,
}) {
  if (typeof decodeQr !== "function") return () => {};
  let busy = false;
  const statusEl = el("span", "qr-status muted");
  const fileInput = el("input");
  fileInput.type = "file";
  fileInput.accept = "image/*";
  fileInput.hidden = true;

  const uploadBtn = button("button sm qr-action-btn", "", () => fileInput.click());
  uploadBtn.append(icon("upload"), el("span", "", t("qr_upload")));

  const dropLabel = el("span", "qr-drop-hint muted", t("qr_drop_hint"));
  const actions = el("div", "qr-actions", uploadBtn);

  let cameraInput = null;
  if (canCameraScan) {
    cameraInput = el("input");
    cameraInput.type = "file";
    cameraInput.accept = "image/*";
    cameraInput.setAttribute("capture", "environment");
    cameraInput.hidden = true;
    const camBtn = button("button sm qr-action-btn", "", () => cameraInput.click());
    camBtn.append(icon("camera"), el("span", "", t("qr_camera")));
    actions.append(camBtn, cameraInput);
  }

  const zone = el("div", "qr-dropzone", actions, dropLabel, statusEl, fileInput);
  container.append(zone);

  async function handleFile(file) {
    if (!file || busy) return;
    busy = true;
    zone.classList.add("is-busy");
    statusEl.className = "qr-status muted";
    statusEl.textContent = t("qr_decoding");
    onError?.("");
    try {
      const parsed = await decodeQrFile(file, decodeQr);
      urlInput.value = parsed.url;
      urlInput.dispatchEvent(new Event("input", { bubbles: true }));
      if (parsed.name && nameInput && !nameInput.value.trim()) {
        nameInput.value = parsed.name;
        nameInput.dispatchEvent(new Event("input", { bubbles: true }));
      }
      statusEl.className = "qr-status";
      statusEl.textContent = t("qr_filled");
      onNotice?.(t("qr_filled"));
      urlInput.focus();
    } catch (err) {
      const msg = String(err?.message || err).includes("Invalid subscription QR")
        ? t("qr_invalid")
        : t("qr_decode_failed");
      statusEl.className = "qr-status is-bad";
      statusEl.textContent = msg;
      onError?.(msg);
    } finally {
      busy = false;
      zone.classList.remove("is-busy");
      fileInput.value = "";
      if (cameraInput) cameraInput.value = "";
    }
  }

  fileInput.onchange = () => void handleFile(fileInput.files?.[0]);
  if (cameraInput) cameraInput.onchange = () => void handleFile(cameraInput.files?.[0]);

  const onDragOver = (e) => {
    e.preventDefault();
    zone.classList.add("is-drag");
  };
  const onDragLeave = () => zone.classList.remove("is-drag");
  const onDrop = (e) => {
    e.preventDefault();
    zone.classList.remove("is-drag");
    const file = Array.from(e.dataTransfer?.files ?? []).find((f) => f.type.startsWith("image/"));
    if (file) void handleFile(file);
  };
  const onPaste = (e) => {
    const items = Array.from(e.clipboardData?.items ?? []);
    const imageItem = items.find((item) => item.type.startsWith("image/"));
    if (!imageItem) return;
    const file = imageItem.getAsFile();
    if (!file) return;
    e.preventDefault();
    void handleFile(file);
  };

  zone.addEventListener("dragover", onDragOver);
  zone.addEventListener("dragleave", onDragLeave);
  zone.addEventListener("drop", onDrop);
  const target = pasteTarget || zone;
  target.addEventListener("paste", onPaste);

  return () => {
    zone.removeEventListener("dragover", onDragOver);
    zone.removeEventListener("dragleave", onDragLeave);
    zone.removeEventListener("drop", onDrop);
    target.removeEventListener("paste", onPaste);
  };
}
