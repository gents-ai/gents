#!/usr/bin/env python3
"""Validate a decoded macOS provisioning profile plist before signing GentsRuntime.app."""

from __future__ import annotations

import argparse
import datetime
import plistlib
import sys
from pathlib import Path
from typing import Any


def _to_naive_utc(dt: datetime.datetime) -> datetime.datetime:
    if dt.tzinfo is None:
        return dt
    return dt.astimezone(datetime.timezone.utc).replace(tzinfo=None)


def validate(
    profile: Any,
    bundle_id: str,
    team: str,
    now: datetime.datetime,
    *,
    allow_dev_profile: bool = False,
    require_app_attest_cdhash: bool = True,
    require_keychain_group: str | None = None,
    signing_cert_der: bytes | None = None,
) -> None:
    if not isinstance(profile, dict) or not isinstance(profile.get("Entitlements"), dict):
        raise ValueError("The macOS provisioning profile has no entitlements.")

    platforms = profile.get("Platform")
    if not isinstance(platforms, list) or "OSX" not in platforms:
        raise ValueError("The macOS provisioning profile must declare Platform including 'OSX'.")

    team_ids = profile.get("TeamIdentifier")
    if not isinstance(team_ids, list) or team not in team_ids:
        raise ValueError("The macOS provisioning profile TeamIdentifier must include the signing team.")

    dev_certs = profile.get("DeveloperCertificates")
    if (
        not isinstance(dev_certs, list)
        or not dev_certs
        or not all(isinstance(cert, bytes) and len(cert) > 0 for cert in dev_certs)
    ):
        raise ValueError("The macOS provisioning profile must include non-empty DeveloperCertificates.")
    if signing_cert_der is not None and signing_cert_der not in dev_certs:
        raise ValueError(
            "The signing leaf certificate does not match any certificate in the provisioning profile's DeveloperCertificates."
        )

    entitlements = profile["Entitlements"]
    if entitlements.get("com.apple.developer.team-identifier") != team:
        raise ValueError("The macOS provisioning profile is for a different Apple Developer team.")

    app_id = entitlements.get("com.apple.application-identifier")
    expected_app_id = f"{team}.{bundle_id}"
    if not isinstance(app_id, str) or app_id != expected_app_id:
        raise ValueError(
            f"The macOS provisioning profile must cover explicit application ID {expected_app_id!r} "
            f"(got {app_id!r})."
        )

    if entitlements.get("com.apple.security.get-task-allow", False) is not False:
        raise ValueError("The macOS provisioning profile must not enable com.apple.security.get-task-allow.")
    if entitlements.get("get-task-allow", False) is not False:
        raise ValueError("The macOS provisioning profile must not enable get-task-allow.")

    if not allow_dev_profile:
        if "ProvisionedDevices" in profile or profile.get("ProvisionsAllDevices") is not True:
            raise ValueError(
                "Use a Developer ID distribution provisioning profile (ProvisionsAllDevices=true, no ProvisionedDevices) for macOS releases."
            )

    if require_app_attest_cdhash:
        opt_in = entitlements.get("com.apple.developer.devicecheck.app-attest-opt-in")
        if not isinstance(opt_in, list) or "CDhash" not in opt_in:
            raise ValueError(
                "The macOS provisioning profile must authorize com.apple.developer.devicecheck.app-attest-opt-in = ['CDhash']."
            )

    if require_keychain_group is not None:
        team_prefix = f"{team}."
        if (
            not require_keychain_group.startswith(team_prefix)
            or len(require_keychain_group) <= len(team_prefix)
        ):
            raise ValueError(
                f"Requested keychain-access-groups entry {require_keychain_group!r} must start with {team_prefix!r}."
            )
        groups = entitlements.get("keychain-access-groups")
        wildcard = f"{team}.*"
        if not isinstance(groups, list) or (
            require_keychain_group not in groups and wildcard not in groups
        ):
            raise ValueError(
                f"The macOS provisioning profile keychain-access-groups must authorize {require_keychain_group!r}."
            )

    expires = profile.get("ExpirationDate")
    if not isinstance(expires, datetime.datetime) or _to_naive_utc(expires) <= _to_naive_utc(now):
        raise ValueError("The macOS provisioning profile has expired or has no valid expiration date.")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Validate a decoded macOS provisioning profile plist."
    )
    parser.add_argument("profile_plist", type=Path)
    parser.add_argument("--bundle-id", required=True)
    parser.add_argument("--team", required=True)
    parser.add_argument(
        "--allow-dev-profile",
        action="store_true",
        help="Allow an Apple Development profile (for local third-party re-signing)",
    )
    parser.add_argument(
        "--no-require-app-attest-cdhash",
        action="store_true",
        help="Do not require com.apple.developer.devicecheck.app-attest-opt-in = ['CDhash']",
    )
    parser.add_argument(
        "--require-keychain-group",
        default=None,
        help="Require keychain-access-groups to authorize this exact access group",
    )
    parser.add_argument(
        "--signing-cert-der",
        type=Path,
        default=None,
        help="DER-encoded leaf signing certificate that must appear in DeveloperCertificates",
    )
    args = parser.parse_args(argv)

    try:
        with args.profile_plist.open("rb") as stream:
            profile = plistlib.load(stream)
    except (OSError, plistlib.InvalidFileException):
        print("error: Could not read the macOS provisioning profile plist.", file=sys.stderr)
        return 1

    signing_cert_der: bytes | None = None
    if args.signing_cert_der is not None:
        try:
            signing_cert_der = args.signing_cert_der.read_bytes()
        except OSError:
            print(f"error: Could not read signing certificate DER: {args.signing_cert_der}", file=sys.stderr)
            return 1

    now = datetime.datetime.now(datetime.timezone.utc).replace(tzinfo=None)
    try:
        validate(
            profile,
            args.bundle_id,
            args.team,
            now,
            allow_dev_profile=args.allow_dev_profile,
            require_app_attest_cdhash=not args.no_require_app_attest_cdhash,
            require_keychain_group=args.require_keychain_group,
            signing_cert_der=signing_cert_der,
        )
    except ValueError as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
