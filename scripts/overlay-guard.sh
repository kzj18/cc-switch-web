#!/usr/bin/env bash
# 校验 v5/main 的 overlay 提交只改动白名单内的路径。
#
# 用法: scripts/overlay-guard.sh [base-ref]
#   base-ref 省略时依次尝试 origin/base/web、base/web。
#   比较范围是 `base-ref...HEAD`（merge-base 到 HEAD），即当前分支相对 base 的改动。
set -euo pipefail

cd "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

die() { printf 'overlay-guard: %s\n' "$*" >&2; exit 2; }

base="${1:-}"
if [ -z "$base" ]; then
  for candidate in origin/base/web base/web; do
    if git rev-parse --verify --quiet "$candidate^{commit}" >/dev/null 2>&1; then
      base="$candidate"
      break
    fi
  done
fi
[ -n "$base" ] || die "base ref not found (expected origin/base/web or base/web); pass it explicitly"
git rev-parse --verify --quiet "$base^{commit}" >/dev/null 2>&1 || die "base ref not found: $base"

allowlist=".github/overlay-allowlist.txt"
[ -f "$allowlist" ] || die "missing $allowlist"

patterns=()
while IFS= read -r line || [ -n "$line" ]; do
  line="${line%$'\r'}"
  case "$line" in ''|\#*) continue ;; esac
  patterns+=("$line")
done < "$allowlist"
[ "${#patterns[@]}" -gt 0 ] || die "allowlist is empty"

files="$(git diff --name-only "$base...HEAD")"

violations=0
checked=0
while IFS= read -r file; do
  [ -n "$file" ] || continue
  checked=$((checked + 1))
  allowed=0
  for pat in "${patterns[@]}"; do
    # 故意不加引号：使用 case 的 glob 语义匹配路径。
    # shellcheck disable=SC2254
    case "$file" in
      $pat) allowed=1; break ;;
    esac
  done
  if [ "$allowed" -ne 1 ]; then
    printf 'overlay-guard: BLOCKED %s\n' "$file" >&2
    violations=$((violations + 1))
  fi
done <<< "$files"

if [ "$violations" -gt 0 ]; then
  printf 'overlay-guard: %d path(s) outside allowlist.\n' "$violations" >&2
  printf '  either move the code under src-tauri/src/web/toolbox_compat/ or src-tauri/src/toolbox/,\n' >&2
  printf '  or extend .github/overlay-allowlist.txt in the same commit and justify it in docs/UPSTREAM.md.\n' >&2
  exit 1
fi
printf 'overlay-guard: OK (%d changed path(s) against %s)\n' "$checked" "$base"
