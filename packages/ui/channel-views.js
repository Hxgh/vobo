import { el, button } from "./dom.js";
import { createIconButton } from "./icons.js";
import { createSwitchControl, createSelectControl } from "./settings.js";
import { openPopoverMenu } from "./popover.js";

// Controlled views: callbacks request changes; only host snapshots confirm them.
function status(t, channel) {
  const state = channel.locked ? "fail_closed" : channel.state ?? (channel.running ? "active" : "idle");
  const dot = el("span", "state-dot " + (channel.locked ? "bad" : state));
  dot.title = t(state);
  dot.setAttribute("role", "img");
  dot.setAttribute("aria-label", dot.title);
  return dot;
}

function portButton(t, port, onCopy) {
  const node = button("port mono", ":" + port, async () => {
    try {
      if (onCopy) await onCopy(String(port));
      else await navigator.clipboard.writeText(String(port));
      node.title = t("copied");
    } catch {
      node.title = t("copy_failed");
    }
    node.setAttribute("aria-label", node.title);
  });
  node.title = t("copy_port");
  node.setAttribute("aria-label", node.title + " " + port);
  return node;
}

function toggle(channel, label, onToggle) {
  return createSwitchControl({
    label, checked: channel.enabled, disabled: !onToggle || channel.pending,
    onToggle: next => onToggle(channel.id, next),
  });
}

function choice(cls, label, pressed, action) {
  const node = button(cls, label, action);
  node.setAttribute("aria-pressed", String(pressed));
  return node;
}

// Core RegionCount[]; an empty selection means all regions.
export function createRegionChips({ t, regions = [], selected = [], onRegions }) {
  const chips = el("div", "region-chips");
  chips.setAttribute("role", "group");
  chips.setAttribute("aria-label", t("regions"));
  chips.append(choice("region-chip", t("unlimited"), !selected.length, onRegions && (() => onRegions([]))));
  for (const { code: id, name: label, count } of regions) {
    const active = selected.includes(id);
    chips.append(choice("region-chip", label + " " + count, active, onRegions && (() =>
      onRegions(active ? selected.filter(v => v !== id) : [...selected, id]))));
  }
  return chips;
}

export function createDefaultChannelCard(opts) {
  const { t, channel, onMode, onToggle, onCopy } = opts;
  const title = t("default_channel");
  const head = el("div", "channel-row", status(t, channel), el("strong", "grow truncate", title),
    portButton(t, channel.port, onCopy), toggle(channel, title, onToggle));
  const modes = el("div", "segmented");
  modes.setAttribute("role", "group");
  modes.setAttribute("aria-label", t("mode"));
  for (const mode of ["smart", "global", "direct"]) {
    modes.append(choice("", t(mode), mode === channel.mode, onMode && (() => onMode(mode))));
  }
  const exit = [channel.region_name, channel.current_node, channel.exit_ip, channel.latency_ms == null ? null : channel.latency_ms + ' ' + t('ms'), channel.tier == null ? null : 'T' + (channel.tier + 1)].filter(Boolean).join(" · ");
  const summary = el("div", "truncate muted", !channel.enabled ? t("idle") : channel.mode === "direct" ? t("direct") : channel.locked ? t("fail_closed") : exit || t("connecting"));
  summary.title = summary.textContent;
  return el("section", "card", head, summary, modes, createRegionChips({ selected: channel.selected_regions, ...opts }));
}

export function createFlowStrip(t, steps, blocked) {
  const strip = el("div", "flow-strip");
  for (const [index, step] of steps.entries()) {
    if (index) strip.append("→");
    strip.append(el("span", step.failed ? "is-bad" : "", step.label + (step.failed ? " ×" : "")));
  }
  if (blocked) {
    const badge = el("strong", "fail-closed", t("fail_closed"));
    badge.title = t("blocked_hint");
    strip.append(badge);
  }
  return strip;
}

export function createResidentialList({ t, channels, onToggle, onCopy, menu }) {
  const list = el("section", "list-card");
  list.setAttribute("aria-label", t("residential"));
  if (!channels.length) list.append(el("div", "channel muted", t("no_channels")));
  for (const ch of channels) {
    const steps = ch.steps ?? [
      { label: ch.current_node || t("relay") },
      { label: ch.exit_ip || t("destination") },
    ];
    const forced = ch.locked || ch.state === "bad" || steps.some(s => s.failed);
    const strip = createFlowStrip(t, steps, ch.locked);
    strip.hidden = !forced && !ch.expanded;
    const name = button("truncate grow", ch.name, () => {
      strip.hidden = !strip.hidden;
      name.setAttribute("aria-expanded", String(!strip.hidden));
    });
    name.setAttribute("aria-expanded", String(!strip.hidden));
    name.title = ch.name + " · " + t("route");
    if (forced) name.disabled = true;
    const ip = el("span", "mono truncate", ch.exit_ip || "—");
    ip.title = t("observed_ip") + ": " + ip.textContent;
    const latency = ch.latency_ms == null ? "—" : ch.latency_ms + " " + t("ms");
    const row = el("div", "channel-row", status(t, ch), name, portButton(t, ch.port, onCopy),
      ip, el("span", "mono muted", latency), toggle(ch, ch.name, onToggle));
    if (menu) {
      const more = createIconButton({ icon: "more", title: t("more"), size: "sm",
        onClick: () => openPopoverMenu(more, menu(ch)) });
      more.setAttribute("aria-haspopup", "menu");
      row.append(more);
    }
    list.append(el("article", "channel", row, strip));
  }
  return list;
}

export function createSubscriptionBar({ t, sources, primary, onPrimary, onRefresh }) {
  const source = sources.find(s => s.id === primary);
  const select = createSelectControl({
    label: t("primary"), value: primary, cls: "grow", disabled: !onPrimary || !sources.length,
    options: [...(!source ? [["", t("primary")]] : []), ...sources.map(s => [s.id, s.name])],
    onChange: onPrimary,
  });
  const refresh = createIconButton({ icon: "refresh", title: t("refresh"), spinning: source?.refreshing,
    onClick: () => onRefresh(primary) });
  refresh.disabled = !source || !onRefresh || source.refreshing;
  const health = el("span", "mono", source ? (source.healthy ?? "—") + "/" + source.node_count : "—");
  health.title = t("healthy");
  const card = el("section", "card", el("div", "channel-row", select, health, refresh));
  const quota = source?.userinfo;
  if (quota?.total > 0) {
    const percent = Math.max(0, Math.min(100, 100 * (quota.upload + quota.download) / quota.total));
    const fill = el("span");
    fill.style.width = percent + "%";
    const meter = el("div", "quota", fill);
    meter.setAttribute("role", "progressbar");
    meter.setAttribute("aria-label", t("quota"));
    meter.setAttribute("aria-valuenow", String(Math.round(percent)));
    meter.title = t("quota") + " " + Math.round(percent) + "%";
    card.append(meter);
  }
  return card;
}
