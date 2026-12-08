# Gents Troubleshooting (`gents::troubleshoot`)

Gather **live runtime evidence first** before guessing from static config. Change nothing until you identify the first broken step.

## Live runtime checks

- **Runaway fires or multiplying sessions:** **disable the trigger first** (`config trigger update ID` with `set: { enabled: false }`), then investigate.
- **Trigger did not fire:** run `config trigger explain ID` to trace the pipeline and follow the first failed or unknown stage. Two pitfalls `explain` may not surface directly: `EventSource.filter` is an **unquoted-key GraphQL object literal string**, and hitting `max_fires_per_hour` auto-disables the trigger (check `config trigger get ID` `last_status` / `last_error`). If the trace is still incomplete, inspect `sessions` for request `lifecycle_state`/errors and `config agent get ID` for resolved `Tools`.
- **Request, tool, or page failures:** inspect `sessions` and live documents in target collections. For a missing tool, check resolved `Tools` via `config agent get` (selection alone does not prove a call succeeds). For a broken page, run `config page lint ID` (and `config ux preview page/ID` when available) and verify `page.data` grants every surface/tool it calls.

## Discipline

- Separate observation from hypothesis; run one discriminating read or test before editing.
- Stop and report what you observed, tried, and ruled out when repeated attempts produce no new discriminating signal.
