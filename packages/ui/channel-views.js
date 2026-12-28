import { el, button } from "./dom.js";
import { copyText } from "./forms.js";
import { createIconButton, icon } from "./icons.js";
import { createSwitchControl, createSelectControl } from "./settings.js";
import { openPopoverMenu } from "./popover.js";
import { latencyGradeKey, formatDwell } from "./node-views.js";

// Controlled views: callbacks request changes; only host snapshots confirm them.
const LOCK_REASON_KEYS = {
  transit: "reason_transit",
  residential: "reason_residential",
  ip_drift: "reason_ip_drift",
  engine: "reason_engine",
  subscription: "reason_subscription",
};

export function channelLockMeta(t, channel, kind = "residential") {
  if (!channel?.locked) return null;
  if (!channel.locked_reason) {
    const isDefault = kind === "default";
    return {
      kind: "verifying",
      tone: "is-warn",
      dot: "connecting",
      label: t(isDefault ? "testing_nodes" : "verifying"),
      reason: "",
      hint: isDefault ? "" : t("verifying_hint"),
    };
  }
  const intercepted = channel.locked_reason === "ip_drift";
  const reasonKey = LOCK_REASON_KEYS[channel.locked_reason];
  return {
    kind: intercepted ? "intercepted" : "blocked",
    tone: "is-bad",
    dot: "bad",
    label: t(intercepted ? "flow_intercepted" : "flow_blocked"),
    reason: reasonKey ? t(reasonKey) : "",
    hint: "",
  };
}

function status(t, channel, kind = "residential") {
  const lock = channelLockMeta(t, channel, kind);
  const state = lock ? null : channel.state ?? (channel.running ? "active" : "idle");
  const dot = el("span", "state-dot " + (lock ? lock.dot : state));
  dot.title = lock ? (lock.reason ? `${lock.label} · ${lock.reason}` : lock.hint || lock.label) : t(state);
  dot.setAttribute("role", "img");
  dot.setAttribute("aria-label", dot.title);
  return dot;
}

function isWindowsHost() {
  const nav = globalThis.navigator;
  const plat = String(nav?.userAgentData?.platform || nav?.platform || nav?.userAgent || "");
  return /win/i.test(plat);
}

function authPrefix(channel) {
  const a = channel?.auth;
  if (!a?.username) return "";
  return encodeURIComponent(a.username) + ":" + encodeURIComponent(a.password || "") + "@";
}

export function buildProxyUrl(scheme, channel) {
  return `${scheme}://${authPrefix(channel)}127.0.0.1:${channel.port}`;
}

export function buildEnvCommand(channel, win = isWindowsHost()) {
  const http = buildProxyUrl("http", channel);
  const socks = buildProxyUrl("socks5", channel);
  if (win) {
    return `$env:HTTPS_PROXY="${http}"; $env:HTTP_PROXY="${http}"; $env:ALL_PROXY="${socks}"`;
  }
  return `export https_proxy=${http} http_proxy=${http} all_proxy=${socks}`;
}

function openPortMenu(anchor, t, channel, includeEnv, onNotify, onCopy) {
  const copyAndNotify = async (text) => {
    const ok = onCopy
      ? await onCopy(text).then(() => true, () => false)
      : await copyText(text);
    onNotify?.(t(ok ? "copied" : "copy_manual"), ok ? "info" : "bad");
  };
  const entries = [
    {
      icon: "copy",
      label: `${t("copy")} HTTP ${t("proxy_short")}`,
      onSelect: () => void copyAndNotify(buildProxyUrl("http", channel)),
    },
    {
      icon: "copy",
      label: `${t("copy")} SOCKS5 ${t("proxy_short")}`,
      onSelect: () => void copyAndNotify(buildProxyUrl("socks5", channel)),
    },
  ];
  if (includeEnv) {
    entries.push({
      icon: "terminal",
      label: t("copy_env"),
      onSelect: () => void copyAndNotify(buildEnvCommand(channel)),
    });
  }
  entries.push(
    { sep: true },
    {
      icon: "copy",
      label: t("copy_port_only"),
      onSelect: () => void copyAndNotify(String(channel.port)),
    },
  );
  openPopoverMenu(anchor, entries);
}

