#!/usr/bin/env python3
"""Check retained Engineer eval results against an explicit release bar."""

import argparse
from decimal import Decimal, InvalidOperation
import json
from pathlib import Path
import subprocess
import sys

import suites

ROOT = Path(__file__).resolve().parents[2]
SPLITS = ("train", "validation", "held_out")


def required_cases(root, selected_suites, splits):
    catalog = {suite["id"]: suite for suite in suites.suites(root)}
    expected = {}
    for name in dict.fromkeys(selected_suites):
        if name not in catalog:
            raise ValueError(f"unknown suite {name}")
        directory = root / suites.FIXTURES / catalog[name]["path"]
        definition = json.loads((directory / "pack_config.json").read_text())["eval_definitions"][0]
        cases = set()
        for path in definition["cases"]:
            case = json.loads((directory / path).read_text())
            if case["split"] in splits:
                cases.add((name, case["case_id"], case["split"]))
        if not cases:
            raise ValueError(f"no selected cases in {name}")
        expected[name] = cases
    return expected


def contained_trials(report, selected):
    if "trials_detail" not in report:
        return None
    grouped = {}
    for row in report["trials_detail"]:
        key = row.get("suite"), row.get("case_id"), row.get("split")
        if key in selected:
            grouped.setdefault(key, []).append(row)
    return grouped


def trial_counts(rows, planned, label, *, contained):
    seen = set()
    finished = passes = 0
    for row in rows:
        index = row["trial_index"]
        if type(index) is not int or not 0 <= index < planned:
            raise ValueError(f"invalid trial index: {label}")
        if index in seen:
            raise ValueError(f"duplicate trial index {index}: {label}")
        seen.add(index)
        grade = row.get("class")
        if contained and grade in ("pass", "fail") and row.get("state") != "done":
            raise ValueError(
                f"trial {index} has class {grade!r} with non-done state {row.get('state')!r}: {label}"
            )
        if grade in ("pass", "fail"):
            finished += 1
            passes += grade == "pass"
    return finished, passes


def check(expected, reports, configuration, trials, minimum):
    selected = set().union(*expected.values())
    observed = {}
    for report in reports:
        for field, required in configuration.items():
            if report.get(field) != required:
                raise ValueError(f"report {field} does not match the required value")
        smoke_runs = report.get("smoke_runs") or ()
        if not isinstance(smoke_runs, (list, tuple)):
            raise ValueError("report smoke_runs must be a list")
        if any(
            isinstance(item, dict) and item.get("kind") == "binary_not_checkout"
            for run in (report, *smoke_runs)
            if isinstance(run, dict)
            for item in run.get("divergences") or []
        ):
            raise ValueError("report binary does not match the checkout")
        if report.get("outcome") not in ("pass", "fail"):
            raise ValueError("report does not contain a completed eval outcome")
        contained = contained_trials(report, selected)
        for case in report["cases"].values():
            key = case.get("suite") or case["rung"], case["case_id"], case["split"]
            if key not in selected:
                continue
            label = " / ".join(key)
            if key in observed:
                raise ValueError(f"case appears in multiple results: {label}")
            planned, finished, passes = (case[field] for field in ("planned", "finished", "passes"))
            if not all(type(value) is int for value in (planned, finished, passes)):
                raise ValueError(f"invalid trial counts: {label}")
            if not 0 <= passes <= finished <= planned:
                raise ValueError(f"inconsistent trial counts: {label}")
            rows = case["trials"] if contained is None else contained.get(key, [])
            if trial_counts(rows, planned, label, contained=contained is not None) != (finished, passes):
                raise ValueError(f"case counts do not match retained trial evidence: {label}")
            observed[key] = (planned, finished, passes)

    rows = {}
    for suite, cases in expected.items():
        available = cases & observed.keys()
        planned = len(cases) * trials
        passes = sum(observed[key][2] for key in available)
        finished = sum(observed[key][1] for key in available)
        missing = sorted(cases - available)
        incomplete = sorted(key for key in available if observed[key][:2] != (trials, trials))
        if missing or incomplete:
            status = "insufficient_evidence"
        elif passes < minimum * planned:
            status = "below_bar"
        else:
            status = "passes"
        rows[suite] = {"status": status, "passes": passes, "graded": finished,
                       "required_trials": planned,
                       "missing_cases": [key[1:] for key in missing],
                       "incomplete_cases": [key[1:] for key in incomplete]}
    return {"configuration": configuration, "trials_per_case": trials, "minimum_pass_rate": str(minimum),
            "passed": all(row["status"] == "passes" for row in rows.values()), "suites": rows}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("reports", nargs="+", type=Path, help="retained live_engineer_eval.py result.json files")
    parser.add_argument("--suite", action="append", required=True, help="suite to gate, repeat for each suite")
    parser.add_argument("--split", action="append", choices=SPLITS, required=True, help="required split, repeat for more")
    parser.add_argument("--trials", type=int, required=True, help="required graded trials per case")
    parser.add_argument("--minimum-pass-rate", required=True, help="required suite rate in (0, 1]")
    parser.add_argument("--model", required=True)
    parser.add_argument("--sampling", required=True)
    parser.add_argument("--command-execution", required=True, choices=suites.COMMAND_EXECUTION)
    parser.add_argument("--isolation", required=True)
    args = parser.parse_args()
    try:
        minimum = Decimal(args.minimum_pass_rate)
        if args.trials < 1 or not minimum.is_finite() or not 0 < minimum <= 1:
            raise ValueError("require positive trials and a finite pass rate in (0, 1]")
    except InvalidOperation:
        parser.error("minimum pass rate must be a decimal number")
    except ValueError as error:
        parser.error(str(error))
    try:
        status = subprocess.check_output(
            ["git", "status", "--porcelain", "--untracked-files=all", "--", str(suites.FIXTURES)],
            cwd=ROOT, text=True)
        if status:
            raise ValueError("run this against the clean fixture checkout for the evaluated revision")
        revision = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
        configuration = {"gents_revision": revision, "model": args.model, "sampling": args.sampling,
                         "command_execution": args.command_execution, "isolation": args.isolation}
        result = check(required_cases(ROOT, args.suite, args.split),
                       (json.loads(path.read_text()) for path in args.reports),
                       configuration, args.trials, minimum)
    except (OSError, ValueError, KeyError, TypeError, InvalidOperation, subprocess.CalledProcessError) as error:
        parser.error(str(error))
    print(json.dumps(result, indent=2))
    return 0 if result["passed"] else 1


if __name__ == "__main__":
    sys.exit(main())
