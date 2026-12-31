import { el, button } from "./dom.js";
import { DURATION_PRESETS, durationField, field, select, toggle, modal, confirmAction, copyText, uid } from "./forms.js";
import { icon } from "./icons.js";
import {
  channelLockMeta,
  createDefaultChannelCard,
  createResidentialList,
} from "./channel-views.js";
import { createNodesView, formatDwell } from "./node-views.js";
import { createRulesView, formatRelativeTime, openRuleEditor } from "./rule-views.js";
import { diagnostics } from "./diagnostics.js";
import { subscriptions, openSubscriptionEditor, residential, listenerFields } from "./editors.js";
import { attachQrImport } from "./qr.js";
import { closePopoverMenu, isPopoverOpen, onPopoverClose } from "./popover.js";

export function proxyUrl(channel) {
  const a = channel.auth;
  return (
    "socks5://" +
    (a ? encodeURIComponent(a.username) + ":" + encodeURIComponent(a.password) + "@" : "") +
    "127.0.0.1:" +
    channel.port
  );
}

export const VOBO_DEFAULTS = {
  listen_port: 7890,
  listen_host: "127.0.0.1",
  allow_lan: false,
  allowed_ips: [],
  auth: null,
  take_system_proxy: true,
  fallback_policy: "default_proxy",
  rule_update_interval_secs: 86400,
  auto_fallback_subscriptions: true,
  empty_region_policy: "fallback_all",
  refresh_route: "proxy_first",
  latency_thresholds_ms: [300, 600, 1200],
  sample_interval_secs: 60,
  degrade_confirm_count: 2,
  min_dwell_secs: 300,
  circuit_breaker_base_secs: 120,
  exclude_info_nodes: true,
  max_multiplier: 1.5,
  excluded_transit_transports: ["ws"],
  allowed_protocols: [],
  excluded_protocols: [],
};

export function parseThresholds(raw, t) {
  const values = raw
    .split(/[\s,，]+/)
    .filter(Boolean)
    .map(Number);
  if (
    !values.length ||
    values.some((n, i) => !Number.isInteger(n) || n <= 0 || (i > 0 && n <= values[i - 1]))
  )
    throw Error(t("invalid"));
  return values;
}

const parseList = (raw) =>
  raw
    .split(/[\s,，]+/)
    .map((s) => s.trim())
    .filter(Boolean);

export function routeSteps(t, ch, issue) {
  const layer = ch.locked_reason ?? ch.diagnostic?.layer ?? ch.failure_layer ?? issue?.layer;
  return [
    {
      label: ch.transit === "direct" ? t("direct") : ch.current_node || t("relay"),
      failed: ch.locked && layer === "transit",
    },
    {
      label: ch.exit_ip || t("destination"),
      failed: ch.locked && ["residential", "ip_drift"].includes(layer),
    },
  ];
}

