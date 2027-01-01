"""Check native eval export JSONL against a clean suites checkout and print a training input manifest."""
import argparse
import hashlib
import json
import pathlib

import suites


def registry(fixtures):
    files = suites.git(fixtures, "ls-tree", "-rz", "HEAD", "--", ".")
    if not files:
        raise ValueError("missing committed suites inventory")
    tracked = {fixtures / entry.split("\t", 1)[1] for entry in files.split("\0")
               if entry.startswith("100")}
    cases = {}
    for suite, definition, case, relative in suites.case_entries(fixtures):
        directory = pathlib.Path(suite["directory"])
        for name in ("suite.json", "pack_config.json", relative):
            path = directory / name
            if path not in tracked or path.resolve() != path:
                raise ValueError(f"registry file not committed as a regular file: {path}")
        key = suite["definition_id"], case["case_id"]
        if key in cases:
            raise ValueError(f"ambiguous case in suites registry {key}")
        version = definition["comparability_version"]
        if type(version) is not int or version < 1:
            raise ValueError(f"invalid comparability_version for {key}")
        cases[key] = version, case["split"]
    return cases


def unique_fields(pairs):
    fields = {}
    for key, value in pairs:
        if key in fields:
            raise ValueError(f"duplicate JSON field {key!r}")
        fields[key] = value
    return fields


def trial(line, cases, seen, slots):
    row = json.loads(line, object_pairs_hook=unique_fields)
    identity = {key: row[key] for key in ("run_id", "definition_id", "case_id", "cell_id", "trial_id")}
    if any(not isinstance(value, str) or not value.strip() for value in identity.values()):
        raise ValueError("expected nonempty export identifiers")
    key = row["definition_id"], row["case_id"]
    if key not in cases:
        raise ValueError(f"unregistered case {key}")
    version, split = cases[key]
    if type(row["comparability_version"]) is not int or row["comparability_version"] != version:
        raise ValueError(f"comparability_version differs for {key}")
    if row["split"] != "train" or split != "train":
        raise ValueError(f"expected train for {key}, found export {row['split']!r} and registry {split!r}")
    if row["trial_id"] in seen:
        raise ValueError(f"duplicate trial {row['trial_id']!r}")
    index = row["trial_index"]
    if type(index) is not int or not 0 <= index < 2**32:
        raise ValueError("invalid trial_index")
    slot = row["run_id"], row["cell_id"], row["case_id"], index
    if slot in slots:
        raise ValueError(f"duplicate slot {slot!r}")
    slots.add(slot)
    seen.add(row["trial_id"])
    return dict(identity, comparability_version=version, trial_index=index)


def manifest(fixtures, exports):
    revision = suites.revision(fixtures)
    if not revision or revision.endswith("-dirty"):
        raise ValueError("expected a clean suites checkout")
    cases = registry(fixtures)
    seen, slots, files = set(), set(), []
    for path in exports:
        digest, trials = hashlib.sha256(), []
        with path.open("rb") as source:
            for number, line in enumerate(source, 1):
                digest.update(line)
                try:
                    trials.append(trial(line, cases, seen, slots))
                except (KeyError, TypeError, ValueError) as error:
                    raise ValueError(f"{path} line {number} has invalid export evidence ({error})") from error
        if not trials:
            raise ValueError(f"{path} has no trials")
        files.append({"path": str(path), "sha256": digest.hexdigest(), "trials": trials})
    if not files:
        raise ValueError("expected at least one export")
    if suites.revision(fixtures) != revision:
        raise ValueError("suites checkout changed while checking exports")
    return {"suites_revision": revision, "split": "train", "trial_count": len(seen), "exports": files}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--suites-dir", help="clean suites checkout (defaults to GENTS_EVAL_SUITES_DIR)")
    parser.add_argument("exports", type=pathlib.Path, nargs="+", help="files from gents utils eval export")
    args = parser.parse_args()
    try:
        result = manifest(suites.located(args.suites_dir), args.exports)
    except (OSError, KeyError, TypeError, ValueError) as error:
        parser.error(str(error))
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
