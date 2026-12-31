import type { ThemeMode, HeaderStyle } from "../kit/settings";
import type { UpdateStateLike } from "../kit/panel";

export type Preferences = {
  language: "system" | "zh-CN" | "en";
  theme: ThemeMode;
  header: HeaderStyle;
  scale: "sm" | "md" | "lg";
  tray: boolean;
  autostart: boolean;
};

export type WindowSizeSnapshot = {
  width: number;
  height: number;
  default_width: number;
  default_height: number;
  maximized: boolean;
  is_default: boolean;
};

export type Update = UpdateStateLike & {
  status: string;
  version?: string;
  current?: string;
  notes?: string;
  pub_date?: string | null;
  asset_name?: string | null;
  downloaded?: number | null;
  total?: number | null;
  size?: number | null;
  speed_bps?: number | null;
  release_url?: string | null;
  checked_at?: number;
  stage?: "check" | "download" | "install";
  message?: string;
};

export type Text = (key: string) => string;
export type Summary = {
  enabled: boolean;
  first: boolean;
  state: "idle" | "connecting" | "active" | "degraded";
  runState?: "stopped" | "starting" | "running" | "degraded";
  hasIssue?: boolean;
  busy?: boolean;
};
