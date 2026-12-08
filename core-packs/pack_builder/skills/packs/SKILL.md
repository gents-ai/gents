# Gents Packs (`gents::packs`)

A pack bundles collections, agents, tools, surfaces, tasks, triggers, pages, and optional plugins for one-step install. Build and test live first, then export when packaging. Command reference: `config help pack`.

## Export a live app

1. Remove experimental documents, pages, plugins, and collections (`config help cleanup`, `db help schema collections`) — everything live in the selection ships.
2. Run `pack export NAME` (selecting by ID, tag, or collection; pass `--plugin-source NAME` to bundle a source-built plugin under the pack's namespace instead of `node/NAME`). Export follows references, and exported agents become inference slots the installer binds.
3. Inspect the export receipt for anything omitted, then run `pack check` and `pack build` and fix reported findings.
4. Run `pack preview install` to verify created documents and plugin permissions. For releases or major packaging changes, test a clean install into a fresh environment when possible.

## Install and update

- Inspect with `pack search` / `pack get`, run `pack preview install` binding `options.inference_slot` (`["NAME=PROFILE_ID"]`), then finish with `pack install` passing the preview receipt's `digest` and the same `inference_slot` bindings.
- **Install ≠ wire:** installing a pack does not select its plugins as tools; wire them into each caller's `Tools` (`pack wire` or `tools update`, effective next turn).
- Update by editing live documents and re-exporting with a higher `version` (or editing source, rebuilding, and reinstalling). Never edit an installed copy in place.

## Layout

Only files listed in `manifest.json` `assets` travel with the pack: `schemas/*.graphql` (collections), `pack_config.json` (`config`: agents, tools, surfaces, tasks, triggers, prompt/skill/page references), `pages/<name>/page.js` (`config` + `assets`, with datastore tools under each page's `data`), and `plugins/` (`plugins` + `assets`).
