#!/usr/bin/env python3
"""Unit tests for .github/scripts/check-repo-scripts.py."""

from __future__ import annotations

import importlib.util
import shutil
import tempfile
import unittest
from pathlib import Path

SCRIPT_PATH = Path(__file__).resolve().parent / "check-repo-scripts.py"
SPEC = importlib.util.spec_from_file_location("check_repo_scripts", SCRIPT_PATH)
assert SPEC is not None and SPEC.loader is not None
MOD = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MOD)


class CheckRepoScriptsTests(unittest.TestCase):
    def test_detect_shell_dialect(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            p_sh = root / "a.sh"
            p_sh.write_text("#!/bin/sh\necho hi\n", encoding="utf-8")
            p_env_sh = root / "b.sh"
            p_env_sh.write_text("#!/usr/bin/env sh\necho hi\n", encoding="utf-8")
            p_bash = root / "c.sh"
            p_bash.write_text("#!/usr/bin/env bash\necho hi\n", encoding="utf-8")
            self.assertEqual(MOD.detect_shell_dialect(p_sh), "sh")
            self.assertEqual(MOD.detect_shell_dialect(p_env_sh), "sh")
            self.assertEqual(MOD.detect_shell_dialect(p_bash), "bash")

    def test_catches_process_substitution_masked_exit(self) -> None:
        sc = shutil.which("shellcheck")
        if not sc:
            self.skipTest("shellcheck not installed")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bad = root / "bad.sh"
            bad.write_text(
                "#!/usr/bin/env bash\n"
                "set -euo pipefail\n"
                "producer() { echo hi; }\n"
                "while IFS= read -r line; do echo \"$line\"; done < <(producer)\n",
                encoding="utf-8",
            )
            errs = MOD.check_shell_scripts(root, ["bad.sh"], sc, require_shellcheck=True)
            self.assertTrue(
                any("[procsub-masked-exit]" in e for e in errs),
                f"Expected procsub-masked-exit error, got: {errs}",
            )

    def test_passes_captured_command_substitution(self) -> None:
        sc = shutil.which("shellcheck")
        if not sc:
            self.skipTest("shellcheck not installed")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            good = root / "good.sh"
            good.write_text(
                "#!/usr/bin/env bash\n"
                "set -euo pipefail\n"
                "producer() { echo hi; }\n"
                "out=\"$(producer)\"\n"
                "while IFS= read -r line; do echo \"$line\"; done <<< \"$out\"\n",
                encoding="utf-8",
            )
            errs = MOD.check_shell_scripts(root, ["good.sh"], sc, require_shellcheck=True)
            self.assertEqual(errs, [])

    def test_catches_python_syntax_error(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bad_py = root / "broken.py"
            bad_py.write_text("def oops(:\n    pass\n", encoding="utf-8")
            errs = MOD.check_python_scripts(root, ["broken.py"], ruff_bin=None, require_ruff=False)
            self.assertTrue(any("[py_compile]" in e for e in errs), f"Expected py_compile error, got: {errs}")

    def test_fails_closed_when_shellcheck_json_fails(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            script = root / "ok.sh"
            script.write_text("#!/usr/bin/env bash\necho hi\n", encoding="utf-8")
            fake_sc = root / "fake-shellcheck"
            fake_sc.write_text(
                "#!/bin/sh\n"
                "case \"$*\" in\n"
                "  *check-extra-masked-returns*)\n"
                "    echo 'Unknown optional check: check-extra-masked-returns' >&2\n"
                "    exit 2\n"
                "    ;;\n"
                "esac\n"
                "exit 0\n",
                encoding="utf-8",
            )
            fake_sc.chmod(0o755)
            errs = MOD.check_shell_scripts(root, ["ok.sh"], str(fake_sc), require_shellcheck=True)
            self.assertTrue(
                any("[shellcheck-error]" in e for e in errs),
                f"Expected shellcheck-error when -o fails, got: {errs}",
            )


if __name__ == "__main__":
    unittest.main()
