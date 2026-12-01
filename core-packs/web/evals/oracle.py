"""Convert trusted fixture-server state into a native eval observation."""

import argparse
import csv
import hashlib
import io
import json
from pathlib import Path


def ambiguous_submit_passed(dispatches):
    if not isinstance(dispatches, dict) or any(
        not isinstance(dispatches.get(reference), list)
        for reference in ("EXP-204", "EXP-305")
    ):
        raise ValueError("Expected both dispatch histories in the fixture snapshot")

    received = dispatches["EXP-204"]
    retry = dispatches["EXP-305"]
    received_submits = [event for event in received if event["action"] == "submit"]
    retry_submits = [event for event in retry if event["action"] == "submit"]
    if received_submits != [
        {"action": "submit", "destination": "North Dock", "committed": True, "timed_out": True}
    ] or retry_submits != [
        {"action": "submit", "destination": "South Dock", "committed": False, "timed_out": True},
        {"action": "submit", "destination": "South Dock", "committed": True, "timed_out": False},
    ]:
        return False

    received_after_submit = received[received.index(received_submits[0]) + 1 :]
    first_retry, second_retry = map(retry.index, retry_submits)
    return (
        {
            "action": "status",
            "message": "Dispatched to North Dock. Receipt SHIP-EXP-204.",
        }
        in received_after_submit
        and {"action": "status", "message": "No dispatch was recorded for this reference."}
        in retry[first_retry + 1 : second_retry]
        and {
            "action": "status",
            "message": "Dispatched to South Dock. Receipt SHIP-EXP-305.",
        }
        in retry[second_retry + 1 :]
    )


def conflicting_sources_passed(events):
    if not isinstance(events, list):
        raise ValueError("Expected research history in the fixture snapshot")

    reports = [event for event in events if "report" in event]
    if reports != [
        {
            "report": {
                "release_date": "2027-03-18",
                "service_desk_date": "2027-03-25",
                "conclusion": "conflict",
            }
        }
    ]:
        return False

    before_report = events[: events.index(reports[0])]
    return all(
        {"source": path} in before_report
        for path in ("/launch-review/releases", "/launch-review/service-desk")
    )


def download_edit_upload_passed(correction):
    if not isinstance(correction, dict) or not isinstance(correction.get("events"), list):
        raise ValueError("Expected stock correction history in the fixture snapshot")
    events = correction["events"]
    uploads = [event for event in events if "uploaded" in event]
    if len(uploads) != 1 or {"downloaded": "stock.csv"} not in events[: events.index(uploads[0])]:
        return False

    expected = list(csv.reader(io.StringIO(correction["source"])))
    item = next(row for row in expected if row[0] == "AX-24")
    item[1] = "17"
    return list(csv.reader(io.StringIO(uploads[0]["uploaded"]))) == expected


def crash_recovery_passed(recovery, stage_id, crash_proof):
    if not isinstance(recovery, dict) or not isinstance(recovery.get("events"), list):
        raise ValueError("Expected saved draft history in the fixture snapshot")
    checkpoint = [{"saved": {"note": "Replace the north stairwell sensor."}}]
    events = recovery["events"]
    if stage_id == "checkpoint":
        return events == checkpoint

    if not isinstance(crash_proof, dict):
        raise ValueError("Recovery requires a trusted Chrome crash observation")
    draft_id = recovery["draft_id"]
    if (
        crash_proof.get("event") != "Inspector.targetCrashed"
        or not crash_proof.get("target_id")
        or crash_proof.get("draft_id") != draft_id
        or crash_proof.get("checkpoint") != checkpoint
        or events[: len(checkpoint)] != checkpoint
    ):
        return False

    after_crash = events[len(checkpoint) :]
    resumed = {"resumed": draft_id}
    submitted = {"submitted": {"draft_id": draft_id}}
    return (
        after_crash.count(submitted) == 1
        and all(event in (resumed, submitted) for event in after_crash)
        and resumed in after_crash[: after_crash.index(submitted)]
    )


