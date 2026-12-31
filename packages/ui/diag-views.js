import { el, button } from "./dom.js";
import { createIconButton, icon } from "./icons.js";
import { openPopoverMenu } from "./popover.js";

const BUILTIN_RULE_LABELS = {
  "geosite-private": "builtin_rs_private_domain",
  "geoip-private": "builtin_rs_private_ip",
  "geosite-cn": "builtin_rs_cn_domain",
  "geosite-geolocation-!cn": "builtin_rs_non_cn_domain",
  "geoip-cn": "builtin_rs_cn_ip",
};

export function formatFlowRule(t, flow) {
  const rule = String(flow?.rule || "").trim();
  const payload = String(flow?.rule_payload ?? flow?.rulePayload ?? "").trim();
  if (!rule) return "—";
  if (rule === "RuleSet") {
    const key = BUILTIN_RULE_LABELS[payload];
    return key ? t(key) : payload || rule;
  }
  if (rule === "Match") return t("rule_match_fallback");
  if (["DomainSuffix", "Domain", "DomainKeyword", "IPCIDR", "IPCIDR6"].includes(rule)) {
    return payload ? `${t("rule_custom_match")} · ${payload}` : t("rule_custom_match");
  }
  return payload ? `${rule} · ${payload}` : rule;
}

export function buildQuickRuleSpec(flow) {
  const host = String(flow?.metadata?.host || "")
    .trim()
    .replace(/\.$/, "")
    .toLowerCase();
  if (host && !host.includes(":") && !/^\d+(?:\.\d+){3}$/.test(host)) {
    return { match_type: "domain_suffix", pattern: host };
  }
  const ip = String(flow?.metadata?.destinationIP || "").trim();
  if (ip) {
    return {
      match_type: "ip_cidr",
      pattern: ip.includes("/") ? ip : ip + (ip.includes(":") ? "/128" : "/32"),
    };
  }
  return null;
}

export const DIAG_LAYERS = ["network", "dns", "subscription", "transit", "residential", "ip_drift", "engine"];
const PROBE_TARGETS = [
  ["google", "probe_google"],
  ["github", "probe_github"],
  ["domestic", "probe_domestic"],
  ["exit_ip", "probe_exit_ip"],
];

export function bytes(value) {
  if (!Number.isFinite(value) || value < 0) return "—";
  const units = ["B", "KiB", "MiB", "GiB", "TiB"];
  let i = 0;
  while (value >= 1024 && i < units.length - 1) {
    value /= 1024;
    i++;
  }
  return value.toFixed(i ? 1 : 0) + " " + units[i];
}

export function createDiagnosticLayers({
  t,
  diagnostic = null,
  failedLayers = [],
  state = "running",
  hasResidential = true,
}) {
  const stopped = state === "stopped";
  const failed = new Set(stopped ? [] : failedLayers.filter(Boolean));
  if (!stopped && diagnostic?.layer) failed.add(diagnostic.layer);
  const strip = el("div", "diag-layers-strip");
  strip.setAttribute("role", "list");
  strip.setAttribute("aria-label", t("timeline"));

  let primaryIdx = 0;
  for (let i = 0; i < DIAG_LAYERS.length; i++) {
    const key = DIAG_LAYERS[i];
    const isBad = failed.has(key);
    const isNa = !isBad && !hasResidential && (key === "residential" || key === "ip_drift");
    const isIdle = !isBad && stopped;
    if (isBad && !primaryIdx) primaryIdx = i + 1;
    const cls =
      "diag-layer-cell" +
      (isBad ? " is-bad" : isIdle ? " is-idle" : isNa ? " is-na" : "");
    const badge = isBad
      ? icon("xCircle")
      : isIdle || isNa
        ? el("span", "diag-layer-dash mono", "—")
        : icon("check");
    const cell = el(
      "div",
      cls,
      el("div", "diag-layer-head", el("span", "diag-layer-num mono", String(i + 1).padStart(2, "0")), badge),
      el("span", "diag-layer-name truncate", t("diag_layer_" + (i + 1))),
    );
    cell.setAttribute("role", "listitem");
    cell.title = `${String(i + 1).padStart(2, "0")} ${t("diag_layer_" + (i + 1))}`;
    strip.append(cell);
  }

  const box = el(
    "div",
    primaryIdx > 0
      ? "diag-layers-box"
      : stopped
        ? "diag-layers-box is-idle"
        : "diag-layers-box is-healthy",
    strip,
  );
  if (primaryIdx > 0) {
    const detail = diagnostic?.action || t("fix_" + primaryIdx);
    box.append(
      el(
        "div",
        "diag-layer-summary is-bad",
        icon("xCircle"),
        el("span", "", `${t("diag_" + primaryIdx)} · ${detail}`),
      ),
    );
  }
  return box;
}

