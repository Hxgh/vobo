import { getCurrentWindow } from "@tauri-apps/api/window";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { setupWindowChrome, hardenDesktop } from "../kit/panel";
export function windowChrome(bar: HTMLElement) {
  const controls = document.createElement("div");
  controls.className = "kit-win-controls";
  for (const [name, d] of [
    ["min", "M0 5h10"],
    ["max", "M1 1h8v8H1z"],
    ["close", "M1 1l8 8M9 1L1 9"],
  ]) {
    const btn = document.createElement("button");
    btn.className = "kit-win-btn kit-win-" + name;
    btn.setAttribute("data-win-" + name, "");
    btn.setAttribute("aria-label", name);
    const ns = "http://www.w3.org/2000/svg";
    const svg = document.createElementNS(ns, "svg");
    svg.setAttribute("viewBox", "0 0 10 10");
    const path = document.createElementNS(ns, "path");
    path.setAttribute("d", d);
    path.setAttribute("stroke", "currentColor");
    path.setAttribute("fill", "none");
    svg.append(path);
    btn.append(svg);
    controls.append(btn);
  }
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
  return () => {
    cleanup();
    unlock();
  };
}
