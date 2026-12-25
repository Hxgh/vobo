#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."
failed=0
tree_mode=false
scan_root="$PWD"

if [[ "${1:-}" == "--tree" ]]; then
  tree_mode=true
  scan_root="${2:?Missing directory after --tree}"
fi

files=()
if $tree_mode; then
  while IFS= read -r -d '' path; do
    rel="${path#"$scan_root"/}"
    files+=("$rel")
  done < <(find "$scan_root" -type f -not -path '*/.git/*' -print0)
else
  while IFS= read -r -d '' path; do
    [[ -f "$path" ]] && files+=("$path")
  done < <(git ls-files -z --cached --others --exclude-standard)
fi

cd "$scan_root"

report_line_hits() {
  local kind="$1" file="$2" out="$3" lines
  lines="$(printf '%s\n' "$out" | awk -F: '$1 ~ /^[0-9]+$/ {print $1}' | paste -sd, -)"
  if [[ -n "$lines" ]]; then
    echo "ERROR: $kind found in $file (line(s): $lines)" >&2
  else
    echo "ERROR: $kind found in $file" >&2
  fi
  failed=1
}

scan_file_regex() {
  local kind="$1" pattern="$2" file="$3" rc=0 out=""
  out="$(LC_ALL=C grep -InE -- "$pattern" "$file" 2>/dev/null)" || rc=$?
  if [[ "$rc" -eq 0 ]]; then
    report_line_hits "$kind" "$file" "$out"
  elif [[ "$rc" -ge 2 ]]; then
    echo "ERROR: failed to scan $file for $kind (grep exit $rc)" >&2
    failed=1
  fi
}

scan_file_fixed() {
  local kind="$1" needle="$2" file="$3" rc=0 out=""
  out="$(LC_ALL=C grep -InF -- "$needle" "$file" 2>/dev/null)" || rc=$?
  if [[ "$rc" -eq 0 ]]; then
    report_line_hits "$kind" "$file" "$out"
  elif [[ "$rc" -ge 2 ]]; then
    echo "ERROR: failed to scan $file for $kind (grep exit $rc)" >&2
    failed=1
  fi
}

