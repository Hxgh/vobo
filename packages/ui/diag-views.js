import { el } from "./dom.js";
import { createIconButton, icon } from "./icons.js";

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

// TrafficSnapshot rates are bytes/s, timestamps are seconds. Prefer exact host counters.
export function createTrafficChart({ t, capacity = 60 }) {
  const ns = "http://www.w3.org/2000/svg";
  const chart = document.createElementNS(ns, "svg");
  chart.setAttribute("viewBox", "0 0 600 140");
  chart.setAttribute("preserveAspectRatio", "none");
  chart.setAttribute("class", "traffic-chart");
  chart.setAttribute("role", "img");
  chart.setAttribute("aria-label", t("traffic"));
  const history = [];
  const root = el("section", "card", chart);
  const size = Math.max(2, Math.floor(capacity));
  const series = ["download", "upload"].map((key, i) => {
    const line = document.createElementNS(ns, "polyline");
    line.setAttribute("class", key);
    chart.append(line);
    const stats = el("div", "traffic-stats");
    root.append(stats);
    return { key, line, stats, arrow: i ? "↑" : "↓", estimate: 0 };
  });
  let previousTime;
  function update(sample) {
    const elapsed = Math.max(0, sample.timestamp - previousTime) || 0;
    previousTime = sample.timestamp;
    history.push({ upload: sample.up, download: sample.down });
    if (history.length > size) history.shift();
    const max = Math.max(1, ...history.flatMap(s => [s.upload, s.download]));
    for (const entry of series) {
      const { key, line, stats, arrow } = entry;
      const rates = history.map(s => s[key]);
      const exact = sample[key + "Total"];
      entry.estimate = exact ?? entry.estimate + rates.at(-1) * elapsed;
      line.setAttribute("points", rates.map((rate, i) => {
        const x = 600 * (size - history.length + i) / (size - 1);
        return x + "," + (138 - 136 * rate / max);
      }).join(" "));
      stats.replaceChildren(
        el("strong", "", arrow + " " + t(key) + " " + bytes(rates.at(-1)) + "/s"),
        el("span", "muted", t("peak") + " " + bytes(Math.max(...rates)) + "/s"),
        el("span", "muted", t("total") + (exact == null ? " ≈ " : " ") + bytes(entry.estimate)),
      );
    }
  }
  return { el: root, update };
}

export function createConnectionTable({ t, connections, onDisconnect }) {
  const table = el("table");
  table.setAttribute("aria-label", t("connections"));
  const header = el("tr");
  for (const key of ["target", "channel", "download", "upload", "action"]) {
    header.append(el("th", "", t(key)));
  }
  const body = el("tbody");
  table.append(el("thead", "", header), body);
  for (const flow of connections) {
    const target = flow.target || flow.metadata?.host || flow.metadata?.destinationIP || "—";
    const channel = flow.channel || flow.chains?.join(" → ") || "—";
    const stop = createIconButton({
      icon: "unlink", title: t("disconnect"), label: t("disconnect") + " " + target,
      onClick: () => onDisconnect(flow.id),
    });
    stop.disabled = !onDisconnect;
    body.append(el("tr", "", el("td", "", target), el("td", "", channel),
      el("td", "mono", bytes(flow.download)), el("td", "mono", bytes(flow.upload)), el("td", "", stop)));
  }
  return el("div", "flow-list", connections.length ? table : t("no_connections"));
}

// Events arrive in engine order. Only render the reported cause; never infer a fallback.
export function createDiagnosticTimeline({ t, events }) {
  const list = el("ol", "timeline");
  list.setAttribute("aria-label", t("timeline"));
  const layers = ["network", "dns", "subscription", "transit", "residential", "ip_drift", "engine"];
  for (const { time, layer, kind, detail } of events) {
    const index = layers.indexOf(layer) + 1;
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
