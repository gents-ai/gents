# Gents Packs (`gents::packs`)

A pack bundles collections, agents, tools, surfaces, tasks, triggers, pages, and optional plugins so an app installs cleanly on any node in one step. Build and prove the app live first, then export it. Command reference: `config help pack`.

## Export a live app

1. Remove experimental documents, pages, plugins, and collections you dropped (`config help cleanup`, `db` help `schema collections`). Everything live in the selection ships.
2. Run `pack export NAME`, selecting by ID, tag, or collection (pass `--plugin-source NAME` to bundle a source-built plugin under the pack's namespace instead of `node/NAME`). Export follows references, so naming the triggers and pages usually pulls the rest (tagging the app's documents as you build makes export a single option).
3. Inspect the export receipt for anything that could not be carried. Exported agents become inference slots the installer binds.
4. Run `pack check`, then `pack build`, and fix every finding.
5. Run `pack preview install` to verify what it creates and what plugins request; when possible, test an install where the app does not yet exist and exercise it once.

## Install and update

- Inspect before installing with `pack search` and `pack get`, then run `pack preview install` binding slots via `options.inference_slot` (`["NAME=PROFILE_ID"]`). When installing onto the node, finish with `pack install` passing the preview receipt's `digest` and the same `inference_slot` bindings.
- Installing a pack does not select its plugins as tools: wire them into each agent's `Tools` (`pack wire` or `tools update`), effective on later turns.
- To update a pack, change the live documents, test, and re-export with a higher `version` (or edit the source directory, check, build, and reinstall). Never edit an installed copy in place.

## Directory layout

| Part | Location | Declared under |
| --- | --- | --- |
| Collections | `schemas/*.graphql` | `assets` |
| Agents, tools, surfaces, tasks, triggers | `pack_config.json` | `config` |
| Prompts and skills | Markdown named by `pack_config.json` | `assets` |
| Page | `pages/<name>/page.js` (referenced from `pack_config.json`) | `config` and `assets` |
| Compiled code | `plugins/` | `plugins` and `assets` |

Only files listed in `manifest.json` travel with the pack. Declare page surfaces/tools under each page's `data` field in `pack_config.json` and plugin collections in the pack's schemas.
