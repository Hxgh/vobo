import { el, button } from "./dom.js";
import { createIconButton, icon } from "./icons.js";
import { createSwitchControl } from "./settings.js";

// Secure-context fallback so ordinary HTTP LAN browsers can generate RFC 4122 v4 IDs.
export function uid() {
  if (typeof globalThis.crypto?.randomUUID === "function") return globalThis.crypto.randomUUID();
  const bytes = new Uint8Array(16);
  if (typeof globalThis.crypto?.getRandomValues === "function") {
    globalThis.crypto.getRandomValues(bytes);
  } else {
    for (let i = 0; i < 16; i++) bytes[i] = Math.floor(Math.random() * 256);
  }
  bytes[6] = (bytes[6] & 0x0f) | 0x40;
  bytes[8] = (bytes[8] & 0x3f) | 0x80;
  const hex = [...bytes].map((b) => b.toString(16).padStart(2, "0")).join("");
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
}

export async function copyText(text) {
  try {
    if (globalThis.navigator?.clipboard?.writeText) {
      await globalThis.navigator.clipboard.writeText(text);
      return true;
    }
  } catch {}
  try {
    const doc = globalThis.document;
    if (!doc?.createElement || !doc.body) return false;
    const area = doc.createElement("textarea");
    area.value = text;
    area.setAttribute("readonly", "");
    area.style.position = "fixed";
    area.style.opacity = "0";
    doc.body.append(area);
    area.select();
    const ok = Boolean(doc.execCommand?.("copy"));
    area.remove();
    return ok;
  } catch {
    return false;
  }
}

export function modal(t, key, save, opts = {}) {
  const dialog = el("dialog");
  if (opts.wide) dialog.classList.add("dialog-wide");
  const body = el("div", "dialog-body");
  const error = el("p", "is-bad feedback");
  error.setAttribute("role", "alert");
  const close = createIconButton({ icon: "close", title: t("close"), variant: "ghost", size: "sm", onClick: () => dialog.close() });
  const title = el("h2", "", t(key));
  dialog.setAttribute("aria-label", title.textContent);
  const form = el("form", "", el("header", "dialog-header", title, close), body, error);
  form.autocomplete = "off";
  dialog.append(form);
  document.body.append(dialog);
  dialog.onclose = () => dialog.remove();
  const cancelBtn = button("button", t("cancel"), () => dialog.close());
  const submit = el("button", "button primary", t(opts.submitKey || "save"));
  if (save) form.append(el("footer", "dialog-footer", cancelBtn, submit));
  form.onsubmit = async (event) => {
    event.preventDefault();
    if (!save || submit.disabled) return;
    submit.disabled = cancelBtn.disabled = close.disabled = true;
    dialog.oncancel = (e) => e.preventDefault();
    try {
      await save();
      dialog.close();
    } catch (e) {
      error.textContent = String(e);
    } finally {
      submit.disabled = cancelBtn.disabled = close.disabled = false;
      dialog.oncancel = null;
    }
  };
  return { dialog, body, title, error, show: () => dialog.showModal() };
}

export function field(parent, title, value, type = "text", required = true) {
  const input = el("input");
  Object.assign(input, { type, value: value ?? "", required, autocomplete: "off" });
  if (type === "number") Object.assign(input, { min: "1", max: "65535" });
  parent.append(el("label", "field", title, input));
  return input;
}

export function fieldWithUnit(parent, title, value, unit, attrs = {}) {
  const input = el("input");
  Object.assign(input, { type: "number", value: value ?? "", required: true, autocomplete: "off", ...attrs });
  parent.append(el("label", "field", title, el("div", "input-affix", input, el("span", "input-suffix", unit))));
  return input;
}

export function select(parent, title, value, options) {
  const input = el("select");
  for (const [id, text] of options) {
    const option = el("option", "", text);
    option.value = id;
    input.append(option);
  }
  input.value = value;
  input.required = true;
  const caret = icon("chevron");
  caret.classList.add("select-caret");
  parent.append(el("label", "field", title, el("div", "select-wrap", input, caret)));
  return input;
}

export function toggle(parent, label, initial, change) {
  let checked = initial;
  const sw = createSwitchControl({
    label,
    checked,
    onToggle() {
      checked = !checked;
      sw.setAttribute("aria-checked", String(checked));
      change?.(checked);
    },
  });
  parent.append(el("div", "channel-row", el("span", "grow", label), sw));
  return () => checked;
}

export function confirmAction(t, text, action, opts = {}) {
  const m = modal(t, opts.titleKey || "confirm_delete");
  if (opts.detail) m.body.append(el("div", "settings-note is-warn", opts.detail));
  m.body.append(el("strong", "", text));
  m.dialog.querySelector("form").append(
    el("footer", "dialog-footer",
      button("button", t("cancel"), () => m.dialog.close()),
      button("button danger", t(opts.actionKey || "delete"), () => {
        m.dialog.close();
        action();
      }),
    ),
  );
  m.show();
}
export const DURATION_PRESETS = {
  rules: [0, 21600, 43200, 86400, 259200, 604800],
  subscription: [0, 3600, 21600, 43200, 86400, 259200],
  sample: [15, 30, 60, 120, 300, 600],
  dwell: [0, 60, 180, 300, 600, 1800],
  breaker: [30, 60, 120, 300, 600],
  exitCheck: [15, 30, 60, 120, 300],
};

const DURATION_UNITS = [
  { id: "s", secs: 1, key: "sec" },
  { id: "m", secs: 60, key: "minutes_unit" },
  { id: "h", secs: 3600, key: "hours" },
  { id: "d", secs: 86400, key: "days_unit" },
];