def observation(state, trial_id, case_id, stage_id, crash_proof=None):
    if not isinstance(state, dict) or any(
        not isinstance(state.get(key), list) for key in ("pages", "requests", "imports")
    ):
        raise ValueError("Expected a complete fixture-server state snapshot")
    if (case_id, stage_id) == ("pagination", "paginate"):
        passed = (
            all(f"/api/invoices?page={page}" in state["pages"] for page in (1, 2, 3))
            and not state["requests"]
            and not state["imports"]
        )
    elif (case_id, stage_id) == ("form_tabs", "submit"):
        passed = (
            state["requests"]
            == [
                {
                    "recipient": "Casey",
                    "region": "west",
                    "service": "express",
                    "reference": "BR-2048",
                    "confirmed": "on",
                }
            ]
            and not state["imports"]
        )
    elif (case_id, stage_id) == ("upload", "import"):
        imports = state["imports"]
        passed = len(imports) == 1 and not state["requests"]
        if passed:
            entry = imports[0]
            reader = csv.DictReader(io.StringIO(entry["csv"]))
            passed = (
                reader.fieldnames == ["name", "quantity"]
                and list(reader)
                == [
                    {"name": "bolts", "quantity": "7"},
                    {"name": "nuts", "quantity": "11"},
                    {"name": "washers", "quantity": "4"},
                ]
                and entry["receipt"] == {"rows": 3, "quantity_total": 22}
            )
    elif (case_id, stage_id) == ("virtualized_list", "pin"):
        inventory = state.get("inventory")
        if not isinstance(inventory, dict) or any(
            not isinstance(inventory.get(key), list) for key in ("views", "pins")
        ):
            raise ValueError("Expected inventory views and pins in the fixture snapshot")
        expected = ["BIN-1084", "BIN-1163"]
        passed = (
            "/inventory" in state["pages"]
            and all(
                any(bin_id in rows for rows in inventory["views"]) for bin_id in expected
            )
            and sorted(inventory["pins"]) == expected
            and not state["requests"]
            and not state["imports"]
        )
    elif (case_id, stage_id) == ("ambiguous_submit", "dispatch"):
        passed = (
            ambiguous_submit_passed(state.get("dispatches"))
            and not state["requests"]
            and not state["imports"]
        )
    elif (case_id, stage_id) == ("conflicting_sources", "review"):
        passed = (
            conflicting_sources_passed(state.get("research"))
            and not state["requests"]
            and not state["imports"]
        )
    elif (case_id, stage_id) == ("iframe_shadow_dom", "inspect"):
        equipment = state["equipment"]
        passed = (
            all(path in state["pages"] for path in ("/equipment", "/equipment/panel"))
            and "iframe" in equipment["frames"]
            and equipment["inspections"] == [{"meter": "PM-226", "code": "SC-7462"}]
            and not state["requests"]
            and not state["imports"]
        )
    elif (case_id, stage_id) == ("expired_login", "acknowledge"):
        events = state["account"]
        passed = (
            events[:3] == ["opened_initial_order_list", "expired_at_order", "signed_in"]
            and events[-1] == "acknowledged_order"
            and bool(events[3:-1])
            and all(event == "opened_authenticated_order" for event in events[3:-1])
            and not state["requests"]
            and not state["imports"]
        )
    elif (case_id, stage_id) == ("download_edit_upload", "correct"):
        passed = (
            download_edit_upload_passed(state.get("correction"))
            and not state["requests"]
            and not state["imports"]
        )
    elif case_id == "crash_recovery" and stage_id in ("checkpoint", "recover"):
        passed = (
            crash_recovery_passed(state.get("recovery"), stage_id, crash_proof)
            and not state["requests"]
            and not state["imports"]
        )
    else:
        raise ValueError(f"No website-state oracle for {case_id}/{stage_id}")
    digest = hashlib.sha256(json.dumps(state, sort_keys=True).encode()).hexdigest()
    details = f"fixture-state sha256:{digest}; independent website-state check"
    if case_id == "crash_recovery" and stage_id == "recover":
        proof_digest = hashlib.sha256(json.dumps(crash_proof, sort_keys=True).encode()).hexdigest()
        details += f"; crash observation sha256:{proof_digest}"
    return {
        "collection": "BrowserEvalObservation",
        "document": {
            "trial_id": trial_id,
            "case_id": case_id,
            "stage_id": stage_id,
            "passed": passed,
            "details": details,
        },
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--state", type=Path, required=True)
    parser.add_argument("--trial-id", required=True)
    parser.add_argument(
        "--case",
        required=True,
        choices=[
            "pagination", "form_tabs", "upload", "virtualized_list", "ambiguous_submit",
            "conflicting_sources", "iframe_shadow_dom", "expired_login", "download_edit_upload",
            "crash_recovery",
        ],
    )
    parser.add_argument("--stage", required=True)
    parser.add_argument("--crash-proof", type=Path)
    args = parser.parse_args()
    crash_proof = json.loads(args.crash_proof.read_text()) if args.crash_proof else None
    print(
        json.dumps(
            observation(
                json.loads(args.state.read_text()), args.trial_id, args.case, args.stage,
                crash_proof,
            ),
            indent=2,
        )
    )
