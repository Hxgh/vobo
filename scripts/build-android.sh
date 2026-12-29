#!/usr/bin/env bash
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root/apps/desk"
: "${ANDROID_HOME:?Android SDK required}"
if [[ -z "${JAVA_HOME:-}" && -x /usr/libexec/java_home ]]; then
  export JAVA_HOME="$(/usr/libexec/java_home -v 21)"
fi
export NDK_HOME="${NDK_HOME:-$ANDROID_HOME/ndk/29.0.14206865}"
export GRADLE_OPTS="${GRADLE_OPTS:-} -Dorg.gradle.daemon=false -Dorg.gradle.caching=false -Dorg.gradle.project.kotlin.compiler.execution.strategy=in-process"
is_debug=false
build_args=(--target aarch64)
while (($#)); do
  case "$1" in
    --debug) is_debug=true; build_args+=(--debug) ;;
    --target) shift; [[ "$1" == aarch64 ]] || exit 2 ;;
    --target=aarch64) ;;
    *) echo "Usage: $0 [--debug] [--target aarch64]" >&2; exit 2 ;;
  esac
  shift
done
pnpm install --frozen-lockfile
if [[ ! -x src-tauri/gen/android/gradlew ]]; then
  pnpm exec tauri android init --ci
fi
app="$PWD/src-tauri/gen/android/app/src/main"
icon_tmp="$(mktemp -d)"
trap 'rm -rf "$icon_tmp"' EXIT
pnpm exec tauri icon native/mark.svg --output "$icon_tmp"
cp -R "$icon_tmp/android/." "$app/res/"
# Drop template adaptive-icon files from `tauri android init` (drawable-v24 shadows drawable/).
stale_icon=false
for f in "$app/res/drawable-v24/ic_launcher_foreground.xml" "$app/res/drawable/ic_launcher_background.xml"; do
  if [[ -e "$f" ]]; then
    rm -f "$f"
    stale_icon=true
  fi
done
rmdir "$app/res/drawable-v24" 2>/dev/null || true
if $stale_icon || grep -rqsE --include='compile-file-map.properties' 'drawable-v24/ic_launcher_foreground\.xml|drawable/ic_launcher_background\.xml' src-tauri/gen/android/app/build/intermediates/incremental 2>/dev/null; then
  rm -rf \
    src-tauri/gen/android/app/build/intermediates/merged_res \
    src-tauri/gen/android/app/build/intermediates/merged-not-compiled-resources \
    src-tauri/gen/android/app/build/intermediates/packaged_res \
    src-tauri/gen/android/app/build/intermediates/incremental \
    src-tauri/gen/android/app/build/intermediates/compiled_local_resources \
    src-tauri/gen/android/.gradle/configuration-cache
