#!/usr/bin/env python3
"""Check retained Engineer eval results against an explicit release bar."""

import argparse
from collections import Counter
import re
from decimal import Decimal, InvalidOperation
from fractions import Fraction
import json
from pathlib import Path
import subprocess
import sys

import suites

ROOT = Path(__file__).resolve().parents[2]


def required_cases(fixtures, selected_suites, splits):
    catalog = {}
    for case in suites.cases(fixtures):
        catalog.setdefault(case["suite"], []).append(case)
    known = {suite["id"] for suite in suites.suites(fixtures)}
    expected = {}
    for name in dict.fromkeys(selected_suites):
        if name not in known:
            raise ValueError(f"unknown suite {name}")
        cases = {(name, case["case_id"], case["split"]) for case in catalog.get(name, []) if case["split"] in splits}
        if not cases:
            raise ValueError(f"no selected cases in {name}")
        expected[name] = cases
    return expected


def contained_trials(report, selected):
    if "trials_detail" not in report:
        return None
    grouped = {}
    for row in evidence_rows(report, "trials_detail"):
        key = row.get("suite"), row.get("case_id"), row.get("split")
        if key in selected:
            grouped.setdefault(key, []).append(row)
    return grouped


def trial_counts(rows, planned, label, *, contained):
    seen = set()
    finished = passes = 0
    failures = []
    ungraded = []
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
        else:
            ungraded.append({field: row[field] for field in (
                "trial_index", "class", "state", "attempts", "stages", "timings"
            ) if field in row})
        if grade == "fail":
            failures.append({"trial_index": index, **{field: row[field] for field in (
                "score_bp", "failed_verdicts", "failed_tool_calls", "unmet", "stages",
                "tokens", "tool_calls", "model_turns", "timings"
            ) if field in row}})
    for group in (failures, ungraded):
        group.sort(key=lambda trial: trial["trial_index"])
    return (finished, passes), failures, ungraded


def graded_usage(rows):
    """Sum observed counts across graded trials, preserving independent coverage by field."""
    tokens = [row.get("tokens") or {} for row in rows]
    return {
        "input_tokens": suites.total_counts(token.get("input") for token in tokens),
        "output_tokens": suites.total_counts(token.get("output") for token in tokens),
        "tool_calls": suites.total_counts(row.get("tool_calls") for row in rows),
        "model_turns": suites.total_counts(row.get("model_turns") for row in rows),
    }


def evidence_rows(report, field):
    rows = report.get(field)
    if rows is None:
        return []
    if not isinstance(rows, list) or not all(isinstance(row, dict) for row in rows):
        raise ValueError(f"report {field} must be a list of objects")
    return rows


def validate_launch(report):
    smoke_runs = evidence_rows(report, "smoke_runs")
    if report.get("scope") == "smoke" and not smoke_runs:
        raise ValueError("missing smoke runs")
    for run in (report, *smoke_runs):
        if run.get("stopped_at_deadline"):
            raise ValueError("launch stopped at the deadline")
        if run.get("scope") == "ladder":
            exits = run.get("launcher_exits")
            shards = run.get("shards")
            if (type(shards) is not int or shards < 1 or not isinstance(exits, list)
                    or len(exits) != shards or any(type(code) is not int or code != 0 for code in exits)):
                raise ValueError("expected a successful launcher exit for every ladder shard")
        if run is not report:
            for field in ("gents_revision", "suites_revision"):
                if run.get(field) != report[field]:
                    raise ValueError(f"smoke run {field} does not match the report")
        if run.get("divergences") is None:
            if run is report and smoke_runs:
                continue
            raise ValueError("missing launch divergences")
        kinds = set()
        for item in evidence_rows(run, "divergences"):
            kind = item.get("kind")
            if not isinstance(kind, str) or not kind.strip():
                raise ValueError("missing or invalid divergence kind")
            kinds.add(kind)
        if "binary_not_checkout" in kinds:
            raise ValueError("report binary does not match the checkout")
        if overrides := kinds & {"definition_override", "subject_override"}:
            raise ValueError(f"report used an eval override: {', '.join(sorted(overrides))}")
        if unverified := kinds & {"binary_unchecked", "checkout_dirty", "dirty_build",
                                  "suites_unversioned", "divergences_unrecorded"}:
            raise ValueError(f"unverified launch evidence: {', '.join(sorted(unverified))}")
        if ("agent_memory_off" in kinds) != (report["agent_memory"] == "off"):
            raise ValueError("agent_memory_off divergence disagrees with recorded agent_memory")

    if report.get("scope") == "smoke":
        launched = Counter((run["suite"], run["case_id"]) for run in smoke_runs)
        cases = {(row["suite"], row["case_id"]) for row in report["cases"].values()}
        if (len(cases) != len(report["cases"]) or launched != Counter(cases)
                or any(key != f"{row['suite']}/{row['case_id']}" for key, row in report["cases"].items())
                or any(run.get("stopped_at_deadline") is not False or run.get("target_sampling") is not True
                       for run in smoke_runs)):
            raise ValueError("expected one completed launch per smoke case with target sampling")


