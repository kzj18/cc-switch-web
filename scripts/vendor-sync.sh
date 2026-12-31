#!/usr/bin/env bash
# 把 base/web 快进到 dowdsa 的新 Web tag，并把 v5/main 的 overlay rebase 过去。
#
# 用法:
#   scripts/vendor-sync.sh                        # 取回 vendor tags 并试算升级到最新稳定 tag
#   scripts/vendor-sync.sh web-v4.0.67            # 试算升级到指定 tag
#   scripts/vendor-sync.sh web-v4.0.67 --apply    # 真正 fast-forward base/web + rebase v5/main
#   scripts/vendor-sync.sh --self-test
#
# 约束:
#   - base/web 只能 fast-forward 到 vendor tag（永不直接提交）；本地 base/web 必须与 origin/base/web 一致
#   - vendor tag 只接受 fast-forward 式 ref 更新（不带 `+`）；发现 tag 被改写时 fetch 失败并中止
#   - 自动选 tag 按 SemVer（web-vX.Y.Z 稳定版）排序，不看标签时间
#   - --apply 先切到 v5/main 再移动 base/web，避免当前在 base/web 上或切换失败时只改了一半
set -euo pipefail

vendor_remote="${VENDOR_REMOTE:-vendor}"
vendor_url="${VENDOR_URL:-https://github.com/dowdsa/cc-switch-web.git}"
vendor_ref_prefix="refs/vendor-tags"

info() { printf '[vendor-sync] %s\n' "$*"; }
die() { printf '[vendor-sync] %s\n' "$*" >&2; exit 1; }

usage() { sed -n '2,16p' "$0"; }

highest_stable_tag() {
  local ref name ver
  git for-each-ref --format='%(refname)' "${vendor_ref_prefix}" \
    | while IFS= read -r ref; do
        name="${ref#"${vendor_ref_prefix}"/}"
        case "$name" in
          web-v*) ver="${name#web-v}" ;;
          *) continue ;;
        esac
        # 仅接受严格的 web-vX.Y.Z（纯数字三段）；预发布/四段/其它一律忽略
        case "$ver" in
          ''|.*|*.|*..*|*[!0-9.]*) continue ;;
        esac
        printf '%s\n' "$ver"
      done \
    | LC_ALL=C sort -t. -k1,1n -k2,2n -k3,3n \
    | tail -n 1 \
    | sed 's/^/web-v/'
}

fetch_vendor_tags() {
  local fetch_out rc=0
  if git remote get-url "$vendor_remote" >/dev/null 2>&1; then
    fetch_out="$(git fetch --no-tags "$vendor_remote" "refs/tags/web-*:${vendor_ref_prefix}/web-*" 2>&1)" || rc=$?
  else
    fetch_out="$(git fetch --no-tags "$vendor_url" "refs/tags/web-*:${vendor_ref_prefix}/web-*" 2>&1)" || rc=$?
  fi
  if [ "$rc" -ne 0 ]; then
    printf '%s\n' "$fetch_out" >&2
    die "vendor tag fetch rejected/failed: a web-* tag may have been rewritten; inspect manually and never force-update."
  fi
}

