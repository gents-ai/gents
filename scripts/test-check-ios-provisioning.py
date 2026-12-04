import datetime
from pathlib import Path
import runpy
import unittest


validate = runpy.run_path(str(Path(__file__).with_name("check-ios-provisioning.py")))["validate"]
NOW = datetime.datetime(2026, 12, 4)
TEAM = "TEAM"
BUNDLE = "com.example.test"


class ProfileTests(unittest.TestCase):
    def setUp(self):
        self.profile = {
            "Entitlements": {
                "application-identifier": "PREFIX." + BUNDLE,
                "com.apple.developer.team-identifier": TEAM,
            },
            "ExpirationDate": NOW + datetime.timedelta(days=1),
        }

    def test_accepts_explicit_distribution_profile(self):
        validate(self.profile, BUNDLE, TEAM, NOW)

    def test_refuses_team_and_identifier_mismatches(self):
        with self.assertRaisesRegex(ValueError, "different Apple Developer team"):
            validate(self.profile, BUNDLE, "OTHER", NOW)
        for identifier in ("PREFIX.com.example.other", "PREFIX.com.example.*"):
            self.profile["Entitlements"]["application-identifier"] = identifier
            with self.subTest(identifier=identifier), self.assertRaisesRegex(ValueError, "explicit"):
                validate(self.profile, BUNDLE, TEAM, NOW)

    def test_refuses_profiles_for_development_or_direct_device_distribution(self):
        for fields in ({"ProvisionedDevices": []}, {"ProvisionsAllDevices": True}):
            with self.subTest(fields=fields), self.assertRaisesRegex(ValueError, "distribution"):
                validate({**self.profile, **fields}, BUNDLE, TEAM, NOW)
        self.profile["Entitlements"]["get-task-allow"] = True
        with self.assertRaisesRegex(ValueError, "distribution"):
            validate(self.profile, BUNDLE, TEAM, NOW)

    def test_refuses_invalid_or_expired_profiles(self):
        with self.assertRaisesRegex(ValueError, "no entitlements"):
            validate([], BUNDLE, TEAM, NOW)
        for expires in (None, NOW, NOW - datetime.timedelta(days=1)):
            with self.subTest(expires=expires), self.assertRaisesRegex(ValueError, "expired"):
                validate({**self.profile, "ExpirationDate": expires}, BUNDLE, TEAM, NOW)


if __name__ == "__main__":
    unittest.main()
