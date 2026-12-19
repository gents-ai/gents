#!/usr/bin/env bash
set -euo pipefail

# Verify that macOS arm64 release builds of `gents` are reproducible across
# distinct target directories, and optionally verify an existing signed `gents`
# CLI binary or CLI CodeDirectory build-rule JSON against a freshly compiled
# local build.

usage() {
  cat <<'EOF'
Usage: verify-reproducible-macos.sh [options]

Options:
  --features LIST          Cargo features for gents-cli (default: vera)
  --provenance PATH        Read git_sha/git_ref/git_tag/git_dirty/source_date_epoch/
                           macosx_deployment_target from a published build-provenance.json
  --approved PATH          Compare the freshly built binary against a signed
                           `GentsRuntime.app`, CLI binary, or build-rule JSON
                           using scripts/macos_code_directory.py
  --entitlements PATH      Base entitlements plist used when packaging/signing
                           the local candidate for --approved comparison
                           (default: release/entitlements.plist)
  --allow-adhoc-flag       Pass --allow-adhoc-flag to macos_code_directory.py
                           when comparing an ad-hoc local build to a signed release
  --expect-unprovisioned   When --approved is an .app, expect an unprovisioned
                           dry-run bundle (no embedded.provisionprofile / CDhash)
  --expect-keychain-group  When --approved is an .app, expect a provisioned
                           keychain-access-groups entitlement
  --core-packs-dir PATH    Optional GENTS_CORE_PACKS_DIR to embed (resolved to an
                           absolute path)
  --require-core-packs     Set GENTS_REQUIRE_CORE_PACKS=1
  --keep-temp              Keep temporary build directories for inspection
EOF
}

