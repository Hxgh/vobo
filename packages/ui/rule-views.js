import { el, button } from "./dom.js";
import { field, select, modal, toggle, confirmAction, uid } from "./forms.js";
import { createIconButton, icon } from "./icons.js";
import { createSwitchControl, createSelectControl } from "./settings.js";
import { openPopoverMenu } from "./popover.js";

export const BUILTIN_RULE_SETS = [
  { name: "geosite-private", labelKey: "builtin_rs_private_domain", action: "direct" },
  { name: "geoip-private", labelKey: "builtin_rs_private_ip", action: "direct" },
  { name: "geosite-cn", labelKey: "builtin_rs_cn_domain", action: "direct" },
  { name: "geosite-geolocation-!cn", labelKey: "builtin_rs_non_cn_domain", action: "default_proxy" },
  { name: "geoip-cn", labelKey: "builtin_rs_cn_ip", action: "direct" },
];

export function formatRelativeTime(t, unixSecs, nowSecs = Math.floor(Date.now() / 1000)) {
  if (!unixSecs || !Number.isFinite(unixSecs)) return t("rules_updated_builtin");
  const diff = Math.max(0, Math.floor(nowSecs - unixSecs));
  if (diff < 60) return t("just_now");
  if (diff < 3600) return `${Math.floor(diff / 60)} ${t("mins_ago")}`;
  if (diff < 86400) return `${Math.floor(diff / 3600)} ${t("hours_ago")}`;
  return `${Math.floor(diff / 86400)} ${t("days_ago")}`;
}

export function ruleTargetKind(target) {
  if (target === "direct") return "direct";
  if (target === "default_proxy") return "proxy";
  if (target === "reject") return "reject";
  if (target && typeof target === "object" && "residential" in target) return "residential";
  return "direct";
}

export function ruleTargetLabel(t, target, channels = []) {
  if (target === "direct") return t("direct");
  if (target === "default_proxy") return t("proxy");
  if (target === "reject") return t("reject");
  if (target && typeof target === "object" && "residential" in target) {
    const ch = channels.find((c) => c.id === target.residential);
    return ch ? ch.name : t("missing_channel");
  }
  return t("direct");
}

function matchTypeLabel(t, matchType) {
  return (
    {
      domain_suffix: t("suffix"),
      domain: t("domain"),
      domain_keyword: t("keyword"),
      ip_cidr: t("cidr"),
    }[matchType] ?? matchType
  );
}

export function filterRules(rules = [], { action = "all", query = "", channels = [] } = {}) {
  const q = query.trim().toLowerCase();
  return rules.filter((rule) => {
    const kind = ruleTargetKind(rule.target);
    if (action !== "all" && kind !== action) return false;
    if (!q) return true;
    const targetName =
      kind === "residential"
        ? channels.find((c) => c.id === rule.target?.residential)?.name ?? ""
        : "";
    return [rule.pattern, rule.remark, rule.match_type, targetName]
      .filter(Boolean)
      .some((part) => String(part).toLowerCase().includes(q));
  });
}

