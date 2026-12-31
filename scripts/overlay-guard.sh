#!/usr/bin/env bash
# overlay-guard: 校验 overlay 提交只改动白名单内的路径。
#
# 用法:
#   scripts/overlay-guard.sh [--base <ref>] [--allowlist-ref <ref>]
#   scripts/overlay-guard.sh [base-ref]          # 兼容旧用法
#   scripts/overlay-guard.sh --self-test
#
# 规则:
#   - base 必须是 HEAD 的祖先；比较 `git diff --no-renames -z base..HEAD`
#     （重命名会同时列出旧路径与新路径；-z 保证非 ASCII/特殊字符路径原样输出）。
#   - 白名单仅支持：精确文件路径，或以 `/` 结尾的目录前缀；出现任何通配符即拒绝执行。
#   - 白名单权威来源是受保护分支 guard/main（CI 用 --allowlist-ref origin/guard/main 强制指定）；
#     未指定时优先 origin/guard/main，不存在才退回工作树副本并打印警告。
#     overlay 提交中修改白名单/守卫脚本/workflow 不会放宽检查，只会触发 HIGH-RISK 提示。
set -euo pipefail

GUARD_FILES=(
  ".github/overlay-allowlist.txt"
  "scripts/overlay-guard.sh"
  ".github/workflows/overlay-guard.yml"
  ".github/workflows/web-check.yml"
)
RULES=()

die() { printf 'overlay-guard: %s\n' "$*" >&2; exit 2; }

usage() { sed -n '2,16p' "$0"; }

# 从某个 ref 读取 .github/overlay-allowlist.txt（避免 `ref:path` 参数在 Windows/MSYS 上被路径转换）
read_allowlist_from_ref() {
  local ref="$1" entry sha
  entry="$(git ls-tree "$ref" -- .github/overlay-allowlist.txt)" || return 1
  [ -n "$entry" ] || return 1
  sha="$(printf '%s\n' "$entry" | awk '{print $3}')"
  [ -n "$sha" ] || return 1
  git cat-file -p "$sha"
}

matches_rule() {
  local path="$1" rule="$2"
  case "$rule" in
    */) [ "${path#"$rule"}" != "$path" ] ;;
    *) [ "$path" = "$rule" ] ;;
  esac
}

