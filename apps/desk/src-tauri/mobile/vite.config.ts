import { defineConfig } from "vite";
import { resolve } from "node:path";

export default defineConfig({
  root: __dirname,
  base: "./",
  resolve: { alias: { "@ui": resolve(__dirname, "../../../../packages/ui") } },
  build: { target: "es2022", outDir: "../../dist/android", emptyOutDir: true },
});
