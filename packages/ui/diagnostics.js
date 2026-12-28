import { el, button } from "./dom.js";
import { modal } from "./forms.js";
import { icon } from "./icons.js";
import {
  createDiagnosticLayers,
  createConnectivityStrip,
  createTrafficChart,
  createConnectionTable,
  createDiagnosticTimeline,
} from "./diag-views.js";

export function diagnostics(t, transport, events, run, getStatus) {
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
      rawLogs = [];
      renderActiveTab();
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
            return (target + " " + channel).toLowerCase().includes(q);
          })
        : rawFlows;
      tabBody.replaceChildren(
        createConnectionTable({
          t,
          connections: filtered,
          onDisconnect: (id) =>
            run(async () => {
              await transport.closeFlow(id);
              rawFlows = rawFlows.filter((f) => f.id !== id);
              renderActiveTab();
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

  async function sample() {
    if (closed || !m.dialog.open) return;
    renderLayers();
    const errors = [];
    const [trafficRes, flowsRes, logsRes] = await Promise.allSettled([
      transport.traffic(),
      transport.flows(),
      transport.logs(),
    ]);
    if (closed || !m.dialog.open) return;
    if (trafficRes.status === "fulfilled") {
      for (const item of (trafficRes.value ?? []).slice(-60)) {
        if (item.timestamp > last) {
          chart.update(item);
          last = item.timestamp;
        }
      }
    } else {
      errors.push(String(trafficRes.reason));
    }
    if (flowsRes.status === "fulfilled") {
      rawFlows = flowsRes.value ?? [];
    } else {
      errors.push(String(flowsRes.reason));
    }
    if (logsRes.status === "fulfilled") {
      rawLogs = logsRes.value ?? [];
    } else {
      errors.push(String(logsRes.reason));
    }
    renderLayers();
    renderActiveTab();
    m.error.textContent = errors.join(" · ");
    if (!closed && m.dialog.open) timer = setTimeout(sample, 1500);
  }

  m.dialog.addEventListener("close", () => {
    closed = true;
    clearTimeout(timer);
  });
  syncControls();
  renderLayers();
  renderProbe();
  renderActiveTab();
  m.show();
  void sample();
}