function portButton(t, channel, { includeEnv = false, onCopy, onNotify } = {}) {
  const caret = icon("chevron");
  caret.classList.add("port-caret");
  const node = button("port mono port-dropdown", "", () => {
    openPortMenu(node, t, channel, includeEnv, onNotify, onCopy);
  });
  node.append(el("span", "", ":" + channel.port), caret);
  node.title = t("copy_port");
  node.setAttribute("aria-label", t("copy_port") + " " + channel.port);
  node.setAttribute("aria-haspopup", "menu");
  node.setAttribute("aria-expanded", "false");
  return node;
}

function toggle(channel, label, onToggle) {
  return createSwitchControl({
    label,
    checked: Boolean(channel.enabled),
    disabled: !onToggle || Boolean(channel.pending),
    onToggle: (next) => onToggle(channel.id, next),
  });
}

function choice(cls, label, pressed, action) {
  const node = button(cls, label, action);
  node.setAttribute("aria-pressed", String(pressed));
  return node;
}

// Core RegionCount[]; an empty selection means all regions.
export function createRegionChips({ t, regions = [], selected = [], onRegions, grid = false }) {
  const container = el("div", grid ? "region-grid" : "region-chips");
  container.setAttribute("role", "group");
  container.setAttribute("aria-label", t("regions"));
  const totalCount = regions.reduce((sum, r) => sum + (r.count || 0), 0);

  if (grid) {
    const anyBtn = button("region-cell", "", onRegions && (() => onRegions([])));
    anyBtn.setAttribute("aria-pressed", String(!selected.length));
    anyBtn.title = totalCount > 0 ? `${t("unlimited")} · ${totalCount} ${t("nodes_unit")}` : t("unlimited");
    anyBtn.append(
      el("span", "region-name truncate", t("unlimited")),
      el("span", "region-metric mono", totalCount > 0 ? String(totalCount) : "—"),
    );
    container.append(anyBtn);

    for (const { code: id, name: label, count, best_latency_ms } of regions) {
      const active = selected.includes(id);
      const cell = button(
        "region-cell",
        "",
        onRegions && (() => onRegions(active ? selected.filter((v) => v !== id) : [...selected, id])),
      );
      cell.setAttribute("aria-pressed", String(active));
      const metric = best_latency_ms != null ? best_latency_ms + "ms" : String(count ?? 0);
      const parts = [label, `${count ?? 0} ${t("nodes_unit")}`];
      if (best_latency_ms != null) parts.push(`${best_latency_ms} ${t("ms")}`);
      cell.title = parts.join(" · ");
      cell.append(
        el("span", "region-name truncate", label),
        el("span", "region-metric mono", metric),
      );
      container.append(cell);
    }
    return container;
  }

  container.append(choice("region-chip", t("unlimited"), !selected.length, onRegions && (() => onRegions([]))));
  for (const { code: id, name: label, count } of regions) {
    const active = selected.includes(id);
    container.append(
      choice(
        "region-chip",
        label + " " + count,
        active,
        onRegions && (() => onRegions(active ? selected.filter((v) => v !== id) : [...selected, id])),
      ),
    );
  }
  return container;
}

function formatCompactBytes(value) {
  if (!Number.isFinite(value) || value < 0) return "—";
  const units = ["B", "KiB", "MiB", "GiB", "TiB"];
  let i = 0;
  let v = value;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i++;
  }
  return v.toFixed(i ? 1 : 0) + " " + units[i];
}

