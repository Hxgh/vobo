import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getVersion } from "@tauri-apps/api/app";
import { el, button } from "@ui/dom.js";
import {
  DURATION_PRESETS,
  confirmAction,
  createDurationControl,
  formatDuration,
} from "@ui/forms.js";
import { bytes } from "@ui/diag-views.js";
import { createIconButton } from "@ui/icons.js";
import { VOBO_DEFAULTS, parseThresholds } from "@ui/workspace.js";
import {
  createSelectControl,
  createSettingsItem,
  createSwitchControl,
  openSettingsModal,
} from "@ui/settings.js";
import { copySyncBundle, openImportSyncModal } from "@ui/sync.js";
import { transport } from "../app/transport";
import { formatUpdateProgress, isActionableUpdateState, startUpdateLifecycle } from "../kit/panel";
import { RELEASES_PAGE_URL, updateDialog, updateLabels } from "./update";
import type { Preferences, Text, Update, WindowSizeSnapshot } from "../model/types";

type Subscription = {
  id: string;
  name: string;
  url?: string;
  enabled?: boolean;
  priority?: number;
  update_interval_secs?: number;
  node_count?: number;
  last_refresh?: number;
  userinfo?: { upload: number; download: number; total: number; expire?: number };
};

type ConfigSnapshot = {
  default_channel: {
    enabled?: boolean;
    port: number;
    fallback_policy?: string;
    rule_update_interval_secs?: number;
    active_subscription_id?: string | null;
    auto_fallback_subscriptions?: boolean;
    empty_region_policy?: string;
    allow_lan?: boolean;
    listen_host?: string;
    allowed_ips?: string[];
    auth?: { username: string; password: string } | null;
    take_system_proxy?: boolean;
  };
  policy?: {
    refresh_route?: string;
    latency_thresholds_ms?: number[];
    sample_interval_secs?: number;
    degrade_confirm_count?: number;
    min_dwell_secs?: number;
    circuit_breaker_base_secs?: number;
    exclude_info_nodes?: boolean;
    max_multiplier?: number;
    excluded_transit_transports?: string[];
    allowed_protocols?: string[];
    excluded_protocols?: string[];
  };
  subscriptions: Subscription[];
};

export type SettingsActions = {
  network: () => void;
  getConfig: () => ConfigSnapshot | null;
  commit: (change: (cfg: ConfigSnapshot) => void) => Promise<void>;
  refresh: (id: string) => Promise<unknown>;
  addSubscription: (onSaved?: () => void) => void;
  editSubscription: (source: Subscription, onSaved?: () => void) => void;
};

function parseList(raw: string) {
  return raw
    .split(/[\s,，]+/)
    .map((s) => s.trim())
    .filter(Boolean);
}

function sameArray<T>(a: T[] | undefined, b: T[]) {
  const arr = a ?? [];
  return arr.length === b.length && arr.every((item, idx) => item === b[idx]);
}