export function formatDuration(t, secs, opts = {}) {
  const n = Math.max(0, Math.round(Number(secs) || 0));
  if (n === 0) return opts.zeroLabel || t("manual_only");
  if (n >= 86400 && n % 86400 === 0) return `${n / 86400} ${t("days_unit")}`;
  if (n >= 3600 && n % 3600 === 0) return `${n / 3600} ${t("hours")}`;
  if (n >= 60 && n % 60 === 0) return `${n / 60} ${t("minutes_unit")}`;
  return `${n} ${t("sec")}`;
}

export function decomposeDuration(secs) {
  const n = Math.max(0, Math.round(Number(secs) || 0));
  if (n > 0) {
    for (let i = DURATION_UNITS.length - 1; i >= 1; i--) {
      const unit = DURATION_UNITS[i];
      if (n % unit.secs === 0) return { amount: n / unit.secs, unit: unit.id };
    }
  }
  return { amount: n, unit: "s" };
}

function unitSecs(unitId) {
  return DURATION_UNITS.find((u) => u.id === unitId)?.secs ?? 1;
}

export function createDurationControl(opts) {
  const {
    t,
    label,
    presets = DURATION_PRESETS.sample,
    min = 0,
    max = 31536000,
    zeroLabel,
    focusKey,
    title,
    onChange,
    onInvalid,
  } = opts;

  let current = Number.isInteger(opts.value) ? opts.value : min;

  const presetSelect = el("select");
  presetSelect.setAttribute("aria-label", label);
  if (focusKey) presetSelect.dataset.settingFocus = focusKey;
  if (title) presetSelect.title = title;
  const presetCaret = icon("chevron");
  presetCaret.classList.add("select-caret");
  const presetWrap = el("div", "select-wrap", presetSelect, presetCaret);

  const amountInput = el("input", "mono");
  amountInput.type = "number";
  amountInput.min = "0";
  amountInput.step = "1";
  amountInput.autocomplete = "off";
  amountInput.setAttribute("aria-label", label);

  const unitSelect = el("select");
  unitSelect.setAttribute("aria-label", label);
  for (const u of DURATION_UNITS) {
    if (u.secs > max && u.id !== "s") continue;
    const option = el("option", "", t(u.key));
    option.value = u.id;
    unitSelect.append(option);
  }
  const unitCaret = icon("chevron");
  unitCaret.classList.add("select-caret");
  const unitWrap = el("div", "select-wrap", unitSelect, unitCaret);

  const customRow = el("div", "duration-custom", amountInput, unitWrap);
  customRow.hidden = true;

  const root = el("div", "duration-ctl", presetWrap, customRow);

  function syncOptions(val) {
    const allowed = presets.filter((n) => n >= min && n <= max);
    if (Number.isInteger(val) && val >= min && val <= max && !allowed.includes(val)) {
      allowed.push(val);
    }
    const sorted = [...new Set(allowed)].sort((a, b) => a - b);
    presetSelect.replaceChildren();
    for (const secs of sorted) {
      const option = el("option", "", formatDuration(t, secs, { zeroLabel }));
      option.value = String(secs);
      option.selected = secs === val;
      presetSelect.append(option);
    }
    const customOpt = el("option", "", t("custom_duration"));
    customOpt.value = "custom";
    presetSelect.append(customOpt);
  }

  function syncCustom(val) {
    const parts = decomposeDuration(val);
    const hasUnit = [...unitSelect.options].some((o) => o.value === parts.unit);
    if (hasUnit) {
      amountInput.value = String(parts.amount);
      unitSelect.value = parts.unit;
    } else {
      amountInput.value = String(Math.max(0, Math.round(val)));
      unitSelect.value = "s";
    }
  }

  function readCustomSeconds() {
    const raw = amountInput.value.trim();
    if (!raw) return NaN;
    const amt = Number(raw);
    if (!Number.isFinite(amt) || amt < 0 || !Number.isInteger(amt)) return NaN;
    return amt * unitSecs(unitSelect.value);
  }

  function getValue() {
    if (presetSelect.value === "custom" || !customRow.hidden) {
      const secs = readCustomSeconds();
      if (!Number.isInteger(secs) || secs < min || secs > max) {
        throw Error(t("invalid"));
      }
      return secs;
    }
    const secs = Number(presetSelect.value);
    if (!Number.isInteger(secs) || secs < min || secs > max) {
      throw Error(t("invalid"));
    }
    return secs;
  }

  function setValue(next) {
    current = Number.isInteger(next) ? next : min;
    syncOptions(current);
    syncCustom(current);
    customRow.hidden = true;
    presetSelect.value = String(current);
  }

  function emitCustom() {
    const secs = readCustomSeconds();
    if (!Number.isInteger(secs) || secs < min || secs > max) {
      onInvalid?.(t("invalid"));
      return;
    }
    current = secs;
    onChange?.(secs);
  }

  presetSelect.addEventListener("change", () => {
    if (presetSelect.value === "custom") {
      syncCustom(current);
      customRow.hidden = false;
      amountInput.focus?.();
      amountInput.select?.();
      return;
    }
    customRow.hidden = true;
    const secs = Number(presetSelect.value);
    current = secs;
    onChange?.(secs);
  });

  amountInput.addEventListener("change", emitCustom);
  unitSelect.addEventListener("change", emitCustom);

  setValue(current);

  return { el: root, getValue, setValue };
}

export function durationField(parent, t, label, value, opts = {}) {
  const ctl = createDurationControl({ ...opts, t, label, value });
  parent.append(el("label", "field", label, ctl.el));
  return ctl;
}
