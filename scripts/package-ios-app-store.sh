#!/usr/bin/env bash
set -euo pipefail

if [[ ! "${IOS_BUILD_NUMBER:-}" =~ ^[1-9][0-9]*$ ]]; then
  echo "IOS_BUILD_NUMBER must be a positive decimal integer." >&2
  exit 1
fi

: "${IOS_CERTIFICATE:?Set IOS_CERTIFICATE to the base64 Apple Distribution .p12}"
: "${IOS_CERTIFICATE_PASSWORD:?Set IOS_CERTIFICATE_PASSWORD to the .p12 password}"
: "${IOS_MOBILE_PROVISION:?Set IOS_MOBILE_PROVISION to the base64 App Store Connect profile}"

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo_root/apps/gents-desktop"

scratch="$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/gents-ios-release.XXXXXX")"
trap 'rm -rf "$scratch"' EXIT
export CARGO_TARGET_DIR="$scratch/target"

printf '%s' "$IOS_MOBILE_PROVISION" | /usr/bin/base64 -D > "$scratch/signing.mobileprovision"
/usr/bin/security cms -D -i "$scratch/signing.mobileprovision" -o "$scratch/profile.plist"
python3 "$repo_root/scripts/check-ios-provisioning.py" "$scratch/profile.plist" "$PWD"

ipa="src-tauri/gen/apple/build/arm64/Gents.ipa"
rm -f "$ipa"

unset SDKROOT APPLE_API_KEY APPLE_API_ISSUER APPLE_API_KEY_PATH GENTS_SKIP_TAURI_XCODE_SCRIPT
npm run tauri ios build -- --ci --target aarch64 --export-method app-store-connect \
  --config "{\"bundle\":{\"iOS\":{\"bundleVersion\":\"${IOS_BUILD_NUMBER}\"}}}"

if [[ ! -s "$ipa" ]]; then
  echo "Tauri did not export $ipa." >&2
  exit 1
fi
ditto -x -k "$ipa" "$scratch/ipa"
app="$scratch/ipa/Payload/Gents.app"
codesign --verify --strict "$app"
signature="$(codesign -d --verbose=4 "$app" 2>&1)"
if ! grep -Eq '^Authority=(Apple|iPhone) Distribution:' <<< "$signature"; then
  echo "The IPA must be signed with an Apple Distribution certificate." >&2
  exit 1
fi
codesign -d --entitlements - --xml "$app" > "$scratch/entitlements.plist"

/usr/bin/security cms -D -i "$app/embedded.mobileprovision" -o "$scratch/embedded.plist"
python3 "$repo_root/scripts/check-ios-provisioning.py" "$scratch/profile.plist" "$PWD" \
  "$scratch/embedded.plist" "$app/Info.plist" "$scratch/entitlements.plist"