function probeErrorLabel(t, code) {
  if (!code) return t("bad");
  const key = "probe_err_" + code;
  const translated = t(key);
  return translated !== key ? translated : code;
}

export function createConnectivityStrip({ t, results = null, busy = false, onRun }) {
  const byId = new Map((results ?? []).map((r) => [r.id, r]));
  const pills = el("div", "diag-probe-pills");
  for (const [id, labelKey] of PROBE_TARGETS) {
    const item = byId.get(id);
    let valText = "—";
    let tone = "";
    let tip = t(labelKey);
    if (busy && !item) {
      valText = "…";
    } else if (item) {
      if (item.ok) {
        tone = " is-ok";
        valText =
          id === "exit_ip" && item.detail
            ? item.detail
            : item.latency_ms != null
              ? `${item.latency_ms}ms`
              : "OK";
        tip = [
          t(labelKey),
          item.detail,
          item.status_code ? `HTTP ${item.status_code}` : "",
          item.latency_ms != null ? `${item.latency_ms}ms` : "",
        ]
          .filter(Boolean)
          .join(" · ");
      } else {
        tone = " is-bad";
        valText = probeErrorLabel(t, item.error);
        tip = [t(labelKey), valText, item.status_code ? `HTTP ${item.status_code}` : ""]
          .filter(Boolean)
          .join(" · ");
      }
    }
    const pill = el(
      "div",
      "diag-probe-pill" + tone,
      el("span", "diag-probe-label", t(labelKey)),
      el("span", "diag-probe-val mono truncate", valText),
    );
    pill.title = tip;
    pills.append(pill);
  }
  const runBtn = button("button sm diag-probe-btn", "", () => onRun?.());
  runBtn.disabled = busy || !onRun;
  if (busy) runBtn.classList.add("spinning");
  runBtn.append(icon("refresh"), el("span", "", busy ? t("probe_running") : t("probe_run")));
  return el("div", "diag-probe-bar", pills, runBtn);
}

