#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
unsigned=false; debug=false; skip=false; dmg=false; out_dir="dist"; repo="Hxgh/vobo"; version=""
while (($#)); do
  case "$1" in
    --unsigned) unsigned=true ;;
    --debug) debug=true ;;
    --skip-install) skip=true ;;
    --dmg) dmg=true ;;
    --out-dir) out_dir="$2"; shift ;;
    --repo) repo="$2"; shift ;;
    --version) version="$2"; shift ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
  shift
done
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
notarize=false
if ! $unsigned; then
  : "${APPLE_SIGNING_IDENTITY:?请提供签名身份或使用 --unsigned}"
  has_notary=0
  [[ -n "${APPLE_ID:-}" ]] && has_notary=$((has_notary + 1)) || true
  [[ -n "${APPLE_APP_PASSWORD:-}" ]] && has_notary=$((has_notary + 1)) || true
  [[ -n "${APPLE_TEAM_ID:-}" ]] && has_notary=$((has_notary + 1)) || true
  if [[ "$has_notary" -eq 3 ]]; then
    notarize=true
  elif [[ "$has_notary" -ne 0 ]]; then
    echo "Apple 公证凭据配置不完整（需同时设置 APPLE_ID、APPLE_APP_PASSWORD 与 APPLE_TEAM_ID）" >&2
    exit 1
  fi
fi
"${build[@]}"
app="apps/desk/src-tauri/target/$profile/bundle/macos/Vobo.app"
[[ -x "$app/Contents/MacOS/mihomo" ]]
sign=(--timestamp=none --sign -)
if ! $unsigned; then sign=(--timestamp --options runtime --sign "$APPLE_SIGNING_IDENTITY"); fi
codesign --force "${sign[@]}" "$app/Contents/MacOS/mihomo"
codesign --force "${sign[@]}" "$app"
codesign --verify --deep --strict "$app"

stage="$(mktemp -d)"
trap 'rm -rf "${stage:?}"' EXIT
if $notarize; then
  notary_zip="$stage/vobo-notary.zip"
  ditto -c -k --sequesterRsrc --keepParent "$app" "$notary_zip"
  xcrun notarytool submit "$notary_zip" \
    --apple-id "$APPLE_ID" --password "$APPLE_APP_PASSWORD" --team-id "$APPLE_TEAM_ID" --wait
  xcrun stapler staple "$app"
  xcrun stapler validate "$app"
fi

mkdir -p "$out_dir"
repo_name="$(printf '%s' "${repo##*/}" | tr '[:upper:]' '[:lower:]')"
if [[ -n "$version" ]]; then
  suffix=""
  if $unsigned; then suffix="-unsigned"; fi
  tar_out="$out_dir/${repo_name}_${version}_macos-arm64${suffix}.app.tar.gz"
  dmg_out="$out_dir/${repo_name}_${version}_macos-arm64${suffix}.dmg"
else
  tar_out="$out_dir/Vobo.app.tar.gz"
  dmg_out="$out_dir/Vobo.dmg"
fi
rm -f "$tar_out"
dmg_stage="$stage/dmg-stage"
mkdir -p "$dmg_stage"
ditto "$app" "$dmg_stage/Vobo.app"
COPYFILE_DISABLE=1 tar -C "$dmg_stage" -czf "$tar_out" Vobo.app
if $dmg; then
  rm -f "$dmg_out"
  ln -s /Applications "$dmg_stage/Applications"
  hdiutil create -volname "Vobo" -srcfolder "$dmg_stage" -ov -format UDZO "$dmg_out"
  if $notarize; then
    codesign --force --timestamp --sign "$APPLE_SIGNING_IDENTITY" "$dmg_out"
    xcrun notarytool submit "$dmg_out" \
      --apple-id "$APPLE_ID" --password "$APPLE_APP_PASSWORD" --team-id "$APPLE_TEAM_ID" --wait
    xcrun stapler staple "$dmg_out"
    xcrun stapler validate "$dmg_out"
  fi
fi
if $dmg; then
  echo "Built $app, $tar_out and $dmg_out (repo=$repo${version:+ version=$version})"
else
  echo "Built $app and $tar_out (repo=$repo${version:+ version=$version})"
fi
