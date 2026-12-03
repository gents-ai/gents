Discover granted tools progressively without calling them (available both as globals and on `tools`, e.g. `tools.searchTools(...)`):
- `listTools(filter?)`: returns `[{name, summary, command}]` (optional substring filter).
- `searchTools(query, limit?)`: ranked search across names, descriptions and parameters, returning `[{name, summary, signature, score}]` (default limit 8).
- `describeTool(name)`: returns `{name, summary, signature, example, description, parameters, command}` (or closest matches with signature and example if unknown).
- Zero-JS mode: call `script` with `{"discover": "list"}`, `{"discover": "list <filter>"}`, `{"discover": "search <query>"}`, or `{"discover": "describe <name>"}`.
- `Object.keys(tools)`, `Object.keys(tools.NAME)`, `tools.NAME.description`, `tools.NAME.parameters`, `tools.NAME.signature`, and `tools.NAME.example` also inspect the surface directly. An unknown `tools.NAME`, or `tools` without a tool grant, is `undefined`.

Invoke tools with the caller's permissions:
- Direct call: `await tools.NAME({...})` returns parsed JSON where supported.
- Chained call (for any `{argv, options}` command tool): `await tools.NAME.sub1.sub2(arg, {opt})` or `await tools.NAME(["sub1", "sub2"], {opt})` builds `{argv: ["sub1", "sub2", ...], options: {opt}}` (lifting top-level schema keys like `set`, `clear`, and `target_id` on `config`; e.g. `await tools.config.agent.list()`, `await tools.sessions.transcript(id, {limit: 20})`). Leading primitive arrays on chained calls flatten into `argv`. Use bracket syntax for hyphenated segments (`tools.config["event-source"].list()`); `config` and `db` also accept camelCase (`tools.config.eventSource.list()`).
- A regular tool failure throws an `Error` carrying the tool's message (plus its compact signature and example on argument errors); catch it to recover. Hook-owned `agent` and `process` refusals resolve as `{ok: false, ...}` instead of throwing; check `.ok` (passing a `{ok: false}` receipt to `wait()` throws an `Error` carrying the refusal message and `next_call`).

Calls started before awaiting them (e.g. `Promise.all`) are batched: up to four consecutive calls to read-only tools run together, and every other call (a write, a repeated call, or a call after `sleep`) runs alone, in order.
