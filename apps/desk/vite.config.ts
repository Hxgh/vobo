import { defineConfig } from "vite";
import { fileURLToPath } from "node:url";
export default defineConfig({
  base: "./",
  clearScreen: false,
  build: { target: "es2022" },
  resolve: { alias: { "@ui": fileURLToPath(new URL("../../packages/ui", import.meta.url)) } },
});
