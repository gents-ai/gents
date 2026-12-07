# Pack Builder

Focused `gents::*` platform skills for The Engineer:

- `gents::pages` — desktop UI pages with `@gents/ux-sdk`, theme tokens, live queries, and preview
- `gents::plugins` — deterministic WASM plugins (`plugin build`, `data_calls`, `writes`)
- `gents::automation` — event sources, schedules, triggers, tasks, routing, and loop prevention
- `gents::packs` — exporting, checking, building, installing, and wiring `.pack` bundles

## Configuration

Install the pack, then add its skill IDs to the Engineer's Context `skill_ids`.

## Usage

Each skill is self-contained and loaded on demand when building pages, plugins, automation, or packs.
