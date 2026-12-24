import { el, button } from "./dom.js";
import { field, select, modal, toggle, confirmAction } from "./forms.js";
import { bytes } from "./diag-views.js";
import { createRegionChips } from "./channel-views.js";
import { createIconButton } from "./icons.js";

export const uid = () => crypto.randomUUID();
const group = (...items) => el("div", "editor-group", ...items);
const pair = () => el("div", "pair");
const value = (input) => input.value.trim();
const remove = (t, text, fn) =>
  createIconButton({ icon: "trash", title: t("delete"), onClick: () => confirmAction(t, text, fn) });

export function subscriptions({ t, config, commit, refresh, run }) {
  const m = modal(t, "subscriptions");
  const d = config.default_channel;
  const redraw = () => {
    m.body.replaceChildren();
    toggle(m.body, t("auto_fallback"), d.auto_fallback_subscriptions, (v) =>
      run(async () => {
        await commit((c) => (c.default_channel.auto_fallback_subscriptions = v));
        d.auto_fallback_subscriptions = v;
      }, m.error),
    );
    for (const source of config.subscriptions) {
      const edit = button("grow truncate", source.name, () => editor(source));
      const row = el(
        "div",
        "channel-row",
        edit,
        button("button", source.id === d.active_subscription_id ? t("primary") : t("set_primary"), () =>
          run(async () => {
            await commit((c) => (c.default_channel.active_subscription_id = source.id));
            d.active_subscription_id = source.id;
            redraw();
          }, m.error),
        ),
        createIconButton({
          icon: "refresh",
          title: t("refresh"),
          onClick: () =>
            run(async () => {
              const updated = await refresh(source.id);
              Object.assign(
                source,
                updated.subscriptions.find((s) => s.id === source.id),
              );
              redraw();
            }, m.error),
        }),
        remove(t, source.name, () =>
          run(async () => {
            await commit((c) => {
              c.subscriptions = c.subscriptions.filter((s) => s.id !== source.id);
              if (c.default_channel.active_subscription_id === source.id)
                c.default_channel.active_subscription_id = c.subscriptions[0]?.id ?? null;
              if (!c.subscriptions.length) c.default_channel.enabled = false;
            });
            m.dialog.close();
          }, m.error),
        ),
      );
      const q = source.userinfo;
      const info = [
        t("priority") + " " + source.priority,
        q && t("quota") + " " + bytes(q.download + q.upload) + " / " + bytes(q.total),
        q?.expire && t("expires") + " " + new Date(q.expire * 1000).toLocaleDateString(),
      ].filter(Boolean);
      m.body.append(group(row, el("small", "muted", info.join(" · "))));
    }
    m.body.append(button("button", t("add_subscription"), () => editor()));
  };
  function editor(source) {
    const id = source?.id ?? uid();
    const e = modal(t, source ? "edit" : "add_subscription", async () => {
      const changed = source?.url !== value(url);
      await commit((c) => {
        const next = {
          ...source,
          id,
          name: value(name),
          url: value(url),
          priority: +priority.value,
          enabled: enabled(),
        };
        if (source) c.subscriptions[c.subscriptions.findIndex((s) => s.id === id)] = next;
        else c.subscriptions.push(next);
        c.default_channel.active_subscription_id ??= id;
      });
      m.dialog.close();
      if (changed) await run(() => refresh(id));
    });
    const name = field(e.body, t("name"), source?.name);
    const url = field(e.body, t("subscription_url"), source?.url, "url");
    url.pattern = "https?://.+";
    const priority = field(e.body, t("priority"), source?.priority ?? config.subscriptions.length, "number");
    priority.min = "0";
    const enabled = toggle(e.body, t("enable"), source?.enabled ?? true);
    e.show();
  }
  redraw();
  m.show();
}

export function rules({ t, config, commit }) {
  const entries = new Map();
  const m = modal(t, "rules", () =>
    commit((c) => (c.rules = Array.from(entries.values(), (read) => read()))),
  );
  const list = el("div", "stack");
  function add(rule = { id: uid(), enabled: true, match_type: "domain_suffix", target: "default_proxy" }) {
    const card = group();
    const controls = pair();
    const kind = select(controls, t("rule_type"), rule.match_type, [
      ["domain_suffix", t("suffix")],
      ["domain", t("domain")],
      ["domain_keyword", t("keyword")],
      ["ip_cidr", t("cidr")],
    ]);
    const target = select(
      controls,
      t("action"),
      JSON.stringify(rule.target),
      [
        ["direct", t("direct")],
        ["default_proxy", t("proxy")],
        ["reject", t("reject")],
        ...config.residential_channels.map((ch) => [{ residential: ch.id }, ch.name]),
      ].map(([id, label]) => [JSON.stringify(id), label]),
    );
    card.append(controls);
    const pattern = field(card, t("target"), rule.pattern);
    const row = el("div", "channel-row");
    const enabled = toggle(row, t("enable"), rule.enabled);
    row.append(
      remove(t, rule.pattern ?? t("rules"), () => {
        entries.delete(rule.id);
        card.remove();
      }),
    );
    card.append(row);
    list.append(card);
    entries.set(rule.id, () => ({
      ...rule,
      pattern: value(pattern),
      match_type: kind.value,
      target: JSON.parse(target.value),
      enabled: enabled(),
    }));
  }
  config.rules.forEach(add);
  m.body.append(
    list,
    button("button", t("add_rule"), () => add()),
  );
  m.show();
}

