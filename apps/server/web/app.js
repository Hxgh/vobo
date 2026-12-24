import { createWorkspace } from "./ui/workspace.js";
import { SHARED_COPY } from "./ui/i18n.js";
import { createTrigram } from "./ui/icons.js";

const $ = selector => document.querySelector(selector);
const mark = createTrigram();
$("header").prepend(mark.el);
const notice = message => { $("#notice").textContent = message; };

let workspace, lastConfig, lastStatus;
function signedIn(username) {
  workspace?.destroy();
  workspace = null;
  lastConfig = lastStatus = null;
  for (const dialog of document.querySelectorAll("dialog[open]")) dialog.close();
  $("#views").replaceChildren();
  $("#state").textContent = $("#versions").textContent = "";
  $("#toggle").disabled = $("#diagnostics").disabled = true;
  $("#user").textContent = username || "";
  $("main").hidden = $("nav").hidden = !username;
  $("#login").hidden = !!username;
  $("#password").hidden = true;
  $("#password").reset();
  if (!username) mark.setState("idle");
}

export async function request(path, method = "GET", data) {
  const response = await fetch("/api/" + path, {
    method, credentials: "same-origin",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(data),
  });
  if (response.status === 204) return;
  const result = await response.json();
  if (!response.ok) {
    if (response.status === 401 && path !== "auth/password") signedIn();
    if (response.status === 401 && path === "auth/me") return null;
    throw new Error(result.error || "请求失败");
  }
  return result;
}

async function command(path, method = "POST") {
  const reply = await request(path, method);
  if ("error" in reply) throw Error(reply.error);
  return Object.values(reply)[0];
}

let onStatus, onConfig, revision = 0;
async function writeConfig(action) {
  revision++;
  try { return await action(); }
  finally { revision++; }
}
export const transport = {
  getConfig: async () => {
    const config = await request("config");
    lastConfig = JSON.stringify(config);
    return config;
  },
  getStatus: async () => {
    const { core, server_version, mihomo_version } = await request("status");
    const stopped = core.state === "stopped";
    mark.setState(stopped ? "idle" : core.state === "running" ? "active" : "connecting");
    $("#state").textContent = ({ stopped: "已停止", starting: "启动中", running: "运行中", degraded: "运行异常" })[core.state];
    $("#toggle").textContent = stopped ? "启动" : "停止";
    $("#toggle").dataset.action = stopped ? "start" : "stop";
    $("#versions").textContent = "服务端 " + server_version + " · 核心 " + core.version + " · 代理内核 " + mihomo_version;
    return core;
  },
  applyConfig: config => writeConfig(() => request("config", "PUT", config)),
  refresh: id => writeConfig(() => command("subscriptions/" + encodeURIComponent(id) + "/refresh")),
  check: () => command("core/check"),
  flows: () => command("flows", "GET"),
  closeFlow: id => command("flows/" + encodeURIComponent(id), "DELETE"),
  logs: () => command("logs", "GET"),
  clearLogs: () => command("logs", "DELETE"),
  traffic: () => command("traffic", "GET"),
  suggestPort: () => request("ports/suggest"),
  onStatus(cb) { onStatus = cb; return () => { onStatus = null; }; },
  onConfig(cb) { onConfig = cb; return () => { onConfig = null; }; },
};

async function render() {
  if (!workspace) {
    workspace = await createWorkspace({
      root: $("#views"), t: key => SHARED_COPY[key]?.[0] ?? key,
      transport, systemProxy: false,
    });
    $("#toggle").disabled = $("#diagnostics").disabled = false;
    return;
  }
  // A poll started before a save must not overwrite the confirmed configuration.
  const before = revision;
  const [status, config] = await Promise.all([transport.getStatus(), request("config")]);
  const nextConfig = JSON.stringify(config);
  const nextStatus = JSON.stringify(status);
  if (before === revision && nextConfig !== lastConfig) {
    lastConfig = nextConfig;
    onConfig?.(config);
  }
  if (nextStatus !== lastStatus) {
    lastStatus = nextStatus;
    onStatus?.(status);
  }
}

let busy = false;
async function run(fn, silent = false) {
  if (busy) return;
  busy = true;
  if (!silent) notice("");
  try { await fn(); }
  catch (e) { notice(e instanceof TypeError ? "无法连接服务器" : e.message); }
  finally { busy = false; }
}

for (const form of document.forms) {
  form.onsubmit = event => {
    event.preventDefault();
    run(async () => {
      const result = await request("auth/" + form.id, "POST", Object.fromEntries(new FormData(form)));
      form.reset();
      if (form.id === "login") {
        signedIn(result.username);
        await render();
      } else {
        form.hidden = true;
        notice("密码已修改，其他会话已退出");
      }
    });
  };
}
$("#edit").onclick = () => { $("#password").hidden = !$("#password").hidden; $("#password").reset(); };
$("#logout").onclick = () => run(async () => { await request("auth/logout", "POST"); signedIn(); });
$("#diagnostics").onclick = () => workspace?.diagnostics();
$("#toggle").onclick = () => run(async () => {
  await command("core/" + $("#toggle").dataset.action);
  await render();
});
signedIn();
run(async () => {
  const me = await request("auth/me");
  if (!me) return;
  signedIn(me.username);
  await render();
});
setInterval(() => {
  if (!$("main").hidden && !document.hidden) run(render, true);
}, 5000);