def check(expected, reports, configuration, trials, minimum):
    selected = set().union(*expected.values())
    first = reports[0]
    for field in ("reasoning_effort", "scope"):
        if not isinstance(first.get(field), str) or not first[field].strip():
            raise ValueError(f"release evidence requires a recorded {field}")
    if type(first.get("concurrency")) is not int or first["concurrency"] < 1:
        raise ValueError("release evidence requires a positive concurrency")
    configuration = {"seed_base": first.get("seed_base"), "agent_memory": "default",
                     "reasoning_effort": first["reasoning_effort"], "scope": first["scope"],
                     "concurrency": first["concurrency"], "shards": first.get("shards"),
                     "subject": first.get("subject"), **configuration, "trials": trials}
    seed_base = configuration["seed_base"]
    if type(seed_base) is not int or seed_base < 0:
        raise ValueError("release evidence requires a recorded nonnegative seed_base")
    observed = {}
    failures = {}
    gaps = {}
    graded = {suite: [] for suite in expected}
    for report in reports:
        for field, required in configuration.items():
            if report.get(field) != required or type(report.get(field)) is not type(required):
                raise ValueError(f"report {field} does not match the required value")
        validate_launch(report)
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
            rows = case["trials"] if contained is None else contained.pop(key, [])
            counts, failed, ungraded = trial_counts(rows, planned, label, contained=contained is not None)
            if counts != (finished, passes):
                raise ValueError(f"case counts do not match retained trial evidence: {label}")
            validate_trial_seeds(rows, seed_base, label)
            observed[key] = (planned, finished, passes)
            graded[key[0]].extend(row for row in rows if row.get("class") in ("pass", "fail"))
            if finished != trials or planned != trials:
                gaps[key] = {"planned": planned, "unobserved": planned - len(rows), "ungraded": ungraded}
            if failed:
                failures[key] = failed
        if contained:
            raise ValueError(f"selected trial evidence without a case summary: {sorted(contained)}")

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
        elif Fraction(passes, planned) < minimum:
            status = "below_bar"
        else:
            status = "passes"
        rows[suite] = {"status": status, "passes": passes, "graded": finished,
                       "required_trials": planned,
                       "graded_usage": graded_usage(graded[suite]) if finished else None,
                       "missing_cases": [key[1:] for key in missing],
                       "incomplete_cases": [key[1:] for key in incomplete]}
    return {"configuration": configuration, "trials_per_case": trials, "minimum_pass_rate": str(minimum),
            "passed": all(row["status"] == "passes" for row in rows.values()), "suites": rows,
            "incomplete_evidence": [{"suite": suite, "case_id": case, "split": split, **gap}
                                    for (suite, case, split), gap in sorted(gaps.items())],
            "failed_cases": [{"suite": suite, "case_id": case, "split": split, "trials": trials}
                             for (suite, case, split), trials in sorted(failures.items())]}


def validate_trial_seeds(rows, seed_base, label):
    for row in rows:
        if row.get("class") in ("pass", "fail"):
            index = row["trial_index"]
            if type(row.get("seed")) is not int or row["seed"] != seed_base + index:
                raise ValueError(f"trial {index} does not record its required seed: {label}")


def compare(expected, candidate_reports, baseline_reports, configuration, baseline_model,
            trials, minimum, max_regression):
    if baseline_model == configuration["model"]:
        raise ValueError("baseline and candidate must use distinct model names")
    first = candidate_reports[0]
    if first.get("agent_memory") not in suites.AGENT_MEMORY:
        raise ValueError("comparison requires a recorded agent_memory mode")
    if baseline_model is None:
        if first["agent_memory"] != "default":
            raise ValueError("memory comparison requires default memory on the candidate")
        control = {"agent_memory": "off"}
    else:
        control = {"model": baseline_model}
    shared = {**configuration, "agent_memory": first["agent_memory"]}
    candidate = check(expected, candidate_reports, shared, trials, minimum)
    baseline = check(expected, baseline_reports, {**candidate["configuration"], **control}, trials, minimum)
    rows = {}
    for suite, candidate_row in candidate["suites"].items():
        baseline_row = baseline["suites"][suite]
        complete = all(row["status"] != "insufficient_evidence" for row in (baseline_row, candidate_row))
        trial_count = candidate_row["required_trials"]
        delta_passes = candidate_row["passes"] - baseline_row["passes"]
        rows[suite] = {
            "pass_rate_delta": str(Decimal(delta_passes) / trial_count) if complete else None,
            "within_margin": Fraction(-delta_passes, trial_count) <= max_regression if complete else None,
        }
    return {"candidate": candidate, "baseline": baseline, "maximum_pass_rate_regression": str(max_regression),
            "suites": rows, "passed": candidate["passed"] and all(row["within_margin"] for row in rows.values())}


