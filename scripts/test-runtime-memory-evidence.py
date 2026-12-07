from pathlib import Path
import runpy
import tempfile
import time
import unittest
from unittest.mock import patch


MODULE = runpy.run_path(str(Path(__file__).with_name("runtime-memory-evidence.py")))


class RuntimeMemoryEvidenceTests(unittest.TestCase):
    def setUp(self):
        self.first = {
            "boot_id": "boot-1",
            "pid": 123,
            "start_ticks": 900,
            "revision": "abcdef",
            "boot_ns": 1_000_000_000,
            "metric": MODULE["METRIC"],
            "anonymous_bytes": 10000,
        }
        self.last = dict(self.first, boot_ns=3_601_000_000_000, anonymous_bytes=8000)

    def test_parses_process_name_with_closing_parenthesis(self):
        stat = "123 (gents) runner) S " + "0 " * 18 + "900"
        self.assertEqual(MODULE["process_start_ticks"](stat), 900)

    def test_distinguishes_process_rss_from_anonymous_rss(self):
        self.assertEqual(
            MODULE["memory_fields"]("VmRSS:\t20 kB\nRssAnon:\t7 kB\nRssFile:\t13 kB"),
            (20480, 7168),
        )

    def test_collects_linux_proc_sample_with_its_process_and_clock_identity(self):
        with tempfile.TemporaryDirectory() as directory:
            proc = Path(directory)
            boot = proc / "sys/kernel/random/boot_id"
            boot.parent.mkdir(parents=True)
            boot.write_text("test-boot\n")
            process = proc / "123"
            process.mkdir()
            (process / "stat").write_text("123 (gents) S " + "0 " * 18 + "900")
            (process / "status").write_text("VmRSS: 20 kB\nRssAnon: 7 kB\n")
            with patch.object(time, "CLOCK_BOOTTIME", 7, create=True):
                with patch.object(time, "clock_gettime_ns", return_value=1200):
                    result = MODULE["snapshot"](123, "abc", proc)
        self.assertEqual((result["boot_id"], result["start_ticks"], result["boot_ns"]), ("test-boot", 900, 1200))
        self.assertEqual((result["rss_bytes"], result["anonymous_bytes"]), (20480, 7168))

    def test_reports_memory_released_as_negative_growth(self):
        report = MODULE["growth"](self.first, self.last)
        self.assertEqual(report["elapsed_seconds"], 3600)
        self.assertEqual(report["change_bytes_per_hour"], -2000)

    def test_refuses_cross_process_revision_and_metric_pairs(self):
        for key in ("boot_id", "pid", "start_ticks", "revision", "metric"):
            with self.subTest(key=key), self.assertRaises(ValueError):
                MODULE["growth"](self.first, dict(self.last, **{key: "different"}))

    def test_refuses_invalid_or_reversed_samples(self):
        invalid = dict(self.last, anonymous_bytes=True)
        for first, last in ((self.first, invalid), (self.last, self.first)):
            with self.assertRaises(ValueError):
                MODULE["growth"](first, last)


if __name__ == "__main__":
    unittest.main()