// TrafficSnapshot rates are bytes/s, timestamps are seconds. Prefer exact host counters.
export function createTrafficChart({ t, capacity = 60 }) {
  const ns = "http://www.w3.org/2000/svg";
  const make = (tag, attrs = {}) => {
    const node = document.createElementNS(ns, tag);
    for (const [k, v] of Object.entries(attrs)) node.setAttribute(k, String(v));
    return node;
  };
  const chart = make("svg", {
    viewBox: "0 0 600 140",
    preserveAspectRatio: "none",
    class: "traffic-chart",
    role: "img",
    "aria-label": t("traffic"),
  });
  for (const y of [16, 72, 128]) {
    chart.append(make("line", { class: "grid", x1: 0, x2: 600, y1: y, y2: y }));
  }
  const area = make("polygon", { class: "area" });
  chart.append(area);
  const history = [];
  const legend = el("div", "traffic-legend");
  const root = el("section", "card traffic-card", chart, legend);
  const size = Math.max(2, Math.floor(capacity));
  const series = ["download", "upload"].map((key, i) => {
    const line = make("polyline", { class: key });
    chart.append(line);
    const stats = el("div", "traffic-stats");
    legend.append(stats);
    return { key, line, stats, arrow: i ? "↑" : "↓", estimate: 0 };
  });
  let previousTime;
  function updateBatch(samples) {
    if (!samples.length) return;
    // Integrate every interval, but only paint the final visible window.
    for (const sample of samples) {
      const elapsed = Math.max(0, sample.timestamp - previousTime) || 0;
      previousTime = sample.timestamp;
      const rates = { upload: sample.up, download: sample.down };
      history.push(rates);
      if (history.length > size) history.shift();
      for (const entry of series) {
        entry.exact = sample[entry.key + "_total"] ?? sample[entry.key + "Total"];
        entry.estimate = entry.exact ?? entry.estimate + rates[entry.key] * elapsed;
      }
    }
    const max = Math.max(1, ...history.flatMap((s) => [s.upload, s.download]));
    for (const entry of series) {
      const { key, line, stats, arrow, exact } = entry;
      const rates = history.map((s) => s[key]);
      const pts = rates.map((rate, i) => {
        const x = (600 * (size - history.length + i)) / (size - 1);
        return [x, 128 - (112 * rate) / max];
      });
      const points = pts.map(([x, y]) => x + "," + y).join(" ");
      line.setAttribute("points", points);
      if (key === "download" && pts.length) {
        const firstX = pts[0][0];
        const lastX = pts.at(-1)[0];
        area.setAttribute("points", `${firstX},128 ${points} ${lastX},128`);
      }
      stats.replaceChildren(
        el("span", "legend-swatch " + key),
        el("strong", "", arrow + " " + t(key) + " " + bytes(rates.at(-1)) + "/s"),
        el("span", "muted", t("peak") + " " + bytes(Math.max(...rates)) + "/s"),
        el("span", "muted", t("total") + (exact == null ? " ≈ " : " ") + bytes(entry.estimate)),
      );
    }
  }
  return { el: root, update: (sample) => updateBatch([sample]), updateBatch };
}

