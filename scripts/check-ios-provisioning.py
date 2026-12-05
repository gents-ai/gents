#!/usr/bin/env python3
"""Check the App Store Connect provisioning profile before archiving."""

import datetime
import json
import pathlib
import plistlib
import sys


def validate(profile, bundle_id, team, now):
    if not isinstance(profile, dict) or not isinstance(profile.get("Entitlements"), dict):
        raise ValueError("The iOS provisioning profile has no entitlements.")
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


def main(path, app_directory):
    app = pathlib.Path(app_directory)
    config = json.loads((app / "src-tauri/tauri.conf.json").read_text())
    ios = json.loads((app / "src-tauri/tauri.ios.conf.json").read_text())["bundle"]["iOS"]
    with open(path, "rb") as stream:
        profile = plistlib.load(stream)
    now = datetime.datetime.now(datetime.timezone.utc).replace(tzinfo=None)
    validate(profile, config["identifier"], ios["developmentTeam"], now)


if __name__ == "__main__":
    try:
        main(*sys.argv[1:])
    except (OSError, plistlib.InvalidFileException):
        sys.exit("Could not read the iOS provisioning profile.")
    except ValueError as error:
        sys.exit(str(error))
