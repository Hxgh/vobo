import { el, button } from "./dom.js";
import { DURATION_PRESETS, durationField, formatDuration, field, select, modal, toggle, confirmAction, uid } from "./forms.js";
import { bytes } from "./diag-views.js";
import { createRegionChips } from "./channel-views.js";
import { createIconButton } from "./icons.js";
import { attachQrImport } from "./qr.js";

export { uid };
const group = (...items) => el("div", "editor-group", ...items);
const section = (title, body, action) =>
  el(
    "div",
    "editor-section-wrap",
    action
      ? el("div", "settings-group-header", el("div", "editor-section-title", title), action)
      : el("div", "editor-section-title", title),
    body,
  );
const pair = () => el("div", "pair");
const value = (input) => input.value.trim();
const remove = (t, text, fn) =>
  createIconButton({
    icon: "trash",
    title: t("delete"),
    size: "sm",
    variant: "ghost",
    onClick: () => confirmAction(t, text, fn),
  });

export function openSubscriptionEditor(
  { t, config, commit, refresh, run, transport, canCameraScan = false, onNotify },
  source,
  onSaved,
) {
  const id = source?.id ?? uid();
  const e = modal(t, source ? "edit" : "add_subscription", async () => {
    const address = value(url);
    const subName = value(name) || new URL(address).hostname;
    const changed = source?.url !== address;
    await commit((c) => {
      const next = {
        ...source,
        id,
        name: subName,
        url: address,
        priority: +priority.value,
        update_interval_secs: refreshInterval.getValue(),
        enabled: enabled(),
      };
      if (source) c.subscriptions[c.subscriptions.findIndex((s) => s.id === id)] = next;
      else c.subscriptions.push(next);
      c.default_channel.active_subscription_id ??= id;
    });
    onSaved?.();
    if (changed) await run(() => refresh(id));
  }, { wide: true });
  const formCard = group();
  const name = field(formCard, t("name"), source?.name, "text", false);
  const url = field(formCard, t("subscription_url"), source?.url, "url");
  url.placeholder = "https://example.com/…";
  url.pattern = "https?://.+";
  const qrWrap = el("div");
  const offQr = attachQrImport({
    t,
    container: qrWrap,
    pasteTarget: e.dialog,
    urlInput: url,
    nameInput: name,
    decodeQr: transport?.decodeQr,
    canCameraScan,
    onNotice: (msg) => onNotify?.(msg, "info"),
    onError: (msg) => { e.error.textContent = msg; },
  });
  e.dialog.addEventListener("close", offQr, { once: true });
  if (qrWrap.childNodes.length) formCard.append(qrWrap);
  const row = pair();
  const priority = field(row, t("priority"), source?.priority ?? config.subscriptions.length, "number");
  priority.min = "0";
  const refreshInterval = durationField(
    row,
    t,
    t("refresh_interval_short"),
    source?.update_interval_secs ?? 43200,
    {
      presets: DURATION_PRESETS.subscription,
      min: 0,
      max: 31536000,
      zeroLabel: t("manual_only"),
      title: t("zero_disables"),
    },
  );
  formCard.append(row);
  const enabled = toggle(formCard, t("enable"), source?.enabled ?? true);
  e.body.append(formCard);
  e.show();
}

