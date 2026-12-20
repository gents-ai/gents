#!/usr/bin/env python3
"""Unit tests for scripts/macos_code_directory.py against real macOS Mach-O binaries and .app bundles."""

from __future__ import annotations

import copy
import json
import plistlib
import shutil
import struct
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))

import macos_code_directory as mcd  # noqa: E402


def _run(cmd: list[str], **kwargs) -> subprocess.CompletedProcess[str]:
    return subprocess.run(cmd, check=True, text=True, capture_output=True, **kwargs)


def _write_entitlements(path: Path, data: dict) -> None:
    path.write_bytes(plistlib.dumps(data, fmt=plistlib.FMT_XML, sort_keys=True))


def _write_canonical_info_plist(path: Path, bundle_id: str, exec_name: str = "demo") -> None:
    payload = {
        "CFBundleExecutable": exec_name,
        "CFBundleIdentifier": bundle_id,
        "CFBundleName": "Demo",
        "CFBundlePackageType": "APPL",
        "CFBundleShortVersionString": "1.0.0",
        "CFBundleVersion": "1",
        "LSMinimumSystemVersion": "27.0",
    }
    raw = plistlib.dumps(payload, fmt=plistlib.FMT_XML, sort_keys=True)
    path.write_bytes(raw)
    _run(["plutil", "-convert", "xml1", str(path)])


def _compile_fixture(out_bin: Path, body: str = 'puts("hello");') -> None:
    src = out_bin.with_suffix(".c")
    src.write_text(f"#include <stdio.h>\nint main(void) {{ {body} return 0; }}\n", encoding="utf-8")
    _run(["/usr/bin/clang", "-O2", "-Wl,-reproducible", str(src), "-o", str(out_bin)])
    _run(["codesign", "--remove-signature", str(out_bin)])


def _sign_target(
    target: Path,
    *,
    identifier: str,
    entitlements: Path | None = None,
    hardened_runtime: bool = True,
    generate_der: bool = True,
) -> None:
    cmd = ["codesign", "--force", "--sign", "-", "--identifier", identifier]
    if hardened_runtime:
        cmd += ["--options", "runtime"]
    if entitlements is not None:
        cmd += ["--entitlements", str(entitlements)]
        if generate_der:
            cmd.append("--generate-entitlement-der")
    cmd.append(str(target))
    _run(cmd)