// The host owns IPC, window chrome and preferences. All writes use a fresh confirmed config.
export async function createWorkspace({
  root,
  t,
  transport,
  systemProxy = false,
  channelLayout = systemProxy ? "parallel_ports" : "single_vpn",
  hasSettings = false,
  canCameraScan = false,
  onChange = (_summary) => {},
}) {
  const isSingleVpn = channelLayout === "single_vpn";
  let status;
  let config;
  let busy = false;
  let activeTab = "overview";
  let lastViewKey = "";
  let nodesList = [];
  let nodesLoading = false;
  let nodesLoadedOnce = false;
  let nodesFilter = "all";
  let nodesQuery = "";
  let rulesFilter = "all";
  let rulesQuery = "";
  let rulesFoldOpen = false;
  let refreshingSubId = null;
  let rechecking = false;
  let updatingRules = false;
  let toastTimer;
  let welcomeCleanup = null;
  let nodesSeq = 0;
  let pendingRender = false;

  const events = [];
  const offs = [
    onPopoverClose(() => {
      if (pendingRender) {
        pendingRender = false;
        render();
      }
    }),
  ];
  const error = el("p", "feedback is-bad");
  error.setAttribute("role", "alert");
  const content = el("div", "workspace-root");
  const toastHost = el("div", "toast-host");
  toastHost.setAttribute("role", "status");
  toastHost.setAttribute("aria-live", "polite");
  root.replaceChildren(error, content, toastHost);

  function notify(message, tone = "info") {
    if (!message) return;
    clearTimeout(toastTimer);
    const cls = "toast" + (tone === "bad" ? " is-bad" : tone === "warn" ? " is-warn" : "");
    toastHost.replaceChildren(el("div", cls, message));
    toastTimer = setTimeout(() => toastHost.replaceChildren(), 2400);
  }

  async function run(action, output = error) {
    output.textContent = "";
    try {
      return await action();
    } catch (e) {
      output.textContent = String(e);
    }
  }

  async function commit(change) {
    if (busy) throw Error(t("loading"));
    busy = true;
    content.inert = true;
    try {
      const next = structuredClone(config);
      change(next);
      await transport.applyConfig(next);
      config = await transport.getConfig();
    } finally {
      busy = false;
      content.inert = false;
      render();
    }
  }

  async function loadNodes() {
    if (typeof transport.nodes !== "function") return;
    const seq = ++nodesSeq;
    nodesLoading = true;
    if (activeTab === "nodes" && !nodesLoadedOnce) render({ defer: true });
    try {
      const list = await transport.nodes();
      if (seq !== nodesSeq) return;
      nodesList = Array.isArray(list) ? list : [];
      nodesLoadedOnce = true;
    } catch (e) {
      if (seq === nodesSeq) error.textContent = String(e);
    } finally {
      if (seq === nodesSeq) {
        nodesLoading = false;
        if (activeTab === "nodes") render({ defer: true });
      }
    }
  }

  async function refresh(id) {
    if (!id) return config;
    refreshingSubId = id;
    notify(t("refresh_started"));
    render();
    try {
      await transport.refresh(id);
      config = await transport.getConfig();
      notify(t("refresh_done"));
      if (activeTab === "nodes") void loadNodes();
      return config;
    } finally {
      refreshingSubId = null;
      render();
    }
  }

  const changeDefault = (patch) => run(() => commit((c) => Object.assign(c.default_channel, patch)));
  const toggleDefault = (next) =>
    run(async () => {
      const coreStopped = status?.state === "stopped";
      if (next && coreStopped && config.default_channel.enabled && typeof transport.start === "function") {
        await transport.start();
        status = await transport.getStatus();
        render();
        return;
      }
      await commit((c) => {
        c.default_channel.enabled = next;
      });
    });
  const power = () => toggleDefault(status?.state === "stopped" || !config.default_channel.enabled);

  async function connectExit(target) {
    if (!config || !target) return;
    if (typeof transport.connectVpn === "function") {
      await run(async () => {
        await transport.connectVpn(target);
        status = await transport.getStatus();
        render();
      });
      return;
    }
    await toggleCore();
  }

  async function toggleCore() {
    if (!config || !status) return;
    const isRunning = status.state === "running" || status.state === "degraded";
    if (isRunning && typeof transport.stop === "function") {
      await run(async () => {
        await transport.stop();
        status = await transport.getStatus();
        render();
      });
      return;
    }
    if (!isRunning && isSingleVpn && typeof transport.connectVpn === "function") {
      const existing = status.vpn?.target;
      const validRes =
        existing?.kind === "residential" &&
        (config.residential_channels ?? []).some((c) => c.id === existing.id);
      const target = validRes
        ? existing
        : (config.subscriptions ?? []).some((s) => s.enabled) ||
            config.default_channel?.mode === "direct"
          ? { kind: "default" }
          : config.residential_channels?.[0]
            ? { kind: "residential", id: config.residential_channels[0].id }
            : { kind: "default" };
      await connectExit(target);
      return;
    }
    if (!isRunning && typeof transport.start === "function") {
      const hasEnabled =
        Boolean(config.default_channel?.enabled) ||
        (config.residential_channels ?? []).some((r) => r.enabled);
      if (!hasEnabled) {
        await toggleDefault(true);
        return;
      }
      await run(async () => {
        await transport.start();
        status = await transport.getStatus();
        render();
      });
      return;
    }
    await power();
  }

  async function recheck() {
    if (rechecking || !config) return;
    rechecking = true;
    render();
    try {
      await run(async () => {
        await transport.check();
        notify(t("recheck_done"));
        if (activeTab === "nodes") await loadNodes();
      });
    } finally {
      rechecking = false;
      render();
    }
  }

  async function pinNode(id) {
    if (typeof transport.pinNode !== "function") return;
    await run(async () => {
      await transport.pinNode(id);
      notify(t(id ? "pin_toast" : "unpin_toast"));
      const [nextStatus] = await Promise.all([
        transport.getStatus().catch(() => null),
        loadNodes(),
      ]);
      if (nextStatus) status = nextStatus;
      render();
    });
  }

  async function updateRules() {
    if (updatingRules || typeof transport.updateRules !== "function") return;
    updatingRules = true;
    render();
    try {
      await run(async () => {
        await transport.updateRules();
        notify(t("rules_updated_ok"));
        const nextStatus = await transport.getStatus().catch(() => null);
        if (nextStatus) status = nextStatus;
      });
    } finally {
      updatingRules = false;
      render();
    }
  }

  const ctx = () => ({
    t,
    config: structuredClone(config),
    status,
    transport,
    canCameraScan,
    singleVpn: isSingleVpn,
    onNotify: notify,
    commit,
    refresh,
    run,
  });

  function setTab(tab) {
    if (activeTab === tab) return;
    activeTab = tab;
    render();
    if (tab === "nodes") void loadNodes();
  }

  function network() {
    const d = config.default_channel;
    const p = config.policy ?? {};
    let listen;
    let accessMode = null;
    const m = modal(
      t,
      "open_network",
      () => {
        const thresholds = parseThresholds(tiers.value, t);
        const mult = Number(maxMult.value);
        if (!Number.isFinite(mult) || mult <= 0) throw Error(t("invalid"));
        const net = listen.read();
        return commit((c) => {
          Object.assign(c.default_channel, {
            port: +port.value,
            fallback_policy: fallbackPolicy.value,
            rule_update_interval_secs: interval.getValue(),
            ...net,
          });
          if (systemProxy) {
            c.default_channel.take_system_proxy = net.auth
              ? false
              : accessMode.value === "system_proxy";
          }
          c.default_channel.empty_region_policy = emptyRegion.value;
          c.policy = {
            ...c.policy,
            refresh_route: route.value,
            sample_interval_secs: sample.getValue(),
            latency_thresholds_ms: thresholds,
            degrade_confirm_count: +confirm.value,
            min_dwell_secs: dwell.getValue(),
            circuit_breaker_base_secs: breaker.getValue(),
            exclude_info_nodes: excludeInfoVal,
            max_multiplier: mult,
            excluded_transit_transports: parseList(excludedTransports.value),
            allowed_protocols: parseList(allowedProtos.value),
            excluded_protocols: parseList(excludedProtos.value),
          };
        });
      },
      { wide: true },
    );

    const wrapSection = (title, body, action) =>
      el(
        "div",
        "editor-section-wrap",
        action
          ? el("div", "settings-group-header", el("div", "editor-section-title", title), action)
          : el("div", "editor-section-title", title),
        body,
      );
    const resetBtn = (onClick) => {
      const b = button("text-action settings-group-action", t("reset_defaults"), onClick);
      b.type = "button";
      return b;
    };
    const updateSec = el("div", "editor-section");
    const top = el("div", "pair");
    const port = field(top, t("listen_port"), d.port, "number");
    const interval = durationField(top, t, t("rule_interval_short"), d.rule_update_interval_secs ?? VOBO_DEFAULTS.rule_update_interval_secs, {
      presets: DURATION_PRESETS.rules,
      min: 0,
      max: 31536000,
      zeroLabel: t("manual_only"),
      title: t("zero_disables"),
    });
    updateSec.append(top);
    const route = select(updateSec, t("refresh_route"), p.refresh_route ?? VOBO_DEFAULTS.refresh_route, [
      ["proxy_first", t("proxy_first")],
      ["direct_first", t("direct_first")],
    ]);
    const fallbackPolicy = select(
      updateSec,
      t("fallback_policy"),
      d.fallback_policy ?? VOBO_DEFAULTS.fallback_policy,
      [
        ["default_proxy", t("fallback_proxy")],
        ["direct", t("fallback_direct")],
      ],
    );

    const policySec = el("div", "editor-section");
    const tiers = field(policySec, t("latency_tiers_short"), (p.latency_thresholds_ms ?? VOBO_DEFAULTS.latency_thresholds_ms).join(", "));
    tiers.placeholder = VOBO_DEFAULTS.latency_thresholds_ms.join(", ");
    tiers.title = t("comma_sep");
    const timing = el("div", "pair");
    const sample = durationField(timing, t, t("sample_interval_short"), p.sample_interval_secs ?? VOBO_DEFAULTS.sample_interval_secs, {
      presets: DURATION_PRESETS.sample,
      min: 10,
      max: 3600,
    });
    const confirm = field(timing, t("degrade_confirm"), p.degrade_confirm_count ?? VOBO_DEFAULTS.degrade_confirm_count, "number");
    confirm.min = "1";
    confirm.max = "20";
    const guard = el("div", "pair");
    const dwell = durationField(guard, t, t("min_dwell_short"), p.min_dwell_secs ?? VOBO_DEFAULTS.min_dwell_secs, {
      presets: DURATION_PRESETS.dwell,
      min: 0,
      max: 86400,
      zeroLabel: t("disabled_short"),
    });
    const breaker = durationField(guard, t, t("breaker_base_short"), p.circuit_breaker_base_secs ?? VOBO_DEFAULTS.circuit_breaker_base_secs, {
      presets: DURATION_PRESETS.breaker,
      min: 10,
      max: 86400,
    });
    policySec.append(timing, guard);

    const foldBody = el("div", "fold-body");
    const fold = el("details", "fold-section", el("summary", "", t("advanced_filters")), foldBody);
    const emptyRegion = select(foldBody, t("empty_region"), d.empty_region_policy ?? VOBO_DEFAULTS.empty_region_policy, [
      ["fallback_all", t("fallback_all")],
      ["strict_lock", t("strict_lock")],
    ]);
    let excludeInfoVal = p.exclude_info_nodes ?? VOBO_DEFAULTS.exclude_info_nodes;
    const excludeRow = el("div", "channel-row");
    const excludeSw = el("button", "switch");
    excludeSw.type = "button";
    excludeSw.setAttribute("role", "switch");
    excludeSw.setAttribute("aria-label", t("exclude_info"));
    excludeSw.setAttribute("aria-checked", String(excludeInfoVal));
    const excludeTrack = el("span", "switch-track");
    excludeTrack.setAttribute("aria-hidden", "true");
    excludeSw.append(excludeTrack);
    excludeSw.addEventListener("click", () => {
      excludeInfoVal = !excludeInfoVal;
      excludeSw.setAttribute("aria-checked", String(excludeInfoVal));
    });
    excludeRow.append(el("span", "grow", t("exclude_info")), excludeSw);
    foldBody.append(excludeRow);
    const multRow = el("div", "pair");
    const maxMult = field(multRow, t("max_multiplier"), p.max_multiplier ?? VOBO_DEFAULTS.max_multiplier, "number");
    Object.assign(maxMult, { min: "0.1", max: "100", step: "0.1" });
    const excludedTransports = field(
      multRow,
      t("excluded_transports"),
      (p.excluded_transit_transports ?? VOBO_DEFAULTS.excluded_transit_transports).join(", "),
      "text",
      false,
    );
    const protoRow = el("div", "pair");
    const allowedProtos = field(protoRow, t("allowed_protocols"), (p.allowed_protocols ?? VOBO_DEFAULTS.allowed_protocols).join(", "), "text", false);
    const excludedProtos = field(protoRow, t("excluded_protocols"), (p.excluded_protocols ?? VOBO_DEFAULTS.excluded_protocols).join(", "), "text", false);
    foldBody.append(multRow, protoRow);

    const accessSec = el("div", "editor-section");
    if (systemProxy) {
      accessMode = select(
        accessSec,
        t("access_mode"),
        d.take_system_proxy ? "system_proxy" : "port_only",
        [
          ["system_proxy", t("access_system_proxy")],
          ["port_only", t("access_port_only")],
        ],
      );
    }
    listen = listenerFields(accessSec, t, d);

    m.body.append(
      wrapSection(
        t("update_and_route"),
        updateSec,
        resetBtn(() => {
          port.value = String(VOBO_DEFAULTS.listen_port);
          interval.setValue(VOBO_DEFAULTS.rule_update_interval_secs);
          route.value = VOBO_DEFAULTS.refresh_route;
          fallbackPolicy.value = VOBO_DEFAULTS.fallback_policy;
        }),
      ),
      wrapSection(
        t("selection_policy"),
        policySec,
        resetBtn(() => {
          tiers.value = VOBO_DEFAULTS.latency_thresholds_ms.join(", ");
          sample.setValue(VOBO_DEFAULTS.sample_interval_secs);
          confirm.value = String(VOBO_DEFAULTS.degrade_confirm_count);
          dwell.setValue(VOBO_DEFAULTS.min_dwell_secs);
          breaker.setValue(VOBO_DEFAULTS.circuit_breaker_base_secs);
          emptyRegion.value = VOBO_DEFAULTS.empty_region_policy;
          excludeInfoVal = VOBO_DEFAULTS.exclude_info_nodes;
          excludeSw.setAttribute("aria-checked", String(excludeInfoVal));
          maxMult.value = String(VOBO_DEFAULTS.max_multiplier);
          excludedTransports.value = VOBO_DEFAULTS.excluded_transit_transports.join(", ");
          allowedProtos.value = VOBO_DEFAULTS.allowed_protocols.join(", ");
          excludedProtos.value = VOBO_DEFAULTS.excluded_protocols.join(", ");
        }),
      ),
      fold,
      wrapSection(t("listen_and_access"), accessSec),
    );
    m.show();
  }

  function welcome() {
    welcomeCleanup?.();
    const form = el("form", "signin", el("h2", "", t("add_subscription")));
    const nameInput = field(form, t("name"), "", "text", false);
    const url = field(form, t("subscription_url"), "", "url");
    url.placeholder = "https://example.com/…";
    url.pattern = "https?://.+";
    const qrWrap = el("div");
    welcomeCleanup = attachQrImport({
      t,
      container: qrWrap,
      pasteTarget: form,
      urlInput: url,
      nameInput,
      decodeQr: transport?.decodeQr,
      canCameraScan,
      onNotice: (msg) => notify(msg, "info"),
      onError: (msg) => { error.textContent = msg; },
    });
    if (qrWrap.childNodes.length) form.append(qrWrap);
    const port = isSingleVpn ? null : field(form, t("listen_port"), config.default_channel.port, "number");
    const takeover = systemProxy ? toggle(form, t("takeover"), true) : () => false;
    const submit = el("button", "button primary", t("connect"));
    form.append(submit);
    form.onsubmit = (e) => {
      e.preventDefault();
      if (submit.disabled) return;
      const id = uid();
      const address = url.value.trim();
      const prevSubId = config.default_channel.active_subscription_id;
      const prevPort = config.default_channel.port;
      submit.disabled = true;
      run(async () => {
        const subName = nameInput.value.trim() || new URL(address).hostname;
        await commit((c) => {
          c.subscriptions.push({
            id,
            name: subName,
            url: address,
            enabled: true,
            priority: 0,
          });
          Object.assign(c.default_channel, {
            enabled: false,
            take_system_proxy: false,
            active_subscription_id: id,
            port: port ? +port.value : c.default_channel.port,
          });
        });
        try {
          await refresh(id);
        } catch (err) {
          // Restore the welcome draft if initial download/validation fails.
          await commit((c) => {
            c.subscriptions = c.subscriptions.filter((s) => s.id !== id);
            c.default_channel.active_subscription_id = prevSubId;
            c.default_channel.port = prevPort;
          }).catch(() => {});
          throw err;
        }
        if (isSingleVpn && typeof transport.connectVpn === "function") {
          await connectExit({ kind: "default" });
        } else {
          await commit((c) =>
            Object.assign(c.default_channel, { enabled: true, take_system_proxy: takeover() }),
          );
        }
      }).finally(() => (submit.disabled = false));
    };
    return el("div", "welcome", form);
  }

  function menu(ch) {
    const item = (iconName, key, onSelect) => ({ icon: iconName, label: t(key), onSelect });
    const entries = [
      item("edit", "edit", () => run(() => residential(ctx(), ch))),
      item("shield", "verify", () => run(() => transport.check())),
    ];
    if (!isSingleVpn) {
      entries.push(
        item("copy", "copy_proxy", () =>
          run(async () => {
            const ok = await copyText(proxyUrl(ch));
            if (!ok) throw Error(t("copy_manual"));
            notify(t("copied"));
          }),
        ),
      );
    }
    entries.push(
      { sep: true },
      {
        ...item("trash", "delete", () => {
          const refs = (config.rules ?? []).filter((r) => r.target?.residential === ch.id);
          const detail = refs.length
            ? refs.map((r) => r.pattern).filter(Boolean).join(" · ")
            : "";
          confirmAction(
            t,
            ch.name,
            () =>
              run(() =>
                commit((c) => {
                  if (refs.length) {
                    for (const rule of c.rules) {
                      if (rule.target?.residential === ch.id) rule.target = "reject";
                    }
                  }
                  c.residential_channels = c.residential_channels.filter((row) => row.id !== ch.id);
                  if (!c.residential_channels.some((row) => row.exit_id === ch.exit_id))
                    c.exits = c.exits.filter((e) => e.id !== ch.exit_id);
                }),
              ),
            refs.length
              ? { titleKey: "delete_referenced", actionKey: "reject_and_delete", detail }
              : {},
          );
        }),
        danger: true,
      },
    );
    return entries;
  }

  function nodeCounts() {
    const subs = config?.subscriptions ?? [];
    const totalFromSubs = subs.reduce((sum, s) => sum + (s.node_count || 0), 0);
    const total = nodesLoadedOnce ? nodesList.length : totalFromSubs;
    const healthyMap = status?.healthy_by_subscription ?? {};
    const healthyFromMap = Object.values(healthyMap).reduce((sum, n) => sum + (n || 0), 0);
    const hasMap = Object.keys(healthyMap).length > 0;
    let healthy;
    if (nodesLoadedOnce) {
      healthy = nodesList.filter((n) => (n.cooldown_remaining_secs ?? 0) <= 0 && n.latency_ms != null).length;
    } else if (hasMap) {
      healthy = healthyFromMap;
    } else {
      healthy = (status?.available_regions ?? []).reduce((sum, r) => sum + (r.count || 0), 0);
    }
    return { healthy, total };
  }

  function renderStatusBar(resChannels) {
    const ver = status?.version ? (String(status.version).startsWith("v") ? status.version : "v" + status.version) : "—";
    if (isSingleVpn) {
      const vpn = status?.vpn;
      const phase = status?.state === "stopped" ? "disconnected" : (vpn?.phase ?? "disconnected");
      const dotState =
        phase === "connected"
          ? "active"
          : phase === "switching" || phase === "verifying"
            ? "connecting"
            : phase === "blocked"
              ? "bad"
              : "idle";
      const phaseText =
        phase === "connected"
          ? t("active")
          : phase === "switching"
            ? t("vpn_phase_switching")
            : phase === "verifying"
              ? t("verifying")
              : phase === "blocked"
                ? t("vpn_phase_blocked")
                : t("stopped");
      const target = vpn?.target;
      const exitLabel =
        target?.kind === "residential"
          ? resChannels.find((c) => c.id === target.id)?.name ?? t("res_short")
          : t("default_channel");
      const left = el(
        "div",
        "statusbar-group statusbar-left",
        el("span", "statusbar-item", el("span", "state-dot " + dotState), el("span", "", phaseText)),
        el("span", "meta-sep"),
        el("span", "statusbar-item muted truncate", exitLabel),
      );
      const right = el(
        "div",
        "statusbar-group statusbar-right",
        el("span", "statusbar-item mono muted", ver),
      );
      return el("footer", "statusbar", left, right);
    }

    const runState = status?.state ?? (config?.default_channel?.enabled ? "running" : "stopped");
    const dotState =
      runState === "degraded" ? "bad" : runState === "running" ? "active" : runState === "starting" ? "connecting" : "idle";
    const left = el(
      "div",
      "statusbar-group statusbar-left",
      el("span", "statusbar-item", el("span", "state-dot " + dotState), el("span", "", t(runState))),
    );
    if (systemProxy) {
      const wantsSp = Boolean(config?.default_channel?.take_system_proxy);
      const spOn =
        status?.system_proxy != null
          ? Boolean(status.system_proxy.active)
          : false;
      left.append(
        el("span", "meta-sep statusbar-secondary"),
        el(
          "span",
          "statusbar-item statusbar-secondary",
          ...(wantsSp
            ? [
                el("span", "muted", t("access_system_proxy")),
                el("span", "", spOn ? t("sys_proxy_on") : t("sys_proxy_off")),
              ]
            : [el("span", "muted", t("access_port_only"))]),
        ),
      );
    }
    const enabledRes = resChannels.filter((c) => c.enabled);
    const okRes = enabledRes.filter((c) => c.running && !c.locked).length;
    const metas = enabledRes.map((c) => channelLockMeta(t, c)).filter(Boolean);
    const verifyingCount = metas.filter((m) => m.kind === "verifying").length;
    const interceptedCount = metas.filter((m) => m.kind === "intercepted").length;
    const blockedCount = metas.filter((m) => m.kind === "blocked").length;
    const hasBadRes = blockedCount > 0 || interceptedCount > 0;
    const hasWarnRes = !hasBadRes && verifyingCount > 0;
    const parts = [];
    if (hasBadRes || hasWarnRes) {
      if (okRes > 0 || hasBadRes) parts.push(`${okRes} ${t("res_unit_ok")}`);
      if (verifyingCount > 0) parts.push(`${verifyingCount} ${t("res_unit_verifying")}`);
      if (interceptedCount > 0) parts.push(`${interceptedCount} ${t("res_unit_intercepted")}`);
      if (blockedCount > 0) parts.push(`${blockedCount} ${t("res_unit_locked")}`);
    }
    const resText = parts.length
      ? parts.join(" · ")
      : `${enabledRes.filter((c) => c.running).length} ${t("res_unit_running")}`;
    const resCls = hasBadRes ? " is-bad" : hasWarnRes ? " is-warn" : "";
    left.append(
      el("span", "meta-sep statusbar-secondary"),
      el(
        "span",
        "statusbar-item statusbar-secondary" + resCls,
        el("span", hasBadRes || hasWarnRes ? "" : "muted", t("res_short")),
        el("span", "mono", resText),
      ),
    );

    const right = el(
      "div",
      "statusbar-group statusbar-right",
      el(
        "span",
        "statusbar-item statusbar-secondary muted mono",
        `${t("builtin_rules_short")} 5 ${t("builtin_groups_unit")}`,
      ),
      el("span", "meta-sep statusbar-secondary"),
      el("span", "statusbar-item mono muted", ver),
    );
    return el("footer", "statusbar", left, right);
  }

  function renderPanelBar(counts, rulesCount) {
    const bar = el("nav", "panel-bar");
    bar.setAttribute("role", "tablist");
    bar.setAttribute("aria-label", t("overview"));

    const defs = [
      ["overview", t("tab_overview"), null],
      ["nodes", t("tab_nodes"), counts.total > 0 ? `${counts.healthy}/${counts.total}` : counts.healthy > 0 ? String(counts.healthy) : null],
      ["rules", t("tab_rules"), String(rulesCount)],
    ];
    for (const [id, label, badge] of defs) {
      const btn = button("panel-tab", "", () => setTab(id));
      btn.setAttribute("role", "tab");
      btn.setAttribute("aria-selected", String(id === activeTab));
      btn.append(el("span", "", label));
      if (badge != null) btn.append(el("span", "count-badge mono", badge));
      bar.append(btn);
    }
    return bar;
  }

  function renderOverview(d, regions, resChannels, coreStopped) {
    const dLive = status?.default_channel ?? {};
    const channel = {
      ...dLive,
      ...d,
      running: !coreStopped && Boolean(dLive.running),
      locked: !coreStopped && Boolean(dLive.locked),
    };
    const subs = config.subscriptions ?? [];
    const single = subs.filter((s) => s.enabled).length === 1;
    const measured =
      single && !coreStopped && regions.length > 0
        ? regions.reduce((n, r) => n + (r.count || 0), 0)
        : null;
    const subProps = {
      sources: subs.map((s) => ({
        ...s,
        refreshing: refreshingSubId === s.id,
        healthy: status.healthy_by_subscription?.[s.id] ?? s.healthy ?? (s.enabled ? measured : null),
      })),
      primary: d.active_subscription_id,
      onPrimary: (active_subscription_id) => changeDefault({ active_subscription_id }),
      onRefresh: (id) => run(() => refresh(id)),
      onAddSubscription: hasSettings ? undefined : () => openSubscriptionEditor(ctx()),
      onManageSubscriptions: hasSettings ? undefined : () => subscriptions(ctx()),
      onEditPolicy: hasSettings ? undefined : network,
    };

    const vpnTarget = status?.vpn?.target ?? { kind: "default" };
    const vpnPhase = coreStopped ? "disconnected" : (status?.vpn?.phase ?? "disconnected");
    const vpnRunning = isSingleVpn && !coreStopped && vpnPhase !== "disconnected";
    const activeRes =
      vpnRunning && vpnTarget.kind === "residential"
        ? resChannels.find((ch) => ch.id === vpnTarget.id) ?? null
        : null;
    const relayRole = !activeRes
      ? null
      : activeRes.transit === "direct"
        ? "direct"
        : "relay";
    const defaultEnabled = isSingleVpn ? vpnRunning && !activeRes : Boolean(d.enabled);
    const isSwitching = isSingleVpn && vpnPhase === "switching";
    const defaultCardChannel = isSingleVpn
      ? {
          ...channel,
          enabled: defaultEnabled,
          running: defaultEnabled,
          locked: defaultEnabled && Boolean(dLive.locked),
          pending: isSwitching || Boolean(dLive.pending),
          selected_regions:
            activeRes && activeRes.transit && typeof activeRes.transit === "object"
              ? activeRes.transit.selected_subscriptions?.regions ?? []
              : d.selected_regions ?? [],
        }
      : {
          ...channel,
          enabled: !coreStopped && Boolean(d.enabled),
          locked: !coreStopped && Boolean(d.enabled && dLive.locked),
        };
    const regionReadOnly = Boolean(
      activeRes && activeRes.transit && typeof activeRes.transit === "object",
    );
    const stopVpn = () =>
      typeof transport.stop === "function"
        ? run(async () => {
            await transport.stop();
            status = await transport.getStatus();
            render();
          })
        : toggleCore();

    const row1 = createDefaultChannelCard({
      t,
      channel: defaultCardChannel,
      coreStopped,
      regions,
      systemProxy,
      systemProxyActive: Boolean(status?.system_proxy?.active),
      singleVpn: isSingleVpn,
      relayRole,
      subscription: subProps,
      onToggle: isSingleVpn
        ? () => void (defaultEnabled ? stopVpn() : connectExit({ kind: "default" }))
        : (_id, next) => void toggleDefault(next),
      onMode: (mode) => changeDefault({ mode }),
      onRegions: regionReadOnly ? undefined : (selected_regions) => changeDefault({ selected_regions }),
      onSystemProxy: (take_system_proxy) => changeDefault({ take_system_proxy }),
      onUnpin: typeof transport.pinNode === "function" ? () => void pinNode(null) : undefined,
      onNotify: notify,
    });

    const resHead = el(
      "div",
      "channel-row block-heading",
      el("div", "block-title-row grow", el("strong", "", t("residential")), el("span", "count-badge mono", String(resChannels.length))),
    );
    if (resChannels.length) {
      const addResBtn = button("button sm", "", () => run(() => residential(ctx())));
      addResBtn.append(icon("plus"), el("span", "", t("add_channel")));
      resHead.append(addResBtn);
    }
    const resList = createResidentialList({
      t,
      channels: resChannels,
      coreStopped,
      singleVpn: isSingleVpn,
      onToggle: isSingleVpn
        ? (id, next) => void (next ? connectExit({ kind: "residential", id }) : stopVpn())
        : (id, next) =>
            run(async () => {
              const existing = config.residential_channels.find((row) => row.id === id);
              if (next && coreStopped && existing?.enabled && typeof transport.start === "function") {
                await transport.start();
                status = await transport.getStatus();
                render();
                return;
              }
              await commit((c) => (c.residential_channels.find((row) => row.id === id).enabled = next));
            }),
      onNotify: notify,
      onVerify: () => void recheck(),
      onApprove: (ch) => {
        const raw = config.residential_channels.find((c) => c.id === ch.id);
        if (raw) void run(() => residential(ctx(), raw));
      },
      onAdd: () => run(() => residential(ctx())),
      menu: (ch) => menu(config.residential_channels.find((c) => c.id === ch.id)),
    });
    const row2 = el("section", "block res-block", resHead, resList);

    return el("div", "overview-pane", row1, row2);
  }

  function render({ defer = false } = {}) {
    if (!config || !status) return;

    const d = config.default_channel ?? {};
    const dLive = status.default_channel ?? {};
    const subs = config.subscriptions ?? [];
    const cfgRes = config.residential_channels ?? [];
    const liveRes = status.residential_channels ?? [];
    const regions = status.available_regions ?? [];
    const rulesList = config.rules ?? [];

    const first = !subs.length && !cfgRes.length;
    const coreStopped = status.state === "stopped";
    const vpnTarget = status?.vpn?.target ?? { kind: "default" };
    const vpnPhase = coreStopped ? "disconnected" : (status?.vpn?.phase ?? "disconnected");
    const vpnRunning = isSingleVpn && !coreStopped && vpnPhase !== "disconnected";
    const activeResId = vpnRunning && vpnTarget.kind === "residential" ? vpnTarget.id : null;
    const isSwitching = isSingleVpn && vpnPhase === "switching";
    const dEnabled = isSingleVpn ? vpnRunning && !activeResId : Boolean(d.enabled);
    const lockedLive = coreStopped
      ? []
      : liveRes.filter((ch) => ch.locked && (!isSingleVpn || ch.id === activeResId));
    const liveById = new Map(liveRes.map((ch) => [ch.id, ch]));
    const exitById = new Map();
    const ruleCounts = new Map();
    if (activeTab === "overview" && cfgRes.length) {
      for (const exit of config.exits ?? []) {
        if (!exitById.has(exit.id)) exitById.set(exit.id, exit);
      }
      for (const rule of rulesList) {
        const id = rule.target?.residential;
        if (rule.enabled && id) ruleCounts.set(id, (ruleCounts.get(id) ?? 0) + 1);
      }
    }
    const resChannels = cfgRes.map((c) => {
      const live = liveById.get(c.id);
      const exitDef = exitById.get(c.exit_id);
      const isActiveRes = isSingleVpn && activeResId === c.id;
      const ch = {
        ...c,
        ...live,
        expected_ip: exitDef?.expected_ip ?? null,
        ruleCount: ruleCounts.get(c.id) ?? 0,
        pending: isSwitching || Boolean(live?.pending),
        enabled: isSingleVpn ? isActiveRes : !coreStopped && Boolean(c.enabled),
        running: isSingleVpn
          ? isActiveRes && Boolean(live?.running)
          : !coreStopped && Boolean(live?.running),
        locked: isSingleVpn
          ? isActiveRes && Boolean(live?.locked)
          : !coreStopped && Boolean(c.enabled && live?.locked),
      };
      if (activeTab === "overview") {
        ch.steps = routeSteps(t, ch, lockedLive.length === 1 ? status.diagnostic : null);
      }
      return ch;
    });
    const failedEnabledCount = resChannels.filter((c) => {
      if (!c.enabled) return false;
      const m = channelLockMeta(t, c);
      return Boolean(m && m.kind !== "verifying");
    }).length;
    const dFailed = Boolean(dEnabled && dLive.locked && dLive.locked_reason);
    const hasIssue = !coreStopped && Boolean(status.diagnostic || dFailed || failedEnabledCount > 0);
    const anyFailed = status.state === "degraded" || dFailed || failedEnabledCount > 0;
    const anyVerifying =
      (dEnabled && dLive.running && dLive.locked && !dLive.locked_reason) ||
      resChannels.some((c) => c.enabled && c.running && c.locked && !c.locked_reason);
    const anyActive =
      (dEnabled && dLive.running && !dLive.locked) ||
      resChannels.some((c) => c.enabled && c.running && !c.locked);
    const visualState = coreStopped
      ? "idle"
      : status.state === "starting"
        ? "connecting"
        : anyFailed
          ? "degraded"
          : anyVerifying
            ? "connecting"
            : anyActive
              ? "active"
              : "idle";

    onChange({
      enabled: Boolean(d.enabled),
      first,
      state: visualState,
      runState: status.state,
      hasIssue,
      busy: rechecking,
    });

    if (defer && !first && isPopoverOpen()) {
      pendingRender = true;
      return;
    }
    pendingRender = false;
    closePopoverMenu();

    const activeEl = content.ownerDocument?.activeElement;
    const focusTag = activeEl?.dataset?.searchFocus || "";
    const selStart = focusTag ? activeEl.selectionStart : null;
    const selEnd = focusTag ? activeEl.selectionEnd : null;

    if (first) {
      if (!content.querySelector(".welcome")) content.replaceChildren(welcome());
      return;
    }
    if (welcomeCleanup) {
      welcomeCleanup();
      welcomeCleanup = null;
    }

    const counts = nodeCounts();
    const panelBar = renderPanelBar(counts, rulesList.length);
    const statusBar = renderStatusBar(resChannels);

    let pane;
    if (activeTab === "nodes") {
      pane = createNodesView({
        t,
        status,
        nodes: nodesList,
        filter: nodesFilter,
        query: nodesQuery,
        loading: nodesLoading,
        onFilter: (next) => {
          nodesFilter = next;
          render();
        },
        onQuery: (next) => {
          nodesQuery = next;
          render();
        },
        onPin: typeof transport.pinNode === "function" ? (id) => void pinNode(id) : undefined,
      });
    } else if (activeTab === "rules") {
      const rulesPaused =
        isSingleVpn && !coreStopped && status?.vpn?.target?.kind === "residential";
      pane = createRulesView({
        t,
        config,
        status,
        singleVpn: isSingleVpn,
        rulesPaused,
        filter: rulesFilter,
        query: rulesQuery,
        foldOpen: rulesFoldOpen,
        updatingRules,
        onFilter: (next) => {
          rulesFilter = next;
          render();
        },
        onQuery: (next) => {
          rulesQuery = next;
          render();
        },
        onFoldToggle: (open) => {
          rulesFoldOpen = open;
        },
        onUpdateRules:
          !rulesPaused && typeof transport.updateRules === "function"
            ? () => void updateRules()
            : undefined,
        onFallbackPolicy: !rulesPaused
          ? (fallback_policy) => changeDefault({ fallback_policy })
          : undefined,
        onAddRule: () =>
          openRuleEditor({
            t,
            config,
            singleVpn: isSingleVpn,
            onSave: (rule) => commit((c) => c.rules.push(rule)),
          }),
        onEditRule: (rule) =>
          openRuleEditor({
            t,
            config,
            rule,
            singleVpn: isSingleVpn,
            onSave: (updated) =>
              commit((c) => {
                const idx = c.rules.findIndex((r) => r.id === updated.id);
                if (idx >= 0) c.rules[idx] = updated;
              }),
          }),
        onToggleRule: (id, next) =>
          run(() =>
            commit((c) => {
              const target = c.rules.find((r) => r.id === id);
              if (target) target.enabled = next;
            }),
          ),
        onDeleteRule: (id) =>
          run(() =>
            commit((c) => {
              c.rules = c.rules.filter((r) => r.id !== id);
            }),
          ),
      });
    } else {
      pane = renderOverview(d, regions, resChannels, coreStopped);
    }

    if (lastViewKey !== "" && lastViewKey !== activeTab) {
      pane.classList.add("panel-enter");
    }
    lastViewKey = activeTab;
    const inner = el("div", "workspace-inner", pane);
    const prevScrollEl = content.querySelector(".workspace-scroll");
    const prevScrollTop = prevScrollEl?.dataset.tab === activeTab ? prevScrollEl.scrollTop : 0;
    const scroller = el("div", "workspace-scroll", inner);
    scroller.dataset.tab = activeTab;
    content.replaceChildren(el("div", "workspace-shell", panelBar, scroller, statusBar));
    if (prevScrollTop > 0) scroller.scrollTop = prevScrollTop;

    if (focusTag) {
      const nextInput = content.querySelector(`[data-search-focus="${focusTag}"]`);
      if (nextInput) {
        nextInput.focus({ preventScroll: true });
        if (selStart != null && selEnd != null && typeof nextInput.setSelectionRange === "function") {
          nextInput.setSelectionRange(selStart, selEnd);
        }
      }
    }
  }

  function isDwellTick(next) {
    // Only compare the small status snapshots, never the config or node lists.
    // A new sample can change individual rows without changing the region minima.
    const dwell = next?.default_channel?.dwell_remaining_secs;
    if (!config || !status || !Number.isFinite(dwell) || next.sample_revision == null ||
        status.sample_revision !== next.sample_revision ||
        status.default_channel?.dwell_remaining_secs === dwell) return false;
    const channel = { ...status.default_channel, dwell_remaining_secs: dwell };
    return JSON.stringify({ ...status, default_channel: channel }) === JSON.stringify(next);
  }

  function accept(next) {
    if (isDwellTick(next)) {
      status = next;
      if (activeTab === "rules") {
        const age = content.querySelector(".builtin-age");
        if (age) age.textContent = formatRelativeTime(t, status.rules_updated_at);
      } else {
        const label = content.querySelector(".dwell-remaining");
        if (label) {
          const prefix = activeTab === "overview" ? t("dwell_label") + " " : "";
          label.textContent = prefix + formatDwell(t, next.default_channel.dwell_remaining_secs);
        }
        if (activeTab === "nodes" && !nodesLoading && (!nodesLoadedOnce || next.default_channel.cooldown_count)) {
          void loadNodes();
        }
      }
      return;
    }
    if (status && next?.state !== status?.state) {
      if (next?.state === "running") {
        events.unshift({
          time: new Date().toLocaleTimeString(),
          kind: "event_started",
        });
      } else if (next?.state === "stopped") {
        events.unshift({
          time: new Date().toLocaleTimeString(),
          kind: "event_stopped",
        });
      }
      events.splice(80);
    }
    if (next?.diagnostic?.layer !== status?.diagnostic?.layer) {
      events.unshift({
        time: new Date().toLocaleTimeString(),
        layer: next?.diagnostic?.layer,
        kind: next?.diagnostic ? "diagnostics" : "recovered",
      });
      events.splice(80);
    }
    const newSamples = status?.sample_revision !== next?.sample_revision;
    status = next;
    render({ defer: true });
    if (activeTab === "nodes" && (newSamples || !nodesLoading)) void loadNodes();
  }

  async function applyQuickRule(spec, flowId) {
    let updated = false;
    await commit((c) => {
      const idx = c.rules.findIndex(
        (r) =>
          r.match_type === spec.match_type &&
          String(r.pattern || "").trim().toLowerCase() === spec.pattern.toLowerCase(),
      );
      if (idx >= 0) {
        updated = true;
        c.rules[idx] = { ...c.rules[idx], enabled: true, target: spec.target };
      } else {
        c.rules.unshift({
          id: uid(),
          enabled: true,
          match_type: spec.match_type,
          pattern: spec.pattern,
          target: spec.target,
          remark: "",
        });
      }
    });
    if (flowId && typeof transport.closeFlow === "function") {
      await transport.closeFlow(flowId).catch(() => {});
    }
    notify(t(updated ? "quick_rule_updated" : "quick_rule_saved"));
  }

  offs.push(await transport.onStatus(accept));
  if (transport.onConfig)
    offs.push(
      await transport.onConfig((next) => {
        config = next;
        render({ defer: true });
        if (activeTab === "nodes") void loadNodes();
      }),
    );
  const [initial, snapshot] = await Promise.all([transport.getConfig(), transport.getStatus()]);
  config ??= initial;
  accept(status ?? snapshot);
  return {
    power,
    toggleCore,
    recheck,
    network,
    commit,
    refresh,
    addSubscription: (onSaved) => openSubscriptionEditor(ctx(), null, onSaved),
    editSubscription: (source, onSaved) => openSubscriptionEditor(ctx(), source, onSaved),
    getConfig: () => (config ? structuredClone(config) : null),
    diagnostics: () => diagnostics(t, transport, events, run, () => status, applyQuickRule),
    refreshLanguage() {
      content.replaceChildren();
      render();
    },
    destroy() {
      clearTimeout(toastTimer);
      welcomeCleanup?.();
      welcomeCleanup = null;
      closePopoverMenu();
      offs.forEach((off) => off?.());
    },
  };
}