main() {
  local target="" apply=0 self_test=0 self_abs arg
  for arg in "$@"; do
    case "$arg" in
      --apply) apply=1 ;;
      --self-test) self_test=1 ;;
      -h|--help) usage; exit 0 ;;
      -*) die "unknown option: $arg" ;;
      *) [ -z "$target" ] || die "multiple tags given"; target="$arg" ;;
    esac
  done

  if [ "$self_test" -eq 1 ]; then
    self_abs="$(cd "$(dirname "$0")" && pwd)/$(basename "$0")"
    run_self_test "$self_abs"
    exit $?
  fi

  cd "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

  [ -z "$(git status --porcelain --untracked-files=no)" ] || die "working tree has tracked modifications; commit or stash first"

  fetch_vendor_tags

  if [ -z "$target" ]; then
    target="$(highest_stable_tag)"
    [ -n "$target" ] || die "no stable web-vX.Y.Z vendor tags found"
  fi
  local target_ref="${vendor_ref_prefix}/${target}"
  git rev-parse --verify --quiet "${target_ref}^{commit}" >/dev/null 2>&1 || die "vendor tag not found: $target"
  local target_commit
  target_commit="$(git rev-parse "${target_ref}^{commit}")"

  local current_base
  current_base="$(git rev-parse refs/heads/base/web)"

  # 本地 base/web 必须与 origin/base/web 一致（存在远端跟踪引用时）
  if git rev-parse --verify --quiet "refs/remotes/origin/base/web^{commit}" >/dev/null 2>&1; then
    local origin_base
    origin_base="$(git rev-parse "refs/remotes/origin/base/web^{commit}")"
    if [ "$origin_base" != "$current_base" ]; then
      die "local base/web ($current_base) diverges from origin/base/web ($origin_base); fetch/reconcile origin first"
    fi
  fi

  if [ "$current_base" = "$target_commit" ]; then
    info "base/web already at $target ($target_commit)"
    exit 0
  fi

  # 只允许快进：旧 base 必须是新 tag 的祖先
  if ! git merge-base --is-ancestor "$current_base" "$target_commit"; then
    die "base/web ($current_base) is not an ancestor of $target ($target_commit); refusing non-fast-forward base move"
  fi

  info "base/web: $current_base -> $target_commit ($target)"
  info "base 更新涉及的文件（前 20 行）:"
  git diff --stat "$current_base" "$target_commit" | tail -n 20

  if [ "$apply" -ne 1 ]; then
    info "dry run only; rerun with --apply to fast-forward base/web and rebase v5/main"
    exit 0
  fi

  local current_branch
  current_branch="$(git branch --show-current)"

  # 1) 先切到 v5/main，再动任何引用；切换失败时 base/web 保持原样
  git switch v5/main || die "cannot switch to v5/main; base/web was not modified"
  # 2) 快进 base/web
  git branch -f base/web "$target_commit" || die "failed to fast-forward base/web; it was not modified"
  info "base/web fast-forwarded to $target_commit"
  # 3) rebase overlay
  if git rebase --onto base/web "$current_base" v5/main; then
    info "v5/main rebased onto base/web ($target_commit)."
    info "next: fetch guard/main, run overlay-guard --base origin/base/web --allowlist-ref origin/guard/main, node scripts/web-parity.mjs --strict, build/tests, then tag v5.x."
  else
    printf '[vendor-sync] rebase stopped with conflicts. Resolve them, git add, git rebase --continue.\n' >&2
    printf '[vendor-sync] to abort: git rebase --abort && git branch -f base/web %s && git switch %s\n' "$current_base" "$current_branch" >&2
    exit 1
  fi
  if [ "$current_branch" != "v5/main" ]; then
    info "note: you were on '$current_branch'; now on v5/main"
  fi
}

