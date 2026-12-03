from pathlib import Path
import tempfile
import unittest

from lease_renewal_evidence import EXPIRY, TARGET, summarize


WAKE = "execution lease renewal wake was delayed"
SLOW = "execution lease renewal attempt was slow"


def event(time, message, fields, generation="owner-1"):
    return f"{time}  \x1b[33mWARN\x1b[0m {TARGET}: {message} request_doc_id=req generation={generation} {fields}\n"


class LeaseRenewalEvidence(unittest.TestCase):
    def test_correlates_each_expiry_only_with_prior_same_log_and_generation(self):
        with tempfile.TemporaryDirectory() as directory:
            first, second = (Path(directory) / name for name in ("first", "second"))
            first.write_text(
                event("2026-12-02T10:00:02.200Z", EXPIRY,
                      "snapshot_read_ms=7 expired_by_ms=-1 lease_duration_ms=1000")
                + event("2026-12-02T10:00:01.500Z", WAKE, "poll_delay_ms=670 lease_duration_ms=1000")
                .replace(TARGET, f"trial{{slot=1}}: {TARGET}")
                + event("2026-12-02T10:00:02.200Z", SLOW, "elapsed_ms=640 lease_duration_ms=1000")
                + event("2026-12-02T10:00:02.100Z", SLOW, "elapsed_ms=900 lease_duration_ms=1000", "other")
            )
            second.write_text(event(
                "2026-12-02T11:00:02.900+01:00", EXPIRY,
                "snapshot_read_ms=19 expired_by_ms=6 lease_duration_ms=1000",
            ))
            report = summarize([first, second])
        left, right = report["logs"]
        self.assertEqual(left["counts"], {WAKE: 1, SLOW: 2, EXPIRY: 1})
        self.assertEqual(left["expiry_observations"][0]["expired_by_ms"], -1)
        self.assertEqual(left["expiry_observations"][0]["prior_observations"], {
            WAKE: {"at": "2026-12-02T10:00:01.500000+00:00", "poll_delay_ms": 670,
                   "lease_duration_ms": 1000, "before_ms": 700.0},
        })
        self.assertEqual(right["expiry_observations"][0]["prior_observations"], {})
        self.assertEqual(report["same_second_across_logs"], [{
            "utc_second": "2026-12-02T10:00:02+00:00", "logs": sorted([str(first), str(second)]),
        }])

    def test_ignores_other_logs_and_refuses_incomplete_renewal_observations(self):
        with tempfile.TemporaryDirectory() as directory:
            log = Path(directory) / "trial"
            log.write_text("an unrelated process message\n")
            self.assertEqual(summarize([log])["logs"][0]["counts"], {})
            log.write_text(event("2026-12-02T10:00:01Z", WAKE, "lease_duration_ms=1000"))
            with self.assertRaisesRegex(ValueError, r"trial:1: .*poll_delay_ms"):
                summarize([log])
