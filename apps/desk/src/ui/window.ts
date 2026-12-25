import { getCurrentWindow } from "@tauri-apps/api/window";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { setupWindowChrome, hardenDesktop } from "../kit/panel";
import type { Text } from "../model/types";

export function windowChrome(bar: HTMLElement, t: Text) {
  const controls = document.createElement("div");
  controls.className = "kit-win-controls";
  const btns: Array<[HTMLButtonElement, string]> = [];
  for (const [name, labelKey, d] of [
    ["min", "win_minimize", "M0 5h10"],
    ["max", "win_maximize", "M1 1h8v8H1z"],
    ["close", "win_close", "M1 1l8 8M9 1L1 9"],
  ] as const) {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "kit-win-btn kit-win-" + name;
    btn.setAttribute("data-win-" + name, "");
    const ns = "http://www.w3.org/2000/svg";
    const svg = document.createElementNS(ns, "svg");
    svg.setAttribute("viewBox", "0 0 10 10");
    svg.setAttribute("aria-hidden", "true");
    const path = document.createElementNS(ns, "path");
    path.setAttribute("d", d);
    path.setAttribute("stroke", "currentColor");
    path.setAttribute("fill", "none");
    svg.append(path);
    btn.append(svg);
    controls.append(btn);
    btns.push([btn, labelKey]);
  }
  const refreshLanguage = () => {
    for (const [btn, labelKey] of btns) {
      const text = t(labelKey);
      btn.title = text;
      btn.setAttribute("aria-label", text);
    }
  };
  refreshLanguage();
  bar.append(controls);
  const win = getCurrentWindow();
  const cleanup = setupWindowChrome(
    bar,
    {
      minimize: () => win.minimize(),
      toggleMaximize: () => win.toggleMaximize(),
      close: () => win.close(),
      isMaximized: () => win.isMaximized(),
      isFullscreen: () => win.isFullscreen(),
      onResized: (cb) => win.onResized(cb),
      onFocusChanged: (cb) => win.onFocusChanged((e) => cb(e.payload)),
      syncSnapButton: (rect) => invoke<void>("sync_snap_button", rect),
      onSnapState: (cb) => listen<{ hover: boolean; active: boolean }>("win-max-state", (e) => cb(e.payload)),
    },
    controls,
  );
  const unlock = hardenDesktop();
  return {
    refreshLanguage,
    destroy: () => {
      cleanup();
      unlock();
    },
  };
}