fi
cp -R native/android-icon/. "$app/res/"
# Reuse the desktop baseline only after checking the same pinned manifest.
rules="$root/scripts/fetch-rules.sh"
verify_rules() (
  cd src-tauri/rules || exit 1
  awk '$1 ~ /\.mrs$/ && length($2)==64 {sub("/", "-", $1); print $2 "  " $1; n++} END{if(n!=5)exit 1}' "$rules" |
    shasum -a 256 -c -
)
if ! verify_rules; then bash "$rules" --output src-tauri/rules; fi
mkdir -p "$app/assets/rules"
cp src-tauri/rules/*.mrs "$app/assets/rules/"
tools="$(ls -d "$NDK_HOME"/toolchains/llvm/prebuilt/*/bin | head -1)"
out="$PWD/src-tauri/mobile/android/src/main/jniLibs/arm64-v8a"
mkdir -p "$out"
(
  cd "$root/apps/android-core"
  CGO_ENABLED=1 GOOS=android GOARCH=arm64 CC="$tools/aarch64-linux-android33-clang" go build -mod=readonly -trimpath -buildmode=c-shared -tags with_gvisor,cmfa,with_low_memory,no_easytier,no_tailscale,no_zerotier,no_fake_tcp -ldflags '-s -w -extldflags=-Wl,-z,max-page-size=16384,-z,common-page-size=16384,-soname,libmihomo.so' -o "$icon_tmp/libmihomo.so" .
)
check_elf() {
  local count=0 align
  while read -r align; do
    ((align >= 16384)) || { echo "Invalid LOAD alignment: $1 ($align)" >&2; exit 1; }
    count=$((count + 1))
  done < <("$tools/llvm-readelf" -lW "$1" | awk '$1=="LOAD"{print $NF}')
  ((count > 0))
  echo "$1: $count LOAD segments aligned to at least 16 KB"
}
check_elf "$icon_tmp/libmihomo.so"
cp "$icon_tmp/libmihomo.so" "$out/"
pnpm exec tauri android build --apk --ci "${build_args[@]}"
resolve_bt_dir() {
  local pinned="${VOBO_ANDROID_BUILD_TOOLS:-36.1.0}"
  if [[ -x "$ANDROID_HOME/build-tools/$pinned/zipalign" && -x "$ANDROID_HOME/build-tools/$pinned/apksigner" ]]; then
    printf '%s\n' "$ANDROID_HOME/build-tools/$pinned"
    return 0
  fi
  ls -1d "$ANDROID_HOME"/build-tools/* 2>/dev/null | sort -V | tail -n 1
}
apk_root="src-tauri/gen/android/app/build/outputs/apk"
if ! $is_debug && [[ -n "${VOBO_ANDROID_KEYSTORE:-}" ]]; then
  : "${VOBO_ANDROID_KEYSTORE_PASS:?需要 VOBO_ANDROID_KEYSTORE_PASS}"
  : "${VOBO_ANDROID_KEY_ALIAS:?需要 VOBO_ANDROID_KEY_ALIAS}"
  : "${VOBO_ANDROID_KEY_PASS:?需要 VOBO_ANDROID_KEY_PASS}"
  [[ -f "$VOBO_ANDROID_KEYSTORE" ]] || { echo "找不到 Android keystore: $VOBO_ANDROID_KEYSTORE" >&2; exit 1; }
  bt_dir="$(resolve_bt_dir)"
  [[ -n "$bt_dir" && -x "$bt_dir/zipalign" && -x "$bt_dir/apksigner" ]] || {
    echo "Android Build Tools 中缺少 zipalign 或 apksigner" >&2
    exit 1
  }
  signed_any=false
  while IFS= read -r unsigned_apk; do
    signed_apk="${unsigned_apk%-unsigned.apk}.apk"
    aligned_apk="${unsigned_apk%-unsigned.apk}-aligned.apk"
    "$bt_dir/zipalign" -P 16 -f 4 "$unsigned_apk" "$aligned_apk"
    "$bt_dir/apksigner" sign \
      --ks "$VOBO_ANDROID_KEYSTORE" \
      --ks-pass env:VOBO_ANDROID_KEYSTORE_PASS \
      --ks-key-alias "$VOBO_ANDROID_KEY_ALIAS" \
      --key-pass env:VOBO_ANDROID_KEY_PASS \
      --out "$signed_apk" \
      "$aligned_apk"
    rm -f "$aligned_apk"
    "$bt_dir/apksigner" verify --verbose "$signed_apk" >/dev/null
    printf '%s\n' "$PWD/$signed_apk"
    signed_any=true
  done < <(find "$apk_root" -type f -name '*-release-unsigned.apk' | sort)
  $signed_any || { echo "未找到待签名的 release APK" >&2; exit 1; }
else
  find "$apk_root" -type f -name '*.apk' | sort | while IFS= read -r apk; do
    printf '%s\n' "$PWD/$apk"
  done
fi

flavor=release
if $is_debug; then
  flavor=debug
elif [[ -z "${VOBO_ANDROID_KEYSTORE:-}" ]]; then
  flavor=release-unsigned
fi
apk="$(find "$apk_root" -name "*-$flavor.apk" | sort | head -1)"
[[ -n "$apk" ]] || { echo "Missing $flavor APK" >&2; exit 1; }
bt_dir="$(resolve_bt_dir)"
"$bt_dir/zipalign" -c -P 16 4 "$apk"
for lib in libmihomo.so libvobo_desk.so; do
  unzip -qo "$apk" "lib/arm64-v8a/$lib" -d "$icon_tmp"
  check_elf "$icon_tmp/lib/arm64-v8a/$lib"
done