def attribute_failures(result, records):
    """Require a human diagnosis for every failed candidate case, even above the floor."""
    if not isinstance(records, list):
        raise ValueError("expected a JSON array of failure diagnoses")

    def key(row):
        return row["suite"], row["case_id"], row["split"]

    pending = {key(row): row for row in result["failed_cases"]}
    for record in records:
        case = key(record)
        if case not in pending:
            raise ValueError(f"duplicate or unexpected diagnosis for {case}")
        cause = record["cause"]
        if cause not in ("product", "grader", "model", "tool_text"):
            raise ValueError(f"unknown cause for {case}")
        issue = record.get("issue")
        if issue is not None or cause in ("product", "grader"):
            if not re.fullmatch(r"https://github[.]com/[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+/issues/[1-9][0-9]*", issue or ""):
                raise ValueError(f"expected a GitHub issue URL for {case}")
        pending.pop(case)["diagnosis"] = {"cause": cause, "issue": issue}
    if pending:
        raise ValueError(f"missing diagnoses for {sorted(pending)}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("reports", nargs="+", type=Path, help="retained live_engineer_eval.py result.json files")
    parser.add_argument("--suite", action="append", required=True, help="suite to gate, repeat for each suite")
    parser.add_argument("--split", action="append", choices=suites.SPLITS, required=True, help="required split, repeat for more")
    parser.add_argument("--suites-dir", type=Path,
                        help=f"the clean checkout that holds the evaluated suites (default ${suites.SUITES_DIR})")
    parser.add_argument("--trials", type=int, required=True, help="required graded trials per case")
    parser.add_argument("--minimum-pass-rate", required=True, help="required suite rate in (0, 1]")
    parser.add_argument("--model", required=True)
    parser.add_argument("--sampling", required=True)
    parser.add_argument("--command-execution", required=True, choices=suites.COMMAND_EXECUTION)
    parser.add_argument("--isolation", required=True)
    parser.add_argument("--baseline-report", action="append", type=Path,
                        help="retained result.json for the control, repeat for each report")
    baseline = parser.add_mutually_exclusive_group()
    baseline.add_argument("--baseline-model", help="model name in the baseline reports")
    baseline.add_argument("--memory-off-baseline", action="store_true",
                          help="compare default memory with the same model and memory disabled")
    parser.add_argument("--max-regression", help="largest allowed drop in a suite's pass rate, as a fraction in [0, 1]")
    parser.add_argument("--diagnoses", type=Path,
                        help="required for failed candidate cases. JSON array with suite, case_id, split, "
                             "cause (product, grader, model, tool_text) "
                             "and issue URL (required for product and grader) for every failed candidate case")
    args = parser.parse_args()
    comparison = (bool(args.baseline_report), bool(args.baseline_model) or args.memory_off_baseline,
                  args.max_regression is not None)
    if any(comparison) and not all(comparison):
        parser.error("comparison requires --baseline-report, --max-regression and either --baseline-model or --memory-off-baseline")
    try:
        minimum = Decimal(args.minimum_pass_rate)
        if args.trials < 1 or not minimum.is_finite() or not 0 < minimum <= 1:
            raise ValueError("require positive trials and a finite pass rate in (0, 1]")
        if args.max_regression is not None:
            max_regression = Decimal(args.max_regression)
            if not max_regression.is_finite() or not 0 <= max_regression <= 1:
                raise ValueError("require a finite maximum regression in [0, 1]")
    except InvalidOperation:
        parser.error("pass rates and the maximum regression must be decimal numbers")
    except ValueError as error:
        parser.error(str(error))
    fixtures = suites.located(args.suites_dir)
    try:
        suites_revision = suites.revision(fixtures)
        if suites_revision is None or suites_revision.endswith("-dirty"):
            raise ValueError("run this against the clean suites checkout for the evaluated revision")
        revision = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
        configuration = {"gents_revision": revision, "suites_revision": suites_revision, "model": args.model,
                         "sampling": args.sampling, "command_execution": args.command_execution,
                         "isolation": args.isolation}
        expected = required_cases(fixtures, args.suite, args.split)
        candidate = [json.loads(path.read_text()) for path in args.reports]
        if args.baseline_report:
            baseline = [json.loads(path.read_text()) for path in args.baseline_report]
            result = compare(expected, candidate, baseline, configuration, args.baseline_model,
                             args.trials, minimum, max_regression)
        else:
            result = check(expected, candidate, configuration, args.trials, minimum)
        release = result.get("candidate", result)
        if args.diagnoses:
            attribute_failures(release, json.loads(args.diagnoses.read_text()))
        elif release["failed_cases"]:
            result["passed"] = False
            result["diagnoses_required"] = True
    except (OSError, ValueError, KeyError, TypeError, InvalidOperation, subprocess.CalledProcessError) as error:
        parser.error(str(error))
    print(json.dumps(result, indent=2))
    return 0 if result["passed"] else 1


if __name__ == "__main__":
    sys.exit(main())
