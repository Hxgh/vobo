import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

export type NodeInfo = {
  id: string;
  subscription_id: string;
  name: string;
  region: string;
  region_name: string;
  protocol: string;
  multiplier: number;
  latency_ms: number | null;
  tier: number | null;
  cooldown_remaining_secs: number;
  selected: boolean;
  pinned: boolean;
};

async function execute<T = unknown>(command: unknown): Promise<T> {
  const reply = await invoke<Record<string, unknown>>("core_command", { command });
  if ("error" in reply) throw Error(String(reply.error));
  return Object.values(reply)[0] as T;
}

export const transport = {
  getConfig: () => execute("get_config"),
  getStatus: () => invoke("get_status"),
  start: () => execute("start"),
  stop: () => execute("stop"),
  connectVpn: (target: { kind: "default" } | { kind: "residential"; id: string }) =>
    execute({ connect_vpn: target }),
  applyConfig: (apply: unknown) => execute({ apply }),
  refresh: (refresh: string) => execute({ refresh }),
  check: () => execute("check"),
  connectivityCheck: () => execute("connectivity_check"),
  exportBundle: (passphrase?: string) =>
    execute<string>({ export_bundle: { passphrase: passphrase || null } }),
  importBundle: (bundle: string, passphrase?: string) =>
    execute({ import_bundle: { bundle, passphrase: passphrase || null } }),
  nodes: () => execute<NodeInfo[]>("nodes"),
  pinNode: (id: string | null) => execute({ pin_node: id }),
  updateRules: () => execute("update_rules"),
  flows: () => execute("flows"),
  closeFlow: (close_flow: string) => execute({ close_flow }),
  logs: () => execute("logs"),
  clearLogs: () => execute("clear_logs"),
  traffic: () => execute("traffic"),
  suggestPort: () => invoke<number>("suggest_port"),
  decodeQr: (width: number, height: number, luma: number[]) =>
    invoke<string>("decode_qr", { width, height, luma }),
  onStatus: (cb: (status: unknown) => void) => listen("core-status", (e) => cb(e.payload)),
  onConfig: (cb: (config: unknown) => void) => listen("core-config", (e) => cb(e.payload)),
};
