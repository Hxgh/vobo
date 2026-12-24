import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
async function execute(command: unknown) {
  const reply = await invoke<Record<string, unknown>>("core_command", { command });
  if ("error" in reply) throw Error(String(reply.error));
  return Object.values(reply)[0];
}
export const transport = {
  getConfig: () => execute("get_config"),
  getStatus: () => invoke("get_status"),
  applyConfig: (apply: unknown) => execute({ apply }),
  refresh: (refresh: string) => execute({ refresh }),
  check: () => execute("check"),
  flows: () => execute("flows"),
  closeFlow: (close_flow: string) => execute({ close_flow }),
  logs: () => execute("logs"),
  clearLogs: () => execute("clear_logs"),
  traffic: () => execute("traffic"),
  suggestPort: () => invoke<number>("suggest_port"),
  onStatus: (cb: (status: unknown) => void) => listen("core-status", (e) => cb(e.payload)),
  onConfig: (cb: (config: unknown) => void) => listen("core-config", (e) => cb(e.payload)),
};
