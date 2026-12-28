#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
command -v magick >/dev/null 2>&1 || { echo "需要 ImageMagick magick 生成图标" >&2; exit 1; }
src="apps/desk/native"
out="apps/desk/src-tauri/icons"
mkdir -p "$out"
tmp="$(mktemp -d "$out/.build-icons.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT

render() {
  magick -background none "$src/$1.svg" -resize "${2}x${2}" -depth 8 -define png:exclude-chunks=date,time "PNG32:$3"
}
for size in 32 128; do render mark "$size" "$out/${size}x${size}.png"; done
for tray in tray-active tray-idle; do render "$tray" 36 "$out/$tray.png"; done

frames=()
for size in 16 24 32 48 64 128 256; do
  render icon-win "$size" "$tmp/$size.png"
  frames+=("$tmp/$size.png")
done
magick "${frames[@]}" "$out/icon.ico"
checker="../tauri-kit/.agents/skills/tauri-kit/scripts/check-icon.mjs"
if [[ -f "$checker" ]]; then node "$checker" "$out/icon.ico"; fi

if command -v iconutil >/dev/null 2>&1; then
  mkdir "$tmp/icon.iconset"
  for size in 16 32 64 128 256 512; do
    render mark "$size" "$tmp/icon.iconset/icon_${size}x${size}.png"
  done
  for size in 16 32 128 256 512; do
    render mark "$((size*2))" "$tmp/icon.iconset/icon_${size}x${size}@2x.png"
  done
  iconutil -c icns "$tmp/icon.iconset" -o "$out/icon.icns"
else echo "提示：当前平台没有 iconutil，跳过 icon.icns" >&2; fi
echo "Icons written to $out"
