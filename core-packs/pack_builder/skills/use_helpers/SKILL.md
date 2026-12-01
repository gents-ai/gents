# Use helpers

Every call resends your whole context, so a long session gets slow and expensive. A helper starts clean and comes back with a short answer.

## Hand off

- A part with clear inputs and a clear finish: the rules plugin, the page, an import.
- Work that takes much reading and little judgment.
- Checking finished work. A helper that didn't build it reads `ACCEPTANCE.md` and tries each line.

## Keep

- The plan, the data model and what goes in the pack.
- Shared documents: one writer per document.
- Fitting the parts together and the final report.
- Anything that takes only a few calls.

## Brief a helper

It sees only what you send. Tell it:

- The goal, and what finished means.
- Which files to read. Give paths; don't paste them.
- Which skill to load.
- What not to touch.
- What to report: what it did, what it checked, what failed.

Start one directly with `agent` (`argv: ["new", "<agent>"]`, `options: {"prompt": "..."}`); the `engineer` target is a copy of you. For a narrower helper, add an agent and an agent target to your Tools; that applies from your next turn. Tell the user what you added. When running a background `workflow`, spawn only targets in `input.ceiling.targets` (the helper granted to the workflow, such as `wf-read-only`, not an `agent new` target like `engineer`) and read completed replies from `slots[slot].text`. Run independent helpers at once; never let two write the same file. A helper that starts helpers reports after they do. Confirm a result with one read or run before building on it.
