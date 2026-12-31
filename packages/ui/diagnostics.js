import { el, button } from "./dom.js";
import { modal } from "./forms.js";
import { icon } from "./icons.js";
import {
  createDiagnosticLayers,
  createConnectivityStrip,
  createTrafficChart,
  createConnectionTable,
  createDiagnosticTimeline,
  formatFlowRule,
} from "./diag-views.js";

export function diagnostics(t, transport, events, run, getStatus, onQuickRule) {
  const m = modal(t, "diagnostics");
  m.dialog.id = "diag-dialog";

  let activeTab = "connections";
  let query = "";
  let rawFlows = [];
  let rawLogs = [];
  let probeResults = null;
  let probing = false;
  let closed = false;
  let last = -1;
  let timer;
  let sampling = false;
  let trafficDue = false;
  let revision = 0;
  let trafficError = "";
  let renderedStatus;

  const layersHost = el("div", "diag-section");
  const probeHost = el("div", "diag-section");
  const chart = createTrafficChart({ t });

  const seg = el("div", "segmented diag-tabs");
  seg.setAttribute("role", "tablist");
  const tabButtons = {};
  for (const [id, key] of [
    ["connections", "connections"],
    ["logs", "logs"],
    ["timeline", "timeline"],
  ]) {
    const b = button("", t(key), () => {
      if (activeTab === id) return;
      activeTab = id;
      syncControls();
      renderActiveTab(true);
      void sample(false);
    });
    b.setAttribute("role", "tab");
    b.setAttribute("aria-pressed", String(id === activeTab));
    b.setAttribute("aria-selected", String(id === activeTab));
    tabButtons[id] = b;
    seg.append(b);
  }

  const searchInput = el("input", "controls-search-input");
  searchInput.type = "search";
  searchInput.placeholder = t("search");
  searchInput.setAttribute("aria-label", t("search"));
  searchInput.addEventListener("input", () => {
    query = searchInput.value;
    renderActiveTab();
  });
  const searchWrap = el("div", "search-box diag-search", icon("search"), searchInput);

  const clearBtn = button("button sm", t("clear"), () =>
    run(async () => {
      await transport.clearLogs();
      if (closed) return;
      revision++;
      rawLogs = [];
      if (activeTab === "logs") renderActiveTab();
    }, m.error),
  );

  const toolbar = el("div", "diag-toolbar", seg, searchWrap, clearBtn);
  const tabBody = el("div", "diag-tab-body");

  m.body.append(
    layersHost,
    probeHost,
    el("div", "diag-section", el("div", "diag-heading", el("span", "", t("traffic"))), chart.el),
    el("div", "diag-section diag-section-grow", toolbar, tabBody),
  );

  function renderProbe() {
    if (typeof transport.connectivityCheck !== "function") {
      probeHost.hidden = true;
      return;
    }
    probeHost.hidden = false;
    probeHost.replaceChildren(
      createConnectivityStrip({
        t,
        results: probeResults,
        busy: probing,
        onRun: () => {
          if (probing) return;
          probing = true;
          renderProbe();
          void run(async () => {
            try {
              const res = await transport.connectivityCheck();
              if (!closed) probeResults = Array.isArray(res) ? res : [];
            } finally {
              probing = false;
              if (!closed && m.dialog.open) renderProbe();
            }
          }, m.error);
        },
      }),
    );
  }

  function renderLayers() {
    const snap = getStatus?.();
    if (snap && snap === renderedStatus) return;
    renderedStatus = snap;
    const failedLayers = (snap?.residential_channels ?? [])
      .filter((ch) => ch.locked && ch.locked_reason)
      .map((ch) => ch.locked_reason);
    layersHost.replaceChildren(
      createDiagnosticLayers({
        t,
        diagnostic: snap?.diagnostic ?? null,
        failedLayers,
        state: snap?.state ?? "running",
        hasResidential: (snap?.residential_channels?.length ?? 0) > 0,
      }),
    );
  }

  function syncControls() {
    for (const [id, b] of Object.entries(tabButtons)) {
      const selected = id === activeTab;
      b.setAttribute("aria-pressed", String(selected));
      b.setAttribute("aria-selected", String(selected));
    }
    searchWrap.hidden = activeTab === "timeline";
    clearBtn.hidden = activeTab !== "logs";
  }

  function renderActiveTab(animate = false) {
    if (animate) {
      tabBody.classList.remove("panel-enter");
      void tabBody.offsetWidth;
      tabBody.classList.add("panel-enter");
    } else {
      tabBody.classList.remove("panel-enter");
    }
    const q = query.trim().toLowerCase();
    if (activeTab === "connections") {
      const filtered = q
        ? rawFlows.filter((flow) => {
            const target = flow.target || flow.metadata?.host || flow.metadata?.destinationIP || "";
            const channel = flow.channel || flow.chains?.join(" ") || "";
            const rule = [flow.rule, flow.rule_payload ?? flow.rulePayload, formatFlowRule(t, flow)].join(" ");
            return (target + " " + channel + " " + rule).toLowerCase().includes(q);
          })
        : rawFlows;
      tabBody.replaceChildren(
        createConnectionTable({
          t,
          connections: filtered,
          onQuickRule: onQuickRule
            ? (spec, flowId) =>
                run(async () => {
                  await onQuickRule(spec, flowId);
                  if (closed) return;
                  if (flowId) {
                    revision++;
                    rawFlows = rawFlows.filter((f) => f.id !== flowId);
                    if (activeTab === "connections") renderActiveTab();
                  }
                }, m.error)
            : undefined,
          onDisconnect: (id) =>
            run(async () => {
              await transport.closeFlow(id);
              if (closed) return;
              revision++;
              rawFlows = rawFlows.filter((f) => f.id !== id);
              if (activeTab === "connections") renderActiveTab();
            }, m.error),
        }),
      );
      return;
    }
    if (activeTab === "logs") {
      const lines = rawLogs
        .slice(-150)
        .map((e) => new Date(e.timestamp * 1000).toLocaleTimeString() + " " + e.message)
        .filter((line) => !q || line.toLowerCase().includes(q));
      tabBody.replaceChildren(
        el("pre", lines.length ? "logs mono" : "logs mono is-empty", lines.join("\n") || "—"),
      );
      return;
    }
    tabBody.replaceChildren(createDiagnosticTimeline({ t, events }));
  }

  const visible = () => !closed && m.dialog.open && !document.hidden;
  const read = async (method) => method && transport[method]();

  async function sample(withTraffic = true) {
    if (!visible()) return;
    // Coalesce tab changes while IPC is pending. Only the regular tick or
    // returning to the foreground should start a new traffic measurement.
    const request = ++revision;
    trafficDue ||= withTraffic;
    if (sampling) return;
    sampling = true;
    const measure = trafficDue;
    trafficDue = false;
    const detail = activeTab === "connections" ? "flows" : activeTab === "logs" ? "logs" : null;
    const [traffic, rows] = await Promise.allSettled([read(measure && "traffic"), read(detail)]);
    sampling = false;
    if (!visible()) return;
    if (trafficDue) return void sample();
    if (measure) {
      trafficError = traffic.status === "rejected" ? String(traffic.reason) : "";
      if (traffic.status === "fulfilled") {
        const fresh = [];
        for (const item of (traffic.value ?? []).slice(-60)) {
          if (item.timestamp > last) {
            fresh.push(item);
            last = item.timestamp;
          }
        }
        chart.updateBatch(fresh);
      }
      renderLayers();
      timer = setTimeout(sample, 1500);
    }
    if (request !== revision) return void sample(false);
    if (rows.status === "fulfilled") {
      if (detail === "flows") rawFlows = rows.value ?? [];
      if (detail === "logs") rawLogs = rows.value ?? [];
    }
    if (detail || measure) renderActiveTab();
    const detailError = rows.status === "rejected" ? String(rows.reason) : "";
    m.error.textContent = [trafficError, detailError].filter(Boolean).join(" · ");
  }

  function syncVisibility() {
    clearTimeout(timer);
    if (visible()) void sample();
  }

  function dispose() {
    closed = true;
    clearTimeout(timer);
    document.removeEventListener("visibilitychange", syncVisibility);
    window.removeEventListener("pagehide", dispose);
  }
  m.dialog.addEventListener("close", dispose, { once: true });
  document.addEventListener("visibilitychange", syncVisibility);
  window.addEventListener("pagehide", dispose, { once: true });
  syncControls();
  renderLayers();
  renderProbe();
  renderActiveTab();
  m.show();
  void sample();
}
