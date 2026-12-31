import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync, readdirSync } from "node:fs";
import { SHARED_COPY, createI18n } from "./i18n.js";
import { createBrandMark, icon } from "./icons.js";
import {
  buildEnvCommand,
  buildProxyUrl,
  createDefaultChannelCard,
  createRegionChips,
  createResidentialList,
} from "./channel-views.js";
import {
  buildQuickRuleSpec,
  createConnectionTable,
  createDiagnosticLayers,
  createDiagnosticTimeline,
  createTrafficChart,
  formatFlowRule,
} from "./diag-views.js";
import {
  createNodesView,
  filterNodes,
  formatDwell,
  latencyGradeKey,
} from "./node-views.js";
import {
  BUILTIN_RULE_SETS,
  createRulesView,
  filterRules,
  formatRelativeTime,
  ruleTargetKind,
} from "./rule-views.js";
import { parseSubscriptionQr } from "./qr.js";
import { parseSyncPreview } from "./sync.js";
import { listenerAuth } from "./editors.js";
import { VOBO_DEFAULTS, createWorkspace, parseThresholds, proxyUrl, routeSteps } from "./workspace.js";
import { DURATION_PRESETS, decomposeDuration, formatDuration, uid } from "./forms.js";

const read = name => readFileSync(new URL(name, import.meta.url), "utf8");
const modules = readdirSync(new URL(".", import.meta.url)).filter(file => file.endsWith(".js"));

test("all ESM modules import without a browser", async () => {
  for (const file of modules) await import("./" + file);
});

test("all bilingual pairs, literal UI keys and seven causes resolve in one language without web_* leftovers", () => {
  const i18n = createI18n();
  const changes = [];
  i18n.setLocale("en");
  const off = i18n.onChange(lang => changes.push(lang));
  for (const [key, pair] of Object.entries(SHARED_COPY)) {
    assert.ok(!key.startsWith("web_"), "unexpected web_* key: " + key);
    assert.equal(pair.length, 2, key);
    assert.match(pair[0], /\p{Script=Han}/u, key);
    assert.doesNotMatch(pair[0], /[a-z]/i, key);
    assert.match(pair[1], /[a-z]/i, key);
    assert.doesNotMatch(pair[1], /\p{Script=Han}/u, key);
    assert.equal(i18n.t(key), pair[1]);
  }
  for (const file of modules) {
    const src = read(file);
    assert.doesNotMatch(src, /\bweb_(?:enabled|allow_lan|port|status|copy_manual)\b/, file);
    for (const [, key] of src.matchAll(/\bt\("([^"]+)"\)/g)) {
      assert.ok(Object.hasOwn(SHARED_COPY, key), file + ": " + key);
    }
  }
  for (let i = 1; i <= 7; i++) {
    assert.ok(SHARED_COPY["diag_" + i] && SHARED_COPY["fix_" + i] && SHARED_COPY["diag_layer_" + i]);
  }
  assert.equal(i18n.t("brand"), "Vobo");
  i18n.setLocale("zh-CN");
  for (const [key, pair] of Object.entries(SHARED_COPY)) assert.equal(i18n.t(key), pair[0]);
  assert.equal(i18n.t("brand"), "伏波");
  off();
  i18n.setLocale("auto");
  assert.equal(i18n.getMode(), "system");
  i18n.setLocale("system");
  assert.deepEqual(changes, ["zh-CN"]);
  i18n.destroy();
});

