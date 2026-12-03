# Exact rules: write a plugin

A plugin is code the node runs sealed: the same input always gives the same answer, so agents and pages can trust it. Use one wherever a rule must hold no matter who calls it.

Build it live with `config`: `plugin build NAME` saves the `PluginSource` document, compiles and tests it in the command sandbox, and installs `node/NAME` (`config ["help","plugin"]`, `config ["help","plugin-source"]`). No file is needed. JavaScript is the shortest path: `module.exports = (input) => ({ ok: true })`. Keep it pure: input in, answer out. Take randomness from a seed in the input, so results can be replayed.

Never hand-edit `~/.gents/plugin-builds/`, `afb.toml`, `manifold.json`, or `~/.gents/plugins/installed/` — always edit `PluginSource` and rebuild through `config plugin build` (or `config pack build`).

## Contract

One JSON value in, one out. An error the caller can act on is a normal output, such as `{ "ok": false, "refusal": { "code": "...", "message": "..." } }`.

## Declaring data access

Declare access in the source document's `data` field (or `plugins[].data` in a pack's `manifest.json`). Without `data`, the plugin has no data access:

```json
"data": {
  "collections": ["GameEvent"],
  "ops": ["query", "insert"],
  "stamped": { "owner": "caller_did" }
}
```

- `collections`: non-empty list of existing application collections on this node (or in the pack's `schemas/*.graphql`). Never Gents-managed or protected collections.
- `ops`: subset of `"query"`, `"insert"`, `"update"`, `"delete"` (use `"insert"`, not `"create"`).
- `stamped` (optional): maps a GraphQL field declared on a granted collection to a host-filled fact (`caller_did` everywhere; `session_id`, `request_doc_id`, `tool_call_doc_id` in tool calls and job steps; `job_row_doc_id`, `chain_root_doc_id` in job steps only). **Omit stamped fields from `write.fields`** — the host fills them automatically, and supplying a stamped field from the guest refuses the write.
- There is no `unique_keys` field in `data`. Unique keys for `on_conflict` are derived automatically at build/install from `@index(unique: true)` in the collection's SDL.

## Reading documents

To read, return this; a bare array is refused:

```json
{ "data_calls": { "requests": [ { "id": "log", "query": { "collection": "GameEvent", "filter": { "game_id": { "_eq": "g1" } }, "order": { "seq": "ASC" }, "limit": 256, "fields": ["seq", "kind"] } } ] } }
```

The host runs the requests and calls the plugin again with the original input. Results arrive at `input.data_results.<request id>.result.rows`. A filter value `"$caller.did"` resolves to the authenticated caller's DID. A query returns at most 256 rows, so page with `offset`. A call takes at most 64 rounds.

## Writing documents

Put `writes` on the final output:

```json
"writes": [
  { "op": "insert", "collection": "GameEvent", "fields": { "event_key": "g1:12", "seq": 12 }, "on_conflict": "ignore" }
]
```

- At most 100 writes per call, committed atomically with the tool call.
- `update` and `delete` require `doc_id` (`_docID`).
- `on_conflict` (`"ignore"` or `"fail"`) is valid only on `op: "insert"` when the collection has exactly one `@index(unique: true)` key and `fields` carries that key.

## Minimal data-writing build and wire flow

```json
{
  "argv": ["plugin", "build"],
  "target_id": "record_event",
  "set": {
    "language": "js",
    "description": "Validates and appends a GameEvent.",
    "source": "module.exports = (input) => ({ ok: true, writes: [{ op: 'insert', collection: 'GameEvent', fields: { event_key: input.key, seq: input.seq }, on_conflict: 'ignore' }] });",
    "input_schema": { "type": "object", "properties": { "key": { "type": "string" }, "seq": { "type": "integer" } }, "required": ["key", "seq"] },
    "data": { "collections": ["GameEvent"], "ops": ["query", "insert"], "stamped": { "owner": "caller_did" } },
    "tests": [
      { "name": "inserts", "input": { "key": "g1:1", "seq": 1 }, "expect": { "ok": true, "writes": [{ "op": "insert", "collection": "GameEvent", "fields": { "event_key": "g1:1", "seq": 1 }, "on_conflict": "ignore" }] } }
    ]
  }
}
```

## Test, rebuild, and wire

- Give `plugin build` at least one test case per rule as `input` and `expect` pairs, including refusals. Unit tests are single-round without DefraDB: pass mocked `input.data_results` to test post-query logic, or assert on `data_calls` / `writes` directly. A failing case installs nothing.
- Exercise the installed plugin with `config ["plugin","run","node/NAME"]` and a real `options.input`.
- To give an agent the tool for the first time, run `config ["pack","wire","node/NAME"]` (pass `options.agent` for another agent); if you lack the pack grant, read `config ["tools","get"]`, preserve existing `integrations.plugins`, and add the build receipt's `selection` (`{"plugin":"node/NAME","digest":"sha256:..."}`) via `config ["tools","update"]`.
- Subsequent `config ["plugin","build","NAME"]` rebuilds automatically move pins on `Tools` that already select `node/NAME` (listed in `selections_moved`).
- If you can't run the tests, report the plugin as not tested.

Then return to `plan-app`'s build order.
