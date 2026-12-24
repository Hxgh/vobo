import { createTrigram } from "./ui/icons.js";

const $ = selector => document.querySelector(selector);
const mark = createTrigram();
$("header").prepend(mark.el);
const notice = message => { $("#notice").textContent = message; };

function signedIn(username) {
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

export const transport = {
  status: () => request("status"),
  config: () => request("config"),
  apply: config => request("config", "PUT", config),
  refresh: id => request("subscriptions/" + encodeURIComponent(id) + "/refresh", "POST"),
  command: action => request("core/" + action, "POST"),
};

// Shared configuration views mount here, independently of the status refresh.
export const views = $("#views");

function channel(info, status) {
  const row = document.createElement("article");
  row.className = "channel";
  const title = document.createElement("strong");
  title.textContent = info.name;
  title.className = "grow truncate";
  const line = document.createElement("div");
  line.className = "channel-row";
  const label = document.createElement("span");
  label.textContent = !status?.running ? "未运行" : status.locked ? "已闭锁" : "运行中";
  if (status?.running && status.locked) label.className = "fail-closed";
  line.append(title, label);
  const detail = document.createElement("p");
  detail.className = "flow-strip";
  detail.textContent = [info.address, status?.current_node, status?.exit_ip,
    status?.latency_ms != null && status.latency_ms + " 毫秒",
    info.allowed_ips.length && "来源白名单：" + info.allowed_ips.join("、"),
  ].filter(Boolean).join(" · ");
  row.append(line, detail);
  return row;
}

async function render() {
  const { core, server_version, mihomo_version, channels } = await transport.status();
  const stopped = core.state === "stopped";
  mark.setState(stopped ? "idle" : core.state === "running" ? "active" : "connecting");
  $("#state").textContent = ({ stopped: "已停止", starting: "启动中", running: "运行中", degraded: "运行异常" })[core.state];
  $("#toggle").textContent = stopped ? "启动" : "停止";
  $("#toggle").dataset.action = stopped ? "start" : "stop";
  $("#check").disabled = stopped;
  $("#diagnosis").textContent = core.diagnostic?.action || "";
  $("#channels").replaceChildren(...channels.map((info, i) => channel(info,
    i === 0 ? core.default_channel : core.residential_channels.find(c => c.id === info.id))));
  $("#versions").textContent = "服务端 " + server_version + " · 核心 " + core.version + " · 代理内核 " + mihomo_version;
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
for (const button of [$("#toggle"), $("#check")]) {
  button.onclick = () => run(async () => {
    await transport.command(button.dataset.action || "check");
    await render();
  });
}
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