scan_file_rfc1918() {
  local file="$1" rc=0 lines=""
  # Skip empty or binary files while surfacing real read errors (exit >= 2).
  LC_ALL=C grep -Iq . "$file" 2>/dev/null || rc=$?
  if [[ "$rc" -eq 1 ]]; then
    return
  elif [[ "$rc" -ge 2 ]]; then
    echo "ERROR: failed to inspect $file for RFC1918 scan (grep exit $rc)" >&2
    failed=1
    return
  fi

  rc=0
  lines="$(LC_ALL=C awk -v file="$file" '
    function is_digit(ch) { return ch ~ /^[0-9]$/ }
    function is_rfc1918(ip,    p, a, b, c, d) {
      if (split(ip, p, ".") != 4) return 0
      a = p[1] + 0; b = p[2] + 0; c = p[3] + 0; d = p[4] + 0
      if (a < 0 || a > 255 || b < 0 || b > 255 || c < 0 || c > 255 || d < 0 || d > 255) return 0
      return (a == 10 || (a == 172 && b >= 16 && b <= 31) || (a == 192 && b == 168))
    }
    function is_allowed_tun(tok) {
      if (file == "apps/android-core/main.go" && tok == "172.19.0.1/30") return 1
      if (file == "apps/desk/src-tauri/mobile/android/src/main/java/io/vobo/bridge/VoboVpn.kt" &&
          (tok == "172.19.0.1" || tok == "172.19.0.2")) return 1
      return 0
    }
    {
      line = $0
      hit = 0
      while (match(line, /[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+(\/[0-9]+)?/)) {
        s = RSTART
        len = RLENGTH
        tok = substr(line, s, len)
        before = (s > 1) ? substr(line, s - 1, 1) : ""
        before2 = (s > 2) ? substr(line, s - 2, 1) : ""
        after = substr(line, s + len, 1)
        after2 = substr(line, s + len + 1, 1)
        # Advance past this match so overlapping/subsequent tokens on the same line are all checked.
        line = substr(line, s + len)
        if (is_digit(before) || (before == "." && is_digit(before2))) continue
        if (is_digit(after) || (after == "." && is_digit(after2))) continue
        ip = tok
        sub(/\/.*/, "", ip)
        if (is_rfc1918(ip) && !is_allowed_tun(tok)) {
          hit = 1
          break
        }
      }
      if (hit) {
        if (out != "") out = out ","
        out = out NR
      }
    }
    END { if (out != "") print out }
  ' "$file" 2>/dev/null)" || rc=$?
  if [[ "$rc" -ne 0 ]]; then
    echo "ERROR: failed to scan $file for RFC1918 addresses (awk exit $rc)" >&2
    failed=1
  elif [[ -n "$lines" ]]; then
    echo "ERROR: RFC1918 private IPv4 address found in $file (line(s): $lines)" >&2
    failed=1
  fi
}

# 1. Reject secret/local/prebuilt artifacts in tracked or unignored paths (by basename and path).
if [[ ${#files[@]} -gt 0 ]]; then
  for path in "${files[@]}"; do
    base="${path##*/}"
    case "$path" in
      .local/*|*/.local/*)
        echo "ERROR: forbidden local directory file is not ignored: $path" >&2
        failed=1
        continue
        ;;
    esac
    case "$base" in
      .env|.env.*|*.env|*.pem|*.key|*.p12|*.pfx|*.cer|*.der|*.keystore|*.jks|*.mobileprovision|*.provisionprofile|*.apk|*.aab|*.sqlite|*.sqlite-*|*.db|*.local.*|local.properties|mihomo|mihomo.exe|libmihomo.so|*.mrs)
        echo "ERROR: forbidden local/secret/binary file is not ignored: $path" >&2
        failed=1
        ;;
    esac
  done
fi

# 2. Reject embedded private key headers, token prefixes, local home paths, and RFC1918 LAN IPs.
# Never print matched line contents so public CI logs cannot echo leaked secrets.
if [[ ${#files[@]} -gt 0 ]]; then
  key_pattern='-----BEGIN (RSA |EC |DSA |OPENSSH |ENCRYPTED )?PRIVATE KEY-----'
  token_pattern='(^|[^A-Za-z0-9_])(gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|AKIA[0-9A-Z]{16}|ASIA[0-9A-Z]{16})([^A-Za-z0-9_]|$)'
  home_pattern='(/Users/|/home/|[A-Za-z]:\\Users\\)[A-Za-z0-9._-]+'
  for path in "${files[@]}"; do
    scan_file_regex "private key material" "$key_pattern" "$path"
    if [[ "$path" == "scripts/check-public.sh" ]]; then
      continue
    fi
    scan_file_regex "potential access token or cloud key" "$token_pattern" "$path"
    scan_file_regex "local machine home path" "$home_pattern" "$path"
    scan_file_rfc1918 "$path"
  done
fi

# 3. Enforce GitHub noreply email and scan .env.local values when running in repo checkout.
if ! $tree_mode; then
  git_email="$(git config user.email 2>/dev/null || true)"
  if [[ -n "$git_email" && "$git_email" != *@users.noreply.github.com ]]; then
    echo "ERROR: git user.email is not a GitHub noreply address" >&2
    failed=1
  fi
  if [[ -f .env.local && ${#files[@]} -gt 0 ]]; then
    while IFS='=' read -r k v || [[ -n "$k" ]]; do
      [[ "$k" =~ ^[A-Za-z_][A-Za-z0-9_]*$ ]] || continue
      v="${v%$'\r'}"; v="${v%\"}"; v="${v#\"}"; v="${v%\'}"; v="${v#\'}"
      [[ ${#v} -lt 5 ]] && continue
      case "$v" in
        *example.com*|192.0.2.*|198.51.100.*|203.0.113.*|127.0.0.1*|localhost*|admin|vobo|true|false) continue ;;
      esac
      for path in "${files[@]}"; do
        scan_file_fixed "local value from .env.local ($k)" "$v" "$path"
      done
    done < .env.local
  fi
fi

if [[ "$failed" -ne 0 ]]; then
  exit 1
fi
echo "OK: repository passed public safety checks"