function renderSubscriptionStrip(t, sub) {
  const {
    sources = [],
    primary,
    onPrimary,
    onRefresh,
    onAddSubscription,
    onManageSubscriptions,
    onEditPolicy,
  } = sub;
  const source = sources.find((s) => s.id === primary) ?? sources[0];

  const canSwitch = sources.length > 1 && Boolean(onPrimary);
  let switcherNode;
  if (canSwitch) {
    const caret = icon("chevron");
    caret.classList.add("dropdown-caret");
    switcherNode = button("sub-switcher", "", () => {
      openPopoverMenu(
        switcherNode,
        sources.map((s) => ({
          icon: s.id === primary ? "check" : "globe",
          label: s.name,
          active: s.id === primary,
          onSelect: () => onPrimary(s.id),
        })),
      );
    });
    switcherNode.setAttribute("aria-haspopup", "menu");
    switcherNode.setAttribute("aria-expanded", "false");
    switcherNode.append(el("span", "truncate", source ? source.name : t("primary")), caret);
    switcherNode.title = source ? source.name : t("primary");
  } else {
    switcherNode = el("strong", "sub-switcher-static truncate", source ? source.name : t("primary"));
    switcherNode.title = source ? source.name : t("primary");
  }

  const main = el(
    "div",
    "default-sub-main",
    el("span", "default-sub-label muted", t("subscriptions")),
    switcherNode,
  );

  const actions = el("div", "default-sub-actions");
  if (source) {
    const healthText = `${source.healthy ?? "—"} / ${source.node_count ?? 0}`;
    const healthPill = el("span", "kit-like-badge mono sub-health", healthText);
    healthPill.title = t("healthy");
    actions.append(healthPill);
  }
  if (onAddSubscription) {
    actions.append(
      createIconButton({
        icon: "plus",
        title: t("add_subscription"),
        size: "sm",
        variant: "ghost",
        onClick: onAddSubscription,
      }),
    );
  }
  if (onRefresh) {
    const refreshBtn = createIconButton({
      icon: "refresh",
      title: t("refresh"),
      size: "sm",
      variant: "ghost",
      spinning: Boolean(source?.refreshing),
      onClick: source ? () => onRefresh(source.id) : undefined,
    });
    refreshBtn.disabled = !source || Boolean(source?.refreshing);
    actions.append(refreshBtn);
  }
  if (onManageSubscriptions) {
    actions.append(button("text-action", t("manage"), onManageSubscriptions));
  }
  if (onEditPolicy) {
    actions.append(button("text-action", t("policy"), onEditPolicy));
  }

  const bar = el("div", "default-sub-bar", el("div", "default-sub-row", main, actions));
  const quota = source?.userinfo;
  if (quota?.total > 0) {
    const used = (quota.upload || 0) + (quota.download || 0);
    const percent = Math.max(0, Math.min(100, (100 * used) / quota.total));
    const fill = el("span");
    fill.style.width = percent + "%";
    const meter = el("div", "quota", fill);
    meter.setAttribute("role", "progressbar");
    meter.setAttribute("aria-label", t("quota"));
    meter.setAttribute("aria-valuenow", String(Math.round(percent)));
    bar.append(
      el(
        "div",
        "quota-row",
        meter,
        el(
          "div",
          "quota-meta muted",
          el("span", "mono", `${formatCompactBytes(used)} / ${formatCompactBytes(quota.total)}`),
          el("span", "mono", `${Math.round(percent)}%`),
        ),
      ),
    );
  }
  return bar;
}

