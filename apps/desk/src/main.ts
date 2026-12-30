import "./styles/index.css";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { listen } from "@tauri-apps/api/event";
import { invoke } from "@tauri-apps/api/core";
import { createI18n } from "@ui/i18n.js";
import { createWorkspace } from "@ui/workspace.js";
import { el } from "@ui/dom.js";
import { applyHeaderStyle, applyTheme, watchSystemTheme } from "./kit/settings";
import { transport } from "./app/transport";
import { windowChrome } from "./ui/window";
import { topbar } from "./views/topbar";
import { settings } from "./dialogs/settings";
import type { Preferences } from "./model/types";

const root = document.querySelector<HTMLElement>("#app")!;
const error = el("p", "feedback is-bad");
error.setAttribute("role", "alert");
root.append(error);
function report(e: unknown) {
  error.textContent = String(e);
}
window.addEventListener("unhandledrejection", (e) => report(e.reason));

async function boot() {
  const prefs = await invoke<Preferences>("get_preferences");
  const i18n = createI18n();
  const win = getCurrentWindow();
  const syncLocale = () => {
    document.title = i18n.t("brand");
    void win.setTitle(document.title).catch(report);
    void invoke("set_locale", { locale: i18n.getLocale() }).catch(() => {});
  };
  const isAndroid = /Android/i.test(navigator.userAgent);
  const syncSystemBars = (mode: Preferences["theme"]) => {
    if (isAndroid) void invoke("sync_android_theme", { mode }).catch(() => {});
  };
  function apply(p: Preferences) {
    Object.assign(prefs, p);
    i18n.setLocale(p.language);
    document.documentElement.dataset.scale = p.scale;
    applyHeaderStyle(p.header);
    applyTheme(p.theme);
    void win.setTheme(p.theme === "system" ? null : p.theme).catch(report);
    syncSystemBars(p.theme);
    syncLocale();
  }
  apply(prefs);
  const offTheme = watchSystemTheme(() => {
    applyTheme(prefs.theme);
    if (prefs.theme === "system") syncSystemBars("system");
  });
  const main = el("main");
  const header = topbar(
    i18n.t,
    () => workspace.recheck(),
    () => workspace.toggleCore(),
    () => workspace.diagnostics(),
    () => dialog.open(),
    () => dialog.openUpdate(),
  );
  root.replaceChildren(header.bar, error, main);
  const winChrome = windowChrome(header.bar, i18n.t);
  const offError = await listen<string>("desk-error", (e) => report(e.payload));
  const workspace = await createWorkspace({
    root: main,
    t: i18n.t,
    transport,
    systemProxy: true,
    channelLayout: "parallel_ports",
    hasSettings: true,
    canCameraScan: false,
    onChange: header.draw,
  });
  const dialog = settings(
    i18n.t,
    prefs,
    apply,
    {
      network: workspace.network,
      getConfig: workspace.getConfig,
      commit: workspace.commit,
      refresh: workspace.refresh,
      addSubscription: workspace.addSubscription,
      editSubscription: workspace.editSubscription,
    },
    header.setUpdate,
  );
  const offLanguage = i18n.onChange(() => {
    syncLocale();
    winChrome.refreshLanguage();
    workspace.refreshLanguage();
    dialog.refreshLanguage();
  });
  window.addEventListener(
    "pagehide",
    () => {
      offLanguage();
      offTheme();
      winChrome.destroy();
      offError();
      dialog.destroy();
      workspace.destroy();
      i18n.destroy();
    },
    { once: true },
  );
}
void boot().catch(report);
