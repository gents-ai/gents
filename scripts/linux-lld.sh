#!/usr/bin/env bash
set -euo pipefail


icf_args=()
is_shared=0
expect_out=0
out_path=""
for arg in "$@"; do
  if [ "$expect_out" = 1 ]; then
    out_path="$arg"
    expect_out=0
    continue
  fi
  case "$arg" in
    -o) expect_out=1 ;;
    -shared) is_shared=1 ;;
  esac
done
if [ "$is_shared" = 0 ]; then
  case "$out_path" in
    */release/deps/*|*/release/build/*/out/*)
      case "$out_path" in
        */build_script_build|*/build_script_build-*) ;;
        *) icf_args=("-Wl,--icf=all") ;;
      esac
      ;;
  esac
fi

if command -v mold >/dev/null 2>&1; then
  exec cc -fuse-ld=mold ${icf_args[@]+"${icf_args[@]}"} "$@"
fi

if command -v ld.lld >/dev/null 2>&1; then
  exec cc -fuse-ld=lld ${icf_args[@]+"${icf_args[@]}"} "$@"
fi

sysroot="$(rustc --print sysroot 2>/dev/null || true)"
if [ -n "$sysroot" ]; then
  for gccld in "$sysroot"/lib/rustlib/*/bin/gcc-ld; do
    if [ -x "$gccld/ld.lld" ]; then
      exec cc -fuse-ld=lld -B"$gccld" ${icf_args[@]+"${icf_args[@]}"} "$@"
    fi
  done
fi

exec cc "$@"
