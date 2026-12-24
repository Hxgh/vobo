import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync, readdirSync } from "node:fs";
import { SHARED_COPY, createI18n } from "./i18n.js";
import { createTrigram, icon } from "./icons.js";
import { createResidentialList, createRegionChips } from "./channel-views.js";
import { createTrafficChart, createConnectionTable, createDiagnosticTimeline } from "./diag-views.js";

const read = name => readFileSync(new URL(name, import.meta.url), "utf8");
const modules = readdirSync(new URL(".", import.meta.url)).filter(file => file.endsWith(".js"));

test("all ESM modules import without a browser", async () => {
  for (const file of modules) await import("./" + file);
});

test("all bilingual pairs, literal UI keys and seven causes resolve in one language", () => {
  const i18n = createI18n();
  const changes = [];
  i18n.setLocale("en");
  const off = i18n.onChange(lang => changes.push(lang));
  for (const [key, pair] of Object.entries(SHARED_COPY)) {
    assert.equal(pair.length, 2, key);
    assert.match(pair[0], /\p{Script=Han}/u, key);
    assert.doesNotMatch(pair[0], /[a-z]/i, key);
    assert.match(pair[1], /[a-z]/i, key);
    assert.doesNotMatch(pair[1], /\p{Script=Han}/u, key);
    assert.equal(i18n.t(key), pair[1]);
  }
  for (const file of modules) {
    for (const [, key] of read(file).matchAll(/\bt\("([^"]+)"\)/g)) {
      assert.ok(Object.hasOwn(SHARED_COPY, key), file + ": " + key);
    }
  }
  for (let i = 1; i <= 7; i++) {
    assert.ok(SHARED_COPY["diag_" + i] && SHARED_COPY["fix_" + i]);
  }
  assert.equal(i18n.t("brand"), "Zelu");
  i18n.setLocale("zh-CN");
  for (const [key, pair] of Object.entries(SHARED_COPY)) assert.equal(i18n.t(key), pair[0]);
  assert.equal(i18n.t("brand"), "择流");
  off();
  i18n.setLocale("auto");
  assert.deepEqual(changes, ["zh-CN"]);
  i18n.destroy();
});

