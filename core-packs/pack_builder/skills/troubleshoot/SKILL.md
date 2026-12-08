# Gents Troubleshooting (`gents::troubleshoot`)

Gather **live runtime evidence first** before guessing from static config. Change nothing until you know the first broken step.

## Inspect runtime evidence first

- **Runaway fires or multiplying sessions**: **disable the trigger first** (`config trigger update ID` with `set: { enabled: false }`), then investigate.
- **Trigger / automation issues**: inspect `config trigger get ID` (`last_status`, `last_error`) and run `config trigger explain ID` to trace the pipeline end to end.
- **Request & session failures**: inspect `sessions` (recent sessions, requests, tool calls, terminal states, failure reasons) and read live documents in the target collections to see what actually happened.

## Nothing fired checklist

Stop at the first broken step:

1. Does the source document exist in the expected collection?
2. Is the `EventSource` enabled and watching that exact collection?
3. Does `EventSource.filter` (unquoted-key GraphQL object literal string) match the document?
4. Is the `Trigger` enabled and linked to an enabled `Task`?
5. Was a fire recorded? Check `last_status` and `last_error` (`max_fires_per_hour` auto-disables).
6. Was a request created? Read its `lifecycle_state` and error in `sessions`.
7. Did the task's agent hold the needed tools? Check `config agent get ID` (own `Tools` edits apply next turn; other config edits apply next request).

## Missing tools and pages

- **Missing tool**: `config agent get` shows resolved `Tools`. Selection alone does not prove a tool works — verify with a real call.
- **Broken page**: run `config page lint ID` and `config ux preview page/ID` (when a renderer is available), and verify the page's `data` lists every surface and tool it calls.

## Discipline

- Separate what you observed from what you concluded; verify a hypothesis with a discriminating read or run before editing.
- Stuck after three attempts on the same failure? Stop and report what you observed, tried, and ruled out.
