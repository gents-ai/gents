#!/bin/sh
set -eu

if [ "$#" -ne 1 ]; then
  echo "usage: [GENTS_GLIBC_SUITE=bullseye|bookworm] $0 /absolute/path/to/gents-glibc-<suite>-x86_64.tar.gz" >&2
  exit 2
fi

suite=${GENTS_GLIBC_SUITE:-bullseye}
case "${suite}" in
  bullseye)
    base_image="debian:bullseye-slim"
    ssl_pkg="libssl1.1"
    ssl_libs="/usr/lib/x86_64-linux-gnu/libcrypto.so.1.1 /usr/lib/x86_64-linux-gnu/libssl.so.1.1"
    ;;
  bookworm)
    base_image="debian:bookworm-slim"
    ssl_pkg="libssl3"
    ssl_libs="/usr/lib/x86_64-linux-gnu/libcrypto.so.3 /usr/lib/x86_64-linux-gnu/libssl.so.3"
    ;;
  *)
    echo "unsupported GENTS_GLIBC_SUITE: ${suite} (expected bullseye or bookworm)" >&2
    exit 2
    ;;
esac

output_path=$1
case "${output_path}" in
  /*) ;;
  *)
    echo "output path must be absolute" >&2
    exit 2
    ;;
esac

output_dir=$(dirname "${output_path}")
output_name=$(basename "${output_path}")
case "${output_name}" in
  *[!A-Za-z0-9._-]*)
    echo "output filename contains unsupported characters" >&2
    exit 2
    ;;
esac

mkdir -p "${output_dir}"
docker run --rm --platform linux/amd64 \
  -e GENTS_BUNDLE_OUTPUT_NAME="${output_name}" \
  -e GENTS_SSL_PKG="${ssl_pkg}" \
  -e GENTS_SSL_LIBS="${ssl_libs}" \
  -v "${output_dir}:/out" \
  "${base_image}" \
  sh -c '
    set -eu
    apt-get update >/dev/null
    DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
      liblzma5 "${GENTS_SSL_PKG}" libstdc++6 >/dev/null
    mkdir -p /tmp/gents-glibc
    # shellcheck disable=SC2086
    cp -L \
      /lib64/ld-linux-x86-64.so.2 \
      /lib/x86_64-linux-gnu/libc.so.6 \
      /lib/x86_64-linux-gnu/libdl.so.2 \
      /lib/x86_64-linux-gnu/libgcc_s.so.1 \
      /lib/x86_64-linux-gnu/libm.so.6 \
      /lib/x86_64-linux-gnu/libnss_dns.so.2 \
      /lib/x86_64-linux-gnu/libnss_files.so.2 \
      /lib/x86_64-linux-gnu/libpthread.so.0 \
      /lib/x86_64-linux-gnu/libresolv.so.2 \
      /lib/x86_64-linux-gnu/libutil.so.1 \
      /lib/x86_64-linux-gnu/liblzma.so.5 \
      ${GENTS_SSL_LIBS} \
      /usr/lib/x86_64-linux-gnu/libstdc++.so.6 \
      /tmp/gents-glibc/
    tar -C /tmp/gents-glibc -czf "/out/${GENTS_BUNDLE_OUTPUT_NAME}" .
  '

echo "wrote ${output_path}"
