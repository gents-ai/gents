# Gents WASM Plugins (`gents::plugins`)

A plugin runs sealed on the node so the same input always yields the same answer. Use one whenever a rule, calculation, or validation must be deterministic across agents and pages.

Build live with `config` `plugin build NAME` (`help plugin`, `help plugin-source`): pass source, data declaration, input schema, and test cases to compile, test, and install `node/NAME` with no file needed. JavaScript is the shortest path: `module.exports = (input) => ({ ok: true })`. Keep it pure—pass any randomness seed in the input for replayability.

## Contract

One JSON value in, one out. Return actionable refusals as normal structured output, e.g. `{ "ok": false, "refusal": { "code": "...", "message": "..." } }`.

## Reading documents (`data_calls`)

Declare collection access on the source document's `data` field (without it, the plugin has no data access):

```json
"data": { "collections": ["GameEvent"], "ops": ["query", "insert"], "stamped": {} }
```

To read, return an object with `data_calls.requests` (a bare array is refused):

```json
{ "data_calls": { "requests": [ { "id": "log", "query": { "collection": "GameEvent", "filter": { "game_id": { "_eq": "g1" } }, "order": { "seq": "ASC" }, "limit": 256, "fields": ["seq", "kind"] } } ] } }
```

The host executes the queries and re-invokes the plugin with the original input plus `input.data_results.<id>.result.rows`. Each query returns at most 256 rows (page with `offset`), with at most 64 rounds per call.

## Writing documents (`writes`)

`PluginSource.data` (`collections` + `ops` including `"insert"`, `"update"`, or `"delete"`) is **required** — without `data`, the host ignores `"writes"` and returns it as plain JSON output. Use `"insert"` (not `"create"`), omit any `stamped` fields from `write.fields` (the host stamps them automatically), and rely on `@index(unique: true)` in the collection SDL for `on_conflict` (`"ignore"` or `"fail"`).

Attach `"writes"` to the final output: `"writes": [ { "op": "insert", "collection": "GameEvent", "fields": { "seq": 12 } } ]`. Up to 100 writes per call, committed atomically.

## Testing and wiring

- Include `tests` (`input`/`expect` pairs) in `plugin build` covering every rule and refusal; any failing case aborts install and names the failure.
- Exercise the installed artifact with `plugin run node/NAME`.
- Installing a plugin does not select it: wire it into each caller's `Tools` with `pack wire node/NAME` (or preserve existing entries when updating `integrations.plugins`), and rebuilds automatically update existing pins (`selections_moved`).
- To ship a plugin inside a pack, export it with `pack export --plugin-source NAME` (or declare it under `manifest.json` `plugins`) and select `<namespace>/NAME` — never pin `node/NAME` in `pack_config.json`.