export function createConnectionTable({ t, connections = [], onDisconnect, onQuickRule }) {
  if (!connections.length) {
    return el("div", "flow-list", t("no_connections"));
  }
  const table = el("table", "flow-table diag-wide-only");
  table.setAttribute("aria-label", t("connections"));
  const colgroup = el(
    "colgroup",
    "",
    el("col", "col-flow-target"),
    el("col", "col-flow-rule"),
    el("col", "col-flow-channel"),
    el("col", "col-flow-dl"),
    el("col", "col-flow-ul"),
    el("col", onQuickRule ? "col-flow-act-multi" : "col-flow-act"),
  );
  const header = el(
    "tr",
    "",
    el("th", "", t("target")),
    el("th", "", t("matched_rule")),
    el("th", "", t("channel")),
    el("th", "col-right", t("download")),
    el("th", "col-right", t("upload")),
    el("th", "col-right"),
  );
  const body = el("tbody");
  const narrowList = el("div", "narrow-list diag-narrow-only");

  const formatChainToken = (raw) => {
    const token = String(raw || "");
    if (token === "default") return t("default_channel");
    if (token === "DIRECT") return t("direct");
    if (token === "REJECT") return t("reject");
    if (/^n[0-9a-f]{40,}$/i.test(token)) return "…" + token.slice(-6);
    return token;
  };

  const makeRuleButton = (flow, spec) => {
    const btn = createIconButton({
      icon: "plus",
      title: t("quick_rule"),
      label: `${t("quick_rule")} ${spec.pattern}`,
      size: "sm",
      variant: "ghost",
      onClick: () => {
        openPopoverMenu(btn, [
          {
            icon: "arrowRight",
            label: t("quick_rule_direct"),
            onSelect: () => onQuickRule({ ...spec, target: "direct" }, flow.id),
          },
          {
            icon: "globe",
            label: t("quick_rule_proxy"),
            onSelect: () => onQuickRule({ ...spec, target: "default_proxy" }, flow.id),
          },
          { sep: true },
          {
            icon: "shield",
            label: t("quick_rule_reject"),
            danger: true,
            onSelect: () => onQuickRule({ ...spec, target: "reject" }, flow.id),
          },
        ]);
      },
    });
    btn.setAttribute("aria-haspopup", "menu");
    btn.setAttribute("aria-expanded", "false");
    return btn;
  };

  for (const flow of connections) {
    const target = flow.target || flow.metadata?.host || flow.metadata?.destinationIP || "—";
    const ruleLabel = formatFlowRule(t, flow);
    const rawRule = [flow.rule, flow.rule_payload ?? flow.rulePayload].filter(Boolean).join(" · ");
    const channel =
      flow.channel ||
      (flow.chains?.length ? flow.chains.map(formatChainToken).join(" → ") : "—");
    const spec = onQuickRule ? buildQuickRuleSpec(flow) : null;
    const stopWide = createIconButton({
      icon: "unlink",
      title: t("disconnect"),
      label: t("disconnect") + " " + target,
      size: "sm",
      variant: "ghost",
      onClick: () => onDisconnect?.(flow.id),
    });
    stopWide.disabled = !onDisconnect;

    const targetCell = el("td", "truncate", Object.assign(el("span", "truncate", target), { title: target }));
    const ruleCell = el(
      "td",
      "truncate",
      Object.assign(el("span", "flow-rule-pill truncate", ruleLabel), { title: rawRule || ruleLabel }),
    );
    const channelCell = el("td", "truncate muted", Object.assign(el("span", "truncate", channel), { title: channel }));
    const actWide = spec
      ? el("td", "col-right", el("span", "flow-actions", makeRuleButton(flow, spec), stopWide))
      : el("td", "col-right", stopWide);
    body.append(
      el(
        "tr",
        "",
        targetCell,
        ruleCell,
        channelCell,
        el("td", "mono col-right", bytes(flow.download)),
        el("td", "mono col-right", bytes(flow.upload)),
        actWide,
      ),
    );

    const stopNarrow = createIconButton({
      icon: "unlink",
      title: t("disconnect"),
      label: t("disconnect") + " " + target,
      size: "sm",
      variant: "ghost",
      onClick: () => onDisconnect?.(flow.id),
    });
    stopNarrow.disabled = !onDisconnect;
    const narrowTop = el(
      "div",
      "narrow-row-top",
      Object.assign(el("span", "truncate grow node-title", target), { title: target }),
      ...(spec ? [makeRuleButton(flow, spec)] : []),
      stopNarrow,
    );
    const narrowMeta = el(
      "div",
      "narrow-row-meta narrow-flow-meta muted",
      el("span", "truncate grow", channel),
      ...(flow.rule
        ? [Object.assign(el("span", "flow-rule-pill truncate", ruleLabel), { title: rawRule || ruleLabel })]
        : []),
      el(
        "span",
        "narrow-flow-bytes mono",
        el("span", "", "↓ " + bytes(flow.download)),
        el("span", "", "↑ " + bytes(flow.upload)),
      ),
    );
    narrowList.append(el("article", "narrow-row", narrowTop, narrowMeta));
  }
  table.append(colgroup, el("thead", "", header), body);
  return el("div", "flow-list", table, narrowList);
}

// Events arrive in engine order. Only render the reported cause; never infer a fallback.
export function createDiagnosticTimeline({ t, events = [] }) {
  const list = el("ol", "timeline");
  list.setAttribute("aria-label", t("timeline"));
  for (const { time, layer, kind, detail } of events) {
    const index = DIAG_LAYERS.indexOf(layer) + 1;
    const failed = index > 0;
    const warning = kind === "recovering" || kind === "rollback";
    const marker = failed ? "xCircle" : warning ? "alert" : kind === "recovered" ? "check" : "info";
    const text = failed ? t("diag_" + index) + " · " + t("fix_" + index) : t(kind || "diagnostics");
    const message = el("div", "", text);
    if (detail) message.append(el("div", "muted", detail));
    list.append(el("li", failed ? "is-bad" : warning ? "is-warn" : "",
      ...(time ? [el("time", "", time)] : []), icon(marker), message));
  }
  return list;
}