export function listenerAuth(user, pass, lan, ips, t) {
  const allowed_ips = ips.split(/[\s,]+/).filter(Boolean);
  if ((user || pass) && (!user.trim() || !pass.trim() || user.includes(":"))) throw Error(t("invalid"));
  if (lan && !user && !allowed_ips.length) throw Error(t("access_hint"));
  return {
    allow_lan: lan,
    listen_host: lan ? "0.0.0.0" : "127.0.0.1",
    allowed_ips: lan ? allowed_ips : [],
    auth: user ? { username: user, password: pass } : null,
  };
}

export async function residential({ t, config, commit, transport, status }, existing, focus = false) {
  const ch = existing ?? {
    id: uid(),
    exit_id: uid(),
    port: await transport.suggestPort(),
    enabled: false,
    transit: "follow_default",
    top_k_candidates: 4,
    ip_check_interval_secs: 30,
  };
  const exit = config.exits.find((e) => e.id === ch.exit_id) ?? {
    id: ch.exit_id,
    protocol: "socks5",
    params: {},
  };
  const selected = ch.transit?.selected_subscriptions;
  let regions = selected?.regions ?? [];
  const ids = new Set(selected?.subscription_ids);
  const m = modal(t, existing ? "edit" : "add_channel", async () => {
    const expected_ip = value(ip) || null;
    if (expected_ip !== (exit.expected_ip ?? null) && !approved()) throw Error(t("approve_ip"));
    if (policy.value === "selected" && !ids.size) throw Error(t("subscriptions"));
    const transit =
      policy.value === "selected"
        ? { selected_subscriptions: { subscription_ids: [...ids], regions } }
        : policy.value;
    const params = proto.value === exit.protocol ? { ...exit.params } : {};
    if (proto.value === "ss") params.cipher = value(cipher);
    const auth = user.value || password.value ? { username: value(user), password: password.value } : null;
    const nextExit = {
      ...exit,
      name: value(name),
      protocol: proto.value,
      server: value(server),
      port: +remote.value,
      auth,
      params,
      expected_ip,
    };
    const next = {
      ...ch,
      name: value(name),
      port: +port.value,
      transit,
      top_k_candidates: +k.value,
      ip_check_interval_secs: +interval.value,
      ...listenerAuth(value(localUser), localPass.value, lan(), value(ips), t),
    };
    await commit((c) => {
      for (const [list, item] of [
        [c.exits, nextExit],
        [c.residential_channels, next],
      ]) {
        const i = list.findIndex((row) => row.id === item.id);
        if (i < 0) list.push(item);
        else list[i] = item;
      }
    });
  });
  const a = pair(),
    b = pair(),
    auth = pair(),
    limits = pair(),
    local = pair();
  const name = field(a, t("name"), ch.name);
  const port = field(a, t("listen_port"), ch.port, "number");
  const proto = select(
    b,
    t("protocol"),
    exit.protocol,
    ["socks5", "http", "https", "hysteria2", "ss", "trojan", "vless"].map((p) => [p, p.toUpperCase()]),
  );
  const remote = field(b, t("port"), exit.port, "number");
  m.body.append(a, b);
  const server = field(m.body, t("server"), exit.server);
  const cipher = field(m.body, t("cipher"), exit.params?.cipher ?? "aes-128-gcm");
  proto.onchange = () => {
    cipher.disabled = cipher.parentElement.hidden = proto.value !== "ss";
  };
  proto.onchange();
  const user = field(auth, t("account") + " / UUID", exit.auth?.username, "text", false);
  const password = field(auth, t("password"), exit.auth?.password, "password", false);
  m.body.append(auth);
  const ip = field(m.body, t("expected_ip"), exit.expected_ip, "text", false);
  const approval = el("div");
  const approved = toggle(approval, t("approve_ip"), false);
  approval.hidden = true;
  ip.oninput = () => {
    approval.hidden = value(ip) === (exit.expected_ip ?? "");
    if (approved()) approval.querySelector("button").click();
  };
  m.body.append(approval);
  const policy = select(m.body, t("strategy"), selected ? "selected" : ch.transit, [
    ["direct", t("direct")],
    ["follow_default", t("follow_primary")],
    ["selected", t("fallback")],
  ]);
  const box = group();
  for (const s of config.subscriptions)
    toggle(box, s.name, ids.has(s.id), (v) => (v ? ids.add(s.id) : ids.delete(s.id)));
  const chips = el("div");
  function draw() {
    chips.replaceChildren(
      createRegionChips({
        t,
        regions: status.available_regions,
        selected: regions,
        onRegions: (v) => {
          regions = v;
          draw();
        },
      }),
    );
  }
  draw();
  box.append(chips);
  policy.onchange = () => (box.hidden = policy.value !== "selected");
  policy.onchange();
  const k = field(limits, t("candidates"), ch.top_k_candidates, "number");
  k.max = "16";
  const interval = field(limits, t("interval"), ch.ip_check_interval_secs, "number");
  m.body.append(box, limits);
  const lan = toggle(m.body, t("share"), ch.allow_lan, (v) => (ips.parentElement.hidden = !v));
  const ips = field(m.body, t("allowlist") + " (CIDR)", ch.allowed_ips?.join(", "), "text", false);
  ips.parentElement.hidden = !lan();
  const localUser = field(local, t("channel") + " · " + t("account"), ch.auth?.username, "text", false);
  const localPass = field(local, t("channel") + " · " + t("password"), ch.auth?.password, "password", false);
  m.body.append(local, el("small", "muted", t("verification_hint")));
  m.show();
  if (focus) policy.focus();
}