export function createDefaultChannelCard(opts) {
  const {
    t,
    channel,
    coreStopped = false,
    regions = [],
    subscription = null,
    onMode,
    onToggle,
    onRegions,
    onUnpin,
    onCopy,
    onNotify,
    systemProxy = false,
    systemProxyActive = false,
    onSystemProxy,
  } = opts;
  const effectiveChannel = coreStopped ? { ...channel, running: false, locked: false, state: "idle" } : channel;
  const title = t("default_channel");
  const modes = el("div", "segmented default-mode-seg");
  modes.setAttribute("role", "group");
  modes.setAttribute("aria-label", t("mode"));
  for (const mode of ["smart", "global", "direct"]) {
    modes.append(choice("", t(mode), mode === channel.mode, onMode && (() => onMode(mode))));
  }
  const head = el(
    "div",
    "default-card-head",
    el("div", "default-head-title", status(t, effectiveChannel, "default"), el("strong", "truncate channel-title", title)),
    modes,
    el(
      "div",
      "default-head-right",
      portButton(t, channel, { includeEnv: true, onCopy, onNotify }),
      toggle(channel, title, onToggle),
    ),
  );

  const enabledAndRunning = Boolean(channel.enabled) && !coreStopped;
  const lock = enabledAndRunning ? channelLockMeta(t, effectiveChannel, "default") : null;
  const isBadLock = Boolean(lock && lock.kind !== "verifying");
  const active = enabledAndRunning && channel.mode !== "direct" && !lock;
  const nodeLabel = !enabledAndRunning
    ? t("stopped")
    : channel.mode === "direct"
      ? t("direct")
      : lock
        ? lock.kind === "verifying"
          ? t("waiting_sample")
          : lock.reason || lock.label
        : channel.current_node || t("waiting_sample");
  const titleNode = el("strong", "exit-node truncate" + (isBadLock ? " is-bad" : ""), nodeLabel);
  titleNode.title = lock?.reason ? `${lock.label} · ${lock.reason}` : nodeLabel;

  const topLine = el("div", "exit-box-top", titleNode);
  if (lock) {
    const pill = el("span", "fail-closed " + lock.tone, lock.label);
    if (isBadLock) pill.title = t("blocked_hint");
    topLine.append(pill);
  } else if (active && channel.latency_ms != null) {
    const gradeKey = latencyGradeKey(channel.tier);
    const warn = channel.tier != null && channel.tier >= 2;
    const pill = el(
      "span",
      "latency-split" + (warn ? " is-warn" : ""),
      el("span", "mono", channel.latency_ms + " " + t("ms")),
    );
    if (gradeKey) pill.append(el("span", "latency-grade", t(gradeKey)));
    topLine.append(pill);
  } else if (active) {
    topLine.append(el("span", "latency-split muted", el("span", "mono", "—")));
  }

  const metaLine = el("div", "exit-box-meta muted");
  if (active) {
    if (channel.pinned_node_id && onUnpin) {
      const unpinBtn = button("exit-pin-reset", "", () => onUnpin());
      unpinBtn.title = t("pinned_click_restore");
      unpinBtn.setAttribute("aria-label", t("unpin_node"));
      unpinBtn.append(icon("lock"), el("span", "", t("pinned")));
      metaLine.append(unpinBtn);
    } else {
      metaLine.append(el("span", "", channel.pinned_node_id ? t("pinned") : t("auto_select")));
    }
    metaLine.append(
      el("span", "meta-sep"),
      el("span", "mono", t("dwell_label") + " " + formatDwell(t, channel.dwell_remaining_secs)),
    );
    if (channel.protocol) {
      metaLine.append(el("span", "meta-sep"), el("span", "mono", String(channel.protocol).toUpperCase()));
    }
  } else if (enabledAndRunning && channel.exit_ip) {
    metaLine.append(el("span", "mono", channel.exit_ip));
  } else if (lock?.kind === "verifying") {
    metaLine.append(el("span", "", channel.pinned_node_id ? t("pinned") : t("auto_select")));
  } else {
    metaLine.append(el("span", "", enabledAndRunning ? t("connecting") : t("idle")));
  }

  const exitBox = el("div", "exit-box", topLine, metaLine);
  const regionGrid = createRegionChips({
    t,
    regions,
    selected: channel.selected_regions ?? [],
    onRegions,
    grid: true,
  });

  const body = el("div", "card-body default-card-body", head, exitBox, regionGrid);
  const card = el("section", "card overview-card default-card", body);
  if (subscription) {
    card.append(renderSubscriptionStrip(t, subscription));
  }

  const listenBadge = el("span", "listen-badge", channel.allow_lan ? t("lan_shared") : t("local_only"));
  const footer = el("div", "card-footer");
  if (systemProxy) {
    const sw = createSwitchControl({
      label: t("system_proxy"),
      checked: Boolean(channel.take_system_proxy),
      disabled: !onSystemProxy,
      onToggle: (next) => onSystemProxy?.(next),
    });
    const scopeBadge = el(
      "span",
      "scope-badge" + (systemProxyActive ? " is-active" : ""),
      systemProxyActive ? t("scope_sysproxy_active") : t("scope_port_only"),
    );
    footer.append(
      el("span", "footer-switch", el("span", "", t("system_proxy")), sw),
      el("span", "card-footer-badges", scopeBadge, listenBadge),
    );
  } else {
    footer.append(el("span", "card-footer-left", listenBadge));
  }
  card.append(footer);
  return card;
}

export function createFlowStrip(t, steps, lockOrBlocked) {
  const lock =
    lockOrBlocked && typeof lockOrBlocked === "object"
      ? lockOrBlocked
      : lockOrBlocked
        ? { kind: "blocked", tone: "is-bad", label: t("flow_blocked"), reason: "" }
        : null;
  const isBad = Boolean(lock && lock.kind !== "verifying");
  const strip = el("div", "flow-strip");
  for (const [index, step] of steps.entries()) {
    if (index) strip.append("→");
    const stepFailed = isBad && Boolean(step.failed);
    strip.append(el("span", stepFailed ? "is-bad" : "", step.label + (stepFailed ? " ×" : "")));
  }
  if (isBad && lock.reason) {
    const badge = el("strong", "fail-closed is-bad", lock.reason);
    badge.title = t("blocked_hint");
    strip.append(badge);
  } else if (lock?.kind === "verifying" && lock.hint) {
    strip.append(el("span", "flow-verifying-hint muted", lock.hint));
  }
  return strip;
}

