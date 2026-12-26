#!/usr/bin/env bash
set -euo pipefail

# Package and sign the stripped macOS `gents` binary as a minimal headless
# single-executable `.app` bundle (`GentsRuntime.app`) suitable for:
#   - Apple notarization + stapling + Gatekeeper (`spctl --assess`),
#   - Provisioned restricted entitlements (`keychain-access-groups` and macOS 27
#     App Attest `com.apple.developer.devicecheck.app-attest-opt-in = [CDhash]`),
#   - Team-independent ("devproof") verification via `scripts/macos_code_directory.py`.
#
# Both CI (`release-macos.yml`) and third-party re-signers use this script so
# `Contents/Info.plist` and `Contents/_CodeSignature/CodeResources` follow the
# exact canonical template across Apple Developer teams.

usage() {
  cat <<'EOF'
Usage: package-macos-runtime-app.sh [options]

Required options:
  --binary PATH                 Path to stripped arm64 `gents` Mach-O executable
  --output PATH                 Destination .app bundle path (must end in .app)
  --version VERSION             Release version (numeric prefix written to CFBundleShortVersionString/CFBundleVersion)
  --bundle-id ID                CFBundleIdentifier (e.g. com.source-inc.gents.cli)
  --sign-identity IDENTITY      codesign identity name/fingerprint, or "-" for ad-hoc dry-run

Optional options:
  --team-id TEAM                Apple Team ID (required when --provision-profile is set)
  --provision-profile PATH      Path to .provisionprofile to embed at Contents/embedded.provisionprofile
  --keychain PATH               Keychain path forwarded to `codesign --keychain`
  --timestamp MODE              "timestamp" (default for non-adhoc) or "none"
  --base-entitlements PATH      Base entitlements plist (default: release/entitlements.plist)
  --keychain-access-group GRP   Add exact keychain-access-groups entry (must start with <TEAM>.)
  --min-os-version VERSION      LSMinimumSystemVersion (default: $MACOSX_DEPLOYMENT_TARGET or 11.0)
  --allow-dev-profile           Allow an Apple Development provisioning profile (for local re-signing)
  --skip-profile-cms-verify     Test-only: embed profile bytes without CMS decoding (only valid with --sign-identity -)
EOF
}

