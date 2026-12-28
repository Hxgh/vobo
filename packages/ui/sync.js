import { el, button } from "./dom.js";
import { field, modal, copyText } from "./forms.js";

const PLAIN_PREFIX = "vobo://sync/v1/";
const ENCRYPTED_PREFIX = "vobo-sync:v1:";

function decodeBase64UrlUtf8(encoded) {
  let b64 = encoded.replace(/-/g, "+").replace(/_/g, "/");
  while (b64.length % 4) b64 += "=";
  const bin = atob(b64);
  const bytes = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
  return new TextDecoder("utf-8", { fatal: true }).decode(bytes);
}

/**
 * Inspects pasted text synchronously so the import modal can show instant recognition.
 * @param {string} raw
 */
export function parseSyncPreview(raw) {
  const trimmed = String(raw ?? "").trim();
  if (!trimmed) return { kind: "empty" };
  let obj = null;
  if (trimmed.startsWith("{")) {
    try {
      const parsed = JSON.parse(trimmed);
      if (
        parsed &&
        typeof parsed === "object" &&
        !Array.isArray(parsed) &&
        ("default_channel" in parsed ||
          "subscriptions" in parsed ||
          "exits" in parsed ||
          "residential_channels" in parsed ||
          "rules" in parsed)
      ) {
        obj = parsed;
      }
    } catch {}
  } else {
    const compact = trimmed.replace(/\s+/g, "");
    if (compact.startsWith(ENCRYPTED_PREFIX) && compact.length > ENCRYPTED_PREFIX.length + 24) {
      return { kind: "encrypted" };
    }
    if (compact.startsWith(PLAIN_PREFIX)) {
      try {
        const json = decodeBase64UrlUtf8(compact.slice(PLAIN_PREFIX.length));
        const parsed = JSON.parse(json);
        if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) obj = parsed;
      } catch {}
    }
  }
  if (!obj) return { kind: "invalid" };
  const subs = Array.isArray(obj.subscriptions) ? obj.subscriptions : [];
  const res = Array.isArray(obj.residential_channels) ? obj.residential_channels : [];
  const rules = Array.isArray(obj.rules) ? obj.rules : [];
  return {
    kind: "plain",
    subs: subs.length,
    subNames: subs.map((s) => s?.name).filter(Boolean).slice(0, 3),
    res: res.length,
    resNames: res.map((c) => c?.name).filter(Boolean).slice(0, 3),
    rules: rules.length,
  };
}

function openManualCopyFallback(t, code) {
  const m = modal(t, "sync");
  const area = el("textarea", "sync-textarea mono");
  area.readOnly = true;
  area.rows = 5;
  area.value = code;
  m.body.append(el("p", "settings-note", t("copy_manual")), area);
  m.dialog
    .querySelector("form")
    .append(el("footer", "dialog-footer", button("button primary", t("close"), () => m.dialog.close())));
  m.show();
  area.focus();
  area.select();
}

/** @param {{ t: any; transport: any; triggerBtn?: HTMLButtonElement | null; onNotify?: (msg: string) => void; onError?: (msg: string) => void }} opts */
export async function copySyncBundle({ t, transport, triggerBtn, onNotify, onError }) {
  if (triggerBtn) triggerBtn.disabled = true;
  try {
    const code = String((await transport.exportBundle()) || "");
    if (!code) throw Error(t("internal"));
    const copied = await copyText(code);
    if (copied) {
      if (triggerBtn) {
        const prev = triggerBtn.textContent;
        triggerBtn.textContent = t("copied");
        setTimeout(() => {
          triggerBtn.textContent = prev || t("sync_copy");
        }, 1600);
      }
      onNotify?.(t("sync_copied_ok"));
    } else {
      openManualCopyFallback(t, code);
    }
  } catch (e) {
    onError?.(String(e));
  } finally {
    if (triggerBtn) triggerBtn.disabled = false;
  }
}

/** @param {{ t: any; transport: any; onImported?: (cfg: any) => any; onNotify?: (msg: string) => void }} opts */
export function openImportSyncModal({ t, transport, onImported, onNotify }) {
  let passInput;
  let bundleArea;
  let currentKind = "empty";

  const m = modal(
    t,
    "sync_import_title",
    async () => {
      const bundle = bundleArea.value.trim();
      if (!bundle) throw Error(t("invalid"));
      const passphrase = currentKind === "encrypted" ? passInput.value.trim() : undefined;
      if (currentKind === "encrypted" && (!passphrase || passphrase.length < 4)) {
        throw Error(t("sync_passphrase"));
      }
      const nextConfig = await transport.importBundle(bundle, passphrase);
      onNotify?.(t("sync_imported_ok"));
      if (onImported) await onImported(nextConfig);
    },
    { submitKey: "sync_import_confirm" },
  );

  const sec = el("div", "editor-section");
  bundleArea = el("textarea", "sync-textarea mono");
  bundleArea.rows = 4;
  bundleArea.spellcheck = false;
  bundleArea.placeholder = t("sync_bundle_placeholder");

  const preview = el("div", "sync-preview");
  preview.hidden = true;

  const passWrap = el("div", "sync-pass-wrap");
  passInput = field(passWrap, t("sync_passphrase"), "", "password", false);
  passInput.autocomplete = "off";
  passWrap.hidden = true;

  const updatePreview = () => {
    const info = parseSyncPreview(bundleArea.value);
    currentKind = info.kind;
    m.error.textContent = "";
    passWrap.hidden = info.kind !== "encrypted";
    passInput.required = info.kind === "encrypted";
    if (info.kind === "empty") {
      preview.hidden = true;
      preview.replaceChildren();
      return;
    }
    preview.hidden = false;
    preview.className = "sync-preview";
    if (info.kind === "plain") {
      const counts = `${info.subs} ${t("sync_sub_count")} · ${info.res} ${t("sync_res_count")} · ${info.rules} ${t("sync_rule_count")}`;
      const names = [...info.subNames, ...info.resNames].join(" / ");
      preview.replaceChildren(
        el("strong", "", `${t("sync_recognized")} · ${counts}`),
        ...(names ? [el("span", "muted truncate", names)] : []),
      );
      return;
    }
    if (info.kind === "encrypted") {
      preview.replaceChildren(el("strong", "", t("sync_recognized_encrypted")));
      return;
    }
    preview.className = "sync-preview is-bad";
    preview.replaceChildren(el("span", "", t("sync_unrecognized")));
  };

  bundleArea.addEventListener("input", updatePreview);

  const pasteBtn = button("button sm", t("sync_paste"), async () => {
    try {
      const clip = await globalThis.navigator?.clipboard?.readText?.();
      if (clip) {
        bundleArea.value = clip.trim();
        updatePreview();
      }
    } catch {}
  });

  sec.append(
    el("div", "sync-output-head", el("span", "muted", t("sync_bundle_label")), pasteBtn),
    bundleArea,
    preview,
    passWrap,
  );
  m.body.append(sec);
  m.show();

  // Auto-detect a valid Vobo sync code already sitting in the clipboard.
  void (async () => {
    try {
      const clip = await globalThis.navigator?.clipboard?.readText?.();
      if (!clip || bundleArea.value.trim()) return;
      const info = parseSyncPreview(clip);
      if (info.kind === "plain" || info.kind === "encrypted") {
        bundleArea.value = clip.trim();
        updatePreview();
      }
    } catch {}
  })();
}
