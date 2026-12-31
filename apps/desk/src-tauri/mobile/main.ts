import "../../src/styles/index.css";
import { getVersion, onBackButtonPress } from "@tauri-apps/api/app";
import { invoke } from "@tauri-apps/api/core";
import { createI18n } from "@ui/i18n.js";
import { createWorkspace, VOBO_DEFAULTS, parseThresholds } from "@ui/workspace.js";
import { closePopoverMenu, isPopoverOpen } from "@ui/popover.js";
import { button, el } from "@ui/dom.js";
import {
  DURATION_PRESETS,
  confirmAction,
  createDurationControl,
  formatDuration,
} from "@ui/forms.js";
import { bytes } from "@ui/diag-views.js";
import { createIconButton } from "@ui/icons.js";
import {
  createSelectControl,
  createSettingsItem,
  createSwitchControl,
  openSettingsModal,
} from "@ui/settings.js";
import { copySyncBundle, openImportSyncModal } from "@ui/sync.js";
import { transport } from "../../src/app/transport";
import { topbar } from "../../src/views/topbar";
import { applyTheme, watchSystemTheme } from "../../src/kit/settings";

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
      redrawSettings?.();
    })
    .catch(() => {});

  const main = el("main");
  let tileNote = "";
  let tileBad = false;
  let subError = "";
  let policyError = "";
  let refreshingSubId: string | null = null;
  let settingsDialog: HTMLDialogElement | null = null;
  let redrawSettings: (() => void) | null = null;

  const openMobileSettings = () => {
    settingsDialog?.remove();
    const dialog = el("dialog") as HTMLDialogElement;
    dialog.id = "settings-dialog";
    settingsDialog = dialog;
    subError = "";
    policyError = "";
    document.body.append(dialog);

    const saveConfig = async (
      setErr: (msg: string) => void,
      change: (cfg: ConfigSnapshot) => void,
      redraw: () => void,
    ) => {
      setErr("");
      try {
        await workspace.commit(change);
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
        title: opts.title,
        focusKey,
        onChange: onCommit,
        onInvalid,
      });
      return createSettingsItem({ title: t(titleKey), control: ctl.el });
    };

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
        const cfg = workspace.getConfig() as ConfigSnapshot | null;

        // 1. General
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
        const tileBtn = button("button sm", t("quick_tile_add"), () => {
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
        const generalSection = {
          id: "general",
          label: t("settings_tab_general"),
          icon: "sliders",
          items: [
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
          ],
          note: tileNote ? noteBanner(tileNote, tileBad ? "is-bad" : "") : null,
        };

        // 2. Subscriptions
        const autoFallbackItems: HTMLElement[] = [];
        const subRows: HTMLElement[] = [];
        if (cfg) {
          autoFallbackItems.push(
            createSettingsItem({
              title: t("auto_fallback"),
              sub: t("auto_fallback_hint"),
              control: createSwitchControl({
                label: t("auto_fallback"),
                checked: Boolean(cfg.default_channel.auto_fallback_subscriptions ?? true),
                focusKey: "mobile-auto-fallback",
                onToggle: (next) =>
                  void saveConfig(
                    (m) => (subError = m),
                    (c) => {
                      c.default_channel.auto_fallback_subscriptions = next;
                    },
                    redraw,
                  ),
              }),
            }),
          );
          for (const source of cfg.subscriptions) {
            const isPrimary = source.id === cfg.default_channel.active_subscription_id;
            const q = source.userinfo;
            const interval = source.update_interval_secs ?? 43200;
            const meta = [
              `${t("priority")} ${source.priority ?? 0}`,
              formatDuration(t, interval, { zeroLabel: t("manual_only") }),
              source.node_count != null ? `${source.node_count} ${t("nodes_unit")}` : "",
              q?.total ? `${bytes((q.download || 0) + (q.upload || 0))} / ${bytes(q.total)}` : "",
            ]
              .filter(Boolean)
              .join(" · ");
            const primaryBtn = button("button sm", isPrimary ? t("primary") : t("set_primary"), () =>
              void saveConfig(
                (m) => (subError = m),
                (c) => {
                  c.default_channel.active_subscription_id = source.id;
                },
                redraw,
              ),
            );
            if (isPrimary) primaryBtn.disabled = true;
            const refreshBtn = createIconButton({
              icon: "refresh",
              title: t("refresh"),
              size: "sm",
              variant: "ghost",
              spinning: refreshingSubId === source.id,
              onClick: () => {
                refreshingSubId = source.id;
                subError = "";
                redraw();
                void workspace
                  .refresh(source.id)
                  .catch((e: unknown) => {
                    subError = String(e);
                  })
                  .finally(() => {
                    refreshingSubId = null;
                    if (dialog.open) redraw();
                  });
              },
            });
            refreshBtn.disabled = refreshingSubId === source.id;
            const editBtn = createIconButton({
              icon: "edit",
              title: t("edit"),
              size: "sm",
              variant: "ghost",
              onClick: () => workspace.editSubscription(source, () => dialog.open && redraw()),
            });
            const delBtn = createIconButton({
              icon: "trash",
              title: t("delete"),
              size: "sm",
              variant: "ghost",
              onClick: () =>
                confirmAction(t, source.name, () =>
                  void saveConfig(
                    (m) => (subError = m),
                    (c) => {
                      c.subscriptions = c.subscriptions.filter((s) => s.id !== source.id);
                      if (c.default_channel.active_subscription_id === source.id) {
                        c.default_channel.active_subscription_id = c.subscriptions[0]?.id ?? null;
                      }
                    },
                    redraw,
                  ),
                ),
            });
            subRows.push(
              createSettingsItem({
                title: source.name,
                sub: meta,
                monoSub: true,
                control: el("div", "settings-inline-actions settings-sub-actions", primaryBtn, refreshBtn, editBtn, delBtn),
              }),
            );
          }
          if (!subRows.length) {
            subRows.push(
              createSettingsItem({
                title: t("subscriptions"),
                control: el("span", "muted", "—"),
              }),
            );
          }
        }
        const subscriptionsSection = {
          id: "subscriptions",
          label: t("subscriptions"),
          icon: "globe",
          action: button("button sm", t("add_subscription"), () =>
            workspace.addSubscription(() => dialog.open && redraw()),
          ),
          groups: [
            { items: autoFallbackItems },
            { cls: "settings-sub-list", items: subRows },
          ],
          note: subError ? noteBanner(subError, "is-bad") : null,
        };

        // 3. Policy (mobile-relevant routing & selection policy only — no desktop port/LAN)
        const policyGroups = [];
        if (cfg) {
          const d = cfg.default_channel;
          const p = cfg.policy ?? {};
          const ruleSecs = d.rule_update_interval_secs ?? VOBO_DEFAULTS.rule_update_interval_secs;
          const fallbackPolicy = d.fallback_policy ?? VOBO_DEFAULTS.fallback_policy;
          const refreshRoute = p.refresh_route ?? VOBO_DEFAULTS.refresh_route;
          const tiers = p.latency_thresholds_ms ?? VOBO_DEFAULTS.latency_thresholds_ms;
          const sampleSecs = p.sample_interval_secs ?? VOBO_DEFAULTS.sample_interval_secs;
          const degradeCount = p.degrade_confirm_count ?? VOBO_DEFAULTS.degrade_confirm_count;
          const minDwell = p.min_dwell_secs ?? VOBO_DEFAULTS.min_dwell_secs;
          const breakerBase = p.circuit_breaker_base_secs ?? VOBO_DEFAULTS.circuit_breaker_base_secs;
          const emptyPolicy = d.empty_region_policy ?? VOBO_DEFAULTS.empty_region_policy;
          const excludeInfo = p.exclude_info_nodes ?? VOBO_DEFAULTS.exclude_info_nodes;
          const maxMult = p.max_multiplier ?? VOBO_DEFAULTS.max_multiplier;
          const excludedTransports = p.excluded_transit_transports ?? VOBO_DEFAULTS.excluded_transit_transports;
          const allowedProtos = p.allowed_protocols ?? VOBO_DEFAULTS.allowed_protocols;
          const excludedProtos = p.excluded_protocols ?? VOBO_DEFAULTS.excluded_protocols;

          const updateIsDefault =
            ruleSecs === VOBO_DEFAULTS.rule_update_interval_secs &&
            fallbackPolicy === VOBO_DEFAULTS.fallback_policy &&
            refreshRoute === VOBO_DEFAULTS.refresh_route;
          policyGroups.push({
            title: t("update_and_route"),
            action: groupResetAction(updateIsDefault, () =>
              void saveConfig(
                (m) => (policyError = m),
                (c) => {
                  c.default_channel.rule_update_interval_secs = VOBO_DEFAULTS.rule_update_interval_secs;
                  c.default_channel.fallback_policy = VOBO_DEFAULTS.fallback_policy;
                  c.policy = { ...c.policy, refresh_route: VOBO_DEFAULTS.refresh_route };
                },
                redraw,
              ),
            ),
            items: [
              createSettingsItem({
                title: t("fallback_policy"),
                sub: t("fallback_policy_desc"),
                control: createSelectControl({
                  label: t("fallback_policy"),
                  value: fallbackPolicy,
                  focusKey: "mobile-fallback-policy",
                  options: [
                    ["default_proxy", t("fallback_proxy")],
                    ["direct", t("fallback_direct")],
                  ],
                  onChange: (next) =>
                    void saveConfig(
                      (m) => (policyError = m),
                      (c) => {
                        c.default_channel.fallback_policy = next;
                      },
                      redraw,
                    ),
                }),
              }),
              durationRow(
                "rule_interval_short",
                ruleSecs,
                "mobile-rule-interval",
                {
                  presets: DURATION_PRESETS.rules,
                  min: 0,
                  max: 31536000,
                  zeroLabel: t("manual_only"),
                  title: t("zero_disables"),
                },
                (secs) =>
                  void saveConfig(
                    (m) => (policyError = m),
                    (c) => {
                      c.default_channel.rule_update_interval_secs = secs;
                    },
                    redraw,
                  ),
                (msg) => {
                  policyError = msg;
                  redraw();
                },
              ),
              createSettingsItem({
                title: t("refresh_route_short"),
                control: createSelectControl({
                  label: t("refresh_route"),
                  value: refreshRoute,
                  focusKey: "mobile-refresh-route",
                  options: [
                    ["proxy_first", t("proxy_first_short")],
                    ["direct_first", t("direct_first_short")],
                  ],
                  onChange: (next) =>
                    void saveConfig(
                      (m) => (policyError = m),
                      (c) => {
                        c.policy = { ...c.policy, refresh_route: next };
                      },
                      redraw,
                    ),
                }),
              }),
            ],
          });

          const selectionIsDefault =
            sameArray(tiers, VOBO_DEFAULTS.latency_thresholds_ms) &&
            sampleSecs === VOBO_DEFAULTS.sample_interval_secs &&
            degradeCount === VOBO_DEFAULTS.degrade_confirm_count &&
            minDwell === VOBO_DEFAULTS.min_dwell_secs &&
            breakerBase === VOBO_DEFAULTS.circuit_breaker_base_secs &&
            emptyPolicy === VOBO_DEFAULTS.empty_region_policy &&
            excludeInfo === VOBO_DEFAULTS.exclude_info_nodes &&
            maxMult === VOBO_DEFAULTS.max_multiplier &&
            sameArray(excludedTransports, VOBO_DEFAULTS.excluded_transit_transports) &&
            sameArray(allowedProtos, VOBO_DEFAULTS.allowed_protocols) &&
            sameArray(excludedProtos, VOBO_DEFAULTS.excluded_protocols);

          policyGroups.push({
            title: t("selection_policy"),
            action: groupResetAction(selectionIsDefault, () =>
              void saveConfig(
                (m) => (policyError = m),
                (c) => {
                  c.default_channel.empty_region_policy = VOBO_DEFAULTS.empty_region_policy;
                  c.policy = {
                    ...c.policy,
                    latency_thresholds_ms: [...VOBO_DEFAULTS.latency_thresholds_ms],
                    sample_interval_secs: VOBO_DEFAULTS.sample_interval_secs,
                    degrade_confirm_count: VOBO_DEFAULTS.degrade_confirm_count,
                    min_dwell_secs: VOBO_DEFAULTS.min_dwell_secs,
                    circuit_breaker_base_secs: VOBO_DEFAULTS.circuit_breaker_base_secs,
                    exclude_info_nodes: VOBO_DEFAULTS.exclude_info_nodes,
                    max_multiplier: VOBO_DEFAULTS.max_multiplier,
                    excluded_transit_transports: [...VOBO_DEFAULTS.excluded_transit_transports],
                    allowed_protocols: [...VOBO_DEFAULTS.allowed_protocols],
                    excluded_protocols: [...VOBO_DEFAULTS.excluded_protocols],
                  };
                },
                redraw,
              ),
            ),
            items: [
              textRow(
                "latency_tiers_short",
                tiers.join(", "),
                "mobile-latency-tiers",
                (raw) => {
                  try {
                    const parsed = parseThresholds(raw, t);
                    void saveConfig(
                      (m) => (policyError = m),
                      (c) => {
                        c.policy = { ...c.policy, latency_thresholds_ms: parsed };
                      },
                      redraw,
                    );
                  } catch (e) {
                    policyError = String(e);
                    redraw();
                  }
                },
                { mono: true, placeholder: VOBO_DEFAULTS.latency_thresholds_ms.join(", "), title: t("comma_sep") },
              ),
              durationRow(
                "sample_interval_short",
                sampleSecs,
                "mobile-sample-interval",
                { presets: DURATION_PRESETS.sample, min: 10, max: 3600 },
                (secs) =>
                  void saveConfig(
                    (m) => (policyError = m),
                    (c) => {
                      c.policy = { ...c.policy, sample_interval_secs: secs };
                    },
                    redraw,
                  ),
                (msg) => {
                  policyError = msg;
                  redraw();
                },
              ),
              numberRow(
                "degrade_confirm",
                degradeCount,
                "mobile-degrade-confirm",
                (n) => {
                  if (!Number.isInteger(n) || n < 1 || n > 20) {
                    policyError = t("invalid");
                    redraw();
                    return;
                  }
                  void saveConfig(
                    (m) => (policyError = m),
                    (c) => {
                      c.policy = { ...c.policy, degrade_confirm_count: n };
                    },
                    redraw,
                  );
                },
                { min: "1", max: "20", step: "1" },
              ),
              durationRow(
                "min_dwell_short",
                minDwell,
                "mobile-min-dwell",
                { presets: DURATION_PRESETS.dwell, min: 0, max: 86400, zeroLabel: t("disabled_short") },
                (secs) =>
                  void saveConfig(
                    (m) => (policyError = m),
                    (c) => {
                      c.policy = { ...c.policy, min_dwell_secs: secs };
                    },
                    redraw,
                  ),
                (msg) => {
                  policyError = msg;
                  redraw();
                },
              ),
              durationRow(
                "breaker_base_short",
                breakerBase,
                "mobile-breaker-base",
                { presets: DURATION_PRESETS.breaker, min: 10, max: 86400 },
                (secs) =>
                  void saveConfig(
                    (m) => (policyError = m),
                    (c) => {
                      c.policy = { ...c.policy, circuit_breaker_base_secs: secs };
                    },
                    redraw,
                  ),
                (msg) => {
                  policyError = msg;
                  redraw();
                },
              ),
              createSettingsItem({
                title: t("empty_region"),
                control: createSelectControl({
                  label: t("empty_region"),
                  value: emptyPolicy,
                  focusKey: "mobile-empty-region",
                  options: [
                    ["fallback_all", t("fallback_all")],
                    ["strict_lock", t("strict_lock")],
                  ],
                  onChange: (next) =>
                    void saveConfig(
                      (m) => (policyError = m),
                      (c) => {
                        c.default_channel.empty_region_policy = next;
                      },
                      redraw,
                    ),
                }),
              }),
              createSettingsItem({
                title: t("exclude_info"),
                control: createSwitchControl({
                  label: t("exclude_info"),
                  checked: Boolean(excludeInfo),
                  focusKey: "mobile-exclude-info",
                  onToggle: (next) =>
                    void saveConfig(
                      (m) => (policyError = m),
                      (c) => {
                        c.policy = { ...c.policy, exclude_info_nodes: next };
                      },
                      redraw,
                    ),
                }),
              }),
              numberRow(
                "max_multiplier",
                maxMult,
                "mobile-max-mult",
                (n) => {
                  if (!Number.isFinite(n) || n <= 0) {
                    policyError = t("invalid");
                    redraw();
                    return;
                  }
                  void saveConfig(
                    (m) => (policyError = m),
                    (c) => {
                      c.policy = { ...c.policy, max_multiplier: n };
                    },
                    redraw,
                  );
                },
                { min: "0.1", max: "100", step: "0.1" },
              ),
              textRow(
                "excluded_transports",
                excludedTransports.join(", "),
                "mobile-excluded-transports",
                (raw) =>
                  void saveConfig(
                    (m) => (policyError = m),
                    (c) => {
                      c.policy = { ...c.policy, excluded_transit_transports: parseList(raw) };
                    },
                    redraw,
                  ),
                { mono: true },
              ),
              textRow(
                "allowed_protocols",
                allowedProtos.join(", "),
                "mobile-allowed-protos",
                (raw) =>
                  void saveConfig(
                    (m) => (policyError = m),
                    (c) => {
                      c.policy = { ...c.policy, allowed_protocols: parseList(raw) };
                    },
                    redraw,
                  ),
                { mono: true },
              ),
              textRow(
                "excluded_protocols",
                excludedProtos.join(", "),
                "mobile-excluded-protos",
                (raw) =>
                  void saveConfig(
                    (m) => (policyError = m),
                    (c) => {
                      c.policy = { ...c.policy, excluded_protocols: parseList(raw) };
                    },
                    redraw,
                  ),
                { mono: true },
              ),
            ],
          });
        }
        const policySection = {
          id: "policy",
          label: t("policy"),
          icon: "shield",
          groups: policyGroups,
          note: policyError ? noteBanner(policyError, "is-bad") : null,
        };

        // 4. About
        const aboutSection = {
          id: "about",
          label: t("mobile_about"),
          icon: "info",
          items: [
            createSettingsItem({
              title: t("brand"),
              control: el("span", "muted mono", versionText ? `v${versionText}` : "—"),
            }),
          ],
          note: noteBanner(t("vpn_hint")),
        };

        return [generalSection, subscriptionsSection, policySection, aboutSection];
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
    channelLayout: "single_vpn",
    hasSettings: true,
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