export function openRuleEditor({ t, config, rule = null, singleVpn = false, onSave }) {
  const existing = rule ?? {
    id: uid(),
    enabled: true,
    match_type: "domain_suffix",
    pattern: "",
    target: "default_proxy",
    remark: "",
  };
  let kindSelect;
  let targetSelect;
  let patternInput;
  let remarkInput;
  let enabledFn;
  const m = modal(t, rule ? "edit_rule_title" : "add_rule_title", async () => {
    const pattern = patternInput.value.trim();
    if (!pattern) throw Error(t("invalid"));
    await onSave({
      ...existing,
      match_type: kindSelect.value,
      pattern,
      target: JSON.parse(targetSelect.value),
      remark: remarkInput.value.trim(),
      enabled: enabledFn(),
    });
  });
  const sec = el("div", "editor-section");
  const pair = el("div", "pair");
  kindSelect = select(pair, t("rule_type"), existing.match_type, [
    ["domain_suffix", t("suffix")],
    ["domain", t("domain")],
    ["domain_keyword", t("keyword")],
    ["ip_cidr", t("cidr")],
  ]);
  const existingResId =
    existing.target && typeof existing.target === "object" && "residential" in existing.target
      ? existing.target.residential
      : null;
  const targets = [
    ["default_proxy", t("proxy")],
    ["direct", t("direct")],
    ["reject", t("reject")],
    ...(!singleVpn
      ? config.residential_channels.map((ch) => [{ residential: ch.id }, ch.name])
      : existingResId
        ? [
            [
              { residential: existingResId },
              config.residential_channels.find((ch) => ch.id === existingResId)?.name ?? t("missing_channel"),
            ],
          ]
        : []),
  ];
  targetSelect = select(
    pair,
    t("action"),
    JSON.stringify(existing.target),
    targets.map(([id, label]) => [JSON.stringify(id), label]),
  );
  sec.append(pair);
  patternInput = field(sec, t("target"), existing.pattern);
  patternInput.placeholder = "example.com";
  remarkInput = field(sec, t("remark"), existing.remark ?? "", "text", false);
  enabledFn = toggle(sec, t("enable"), existing.enabled ?? true);
  m.body.append(sec);
  m.show();
}

