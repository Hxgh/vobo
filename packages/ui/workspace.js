import { el, button } from "./dom.js";
import { field, toggle, modal, confirmAction } from "./forms.js";
import { createIconButton } from "./icons.js";
import { createSwitchControl } from "./settings.js";
import { createDefaultChannelCard, createResidentialList, createSubscriptionBar } from "./channel-views.js";
import { diagnostics } from "./diagnostics.js";
import { rules, subscriptions, residential, uid } from "./editors.js";
import { closePopoverMenu } from "./popover.js";

export function proxyUrl(channel) {
  const a = channel.auth;
  return (
    "socks5://" +
    (a ? encodeURIComponent(a.username) + ":" + encodeURIComponent(a.password) + "@" : "") +
    "127.0.0.1:" +
    channel.port
  );
}

export function routeSteps(t, ch, issue) {
  const layer = ch.diagnostic?.layer ?? ch.failure_layer ?? issue?.layer;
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
  onChange = (_summary) => {},
}) {
  let status,
    config,
    busy = false;
  const events = [],
    offs = [];
  const error = el("p", "feedback is-bad");
  error.setAttribute("role", "alert");
  const content = el("div");
  root.replaceChildren(error, content);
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
  async function refresh(id) {
    await transport.refresh(id);
    config = await transport.getConfig();
    render();
    return config;
  }
  const changeDefault = (patch) => run(() => commit((c) => Object.assign(c.default_channel, patch)));
  const ctx = () => ({ t, config: structuredClone(config), status, transport, commit, refresh, run });
  const power = () => changeDefault({ enabled: !config.default_channel.enabled });
  const tool = (icon, key, onClick) => createIconButton({ icon, title: t(key), onClick });
  function network() {
    const m = modal(t, "network", () =>
      commit((c) =>
        Object.assign(c.default_channel, {
          port: +port.value,
          rule_update_interval_secs: +interval.value,
        }),
      ),
    );
    const d = config.default_channel;
    const port = field(m.body, t("listen_port"), d.port, "number");
    const interval = field(m.body, t("rule_interval"), d.rule_update_interval_secs ?? 86400, "number");
    interval.min = "0";
    interval.max = "31536000";
    m.show();
  }
  function welcome() {
    const form = el("form", "signin", el("h2", "", t("add_subscription")));
    const url = field(form, t("subscription_url"), "", "url");
    url.placeholder = "https://example.com/…";
    url.pattern = "https?://.+";
    const port = field(form, t("listen_port"), config.default_channel.port, "number");
    const takeover = systemProxy ? toggle(form, t("takeover"), false) : () => false;
    const submit = el("button", "button primary", t("connect"));
    form.append(submit);
    form.onsubmit = (e) => {
      e.preventDefault();
      const id = uid(),
        address = url.value.trim();
      submit.disabled = true;
      run(async () => {
        await commit((c) => {
          c.subscriptions.push({
            id,
            name: new URL(address).hostname,
            url: address,
            enabled: true,
            priority: 0,
          });
          Object.assign(c.default_channel, {
            enabled: false,
            take_system_proxy: false,
            active_subscription_id: id,
            port: +port.value,
          });
        });
        await refresh(id);
        await commit((c) =>
          Object.assign(c.default_channel, { enabled: true, take_system_proxy: takeover() }),
        );
      }).finally(() => (submit.disabled = false));
    };
    return el("div", "welcome", form);
  }
  function menu(ch) {
    const item = (icon, key, onSelect) => ({ icon, label: t(key), onSelect });
    return [
      item("edit", "edit", () => run(() => residential(ctx(), ch))),
      item("layers", "strategy", () => run(() => residential(ctx(), ch, true))),
      item("shield", "verify", () => run(() => transport.check())),
      item("copy", "copy_proxy", () => run(() => navigator.clipboard.writeText(proxyUrl(ch)))),
      { sep: true },
      {
        ...item("trash", "delete", () =>
          confirmAction(t, ch.name, () =>
            run(() =>
              commit((c) => {
                c.residential_channels = c.residential_channels.filter((row) => row.id !== ch.id);
                if (!c.residential_channels.some((row) => row.exit_id === ch.exit_id))
                  c.exits = c.exits.filter((e) => e.id !== ch.exit_id);
              }),
            ),
          ),
        ),
        danger: true,
      },
    ];
  }
  function render() {
    if (!config || !status) return;
    const d = config.default_channel;
    const first = !config.subscriptions.length && !config.residential_channels.length;
    onChange({
      enabled: d.enabled,
      first,
      state: !d.enabled
        ? "idle"
        : status.default_channel.running && !status.default_channel.locked
          ? "active"
          : "connecting",
    });
    if (first) {
      if (!content.querySelector(".welcome")) content.replaceChildren(welcome());
      return;
    }
    const channel = { ...status.default_channel, ...d, locked: d.enabled && status.default_channel.locked };
    const card = createDefaultChannelCard({
      t,
      channel,
      regions: status.available_regions,
      onToggle: power,
      onMode: (mode) => changeDefault({ mode }),
      onRegions: (selected_regions) => changeDefault({ selected_regions }),
    });
    const tools = el(
      "div",
      "channel-row card-tools",
      button("button", t("rules"), () => rules(ctx())),
      tool("sliders", "network", network),
      el("span", "grow"),
    );
    if (systemProxy)
      tools.append(
        t("system_proxy"),
        createSwitchControl({
          label: t("system_proxy"),
          checked: d.take_system_proxy,
          onToggle: (take_system_proxy) => changeDefault({ take_system_proxy }),
        }),
      );
    card.append(tools);
    const heading = (key, action) =>
      el("div", "channel-row block-heading", el("strong", "grow", t(key)), action);
    const locked = status.residential_channels.filter((ch) => ch.locked);
    const channels = config.residential_channels.map((c) => {
      const live = status.residential_channels.find((s) => s.id === c.id);
      const ch = { ...c, ...live, locked: c.enabled && live?.locked };
      ch.steps = routeSteps(t, ch, locked.length === 1 ? status.diagnostic : null);
      return ch;
    });
    const list = createResidentialList({
      t,
      channels,
      onToggle: (id, next) =>
        run(() => commit((c) => (c.residential_channels.find((row) => row.id === id).enabled = next))),
      menu: (ch) => menu(config.residential_channels.find((c) => c.id === ch.id)),
    });
    const single = config.subscriptions.filter((s) => s.enabled).length === 1;
    const measured =
      single && status.default_channel.latency_ms != null
        ? status.available_regions.reduce((n, r) => n + r.count, 0)
        : null;
    const bar = createSubscriptionBar({
      t,
      sources: config.subscriptions.map((s) => ({
        ...s,
        healthy: status.healthy_by_subscription?.[s.id] ?? s.healthy ?? (s.enabled ? measured : null),
      })),
      primary: d.active_subscription_id,
      onPrimary: (active_subscription_id) => changeDefault({ active_subscription_id }),
      onRefresh: (id) => run(() => refresh(id)),
    });
    content.replaceChildren(
      el(
        "div",
        "card-flow",
        card,
        el(
          "section",
          "block",
          heading(
            "residential",
            tool("plus", "add_channel", () => run(() => residential(ctx()))),
          ),
          list,
        ),
        el(
          "section",
          "block",
          heading(
            "subscriptions",
            button("text-action", t("manage"), () => subscriptions(ctx())),
          ),
          bar,
        ),
      ),
    );
  }
  function accept(next) {
    if (next.diagnostic?.layer !== status?.diagnostic?.layer) {
      events.unshift({
        time: new Date().toLocaleTimeString(),
        layer: next.diagnostic?.layer,
        kind: next.diagnostic ? "diagnostics" : "recovered",
      });
      events.splice(80);
    }
    status = next;
    render();
  }
  offs.push(await transport.onStatus(accept));
  if (transport.onConfig)
    offs.push(
      await transport.onConfig((next) => {
        config = next;
        render();
      }),
    );
  const [initial, snapshot] = await Promise.all([transport.getConfig(), transport.getStatus()]);
  config ??= initial;
  accept(status ?? snapshot);
  return {
    power,
    network,
    diagnostics: () => diagnostics(t, transport, events, run),
    refreshLanguage() {
      content.replaceChildren();
      render();
    },
    destroy() {
      closePopoverMenu();
      offs.forEach((off) => off?.());
    },
  };
}
