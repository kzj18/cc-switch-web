#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat <<'EOF'
Usage: package-web-bundle.sh --binary <path> --out-dir <dir> [options]

Pack a Linux cc-switch release binary with its dynamic loader, recursive ldd
dependencies, and NSS libraries into a self-contained bundle runnable natively
on older glibc hosts (such as Ubuntu 20.04 / glibc 2.31) via --inhibit-cache.

Options:
  --binary <path>    Path to the compiled executable (required)
  --out-dir <dir>    Output directory receiving bundle/, cc-switch.sha256, BUNDLE-META.txt (required)
  --tarball <path>   Optional .tar.gz path to archive bundle/ + metadata (+ <tarball>.sha256)
  --version <ver>    Optional version label recorded in BUNDLE-META.txt
  --commit <sha>     Optional git commit SHA recorded in BUNDLE-META.txt
  --help             Show this help message
EOF
}

binary=""
out_dir=""
tarball=""
version="unknown"
commit="unknown"

while [ "$#" -gt 0 ]; do
  case "$1" in
    --binary) binary="${2:-}"; shift 2 ;;
    --out-dir) out_dir="${2:-}"; shift 2 ;;
    --tarball) tarball="${2:-}"; shift 2 ;;
    --version) version="${2:-}"; shift 2 ;;
    --commit) commit="${2:-}"; shift 2 ;;
    --help|-h) usage; exit 0 ;;
    *) printf 'unknown argument: %s\n' "$1" >&2; usage >&2; exit 2 ;;
  esac
done

[ -n "$binary" ] && [ -x "$binary" ] || { printf 'missing or non-executable --binary: %s\n' "$binary" >&2; exit 1; }
[ -n "$out_dir" ] || { printf '--out-dir is required\n' >&2; exit 1; }

bundle_dir="$out_dir/bundle"
stage_dir="$out_dir/bundle.tmp.$$"
cleanup() { rm -rf -- "$stage_dir"; }
trap cleanup EXIT

rm -rf -- "$stage_dir"
mkdir -p -- "$stage_dir/lib"
install -m 755 "$binary" "$stage_dir/cc-switch"

loader="$(ldd "$stage_dir/cc-switch" | awk '/ld-linux/ {print $1; exit}')"
[ -n "$loader" ] && [ -f "$loader" ] || { printf 'ldd did not locate ld-linux loader for %s\n' "$binary" >&2; exit 1; }
loader_base="$(basename "$loader")"
cp -L "$loader" "$stage_dir/lib/$loader_base"

seen=" $loader_base "
queue=("$stage_dir/cc-switch")

for extra in libnss_files.so.2 libnss_dns.so.2 libresolv.so.2; do
  found="$(ldconfig -p | awk -v n="$extra" '$1==n {print $NF; exit}')"
  if [ -n "$found" ] && [ -f "$found" ]; then
    case "$seen" in
      *" $extra "*) ;;
      *)
        cp -L "$found" "$stage_dir/lib/$extra"
        seen="${seen}${extra} "
        queue+=("$stage_dir/lib/$extra")
        ;;
    esac
  else
    printf 'warning: optional NSS lib not found in ldconfig: %s\n' "$extra" >&2
  fi
done

while [ "${#queue[@]}" -gt 0 ]; do
  target="${queue[0]}"
  queue=("${queue[@]:1}")
  while read -r name rest; do
    case "$rest" in
      "=>"*)
        path="${rest#=> }"
        path="${path%% *}"
        [ -n "$path" ] && [ -f "$path" ] || continue
        ;;
      "("*)
        path="$name"
        [ -f "$path" ] || continue
        ;;
      *)
        continue
        ;;
    esac
    base="$(basename "$path")"
    case "$seen" in *" $base "*) continue ;; esac
    seen="${seen}${base} "
    cp -L "$path" "$stage_dir/lib/$base"
    queue+=("$stage_dir/lib/$base")
  done < <(ldd "$target" 2>/dev/null || true)
done

cat > "$stage_dir/run-web.sh" <<RUNNER
#!/usr/bin/env bash
dir="\$(cd "\$(dirname "\${BASH_SOURCE[0]}")" && pwd)"
exec "\$dir/lib/${loader_base}" --inhibit-cache --library-path "\$dir/lib" "\$dir/cc-switch" "\$@"
RUNNER
chmod 755 "$stage_dir/run-web.sh"

# Verify zero unresolved dependencies under the bundled loader with cache inhibited.
missing_output="$("$stage_dir/lib/$loader_base" --inhibit-cache --library-path "$stage_dir/lib" --list "$stage_dir/cc-switch" | grep 'not found' || true)"
if [ -n "$missing_output" ]; then
  printf 'bundle has unresolved shared libraries:\n%s\n' "$missing_output" >&2
  exit 1
fi

for required in "$loader_base" libc.so.6 libssl.so.3 libnss_files.so.2 libnss_dns.so.2 libresolv.so.2 libwebkit2gtk-4.1.so.0; do
  [ -f "$stage_dir/lib/$required" ] || { printf 'bundle missing required library: %s\n' "$required" >&2; exit 1; }
done

mkdir -p -- "$out_dir"
rm -rf -- "$bundle_dir"
mv "$stage_dir" "$bundle_dir"
trap - EXIT

artifact_hash="$(sha256sum "$bundle_dir/cc-switch" | cut -d' ' -f1)"
bundle_sha256="$(cd "$bundle_dir" && find . -type f -print0 | LC_ALL=C sort -z | xargs -0 sha256sum | sha256sum | cut -d' ' -f1)"
lib_count="$(find "$bundle_dir/lib" -type f | wc -l | tr -d ' ')"
arch="$(uname -m)"

printf '%s\n' "$artifact_hash" > "$out_dir/cc-switch.sha256"
cat > "$out_dir/BUNDLE-META.txt" <<META
version=$version
commit=$commit
arch=$arch
loader=$loader_base
lib_count=$lib_count
cc_switch_sha256=$artifact_hash
bundle_sha256=$bundle_sha256
built_at=$(date -u +%Y-%m-%dT%H:%M:%SZ)
META

printf 'bundle ready: dir=%s libs=%s cc_switch_sha256=%s bundle_sha256=%s\n' \
  "$bundle_dir" "$lib_count" "$artifact_hash" "$bundle_sha256"

if [ -n "$tarball" ]; then
  mkdir -p -- "$(dirname "$tarball")"
  tar -C "$out_dir" -czf "$tarball" bundle cc-switch.sha256 BUNDLE-META.txt
  tarball_hash="$(sha256sum "$tarball" | cut -d' ' -f1)"
  printf '%s  %s\n' "$tarball_hash" "$(basename "$tarball")" > "$tarball.sha256"
  printf 'tarball ready: %s sha256=%s\n' "$tarball" "$tarball_hash"
fi
