import "../../src/styles/index.css";
import { onBackButtonPress } from "@tauri-apps/api/app";
import { invoke } from "@tauri-apps/api/core";
import { createI18n } from "@ui/i18n.js";
import { createWorkspace } from "@ui/workspace.js";
import { closePopoverMenu, isPopoverOpen } from "@ui/popover.js";
import { el } from "@ui/dom.js";
import { transport } from "../../src/app/transport";
import { topbar } from "../../src/views/topbar";
import { applyTheme, watchSystemTheme } from "../../src/kit/settings";

const root = document.querySelector<HTMLElement>("#app")!;
async function boot() {
  const { t } = createI18n();
  applyTheme("system");
  watchSystemTheme(() => applyTheme("system"));
  const main = el("main");
  const header = topbar(
    t,
    () => workspace.recheck(),
    () => workspace.toggleCore(),
    () => workspace.diagnostics(),
  );
  root.replaceChildren(header.bar, main);
  const workspace = await createWorkspace({
    root: main, t, transport, systemProxy: false, canCameraScan: true, onChange: header.draw,
  });
  await onBackButtonPress(() => {
    if (isPopoverOpen()) return closePopoverMenu();
    const dialog = Array.from(document.querySelectorAll<HTMLDialogElement>("dialog[open]")).pop();
    if (dialog) return dialog.close();
    void invoke("move_to_back");
  });
}
void boot().catch((e) => root.append(el("p", "feedback is-bad", String(e))));
