#!/usr/bin/env bash
set -euo pipefail
commit=8b7549438a0fcd7d7c925b1d7fc0351402774eb6
output=rules
while (($#)); do
  case "$1" in
    --output|-o) output=$2; shift 2 ;;
    *) echo "Usage: $0 [--output DIR]" >&2; exit 2 ;;
  esac
done
mkdir -p "$output"
tmp=$(mktemp -d "$output/.rules.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
while read -r file sha; do
  target="$tmp/${file/\//-}"
  curl --noproxy '*' --proto '=https' --proto-redir '=https' -fsSL --retry 3 --max-time 120 \
    "https://raw.githubusercontent.com/MetaCubeX/meta-rules-dat/$commit/geo/$file" -o "$target"
  if command -v sha256sum >/dev/null; then
    digest=$(sha256sum "$target")
  else
    digest=$(shasum -a 256 "$target")
  fi
  [[ ${digest%% *} == "$sha" ]] || { echo "SHA-256 mismatch: $file" >&2; exit 1; }
done <<'RULES'
geoip/cn.mrs 4eb1cd9f0d95c3fafd0dedf9f4b8b8307b4c4a965d332ad72217f4ad2778c247
geoip/private.mrs 65027bee3076ec49024935c0eb9e4b85a447687db384d4b8d2763b6c2566ec1f
geosite/cn.mrs 85e0713db039749e60644a20be14c02aef650b97178bde7a0625be16c324822e
geosite/geolocation-!cn.mrs 543d264e533f473d420c832521abb278b88cde7052aca96b81b32bae5f4ae148
geosite/private.mrs df452ab1bfb572f366f00001fa4525f16f137dc670aed2c60af0100dc397d3ec
RULES
mv -f "$tmp"/*.mrs "$output/"
echo "Verified meta-rules-dat $commit"
