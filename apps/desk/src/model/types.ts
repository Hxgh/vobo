import type { ThemeMode, HeaderStyle } from "../kit/settings";
import type { UpdateStateLike } from "../kit/panel";
export type Preferences = {
  language: "zh-CN" | "en";
  theme: ThemeMode;
  header: HeaderStyle;
  scale: "sm" | "md" | "lg";
  tray: boolean;
  autostart: boolean;
};
export type Update = UpdateStateLike & { status: string; version?: string; message?: string };
export type Text = (key: string) => string;
export type Summary = { enabled: boolean; first: boolean; state: "idle" | "connecting" | "active" };
