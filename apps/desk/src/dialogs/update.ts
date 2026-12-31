import { invoke } from "@tauri-apps/api/core";
import { button, el } from "@ui/dom.js";
import { createIconButton } from "@ui/icons.js";
import {
  bindDialogBackdropClose,
  createAutoInstallTracker,
  formatBytes,
  formatShortDate,
  formatUpdateProgress,
  formatUpdateTrustLine,
  formatVersionTransition,
  isActionableUpdateState,
  renderReleaseNotes,
  shouldAutoCloseUpdateModal,
} from "../kit/panel";
import type { Text, Update } from "../model/types";

export const RELEASES_PAGE_URL = "https://github.com/Hxgh/vobo/releases";

export const updateLabels: Record<string, string> = {
  idle: "update_not_checked",
  checking: "checking",
  up_to_date: "up_to_date",
  available: "update_available",
  downloading: "downloading",
  paused: "update_paused",
  ready: "update_ready",
  installing: "installing",
  restart_required: "restart",
  error: "update_failed",
};

export function updateDialog(t: Text, currentVersion: () => string, onState: (next: Update) => void) {
  const dialog = el("dialog") as HTMLDialogElement;
  dialog.id = "update-dialog";
  dialog.setAttribute("aria-labelledby", "update-title");
  const title = el("h2");
  title.id = "update-title";
  const badge = el("span", "kit-badge");
  const metaEl = el("span", "update-meta");
  const head = el("div", "update-head", el("div", "update-title-row", title, badge), metaEl);
  const header = el("div", "dialog-header", head);
  const body = el("div", "dialog-body");
  const footer = el("div", "dialog-footer");
  const error = el("p", "settings-note is-bad");
  error.setAttribute("role", "alert");
  const fill = el("span");
  const track = el("div", "update-progress", fill);
  track.setAttribute("role", "progressbar");
  const amount = el("span");
  const rate = el("span");
  const progress = el("div", "stack", track, el("div", "quota-meta muted", amount, rate));
  dialog.append(header, body, footer);
  document.body.append(dialog);

  let state: Update = { status: "idle" };
  let release: Update | undefined;
  let pending = "";
  const autoInstall = createAutoInstallTracker();
  const installing = () => pending === "install_update" || state.status === "installing";
  const unbind = bindDialogBackdropClose(dialog, () => !installing());
  const close = () => { if (!installing()) dialog.close(); };

  async function act(command: string) {
    if (pending) return;
    pending = command;
    error.textContent = "";
    render();
    const before = state;
    try {
      const next = await invoke<Update>(command, command === "check_update" ? { silent: false } : {});
      // Progress events can arrive before the command returns its initial snapshot.
      if (before === state || command === "check_update" || command === "install_update") onState(next);
    } catch (e) {
      if (command === "download_update") autoInstall.disarm();
      error.textContent = String(e);
    } finally {
      pending = "";
      render();
    }
  }

  function drawProgress() {
    const prog = formatUpdateProgress(state);
    track.classList.toggle("is-indeterminate", prog.percent === null);
    track.classList.toggle("is-paused", state.status === "paused");
    track.setAttribute("aria-label", t("download_update"));
    if (prog.percent === null) track.removeAttribute("aria-valuenow");
    else track.setAttribute("aria-valuenow", String(prog.percent));
    fill.style.width = prog.percent === null ? "" : prog.percent + "%";
    amount.textContent = [prog.percent !== null ? `${prog.percent}%` : "", prog.transferred].filter(Boolean).join(" · ");
    rate.textContent = prog.speed;
  }

  function render() {
    if (!dialog.open) return;
    const status = installing() ? "installing" : pending === "check_update" ? "checking" : state.status;
    if (shouldAutoCloseUpdateModal({ status })) {
      dialog.close();
      return;
    }

    title.textContent = t(updateLabels[status]);
    const version = formatVersionTransition(state.current || release?.current || currentVersion(), state.version);
    badge.textContent = version;
    badge.hidden = !version;
    const uiLocale = document.documentElement.lang || "en";
    const meta = [
      formatShortDate(release?.pub_date),
      formatBytes(state.size || state.total || release?.size || release?.total),
      formatUpdateTrustLine({ license: "MIT", minisign: "required", locale: uiLocale }),
    ].filter(Boolean).join(" · ");
    metaEl.textContent = status === "available" || status === "ready" ? meta : "";
    header.replaceChildren(head);
    if (!installing()) header.append(createIconButton({ icon: "close", title: t("close"), onClick: close }));

    body.replaceChildren();
    if (status === "downloading" || status === "paused") {
      drawProgress();
      body.append(progress);
    }
    if (status === "installing" || status === "checking") {
      const indet = el("div", "update-progress is-indeterminate", el("span"));
      indet.setAttribute("role", "progressbar");
      body.append(indet);
    }
    if (status === "ready") {
      body.append(el("div", "settings-note is-warn", t("update_ready_hint")));
    }
    if (status === "restart_required") {
      body.append(el("div", "settings-note is-warn", t("restart_hint")));
    }
    if (release && (status === "available" || status === "ready")) {
      const notes = el("div", "update-notes-body");
      renderReleaseNotes(notes, release.notes, t("update_empty_notes"));
      body.append(el("div", "update-notes-panel", el("div", "settings-group-title", t("update_notes")), notes));
    }
    if (status === "error" && !error.textContent) error.textContent = state.message ?? "";
    error.hidden = status === "restart_required" || !error.textContent;
    if (!error.hidden) body.append(error);

    const link = button("text-action", "GitHub Releases", () => {
      const url = release?.release_url;
      void invoke("open_url", { url: url?.startsWith(RELEASES_PAGE_URL + "/") ? url : RELEASES_PAGE_URL })
        .catch((e) => { error.textContent = String(e); render(); });
    });
    footer.replaceChildren(link);
    const action = (label: string, cmd: string, primary = true) => {
      const btn = button(primary ? "button primary" : "button", t(label), () => void act(cmd));
      btn.disabled = Boolean(pending);
      footer.append(btn);
    };
    if (status === "ready") {
      footer.append(button("button", t("update_later"), close));
      action("install_restart", "install_update");
    } else if (status === "restart_required") {
      footer.append(button("button primary", t("close"), close));
    } else if (status === "downloading") {
      const cancelBtn = button("button", t("cancel"), () => { autoInstall.disarm(); void act("cancel_update"); });
      const pauseBtn = button("button", t("pause"), () => { autoInstall.disarm(); void act("pause_update"); });
      cancelBtn.disabled = pauseBtn.disabled = Boolean(pending);
      footer.append(cancelBtn, pauseBtn);
    } else if (status === "paused") {
      const cancelBtn = button("button", t("cancel"), () => { autoInstall.disarm(); void act("cancel_update"); });
      cancelBtn.disabled = Boolean(pending);
      footer.append(cancelBtn);
      action("resume", "download_update");
    } else if (status === "available") {
      footer.append(button("button", t("update_later"), close));
      const oneClick = button(
        "button primary",
        uiLocale.startsWith("zh") ? "立即更新并重启" : "Update & restart",
        () => { autoInstall.arm(); void act("download_update"); },
      );
      oneClick.disabled = Boolean(pending);
      footer.append(oneClick);
    } else if (status === "error") {
      footer.append(button("button", t("close"), close));
      const retry = state.stage === "install" ? "install_update"
        : state.stage === "download" ? "download_update" : "check_update";
      action("retry", retry);
    }
  }

  return {
    open() {
      if (!isActionableUpdateState(state)) return;
      document.querySelector<HTMLDialogElement>("#settings-dialog[open]")?.close();
      if (!dialog.open) dialog.showModal();
      render();
    },
    update(next: Update) {
      const progressOnly = next.status === "downloading" && state.status === next.status && state.version === next.version;
      if (next.version !== release?.version) release = undefined;
      if (next.status === "available" || next.status === "ready") release = next;
      state = next;
      if (autoInstall.shouldTriggerInstall(next)) {
        void act("install_update");
      }
      if (dialog.open && shouldAutoCloseUpdateModal(next)) {
        dialog.close();
        return;
      }
      if (progressOnly && dialog.open) drawProgress();
      else {
        error.textContent = "";
        render();
      }
    },
    render,
    destroy() {
      unbind();
      dialog.remove();
    },
  };
}
