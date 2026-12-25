#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
unsigned=false; debug=false; skip=false; dmg=false; out_dir="dist"; repo="Hxgh/vobo"; version=""
while (($#)); do case "$1" in --unsigned) unsigned=true;; --debug) debug=true;; --skip-install) skip=true;; --dmg) dmg=true;; --out-dir) out_dir="$2"; shift;; --repo) repo="$2"; shift;; --version) version="$2"; shift;; *) echo "unknown option: $1" >&2; exit 2;; esac; shift; done
[[ "$(uname -s)" == Darwin ]] || { echo "build-macos.sh 需要 macOS" >&2; exit 2; }
bin="apps/desk/src-tauri/binaries/mihomo-aarch64-apple-darwin"; mkdir -p "$(dirname "$bin")"
[[ -x "$bin" ]] || bash scripts/fetch-mihomo.sh --platform darwin-arm64 --output "$bin"
rules=apps/desk/src-tauri/rules
# Reuse only a complete, verified cache from the locked manifest.
verified_rules() {
  local count=0 path hash file
  while read -r path hash; do
    file="$rules/${path/\//-}"
    [[ -f "$file" && "$(shasum -a 256 "$file" | cut -d' ' -f1)" == "$hash" ]] || return 1
    count=$((count+1))
  done < <(awk '/^geo(ip|site)\/.*\.mrs / {print $1, $2}' scripts/fetch-rules.sh)
  [[ "$count" == 5 ]]
}
verified_rules || bash scripts/fetch-rules.sh --output "$rules"
export MACOSX_DEPLOYMENT_TARGET=15.0
profile=release
build=(pnpm -C apps/desk exec tauri build --bundles app --no-sign)
if $debug; then profile=debug; build+=(--debug); fi
if ! $skip; then pnpm -C apps/desk install --frozen-lockfile; fi
if ! $unsigned; then : "${APPLE_SIGNING_IDENTITY:?请提供签名身份或使用 --unsigned}"; fi
"${build[@]}"
app="apps/desk/src-tauri/target/$profile/bundle/macos/Vobo.app"
[[ -x "$app/Contents/MacOS/mihomo" ]]
sign=(--timestamp=none --sign -)
if ! $unsigned; then sign=(--timestamp --options runtime --sign "$APPLE_SIGNING_IDENTITY"); fi
codesign --force "${sign[@]}" "$app/Contents/MacOS/mihomo"
codesign --force "${sign[@]}" "$app"
codesign --verify --deep --strict "$app"
mkdir -p "$out_dir"
COPYFILE_DISABLE=1 tar -czf "$out_dir/Vobo.app.tar.gz" -C "$(dirname "$app")" Vobo.app
if $dmg; then hdiutil create -volname Vobo -srcfolder "$app" -ov -format UDZO "$out_dir/Vobo.dmg"; fi
echo "Built $app and $out_dir/Vobo.app.tar.gz (repo=$repo${version:+ version=$version})"
