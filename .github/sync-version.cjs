// Only edit the disposable release checkout. Keep --locked builds deterministic.
const fs = require("node:fs");
const version = process.env.BUNDLE_VERSION;
if (!/^\d+\.\d+\.\d+(-[\w.-]+)?$/.test(version)) throw Error("Invalid version");
function replace(path, pattern) {
  const source = fs.readFileSync(path, "utf8");
  if (!pattern.test(source)) throw Error("Missing version in " + path);
  fs.writeFileSync(path, source.replace(pattern, (_, prefix) => prefix + '"' + version + '"'));
}
const packages = /^(name = "zelu-(?:core|proto|server|desk)"\r?\nversion = )"[^"]+"/gm;
replace("Cargo.toml", /^(version = )"[^"]+"/m);
replace("Cargo.lock", packages);
if (!process.argv.includes("--server")) {
  const dir = "apps/desk/src-tauri/";
  replace(dir + "Cargo.toml", /^(version = )"[^"]+"/m);
  replace(dir + "Cargo.lock", packages);
  replace(dir + "tauri.conf.json", /^(\s*"version":\s*)"[^"]+"/m);
}
