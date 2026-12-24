import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getVersion } from "@tauri-apps/api/app";
import { el, button } from "@ui/dom.js";
import { modal } from "@ui/forms.js";
import { icon } from "@ui/icons.js";
import { createSelectControl, createSwitchControl } from "@ui/settings.js";
import { startUpdateLifecycle, getUpdatePercent, isActionableUpdateState } from "../kit/panel";
import type { Preferences, Text, Update } from "../model/types";

export function settings(
  t: Text,
  initial: Preferences,
  apply: (prefs: Preferences) => void,
  network: () => void,
) {
  let prefs = initial;
  let state: Update = { status: "idle" };
  let renderUpdate = () => {};
  const destroy = startUpdateLifecycle<Update>({
    getState: () => invoke("update_state"),
    check: (silent) => invoke("check_update", { silent }),
    subscribe: (cb) => listen<Update>("kit-update-state", (e) => cb(e.payload)),
    onState: (next) => {
      state = next;
      renderUpdate();
    },
  });
  function open() {
    const m = modal(t, "settings", null);
    m.dialog.classList.add("preferences");
    const panel = el("div", "update");
    const row = (key: string, control: HTMLElement) =>
      el("div", "channel-row", el("span", "grow", t(key)), control);
    const save = async (key: keyof Preferences, value: string | boolean) => {
      m.body.inert = true;
      m.error.textContent = "";
      try {
        prefs = await invoke("save_preferences", { prefs: { ...prefs, [key]: value } });
        apply(prefs);
      } catch (e) {
        m.error.textContent = String(e);
      } finally {
        m.body.inert = false;
        draw();
      }
    };
    const choice = (key: keyof Preferences, label: string, options: [string, string][]) =>
      row(
        label,
        createSelectControl({
          label: t(label),
          value: String(prefs[key]),
          options: options.map(([v, k]) => [v, t(k)]),
          onChange: (v) => void save(key, v),
        }),
      );
    const sw = (key: "tray" | "autostart", label: string) =>
      row(
        label,
        createSwitchControl({
          checked: prefs[key],
          label: t(label),
          onToggle: (v) => void save(key, v),
        }),
      );
    const version = el("span", "mono");
    void getVersion()
      .then((v) => (version.textContent = v))
      .catch((e) => (m.error.textContent = String(e)));
    renderUpdate = () => {
      const percent = getUpdatePercent(state);
      const labels: Record<string, string> = {
        available: "update_available",
        ready: "install",
        paused: "pause",
        restart_required: "restart",
        error: "update_failed",
        idle: "check_update",
      };
      const action: Record<string, string> = {
        available: "download_update",
        paused: "download_update",
        downloading: "pause_update",
        ready: "install_update",
        error:
          state.stage === "install"
            ? "install_update"
            : state.stage === "download"
              ? "download_update"
              : "check_update",
      };
      const cmd = action[state.status] ?? "check_update";
      const label =
        cmd === "install_update"
          ? "install"
          : cmd === "pause_update"
            ? "pause"
            : state.status === "paused"
              ? "resume"
              : cmd;
      const act = async (command: string) => {
        m.error.textContent = "";
        try {
          state = await invoke<Update>(command, command === "check_update" ? { silent: false } : {});
          renderUpdate();
        } catch (e) {
          m.error.textContent = String(e);
        }
      };
      panel.replaceChildren();
      if (state.status !== "idle")
        panel.append(
          el(
            "span",
            "muted",
            [
              t(labels[state.status] ?? state.status),
              state.version,
              percent == null ? "" : percent + "%",
              state.message,
            ]
              .filter(Boolean)
              .join(" · "),
          ),
        );
      if (!["checking", "installing", "restart_required"].includes(state.status))
        panel.append(button("button", t(label), () => act(cmd)));
      if (isActionableUpdateState(state) && ["downloading", "paused", "ready"].includes(state.status))
        panel.append(button("button", t("cancel"), () => act("cancel_update")));
    };
    function draw() {
      m.title.textContent = t("settings");
      m.dialog.setAttribute("aria-label", t("settings"));
      const close = m.dialog.querySelector("header button");
      close.title = t("close");
      close.setAttribute("aria-label", t("close"));
      m.body.replaceChildren(
        choice("language", "language", [
          ["zh-CN", "lang_zh"],
          ["en", "lang_en"],
        ]),
        choice("theme", "appearance", [
          ["system", "theme_system"],
          ["light", "theme_light"],
          ["dark", "theme_dark"],
        ]),
        choice("scale", "ui_scale", [
          ["sm", "scale_sm"],
          ["md", "scale_md"],
          ["lg", "scale_lg"],
        ]),
        choice("header", "header", [
          ["standard", "standard"],
          ["compact", "compact"],
        ]),
        sw("tray", "tray"),
        sw("autostart", "auto_start"),
        row("network", button("button", t("edit"), network)),
        el("h3", "", icon("info"), t("about")),
        row("version", version),
        panel,
      );
      renderUpdate();
    }
    m.dialog.addEventListener("close", () => {
      renderUpdate = () => {};
    });
    draw();
    m.show();
  }
  return { open, destroy };
}