export function subscriptions(ctx) {
  const { t, config, commit, refresh, run } = ctx;
  const m = modal(t, "subscriptions", null, { wide: true });
  const d = config.default_channel;
  const editor = (source) => openSubscriptionEditor(ctx, source, () => m.dialog.close());
  const redraw = () => {
    m.body.replaceChildren();
    const autoGroup = group();
    toggle(autoGroup, t("auto_fallback"), d.auto_fallback_subscriptions, (v) =>
      run(async () => {
        await commit((c) => (c.default_channel.auto_fallback_subscriptions = v));
        d.auto_fallback_subscriptions = v;
      }, m.error),
    );
    m.body.append(autoGroup);
    for (const source of config.subscriptions) {
      const edit = button("grow truncate", source.name, () => editor(source));
      const isPrimary = source.id === d.active_subscription_id;
      const primaryBtn = button("button sm", isPrimary ? t("primary") : t("set_primary"), () =>
        run(async () => {
          await commit((c) => (c.default_channel.active_subscription_id = source.id));
          d.active_subscription_id = source.id;
          redraw();
        }, m.error),
      );
      if (isPrimary) primaryBtn.disabled = true;
      const row = el(
        "div",
        "channel-row",
        edit,
        primaryBtn,
        createIconButton({
          icon: "refresh",
          title: t("refresh"),
          size: "sm",
          variant: "ghost",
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
      const interval = source.update_interval_secs ?? 43200;
      const info = [
        t("priority") + " " + source.priority,
        formatDuration(t, interval, { zeroLabel: t("manual_only") }),
        source.last_refresh && t("last_refresh") + " " + new Date(source.last_refresh * 1000).toLocaleString(),
        q && t("quota") + " " + bytes(q.download + q.upload) + " / " + bytes(q.total),
        q?.expire && t("expires") + " " + new Date(q.expire * 1000).toLocaleDateString(),
      ].filter(Boolean);
      const meta = el("div", "sub-meta muted", ...info.map((text) => el("span", "", text)));
      m.body.append(group(row, meta));
    }
    m.body.append(button("button", t("add_subscription"), () => editor()));
  };
  redraw();
  m.show();
}

export function rules({ t, config, commit }) {
  const entries = new Map();
  const m = modal(t, "rules", () =>
    commit((c) => (c.rules = Array.from(entries.values(), (read) => read()))),
    { wide: true },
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
      remove(t, rule.pattern || t("rules"), () => {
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

export function listenerFields(parent, t, ch) {
  const wrap = el("div", "stack");
  const lan = toggle(wrap, t("share"), Boolean(ch.allow_lan), (v) => {
    ips.parentElement.hidden = !v;
  });
  const ips = field(wrap, t("allowlist"), ch.allowed_ips?.join(", "), "text", false);
  ips.placeholder = "192.0.2.0/24, 198.51.100.0/24";
  ips.parentElement.hidden = !lan();
  const local = pair();
  const localUser = field(local, t("account"), ch.auth?.username, "text", false);
  const localPass = field(local, t("password"), ch.auth?.password, "password", false);
  wrap.append(local);
  parent.append(wrap);
  return {
    read: () => listenerAuth(value(localUser), localPass.value, lan(), value(ips), t),
  };
}

export async function residential({ t, config, commit, transport, status, singleVpn = false }, existing, focus = false) {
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
  let listen;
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
    const netFields = listen
      ? listen.read()
      : {
          allow_lan: Boolean(ch.allow_lan),
          listen_host: ch.listen_host ?? "127.0.0.1",
          allowed_ips: ch.allowed_ips ?? [],
          auth: ch.auth ?? null,
        };
    const next = {
      ...ch,
      name: value(name),
      port: port ? +port.value : ch.port,
      transit,
      top_k_candidates: +k.value,
      ip_check_interval_secs: interval.getValue(),
      ...netFields,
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
  }, { wide: true });

  const basic = el("div", "editor-section");
  const a = singleVpn ? basic : pair();
  const b = pair();
  const auth = pair();
  const name = field(a, t("name"), ch.name);
  const port = singleVpn ? null : field(a, t("listen_port"), ch.port, "number");
  const proto = select(
    b,
    t("protocol"),
    exit.protocol,
    ["socks5", "http", "https", "hysteria2", "ss", "trojan", "vless"].map((p) => [p, p.toUpperCase()]),
  );
  const remote = field(b, t("port"), exit.port, "number");
  if (!singleVpn) basic.append(a);
  basic.append(b);
  const server = field(basic, t("server"), exit.server);
  const cipher = field(basic, t("cipher"), exit.params?.cipher ?? "aes-128-gcm");
  proto.onchange = () => {
    cipher.disabled = cipher.parentElement.hidden = proto.value !== "ss";
  };
  proto.onchange();
  const user = field(auth, t("account"), exit.auth?.username, "text", false);
  const password = field(auth, t("password"), exit.auth?.password, "password", false);
  basic.append(auth);
  const ip = field(basic, t("expected_ip"), exit.expected_ip, "text", false);
  const approval = el("div");
  const approved = toggle(approval, t("approve_ip"), false);
  approval.hidden = true;
  ip.oninput = () => {
    approval.hidden = value(ip) === (exit.expected_ip ?? "");
    if (approved()) approval.querySelector("button").click();
  };
  basic.append(approval);

  const relaySec = el("div", "editor-section");
  const policy = select(relaySec, t("strategy"), selected ? "selected" : ch.transit, [
    ["direct", t("direct")],
    ["follow_default", t("follow_primary")],
    ["selected", t("fallback")],
  ]);
  const box = el("div", "stack");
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
  const limits = pair();
  const k = field(limits, t("candidates"), ch.top_k_candidates, "number");
  k.max = "16";
  const interval = durationField(limits, t, t("interval_short"), ch.ip_check_interval_secs, {
    presets: DURATION_PRESETS.exitCheck,
    min: 5,
    max: 86400,
  });
  relaySec.append(box, limits);

  const sections = [
    section(t("basic"), basic),
    section(
      t("relay_and_check"),
      relaySec,
      Object.assign(
        el("button", "text-action settings-group-action", t("reset_defaults")),
        {
          type: "button",
          onclick: () => {
            k.value = "4";
            interval.setValue(30);
          },
        },
      ),
    ),
  ];
  if (!singleVpn) {
    const accessSec = el("div", "editor-section");
    listen = listenerFields(accessSec, t, ch);
    sections.push(section(t("listen_and_access"), accessSec));
  }
  sections.push(el("div", "settings-note", t(singleVpn ? "vpn_res_exclusive_note" : "verification_hint")));
  m.body.append(...sections);
  m.show();
  if (focus) policy.focus();
}
