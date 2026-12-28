import { el } from "@ui/dom.js";
import { createBrandMark, icon, setIconButton } from "@ui/icons.js";
import { describeUpdateTrigger, UPDATE_RING_CIRCUMFERENCE } from "../kit/panel";
import type { Summary, Text, Update } from "../model/types";

const NS = "http://www.w3.org/2000/svg";

function svgEl(tag: string, attrs: Record<string, string>) {
  const node = document.createElementNS(NS, tag);
  for (const [k, v] of Object.entries(attrs)) node.setAttribute(k, v);
  return node;
}

function makeToolbarButton(iconName: Parameters<typeof setIconButton>[1], title: string, onClick: () => void, extraClass = "") {
  const btn = el("button", extraClass ? `kit-icon-btn ${extraClass}` : "kit-icon-btn") as HTMLButtonElement;
  btn.type = "button";
  setIconButton(btn, iconName, title);
  btn.addEventListener("click", onClick);
  return btn;
}

export function topbar(
  t: Text,
  recheck: () => void,
  toggleCore: () => void,
  diagnostics: () => void,
  settings: () => void,
  openUpdate: () => void,
) {
  const mark = createBrandMark();
  const title = el("strong");

  const recheckBtn = makeToolbarButton("refresh", t("recheck"), recheck);
  const coreBtn = makeToolbarButton("unlink", t("start_engine"), toggleCore);
  const diagDot = el("span", "kit-diag-dot");
  diagDot.setAttribute("aria-hidden", "true");
  diagDot.hidden = true;
  const diagBtn = makeToolbarButton("activity", t("diagnostics"), diagnostics);
  diagBtn.append(diagDot);

  const tools = el("div", "kit-toolbar", recheckBtn, coreBtn, diagBtn);

  const ringFill = svgEl("circle", {
    class: "kit-update-ring-fill",
    cx: "12",
    cy: "12",
    r: "10.25",
    "stroke-dasharray": String(UPDATE_RING_CIRCUMFERENCE),
    "stroke-dashoffset": String(UPDATE_RING_CIRCUMFERENCE),
  });
  const ring = svgEl("svg", {
    class: "kit-update-ring",
    viewBox: "0 0 24 24",
    "aria-hidden": "true",
  });
  ring.append(svgEl("circle", { class: "kit-update-ring-track", cx: "12", cy: "12", r: "10.25" }), ringFill);
  const updateDot = el("span", "kit-update-dot");
  updateDot.setAttribute("aria-hidden", "true");
  const dlGlyph = icon("download");
  dlGlyph.classList.add("upd-glyph-dl");
  const checkGlyph = icon("check");
  checkGlyph.classList.add("upd-glyph-check");
  const updateBtn = el("button", "kit-icon-btn kit-update-btn ghost") as HTMLButtonElement;
  updateBtn.type = "button";
  updateBtn.title = t("update_available");
  updateBtn.setAttribute("aria-label", t("update_available"));
  updateBtn.addEventListener("click", openUpdate);
  updateBtn.append(dlGlyph, checkGlyph, ring, updateDot);
  updateBtn.hidden = true;
  ring.style.display = "none";
  updateDot.hidden = true;

  const settingsBtn = makeToolbarButton("settings", t("settings"), settings);
  const sep = el("span", "kit-bar-sep");
  sep.setAttribute("aria-hidden", "true");
  tools.append(sep, updateBtn, settingsBtn);

  const bar = el("header", "kit-bar topbar", el("div", "kit-brand", mark.el, title), tools);
  bar.setAttribute("data-tauri-drag-region", "");

  let lastUpdate: Update = { status: "idle" };
  let lastCoreKey = "";

  function setUpdate(next: Update) {
    lastUpdate = next;
    const trig = describeUpdateTrigger(next);
    updateBtn.hidden = !trig.visible;
    if (!trig.visible) return;
    const labelKey: Record<string, string> = {
      available: "update_available",
      downloading: "downloading",
      paused: "update_paused",
      ready: "update_ready",
      installing: "installing",
      restart_required: "restart",
      error: "update_failed",
    };
    const text = [t(labelKey[next.status] ?? "update_available"), next.version ? `v${next.version}` : "", trig.percent == null ? "" : trig.percent + "%"]
      .filter(Boolean)
      .join(" · ");
    updateBtn.title = text;
    updateBtn.setAttribute("aria-label", text);
    updateBtn.classList.toggle("is-ready", trig.tone === "ready" || trig.tone === "restart_required");
    updateBtn.classList.toggle("is-installing", trig.tone === "installing");
    updateBtn.classList.toggle("is-downloading", trig.tone === "downloading");
    updateBtn.classList.toggle("is-indeterminate", trig.tone === "downloading" && trig.spinning);
    updateBtn.classList.toggle("is-paused", trig.tone === "paused");
    updateBtn.classList.toggle("is-error", trig.tone === "error");
    ring.style.display = trig.showRing ? "" : "none";
    if (trig.showRing) {
      ringFill.setAttribute("stroke-dasharray", trig.ringDasharray);
      ringFill.setAttribute("stroke-dashoffset", String(trig.ringOffset));
    }
    updateDot.hidden = !trig.showDot;
  }

  function draw({ first, state, runState, hasIssue, busy }: Summary) {
    mark.setState(state);
    title.textContent = t("brand");

    recheckBtn.title = t("recheck");
    recheckBtn.setAttribute("aria-label", t("recheck"));
    recheckBtn.disabled = first || Boolean(busy);
    recheckBtn.classList.toggle("spinning", Boolean(busy));

    const effectiveRun = runState ?? (state === "active" ? "running" : state === "connecting" ? "starting" : "stopped");
    const isRunning = effectiveRun === "running" || effectiveRun === "degraded";
    const isStarting = effectiveRun === "starting";
    const coreIcon = isStarting ? "refresh" : isRunning ? "link" : "unlink";
    const coreLabel = t(isStarting ? "starting" : isRunning ? "stop_engine" : "start_engine");
    const coreKey = `${coreIcon}:${coreLabel}`;
    if (coreKey !== lastCoreKey) {
      lastCoreKey = coreKey;
      setIconButton(coreBtn, coreIcon, coreLabel);
    }
    coreBtn.classList.toggle("spinning", isStarting);
    coreBtn.setAttribute("aria-pressed", String(isRunning));
    coreBtn.disabled = first || isStarting;

    diagBtn.title = t("diagnostics");
    diagBtn.setAttribute("aria-label", t("diagnostics"));
    diagBtn.classList.toggle("has-issue", Boolean(hasIssue));
    diagDot.hidden = !hasIssue;

    settingsBtn.title = t("settings");
    settingsBtn.setAttribute("aria-label", t("settings"));
    setUpdate(lastUpdate);
  }

  return { bar, draw, setUpdate };
}