features="vera"
provenance_path=""
approved_path=""
entitlements_path=""
allow_adhoc_flag="false"
expect_unprovisioned="false"
expect_keychain_group="false"
core_packs_dir=""
require_core_packs="false"
keep_temp="false"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --features)
      [[ $# -ge 2 ]] || { usage >&2; exit 2; }
      features="$2"
      shift 2
      ;;
    --provenance)
      [[ $# -ge 2 ]] || { usage >&2; exit 2; }
      provenance_path="$2"
      shift 2
      ;;
    --approved)
      [[ $# -ge 2 ]] || { usage >&2; exit 2; }
      approved_path="$2"
      shift 2
      ;;
    --entitlements)
      [[ $# -ge 2 ]] || { usage >&2; exit 2; }
      entitlements_path="$2"
      shift 2
      ;;
    --allow-adhoc-flag)
      allow_adhoc_flag="true"
      shift
      ;;
    --expect-unprovisioned)
      expect_unprovisioned="true"
      shift
      ;;
    --expect-keychain-group)
      expect_keychain_group="true"
      shift
      ;;
    --core-packs-dir)
      [[ $# -ge 2 ]] || { usage >&2; exit 2; }
      core_packs_dir="$2"
      shift 2
      ;;
    --require-core-packs)
      require_core_packs="true"
      shift
      ;;
    --keep-temp)
      keep_temp="true"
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

[[ "$(uname -s)" == "Darwin" && "$(uname -m)" == "arm64" ]] || {
  echo "error: verify-reproducible-macos.sh requires macOS arm64" >&2
  exit 1
}

repo_root="$(cd "$(dirname "$0")/.." && pwd -P)"

resolve_abs_file() {
  local raw="$1"
  [[ -f "${raw}" ]] || { echo "error: file not found: ${raw}" >&2; exit 1; }
  python3 -c 'import pathlib, sys; print(pathlib.Path(sys.argv[1]).resolve())' "${raw}"
}

resolve_abs_path() {
  local raw="$1"
  [[ -e "${raw}" ]] || { echo "error: path not found: ${raw}" >&2; exit 1; }
  python3 - "${raw}" <<'PY'
import pathlib, sys
p = pathlib.Path(sys.argv[1]).resolve()
# If the user passed an extracted archive's `gents` symlink, resolve up to its enclosing .app bundle.
if (
    p.is_file()
    and p.parent.name == "MacOS"
    and p.parent.parent.name == "Contents"
    and p.parent.parent.parent.suffix == ".app"
    and (p.parent.parent / "Info.plist").is_file()
):
    p = p.parent.parent.parent
print(p)
PY
}

resolve_abs_dir() {
  local raw="$1"
  [[ -d "${raw}" ]] || { echo "error: directory not found: ${raw}" >&2; exit 1; }
  (cd "${raw}" && pwd -P)
}

if [[ -n "${provenance_path}" ]]; then
  provenance_path="$(resolve_abs_file "${provenance_path}")"
fi
if [[ -n "${approved_path}" ]]; then
  approved_path="$(resolve_abs_path "${approved_path}")"
fi
if [[ -n "${entitlements_path}" ]]; then
  entitlements_path="$(resolve_abs_file "${entitlements_path}")"
else
  entitlements_path="${repo_root}/release/entitlements.plist"
fi
if [[ -n "${core_packs_dir}" ]]; then
  core_packs_dir="$(resolve_abs_dir "${core_packs_dir}")"
fi

cd "${repo_root}"

work_root="$(mktemp -d "${TMPDIR:-/tmp}/gents-repro-macos.XXXXXX")"
cleanup() {
  if [[ "${keep_temp}" != "true" ]]; then
    rm -rf "${work_root}"
  else
    echo "Kept temporary directory: ${work_root}"
  fi
}
trap cleanup EXIT

git_sha="${GENTS_BUILD_GIT_SHA:-}"
git_ref="${GENTS_BUILD_GIT_REF:-}"
git_tag="${GENTS_BUILD_GIT_TAG:-}"
git_dirty="${GENTS_BUILD_GIT_DIRTY:-}"
source_date_epoch="${SOURCE_DATE_EPOCH:-}"
deployment_target="${MACOSX_DEPLOYMENT_TARGET:-}"

if [[ -n "${provenance_path}" ]]; then
  read_prov() {
    python3 - "${provenance_path}" "$1" <<'PY'
import json, sys
doc = json.loads(open(sys.argv[1], encoding="utf-8").read())
val = doc.get(sys.argv[2], "")
print("" if val is None else str(val))
PY
  }
  [[ -n "${git_sha}" ]] || git_sha="$(read_prov git_sha)"
  [[ -n "${git_ref}" ]] || git_ref="$(read_prov git_ref)"
  [[ -n "${git_tag}" ]] || git_tag="$(read_prov git_tag)"
  [[ -n "${git_dirty}" ]] || git_dirty="$(read_prov git_dirty)"
  [[ -n "${source_date_epoch}" ]] || source_date_epoch="$(read_prov source_date_epoch)"
  [[ -n "${deployment_target}" ]] || deployment_target="$(read_prov macosx_deployment_target)"
fi

[[ -n "${git_sha}" ]] || git_sha="$(git rev-parse HEAD)"
[[ -n "${git_tag}" ]] || git_tag="$(git describe --tags --exact-match HEAD 2>/dev/null || true)"
if [[ -z "${git_ref}" ]]; then
  if [[ -n "${git_tag}" ]]; then
    # Match GitHub Actions tag builds (`release-macos.yml` passes github.ref = refs/tags/<tag>).
    git_ref="refs/tags/${git_tag}"
  else
    git_ref="$(git rev-parse --abbrev-ref HEAD)"
  fi
fi
if [[ -z "${git_dirty}" ]]; then
  if [[ -z "$(git status --porcelain --untracked-files=no)" ]]; then
    git_dirty="false"
  else
    git_dirty="true"
  fi
fi

build_one() {
  local label="$1"
  local target_dir="${work_root}/target-${label}"
  local bin_path="${target_dir}/release/gents"
  local dsym_path="${target_dir}/release/gents.dSYM"
  local signed_copy="${work_root}/gents-${label}.signed"

  mkdir -p "${target_dir}"

  local cargo_args=(
    cargo rustc -p gents-cli --bin gents --release --locked
  )
  if [[ -n "${features}" ]]; then
    cargo_args+=(--features "${features}")
  fi
  cargo_args+=(--)

  local extra_env=(
    "CARGO_INCREMENTAL=0"
    "CARGO_PROFILE_RELEASE_STRIP=false"
    "GENTS_BUILD_GIT_SHA=${git_sha}"
    "GENTS_BUILD_GIT_REF=${git_ref}"
    "GENTS_BUILD_GIT_TAG=${git_tag}"
    "GENTS_BUILD_GIT_DIRTY=${git_dirty}"
    "RUSTC_WRAPPER="
  )
  if [[ -n "${source_date_epoch}" ]]; then
    extra_env+=("SOURCE_DATE_EPOCH=${source_date_epoch}")
  fi
  if [[ -n "${deployment_target}" ]]; then
    extra_env+=("MACOSX_DEPLOYMENT_TARGET=${deployment_target}")
  fi
  if [[ -n "${core_packs_dir}" ]]; then
    extra_env+=("GENTS_CORE_PACKS_DIR=${core_packs_dir}")
  fi
  if [[ "${require_core_packs}" == "true" ]]; then
    extra_env+=("GENTS_REQUIRE_CORE_PACKS=1")
  fi

  env \
    -u RUSTFLAGS \
    -u CARGO_ENCODED_RUSTFLAGS \
    -u CARGO_TARGET_AARCH64_APPLE_DARWIN_RUSTFLAGS \
    -u CFLAGS \
    -u CXXFLAGS \
    "${extra_env[@]}" \
    bash "${repo_root}/scripts/macos-reproducible-env.sh" \
      --workspace-root "${repo_root}" \
      --target-dir "${target_dir}" \
      --append-link-args \
      --exec "${cargo_args[@]}"

  bash "${repo_root}/.github/scripts/prepare-macos-release-dsym.sh" \
    "${bin_path}" "${dsym_path}"

  cp "${bin_path}" "${signed_copy}"
  codesign \
    --force \
    --sign - \
    --identifier "com.source-inc.gents.cli.local-verify.${label}" \
    --options runtime \
    --entitlements "${entitlements_path}" \
    --generate-entitlement-der \
    "${signed_copy}"
}

build_one "alpha"
build_one "beta-longer-path-name"

signed_a="${work_root}/gents-alpha.signed"
signed_b="${work_root}/gents-beta-longer-path-name.signed"

# Compare every code page and page 0 (excluding the 3 signature size fields and
# the 16-byte LC_UUID, which Apple ld derives from pre-strip N_OSO path lengths).
python3 "${repo_root}/scripts/macos_code_directory.py" compare \
  --ignore-uuid \
  "${signed_a}" \
  "${signed_b}"

if [[ -n "${approved_path}" ]]; then
  approved_kind="$(python3 - "${repo_root}" "${approved_path}" <<'PY'
import pathlib, sys
sys.path.insert(0, str(pathlib.Path(sys.argv[1]) / "scripts"))
import macos_code_directory as mcd
rule = mcd.load_rule_or_extract(pathlib.Path(sys.argv[2]))
print(rule["bundle_kind"])
PY
)"

  candidate_for_compare="${signed_a}"
  if [[ "${approved_kind}" == "app" ]]; then
    workspace_version="$(awk '
      /^\[workspace\.package\]$/ { in_ws = 1; next }
      /^\[/ { in_ws = 0 }
      in_ws && $1 == "version" { gsub(/"/, "", $3); print $3; exit }
    ' "${repo_root}/Cargo.toml")"
    local_app="${work_root}/GentsRuntime.app"
    pkg_args=(
      bash "${repo_root}/scripts/package-macos-runtime-app.sh"
      --binary "${work_root}/target-alpha/release/gents"
      --output "${local_app}"
      --version "${workspace_version}"
      --bundle-id "org.local-verify.gents.runtime"
      --sign-identity "-"
      --timestamp none
      --base-entitlements "${entitlements_path}"
    )
    if [[ "${expect_unprovisioned}" != "true" ]]; then
      dummy_profile="${work_root}/local-verify.provisionprofile"
      printf 'local-verify-profile-placeholder' > "${dummy_profile}"
      pkg_args+=(
        --team-id "LOCALVERIF"
        --provision-profile "${dummy_profile}"
        --skip-profile-cms-verify
      )
      if [[ "${expect_keychain_group}" == "true" ]]; then
        pkg_args+=(--keychain-access-group "LOCALVERIF.org.local-verify.gents")
      fi
    fi
    "${pkg_args[@]}"
    candidate_for_compare="${local_app}"
  fi

  compare_args=(
    python3 "${repo_root}/scripts/macos_code_directory.py" compare
    --ignore-uuid
    "${approved_path}"
    "${candidate_for_compare}"
  )
  if [[ "${allow_adhoc_flag}" == "true" ]]; then
    compare_args+=(--allow-adhoc-flag)
  fi
  "${compare_args[@]}"
fi
