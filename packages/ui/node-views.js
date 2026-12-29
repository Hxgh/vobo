import { el, button } from "./dom.js";
import { createIconButton, icon } from "./icons.js";
import { createSelectControl } from "./settings.js";

export function latencyGradeKey(tier) {
  if (tier == null || !Number.isFinite(tier)) return null;
  if (tier <= 0) return "grade_fast";
  if (tier === 1) return "grade_good";
  if (tier === 2) return "grade_slow";
  return "grade_high";
}

export function formatDwell(t, secs) {
  if (secs == null || !Number.isFinite(secs) || secs <= 0) return t("dwell_stable");
  const total = Math.max(0, Math.round(secs));
  const m = Math.floor(total / 60);
  const s = total % 60;
  return m > 0 ? `${m}m ${String(s).padStart(2, "0")}s` : `${s}s`;
}

export function formatCooldown(secs) {
  if (!secs || secs <= 0) return "";
  const total = Math.round(secs);
  const m = Math.floor(total / 60);
  const s = total % 60;
  return m > 0 ? `${m}m ${s}s` : `${s}s`;
}

export function filterNodes(nodes = [], { filter = "all", query = "" } = {}) {
  const q = query.trim().toLowerCase();
  return nodes.filter((node) => {
    const cd = node.cooldown_remaining_secs ?? 0;
    if (filter === "fast" && !(cd <= 0 && node.latency_ms != null && (node.tier ?? 99) <= 1)) return false;
    if (filter === "cooldown" && !(cd > 0)) return false;
    if (!q) return true;
    return [node.name, node.region_name, node.region, node.protocol]
      .filter(Boolean)
      .some((part) => String(part).toLowerCase().includes(q));
  });
}

function makeLatencyPill(t, latencyMs, tier, cooldownSecs) {
  if (cooldownSecs > 0) {
    const pill = el("span", "latency-split is-bad", el("span", "mono", formatCooldown(cooldownSecs)));
    pill.title = t("cooldown");
    return pill;
  }
  if (latencyMs == null) {
    return el("span", "latency-split muted", el("span", "mono", "—"));
  }
  const gradeKey = latencyGradeKey(tier);
  const warn = tier != null && tier >= 2;
  const pill = el("span", "latency-split" + (warn ? " is-warn" : ""), el("span", "mono", latencyMs + " " + t("ms")));
  if (gradeKey) pill.append(el("span", "latency-grade", t(gradeKey)));
  return pill;
}

function makeStatusDot(t, isSelected, cd) {
  if (cd > 0) {
    const dot = el("span", "state-dot bad");
    dot.title = t("cooldown");
    dot.setAttribute("role", "img");
    dot.setAttribute("aria-label", dot.title);
    return dot;
  }
  if (isSelected) {
    const dot = el("span", "state-dot active");
    dot.title = t("selected");
    dot.setAttribute("role", "img");
    dot.setAttribute("aria-label", dot.title);
    return dot;
  }
  const spacer = el("span", "state-dot slot");
  spacer.setAttribute("aria-hidden", "true");
  return spacer;
}

function makePinButton(t, node, isPinned, cd, onPin) {
  const canPin = Boolean(onPin) && (isPinned || cd <= 0);
  const title = cd > 0 && !isPinned ? t("cooldown") : t(isPinned ? "unpin_node" : "pin_node");
  const btn = createIconButton({
    icon: "pin",
    title,
    size: "sm",
    variant: "ghost",
    active: isPinned,
    className: "pin-btn",
    onClick: canPin ? () => onPin(isPinned ? null : node.id) : undefined,
  });
  btn.setAttribute("aria-pressed", String(isPinned));
  btn.disabled = !canPin;
  return btn;
}

