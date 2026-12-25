import "../../src/styles/index.css";
import { onBackButtonPress } from "@tauri-apps/api/app";
import { invoke } from "@tauri-apps/api/core";
import { createI18n } from "@ui/i18n.js";
import { createWorkspace } from "@ui/workspace.js";
import { closePopoverMenu, isPopoverOpen } from "@ui/popover.js";
import { button, el } from "@ui/dom.js";
import { createSettingsItem, openSettingsModal } from "@ui/settings.js";
import { transport } from "../../src/app/transport";
import { topbar } from "../../src/views/topbar";
import { applyTheme, watchSystemTheme } from "../../src/kit/settings";

const root = document.querySelector<HTMLElement>("#app")!;

async function boot() {
  const { t, getLocale, getMode, setLocale } = createI18n();
  applyTheme("system");
  watchSystemTheme(() => applyTheme("system"));
  const main = el("main");
  let tileNote = "";
  let tileBad = false;
  let settingsDialog: HTMLDialogElement | null = null;

  const openMobileSettings = () => {
    settingsDialog?.remove();
    const dialog = el("dialog") as HTMLDialogElement;
    dialog.id = "settings-dialog";
    settingsDialog = dialog;
    document.body.append(dialog);
    openSettingsModal(dialog, {
      t,
      theme: { get: () => "system", set: () => {} },
      i18n: { getMode, getLocale, setLocale },
      onClose: () => {
        dialog.remove();
        if (settingsDialog === dialog) settingsDialog = null;
      },
      sections: (redraw: () => void) => {
        const tileBtn = button("button", t("quick_tile_add"), () => {
          tileBtn.disabled = true;
          tileNote = "";
          tileBad = false;
          void invoke<string>("add_quick_tile")
            .then((res) => {
              if (res === "added") tileNote = t("quick_tile_added");
              else if (res === "already_added") tileNote = t("quick_tile_already");
            })
            .catch(() => {
              tileNote = t("quick_tile_failed");
              tileBad = true;
            })
            .finally(() => {
              tileBtn.disabled = false;
              if (dialog.open) redraw();
            });
        });
        tileBtn.dataset.settingFocus = "quick-tile";
        return [
          {
            id: "general",
            label: t("settings_tab_general"),
            icon: "sliders",
            items: [
              createSettingsItem({
                title: t("quick_tile"),
                control: tileBtn,
              }),
            ],
            note: tileNote ? el("div", tileBad ? "settings-note is-bad" : "settings-note", tileNote) : null,
          },
        ];
      },
    });
  };

  const header = topbar(
    t,
    () => workspace.recheck(),
    () => workspace.toggleCore(),
    () => workspace.diagnostics(),
    () => openMobileSettings(),
  );
  root.replaceChildren(header.bar, main);
  const workspace = await createWorkspace({
    root: main, t, transport, systemProxy: false, hasSettings: false, canCameraScan: true, onChange: header.draw,
  });
  await onBackButtonPress(() => {
    if (isPopoverOpen()) return closePopoverMenu();
    const dialog = Array.from(document.querySelectorAll<HTMLDialogElement>("dialog[open]")).pop();
    if (dialog) return dialog.close();
    void invoke("move_to_back");
  });
}
void boot().catch((e) => root.append(el("p", "feedback is-bad", String(e))));