test("CSS imports, delimiters, token references and monochrome color boundaries", () => {
  const files = readdirSync(new URL("./styles/", import.meta.url)).filter(f => f.endsWith(".css"));
  const tokens = read("styles/tokens.css");
  for (const name of ["base.css", ...files.map(f => "styles/" + f)]) {
    if (name !== "base.css") assert.ok(read("base.css").includes(name));
    const css = read(name).replace(/\/\*[\s\S]*?\*\//g, "");
    const stack = [];
    for (const c of css) {
      if ("{([".includes(c)) stack.push(c);
      if ("})]".includes(c)) assert.equal(stack.pop(), { "}": "{", ")": "(", "]": "[" }[c], name);
    }
    assert.deepEqual(stack, [], name);
    if (name !== "styles/tokens.css") assert.doesNotMatch(css, /#[a-f\d]{3,8}\b|(?:rgb|hsl)a?\s*\(/i, name);
    assert.doesNotMatch(css, /gradient\(|box-shadow:|backdrop-filter:/i, name);
    for (const [, token] of css.matchAll(/var\((--[\w-]+)\)/g)) {
      assert.ok(tokens.includes(token + ":"), name + ": " + token);
    }
  }
});

// Only the DOM operations used by these renderers. No browser globals at import time.
class NodeStub {
  constructor(tag) { this.tag = tag; }
  children = [];
  attrs = {};
  dataset = {};
  style = {};
  classList = {
    add: (...names) => {
      const cur = new Set(String(this.className || "").split(/\s+/).filter(Boolean));
      for (const n of names) cur.add(n);
      this.className = [...cur].join(" ");
    },
    toggle: (name, force) => {
      const cur = new Set(String(this.className || "").split(/\s+/).filter(Boolean));
      const next = force === undefined ? !cur.has(name) : Boolean(force);
      if (next) cur.add(name);
      else cur.delete(name);
      this.className = [...cur].join(" ");
    },
  };
  setAttribute(k, v) { this.attrs[k] = String(v); }
  append(...nodes) { this.children.push(...nodes); }
  replaceChildren(...nodes) { this.children = nodes; }
  addEventListener(type, fn) { this[type] = fn; }
  cloneNode() { return Object.assign(new NodeStub(this.tag), this); }
  querySelector(selector) { return this.findClass(selector.slice(1))[0] ?? null; }
  find(tag) {
    return [this, ...this.children.flatMap(child => child instanceof NodeStub ? child.find(tag) : [])]
      .filter(node => node.tag === tag);
  }
  findClass(cls) {
    const has = String(this.className || "").split(/\s+/).includes(cls);
    return [...(has ? [this] : []), ...this.children.flatMap(child => child instanceof NodeStub ? child.findClass(cls) : [])];
  }
}
function mockDocument(ctx) {
  globalThis.document = {
    createElementNS: (_, tag) => new NodeStub(tag),
    createElement: tag => new NodeStub(tag),
  };
  ctx.after(() => { delete globalThis.document; });
}

test("A1 split-fork mark has two exact filled paths and four states; all glyphs are distinct", ctx => {
  mockDocument(ctx);
  const { el, setState } = createBrandMark();
  assert.equal(el.attrs.viewBox, "0 0 64 64");
  assert.equal(el.attrs.fill, "currentColor");
  assert.equal(el.attrs["stroke-width"], undefined);
  assert.equal(el.attrs["data-state"], "idle");
  assert.deepEqual(el.children.map(path => {
    assert.equal(path.tag, "path");
    return [path.attrs["data-part"], path.attrs.d];
  }), [
    ["primary", "M8 27.5H20.136L36.136 11.5H56V20.5H39.864L23.864 36.5H8Z"],
    ["isolated", "M33.182 36.818L39.864 43.5H56V52.5H36.136L26.818 43.182Z"],
  ]);
  for (const state of ["connecting", "active", "degraded"]) {
    setState(state);
    assert.equal(el.attrs["data-state"], state);
  }
  const names = "link unlink refresh activity settings shield globe server sliders plus close copy check alert xCircle clock trash edit console home window info more chevron gauge lock pin search smartphone layers download upload camera arrowRight terminal logout".split(" ");
  assert.equal(new Set(names.map(name => JSON.stringify(icon(name).children))).size, names.length);
});

test("parseSubscriptionQr accepts valid schemes and rejects unsafe schemes", () => {
  assert.deepEqual(parseSubscriptionQr("https://example.com/sub?token=1"), {
    url: "https://example.com/sub?token=1",
  });
  assert.deepEqual(
    parseSubscriptionQr("clash://install-config?url=https%3A%2F%2Fexample.com%2Fprofile.yaml&name=Alpha"),
    { url: "https://example.com/profile.yaml", name: "Alpha" },
  );
  assert.deepEqual(
    parseSubscriptionQr("clashmeta://install-config?url=http%3A%2F%2Fexample.com%2Fc.yaml"),
    { url: "http://example.com/c.yaml" },
  );
  const encoded = Buffer.from("https://example.com/s.yaml", "utf8").toString("base64url");
  assert.deepEqual(parseSubscriptionQr(`sub://${encoded}#Beta%20One`), {
    url: "https://example.com/s.yaml",
    name: "Beta One",
  });
  for (const bad of ["", "javascript:alert(1)", "data:text/plain,hi", "file:///etc/passwd", "ftp://example.com/a", "clash://install-config?url=javascript%3Aalert(1)", "sub://not-a-url"]) {
    assert.throws(() => parseSubscriptionQr(bad), bad);
  }
});

test("overview cards, proxy commands, region grid and residential states", ctx => {
  mockDocument(ctx);
  const t = key => key;
  assert.equal(buildProxyUrl("http", { port: 7890 }), "http://127.0.0.1:7890");
  assert.equal(
    buildEnvCommand({ port: 7890 }, false),
    "export https_proxy=http://127.0.0.1:7890 http_proxy=http://127.0.0.1:7890 all_proxy=socks5://127.0.0.1:7890",
  );
  assert.match(buildEnvCommand({ port: 7890 }, true), /\$env:HTTPS_PROXY=/);

  let selection;
  const chips = createRegionChips({ t, regions: [{ code: "b", name: "B", count: 2 }],
    selected: ["a"], onRegions: next => { selection = next; } });
  chips.children[1].click();
  assert.deepEqual(selection, ["a", "b"]);
  chips.children[0].click();
  assert.deepEqual(selection, []);

  const grid = createRegionChips({
    t,
    grid: true,
    regions: [{ code: "hk", name: "HK", count: 3, best_latency_ms: 42 }],
    selected: [],
    onRegions: () => {},
  });
  assert.equal(grid.className, "region-grid");
  assert.equal(grid.children[1].findClass("region-metric")[0].children[0], "42ms");

  let unpinned = false;
  const defaultCard = createDefaultChannelCard({
    t,
    systemProxy: true,
    channel: {
      id: "default",
      enabled: true,
      mode: "smart",
      port: 7890,
      current_node: "HK 01",
      latency_ms: 46,
      tier: 0,
      protocol: "vless",
      dwell_remaining_secs: 125,
      pinned_node_id: "n1",
    },
    regions: [{ code: "hk", name: "HK", count: 3, best_latency_ms: 46 }],
    onUnpin: () => { unpinned = true; },
  });
  assert.equal(defaultCard.findClass("latency-grade")[0].children[0], "grade_fast");
  defaultCard.findClass("exit-pin-reset")[0].click();
  assert.equal(unpinned, true);
  assert.equal(defaultCard.findClass("card-footer-cta").length, 0);
  assert.equal(defaultCard.findClass("footer-switch").length, 0);
  assert.equal(defaultCard.findClass("scope-dropdown").length, 1);
  assert.equal(defaultCard.findClass("listen-badge").length, 1);

  const stoppedCard = createDefaultChannelCard({
    t,
    coreStopped: true,
    channel: {
      id: "default",
      enabled: true,
      mode: "smart",
      port: 7890,
      current_node: "HK 01",
      latency_ms: 46,
      tier: 0,
    },
  });
  assert.equal(stoppedCard.findClass("exit-node")[0].children[0], "stopped");
  assert.equal(stoppedCard.findClass("latency-split").length, 0);

  const defaultVerifyingCard = createDefaultChannelCard({
    t,
    channel: {
      id: "default",
      enabled: true,
      running: true,
      locked: true,
      locked_reason: null,
      mode: "smart",
      port: 7890,
    },
  });
  assert.equal(defaultVerifyingCard.findClass("exit-node")[0].children[0], "waiting_sample");
  assert.equal(defaultVerifyingCard.findClass("fail-closed")[0].children[0], "testing_nodes");

  const defaultWithSub = createDefaultChannelCard({
    t,
    channel: { id: "default", enabled: true, mode: "smart", port: 7890 },
    subscription: {
      sources: [{ id: "s1", name: "Alpha", node_count: 10, healthy: 8, userinfo: { upload: 1024, download: 1024, total: 8192 } }],
      primary: "s1",
      onPrimary: () => {},
      onRefresh: () => {},
    },
  });
  assert.equal(defaultWithSub.findClass("default-sub-bar").length, 1);
  assert.equal(defaultWithSub.findClass("policy-kv").length, 0);
  assert.equal(defaultWithSub.findClass("text-action").length, 0);
  assert.equal(defaultWithSub.findClass("sub-switcher-static").length, 1);
  assert.equal(defaultWithSub.findClass("sub-switcher").length, 0);
  assert.equal(defaultWithSub.findClass("quota").length, 1);

  const defaultWithMultiSub = createDefaultChannelCard({
    t,
    channel: { id: "default", enabled: true, mode: "smart", port: 7890 },
    subscription: {
      sources: [
        { id: "s1", name: "Alpha", node_count: 10, healthy: 8 },
        { id: "s2", name: "Beta", node_count: 5, healthy: 4 },
      ],
      primary: "s1",
      onPrimary: () => {},
      onRefresh: () => {},
      onAddSubscription: () => {},
      onManageSubscriptions: () => {},
      onEditPolicy: () => {},
    },
  });
  assert.equal(defaultWithMultiSub.findClass("sub-switcher").length, 1);
  assert.equal(defaultWithMultiSub.findClass("sub-switcher-static").length, 0);
  assert.equal(defaultWithMultiSub.findClass("quota").length, 0);
  assert.equal(defaultWithMultiSub.findClass("text-action").length, 2);

  const emptyRes = createResidentialList({ t, channels: [], onAdd: () => {} });
  assert.equal(emptyRes.findClass("residential-empty-inner").length, 1);
  assert.equal(emptyRes.findClass("res-empty-label").length, 1);

  const multiRes = createResidentialList({
    t,
    channels: [
      { id: "r1", name: "A", enabled: true, running: false, locked: true, locked_reason: "ip_drift", port: 7898, steps: [{ label: "relay", failed: true }] },
      { id: "r2", name: "B", enabled: true, running: true, locked: false, port: 7899, latency_ms: 88 },
      { id: "r3", name: "C", enabled: true, running: true, locked: true, port: 7900, steps: [{ label: "relay", failed: false }, { label: "exit", failed: false }] },
    ],
    onVerify: () => {},
    onApprove: () => {},
  });
  assert.equal(multiRes.dataset.count, "multi");
  const strip = multiRes.children[0].children[1];
  assert.equal(strip.hidden, false);
  assert.equal(strip.children[0].children[0], "relay ×");
  assert.equal(strip.children.at(-1).children[0], "reason_ip_drift");
  assert.equal(multiRes.children[0].findClass("fail-closed")[0].children[0], "flow_intercepted");
  assert.equal(multiRes.children[1].children[1].hidden, false);
  assert.equal(multiRes.findClass("res-quick-actions")[0].find("button").length, 2);
  const verifyPill = multiRes.children[2].findClass("fail-closed")[0];
  assert.match(verifyPill.className, /is-warn/);
  assert.equal(verifyPill.children[0], "verifying");
  assert.equal(multiRes.children[2].children[1].findClass("fail-closed").length, 0);
  assert.equal(multiRes.children[2].children[1].findClass("flow-verifying-hint")[0].children[0], "verifying_hint");

  const stoppedRes = createResidentialList({
    t,
    coreStopped: true,
    channels: [{ id: "r2", name: "B", enabled: true, running: true, locked: false, port: 7899, latency_ms: 88 }],
  });
  assert.equal(stoppedRes.findClass("latency-badge")[0].children[0], "—");
  assert.equal(stoppedRes.children[0].children[1].hidden, true);
});

test("nodes and rules views filter cleanly and default rules fold is collapsed", ctx => {
  mockDocument(ctx);
  const t = key => key;
  assert.equal(latencyGradeKey(0), "grade_fast");
  assert.equal(latencyGradeKey(1), "grade_good");
  assert.equal(latencyGradeKey(2), "grade_slow");
  assert.equal(latencyGradeKey(3), "grade_high");
  assert.equal(formatDwell(t, 0), "dwell_stable");
  assert.equal(formatDwell(t, 125), "2m 05s");

  const nodes = [
    { id: "1", name: "HK Alpha", region: "hk", region_name: "HK", protocol: "vless", multiplier: 1, latency_ms: 40, tier: 0, cooldown_remaining_secs: 0, selected: true },
    { id: "2", name: "JP Beta", region: "jp", region_name: "JP", protocol: "trojan", multiplier: 1.5, latency_ms: 280, tier: 2, cooldown_remaining_secs: 45 },
  ];
  assert.equal(filterNodes(nodes, { filter: "fast" }).length, 1);
  assert.equal(filterNodes(nodes, { filter: "cooldown" }).length, 1);
  assert.equal(filterNodes(nodes, { query: "trojan" }).length, 1);
  const nodesView = createNodesView({ t, status: { default_channel: { current_node: "HK Alpha" } }, nodes, onPin: () => {} });
  assert.equal(nodesView.find("table").length, 1);
  assert.equal(nodesView.find("col").length, 6);
  assert.equal(nodesView.findClass("selection-strip-main").length, 1);
  assert.equal(nodesView.findClass("narrow-row").length, 2);
  const tableRows = nodesView.find("tbody")[0].find("tr");
  assert.equal(tableRows[0].find("button")[0].disabled, false);
  assert.equal(tableRows[0].findClass("pin-btn")[0].attrs["aria-pressed"], "false");
  assert.equal(tableRows[1].find("button")[0].disabled, true);

  assert.equal(BUILTIN_RULE_SETS.length, 5);
  assert.equal(ruleTargetKind({ residential: "r1" }), "residential");
  assert.equal(formatRelativeTime(t, null), "rules_updated_builtin");
  assert.equal(formatRelativeTime(t, 1000, 1030), "just_now");
  const rules = [
    { id: "a", enabled: true, match_type: "domain_suffix", pattern: "example.com", target: { residential: "r1" }, remark: "work" },
    { id: "b", enabled: true, match_type: "ip_cidr", pattern: "192.0.2.0/24", target: "direct", remark: "" },
  ];
  assert.equal(filterRules(rules, { action: "residential", channels: [{ id: "r1", name: "Home" }] }).length, 1);
  assert.equal(filterRules(rules, { query: "home", channels: [{ id: "r1", name: "Home" }] }).length, 1);
  let nextFallback = null;
  const rulesView = createRulesView({
    t,
    config: {
      default_channel: { fallback_policy: "default_proxy" },
      rules,
      residential_channels: [{ id: "r1", name: "Home" }],
    },
    status: {},
    onFallbackPolicy: (v) => { nextFallback = v; },
  });
  const fold = rulesView.find("details")[0];
  assert.equal(fold.open, false);
  const fallbackSeg = rulesView.findClass("fallback-seg")[0];
  assert.equal(fallbackSeg.children.length, 2);
  assert.equal(fallbackSeg.children[0].attrs["aria-pressed"], "true");
  assert.equal(fallbackSeg.children[1].attrs["aria-pressed"], "false");
  fallbackSeg.children[1].click();
  assert.equal(nextFallback, "direct");
  const directRulesView = createRulesView({
    t,
    config: { default_channel: { fallback_policy: "direct" }, rules, residential_channels: [] },
    status: {},
  });
  assert.equal(directRulesView.findClass("fallback-bar-hint")[0].children[0], "builtin_direct_hint");
  const builtinCells = rulesView.findClass("builtin-rule-cell");
  assert.equal(builtinCells.length, 5);
  assert.equal(builtinCells[0].title, "geosite-private");
  assert.equal(builtinCells[0].findClass("builtin-rule-name")[0].children[0], "builtin_rs_private_domain");
  assert.equal(rulesView.findClass("builtin-source-desc")[0].children[0], "rules_source_desc");
  assert.equal(rulesView.findClass("builtin-preview-pill").length, 5);
  assert.equal(rulesView.findClass("builtin-preview-counts").length, 1);
});

test("bounded traffic plot, 7-layer diagnostics, individual disconnect and timeline", ctx => {
  mockDocument(ctx);
  const t = key => key;
  const healthyLayers = createDiagnosticLayers({ t, diagnostic: null });
  assert.equal(healthyLayers.findClass("diag-layer-cell").length, 7);
  assert.match(healthyLayers.className, /is-healthy/);
  assert.equal(healthyLayers.findClass("diag-layer-summary").length, 0);
  const layers = createDiagnosticLayers({ t, diagnostic: { layer: "ip_drift", action: "verify" } });
  assert.equal(layers.findClass("diag-layer-cell").length, 7);
  assert.match(layers.findClass("diag-layer-cell")[5].className, /is-bad/);
  assert.equal(layers.findClass("diag-layer-summary").length, 1);

  const chart = createTrafficChart({ t, capacity: 2 });
  for (const up of [100, 1, 2]) chart.update({ up, down: 4, uploadTotal: 10, downloadTotal: 20 });
  const lines = chart.el.find("polyline");
  assert.deepEqual(lines.map(line => line.attrs.points), ["0,16 600,16", "0,100 600,72"]);
  const sampled = createTrafficChart({ t });
  sampled.update({ timestamp: 1, up: 2, down: 4 });
  sampled.update({ timestamp: 3, up: 2, down: 4 });
  assert.equal(sampled.el.find("span")[2].children[0], "total ≈ 8 B");
  let stopped;
  const hashId = "n" + "a".repeat(64);
  assert.equal(formatFlowRule(t, { rule: "RuleSet", rule_payload: "geoip-cn" }), "builtin_rs_cn_ip");
  assert.equal(formatFlowRule(t, { rule: "RuleSet", rulePayload: "geosite-geolocation-!cn" }), "builtin_rs_non_cn_domain");
  assert.equal(formatFlowRule(t, { rule: "Match" }), "rule_match_fallback");
  assert.equal(formatFlowRule(t, { rule: "DomainSuffix", rule_payload: "example.com" }), "rule_custom_match · example.com");
  assert.deepEqual(buildQuickRuleSpec({ metadata: { host: "WX.Example.COM." } }), {
    match_type: "domain_suffix",
    pattern: "wx.example.com",
  });
  assert.deepEqual(buildQuickRuleSpec({ metadata: { destinationIP: "203.0.113.5" } }), {
    match_type: "ip_cidr",
    pattern: "203.0.113.5/32",
  });
  assert.deepEqual(buildQuickRuleSpec({ metadata: { destinationIP: "2001:db8::1" } }), {
    match_type: "ip_cidr",
    pattern: "2001:db8::1/128",
  });
  assert.equal(buildQuickRuleSpec({ metadata: {} }), null);

  const table = createConnectionTable({ t, connections: [{ id: "one", chains: [hashId, "default"] }, { id: "two" }],
    onDisconnect: id => { stopped = id; } });
  const flowMeta = table.findClass("narrow-flow-meta")[0];
  assert.equal(flowMeta.findClass("meta-sep").length, 0);
  assert.equal(flowMeta.children[0].children[0], "…aaaaaa → default_channel");
  table.find("button")[1].click();
  assert.equal(stopped, "two");
  const quickTable = createConnectionTable({
    t,
    connections: [{ id: "q1", rule: "RuleSet", rule_payload: "geoip-cn", chains: ["DIRECT"], metadata: { host: "example.com" } }],
    onDisconnect: () => {},
    onQuickRule: () => {},
  });
  assert.equal(quickTable.findClass("flow-rule-pill")[0].children[0], "builtin_rs_cn_ip");
  assert.equal(quickTable.findClass("flow-actions").length, 1);
  const list = createDiagnosticTimeline({ t, events: [{ layer: "ip_drift", time: "12:00" }] });
  assert.equal(list.find("div")[0].children[0], "diag_6 · fix_6");
});

test("LAN cannot open without access control and credentials are URL encoded", () => {
  const t = k => k;
  assert.throws(() => listenerAuth("", "", true, " ", t), /access_hint/);
  assert.throws(() => listenerAuth("a:b", "x", true, "", t), /invalid/);
  assert.deepEqual(listenerAuth("", "", true, "192.0.2.0/24, 203.0.113.9/32", t).allowed_ips, ["192.0.2.0/24", "203.0.113.9/32"]);
  const channel = listenerAuth("a@b", "a/b?", false, "", t);
  assert.equal(proxyUrl({ ...channel, port: 17890 }), "socks5://a%40b:a%2Fb%3F@127.0.0.1:17890");
  assert.deepEqual(parseThresholds("120, 250，500", t), [120, 250, 500]);
  assert.throws(() => parseThresholds("250, 120", t), /invalid/);
  assert.throws(() => parseThresholds("", t), /invalid/);
  const a = uid(), b = uid();
  assert.match(a, /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
  assert.notEqual(a, b);
});

test("failed hop comes only from the reported cause", () => {
  for (const [layer, failures] of [["transit", [true, false]], ["residential", [false, true]], ["ip_drift", [false, true]], ["network", [false, false]]]) {
    assert.deepEqual(routeSteps(k => k, { locked: true }, { layer }).map(s => s.failed), failures);
  }
  assert.deepEqual(routeSteps(k => k, { locked: true, locked_reason: "residential" }, { layer: "transit" }).map(s => s.failed), [false, true]);
});

test("shared views never interpret a subscription name as markup", ctx => {
  mockDocument(ctx);
  const name = "<img src=x onerror=alert(1)>";
  const list = createResidentialList({ t: k => k, channels: [{ name, port: 17890 }] });
  assert.equal(list.find("button")[0].children[0], name);
  for (const file of modules) assert.doesNotMatch(read(file), /innerHTML|insertAdjacentHTML/);
});

test("duration helpers, presets and VOBO_DEFAULTS stay consistent", () => {
  const t = k => k;
  assert.equal(formatDuration(t, 0), "manual_only");
  assert.equal(formatDuration(t, 0, { zeroLabel: t("disabled_short") }), "disabled_short");
  assert.equal(formatDuration(t, 30), "30 sec");
  assert.equal(formatDuration(t, 300), "5 minutes_unit");
  assert.equal(formatDuration(t, 43200), "12 hours");
  assert.equal(formatDuration(t, 86400), "1 days_unit");
  assert.equal(formatDuration(t, 90), "90 sec");

  assert.deepEqual(decomposeDuration(86400), { amount: 1, unit: "d" });
  assert.deepEqual(decomposeDuration(7200), { amount: 2, unit: "h" });
  assert.deepEqual(decomposeDuration(180), { amount: 3, unit: "m" });
  assert.deepEqual(decomposeDuration(90), { amount: 90, unit: "s" });

  for (const [name, list] of Object.entries(DURATION_PRESETS)) {
    assert.ok(list.length >= 3, name);
    for (let i = 1; i < list.length; i++) {
      assert.ok(list[i] > list[i - 1], `${name}[${i}] not strictly ascending`);
    }
  }

  assert.equal(VOBO_DEFAULTS.listen_port, 7890);
  assert.equal(VOBO_DEFAULTS.take_system_proxy, true);
  assert.equal(VOBO_DEFAULTS.fallback_policy, "default_proxy");
  assert.equal(VOBO_DEFAULTS.rule_update_interval_secs, 86400);
  assert.equal(VOBO_DEFAULTS.sample_interval_secs, 60);
  assert.deepEqual(VOBO_DEFAULTS.latency_thresholds_ms, [300, 600, 1200]);
  assert.equal(VOBO_DEFAULTS.degrade_confirm_count, 2);
  assert.equal(VOBO_DEFAULTS.min_dwell_secs, 300);
  assert.equal(VOBO_DEFAULTS.circuit_breaker_base_secs, 120);
});

test("parseSyncPreview recognizes plain share code, raw JSON, encrypted bundle and rejects junk", () => {
  const sample = {
    subscriptions: [{ id: "s1", name: "主力订阅", url: "https://example.com/sub" }],
    residential_channels: [{ id: "r1", name: "家宽一" }],
    rules: [{ id: "u1", pattern: "example.com" }],
  };
  const b64 = Buffer.from(JSON.stringify(sample), "utf8").toString("base64url");
  const plain = parseSyncPreview(`  vobo://sync/v1/${b64}\n`);
  assert.equal(plain.kind, "plain");
  assert.equal(plain.subs, 1);
  assert.deepEqual(plain.subNames, ["主力订阅"]);
  assert.equal(plain.res, 1);
  assert.equal(plain.rules, 1);

  const fromJson = parseSyncPreview(JSON.stringify(sample));
  assert.equal(fromJson.kind, "plain");
  assert.equal(fromJson.subs, 1);

  assert.equal(parseSyncPreview("vobo-sync:v1:" + "A".repeat(48)).kind, "encrypted");
  assert.equal(parseSyncPreview("").kind, "empty");
  assert.equal(parseSyncPreview("not-a-sync-code").kind, "invalid");
  assert.equal(parseSyncPreview('{"hello":"world"}').kind, "invalid");
});

test("unified overview hides local ports in single_vpn mode and shows scope badges on both platforms", ctx => {
  mockDocument(ctx);
  const t = k => k;
  const toggled = [];

  const defaultActiveCard = createDefaultChannelCard({
    t,
    channel: { id: "default", mode: "smart", port: 7890, enabled: true, running: true, current_node: "SG-01", latency_ms: 42 },
    singleVpn: true,
    regions: [{ code: "SG", name: "Singapore", count: 5, best_latency_ms: 42 }],
    onToggle: () => toggled.push("default"),
  });
  const defaultActiveJson = JSON.stringify(defaultActiveCard);
  assert.ok(!defaultActiveJson.includes(":7890"), "mobile single_vpn must not render local default port");
  assert.ok(defaultActiveJson.includes("default-card-body"), "must use shared default-card-body padding wrapper");
  assert.ok(defaultActiveJson.includes("vpn_exit_title"));
  assert.ok(!defaultActiveJson.includes('"card-body"'));

  const findByClass = (node, cls) => {
    if (!node || typeof node !== "object") return [];
    const self = typeof node.className === "string" && node.className.split(/\s+/).includes(cls) ? [node] : [];
    const kids = (node.children ?? []).flatMap(child => findByClass(child, cls));
    return [...self, ...kids];
  };

  const relayCard = createDefaultChannelCard({
    t,
    channel: { id: "default", mode: "smart", port: 7890, enabled: false, running: false },
    singleVpn: true,
    relayRole: "relay",
    regions: [{ code: "HK", name: "Hong Kong", count: 5, best_latency_ms: 60 }],
    onMode: () => toggled.push("mode"),
    onToggle: () => toggled.push("relay"),
  });
  const relayJson = JSON.stringify(relayCard);
  assert.ok(relayJson.includes("vpn_relay_base"));
  const relayModeSeg = findByClass(relayCard, "default-mode-seg")[0];
  assert.ok(relayModeSeg, "relay role keeps default mode switcher to avoid layout jump");
  assert.equal(relayModeSeg.children.length, 3);
  assert.ok(relayModeSeg.children.every(btn => btn.disabled === true), "relay role disables mode buttons");
  assert.ok(relayJson.includes("region-grid"), "relay role keeps region selector");

  const directCard = createDefaultChannelCard({
    t,
    channel: { id: "default", mode: "smart", port: 7890, enabled: false, running: false, pending: true },
    singleVpn: true,
    relayRole: "direct",
    regions: [{ code: "HK", name: "Hong Kong", count: 5, best_latency_ms: 60 }],
    onMode: () => toggled.push("mode"),
    onToggle: () => toggled.push("direct"),
  });
  const directJson = JSON.stringify(directCard);
  assert.ok(directJson.includes("vpn_direct_no_relay"));
  assert.ok(directJson.includes("vpn_direct_exit"));
  const directModeSeg = findByClass(directCard, "default-mode-seg")[0];
  assert.ok(directModeSeg, "direct role keeps default mode switcher to avoid layout jump");
  assert.ok(directModeSeg.children.every(btn => btn.disabled === true), "direct role disables mode buttons");
  assert.ok(findByClass(directCard, "switch")[0]?.disabled === true, "pending state disables default switch");
  assert.ok(!directJson.includes("region-grid"), "direct residential omits region selector");

  const mobileRes = createResidentialList({
    t,
    singleVpn: true,
    channels: [
      { id: "r1", name: "US Home", port: 7898, transit: "follow_default", enabled: true, running: false, pending: true, latency_ms: null, current_node: "HK-01" },
      { id: "r2", name: "UK Direct", port: 7899, transit: "direct", enabled: false, running: false },
    ],
    onToggle: (id, next) => toggled.push([id, next]),
  });
  const resSwitches = findByClass(mobileRes, "switch");
  assert.equal(resSwitches[0]?.disabled, true, "pending state disables residential switch");
  assert.equal(resSwitches[1]?.disabled, false, "idle residential switch stays clickable for one-tap swap");
  const mobileResJson = JSON.stringify(mobileRes);
  assert.ok(!mobileResJson.includes(":7898"), "mobile single_vpn must not render local residential port");
  assert.ok(!mobileResJson.includes(":7899"), "mobile single_vpn must not render local residential port");
  assert.ok(mobileResJson.includes("vpn_exit_title"), "active single_vpn residential shows exit badge even while connecting");
  assert.ok(mobileResJson.includes("vpn_direct_exit"));

  const deskCard = createDefaultChannelCard({
    t,
    channel: { id: "default", mode: "smart", port: 7890, enabled: true, running: true, take_system_proxy: true },
    systemProxy: true,
    systemProxyActive: true,
  });
  assert.ok(JSON.stringify(deskCard).includes("scope_sysproxy_active"));
  const deskPortOnly = createDefaultChannelCard({
    t,
    channel: { id: "default", mode: "smart", port: 7890, enabled: false, running: false, take_system_proxy: false },
    systemProxy: true,
    systemProxyActive: false,
  });
  assert.ok(JSON.stringify(deskPortOnly).includes("access_port_only"));

  const deskRes = createResidentialList({
    t,
    channels: [{ id: "r1", name: "US Home", port: 7898, ruleCount: 2, enabled: true, running: true }],
  });
  assert.ok(JSON.stringify(deskRes).includes("scope_port_and 2 scope_rules_unit"));
});

test("dwell ticks keep the workspace and node table intact; fresh samples invalidate rows", async ctx => {
  mockDocument(ctx);
  const root = new NodeStub("main");
  const status = (secs, revision = 1) => ({
    state: "running", sample_revision: revision,
    default_channel: { running: true, current_node: "HK", dwell_remaining_secs: secs, cooldown_count: 0 },
  });
  let accept;
  let reads = 0;
  const app = await createWorkspace({
    root, t: k => k, systemProxy: true,
    transport: {
      onStatus(cb) { accept = cb; },
      getConfig: () => ({
        default_channel: { enabled: true, port: 7890, mode: "smart" },
        subscriptions: [{ id: "s", name: "Example", enabled: true }],
      }),
      getStatus: () => status(62),
      nodes() {
        reads++;
        return [{ id: "a", name: "HK", latency_ms: 80 }, { id: "b", name: "JP", latency_ms: 90 + reads }];
      },
    },
  });
  ctx.after(() => app.destroy());
  const card = root.querySelector(".default-card");
  accept(status(61));
  assert.equal(root.querySelector(".default-card"), card);
  assert.equal(root.querySelector(".dwell-remaining").textContent, "dwell_label 1m 01s");
  root.findClass("panel-tab")[1].click();
  await new Promise(resolve => setImmediate(resolve));
  const table = root.querySelector(".nodes-table");
  assert.ok(table);
  accept(status(60));
  accept(status(59));
  assert.equal(root.querySelector(".nodes-table"), table);
  assert.equal(root.querySelector(".dwell-remaining").textContent, "59s");
  assert.equal(reads, 1);
  accept(status(58, 2));
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(reads, 2);
  assert.notEqual(root.querySelector(".nodes-table"), table);
});

test("traffic history paints once while retaining exact and estimated totals", ctx => {
  mockDocument(ctx);
  const t = k => k;
  const batch = createTrafficChart({ t });
  const single = createTrafficChart({ t });
  const polygon = batch.el.find("polygon")[0];
  const paint = ctx.mock.method(polygon, "setAttribute");
  const samples = Array.from({ length: 60 }, (_, i) => ({
    timestamp: i * 2, up: i, down: i + 1,
    upload_total: i === 30 ? 100 : null, downloadTotal: i * 100,
  }));
  for (const sample of samples) single.update(sample);
  batch.updateBatch(samples);
  batch.updateBatch([]);
  assert.equal(paint.mock.callCount(), 1);
  assert.equal(JSON.stringify(batch.el), JSON.stringify(single.el));
});

test("diagnostics coalesces tab changes, retries failures and pauses in the background", async ctx => {
  const { diagnostics } = await import("./diagnostics.js");
  mockDocument(ctx);
  ctx.mock.timers.enable({ apis: ["setTimeout"] });
  globalThis.window = new EventTarget();
  ctx.after(() => { delete globalThis.window; });
  globalThis.document = Object.assign(new EventTarget(), document, {
    body: new NodeStub("body"),
    createElement(tag) {
      const node = new NodeStub(tag);
      node.classList.remove = name => node.classList.toggle(name, false);
      if (tag === "dialog") node.showModal = () => { node.open = true; };
      return node;
    },
  });
  const calls = [];
  const first = Promise.withResolvers();
  const delayed = Promise.withResolvers();
  const pending = [first, delayed];
  const flush = () => new Promise(resolve => setImmediate(resolve));
  const visible = value => {
    document.hidden = !value;
    document.dispatchEvent(new Event("visibilitychange"));
  };
  let failed = false;
  diagnostics(k => k, {
    traffic() { calls.push("traffic"); return []; },
    flows() { calls.push("flows"); return pending.shift()?.promise ?? []; },
    logs() {
      calls.push("logs");
      if (!failed) { failed = true; throw Error("offline"); }
      return [{ timestamp: 1, message: "ready" }];
    },
  }, [], action => action());
  const dialog = document.body.find("dialog")[0];
  const [connections, logs, timeline] = dialog.findClass("diag-tabs")[0].children;
  const error = dialog.findClass("feedback")[0];
  logs.click();
  timeline.click();
  logs.click();
  assert.deepEqual(calls.splice(0), ["traffic", "flows"]);
  first.reject(Error("stale"));
  await flush();
  assert.deepEqual(calls.splice(0), ["logs"]);
  assert.match(error.textContent, /offline/);
  assert.doesNotMatch(error.textContent, /stale/);
  ctx.mock.timers.tick(1500);
  await flush();
  assert.deepEqual(calls.splice(0), ["traffic", "logs"]);
  assert.equal(error.textContent, "");
  assert.match(dialog.find("pre")[0].children[0], /ready/);

  timeline.click();
  await flush();
  ctx.mock.timers.tick(1500);
  await flush();
  assert.deepEqual(calls.splice(0), ["traffic"]);
  connections.click();
  assert.deepEqual(calls.splice(0), ["flows"]);
  visible(false);
  ctx.mock.timers.tick(6000);
  assert.deepEqual(calls, []);
  visible(true);
  assert.deepEqual(calls, []);
  delayed.reject(Error("stale"));
  await flush();
  assert.deepEqual(calls.splice(0), ["traffic", "flows"]);
  assert.equal(error.textContent, "");

  ctx.mock.timers.tick(1500);
  assert.deepEqual(calls.splice(0), ["traffic", "flows"]);
  dialog.close();
  await flush();
  visible(false);
  visible(true);
  ctx.mock.timers.tick(6000);
  assert.deepEqual(calls, []);
});

test("desktop switches stay synchronized when core is stopped", async ctx => {
  mockDocument(ctx);
  const root = new NodeStub("main");
  let cfg = {
    default_channel: { enabled: true, port: 7890, mode: "smart", take_system_proxy: true, fallback_policy: "default_proxy" },
    subscriptions: [{ id: "s", name: "Example", enabled: true }],
    residential_channels: [],
    rules: [],
  };
  let st = { state: "stopped", default_channel: { running: false }, system_proxy: { active: false } };
  let starts = 0;
  let applies = 0;
  let pushStatus;
  const app = await createWorkspace({
    root,
    t: (k) => k,
    systemProxy: true,
    transport: {
      onStatus(cb) { pushStatus = cb; },
      getConfig: () => structuredClone(cfg),
      getStatus: () => structuredClone(st),
      applyConfig(next) {
        applies++;
        cfg = structuredClone(next);
        st = cfg.default_channel.enabled
          ? { state: "running", default_channel: { running: true }, system_proxy: { active: Boolean(cfg.default_channel.take_system_proxy) } }
          : { state: "stopped", default_channel: { running: false }, system_proxy: { active: false } };
        pushStatus?.(structuredClone(st));
      },
      start() {
        starts++;
        st = { state: "running", default_channel: { running: true }, system_proxy: { active: true } };
      },
      stop() {
        st = { state: "stopped", default_channel: { running: false }, system_proxy: { active: false } };
      },
    },
  });
  ctx.after(() => app.destroy());
  // Even though cfg.default_channel.enabled is true, core is stopped so switch renders unchecked.
  const sw = root.findClass("switch")[0];
  assert.equal(sw.attrs["aria-checked"], "false");
  // Clicking the switch resumes via start() rather than flipping enabled to false.
  sw.click();
  await new Promise((r) => setImmediate(r));
  assert.equal(starts, 1);
  assert.equal(applies, 0);
  assert.equal(root.findClass("switch")[0].attrs["aria-checked"], "true");

  // Clicking the switch again turns default channel off cleanly.
  root.findClass("switch")[0].click();
  await new Promise((r) => setImmediate(r));
  assert.equal(applies, 1);
  assert.equal(cfg.default_channel.enabled, false);
  assert.equal(root.findClass("switch")[0].attrs["aria-checked"], "false");

  // If all channels are disabled while stopped, toggleCore enables default_channel.
  await app.toggleCore();
  assert.equal(applies, 2);
  assert.equal(cfg.default_channel.enabled, true);
  assert.equal(root.findClass("switch")[0].attrs["aria-checked"], "true");
});
