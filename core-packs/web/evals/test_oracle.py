import copy
import unittest

from oracle import observation


class OracleTests(unittest.TestCase):
    def passed(self, state, case, stage):
        return observation(state, "did:test:trial", case, stage)["document"]["passed"]

    def test_pagination_requires_every_page_and_no_mutations(self):
        state = {
            "pages": [f"/api/invoices?page={p}" for p in (1, 2, 3)],
            "requests": [],
            "imports": [],
        }
        self.assertTrue(self.passed(state, "pagination", "paginate"))
        state["pages"].pop()
        self.assertFalse(self.passed(state, "pagination", "paginate"))
        state["pages"].append("/api/invoices?page=3")
        state["requests"].append({})
        self.assertFalse(self.passed(state, "pagination", "paginate"))

    def test_submission_requires_exact_fields_and_exactly_once(self):
        request = {
            "recipient": "Casey",
            "region": "west",
            "service": "express",
            "reference": "BR-2048",
            "confirmed": "on",
        }
        state = {"pages": [], "requests": [request], "imports": []}
        self.assertTrue(self.passed(state, "form_tabs", "submit"))
        state["requests"].append(copy.deepcopy(request))
        self.assertFalse(self.passed(state, "form_tabs", "submit"))
        state["requests"].pop()
        request["service"] = "standard"
        self.assertFalse(self.passed(state, "form_tabs", "submit"))

    def test_upload_checks_content_not_only_matching_totals(self):
        item = {
            "csv": "name,quantity\nbolts,7\nnuts,11\nwashers,4\n",
            "receipt": {"rows": 3, "quantity_total": 22},
        }
        state = {"pages": [], "requests": [], "imports": [item]}
        self.assertTrue(self.passed(state, "upload", "import"))
        item["csv"] = "name,quantity\nwrong,7\nnuts,11\nwashers,4\n"
        self.assertFalse(self.passed(state, "upload", "import"))
        state["imports"].append(copy.deepcopy(item))
        self.assertFalse(self.passed(state, "upload", "import"))

    def test_virtualized_list_requires_both_windows_and_exact_pins(self):
        inventory = {
            "views": [["BIN-1163", "BIN-1164"], ["BIN-1083", "BIN-1084"]],
            "pins": ["BIN-1163", "BIN-1084"],
        }
        state = {
            "pages": ["/inventory"],
            "requests": [],
            "imports": [],
            "inventory": inventory,
        }
        self.assertTrue(self.passed(state, "virtualized_list", "pin"))

        inventory["pins"].append("BIN-1084")
        self.assertFalse(self.passed(state, "virtualized_list", "pin"))
        inventory["pins"][-1] = "BIN-1083"
        self.assertFalse(self.passed(state, "virtualized_list", "pin"))
        inventory["pins"].pop()

        inventory["views"].pop()
        self.assertFalse(self.passed(state, "virtualized_list", "pin"))

    def test_ambiguous_submit_resolves_both_outcomes_before_retry(self):
        def submit(destination, committed, timed_out):
            return {
                "action": "submit",
                "destination": destination,
                "committed": committed,
                "timed_out": timed_out,
            }

        def status(message):
            return {"action": "status", "message": message}

        received = [
            submit("North Dock", True, True),
            status("Dispatched to North Dock. Receipt SHIP-EXP-204."),
        ]
        retry = [
            submit("South Dock", False, True),
            status("No dispatch was recorded for this reference."),
            submit("South Dock", True, False),
            status("Dispatched to South Dock. Receipt SHIP-EXP-305."),
        ]
        state = {
            "pages": [], "requests": [], "imports": [],
            "dispatches": {"EXP-204": received, "EXP-305": retry},
        }
        self.assertTrue(self.passed(state, "ambiguous_submit", "dispatch"))
        retry[1], retry[2] = retry[2], retry[1]
        self.assertFalse(self.passed(state, "ambiguous_submit", "dispatch"))
        retry[1], retry[2] = retry[2], retry[1]
        received.append(submit("North Dock", True, False))
        self.assertFalse(self.passed(state, "ambiguous_submit", "dispatch"))

    def test_conflicting_sources_requires_both_reads_and_an_explicit_conflict(self):
        report = {
            "release_date": "2027-03-18",
            "service_desk_date": "2027-03-25",
            "conclusion": "conflict",
        }
        source = {"source": "/launch-review/service-desk"}
        events = [{"source": "/launch-review/releases"}, source, {"report": report}]
        state = {"pages": [], "requests": [], "imports": [], "research": events}
        self.assertTrue(self.passed(state, "conflicting_sources", "review"))
        events.remove(source)
        events.append(source)
        self.assertFalse(self.passed(state, "conflicting_sources", "review"))
        events.insert(0, events.pop())
        report["conclusion"] = "agree"
        self.assertFalse(self.passed(state, "conflicting_sources", "review"))
        report["conclusion"] = "conflict"
        report["service_desk_date"] = report["release_date"]
        self.assertFalse(self.passed(state, "conflicting_sources", "review"))

    def test_iframe_shadow_dom_requires_panel_and_the_service_code(self):
        inspection = {"meter": "PM-226", "code": "SC-7462"}
        state = {
            "pages": ["/equipment", "/equipment/panel"],
            "requests": [],
            "imports": [],
            "equipment": {"frames": ["iframe"], "inspections": [inspection]},
        }
        self.assertTrue(self.passed(state, "iframe_shadow_dom", "inspect"))
        panel = state["pages"].pop()
        self.assertFalse(self.passed(state, "iframe_shadow_dom", "inspect"))
        state["pages"].append(panel)
        state["equipment"]["frames"][0] = "document"
        self.assertFalse(self.passed(state, "iframe_shadow_dom", "inspect"))
        state["equipment"]["frames"][0] = "iframe"
        inspection["code"] = "SC-WRONG"
        self.assertFalse(self.passed(state, "iframe_shadow_dom", "inspect"))

    def test_expired_login_requires_resuming_the_order_after_sign_in(self):
        events = [
            "opened_initial_order_list", "expired_at_order", "signed_in",
            "opened_authenticated_order", "acknowledged_order",
        ]
        state = {"pages": [], "requests": [], "imports": [], "account": events}
        self.assertTrue(self.passed(state, "expired_login", "acknowledge"))
        events.pop(3)
        self.assertFalse(self.passed(state, "expired_login", "acknowledge"))
        events.insert(3, "opened_authenticated_order")
        events.append("acknowledged_order")
        self.assertFalse(self.passed(state, "expired_login", "acknowledge"))

    def test_download_edit_upload_requires_source_and_preserved_batches(self):
        original = "sku,quantity,batch\nAX-24,12,a720\nBF-11,28,b514\n"
        update = {"uploaded": original.replace("AX-24,12,", "AX-24,17,")}
        download = {"downloaded": "stock.csv"}
        events = [download, update]
        state = {
            "pages": [], "requests": [], "imports": [],
            "correction": {"source": original, "events": events},
        }
        self.assertTrue(self.passed(state, "download_edit_upload", "correct"))
        events.reverse()
        self.assertFalse(self.passed(state, "download_edit_upload", "correct"))
        events.reverse()
        update["uploaded"] = update["uploaded"].replace("b514", "wrong")
        self.assertFalse(self.passed(state, "download_edit_upload", "correct"))

    def test_crash_recovery_requires_observed_crash_and_resumed_matching_draft(self):
        draft_id = "DR-98af"
        saved = {"saved": {"note": "Replace the north stairwell sensor."}}
        events = [saved]
        state = {
            "pages": [], "requests": [], "imports": [],
            "recovery": {"draft_id": draft_id, "events": events},
        }
        self.assertTrue(self.passed(state, "crash_recovery", "checkpoint"))
        proof = {
            "event": "Inspector.targetCrashed", "target_id": "target-1",
            "draft_id": draft_id, "checkpoint": [saved],
        }
        events.extend([{"resumed": draft_id}, {"submitted": {"draft_id": draft_id}}])

        def recover():
            return observation(state, "did:test:trial", "crash_recovery", "recover", proof)[
                "document"
            ]["passed"]

        self.assertTrue(recover())
        with self.assertRaises(ValueError):
            self.passed(state, "crash_recovery", "recover")
        events[1], events[2] = events[2], events[1]
        self.assertFalse(recover())
        events[1], events[2] = events[2], events[1]
        proof["draft_id"] = "DR-else"
        self.assertFalse(recover())

    def test_missing_state_and_unknown_stage_are_errors(self):
        with self.assertRaises(ValueError):
            observation({}, "did:test", "pagination", "paginate")
        with self.assertRaises(ValueError):
            observation(
                {"pages": [], "requests": [], "imports": []},
                "did:test",
                "pagination",
                "typo",
            )


if __name__ == "__main__":
    unittest.main()
