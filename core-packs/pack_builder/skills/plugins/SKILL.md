# Gents WASM Plugins (`gents::plugins`)

Use a sealed WASM plugin whenever a rule, calculation, or validation must be deterministic across agents and pages. Build live with `config plugin build NAME` (`help plugin`, `help plugin-source`) — JavaScript is the shortest path (`module.exports = (input) => ({ ok: true })`). Keep plugins pure (pass any randomness seed in input).

## Contract

One JSON value in, one out. Return refusals as structured data, e.g. `{ "ok": false, "refusal": { "code": "...", "message": "..." } }`.

## Reading (`data_calls`) and writing (`writes`)

Declare collection access on `PluginSource.data` — **without `data`, the plugin cannot read and the host silently ignores `"writes"` and returns it as plain JSON output**:

```json
"data": { "collections": ["GameEvent"], "ops": ["query", "insert"], "stamped": {} }
```

To read, return an object with `data_calls.requests` (**a bare array is refused**):

```json
{ "data_calls": { "requests": [{ "id": "log", "query": { "collection": "GameEvent", "filter": { "game_id": { "_eq": "g1" } }, "order": { "seq": "ASC" }, "limit": 256, "fields": ["seq", "kind"] } }] } }
```

The host re-invokes the plugin with `input.data_results.<id>.result.rows` (max **256 rows** per query, page with `offset`; max **64 rounds** per call).

To write, attach `"writes"` to the final output (max **100 writes** per call, committed atomically). Use `"insert"` (**not `"create"`**), omit any `stamped` fields from `write.fields` (the host stamps them), and rely on `@index(unique: true)` in collection SDL for `on_conflict` (`"ignore"` or `"fail"`):

```json
{ "ok": true, "writes": [{ "op": "insert", "collection": "GameEvent", "fields": { "seq": 12 } }] }
```

## Testing and wiring

- Include `tests` (`input`/`expect` pairs) in `plugin build` covering rules and refusals (any failure aborts install), and exercise the installed artifact with `plugin run node/NAME` when runtime data/host behavior matters.
- **Install ≠ wire:** wire `node/NAME` into each caller's `Tools` via `pack wire node/NAME` (or preserve existing `integrations.plugins` on `tools update`, effective next turn); rebuilds automatically move existing pins (`selections_moved`).
- To ship in a pack, use `pack export --plugin-source NAME` (or `manifest.json` `plugins`) and select `<namespace>/NAME` — **never pin `node/NAME`** in `pack_config.json`.