export function createNodesView({
  t,
  status,
  nodes = [],
  filter = "all",
  query = "",
  loading = false,
  onFilter,
  onQuery,
  onPin,
}) {
  const d = status?.default_channel ?? {};
  const pinnedId = d.pinned_node_id ?? nodes.find((n) => n.pinned)?.id ?? null;

  const filterOptions = [
    ["all", t("all_items")],
    ["fast", t("filter_fast")],
    ["cooldown", t("filter_cooldown")],
  ];

  // Wide segmented filter
  const seg = el("div", "segmented controls-wide-only");
  seg.setAttribute("role", "group");
  seg.setAttribute("aria-label", t("status"));
  for (const [id, label] of filterOptions) {
    const b = button("", label, () => onFilter?.(id));
    b.setAttribute("aria-pressed", String(id === filter));
    seg.append(b);
  }

  // Narrow select filter
  const narrowSelect = createSelectControl({
    label: t("status"),
    value: filter,
    cls: "controls-narrow-only controls-filter-select",
    options: filterOptions,
    onChange: (v) => onFilter?.(v),
  });

  // Search box
  const searchInput = el("input", "controls-search-input");
  searchInput.type = "search";
  searchInput.placeholder = t("search");
  searchInput.value = query;
  searchInput.dataset.searchFocus = "nodes";
  searchInput.setAttribute("aria-label", t("search"));
  searchInput.addEventListener("input", () => onQuery?.(searchInput.value));
  const searchWrap = el("div", "search-box", icon("search"), searchInput);

  const controls = el("div", "view-controls", seg, narrowSelect, searchWrap);

  // Borderless inline summary line (no pipe separators colliding with node names)
  const modeIcon = icon(pinnedId ? "lock" : "sliders");
  modeIcon.classList.add("strip-icon");
  const modeBadge = el(
    "span",
    "strip-mode" + (pinnedId ? " is-pinned" : ""),
    modeIcon,
    el("span", "", pinnedId ? t("pinned") : t("auto_select")),
  );
  const currentNodeLabel = el("span", "truncate strip-node", d.current_node || "—");
  if (d.current_node) currentNodeLabel.title = d.current_node;
  const mainGroup = el("div", "selection-strip-main", modeBadge, currentNodeLabel);

  const dwellIcon = icon("clock");
  dwellIcon.classList.add("strip-icon");
  const dwellNode = el("span", "strip-dwell muted mono", dwellIcon, el("span", "dwell-remaining", formatDwell(t, d.dwell_remaining_secs)));
  const metaGroup = el("div", "selection-strip-meta", dwellNode);
  if (pinnedId) {
    metaGroup.append(button("text-action strip-action", t("resume_auto"), () => onPin?.(null)));
  }
  const summary = el("div", "selection-strip", mainGroup, metaGroup);

  const filtered = filterNodes(nodes, { filter, query });
  const listWrap = el("div", "data-table-wrap");

  if (loading && !nodes.length) {
    listWrap.append(el("div", "empty-state muted", t("loading")));
  } else if (!filtered.length) {
    listWrap.append(el("div", "empty-state muted", t("no_nodes")));
  } else {
    // Crisp 6-col table: leading state dot + right-aligned metrics + icon-only pin toggle
    const table = el("table", "data-table nodes-table controls-wide-only");
    const colgroup = el(
      "colgroup",
      "",
      el("col", "col-node-name"),
      el("col", "col-node-region"),
      el("col", "col-node-proto"),
      el("col", "col-node-mult"),
      el("col", "col-node-lat"),
      el("col", "col-node-act"),
    );
    const thead = el(
      "thead",
      "",
      el(
        "tr",
        "",
        el("th", "", t("node_name")),
        el("th", "", t("region")),
        el("th", "", t("protocol")),
        el("th", "col-right", t("multiplier")),
        el("th", "col-right", t("latency")),
        el("th", "col-right"),
      ),
    );
    const tbody = el("tbody");
    const narrowList = el("div", "narrow-list controls-narrow-only");

    for (const node of filtered) {
      const cd = node.cooldown_remaining_secs ?? 0;
      const isPinned = Boolean(node.pinned) || node.id === pinnedId;
      const isSelected = Boolean(node.selected);
      const mult = node.multiplier != null ? `${Number(node.multiplier).toFixed(1)}×` : "—";
      const proto = node.protocol ? String(node.protocol).toUpperCase() : "—";
      const region = node.region_name || node.region || "—";

      const nameCell = el(
        "div",
        "node-name-cell",
        makeStatusDot(t, isSelected, cd),
        Object.assign(el("span", "node-title truncate", node.name), { title: node.name }),
      );
      const tr = el(
        "tr",
        isSelected ? "is-selected" : "",
        el("td", "", nameCell),
        el("td", "truncate muted", region),
        el("td", "mono muted truncate", Object.assign(el("span", "truncate", proto), { title: proto })),
        el("td", "mono muted col-right", mult),
        el("td", "col-right", makeLatencyPill(t, node.latency_ms, node.tier, cd)),
        el("td", "col-right", makePinButton(t, node, isPinned, cd, onPin)),
      );
      tbody.append(tr);

      // Narrow 2-line card row (zero horizontal scroll or button crowding)
      const line1 = el(
        "div",
        "narrow-row-top",
        makeStatusDot(t, isSelected, cd),
        Object.assign(el("span", "node-title truncate grow", node.name), { title: node.name }),
        makePinButton(t, node, isPinned, cd, onPin),
      );
      const line2 = el(
        "div",
        "narrow-row-meta muted",
        el("span", "", region),
        el("span", "meta-sep"),
        el("span", "mono", proto),
        el("span", "meta-sep"),
        el("span", "mono", mult),
        el("span", "narrow-row-end", makeLatencyPill(t, node.latency_ms, node.tier, cd)),
      );
      narrowList.append(el("article", "narrow-row" + (isSelected ? " is-selected" : ""), line1, line2));
    }

    table.append(colgroup, thead, tbody);
    listWrap.append(table, narrowList);
  }

  return el("div", "tab-pane", controls, summary, listWrap);
}
