import "../../src/styles/index.css";
import { getVersion, onBackButtonPress } from "@tauri-apps/api/app";
import { invoke } from "@tauri-apps/api/core";
import { createI18n } from "@ui/i18n.js";
import { createWorkspace } from "@ui/workspace.js";
import { closePopoverMenu, isPopoverOpen } from "@ui/popover.js";
import { button, el } from "@ui/dom.js";
import { createSelectControl, createSettingsItem, openSettingsModal } from "@ui/settings.js";
import { copySyncBundle, openImportSyncModal } from "@ui/sync.js";
import { transport } from "../../src/app/transport";
import { topbar } from "../../src/views/topbar";
import { applyTheme, watchSystemTheme } from "../../src/kit/settings";

const root = document.querySelector<HTMLElement>("#app")!;
const THEME_KEY = "vobo_mobile_theme";

function loadTheme(): string {
  try {
    const v = window.localStorage.getItem(THEME_KEY);
    if (v === "light" || v === "dark" || v === "system") return v;
  } catch {}
  return "system";
}

function saveTheme(next: string) {
  try {
    window.localStorage.setItem(THEME_KEY, next);
  } catch {}
}

async function boot() {
  const i18n = createI18n();
  const { t, getLocale, getMode, setLocale } = i18n;
  let theme = loadTheme();
  applyTheme(theme);
  watchSystemTheme(() => applyTheme(theme));
  let versionText = "";
  void getVersion()
    .then((v) => {
      versionText = v;
    })
    .catch(() => {});

  const main = el("main");
  let tileNote = "";
  let tileBad = false;
  let settingsDialog: HTMLDialogElement | null = null;
  let redrawSettings: (() => void) | null = null;

  const openMobileSettings = () => {
    settingsDialog?.remove();
    const dialog = el("dialog") as HTMLDialogElement;
    dialog.id = "settings-dialog";
    settingsDialog = dialog;
    document.body.append(dialog);
    openSettingsModal(dialog, {
      t,
      theme: {
        get: () => theme,
        set: (next: string) => {
          theme = next;
          saveTheme(next);
          applyTheme(next);
        },
      },
      i18n: { getMode, getLocale, setLocale },
      onClose: () => {
        redrawSettings = null;
        dialog.remove();
        if (settingsDialog === dialog) settingsDialog = null;
      },
      sections: (redraw: () => void) => {
        redrawSettings = redraw;
        const themeControl = createSelectControl({
          value: theme,
          label: t("appearance"),
          focusKey: "mobile-theme",
          options: [
            ["system", t("theme_system")],
            ["light", t("theme_light")],
            ["dark", t("theme_dark")],
          ],
          onChange: (next: string) => {
            theme = next;
            saveTheme(next);
            applyTheme(next);
            redraw();
          },
        });

        const langControl = createSelectControl({
          value: getMode(),
          label: t("language"),
          focusKey: "mobile-lang",
          options: [
            ["auto", t("lang_auto")],
            ["zh-CN", t("lang_zh")],
            ["en", t("lang_en")],
          ],
          onChange: (next: string) => {
            setLocale(next);
            redraw();
          },
        });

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

        const copySyncBtn = button("button sm", t("sync_copy"), () => {
          tileNote = "";
          tileBad = false;
          void copySyncBundle({
            t,
            transport,
            triggerBtn: copySyncBtn,
            onNotify: (msg: string) => {
              tileNote = msg;
              tileBad = false;
              if (dialog.open) redraw();
            },
            onError: (msg: string) => {
              tileNote = msg;
              tileBad = true;
              if (dialog.open) redraw();
            },
          });
        });
        const syncControls = el(
          "div",
          "sync-actions",
          copySyncBtn,
          button("button sm", t("sync_import"), () => {
            dialog.close();
            openImportSyncModal({
              t,
              transport,
              onImported: async (next: { subscriptions?: Array<{ id: string; enabled?: boolean }> }) => {
                for (const sub of next?.subscriptions ?? []) {
                  if (sub.enabled !== false) {
                    await workspace.refresh(sub.id).catch(() => {});
                  }
                }
              },
            });
          }),
        );

        const items = [
          createSettingsItem({
            title: t("appearance"),
            sub: t("appearance_desc"),
            control: themeControl,
          }),
          createSettingsItem({
            title: t("language"),
            control: langControl,
          }),
          createSettingsItem({
            title: t("quick_tile"),
            control: tileBtn,
          }),
          createSettingsItem({
            title: t("sync"),
            sub: t("sync_desc"),
            control: syncControls,
          }),
        ];
        if (versionText) {
          items.push(
            createSettingsItem({
              title: t("version"),
              sub: `${t("brand")} v${versionText}`,
              monoSub: true,
              control: el("span", "muted mono", `v${versionText}`),
            }),
          );
        }
        return [
          {
            id: "general",
            label: t("settings_tab_general"),
            icon: "sliders",
            items,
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
    () => {},
  );
  root.replaceChildren(header.bar, main);
  const workspace = await createWorkspace({
    root: main,
    t,
    transport,
    systemProxy: false,
    hasSettings: false,
    canCameraScan: true,
    onChange: header.draw,
  });
  i18n.onChange(() => {
    workspace.refreshLanguage();
    redrawSettings?.();
  });
  await onBackButtonPress(() => {
    if (isPopoverOpen()) return closePopoverMenu();
    const dialog = Array.from(document.querySelectorAll<HTMLDialogElement>("dialog[open]")).pop();
    if (dialog) return dialog.close();
    void invoke("move_to_back");
  });
}
void boot().catch((e) => root.append(el("p", "feedback is-bad", String(e))));