export function createResidentialList({
  t,
  channels = [],
  coreStopped = false,
  onToggle,
  onCopy,
  onNotify,
  onVerify,
  onApprove,
  onAdd,
  menu,
}) {
  if (!channels.length) {
    const empty = el("section", "list-card residential-empty");
    empty.setAttribute("aria-label", t("residential"));
    if (onAdd) {
      const shield = icon("shield");
      const label = el("span", "res-empty-label muted", shield, el("span", "", t("no_channels")));
      label.title = t("blocked_hint");
      const cta = button("button sm primary", "", onAdd);
      cta.append(icon("plus"), el("span", "", t("add_first_channel")));
      empty.append(el("div", "residential-empty-inner", label, cta));
    } else {
      empty.append(el("div", "channel muted", t("no_channels")));
    }
    return empty;
  }

  const list = el("section", "list-card residential-grid");
  list.setAttribute("aria-label", t("residential"));
  list.dataset.count = channels.length >= 2 ? "multi" : "single";

  for (const ch of channels) {
    const isRunning = !coreStopped && Boolean(ch.running);
    const isLocked = !coreStopped && Boolean(ch.locked);
    const lock = isLocked ? channelLockMeta(t, { ...ch, locked: true }) : null;
    const isBadLock = Boolean(lock && lock.kind !== "verifying");
    const steps = ch.steps ?? [
      { label: ch.current_node || t("relay") },
      { label: ch.exit_ip || t("destination") },
    ];
    const forced = Boolean(isBadLock || (!coreStopped && ch.state === "bad"));
    const showDefault = forced || Boolean(lock) || (Boolean(ch.enabled) && isRunning);
    const strip = createFlowStrip(t, steps, lock);
    strip.hidden = !showDefault && !ch.expanded;
    const name = button("truncate grow", ch.name, () => {
      strip.hidden = !strip.hidden;
      name.setAttribute("aria-expanded", String(!strip.hidden));
    });
    name.setAttribute("aria-expanded", String(!strip.hidden));
    name.title = ch.name + " · " + t("route");
    if (forced) name.disabled = true;

    let metricNode;
    if (lock) {
      metricNode = el("span", "fail-closed " + lock.tone, lock.label);
      metricNode.title = isBadLock
        ? [lock.reason, t("blocked_hint")].filter(Boolean).join(" · ")
        : lock.hint || lock.label;
    } else {
      metricNode = el(
        "span",
        "mono muted latency-badge",
        !isRunning || ch.latency_ms == null ? "—" : ch.latency_ms + " " + t("ms"),
      );
    }

    const scopeText =
      ch.ruleCount > 0
        ? `${t("scope_port_and")} ${ch.ruleCount} ${t("scope_rules_unit")}`
        : t("scope_port_only");
    const row = el(
      "div",
      "channel-row residential-row",
      status(t, { ...ch, running: isRunning, locked: isLocked }),
      name,
      el("span", "scope-badge", scopeText),
      portButton(t, ch, { includeEnv: false, onCopy, onNotify }),
      metricNode,
      toggle(ch, ch.name, onToggle),
    );
    if (menu) {
      const more = createIconButton({
        icon: "more",
        title: t("more"),
        size: "sm",
        variant: "ghost",
        onClick: () => openPopoverMenu(more, menu(ch)),
      });
      more.setAttribute("aria-haspopup", "menu");
      row.append(more);
    }

    const cell = el("article", "channel res-cell", row, strip);
    if (isBadLock && ch.locked_reason === "ip_drift" && (onVerify || onApprove)) {
      const actions = el("div", "res-quick-actions");
      if (onVerify) {
        const vb = button("button sm", "", () => onVerify(ch));
        vb.append(icon("refresh"), el("span", "", t("verify")));
        actions.append(vb);
      }
      if (onApprove) {
        const ab = button("button sm", "", () => onApprove(ch));
        ab.append(icon("check"), el("span", "", t("approve_edit")));
        actions.append(ab);
      }
      cell.append(actions);
    }
    list.append(cell);
  }
  return list;
}