test("CSS imports, delimiters, token references and color boundaries", () => {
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
    if (name !== "styles/tokens.css") assert.doesNotMatch(css, /#[a-f\d]{3,8}\b|(?:rgb|hsl)a?\s*\(/i);
    assert.doesNotMatch(css, /gradient\(|box-shadow:|backdrop-filter:/i);
    for (const [, token] of css.matchAll(/var\((--[\w-]+)\)/g)) {
      assert.ok(tokens.includes(token + ":"), token);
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
  setAttribute(k, v) { this.attrs[k] = String(v); }
  append(...nodes) { this.children.push(...nodes); }
  replaceChildren(...nodes) { this.children = nodes; }
  addEventListener(type, fn) { this[type] = fn; }
  cloneNode() { return Object.assign(new NodeStub(this.tag), this); }
  find(tag) {
    return [this, ...this.children.flatMap(child => child instanceof NodeStub ? child.find(tag) : [])]
      .filter(node => node.tag === tag);
  }
}
function mockDocument(ctx) {
  globalThis.document = {
    createElementNS: (_, tag) => new NodeStub(tag),
    createElement: tag => new NodeStub(tag),
  };
  ctx.after(() => { delete globalThis.document; });
}

test("Kan mark has five exact rectangles and three states; all glyphs are distinct", ctx => {
  mockDocument(ctx);
  const { el, setState } = createTrigram();
  assert.equal(el.attrs.viewBox, "0 0 64 64");
  assert.equal(el.attrs["data-state"], "idle");
  assert.deepEqual(el.children.map(rect => {
    assert.equal(rect.tag, "rect");
    assert.equal(rect.attrs.rx, undefined);
    return ["x", "y", "width", "height"].map(k => Number(rect.attrs[k]));
  }), [[8,9,20,10], [36,9,20,10], [8,27,48,10], [8,45,20,10], [36,45,20,10]]);
  for (const state of ["connecting", "active"]) {
    setState(state);
    assert.equal(el.attrs["data-state"], state);
  }
  const names = "link unlink refresh activity settings shield globe server sliders plus close copy check alert xCircle clock trash edit console home window info more chevron gauge lock search smartphone layers".split(" ");
  assert.equal(new Set(names.map(name => JSON.stringify(icon(name).children))).size, names.length);
});

test("region toggles preserve selections and locked routes stay visible", ctx => {
  mockDocument(ctx);
  const t = key => key;
  let selection;
  const chips = createRegionChips({ t, regions: [{ code: "b", name: "B", count: 2 }],
    selected: ["a"], onRegions: next => { selection = next; } });
  chips.children[1].click();
  assert.deepEqual(selection, ["a", "b"]);
  chips.children[0].click();
  assert.deepEqual(selection, []);
  const list = createResidentialList({ t, channels: [{ name: "A", locked: true, port: 7898,
    steps: [{ label: "relay", failed: true }] }] });
  const strip = list.children[0].children[1];
  assert.equal(strip.hidden, false);
  assert.equal(strip.children[0].children[0], "relay ×");
  assert.equal(strip.children.at(-1).children[0], "fail_closed");
});

test("bounded traffic plot, individual disconnect and diagnostic advice", ctx => {
  mockDocument(ctx);
  const t = key => key;
  const chart = createTrafficChart({ t, capacity: 2 });
  for (const up of [100, 1, 2]) chart.update({ up, down: 4, uploadTotal: 10, downloadTotal: 20 });
  const lines = chart.el.find("polyline");
  assert.deepEqual(lines.map(line => line.attrs.points), ["0,2 600,2", "0,104 600,70"]);
  const sampled = createTrafficChart({ t });
  sampled.update({ timestamp: 1, up: 2, down: 4 });
  sampled.update({ timestamp: 3, up: 2, down: 4 });
  assert.equal(sampled.el.find("span")[1].children[0], "total ≈ 8 B");
  let stopped;
  const table = createConnectionTable({ t, connections: [{ id: "one" }, { id: "two" }],
    onDisconnect: id => { stopped = id; } });
  table.find("button")[1].click();
  assert.equal(stopped, "two");
  const list = createDiagnosticTimeline({ t, events: [{ layer: "ip_drift", time: "12:00" }] });
  assert.equal(list.find("div")[0].children[0], "diag_6 · fix_6");
});

import { listenerAuth } from "./editors.js";
import { proxyUrl, routeSteps } from "./workspace.js";
test("LAN cannot open without access control and credentials are URL encoded",()=>{
  const t=k=>k;
  assert.throws(()=>listenerAuth("","",true," ",t),/access_hint/);
  assert.throws(()=>listenerAuth("a:b","x",true,"",t),/invalid/);
  assert.deepEqual(listenerAuth("","",true,"192.0.2.0/24, 203.0.113.9/32",t).allowed_ips,["192.0.2.0/24","203.0.113.9/32"]);
  const channel=listenerAuth("a@b","a/b?",false,"",t);
  assert.equal(proxyUrl({...channel,port:17890}),"socks5://a%40b:a%2Fb%3F@127.0.0.1:17890");
});
test("failed hop comes only from the reported cause",()=>{
  for(const [layer,failures] of [["transit",[true,false]],["residential",[false,true]],["ip_drift",[false,true]],["network",[false,false]]]){
    assert.deepEqual(routeSteps(k=>k,{locked:true},{layer}).map(s=>s.failed),failures);
  }
});
test("shared views never interpret a subscription name as markup",ctx=>{
  mockDocument(ctx);
  const name="<img src=x onerror=alert(1)>";
  const list=createResidentialList({t:k=>k,channels:[{name,port:17890}]});
  assert.equal(list.find("button")[0].children[0],name);
  for(const file of modules)assert.doesNotMatch(read(file),/innerHTML|insertAdjacentHTML/);
});