export function createRulesView({
  t,
  config,
  status,
  singleVpn = false,
  rulesPaused = false,
  filter = "all",
  query = "",
  foldOpen = false,
  updatingRules = false,
  onFilter,
  onQuery,
  onFoldToggle,
  onUpdateRules,
  onFallbackPolicy,
  onAddRule,
  onEditRule,
  onToggleRule,
  onDeleteRule,
}) {
  const channels = config?.residential_channels ?? [];
  const allRules = config?.rules ?? [];

  // Compact collapsible built-in 5-MRS panel (collapsed by default!)
  const updateBtn = button("button sm builtin-update-btn", "", (e) => {
    e.preventDefault();
    e.stopPropagation();
    onUpdateRules?.();
  });
  if (updatingRules) updateBtn.classList.add("spinning");
  updateBtn.disabled = updatingRules || !onUpdateRules;
  updateBtn.append(icon("refresh"), el("span", "", updatingRules ? t("rules_updating") : t("rules_builtin_update")));

  const ageWrap = el(
    "span",
    "builtin-age-wrap muted",
    icon("clock"),
    el("span", "mono builtin-age", formatRelativeTime(t, status?.rules_updated_at)),
  );
  const directCount = BUILTIN_RULE_SETS.filter((rs) => rs.action === "direct").length;
  const proxyCount = BUILTIN_RULE_SETS.length - directCount;
  const previewPills = el("div", "builtin-preview-pills");
  previewPills.setAttribute("aria-hidden", "true");
  for (const rs of BUILTIN_RULE_SETS) {
    const pill = el(
      "span",
      "builtin-preview-pill",
      el("span", "truncate", t(rs.labelKey)),
      el("span", "builtin-preview-act muted", ruleTargetLabel(t, rs.action, channels)),
    );
    previewPills.append(pill);
  }
  const previewCounts = el(
    "div",
    "builtin-preview-counts muted",
    el("span", "", `${t("direct")} ${directCount}`),
    el("span", "meta-sep"),
    el("span", "", `${t("proxy")} ${proxyCount}`),
  );
  const previewWrap = el("div", "builtin-inline-preview", previewPills, previewCounts);
  const summaryRow = el(
    "summary",
    "builtin-summary",
    el(
      "div",
      "builtin-summary-left",
      el("span", "builtin-title", t("rules_builtin_title")),
      el("span", "mono muted builtin-count", String(BUILTIN_RULE_SETS.length)),
      ageWrap,
    ),
    previewWrap,
    updateBtn,
  );
  const grid = el("div", "builtin-rules-grid");
  for (const rs of BUILTIN_RULE_SETS) {
    const cell = el(
      "div",
      "builtin-rule-cell",
      el("span", "builtin-rule-name truncate", t(rs.labelKey)),
      el("span", "target-pill", ruleTargetLabel(t, rs.action, channels)),
    );
    cell.title = rs.name;
    grid.append(cell);
  }
  const sourceDesc = el("span", "builtin-source-desc", t("rules_source_desc"));
  sourceDesc.title = "MetaCubeX/meta-rules-dat";
  const foldBody = el(
    "div",
    "fold-body",
    grid,
    el("div", "builtin-source muted", el("span", "", t("rules_source_label")), sourceDesc),
  );
  const builtinFold = el("details", "fold-section builtin-rules-fold", summaryRow, foldBody);
  builtinFold.open = Boolean(foldOpen);
  if (onFoldToggle) builtinFold.addEventListener("toggle", () => onFoldToggle(builtinFold.open));

  const fallbackPolicy =
    config?.default_channel?.fallback_policy === "direct" ? "direct" : "default_proxy";
  const fallbackSeg = el("div", "segmented fallback-seg");
  fallbackSeg.setAttribute("role", "group");
  fallbackSeg.setAttribute("aria-label", t("fallback_policy"));
  for (const [id, labelKey] of [
    ["default_proxy", "fallback_proxy"],
    ["direct", "fallback_direct"],
  ]) {
    const b = button(
      "",
      t(labelKey),
      !rulesPaused &&
        onFallbackPolicy &&
        (() => {
          if (id !== fallbackPolicy) onFallbackPolicy(id);
        }),
    );
    b.setAttribute("aria-pressed", String(id === fallbackPolicy));
    fallbackSeg.append(b);
  }
  const fallbackBar = el(
    "div",
    "fallback-bar",
    el(
      "div",
      "fallback-bar-main",
      el("span", "fallback-bar-title", t("fallback_policy")),
      el(
        "span",
        "fallback-bar-hint muted",
        t(fallbackPolicy === "direct" ? "builtin_direct_hint" : "builtin_smart_hint"),
      ),
    ),
    fallbackSeg,
  );

  // Controls bar (single compact row on narrow <640px)
  const hasResRules = allRules.some((r) => ruleTargetKind(r.target) === "residential");
  const filterOptions = [
    ["all", t("all_items")],
    ...(!singleVpn || hasResRules ? [["residential", t("filter_residential")]] : []),
    ["proxy", t("filter_proxy")],
    ["direct", t("filter_direct")],
    ["reject", t("filter_reject")],
  ];
  const seg = el("div", "segmented controls-wide-only");
  seg.setAttribute("role", "group");
  seg.setAttribute("aria-label", t("action"));
  for (const [id, label] of filterOptions) {
    const b = button("", label, () => onFilter?.(id));
    b.setAttribute("aria-pressed", String(id === filter));
    seg.append(b);
  }
  const narrowSelect = createSelectControl({
    label: t("action"),
    value: filter,
    cls: "controls-narrow-only controls-filter-select",
    options: filterOptions,
    onChange: (v) => onFilter?.(v),
  });

  const searchInput = el("input", "controls-search-input");
  searchInput.type = "search";
  searchInput.placeholder = t("search");
  searchInput.value = query;
  searchInput.dataset.searchFocus = "rules";
  searchInput.setAttribute("aria-label", t("search"));
  searchInput.addEventListener("input", () => onQuery?.(searchInput.value));
  const searchWrap = el("div", "search-box", icon("search"), searchInput);

  const addWide = button("button sm primary controls-wide-only", "", () => onAddRule?.());
  addWide.append(icon("plus"), el("span", "", t("add_rule")));
  const addNarrow = createIconButton({
    icon: "plus",
    title: t("add_rule"),
    variant: "solid",
    size: "sm",
    className: "controls-narrow-only primary-icon-btn",
    onClick: () => onAddRule?.(),
  });

  const controls = el("div", "view-controls", seg, narrowSelect, searchWrap, addWide, addNarrow);

  const filtered = filterRules(allRules, { action: filter, query, channels });
  const listWrap = el("div", "data-table-wrap");

  if (!filtered.length) {
    listWrap.append(el("div", "empty-state muted", el("span", "", t("no_rules"))));
  } else {
    const table = el("table", "data-table rules-table controls-wide-only");
    const colgroup = el(
      "colgroup",
      "",
      el("col", "col-rule-type"),
      el("col", "col-rule-pattern"),
      el("col", "col-rule-target"),
      el("col", "col-rule-remark"),
      el("col", "col-rule-sw"),
      el("col", "col-rule-act"),
    );
    const thead = el(
      "thead",
      "",
      el(
        "tr",
        "",
        el("th", "", t("rule_type")),
        el("th", "", t("target")),
        el("th", "", t("action")),
        el("th", "", t("remark")),
        el("th", "col-center", t("enable")),
        el("th", "col-right"),
      ),
    );
    const tbody = el("tbody");
    const narrowList = el("div", "narrow-list controls-narrow-only");

    for (const rule of filtered) {
      const kind = ruleTargetKind(rule.target);
      const tLabel = ruleTargetLabel(t, rule.target, channels);
      const pillCls = "target-pill" + (kind === "reject" ? " is-bad" : kind === "residential" ? " is-accent" : "");
      const mLabel = matchTypeLabel(t, rule.match_type);

      const menuEntries = () => [
        { icon: "edit", label: t("edit"), onSelect: () => onEditRule?.(rule) },
        { sep: true },
        {
          icon: "trash",
          label: t("delete"),
          danger: true,
          onSelect: () => confirmAction(t, rule.pattern || t("rules"), () => onDeleteRule?.(rule.id)),
        },
      ];

      const swWide = createSwitchControl({
        label: rule.pattern || t("enable"),
        checked: Boolean(rule.enabled),
        onToggle: (next) => onToggleRule?.(rule.id, next),
      });
      const moreWide = createIconButton({
        icon: "more",
        title: t("more"),
        size: "sm",
        variant: "ghost",
        onClick: () => openPopoverMenu(moreWide, menuEntries()),
      });
      moreWide.setAttribute("aria-haspopup", "menu");

      tbody.append(
        el(
          "tr",
          rule.enabled ? "" : "is-muted-row",
          el("td", "", el("span", "kit-like-badge", mLabel)),
          el("td", "mono truncate", Object.assign(el("span", "truncate", rule.pattern), { title: rule.pattern })),
          el("td", "", el("span", pillCls, tLabel)),
          el("td", "muted truncate", Object.assign(el("span", "truncate", rule.remark || "—"), { title: rule.remark || "" })),
          el("td", "col-center", swWide),
          el("td", "col-right", moreWide),
        ),
      );

      // Narrow 2-line card row
      const swNarrow = createSwitchControl({
        label: rule.pattern || t("enable"),
        checked: Boolean(rule.enabled),
        onToggle: (next) => onToggleRule?.(rule.id, next),
      });
      const moreNarrow = createIconButton({
        icon: "more",
        title: t("more"),
        size: "sm",
        variant: "ghost",
        onClick: () => openPopoverMenu(moreNarrow, menuEntries()),
      });
      moreNarrow.setAttribute("aria-haspopup", "menu");
      narrowList.append(
        el(
          "article",
          "narrow-row" + (rule.enabled ? "" : " is-muted-row"),
          el(
            "div",
            "narrow-row-top",
            el("span", "kit-like-badge", mLabel),
            Object.assign(el("span", "mono truncate grow rule-pattern", rule.pattern), { title: rule.pattern }),
            swNarrow,
            moreNarrow,
          ),
          el(
            "div",
            "narrow-row-meta muted",
            el("span", pillCls, tLabel),
            ...(rule.remark ? [el("span", "truncate", rule.remark)] : []),
          ),
        ),
      );
    }

    table.append(colgroup, thead, tbody);
    listWrap.append(table, narrowList);
  }

  const nodes = [];
  if (rulesPaused) {
    nodes.push(el("div", "settings-note vpn-paused-banner", icon("shield"), el("span", "", t("vpn_rules_paused"))));
  }
  nodes.push(builtinFold, fallbackBar, controls, listWrap);
  return el("div", "tab-pane", ...nodes);
}
