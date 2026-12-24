import { el } from "@ui/dom.js";
import { createTrigram, createIconButton } from "@ui/icons.js";
import { createSwitchControl } from "@ui/settings.js";
import type { Summary, Text } from "../model/types";
export function topbar(t: Text, power: () => void, diagnostics: () => void, settings: () => void) {
  const mark = createTrigram();
  const title = el("strong");
  const tools = el("div", "kit-toolbar");
  const bar = el("header", "kit-bar topbar", el("div", "kit-brand", mark.el, title), tools);
  bar.setAttribute("data-tauri-drag-region", "");
  function draw({ enabled, first, state }: Summary) {
    mark.setState(state);
    title.textContent = t("brand");
    tools.replaceChildren(
      el(
        "div",
        "",
        createSwitchControl({
          label: t("default_channel"),
          checked: enabled,
          disabled: first,
          onToggle: power,
        }),
      ),
      createIconButton({ icon: "activity", title: t("diagnostics"), onClick: diagnostics, variant: "solid" }),
      createIconButton({ icon: "settings", title: t("settings"), onClick: settings, variant: "solid" }),
    );
  }
  return { bar, draw };
}
