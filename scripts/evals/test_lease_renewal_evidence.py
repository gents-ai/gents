from pathlib import Path
import tempfile
import unittest

from lease_renewal_evidence import (
    CANCEL_TIMEOUT, DEADLINES, EXECUTOR, EXPIRY, FINISH, GATE, POLL, SHUTDOWN, START, STOPPED, TARGET, summarize,
)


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

    def test_committed_renewal_bounds_the_warnings_for_a_later_expiry(self):
        with tempfile.TemporaryDirectory() as directory:
            log = Path(directory) / "trial"
            stamp = "2026-12-02T10:00:02Z"
            log.write_text(
                event(stamp, WAKE, "poll_delay_ms=520 lease_duration_ms=1000")
                + event(stamp, POLL, "trigger=Timer deadline_at_ms=1200")
                + event(stamp, SLOW, "elapsed_ms=260 lease_duration_ms=1000")
                + event(stamp, FINISH, "outcome=Committed elapsed_ms=260 deadline_at_ms=1800")
                + event(stamp, POLL, "trigger=Timer deadline_at_ms=1800")
                + event(stamp, SLOW, "elapsed_ms=280 lease_duration_ms=1000")
                + event(stamp, FINISH, "outcome=TransientError elapsed_ms=280 deadline_at_ms=1800")
                + event(stamp, "execution lease renewal failed after confirmed deadline passed", "")
            )
            report = summarize([log])["logs"][0]
        expiry, = report["expiry_observations"]
        self.assertEqual(set(expiry["prior_observations"]), {SLOW})
        self.assertEqual(expiry["prior_observations"][SLOW]["elapsed_ms"], 280)
        first, second = report["renewals"][0]["polls"]
        self.assertNotIn(WAKE, second["warnings"])
        self.assertEqual(first["warnings"][WAKE]["poll_delay_ms"], 520)
        self.assertEqual(first["warnings"][SLOW]["elapsed_ms"], 260)
        self.assertEqual(second["warnings"][SLOW]["elapsed_ms"], 280)

    def test_tracks_each_poll_and_joins_only_the_matching_trial_shutdown(self):
        with tempfile.TemporaryDirectory() as directory:
            log = Path(directory) / "trial"
            stamp = "2026-12-02T10:00:02Z"
            log.write_text((
                event(stamp, START, "process_id=7 request_id=r node_did=n execution_origin=scheduled "
                      "lease_duration_ms=1000 deadline_at_ms=1200")
                + event(stamp, POLL, "trigger=Timer due_at_ms=700 poll_delay_ms=5 deadline_at_ms=1200")
                + event(stamp, GATE, "gate_wait_ms=11")
                + event(stamp, GATE, "gate_wait_ms=4")
                + event(stamp, FINISH, "outcome=Committed elapsed_ms=31 deadline_at_ms=1700")
                + event(stamp, POLL, "trigger=Progress deadline_at_ms=1700")
                + f"{stamp} DEBUG {EXECUTOR}: {SHUTDOWN} process_id=7 trial_id=t node_did=n\n"
                + f"{stamp} DEBUG {EXECUTOR}: {STOPPED} process_id=7 trial_id=t node_did=n\n"
                + f"{stamp} DEBUG {EXECUTOR}: {SHUTDOWN} process_id=8 trial_id=other node_did=n\n"
            ).replace("WARN", "DEBUG"))
            report = summarize([log])["logs"][0]
        renewal, = report["renewals"]
        self.assertEqual(renewal["execution_origin"], "scheduled")
        first, second = renewal["polls"]
        self.assertEqual(first["started"]["poll_delay_ms"], 5)
        self.assertEqual([gate["gate_wait_ms"] for gate in first["gate_acquisitions"]], [11, 4])
        self.assertEqual(first["finished"]["outcome"], "Committed")
        self.assertNotIn("finished", second)
        self.assertEqual(renewal["shutdown"][SHUTDOWN]["trial_id"], "t")
        self.assertIn(STOPPED, renewal["shutdown"])

    def test_renewal_started_during_shutdown_is_linked_only_within_its_interval(self):
        with tempfile.TemporaryDirectory() as directory:
            log = Path(directory) / "trial"
            stamp = "2026-12-02T10:00:02Z"
            prefix = f"{stamp} DEBUG {EXECUTOR}: "
            fields = "process_id=7 request_id=r node_did=n lease_duration_ms=1000 deadline_at_ms=1200"
            log.write_text(
                f"{prefix}{SHUTDOWN} process_id=7 trial_id=t node_did=n\n"
                + event(stamp, START, fields)
                + f"{prefix}{STOPPED} process_id=7 trial_id=t node_did=n\n"
                + event(stamp, START, fields, "later")
            )
            during, after = summarize([log])["logs"][0]["renewals"]
        self.assertEqual(during["shutdown"][SHUTDOWN]["trial_id"], "t")
        self.assertTrue(during["started_during_shutdown"])
        self.assertNotIn("shutdown", after)

    def test_shutdown_at_same_timestamp_before_start_is_not_its_shutdown(self):
        with tempfile.TemporaryDirectory() as directory:
            log = Path(directory) / "trial"
            stamp = "2026-12-02T10:00:02Z"
            log.write_text(
                f"{stamp} DEBUG {EXECUTOR}: {SHUTDOWN} process_id=7 trial_id=a node_did=n\n"
                + event(stamp, START, "process_id=7 request_id=r node_did=n "
                        "lease_duration_ms=1000 deadline_at_ms=1200")
            )
            renewal, = summarize([log])["logs"][0]["renewals"]
        self.assertNotIn("shutdown", renewal)

    def test_cancel_timeout_cannot_inherit_a_previous_trials_completion(self):
        with tempfile.TemporaryDirectory() as directory:
            log = Path(directory) / "trial"
            stamp = "2026-12-02T10:00:02Z"
            prefix = f"{stamp} DEBUG {EXECUTOR}: "
            log.write_text(
                event(stamp, START, "process_id=7 request_id=r node_did=n "
                      "lease_duration_ms=1000 deadline_at_ms=1200")
                + f"{prefix}{SHUTDOWN} process_id=7 trial_id=a node_did=n\n"
                + f"{prefix}{STOPPED} process_id=7 trial_id=a node_did=n\n"
                + f"{prefix}{SHUTDOWN} process_id=7 trial_id=b node_did=n\n"
                + f"{stamp} WARN {EXECUTOR}: {CANCEL_TIMEOUT} trial_id=b\n"
            )
            report = summarize([log])["logs"][0]
        first, second = report["trial_shutdowns"]
        self.assertEqual(first[STOPPED]["trial_id"], "a")
        self.assertEqual(second[CANCEL_TIMEOUT]["trial_id"], "b")
        self.assertNotIn(STOPPED, second)
        self.assertNotIn("shutdown", report["renewals"][0])

    def test_overlapping_shutdowns_with_the_same_trial_id_keep_their_own_events(self):
        with tempfile.TemporaryDirectory() as directory:
            log = Path(directory) / "trial"
            prefix = f"2026-12-02T10:00:02Z DEBUG {EXECUTOR}: "
            log.write_text(
                f"{prefix}{SHUTDOWN} process_id=7 trial_id=a node_did=n1\n"
                f"{prefix}{SHUTDOWN} process_id=7 trial_id=a node_did=n2\n"
                f"{prefix}{CANCEL_TIMEOUT} trial_id=a\n"
                f"{prefix}{STOPPED} process_id=7 trial_id=a node_did=n1\n"
                f"{prefix}{STOPPED} process_id=7 trial_id=a node_did=n2\n"
            )
            first, second, unmatched = summarize([log])["logs"][0]["trial_shutdowns"]
        self.assertEqual(first[STOPPED]["node_did"], "n1")
        self.assertEqual(second[STOPPED]["node_did"], "n2")
        self.assertEqual(list(unmatched), [CANCEL_TIMEOUT])

    def test_timeout_without_debug_logging_is_still_reported(self):
        with tempfile.TemporaryDirectory() as directory:
            log = Path(directory) / "trial"
            log.write_text(f"2026-12-02T10:00:02Z WARN {EXECUTOR}: {CANCEL_TIMEOUT} trial_id=b\n")
            record, = summarize([log])["logs"][0]["trial_shutdowns"]
        self.assertEqual(record[CANCEL_TIMEOUT]["trial_id"], "b")
        self.assertNotIn(SHUTDOWN, record)

    def test_includes_deadline_revocations_without_a_snapshot_expiry(self):
        with tempfile.TemporaryDirectory() as directory:
            log = Path(directory) / "trial"
            log.write_text("".join(
                event("2026-12-02T10:00:02Z", message, " ".join(f"{name}=5" for name in metrics))
                for message, metrics in DEADLINES.items() if message != EXPIRY
            ))
            report = summarize([log])["logs"][0]
        self.assertEqual([item["message"] for item in report["expiry_observations"]],
                         [message for message in DEADLINES if message != EXPIRY])

    def test_ignores_other_logs_and_refuses_incomplete_renewal_observations(self):
        with tempfile.TemporaryDirectory() as directory:
            log = Path(directory) / "trial"
            log.write_text("an unrelated process message\n")
            self.assertEqual(summarize([log])["logs"][0]["counts"], {})
            log.write_text(event("2026-12-02T10:00:01Z", WAKE, "lease_duration_ms=1000"))
            with self.assertRaisesRegex(ValueError, r"trial:1: .*poll_delay_ms"):
                summarize([log])


if __name__ == "__main__":
    unittest.main()