run_self_test() (
  set -euo pipefail
  local self="$1" tmp repo vendor_bare out rc expect label needle pass=0 fail=0
  local base_sha c67 c69 orphan_commit
  tmp="$(mktemp -d)"
  trap 'rm -rf "$tmp"' EXIT
  repo="$tmp/repo"
  vendor_bare="$tmp/vendor.git"

  git init -q --bare "$vendor_bare"
  git init -q -b main "$repo"
  git -C "$repo" config user.email selftest@example.invalid
  git -C "$repo" config user.name selftest
  git -C "$repo" config commit.gpgsign false
  mkdir -p "$repo/scripts"
  cp "$self" "$repo/scripts/vendor-sync.sh"
  chmod +x "$repo/scripts/vendor-sync.sh"
  printf 'base\n' > "$repo/base.txt"
  git -C "$repo" add -A
  git -C "$repo" commit -qm base
  git -C "$repo" branch base/web
  git -C "$repo" switch -q -c v5/main base/web
  printf '# overlay\n' > "$repo/UPSTREAM-test.md"
  git -C "$repo" add -A
  git -C "$repo" commit -qm overlay
  git -C "$repo" remote add vendor "$vendor_bare"
  git -C "$repo" update-ref refs/remotes/origin/base/web refs/heads/base/web

  base_sha="$(git -C "$repo" rev-parse base/web)"

  git -C "$repo" tag web-v4.0.66 "$base_sha"
  git -C "$repo" switch -q -c tmp/vendor67 "$base_sha"
  printf 'v67\n' >> "$repo/base.txt"
  git -C "$repo" commit -qam "vendor 4.0.67"
  c67="$(git -C "$repo" rev-parse HEAD)"
  git -C "$repo" tag web-v4.0.67 "$c67"
  # 回溯补发、tagger 日期更晚的旧版本 tag：按 creatordate 会被误选，按 SemVer 不会
  GIT_COMMITTER_DATE="2030-01-01T00:00:00 +0000" git -C "$repo" tag -a web-v4.0.60 -m "backfilled tag" "$base_sha"
  git -C "$repo" push -q "$vendor_bare" refs/tags/web-v4.0.66 refs/tags/web-v4.0.67 refs/tags/web-v4.0.60
  git -C "$repo" switch -q v5/main

  run_case() {
    expect="$1"; label="$2"; needle="$3"; shift 3
    set +e
    out="$(cd "$repo" && bash scripts/vendor-sync.sh "$@" 2>&1)"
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

  # 1. auto-select highest stable semver, ignoring the backfilled later-dated tag
  run_case 0 "auto-select highest stable semver tag" "base/web: $base_sha -> $c67 (web-v4.0.67)"

  # 2. --apply while currently on base/web must switch safely first
  git -C "$repo" switch -q base/web
  run_case 0 "apply from base/web switches safely" "v5/main rebased onto base/web ($c67)" --apply
  if [ "$(git -C "$repo" branch --show-current)" = "v5/main" ] \
     && [ "$(git -C "$repo" rev-parse base/web)" = "$c67" ] \
     && git -C "$repo" merge-base --is-ancestor "$c67" HEAD \
     && git -C "$repo" cat-file -e v5/main:UPSTREAM-test.md; then
    printf 'selftest PASS: post-apply state (branch/base/overlay)\n'
    pass=$((pass + 1))
  else
    printf 'selftest FAIL: post-apply state\n' >&2
    fail=$((fail + 1))
  fi

  # 3. prepare vendor tags: c69 descendant, orphan non-descendant
  git -C "$repo" switch -q -c tmp/vendor69 "$c67"
  printf 'v69\n' >> "$repo/base.txt"
  git -C "$repo" commit -qam "vendor 4.0.69"
  c69="$(git -C "$repo" rev-parse HEAD)"
  git -C "$repo" tag web-v4.0.69 "$c69"
  git -C "$repo" push -q "$vendor_bare" refs/tags/web-v4.0.69
  orphan_commit="$(git -C "$repo" commit-tree "$(git -C "$repo" rev-parse "$c67^{tree}")" -m "unrelated vendor commit")"
  git -C "$repo" tag web-v4.0.68 "$orphan_commit"
  git -C "$repo" push -q "$vendor_bare" refs/tags/web-v4.0.68
  git -C "$repo" switch -q v5/main

  # 4. local base/web diverged from origin/base/web -> refuse
  git -C "$repo" update-ref refs/remotes/origin/base/web "$base_sha"
  run_case 1 "divergent origin/base/web rejected" "diverges from origin/base/web" --apply web-v4.0.69
  git -C "$repo" update-ref refs/remotes/origin/base/web "$c67"

  # 5. non-fast-forward vendor tag rejected, base unaffected
  run_case 1 "non-fast-forward vendor tag rejected" "refusing non-fast-forward base move" web-v4.0.68
  if [ "$(git -C "$repo" rev-parse base/web)" = "$c67" ]; then
    printf 'selftest PASS: base unchanged after rejected move\n'
    pass=$((pass + 1))
  else
    printf 'selftest FAIL: base changed after rejected move\n' >&2
    fail=$((fail + 1))
  fi

  # 6. rewritten vendor tag -> fetch rejected, no silent overwrite
  git -C "$repo" push -q -f "$vendor_bare" "$orphan_commit:refs/tags/web-v4.0.67"
  run_case 1 "rewritten vendor tag detected" "may have been rewritten" web-v4.0.67

  printf 'selftest summary: %d passed, %d failed\n' "$pass" "$fail"
  [ "$fail" -eq 0 ]
)

main "$@"
