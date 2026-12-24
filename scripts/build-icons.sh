#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
src="apps/desk/native"; out="apps/desk/src-tauri/icons"; mkdir -p "$out"
for f in mark.svg icon-win.svg tray-active.svg tray-idle.svg; do [[ -f "$src/$f" ]] || { echo "缺少 $src/$f" >&2; exit 1; }; done
if command -v magick >/dev/null 2>&1; then
  magick -background none "$src/mark.svg" -resize 32x32 -depth 8 "PNG32:$out/32x32.png"; magick -background none "$src/mark.svg" -resize 128x128 -depth 8 "PNG32:$out/128x128.png"
  magick -background none "$src/tray-active.svg" -resize 36x36 -depth 8 "PNG32:$out/tray-active.png"; magick -background none "$src/tray-idle.svg" -resize 36x36 -depth 8 "PNG32:$out/tray-idle.png"
  magick -background none "$src/icon-win.svg" -depth 8 -define icon:auto-resize=256,128,64,48,32,24,16 "$out/icon.ico"
else
  command -v rsvg-convert >/dev/null 2>&1 || { echo "需要 ImageMagick magick 或 rsvg-convert 生成图标" >&2; exit 1; }
  rsvg-convert -w 32 -h 32 "$src/mark.svg" -o "$out/32x32.png"; rsvg-convert -w 128 -h 128 "$src/mark.svg" -o "$out/128x128.png"
  rsvg-convert -w 36 -h 36 "$src/tray-active.svg" -o "$out/tray-active.png"; rsvg-convert -w 36 -h 36 "$src/tray-idle.svg" -o "$out/tray-idle.png"
  echo "提示：请安装 ImageMagick 生成 icon.ico 与 icon.icns" >&2
fi
if command -v iconutil >/dev/null 2>&1; then
  rm -rf "$out/icon.iconset"; mkdir "$out/icon.iconset"
  for size in 16 32 64 128 256 512; do
    if command -v magick >/dev/null 2>&1; then magick -background none "$src/mark.svg" -resize "${size}x${size}" -depth 8 "PNG32:$out/icon.iconset/icon_${size}x${size}.png"; else rsvg-convert -w "$size" -h "$size" "$src/mark.svg" -o "$out/icon.iconset/icon_${size}x${size}.png"; fi
  done
  for size in 16 32 128 256 512; do
    pixels=$((size*2))
    file="$out/icon.iconset/icon_${size}x${size}@2x.png"
    if command -v magick >/dev/null 2>&1; then
      magick -background none "$src/mark.svg" -resize "${pixels}x${pixels}" -depth 8 "PNG32:$file"
    else
      rsvg-convert -w "$pixels" -h "$pixels" "$src/mark.svg" -o "$file"
    fi
  done
  iconutil -c icns "$out/icon.iconset" -o "$out/icon.icns"; rm -rf "$out/icon.iconset"
else echo "提示：当前平台没有 iconutil，跳过 icon.icns" >&2; fi
echo "Icons written to $out"