export function createSubscriptionBar({ t, sources, primary, onPrimary, onRefresh }) {
  const source = sources.find((s) => s.id === primary);
  const select = createSelectControl({
    label: t("primary"),
    value: primary ?? "",
    cls: "grow",
    disabled: !onPrimary || !sources.length,
    options: [...(!source ? [["", t("primary")]] : []), ...sources.map((s) => [s.id, s.name])],
    onChange: onPrimary,
  });
  const refresh = createIconButton({
    icon: "refresh",
    title: t("refresh"),
    variant: "solid",
    spinning: source?.refreshing,
    onClick: () => onRefresh(primary),
  });
  refresh.disabled = !source || !onRefresh || source.refreshing;
  const health = el("span", "mono muted latency-badge", source ? (source.healthy ?? "—") + "/" + source.node_count : "—");
  health.title = t("healthy");
  const card = el("section", "card", el("div", "channel-row", select, health, refresh));
  const quota = source?.userinfo;
  if (quota?.total > 0) {
    const percent = Math.max(0, Math.min(100, (100 * (quota.upload + quota.download)) / quota.total));
    const fill = el("span");
    fill.style.width = percent + "%";
    const meter = el("div", "quota", fill);
    meter.setAttribute("role", "progressbar");
    meter.setAttribute("aria-label", t("quota"));
    meter.setAttribute("aria-valuenow", String(Math.round(percent)));
    meter.title = t("quota") + " " + Math.round(percent) + "%";
    card.append(el("div", "quota-row", meter));
  }
  return card;
}