load_rules() {
  local text="$1" line
  RULES=()
  while IFS= read -r line || [ -n "$line" ]; do
    line="${line%$'\r'}"
    case "$line" in ''|\#*) continue ;; esac
    case "$line" in
      *'*'*|*'?'*|*'['*|*']'*) die "allowlist rule contains a wildcard (unsupported): $line" ;;
      /*|..|../*|*/..|*/../*) die "allowlist rule has an unsafe path: $line" ;;
    esac
    RULES+=("$line")
  done <<< "$text"
  [ "${#RULES[@]}" -gt 0 ] || die "allowlist is empty"
}

check_repo() {
  local base="$1" allowlist_ref="$2"
  local allowlist_text="" pinned=1 file allowed pat gf violations=0 checked=0
  local files=() guard_touched=()

  git rev-parse --verify --quiet "${base}^{commit}" >/dev/null 2>&1 || die "base ref not found: $base"
  git merge-base --is-ancestor "${base}^{commit}" HEAD \
    || die "base ($base) is not an ancestor of HEAD; refusing to compare divergent histories"

  if [ -n "$allowlist_ref" ]; then
    git rev-parse --verify --quiet "${allowlist_ref}^{commit}" >/dev/null 2>&1 \
      || die "allowlist ref not found: $allowlist_ref"
    allowlist_text="$(read_allowlist_from_ref "${allowlist_ref}^{commit}")" \
      || die "cannot read .github/overlay-allowlist.txt from $allowlist_ref"
  elif git rev-parse --verify --quiet "origin/guard/main^{commit}" >/dev/null 2>&1; then
    allowlist_text="$(read_allowlist_from_ref "origin/guard/main^{commit}")" \
      || die "cannot read .github/overlay-allowlist.txt from origin/guard/main"
  else
    pinned=0
    [ -f .github/overlay-allowlist.txt ] || die "missing .github/overlay-allowlist.txt"
    allowlist_text="$(cat .github/overlay-allowlist.txt)"
  fi
  if [ "$pinned" -eq 0 ]; then
    printf 'overlay-guard: WARNING: unpinned allowlist (origin/guard/main not found); using working-tree copy\n' >&2
  fi

  load_rules "$allowlist_text"

  while IFS= read -r -d '' file; do
    [ -n "$file" ] && files+=("$file")
  done < <(git -c core.quotepath=false diff --no-renames --name-only -z "${base}^{commit}..HEAD")

  if [ "${#files[@]}" -gt 0 ]; then
    for file in "${files[@]}"; do
      checked=$((checked + 1))
      allowed=0
      for pat in "${RULES[@]}"; do
        if matches_rule "$file" "$pat"; then allowed=1; break; fi
      done
      if [ "$allowed" -ne 1 ]; then
        printf 'overlay-guard: BLOCKED %s\n' "$file" >&2
        violations=$((violations + 1))
      fi
      for gf in "${GUARD_FILES[@]}"; do
        if [ "$file" = "$gf" ]; then guard_touched+=("$file"); fi
      done
    done
  fi

  if [ "${#guard_touched[@]}" -gt 0 ]; then
    printf 'overlay-guard: HIGH-RISK: guard-controlled file(s) changed in this diff:\n' >&2
    printf '  %s\n' "${guard_touched[@]}" >&2
    printf '  authoritative allowlist: %s; changes here do not relax the check; update guard/main separately under review\n' "${allowlist_ref:-origin/guard/main}" >&2
  fi

  if [ "$pinned" -eq 1 ] && [ -f .github/overlay-allowlist.txt ] && [ "$(cat .github/overlay-allowlist.txt)" != "$allowlist_text" ]; then
    printf 'overlay-guard: NOTE: working-tree allowlist mirror differs from origin/guard/main (sync the mirror)\n' >&2
  fi

  if [ "$violations" -gt 0 ]; then
    printf 'overlay-guard: %d path(s) outside allowlist.\n' "$violations" >&2
    printf '  move code under src-tauri/src/web/toolbox_compat/ or src-tauri/src/toolbox/, or update guard/main allowlist under review.\n' >&2
    return 1
  fi
  printf 'overlay-guard: OK (%d changed path(s) against %s; allowlist=%s)\n' "$checked" "$base" "${allowlist_ref:-origin/guard/main}"
  return 0
}

run_self_test() (
  set -euo pipefail
  local self="$1" tmp repo rc out expect label needle pass=0 fail=0
  tmp="$(mktemp -d)"
  trap 'rm -rf "$tmp"' EXIT
  repo="$tmp/repo"

  git init -q -b main "$repo"
  git -C "$repo" config user.email selftest@example.invalid
  git -C "$repo" config user.name selftest
  git -C "$repo" config commit.gpgsign false
  mkdir -p "$repo/src-tauri/src" "$repo/docs" "$repo/scripts" "$repo/.github/workflows"
  printf 'fn main() {}\n' > "$repo/src-tauri/src/main.rs"
  printf '# doc\n' > "$repo/docs/a.md"
  printf '#!/usr/bin/env bash\n' > "$repo/scripts/keep.sh"
  git -C "$repo" add -A
  git -C "$repo" commit -qm init

  git -C "$repo" switch -q -c guard/main
  cat > "$repo/.github/overlay-allowlist.txt" <<'EOF'
docs/
src-tauri/src/toolbox/
.github/overlay-allowlist.txt
EOF
  git -C "$repo" add .github/overlay-allowlist.txt
  git -C "$repo" commit -qm "guard allowlist"
  git -C "$repo" branch base/web
  git -C "$repo" switch -q -c v5/main base/web

  run_case() {
    expect="$1"; label="$2"; needle="$3"; shift 3
    set +e
    out="$(cd "$repo" && bash "$self" "$@" 2>&1)"
    rc=$?
    set -e
    if [ "$rc" -eq "$expect" ] && { [ -z "$needle" ] || printf '%s' "$out" | grep -qF -- "$needle"; }; then
      printf 'selftest PASS: %s\n' "$label"
      pass=$((pass + 1))
    else
      printf 'selftest FAIL: %s (rc=%s, want %s)\n%s\n' "$label" "$rc" "$expect" "$out" >&2
      fail=$((fail + 1))
    fi
  }

  # 1. allowlisted change passes
  printf 'more\n' >> "$repo/docs/a.md"
  git -C "$repo" commit -qam "docs: allowed"
  run_case 0 "allowed docs change" "OK (1 changed path" --base base/web --allowlist-ref guard/main

  # 2. core file edit blocked
  printf '// edit\n' >> "$repo/src-tauri/src/main.rs"
  git -C "$repo" commit -qam "core: edit"
  run_case 1 "blocked core edit" "BLOCKED src-tauri/src/main.rs" --base base/web --allowlist-ref guard/main
  git -C "$repo" reset -q --hard HEAD~1

  # 3. git mv upstream file into allowlisted dir must still be blocked (no-renames)
  mkdir -p "$repo/src-tauri/src/toolbox"
  git -C "$repo" mv src-tauri/src/main.rs src-tauri/src/toolbox/moved.rs
  git -C "$repo" commit -qm "move upstream file into allowlisted dir"
  run_case 1 "git mv into allowlisted dir blocked" "BLOCKED src-tauri/src/main.rs" --base base/web --allowlist-ref guard/main
  git -C "$repo" reset -q --hard HEAD~1
  rm -rf "$repo/src-tauri/src/toolbox"

  # 4. non-ASCII + space path is matched literally (no quotepath mangling)
  printf 'x\n' > "$repo/docs/说明 文档.md"
  git -C "$repo" add -A
  git -C "$repo" commit -qm "docs: non-ascii path"
  run_case 0 "non-ASCII path allowed" "OK (2 changed path" --base base/web --allowlist-ref guard/main
  git -C "$repo" reset -q --hard HEAD~1

  # 5. self-modification: overlay commit widens allowlist + edits core file -> still BLOCKED
  cat > "$repo/.github/overlay-allowlist.txt" <<'EOF'
docs/
src-tauri/src/toolbox/
.github/overlay-allowlist.txt
src-tauri/src/main.rs
EOF
  printf '// edit\n' >> "$repo/src-tauri/src/main.rs"
  git -C "$repo" commit -qam "try widen allowlist + edit core"
  run_case 1 "overlay allowlist tamper cannot bypass guard" "BLOCKED src-tauri/src/main.rs" --base base/web --allowlist-ref guard/main
  git -C "$repo" reset -q --hard HEAD~1

  # 6. wildcard allowlist rule is rejected
  git -C "$repo" switch -q -c bad-guard guard/main
  printf 'docs/*\n' > "$repo/.github/overlay-allowlist.txt"
  git -C "$repo" commit -qam "bad guard with wildcard"
  git -C "$repo" switch -q v5/main
  run_case 2 "wildcard allowlist rule rejected" "wildcard" --base base/web --allowlist-ref bad-guard

  # 7. missing pinned allowlist ref fails closed
  run_case 2 "missing pinned allowlist ref fails closed" "allowlist ref not found" --base base/web --allowlist-ref no-such-ref

  # 8. base must be an ancestor of HEAD
  git -C "$repo" switch -q --orphan unrelated
  printf 'x\n' > "$repo/unrelated.txt"
  git -C "$repo" add -f unrelated.txt
  git -C "$repo" commit -qm "unrelated root"
  run_case 2 "non-ancestor base rejected" "not an ancestor of HEAD" --base base/web --allowlist-ref guard/main
  git -C "$repo" switch -q -f v5/main

  printf 'selftest summary: %d passed, %d failed\n' "$pass" "$fail"
  [ "$fail" -eq 0 ]
)

main() {
  local base="" allowlist_ref="" self_test=0 self_abs
  while [ "$#" -gt 0 ]; do
    case "$1" in
      --base) [ "$#" -ge 2 ] || die "--base requires a ref"; base="$2"; shift 2 ;;
      --base=*) base="${1#*=}"; shift ;;
      --allowlist-ref) [ "$#" -ge 2 ] || die "--allowlist-ref requires a ref"; allowlist_ref="$2"; shift 2 ;;
      --allowlist-ref=*) allowlist_ref="${1#*=}"; shift ;;
      --self-test) self_test=1; shift ;;
      -h|--help) usage; exit 0 ;;
      -*) die "unknown option: $1" ;;
      *) [ -z "$base" ] || die "multiple base refs given"; base="$1"; shift ;;
    esac
  done

  if [ "$self_test" -eq 1 ]; then
    self_abs="$(cd "$(dirname "$0")" && pwd)/$(basename "$0")"
    run_self_test "$self_abs"
    exit $?
  fi

  local repo_root
  repo_root="$(git rev-parse --show-toplevel 2>/dev/null)" || die "not inside a git work tree"
  cd "$repo_root"

  if [ -z "$base" ]; then
    local candidate
    for candidate in origin/base/web base/web; do
      if git rev-parse --verify --quiet "${candidate}^{commit}" >/dev/null 2>&1; then base="$candidate"; break; fi
    done
  fi
  [ -n "$base" ] || die "base ref not found (expected origin/base/web or base/web); pass --base explicitly"

  check_repo "$base" "$allowlist_ref"
}

main "$@"
