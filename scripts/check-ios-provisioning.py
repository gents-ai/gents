#!/usr/bin/env python3
"""Check the App Store Connect provisioning profile and the exported iOS app."""

import datetime
import json
import os
import pathlib
import plistlib
import sys


def validate(profile, bundle_id, team, now):
    if not isinstance(profile, dict) or not isinstance(profile.get("Entitlements"), dict):
        raise ValueError("The iOS provisioning profile has no entitlements.")
    platforms = profile.get("Platform")
    if not isinstance(platforms, list) or "iOS" not in platforms:
        raise ValueError("The provisioning profile must include the iOS platform.")
    certificates = profile.get("DeveloperCertificates")
    if (
        not isinstance(certificates, list)
        or len(certificates) != 1
        or not isinstance(certificates[0], bytes)
        or not certificates[0]
    ):
        raise ValueError("The App Store Connect profile must contain one distribution certificate.")
    entitlements = profile["Entitlements"]
    if entitlements.get("com.apple.developer.team-identifier") != team:
        raise ValueError("The iOS provisioning profile is for a different Apple Developer team.")
    app_id = entitlements.get("application-identifier")
    prefix, _, identifier = app_id.partition(".") if isinstance(app_id, str) else ("", "", "")
    if not prefix or identifier != bundle_id:
        raise ValueError("The iOS provisioning profile must cover the explicit Gents application ID.")
    if (
        "ProvisionedDevices" in profile
        or profile.get("ProvisionsAllDevices", False)
        or entitlements.get("get-task-allow", False) is not False
    ):
        raise ValueError("Use an App Store Connect distribution profile for the iOS archive.")
    expires = profile.get("ExpirationDate")
    if not isinstance(expires, datetime.datetime) or expires <= now:
        raise ValueError("The iOS provisioning profile has expired or has no valid expiration date.")


def check_export(info, entitlements, config, team, app_id, build_number):
    marketing_version = config["version"].split("-", 1)[0].split("+", 1)[0]
    expected_info = {
        "CFBundleIdentifier": config["identifier"],
        "CFBundleShortVersionString": marketing_version,
        "CFBundleVersion": build_number,
        "DTPlatformName": "iphoneos",
    }
    for key, expected in expected_info.items():
        actual = info.get(key)
        if actual != expected:
            raise ValueError(f"Expected {key}={expected!r}, found {actual!r}.")
    if entitlements.get("com.apple.developer.team-identifier") != team:
        raise ValueError("The IPA was signed by a different Apple Developer team.")
    if entitlements.get("application-identifier") != app_id:
        raise ValueError("The signed application identifier differs from the provisioning profile.")
    if entitlements.get("get-task-allow", False) is not False:
        raise ValueError("The IPA contains a development signing entitlement.")


def read_plist(path):
    with open(path, "rb") as stream:
        data = plistlib.load(stream)
    if not isinstance(data, dict):
        raise ValueError(f"Expected a property list dictionary in {path}.")
    return data


def main(path, app_directory, *export):
    app = pathlib.Path(app_directory)
    config = json.loads((app / "src-tauri/tauri.conf.json").read_text())
    ios = json.loads((app / "src-tauri/tauri.ios.conf.json").read_text())["bundle"]["iOS"]
    team = ios["developmentTeam"]
    now = datetime.datetime.now(datetime.timezone.utc).replace(tzinfo=None)
    profile = read_plist(path)
    validate(profile, config["identifier"], team, now)
    if export:
        embedded_path, info_path, entitlements_path = export
        embedded = read_plist(embedded_path)
        validate(embedded, config["identifier"], team, now)
        app_id = profile["Entitlements"]["application-identifier"]
        if embedded["Entitlements"]["application-identifier"] != app_id:
            raise ValueError("The embedded profile has a different application identifier.")
        if embedded["DeveloperCertificates"] != profile["DeveloperCertificates"]:
            raise ValueError("The embedded profile has a different distribution certificate.")
        check_export(
            read_plist(info_path),
            read_plist(entitlements_path),
            config,
            team,
            app_id,
            os.environ["IOS_BUILD_NUMBER"],
        )


if __name__ == "__main__":
    try:
        main(*sys.argv[1:])
    except (OSError, plistlib.InvalidFileException):
        sys.exit("Could not read the iOS signing property lists.")
    except ValueError as error:
        sys.exit(str(error))
