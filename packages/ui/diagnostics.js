import { el, button } from "./dom.js";
import { modal } from "./forms.js";
import { createTrafficChart, createConnectionTable, createDiagnosticTimeline } from "./diag-views.js";

export function diagnostics(t, transport, events, run) {
  const m = modal(t, "diagnostics");
  const chart = createTrafficChart({ t });
  const flows = el("div"),
    timeline = el("div"),
    logs = el("pre", "logs mono");
  const clear = button("button", t("clear"), () =>
    run(async () => {
      await transport.clearLogs();
      logs.textContent = "";
    }, m.error),
  );
  m.body.append(
    el("strong", "", t("traffic")),
    chart.el,
    el("strong", "", t("connections")),
    flows,
    el("strong", "", t("timeline")),
    timeline,
    el("div", "channel-row", el("strong", "grow", t("logs")), clear),
    logs,
  );
  let last = -1,
    timer;
  async function sample() {
    if (!m.dialog.open) return;
    await run(async () => {
      const [history, connections, entries] = await Promise.all([
        transport.traffic(),
        transport.flows(),
        transport.logs(),
      ]);
      for (const sample of history.slice(-60))
        if (sample.timestamp > last) {
          chart.update(sample);
          last = sample.timestamp;
        }
      flows.replaceChildren(
        createConnectionTable({
          t,
          connections,
          onDisconnect: (id) => run(() => transport.closeFlow(id), m.error),
        }),
      );
      timeline.replaceChildren(createDiagnosticTimeline({ t, events }));
      logs.textContent =
        entries
          .slice(-150)
          .map((e) => new Date(e.timestamp * 1000).toLocaleTimeString() + " " + e.message)
          .join("\n") || "—";
    }, m.error);
    if (m.dialog.open) timer = setTimeout(sample, 1500);
  }
  m.dialog.addEventListener("close", () => clearTimeout(timer));
  m.show();
  sample();
}
