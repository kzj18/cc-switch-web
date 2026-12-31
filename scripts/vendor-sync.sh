#!/usr/bin/env bash
# 把 base/web 快进到 dowdsa 的新 Web tag，并把 v5/main 的 overlay rebase 过去。
#
# 用法:
#   scripts/vendor-sync.sh                        # 取回 vendor tags 并显示最新 tag（试算）
#   scripts/vendor-sync.sh web-v4.0.67            # 试算升级到指定 tag
#   scripts/vendor-sync.sh web-v4.0.67 --apply    # 真正移动 base/web + rebase v5/main
#
# 约束:
#   - base/web 只能 fast-forward 到 vendor tag（永不直接提交）
#   - v5/main 只允许 overlay 提交；rebase 冲突必须人工解决后再继续
set -euo pipefail

cd "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

vendor_remote="${VENDOR_REMOTE:-vendor}"
vendor_url="${VENDOR_URL:-https://github.com/dowdsa/cc-switch-web.git}"
vendor_ref_prefix="refs/vendor-tags"

info() { printf '[vendor-sync] %s\n' "$*"; }
die() { printf '[vendor-sync] %s\n' "$*" >&2; exit 1; }

[ -z "$(git status --porcelain --untracked-files=no)" ] || die "working tree has tracked modifications; commit or stash first"

target=""
apply=0
for arg in "$@"; do
  case "$arg" in
    --apply) apply=1 ;;
    -*) die "unknown option: $arg" ;;
    *) [ -z "$target" ] || die "multiple tags given"; target="$arg" ;;
  esac
done

# 1) 取 dowdsa 的 web-* tag（只写入 refs/vendor-tags，不污染 refs/tags）
if git remote get-url "$vendor_remote" >/dev/null 2>&1; then
  git fetch --no-tags "$vendor_remote" "+refs/tags/web-*:${vendor_ref_prefix}/web-*"
else
  git fetch --no-tags "$vendor_url" "+refs/tags/web-*:${vendor_ref_prefix}/web-*"
fi

if [ -z "$target" ]; then
  target="$(git for-each-ref --sort=-creatordate --format='%(refname:strip=3)' "${vendor_ref_prefix}" | head -n 1)"
  [ -n "$target" ] || die "no vendor tags fetched"
fi
target_ref="${vendor_ref_prefix}/${target}"
git rev-parse --verify --quiet "${target_ref}^{commit}" >/dev/null 2>&1 || die "vendor tag not found: $target"
target_commit="$(git rev-parse "${target_ref}^{commit}")"

current_base="$(git rev-parse refs/heads/base/web)"
if [ "$current_base" = "$target_commit" ]; then
  info "base/web already at $target ($target_commit)"
  exit 0
fi

# 2) 只允许快进：旧 base 必须是新 tag 的祖先
if ! git merge-base --is-ancestor "$current_base" "$target_commit"; then
  die "base/web ($current_base) is not an ancestor of $target ($target_commit); refusing non-fast-forward base move"
fi

old_base_short="$(git rev-parse --short "$current_base")"
target_short="$(git rev-parse --short "$target_commit")"
info "base/web: $old_base_short -> $target_short ($target)"
info "base 更新涉及的文件（前 20 行）:"
git diff --stat "$current_base" "$target_commit" | tail -n 20

if [ "$apply" -ne 1 ]; then
  info "dry run only; rerun with --apply to fast-forward base/web and rebase v5/main"
  exit 0
fi

current_branch="$(git branch --show-current)"

# 3) 快进 base/web（不切换工作树）
git branch -f base/web "$target_commit"
info "base/web fast-forwarded to $target_short"

# 4) rebase overlay
git switch v5/main
if git rebase --onto base/web "$current_base" v5/main; then
  info "v5/main rebased onto base/web ($target_short)."
  info "next: bash scripts/overlay-guard.sh base/web && node scripts/web-parity.mjs --strict, then build/test and tag v5.x."
else
  printf '[vendor-sync] rebase stopped with conflicts. Resolve them, git add, git rebase --continue.\n' >&2
  printf '[vendor-sync] to abort: git rebase --abort && git branch -f base/web %s\n' "$old_base_short" >&2
  exit 1
fi
if [ "$current_branch" != "v5/main" ]; then
  info "note: you were on '$current_branch'; now on v5/main"
fi