@unittest.skipUnless(sys.platform == "darwin", "requires macOS clang and codesign")
class MacosCodeDirectoryTest(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="gents-cd-test-"))
        self.addCleanup(shutil.rmtree, self.tmp, True)

    def test_resigned_macho_with_different_identifier_and_signature_size_matches(self) -> None:
        base = self.tmp / "base"
        _compile_fixture(base)

        bin_a = self.tmp / "copy_a"
        bin_b = self.tmp / "copy_b"
        shutil.copy2(base, bin_a)
        shutil.copy2(base, bin_b)

        ent_a = self.tmp / "ent_a.plist"
        ent_b = self.tmp / "ent_b.plist"
        _write_entitlements(
            ent_a,
            {
                "com.apple.application-identifier": "TEAMAAAAAA.com.source-inc.gents.cli",
                "com.apple.developer.team-identifier": "TEAMAAAAAA",
                "com.apple.security.cs.allow-unsigned-executable-memory": True,
                "keychain-access-groups": ["TEAMAAAAAA.com.source-inc.gents"],
            },
        )
        _write_entitlements(
            ent_b,
            {
                "com.apple.application-identifier": "TEAMBBBBBB.org.independent-rebuilder.custom-longer-bundle-id.cli",
                "com.apple.developer.team-identifier": "TEAMBBBBBB",
                "com.apple.security.cs.allow-unsigned-executable-memory": True,
                "keychain-access-groups": [
                    "TEAMBBBBBB.org.independent-rebuilder.custom-longer-bundle-id",
                    "TEAMBBBBBB.org.independent-rebuilder.extra-group",
                ],
            },
        )

        _sign_target(bin_a, identifier="com.source-inc.gents.cli", entitlements=ent_a)
        _sign_target(
            bin_b,
            identifier="org.independent-rebuilder.custom-longer-bundle-id.cli",
            entitlements=ent_b,
        )

        rule_a = mcd.extract_build_rule(bin_a)
        rule_b = mcd.extract_build_rule(bin_b)

        self.assertNotEqual(rule_a["cdhash"], rule_b["cdhash"])
        self.assertNotEqual(rule_a["cdhash_sha256"], rule_b["cdhash_sha256"])

        report = mcd.compare_build_rules(rule_a, rule_b)
        self.assertTrue(report["matched"], report)
        self.assertEqual(report["mismatches"], [])

    def test_code_change_is_rejected(self) -> None:
        bin_a = self.tmp / "bin_a"
        bin_b = self.tmp / "bin_b"
        _compile_fixture(bin_a, body='puts("hello-one");')
        _compile_fixture(bin_b, body='puts("hello-two");')

        ent = self.tmp / "ent.plist"
        _write_entitlements(ent, {"com.apple.security.cs.allow-unsigned-executable-memory": True})
        _sign_target(bin_a, identifier="com.example.a", entitlements=ent)
        _sign_target(bin_b, identifier="com.example.a", entitlements=ent)

        report = mcd.compare_build_rules(
            mcd.extract_build_rule(bin_a),
            mcd.extract_build_rule(bin_b),
        )
        self.assertFalse(report["matched"])
        self.assertTrue(any("page" in m for m in report["mismatches"]), report)

    def test_added_get_task_allow_entitlement_is_rejected(self) -> None:
        base = self.tmp / "base"
        _compile_fixture(base)
        bin_a = self.tmp / "bin_a"
        bin_b = self.tmp / "bin_b"
        shutil.copy2(base, bin_a)
        shutil.copy2(base, bin_b)

        ent_a = self.tmp / "ent_a.plist"
        ent_b = self.tmp / "ent_b.plist"
        _write_entitlements(ent_a, {"com.apple.security.cs.allow-unsigned-executable-memory": True})
        _write_entitlements(
            ent_b,
            {
                "com.apple.security.cs.allow-unsigned-executable-memory": True,
                "com.apple.security.get-task-allow": True,
            },
        )
        _sign_target(bin_a, identifier="com.example.a", entitlements=ent_a)
        _sign_target(bin_b, identifier="com.example.a", entitlements=ent_b)

        report = mcd.compare_build_rules(
            mcd.extract_build_rule(bin_a),
            mcd.extract_build_rule(bin_b),
        )
        self.assertFalse(report["matched"])
        self.assertTrue(any("der_entitlements" in m for m in report["mismatches"]), report)

    def test_missing_hardened_runtime_flag_is_rejected(self) -> None:
        base = self.tmp / "base"
        _compile_fixture(base)
        bin_a = self.tmp / "bin_a"
        bin_b = self.tmp / "bin_b"
        shutil.copy2(base, bin_a)
        shutil.copy2(base, bin_b)

        ent = self.tmp / "ent.plist"
        _write_entitlements(ent, {"com.apple.security.cs.allow-unsigned-executable-memory": True})
        _sign_target(bin_a, identifier="com.example.a", entitlements=ent, hardened_runtime=True)
        _sign_target(bin_b, identifier="com.example.a", entitlements=ent, hardened_runtime=False)

        report = mcd.compare_build_rules(
            mcd.extract_build_rule(bin_a),
            mcd.extract_build_rule(bin_b),
        )
        self.assertFalse(report["matched"])
        self.assertTrue(any("flags" in m for m in report["mismatches"]), report)

    def test_allow_adhoc_flag_and_ignore_uuid_opt_ins(self) -> None:
        base = self.tmp / "base"
        _compile_fixture(base)
        ent = self.tmp / "ent.plist"
        _write_entitlements(ent, {"com.apple.security.cs.allow-unsigned-executable-memory": True})
        _sign_target(base, identifier="com.example.a", entitlements=ent)

        rule_adhoc = mcd.extract_build_rule(base)
        rule_signed = copy.deepcopy(rule_adhoc)
        rule_signed["codedirectory_header"]["flags"] &= ~mcd.CS_ADHOC

        # Strict by default: CS_ADHOC mismatch fails.
        self.assertFalse(mcd.compare_build_rules(rule_signed, rule_adhoc)["matched"])
        # Explicit opt-in ignores only CS_ADHOC (still pins CS_RUNTIME).
        self.assertTrue(
            mcd.compare_build_rules(rule_signed, rule_adhoc, allow_adhoc_flag=True)["matched"]
        )

        # Simulate a different LC_UUID with identical masked_without_uuid_sha256.
        rule_diff_uuid = copy.deepcopy(rule_adhoc)
        rule_diff_uuid["page0"]["masked_sha256"] = "0" * 64
        self.assertFalse(mcd.compare_build_rules(rule_adhoc, rule_diff_uuid)["matched"])
        self.assertTrue(
            mcd.compare_build_rules(rule_adhoc, rule_diff_uuid, ignore_uuid=True)["matched"]
        )

    def test_truncated_json_page_hashes_are_rejected(self) -> None:
        base = self.tmp / "base"
        _compile_fixture(base)
        ent = self.tmp / "ent.plist"
        _write_entitlements(ent, {"com.apple.security.cs.allow-unsigned-executable-memory": True})
        _sign_target(base, identifier="com.example.a", entitlements=ent)

        rule = mcd.extract_build_rule(base)
        self.assertGreaterEqual(rule["code_page_count"], 2)

        truncated = copy.deepcopy(rule)
        truncated["code_page_hashes_after_page0"] = truncated["code_page_hashes_after_page0"][:-1]
        truncated_json = self.tmp / "truncated.json"
        truncated_json.write_text(json.dumps(truncated), encoding="utf-8")

        with self.assertRaises(mcd.CodeDirectoryError):
            mcd.load_rule_or_extract(truncated_json)
        self.assertEqual(mcd.main(["compare", str(truncated_json), str(base)]), 2)

    def test_duplicate_superblob_slot_is_rejected(self) -> None:
        # Build minimal SuperBlob with two slot 0x0 entries.
        dummy_blob = struct.pack(">II", 0xFADE0C02, 8)
        header = struct.pack(">III", mcd.CSMAGIC_EMBEDDED_SIGNATURE, 12 + 16 + 8, 2)
        index = struct.pack(">IIII", 0, 28, 0, 28)
        with self.assertRaisesRegex(mcd.CodeDirectoryError, "duplicate"):
            mcd._parse_superblob(header + index + dummy_blob)

    def test_trailing_unhashed_bytes_after_code_signature_rejected(self) -> None:
        base = self.tmp / "base"
        _compile_fixture(base)
        ent = self.tmp / "ent.plist"
        _write_entitlements(ent, {"com.apple.security.cs.allow-unsigned-executable-memory": True})
        _sign_target(base, identifier="com.example.a", entitlements=ent)

        tampered = self.tmp / "tampered"
        tampered.write_bytes(base.read_bytes() + b"TRAILING_PAYLOAD_BYTES")
        with self.assertRaisesRegex(mcd.CodeDirectoryError, "EOF"):
            mcd.extract_build_rule(tampered)

    def test_scatter_offset_nonzero_rejected(self) -> None:
        base = self.tmp / "base"
        _compile_fixture(base)
        ent = self.tmp / "ent.plist"
        _write_entitlements(ent, {"com.apple.security.cs.allow-unsigned-executable-memory": True})
        _sign_target(base, identifier="com.example.a", entitlements=ent)

        data = base.read_bytes()
        macho = mcd._parse_macho_64(data)
        blobs = mcd._parse_superblob(
            data[macho["cs_dataoff"] : macho["cs_dataoff"] + macho["cs_datasize"]]
        )
        cd = bytearray(blobs[mcd.CSSLOT_CODEDIRECTORY])
        struct.pack_into(">I", cd, 44, 16)
        with self.assertRaisesRegex(mcd.CodeDirectoryError, "scatterOffset"):
            mcd._parse_codedirectory(bytes(cd))

    def test_der_high_tag_and_xml_der_mismatch_rejected(self) -> None:
        # High-tag ASN.1 byte 0x1f must be rejected.
        with self.assertRaisesRegex(mcd.CodeDirectoryError, "high-tag"):
            mcd._parse_der_tlv(b"\x1f\x01\x00", 0)

        # Strict typed equality distinguishes bool from int and differing values.
        self.assertFalse(mcd._exact_typed_equal({"a": True}, {"a": 1}))
        self.assertFalse(
            mcd._exact_typed_equal({"a": True}, {"a": True, "com.apple.security.get-task-allow": True})
        )

    def test_app_bundle_resigned_with_different_bundle_id_and_profile_matches(self) -> None:
        base = self.tmp / "base"
        _compile_fixture(base)

        def make_app(name: str, team: str, bundle_id: str, profile_bytes: bytes) -> Path:
            app = self.tmp / f"{name}.app"
            (app / "Contents" / "MacOS").mkdir(parents=True)
            shutil.copy2(base, app / "Contents" / "MacOS" / "demo")
            (app / "Contents" / "embedded.provisionprofile").write_bytes(profile_bytes)
            _write_canonical_info_plist(app / "Contents" / "Info.plist", bundle_id)
            ent = self.tmp / f"{name}.ent.plist"
            _write_entitlements(
                ent,
                {
                    "com.apple.application-identifier": f"{team}.{bundle_id}",
                    "com.apple.developer.devicecheck.app-attest-opt-in": ["CDhash"],
                    "com.apple.developer.team-identifier": team,
                    "com.apple.security.cs.allow-unsigned-executable-memory": True,
                },
            )
            _sign_target(app, identifier=bundle_id, entitlements=ent)
            return app

        app_a = make_app("AppA", "TEAM111111", "com.source-inc.gents.runtime", b"profile-bytes-team-a")
        app_b = make_app(
            "AppB",
            "TEAM222222",
            "org.other-builder.gents.runtime.resigned",
            b"completely-different-provisioning-profile-payload-team-b",
        )

        rule_a = mcd.extract_build_rule(app_a)
        rule_b = mcd.extract_build_rule(app_b)

        self.assertEqual(rule_a["bundle_kind"], "app")
        self.assertNotEqual(rule_a["cdhash"], rule_b["cdhash"])
        report = mcd.compare_build_rules(rule_a, rule_b)
        self.assertTrue(report["matched"], report)

        # Adding an extra sealed file into the bundle must break CodeResources matching.
        app_tampered = self.tmp / "AppTampered.app"
        shutil.copytree(app_b, app_tampered)
        (app_tampered / "Contents" / "Resources").mkdir(parents=True)
        (app_tampered / "Contents" / "Resources" / "extra.txt").write_text("sneaky", encoding="utf-8")
        ent_b = self.tmp / "AppB.ent.plist"
        _sign_target(
            app_tampered, identifier="org.other-builder.gents.runtime.resigned", entitlements=ent_b
        )
        tampered_report = mcd.compare_build_rules(rule_a, mcd.extract_build_rule(app_tampered))
        self.assertFalse(tampered_report["matched"])
        self.assertTrue(any("CodeResources" in m for m in tampered_report["mismatches"]), tampered_report)

    def test_app_bundle_executable_path_traversal_rejected(self) -> None:
        outside = self.tmp / "outside"
        _compile_fixture(outside)
        app = self.tmp / "Evil.app"
        (app / "Contents" / "MacOS").mkdir(parents=True)
        _write_canonical_info_plist(
            app / "Contents" / "Info.plist",
            "com.example.evil",
            exec_name="../../../outside",
        )
        with self.assertRaisesRegex(mcd.CodeDirectoryError, "CFBundleExecutable"):
            mcd.extract_build_rule(app)

    def test_cli_extract_and_compare_round_trip(self) -> None:
        base = self.tmp / "base"
        _compile_fixture(base)
        bin_a = self.tmp / "bin_a"
        bin_b = self.tmp / "bin_b"
        shutil.copy2(base, bin_a)
        shutil.copy2(base, bin_b)

        ent = self.tmp / "ent.plist"
        _write_entitlements(ent, {"com.apple.security.cs.allow-unsigned-executable-memory": True})
        _sign_target(bin_a, identifier="com.example.one", entitlements=ent)
        _sign_target(bin_b, identifier="com.example.two.longer", entitlements=ent)

        rule_json = self.tmp / "approved.code-directory-rule.json"
        self.assertEqual(mcd.main(["extract", str(bin_a), "--out", str(rule_json)]), 0)
        self.assertEqual(mcd.main(["compare", str(rule_json), str(bin_b)]), 0)

        # Verify CDHash matches `codesign -dvvv` output.
        proc = subprocess.run(
            ["codesign", "-dvvv", str(bin_a)],
            check=True,
            text=True,
            capture_output=True,
        )
        cdhash_line = next(
            line for line in proc.stderr.splitlines() if line.startswith("CDHash=")
        )
        codesign_cdhash = cdhash_line.split("=", 1)[1].strip()
        rule_a = mcd.load_rule_or_extract(rule_json)
        self.assertEqual(rule_a["cdhash"], codesign_cdhash)

        # Malformed JSON returns exit code 2 cleanly.
        bad_json = self.tmp / "bad.json"
        bad_json.write_text("{not valid json", encoding="utf-8")
        self.assertEqual(mcd.main(["compare", str(bad_json), str(bin_b)]), 2)

    def test_unsigned_dry_run_adhoc_binary_without_entitlements_extracts(self) -> None:
        # Matches prepare-macos-release-dsym.sh's ad-hoc `codesign --force --sign -` binary.
        bin_adhoc = self.tmp / "adhoc_no_ent"
        _compile_fixture(bin_adhoc)
        _run(["codesign", "--force", "--sign", "-", str(bin_adhoc)])
        rule = mcd.extract_build_rule(bin_adhoc)
        self.assertIsNone(rule["der_entitlements"])
        self.assertEqual(rule["bundle_kind"], "macho")
        self.assertTrue(mcd.compare_build_rules(rule, rule)["matched"])


if __name__ == "__main__":
    unittest.main()
