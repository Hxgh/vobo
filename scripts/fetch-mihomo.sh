#!/usr/bin/env bash
set -euo pipefail
version=v1.19.35
platform="$(uname -s | tr '[:upper:]' '[:lower:]')-$(uname -m)"
platform=${platform/x86_64/amd64}
platform=${platform/aarch64/arm64}
output=
verify=false
while (($#)); do
  case "$1" in
    --platform) platform=$2; shift 2 ;;
    --output|-o) output=$2; shift 2 ;;
    --verify-only) verify=true; shift ;;
    *) echo "Usage: $0 [--platform OS-ARCH] [--output FILE] [--verify-only]" >&2; exit 2 ;;
  esac
done
ext=gz
asset=$platform
case "$platform" in
  darwin-arm64) sha=82964a173f0c8741e22cf361dd9b78da1e8840c02ec0a1af6b5aa849a684aed7 ;;
  linux-amd64) asset=linux-amd64-v1; sha=9380a643f794c115f4ac25ee6a78267e88992290222dea2b3e3523ae5e622ccb ;;
  linux-arm64) sha=c905e5b269be631c0b0335ea23e26693d168f01ffc6bedcd818f6e7fa86fcf94 ;;
  windows-amd64) asset=windows-amd64-v2; ext=zip; sha=51fbb44fc87c9a2f0f39b2734525114599120e9b2a0c604b921dc26a1c041186 ;;
  *) echo "Unsupported platform: $platform" >&2; exit 2 ;;
esac
if [[ -z "$output" ]]; then
  output=mihomo
  if [[ $ext == zip ]]; then output=mihomo.exe; fi
fi
mkdir -p "$(dirname "$output")"
tmp=$(mktemp -d "$(dirname "$output")/.mihomo.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
curl --proto '=https' --proto-redir '=https' -fsSL --retry 3 \
  "https://github.com/MetaCubeX/mihomo/releases/download/$version/mihomo-$asset-$version.$ext" -o "$tmp/archive"
if command -v sha256sum >/dev/null; then
  digest=$(sha256sum "$tmp/archive")
else
  digest=$(shasum -a 256 "$tmp/archive")
fi
[[ ${digest%% *} == "$sha" ]] || { echo 'SHA-256 mismatch' >&2; exit 1; }
if [[ $ext == zip ]]; then
  unzip -p "$tmp/archive" '*.exe' > "$tmp/bin"
else
  gzip -dc "$tmp/archive" > "$tmp/bin"
fi
if $verify; then
  cmp "$tmp/bin" "$output"
else
  chmod 755 "$tmp/bin"
  mv -f "$tmp/bin" "$output"
fi
echo "Verified mihomo $version ($platform)"