export function settings(
  t: Text,
  initial: Preferences,
  apply: (prefs: Preferences) => void,
  actions: SettingsActions,
  onUpdate?: (next: Update) => void,
) {
  let prefs = initial;
  let state: Update = { status: "idle" };
  let versionText = "";
  let windowSize: WindowSizeSnapshot | null = null;
  let autostartSupported = true;
  let generalError = "";
  let windowError = "";
  let subError = "";
  let policyError = "";
  let aboutError = "";
  let refreshingSubId: string | null = null;
  let redrawOpen: (() => void) | null = null;
  let dialogEl: HTMLDialogElement | null = null;
  let offSizeEvent: (() => void) | null = null;

  const updates = updateDialog(t, () => versionText, setUpdate);

  function formatSettingsUpdateSub(u: Update) {
    if (u.status === "downloading" || u.status === "paused") {
      return formatUpdateProgress(u).detail || t(updateLabels[u.status]);
    }
    if (u.status === "error") return u.message || t("update_failed");
    return [t(updateLabels[u.status]), u.version ? `v${u.version}` : ""].filter(Boolean).join(" · ");
  }

  function setUpdate(next: Update) {
    const progressOnly = next.status === "downloading" && state.status === "downloading" && state.version === next.version;
    const changed = state.status !== next.status || state.version !== next.version || state.message !== next.message;
    state = next;
    updates.update(next);
    onUpdate?.(next);
    if (progressOnly) {
      const subText = dialogEl?.open
        ? dialogEl.querySelector<HTMLElement>('.settings-item-sub-text[data-update-status="1"]')
        : null;
      if (subText) subText.textContent = formatSettingsUpdateSub(next);
      return;
    }
    if (changed) redrawOpen?.();
  }

  async function checkUpdatesInline() {
    if (
      state.status === "checking" ||
      state.status === "downloading" ||
      state.status === "paused" ||
      state.status === "ready" ||
      state.status === "installing" ||
      state.status === "restart_required"
    ) {
      if (isActionableUpdateState(state)) {
        dialogEl?.close();
        updates.open();
      }
      return;
    }
    setUpdate({ status: "checking" });
    try {
      const next = await invoke<Update>("check_update", { silent: false });
      setUpdate(next);
      if (isActionableUpdateState(next)) {
        dialogEl?.close();
        updates.open();
      }
    } catch (e) {
      setUpdate({ status: "error", stage: "check", message: String(e) });
    }
  }

  void getVersion().then((v) => {
    versionText = v;
    updates.render();
    redrawOpen?.();
  }).catch((e) => {
    aboutError = String(e);
    redrawOpen?.();
  });

  const destroyUpdate = startUpdateLifecycle<Update>({
    getState: () => invoke("update_state"),
    check: (silent) => invoke("check_update", { silent }),
    subscribe: (cb) => listen<Update>("kit-update-state", (e) => cb(e.payload)),
    onState: setUpdate,
  });

  function syncWindowSizeDom(snap: WindowSizeSnapshot) {
    windowSize = snap;
    if (!dialogEl?.open) return;
    const sizeVal = dialogEl.querySelector<HTMLElement>("[data-win-size-val]");
    if (sizeVal) sizeVal.textContent = `${snap.width} × ${snap.height}`;
    const resetBtn = dialogEl.querySelector<HTMLButtonElement>("[data-win-size-reset]");
    if (resetBtn) resetBtn.disabled = snap.is_default;
  }

  function detachSizeListener() {
    offSizeEvent?.();
    offSizeEvent = null;
  }

  function open(initialSection?: string) {
    dialogEl?.close();
    detachSizeListener();
    const dialog = el("dialog") as HTMLDialogElement;
    dialog.id = "settings-dialog";
    document.body.append(dialog);
    dialogEl = dialog;
    generalError = "";
    windowError = "";
    subError = "";
    policyError = "";

    void invoke<WindowSizeSnapshot>("get_window_size")
      .then((snap) => {
        if (dialogEl === dialog) syncWindowSizeDom(snap);
      })
      .catch(() => {});

    void invoke<boolean>("autostart_supported")
      .then((supported) => {
        autostartSupported = Boolean(supported);
        if (dialogEl === dialog) redrawOpen?.();
      })
      .catch(() => {});

    let disposed = false;
    void listen<WindowSizeSnapshot>("window-size-changed", (e) => {
      if (dialogEl === dialog) syncWindowSizeDom(e.payload);
    }).then((unlisten) => {
      if (disposed || dialogEl !== dialog) {
        unlisten();
      } else {
        offSizeEvent = unlisten;
      }
    });

    const save = async (
      patch: Partial<Preferences>,
      redraw: () => void,
      setErr: (msg: string) => void = (msg) => (generalError = msg),
    ) => {
      setErr("");
      try {
        prefs = await invoke<Preferences>("save_preferences", { prefs: { ...prefs, ...patch } });
        apply(prefs);
      } catch (e) {
        setErr(String(e));
      }
      redraw();
    };

    const saveConfig = async (
      setErr: (msg: string) => void,
      change: (cfg: ConfigSnapshot) => void,
      redraw: () => void,
    ) => {
      setErr("");
      try {
        await actions.commit(change);
      } catch (e) {
        setErr(String(e));
      }
      redraw();
    };

    const noteBanner = (text: string, cls = "") =>
      el("div", cls ? `settings-note ${cls}` : "settings-note", text);

    const groupResetAction = (disabled: boolean, onClick: () => void) => {
      const btn = button("text-action settings-group-action", t("reset_defaults"), onClick);
      btn.type = "button";
      btn.disabled = disabled;
      return btn;
    };

    const choice = (
      key: keyof Preferences,
      label: string,
      options: [string, string][],
      redraw: () => void,
      setErr?: (msg: string) => void,
      sub?: string | null,
    ) =>
      createSettingsItem({
        title: t(label),
        sub,
        control: createSelectControl({
          label: t(label),
          value: String(prefs[key]),
          focusKey: String(key),
          options: options.map(([v, k]) => [v, t(k)]),
          onChange: (v) => void save({ [key]: v } as Partial<Preferences>, redraw, setErr),
        }),
      });

    const textRow = (
      titleKey: string,
      val: string,
      focusKey: string,
      onCommit: (next: string) => void,
      opts: { placeholder?: string; title?: string; mono?: boolean } = {},
    ) => {
      const input = el("input", opts.mono ? "mono" : "") as HTMLInputElement;
      input.type = "text";
      input.value = val;
      input.dataset.settingFocus = focusKey;
      input.setAttribute("aria-label", t(titleKey));
      if (opts.placeholder) input.placeholder = opts.placeholder;
      if (opts.title) input.title = opts.title;
      input.addEventListener("change", () => onCommit(input.value));
      return createSettingsItem({ title: t(titleKey), control: input });
    };

    const numberRow = (
      titleKey: string,
      val: number,
      focusKey: string,
      onCommit: (next: number) => void,
      opts: { min?: string; max?: string; step?: string; suffix?: string; title?: string } = {},
    ) => {
      const input = el("input", "mono") as HTMLInputElement;
      input.type = "number";
      input.value = String(val);
      input.dataset.settingFocus = focusKey;
      input.setAttribute("aria-label", t(titleKey));
      if (opts.min != null) input.min = opts.min;
      if (opts.max != null) input.max = opts.max;
      if (opts.step != null) input.step = opts.step;
      if (opts.title) input.title = opts.title;
      input.addEventListener("change", () => onCommit(Number(input.value)));
      const control = opts.suffix
        ? el("div", "input-affix", input, el("span", "input-suffix", opts.suffix))
        : input;
      return createSettingsItem({ title: t(titleKey), control });
    };

    const durationRow = (
      titleKey: string,
      val: number,
      focusKey: string,
      opts: {
        presets: number[];
        min: number;
        max: number;
        zeroLabel?: string;
        title?: string;
      },
      onCommit: (next: number) => void,
      onInvalid: (msg: string) => void,
    ) => {
      const ctl = createDurationControl({
        t,
        label: t(titleKey),
        value: val,
        presets: opts.presets,
        min: opts.min,
        max: opts.max,
        zeroLabel: opts.zeroLabel,
        focusKey,
        title: opts.title,
        onChange: onCommit,
        onInvalid,
      });
      return createSettingsItem({ title: t(titleKey), control: ctl.el });
    };

    const windowSection = (redraw: () => void) => {
      const resetWinBtn = button("button", t("reset_window"), () => {
        windowError = "";
        void invoke<WindowSizeSnapshot>("reset_window")
          .then((snap) => syncWindowSizeDom(snap))
          .catch((e) => {
            windowError = String(e);
            redraw();
          });
      });
      resetWinBtn.type = "button";
      resetWinBtn.setAttribute("data-win-size-reset", "1");
      resetWinBtn.dataset.settingFocus = "window-reset";
      resetWinBtn.disabled = windowSize ? windowSize.is_default : true;

      const sizeText = windowSize ? `${windowSize.width} × ${windowSize.height}` : "—";

      const headerItem = createSettingsItem({
        title: t("header"),
        sub: t("header_desc"),
        control: createSelectControl({
          label: t("header"),
          value: prefs.header,
          focusKey: "header",
          options: [
            ["standard", `${t("standard")} (52px)`],
            ["compact", `${t("compact")} (40px)`],
          ],
          onChange: (v) =>
            void save({ header: v as Preferences["header"] }, redraw, (msg) => (windowError = msg)),
        }),
      });

      const closeBehaviorItem = createSettingsItem({
        title: t("close_behavior"),
        sub: prefs.tray ? t("close_tray_desc") : t("close_quit_desc"),
        control: createSelectControl({
          label: t("close_behavior"),
          value: prefs.tray ? "tray" : "quit",
          focusKey: "close_behavior",
          options: [
            ["tray", t("close_tray")],
            ["quit", t("close_quit")],
          ],
          onChange: (v) => void save({ tray: v === "tray" }, redraw, (msg) => (windowError = msg)),
        }),
      });

      const autostartItem = createSettingsItem({
        title: t("auto_start"),
        sub: autostartSupported ? (prefs.tray ? t("autostart_desc") : t("autostart_desc_window")) : t("autostart_uninstalled"),
        control: createSwitchControl({
          checked: prefs.autostart,
          label: t("auto_start"),
          disabled: !autostartSupported,
          focusKey: "autostart",
          onToggle: (v) => void save({ autostart: v }, redraw, (msg) => (windowError = msg)),
        }),
      });

      return {
        id: "window",
        label: t("window_launch_tab"),
        icon: "window",
        groups: [
          {
            title: t("window_group"),
            items: [
              headerItem,
              createSettingsItem({
                title: t("window_size"),
                sub: sizeText,
                monoSub: true,
                subAttrs: { "data-win-size-val": "1" },
                control: resetWinBtn,
              }),
            ],
          },
          {
            title: t("behavior_group"),
            items: [closeBehaviorItem, autostartItem],
          },
        ],
        note: windowError ? noteBanner(windowError, "is-bad") : null,
      };
    };

    const subscriptionsSection = (redraw: () => void) => {
      const cfg = actions.getConfig();
      const d = cfg?.default_channel;
      const list = cfg?.subscriptions ?? [];
      const primaryId = d?.active_subscription_id ?? null;
      const autoFallbackOn = d?.auto_fallback_subscriptions !== false;

      const subRows = list.length
        ? list.map((source) => {
            const isPrimary = source.id === primaryId;
            const q = source.userinfo;
            const info = [
              `${t("priority")} ${source.priority ?? 0}`,
              formatDuration(t, source.update_interval_secs ?? 43200, { zeroLabel: t("manual_only") }),
              source.node_count != null ? `${source.node_count} ${t("nodes_unit")}` : "",
              q?.total ? `${bytes(q.download + q.upload)} / ${bytes(q.total)}` : "",
            ]
              .filter(Boolean)
              .join(" · ");
            const primaryBtn = button("button sm", isPrimary ? t("primary") : t("set_primary"), () => {
              void saveConfig(
                (msg) => (subError = msg),
                (c) => {
                  c.default_channel.active_subscription_id = source.id;
                },
                redraw,
              );
            });
            if (isPrimary) primaryBtn.disabled = true;
            const refreshBtn = createIconButton({
              icon: "refresh",
              title: t("refresh"),
              size: "sm",
              variant: "ghost",
              spinning: refreshingSubId === source.id,
              onClick: () => {
                if (refreshingSubId) return;
                subError = "";
                refreshingSubId = source.id;
                redraw();
                void actions
                  .refresh(source.id)
                  .catch((e) => {
                    subError = String(e);
                  })
                  .finally(() => {
                    refreshingSubId = null;
                    redraw();
                  });
              },
            });
            refreshBtn.disabled = refreshingSubId === source.id;
            const editBtn = createIconButton({
              icon: "edit",
              title: t("edit"),
              size: "sm",
              variant: "ghost",
              onClick: () => actions.editSubscription(source, redraw),
            });
            const deleteBtn = createIconButton({
              icon: "trash",
              title: t("delete"),
              size: "sm",
              variant: "ghost",
              onClick: () =>
                confirmAction(t, source.name, () => {
                  void saveConfig(
                    (msg) => (subError = msg),
                    (c) => {
                      c.subscriptions = c.subscriptions.filter((s) => s.id !== source.id);
                      if (c.default_channel.active_subscription_id === source.id)
                        c.default_channel.active_subscription_id = c.subscriptions[0]?.id ?? null;
                      if (!c.subscriptions.length) c.default_channel.enabled = false;
                    },
                    redraw,
                  );
                }),
            });
            return createSettingsItem({
              title: source.name,
              sub: info,
              monoSub: true,
              control: el("div", "settings-inline-actions settings-sub-actions", primaryBtn, refreshBtn, editBtn, deleteBtn),
            });
          })
        : [
            createSettingsItem({
              title: t("subscriptions"),
              control: el("span", "muted", "—"),
            }),
          ];

      return {
        id: "subscriptions",
        label: t("subscriptions"),
        icon: "globe",
        action: button("button sm", t("add_subscription"), () =>
          actions.addSubscription(redraw),
        ),
        groups: [
          {
            action: groupResetAction(
              autoFallbackOn === VOBO_DEFAULTS.auto_fallback_subscriptions,
              () =>
                void saveConfig(
                  (msg) => (subError = msg),
                  (c) => {
                    c.default_channel.auto_fallback_subscriptions = VOBO_DEFAULTS.auto_fallback_subscriptions;
                  },
                  redraw,
                ),
            ),
            items: [
              createSettingsItem({
                title: t("auto_fallback"),
                sub: t("auto_fallback_hint"),
                control: createSwitchControl({
                  checked: autoFallbackOn,
                  label: t("auto_fallback"),
                  focusKey: "auto_fallback_subscriptions",
                  onToggle: (next) =>
                    void saveConfig(
                      (msg) => (subError = msg),
                      (c) => {
                        c.default_channel.auto_fallback_subscriptions = next;
                      },
                      redraw,
                    ),
                }),
              }),
            ],
          },
          {
            cls: "settings-sub-list",
            items: subRows,
          },
        ],
        note: subError ? noteBanner(subError, "is-bad") : null,
      };
    };

    const policySection = (redraw: () => void) => {
      const cfg = actions.getConfig();
      const d = cfg?.default_channel;
      const p = cfg?.policy ?? {};
      const commitPolicy = (fn: (c: ConfigSnapshot) => void) =>
        void saveConfig((msg) => (policyError = msg), fn, redraw);

      const showInlinePolicyError = (msg: string) => {
        policyError = msg;
        const banner = dialog.querySelector<HTMLElement>("[data-policy-error]");
        if (banner) banner.textContent = msg;
      };

      const ruleInterval = d?.rule_update_interval_secs ?? VOBO_DEFAULTS.rule_update_interval_secs;
      const refreshRoute = p.refresh_route ?? VOBO_DEFAULTS.refresh_route;
      const fallbackPolicy = d?.fallback_policy ?? VOBO_DEFAULTS.fallback_policy;
      const isUpdateDefault =
        refreshRoute === VOBO_DEFAULTS.refresh_route &&
        ruleInterval === VOBO_DEFAULTS.rule_update_interval_secs &&
        fallbackPolicy === VOBO_DEFAULTS.fallback_policy;

      const sampleInterval = p.sample_interval_secs ?? VOBO_DEFAULTS.sample_interval_secs;
      const thresholds = p.latency_thresholds_ms ?? VOBO_DEFAULTS.latency_thresholds_ms;
      const degradeConfirm = p.degrade_confirm_count ?? VOBO_DEFAULTS.degrade_confirm_count;
      const minDwell = p.min_dwell_secs ?? VOBO_DEFAULTS.min_dwell_secs;
      const breakerBase = p.circuit_breaker_base_secs ?? VOBO_DEFAULTS.circuit_breaker_base_secs;
      const emptyRegion = d?.empty_region_policy ?? VOBO_DEFAULTS.empty_region_policy;
      const excludeInfo = p.exclude_info_nodes ?? VOBO_DEFAULTS.exclude_info_nodes;
      const maxMult = p.max_multiplier ?? VOBO_DEFAULTS.max_multiplier;
      const excludedTransports = p.excluded_transit_transports ?? VOBO_DEFAULTS.excluded_transit_transports;
      const allowedProtos = p.allowed_protocols ?? VOBO_DEFAULTS.allowed_protocols;
      const excludedProtos = p.excluded_protocols ?? VOBO_DEFAULTS.excluded_protocols;

      const isSelectionDefault =
        sampleInterval === VOBO_DEFAULTS.sample_interval_secs &&
        sameArray(thresholds, VOBO_DEFAULTS.latency_thresholds_ms) &&
        degradeConfirm === VOBO_DEFAULTS.degrade_confirm_count &&
        minDwell === VOBO_DEFAULTS.min_dwell_secs &&
        breakerBase === VOBO_DEFAULTS.circuit_breaker_base_secs &&
        emptyRegion === VOBO_DEFAULTS.empty_region_policy &&
        excludeInfo === VOBO_DEFAULTS.exclude_info_nodes &&
        maxMult === VOBO_DEFAULTS.max_multiplier &&
        sameArray(excludedTransports, VOBO_DEFAULTS.excluded_transit_transports) &&
        sameArray(allowedProtos, VOBO_DEFAULTS.allowed_protocols) &&
        sameArray(excludedProtos, VOBO_DEFAULTS.excluded_protocols);

      const listenPort = d?.port ?? VOBO_DEFAULTS.listen_port;
      const listenHost = d?.listen_host ?? VOBO_DEFAULTS.listen_host;
      const takeSysProxy = Boolean(d?.take_system_proxy);
      const authBlocksSysProxy = Boolean(d?.auth?.username);
      const isListenDefault =
        listenPort === VOBO_DEFAULTS.listen_port &&
        listenHost === VOBO_DEFAULTS.listen_host &&
        takeSysProxy === VOBO_DEFAULTS.take_system_proxy &&
        !d?.allow_lan &&
        !(d?.allowed_ips?.length) &&
        !d?.auth;

      const policyNote = noteBanner(policyError, "is-bad");
      policyNote.dataset.policyError = "1";

      return {
        id: "policy",
        label: t("policy"),
        icon: "layers",
        groups: [
          {
            title: t("update_and_route"),
            action: groupResetAction(isUpdateDefault, () =>
              commitPolicy((c) => {
                c.default_channel.rule_update_interval_secs = VOBO_DEFAULTS.rule_update_interval_secs;
                c.default_channel.fallback_policy = VOBO_DEFAULTS.fallback_policy;
                c.policy = { ...c.policy, refresh_route: VOBO_DEFAULTS.refresh_route };
              }),
            ),
            items: [
              createSettingsItem({
                title: t("fallback_policy"),
                sub: t("fallback_policy_desc"),
                control: createSelectControl({
                  label: t("fallback_policy"),
                  value: fallbackPolicy,
                  focusKey: "fallback_policy",
                  options: [
                    ["default_proxy", t("fallback_proxy")],
                    ["direct", t("fallback_direct")],
                  ],
                  onChange: (v) =>
                    commitPolicy((c) => {
                      c.default_channel.fallback_policy = v;
                    }),
                }),
              }),
              createSettingsItem({
                title: t("refresh_route"),
                control: createSelectControl({
                  label: t("refresh_route"),
                  value: refreshRoute,
                  focusKey: "refresh_route",
                  options: [
                    ["proxy_first", t("proxy_first_short")],
                    ["direct_first", t("direct_first_short")],
                  ],
                  onChange: (v) =>
                    commitPolicy((c) => {
                      c.policy = { ...c.policy, refresh_route: v };
                    }),
                }),
              }),
              durationRow(
                "rule_interval_short",
                ruleInterval,
                "rule_update_interval_secs",
                {
                  presets: DURATION_PRESETS.rules,
                  min: 0,
                  max: 31536000,
                  zeroLabel: t("manual_only"),
                  title: t("zero_disables"),
                },
                (v) =>
                  commitPolicy((c) => {
                    c.default_channel.rule_update_interval_secs = v;
                  }),
                showInlinePolicyError,
              ),
            ],
          },
          {
            title: t("selection_policy"),
            action: groupResetAction(isSelectionDefault, () =>
              commitPolicy((c) => {
                c.default_channel.empty_region_policy = VOBO_DEFAULTS.empty_region_policy;
                c.policy = {
                  ...c.policy,
                  sample_interval_secs: VOBO_DEFAULTS.sample_interval_secs,
                  latency_thresholds_ms: [...VOBO_DEFAULTS.latency_thresholds_ms],
                  degrade_confirm_count: VOBO_DEFAULTS.degrade_confirm_count,
                  min_dwell_secs: VOBO_DEFAULTS.min_dwell_secs,
                  circuit_breaker_base_secs: VOBO_DEFAULTS.circuit_breaker_base_secs,
                  exclude_info_nodes: VOBO_DEFAULTS.exclude_info_nodes,
                  max_multiplier: VOBO_DEFAULTS.max_multiplier,
                  excluded_transit_transports: [...VOBO_DEFAULTS.excluded_transit_transports],
                  allowed_protocols: [...VOBO_DEFAULTS.allowed_protocols],
                  excluded_protocols: [...VOBO_DEFAULTS.excluded_protocols],
                };
              }),
            ),
            items: [
              durationRow(
                "sample_interval_short",
                sampleInterval,
                "sample_interval_secs",
                {
                  presets: DURATION_PRESETS.sample,
                  min: 10,
                  max: 3600,
                },
                (v) =>
                  commitPolicy((c) => {
                    c.policy = { ...c.policy, sample_interval_secs: v };
                  }),
                showInlinePolicyError,
              ),
              textRow(
                "latency_tiers_short",
                thresholds.join(", "),
                "latency_thresholds_ms",
                (raw) => {
                  try {
                    const parsed = parseThresholds(raw, t);
                    commitPolicy((c) => {
                      c.policy = { ...c.policy, latency_thresholds_ms: parsed };
                    });
                  } catch (e) {
                    policyError = String(e);
                    redraw();
                  }
                },
                {
                  placeholder: VOBO_DEFAULTS.latency_thresholds_ms.join(", "),
                  title: t("comma_sep"),
                  mono: true,
                },
              ),
              numberRow(
                "degrade_confirm",
                degradeConfirm,
                "degrade_confirm_count",
                (v) =>
                  commitPolicy((c) => {
                    if (!Number.isInteger(v) || v < 1 || v > 20) throw Error(t("invalid"));
                    c.policy = { ...c.policy, degrade_confirm_count: v };
                  }),
                { min: "1", max: "20" },
              ),
              durationRow(
                "min_dwell_short",
                minDwell,
                "min_dwell_secs",
                {
                  presets: DURATION_PRESETS.dwell,
                  min: 0,
                  max: 86400,
                  zeroLabel: t("disabled_short"),
                },
                (v) =>
                  commitPolicy((c) => {
                    c.policy = { ...c.policy, min_dwell_secs: v };
                  }),
                showInlinePolicyError,
              ),
              durationRow(
                "breaker_base_short",
                breakerBase,
                "circuit_breaker_base_secs",
                {
                  presets: DURATION_PRESETS.breaker,
                  min: 10,
                  max: 86400,
                },
                (v) =>
                  commitPolicy((c) => {
                    c.policy = { ...c.policy, circuit_breaker_base_secs: v };
                  }),
                showInlinePolicyError,
              ),
              createSettingsItem({
                title: t("empty_region"),
                control: createSelectControl({
                  label: t("empty_region"),
                  value: emptyRegion,
                  focusKey: "empty_region_policy",
                  options: [
                    ["fallback_all", t("fallback_all")],
                    ["strict_lock", t("strict_lock")],
                  ],
                  onChange: (v) =>
                    commitPolicy((c) => {
                      c.default_channel.empty_region_policy = v;
                    }),
                }),
              }),
              createSettingsItem({
                title: t("exclude_info"),
                control: createSwitchControl({
                  checked: excludeInfo,
                  label: t("exclude_info"),
                  focusKey: "exclude_info_nodes",
                  onToggle: (v) =>
                    commitPolicy((c) => {
                      c.policy = { ...c.policy, exclude_info_nodes: v };
                    }),
                }),
              }),
              numberRow(
                "max_multiplier",
                maxMult,
                "max_multiplier",
                (v) =>
                  commitPolicy((c) => {
                    if (!Number.isFinite(v) || v <= 0 || v > 100) throw Error(t("invalid"));
                    c.policy = { ...c.policy, max_multiplier: v };
                  }),
                { min: "0.1", max: "100", step: "0.1" },
              ),
              textRow(
                "excluded_transports",
                excludedTransports.join(", "),
                "excluded_transit_transports",
                (raw) =>
                  commitPolicy((c) => {
                    c.policy = { ...c.policy, excluded_transit_transports: parseList(raw) };
                  }),
                { mono: true },
              ),
              textRow(
                "allowed_protocols",
                allowedProtos.join(", "),
                "allowed_protocols",
                (raw) =>
                  commitPolicy((c) => {
                    c.policy = { ...c.policy, allowed_protocols: parseList(raw) };
                  }),
                { mono: true },
              ),
              textRow(
                "excluded_protocols",
                excludedProtos.join(", "),
                "excluded_protocols",
                (raw) =>
                  commitPolicy((c) => {
                    c.policy = { ...c.policy, excluded_protocols: parseList(raw) };
                  }),
                { mono: true },
              ),
            ],
          },
          {
            title: t("listen_and_access"),
            action: groupResetAction(isListenDefault, () =>
              commitPolicy((c) => {
                c.default_channel.port = VOBO_DEFAULTS.listen_port;
                c.default_channel.listen_host = VOBO_DEFAULTS.listen_host;
                c.default_channel.allow_lan = VOBO_DEFAULTS.allow_lan;
                c.default_channel.allowed_ips = [...VOBO_DEFAULTS.allowed_ips];
                c.default_channel.auth = VOBO_DEFAULTS.auth;
                c.default_channel.take_system_proxy = VOBO_DEFAULTS.take_system_proxy;
              }),
            ),
            items: [
              createSettingsItem({
                title: t("access_mode"),
                sub: authBlocksSysProxy ? t("access_auth_port_only") : t("access_mode_desc"),
                control: createSelectControl({
                  label: t("access_mode"),
                  value: takeSysProxy ? "system_proxy" : "port_only",
                  disabled: authBlocksSysProxy,
                  focusKey: "default_access_mode",
                  options: [
                    ["system_proxy", t("access_system_proxy")],
                    ["port_only", t("access_port_only")],
                  ],
                  onChange: (v) =>
                    commitPolicy((c) => {
                      c.default_channel.take_system_proxy = v === "system_proxy";
                    }),
                }),
              }),
              numberRow(
                "listen_port",
                listenPort,
                "default_listen_port",
                (v) =>
                  commitPolicy((c) => {
                    if (!Number.isInteger(v) || v < 1 || v > 65535) throw Error(t("invalid"));
                    c.default_channel.port = v;
                  }),
                { min: "1", max: "65535" },
              ),
              createSettingsItem({
                title: t("share"),
                sub: d?.allow_lan ? t("lan_shared") : t("local_only"),
                control: button("button", t("edit"), () => {
                  dialog.close();
                  actions.network();
                }),
              }),
            ],
          },
        ],
        note: policyNote,
      };
    };

    const aboutSection = (redraw: () => void) => {
      const actionable = isActionableUpdateState(state);
      const isChecking = state.status === "checking";
      const isInstalling = state.status === "installing";
      const btnLabel = isChecking
        ? t("checking")
        : actionable
          ? t("update_details")
          : state.status === "error"
            ? t("retry")
            : t("check_update");
      const updateBtn = button("button", btnLabel, () => {
        if (actionable) {
          dialog.close();
          updates.open();
        } else {
          void checkUpdatesInline();
        }
      });
      updateBtn.disabled = isChecking || isInstalling;
      updateBtn.dataset.settingFocus = "open-update";
      const openReleaseBtn = button("button", "GitHub Releases", () => {
        aboutError = "";
        void invoke("open_url", { url: RELEASES_PAGE_URL }).catch((e) => {
          aboutError = String(e);
          redraw();
        });
      });
      openReleaseBtn.dataset.settingFocus = "open-github";

      const versionTitle = versionText ? `${t("brand")} v${versionText}` : t("brand");
      return {
        id: "about",
        label: t("about"),
        icon: "info",
        items: [
          createSettingsItem({
            title: versionTitle,
            titleAttrs: { "data-app-version": "1" },
            sub: formatSettingsUpdateSub(state),
            monoSub: state.status === "downloading" || state.status === "paused",
            subAttrs: { "data-update-status": "1" },
            badSub: state.status === "error",
            control: updateBtn,
          }),
          createSettingsItem({
            title: t("about_release_page"),
            sub: "github.com/Hxgh/vobo/releases",
            monoSub: true,
            control: openReleaseBtn,
          }),
        ],
        note: aboutError ? noteBanner(aboutError, "is-bad") : null,
      };
    };

    const langMode = () => prefs.language;
    openSettingsModal(dialog, {
      t,
      initialSection,
      theme: { get: () => prefs.theme, set: () => {} },
      i18n: { getMode: langMode, getLocale: langMode, setLocale: () => {} },
      onClose: () => {
        disposed = true;
        detachSizeListener();
        redrawOpen = null;
        dialog.remove();
        if (dialogEl === dialog) dialogEl = null;
      },
      sections: (redraw) => {
        redrawOpen = redraw;
        return [
          {
            id: "general",
            label: t("settings_tab_general"),
            icon: "sliders",
            items: [
              choice(
                "theme",
                "appearance",
                [
                  ["system", "theme_system"],
                  ["light", "theme_light"],
                  ["dark", "theme_dark"],
                ],
                redraw,
                undefined,
                t("appearance_desc"),
              ),
              choice(
                "language",
                "language",
                [
                  ["system", "lang_auto"],
                  ["zh-CN", "lang_zh"],
                  ["en", "lang_en"],
                ],
                redraw,
                undefined,
                t("language_desc"),
              ),
              choice(
                "scale",
                "ui_scale",
                [
                  ["sm", "scale_sm"],
                  ["md", "scale_md"],
                  ["lg", "scale_lg"],
                ],
                redraw,
                undefined,
                t("ui_scale_desc"),
              ),
              createSettingsItem({
                title: t("sync"),
                sub: t("sync_desc"),
                control: (() => {
                  const copyBtn = button("button sm", t("sync_copy"), () => {
                    generalError = "";
                    void copySyncBundle({
                      t,
                      transport,
                      triggerBtn: copyBtn,
                      onError: (msg: string) => {
                        generalError = msg;
                        redraw();
                      },
                    });
                  });
                  const importBtn = button("button sm", t("sync_import"), () => {
                    dialog.close();
                    openImportSyncModal({
                      t,
                      transport,
                      onImported: async (next: { subscriptions?: Array<{ id: string; enabled?: boolean }> }) => {
                        for (const sub of next?.subscriptions ?? []) {
                          if (sub.enabled !== false) {
                            await actions.refresh(sub.id).catch(() => {});
                          }
                        }
                      },
                    });
                  });
                  return el("div", "sync-actions", copyBtn, importBtn);
                })(),
              }),
            ],
            note: generalError ? noteBanner(generalError, "is-bad") : null,
          },
          windowSection(redraw),
          subscriptionsSection(redraw),
          policySection(redraw),
          aboutSection(redraw),
        ];
      },
    });
  }

  return {
    open,
    openUpdate: updates.open,
    refreshLanguage: () => {
      redrawOpen?.();
      updates.render();
      onUpdate?.(state);
    },
    destroy: () => {
      detachSizeListener();
      destroyUpdate();
      updates.destroy();
    },
  };
}
