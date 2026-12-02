#!/usr/bin/env bash
# Builds the desktop app as a debug Android APK for arm64 phones, signed with
# this machine's debug key. Nothing here is a release build.
#
# Needs: the Rust target aarch64-linux-android, JDK 17 (JAVA_HOME), and the
# Android SDK (ANDROID_HOME) with platform android-36, build-tools and an NDK.
# ANDROID_NDK_VERSION picks the NDK (the newest installed otherwise), and
# GENTS_ANDROID_PROFILE the Cargo profile (fast-dev otherwise).
#
# Output: apps/gents-desktop/src-tauri/gen/android/app/build/outputs/apk/
#         universal/debug/app-universal-debug.apk
# Install over an earlier build, keeping its data: adb install -r <apk>
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
profile=${GENTS_ANDROID_PROFILE:-fast-dev}

: "${JAVA_HOME:?set JAVA_HOME to a JDK 17}"
rustup target list --installed 2>/dev/null | grep -qx aarch64-linux-android || {
  echo "the Rust target aarch64-linux-android isn't installed: rustup target add aarch64-linux-android" >&2
  echo "(a cargo not managed by rustup, first on PATH, has no Android target)" >&2
  exit 1
}
case "$(uname -s)" in
  Darwin) host=darwin-x86_64 sdk_default=$HOME/Library/Android/sdk ;;
  Linux) host=linux-x86_64 sdk_default=$HOME/Android/Sdk ;;
  *) echo "Android builds run on macOS or Linux" >&2; exit 1 ;;
esac
export ANDROID_HOME=${ANDROID_HOME:-$sdk_default}
ndk_version=${ANDROID_NDK_VERSION:-$( (ls "$ANDROID_HOME/ndk" 2>/dev/null || true) | sort -V | tail -1)}
[ -n "$ndk_version" ] || { echo "no NDK under $ANDROID_HOME/ndk" >&2; exit 1; }
export NDK_HOME=$ANDROID_HOME/ndk/$ndk_version
export ANDROID_NDK_HOME=$NDK_HOME ANDROID_NDK_ROOT=$NDK_HOME

# the NDK names its prebuilt folder darwin-x86_64 on Apple silicon too
llvm=$NDK_HOME/toolchains/llvm/prebuilt/$host
api=24
export ANDROID_ABI=arm64-v8a ANDROID_PLATFORM=android-$api
export CC_aarch64_linux_android=$llvm/bin/aarch64-linux-android$api-clang
export CXX_aarch64_linux_android=$llvm/bin/aarch64-linux-android$api-clang++
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=$CC_aarch64_linux_android
# vendored OpenSSL looks for a target-prefixed ranlib the NDK doesn't ship
export AR_aarch64_linux_android=$llvm/bin/llvm-ar
export RANLIB_aarch64_linux_android=$llvm/bin/llvm-ranlib
export BINDGEN_EXTRA_CLANG_ARGS_aarch64_linux_android="--sysroot=$llvm/sysroot --target=aarch64-linux-android$api"

# crates that build C or C++ through CMake take the NDK's toolchain
toolchain=$(mktemp -t gents-android-toolchain.XXXXXX)
trap 'rm -f "$toolchain"' EXIT
cat > "$toolchain" <<EOF
set(ANDROID_ABI arm64-v8a)
set(ANDROID_PLATFORM android-$api)
include($NDK_HOME/build/cmake/android.toolchain.cmake)
EOF
export CMAKE_TOOLCHAIN_FILE_aarch64_linux_android=$toolchain

# an unstripped debug library passes the APK's zip32 size limit
profile_var=CARGO_PROFILE_$(echo "$profile" | tr 'a-z-' 'A-Z_')_STRIP
export "$profile_var"=debuginfo

cd "$root/apps/gents-desktop"
npx tauri android build --debug --apk --target aarch64 --ci -- --profile "$profile"
