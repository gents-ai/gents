# Pack Builder

Focused `gents::*` platform skills for The Engineer:

- `gents::data` — collections, scalar choices, unique indexes, idempotent imports, and smoke-test cleanup
- `gents::access` — permission tables, least-privilege `Tools` grants, and per-document ACP policies
- `gents::pages` — desktop UI pages with `@gents/ux-sdk`, theme tokens, live queries, and preview
- `gents::plugins` — deterministic WASM plugins (`plugin build`, `data_calls`, `writes`)
- `gents::automation` — event sources, schedules, triggers, tasks, routing, and loop prevention
- `gents::delegation` — inspecting existing roles, `AgentTarget` wiring, and helper agent briefs
- `gents::troubleshoot` — live runtime evidence (`sessions`, `trigger explain`) before static guesses
- `gents::packs` — exporting, checking, building, installing, and wiring `.pack` bundles

## Configuration

Install the pack, then add its skill IDs to the Engineer's Context `skill_ids`.

## Usage

Load the matching `gents::*` skill with `load_skill` before acting or guessing tool shapes.