export function createSingleVpnOverview({
  t,
  defaultChannel,
  residentialChannels = [],
  vpn = null,
  coreStopped = false,
  regions = [],
  subscription = null,
  onToggleCore,
  onSelectExit,
  onMode,
  onRegions,
  onUnpin,
  onVerify,
  onApprove,
  onAddChannel,
  menu,
}) {
  const target = vpn?.target ?? { kind: "default" };
  const phase = coreStopped ? "disconnected" : (vpn?.phase ?? "disconnected");
  const isResTarget = target?.kind === "residential";
  const activeRes = isResTarget
    ? residentialChannels.find((ch) => ch.id === target.id) ?? null
    : null;
  const effectiveIsRes = Boolean(isResTarget && activeRes);
  const isRunning = !coreStopped && phase !== "disconnected";

  const activeName = effectiveIsRes ? activeRes.name : t("default_channel");
  const heroDotCls =
    phase === "connected"
      ? "active"
      : phase === "switching" || phase === "verifying"
        ? "connecting"
        : phase === "blocked"
          ? "bad"
          : "idle";
  const heroDot = el("span", "state-dot " + heroDotCls);
  heroDot.setAttribute("role", "img");
  heroDot.setAttribute("aria-label", activeName);

  const powerBtn = button(
    "button sm " + (isRunning ? "" : "primary"),
    isRunning ? t("stop_engine") : t("start_engine"),
    onToggleCore,
  );
  powerBtn.disabled = !onToggleCore || phase === "switching";

  const heroHead = el(
    "div",
    "vpn-hero-head",
    el(
      "div",
      "vpn-hero-title-group",
      el("span", "vpn-hero-kicker muted", t("vpn_exit_title")),
      el("div", "vpn-hero-title-row", heroDot, el("strong", "truncate channel-title", activeName)),
    ),
    powerBtn,
  );

  const heroBody = el("div", "card-body vpn-hero-body", heroHead);

  if (effectiveIsRes) {
    const lock = isRunning ? channelLockMeta(t, activeRes, "residential") : null;
    const isBadLock = Boolean(lock && lock.kind !== "verifying");
    const primaryText =
      phase === "switching"
        ? t("vpn_phase_switching")
        : phase === "verifying"
          ? t("vpn_phase_verifying")
          : phase === "blocked"
            ? (lock?.reason ? `${t("vpn_phase_blocked")} · ${lock.reason}` : t("vpn_phase_blocked"))
            : isRunning
              ? activeRes.exit_ip || t("destination")
              : activeRes.expected_ip || t("stopped");
    const topLine = el(
      "div",
      "exit-box-top",
      el("strong", "exit-node mono truncate" + (isBadLock ? " is-bad" : ""), primaryText),
    );
    if (isRunning && phase === "connected" && activeRes.latency_ms != null) {
      topLine.append(
        el("span", "latency-split", el("span", "mono", `${activeRes.latency_ms} ${t("ms")}`)),
      );
    } else if (isRunning && lock) {
      topLine.append(el("span", "fail-closed " + lock.tone, lock.label));
    }
    const relayText =
      activeRes.transit === "direct"
        ? t("vpn_direct_exit")
        : `${t("vpn_relay_base")} · ${activeRes.current_node || t("relay")}`;
    const metaLine = el(
      "div",
      "exit-box-meta muted",
      el("span", "truncate", relayText),
    );
    heroBody.append(
      el("div", "exit-box", topLine, metaLine),
      el("p", "vpn-exclusive-note muted", t("vpn_res_exclusive_note")),
    );
    if (isBadLock && activeRes.locked_reason === "ip_drift" && (onVerify || onApprove)) {
      const actions = el("div", "res-quick-actions");
      if (onVerify) {
        const vb = button("button sm", "", () => onVerify(activeRes));
        vb.append(icon("refresh"), el("span", "", t("verify")));
        actions.append(vb);
      }
      if (onApprove) {
        const ab = button("button sm", "", () => onApprove(activeRes));
        ab.append(icon("check"), el("span", "", t("approve_edit")));
        actions.append(ab);
      }
      heroBody.append(actions);
    }
  } else {
    const modes = el("div", "segmented default-mode-seg vpn-mode-seg");
    modes.setAttribute("role", "group");
    modes.setAttribute("aria-label", t("mode"));
    for (const mode of ["smart", "global", "direct"]) {
      modes.append(choice("", t(mode), mode === defaultChannel.mode, onMode && (() => onMode(mode))));
    }
    const lock = isRunning ? channelLockMeta(t, defaultChannel, "default") : null;
    const isBadLock = Boolean(lock && lock.kind !== "verifying");
    const active = isRunning && defaultChannel.mode !== "direct" && !lock;
    const nodeLabel = !isRunning
      ? t("stopped")
      : phase === "switching"
        ? t("vpn_phase_switching")
        : defaultChannel.mode === "direct"
          ? t("direct")
          : lock
            ? lock.kind === "verifying"
              ? t("waiting_sample")
              : lock.reason || lock.label
            : defaultChannel.current_node || t("waiting_sample");
    const topLine = el(
      "div",
      "exit-box-top",
      el("strong", "exit-node truncate" + (isBadLock ? " is-bad" : ""), nodeLabel),
    );
    if (lock) {
      topLine.append(el("span", "fail-closed " + lock.tone, lock.label));
    } else if (active && defaultChannel.latency_ms != null) {
      const gradeKey = latencyGradeKey(defaultChannel.tier);
      const warn = defaultChannel.tier != null && defaultChannel.tier >= 2;
      const pill = el(
        "span",
        "latency-split" + (warn ? " is-warn" : ""),
        el("span", "mono", defaultChannel.latency_ms + " " + t("ms")),
      );
      if (gradeKey) pill.append(el("span", "latency-grade", t(gradeKey)));
      topLine.append(pill);
    }
    const metaLine = el("div", "exit-box-meta muted");
    if (active) {
      if (defaultChannel.pinned_node_id && onUnpin) {
        const unpinBtn = button("exit-pin-reset", "", () => onUnpin());
        unpinBtn.title = t("pinned_click_restore");
        unpinBtn.setAttribute("aria-label", t("unpin_node"));
        unpinBtn.append(icon("lock"), el("span", "", t("pinned")));
        metaLine.append(unpinBtn);
      } else {
        metaLine.append(el("span", "", defaultChannel.pinned_node_id ? t("pinned") : t("auto_select")));
      }
      metaLine.append(
        el("span", "meta-sep"),
        el("span", "mono", t("dwell_label") + " " + formatDwell(t, defaultChannel.dwell_remaining_secs)),
      );
      if (defaultChannel.protocol) {
        metaLine.append(el("span", "meta-sep"), el("span", "mono", String(defaultChannel.protocol).toUpperCase()));
      }
    } else {
      metaLine.append(el("span", "", isRunning ? t(defaultChannel.mode) : t("idle")));
    }
    heroBody.append(modes, el("div", "exit-box", topLine, metaLine));
  }

  const heroCard = el("section", "card overview-card vpn-hero-card", heroBody);

  // Exclusive exit radio switcher
  const switchHead = el(
    "div",
    "channel-row block-heading",
    el("div", "block-title-row grow", el("strong", "", t("vpn_exit_switch"))),
  );
  if (onAddChannel) {
    const addBtn = button("button sm", "", onAddChannel);
    addBtn.append(icon("plus"), el("span", "", t("add_channel")));
    switchHead.append(addBtn);
  }

  const exitList = el("section", "list-card vpn-exit-list");
  exitList.setAttribute("role", "radiogroup");
  exitList.setAttribute("aria-label", t("vpn_exit_switch"));

  const makeExitRow = ({ selected, running: rowRunning, badgeText, badgeTone, titleText, subText, onSelect, moreEntries }) => {
    const radio = el("span", "vpn-radio" + (selected ? " is-checked" : ""));
    radio.setAttribute("aria-hidden", "true");
    const mainBtn = button("vpn-exit-main", "", () => {
      if (selected && rowRunning) return;
      onSelect?.();
    });
    mainBtn.setAttribute("role", "radio");
    mainBtn.setAttribute("aria-checked", String(Boolean(selected)));
    const textCol = el(
      "span",
      "vpn-exit-text",
      el("span", "vpn-exit-name truncate", titleText),
      subText ? el("span", "vpn-exit-sub muted truncate", subText) : null,
    );
    mainBtn.append(radio, textCol);
    if (badgeText) {
      mainBtn.append(el("span", "vpn-exit-badge" + (badgeTone ? " " + badgeTone : ""), badgeText));
    }
    const row = el("div", "vpn-exit-row" + (selected ? " is-selected" : ""), mainBtn);
    if (moreEntries) {
      const more = createIconButton({
        icon: "more",
        title: t("more"),
        size: "sm",
        variant: "ghost",
        onClick: () => openPopoverMenu(more, moreEntries()),
      });
      more.setAttribute("aria-haspopup", "menu");
      row.append(more);
    }
    return row;
  };

  const defaultSelected = !effectiveIsRes;
  const defaultRunning = defaultSelected && isRunning;
  exitList.append(
    makeExitRow({
      selected: defaultSelected,
      running: defaultRunning,
      badgeText: defaultRunning ? t("vpn_in_use") : null,
      badgeTone: defaultRunning ? "is-active" : "",
      titleText: t("default_channel"),
      subText: t(defaultChannel.mode),
      onSelect: () => onSelectExit?.({ kind: "default" }),
      moreEntries: null,
    }),
  );

  for (const ch of residentialChannels) {
    const selected = effectiveIsRes && activeRes.id === ch.id;
    const rowRunning = selected && isRunning;
    const lock = rowRunning ? channelLockMeta(t, ch, "residential") : null;
    const badgeText = !rowRunning
      ? null
      : lock
        ? lock.label
        : t("vpn_in_use");
    const badgeTone = !rowRunning
      ? ""
      : lock
        ? lock.tone
        : "is-active";
    const subParts = [];
    if (ch.transit === "direct") subParts.push(t("vpn_direct_exit"));
    else subParts.push(t("vpn_relay_base"));
    if (ch.exit_ip || ch.expected_ip) subParts.push(ch.exit_ip || ch.expected_ip);
    exitList.append(
      makeExitRow({
        selected,
        running: rowRunning,
        badgeText,
        badgeTone,
        titleText: ch.name,
        subText: subParts.join(" · "),
        onSelect: () => onSelectExit?.({ kind: "residential", id: ch.id }),
        moreEntries: menu ? () => menu(ch) : null,
      }),
    );
  }
  const switchBlock = el("section", "block vpn-switch-block", switchHead, exitList);

  // Transit / Relay base infrastructure card
  const isDirectRes = effectiveIsRes && activeRes.transit === "direct";
  const baseHead = el(
    "div",
    "channel-row block-heading",
    el("div", "block-title-row grow", el("strong", "", t("vpn_relay_base"))),
  );
  const baseCard = el("section", "card overview-card vpn-base-card" + (isDirectRes ? " is-dimmed" : ""));
  if (isDirectRes) {
    baseCard.append(el("div", "card-body", el("p", "muted vpn-direct-note", t("vpn_direct_no_relay"))));
  } else {
    const regionReadOnly =
      effectiveIsRes && activeRes.transit && typeof activeRes.transit === "object";
    const selectedRegions = regionReadOnly
      ? activeRes.transit.selected_subscriptions?.regions ?? []
      : defaultChannel.selected_regions ?? [];
    const regionGrid = createRegionChips({
      t,
      regions,
      selected: selectedRegions,
      onRegions: regionReadOnly ? undefined : onRegions,
      grid: true,
    });
    baseCard.append(el("div", "card-body", regionGrid));
  }
  if (subscription) {
    baseCard.append(renderSubscriptionStrip(t, subscription));
  }
  const baseBlock = el("section", "block vpn-base-block", baseHead, baseCard);

  return el("div", "overview-pane vpn-overview", heroCard, switchBlock, baseBlock);
}