binary_path=""
output_app=""
release_version=""
bundle_id=""
sign_identity=""
team_id=""
provision_profile=""
keychain_path=""
timestamp_mode=""
base_entitlements=""
keychain_access_group=""
min_os_version="${MACOSX_DEPLOYMENT_TARGET:-11.0}"
allow_dev_profile="false"
skip_profile_cms_verify="false"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --binary)
      [[ $# -ge 2 ]] || { usage >&2; exit 2; }
      binary_path="$2"
      shift 2
      ;;
    --output)
      [[ $# -ge 2 ]] || { usage >&2; exit 2; }
      output_app="$2"
      shift 2
      ;;
    --version)
      [[ $# -ge 2 ]] || { usage >&2; exit 2; }
      release_version="$2"
      shift 2
      ;;
    --bundle-id)
      [[ $# -ge 2 ]] || { usage >&2; exit 2; }
      bundle_id="$2"
      shift 2
      ;;
    --sign-identity)
      [[ $# -ge 2 ]] || { usage >&2; exit 2; }
      sign_identity="$2"
      shift 2
      ;;
    --team-id)
      [[ $# -ge 2 ]] || { usage >&2; exit 2; }
      team_id="$2"
      shift 2
      ;;
    --provision-profile)
      [[ $# -ge 2 ]] || { usage >&2; exit 2; }
      provision_profile="$2"
      shift 2
      ;;
    --keychain)
      [[ $# -ge 2 ]] || { usage >&2; exit 2; }
      keychain_path="$2"
      shift 2
      ;;
    --timestamp)
      [[ $# -ge 2 ]] || { usage >&2; exit 2; }
      timestamp_mode="$2"
      shift 2
      ;;
    --base-entitlements)
      [[ $# -ge 2 ]] || { usage >&2; exit 2; }
      base_entitlements="$2"
      shift 2
      ;;
    --keychain-access-group)
      [[ $# -ge 2 ]] || { usage >&2; exit 2; }
      keychain_access_group="$2"
      shift 2
      ;;
    --min-os-version)
      [[ $# -ge 2 ]] || { usage >&2; exit 2; }
      min_os_version="$2"
      shift 2
      ;;
    --allow-dev-profile)
      allow_dev_profile="true"
      shift
      ;;
    --skip-profile-cms-verify)
      skip_profile_cms_verify="true"
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "error: unknown argument: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

[[ "$(uname -s)" == "Darwin" ]] || { echo "error: macOS is required" >&2; exit 1; }
[[ -n "${binary_path}" && -f "${binary_path}" ]] || { echo "error: --binary must name an existing file" >&2; exit 2; }
[[ -n "${output_app}" && "${output_app}" == *.app ]] || { echo "error: --output must end in .app" >&2; exit 2; }
[[ -n "${release_version}" ]] || { echo "error: --version is required" >&2; exit 2; }
[[ -n "${bundle_id}" && "${bundle_id}" =~ ^[A-Za-z0-9.-]+$ ]] || { echo "error: invalid --bundle-id '${bundle_id}'" >&2; exit 2; }
[[ -n "${sign_identity}" ]] || { echo "error: --sign-identity is required" >&2; exit 2; }
[[ "${min_os_version}" =~ ^[0-9]+(\.[0-9]+){0,2}$ ]] || {
  echo "error: invalid --min-os-version '${min_os_version}'" >&2
  exit 2
}

# Apple requires numeric period-separated values for CFBundleShortVersionString
# and CFBundleVersion (strip prerelease/build metadata such as -rc8).
bundle_version="${release_version%%-*}"
bundle_version="${bundle_version%%+*}"
if [[ ! "${bundle_version}" =~ ^[0-9]+(\.[0-9]+){0,2}$ ]]; then
  echo "error: --version '${release_version}' does not start with a numeric version (got '${bundle_version}')" >&2
  exit 2
fi

repo_root="$(cd "$(dirname "$0")/.." && pwd -P)"
if [[ -z "${base_entitlements}" ]]; then
  base_entitlements="${repo_root}/release/entitlements.plist"
fi
[[ -f "${base_entitlements}" ]] || { echo "error: base entitlements not found: ${base_entitlements}" >&2; exit 1; }

if [[ "${sign_identity}" != "-" && -z "${provision_profile}" ]]; then
  echo "error: signed GentsRuntime.app builds require --provision-profile (for App Attest CDhash and restricted entitlements)" >&2
  exit 2
fi
if [[ "${skip_profile_cms_verify}" == "true" && "${sign_identity}" != "-" ]]; then
  echo "error: --skip-profile-cms-verify is allowed only with --sign-identity -" >&2
  exit 2
fi
if [[ -n "${provision_profile}" ]]; then
  [[ -f "${provision_profile}" ]] || { echo "error: provisioning profile not found: ${provision_profile}" >&2; exit 1; }
  [[ -n "${team_id}" && "${team_id}" =~ ^[A-Za-z0-9]+$ ]] || {
    echo "error: --team-id is required when --provision-profile is set" >&2
    exit 2
  }
fi
if [[ -n "${keychain_access_group}" ]]; then
  if [[ -z "${provision_profile}" ]]; then
    echo "error: --keychain-access-group requires --provision-profile (AMFI kills unprovisioned keychain-access-groups)" >&2
    exit 2
  fi
  if [[ "${keychain_access_group}" != "${team_id}."* || "${keychain_access_group}" == "${team_id}." ]]; then
    echo "error: --keychain-access-group '${keychain_access_group}' must start with '${team_id}.'" >&2
    exit 2
  fi
fi

if [[ -z "${timestamp_mode}" ]]; then
  if [[ "${sign_identity}" == "-" ]]; then
    timestamp_mode="none"
  else
    timestamp_mode="timestamp"
  fi
fi
case "${timestamp_mode}" in
  timestamp) timestamp_arg="--timestamp" ;;
  none) timestamp_arg="--timestamp=none" ;;
  *)
    echo "error: unsupported --timestamp '${timestamp_mode}' (use timestamp or none)" >&2
    exit 2
    ;;
esac

scratch="$(mktemp -d "${TMPDIR:-/tmp}/gents-runtime-app.XXXXXX")"
cleanup() {
  rm -rf "${scratch}"
}
trap cleanup EXIT INT TERM

profile_plist="${scratch}/profile.plist"
if [[ -n "${provision_profile}" && "${skip_profile_cms_verify}" != "true" ]]; then
  /usr/bin/security cms -D -i "${provision_profile}" -o "${profile_plist}"
  check_args=(
    python3 "${repo_root}/scripts/check-macos-provisioning.py"
    "${profile_plist}"
    --bundle-id "${bundle_id}"
    --team "${team_id}"
  )
  if [[ "${allow_dev_profile}" == "true" ]]; then
    check_args+=(--allow-dev-profile)
  fi
  if [[ -n "${keychain_access_group}" ]]; then
    check_args+=(--require-keychain-group "${keychain_access_group}")
  fi
  "${check_args[@]}"
fi

staged_app="${scratch}/GentsRuntime.app"
mkdir -p "${staged_app}/Contents/MacOS"
install -m 0755 "${binary_path}" "${staged_app}/Contents/MacOS/gents"
codesign --remove-signature "${staged_app}/Contents/MacOS/gents" 2>/dev/null || true

if [[ -n "${provision_profile}" ]]; then
  install -m 0644 "${provision_profile}" "${staged_app}/Contents/embedded.provisionprofile"
fi

# Write Info.plist in Apple plutil's canonical XML serialization (sorted keys,
# tabs) so any re-signer replacing CFBundleIdentifier produces byte-identical
# prefix/suffix bytes for CodeDirectory slot -1 template verification.
python3 - "${staged_app}/Contents/Info.plist" "${bundle_id}" "${bundle_version}" "${min_os_version}" <<'PY'
import plistlib
import sys
from pathlib import Path

info_path = Path(sys.argv[1])
bundle_id = sys.argv[2]
version = sys.argv[3]
min_os = sys.argv[4]

payload = {
    "CFBundleExecutable": "gents",
    "CFBundleIdentifier": bundle_id,
    "CFBundleInfoDictionaryVersion": "6.0",
    "CFBundleName": "GentsRuntime",
    "CFBundlePackageType": "APPL",
    "CFBundleShortVersionString": version,
    "CFBundleVersion": version,
    "LSBackgroundOnly": True,
    "LSMinimumSystemVersion": min_os,
}
info_path.write_bytes(plistlib.dumps(payload, fmt=plistlib.FMT_XML, sort_keys=True))
PY
plutil -convert xml1 "${staged_app}/Contents/Info.plist"
plutil -lint "${staged_app}/Contents/Info.plist" >/dev/null

rendered_entitlements="${scratch}/entitlements.plist"
python3 - "${base_entitlements}" "${rendered_entitlements}" \
  "${provision_profile:+1}" "${team_id}" "${bundle_id}" "${keychain_access_group}" <<'PY'
import plistlib
import sys
from pathlib import Path

base_path = Path(sys.argv[1])
out_path = Path(sys.argv[2])
has_profile = sys.argv[3] == "1"
team_id = sys.argv[4]
bundle_id = sys.argv[5]
keychain_group = sys.argv[6]

ent = plistlib.loads(base_path.read_bytes())
if not isinstance(ent, dict):
    sys.exit("error: base entitlements plist must be a dictionary")

if has_profile:
    ent["com.apple.application-identifier"] = f"{team_id}.{bundle_id}"
    ent["com.apple.developer.devicecheck.app-attest-opt-in"] = ["CDhash"]
    ent["com.apple.developer.team-identifier"] = team_id
    if keychain_group:
        ent["keychain-access-groups"] = [keychain_group]

out_path.write_bytes(plistlib.dumps(ent, fmt=plistlib.FMT_XML, sort_keys=True))
PY
plutil -convert xml1 "${rendered_entitlements}"
plutil -lint "${rendered_entitlements}" >/dev/null

codesign_args=(
  --force
  --sign "${sign_identity}"
  --options runtime
  --entitlements "${rendered_entitlements}"
  --generate-entitlement-der
  "${timestamp_arg}"
)
if [[ -n "${keychain_path}" ]]; then
  codesign_args+=(--keychain "${keychain_path}")
fi
codesign "${codesign_args[@]}" "${staged_app}"
codesign --verify --deep --strict --verbose=2 "${staged_app}"

if [[ "${sign_identity}" != "-" && -n "${provision_profile}" ]]; then
  sig_info="$(codesign -d -vv "${staged_app}" 2>&1)"
  if ! grep -Fxq "TeamIdentifier=${team_id}" <<< "${sig_info}"; then
    echo "error: signed bundle TeamIdentifier does not match --team-id '${team_id}'" >&2
    exit 1
  fi
  codesign -d --extract-certificates="${scratch}/cert" "${staged_app}" >/dev/null 2>&1
  if [[ ! -s "${scratch}/cert0" ]]; then
    echo "error: failed to extract leaf signing certificate from ${staged_app}" >&2
    exit 1
  fi
  cert_check_args=(
    python3 "${repo_root}/scripts/check-macos-provisioning.py"
    "${profile_plist}"
    --bundle-id "${bundle_id}"
    --team "${team_id}"
    --signing-cert-der "${scratch}/cert0"
  )
  if [[ "${allow_dev_profile}" == "true" ]]; then
    cert_check_args+=(--allow-dev-profile)
  fi
  if [[ -n "${keychain_access_group}" ]]; then
    cert_check_args+=(--require-keychain-group "${keychain_access_group}")
  fi
  "${cert_check_args[@]}"
fi

mkdir -p "$(dirname "${output_app}")"
rm -rf "${output_app}"
mv "${staged_app}" "${output_app}"
printf 'Packaged and signed macOS runtime bundle: %s\n' "${output_app}"
