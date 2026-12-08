# Gents Automation (`gents::automation`)

An `EventSource` or `Schedule` fires a `Trigger`, which runs a `Task` on an agent with a prompt rendered from the firing document. Reference syntax and field shapes via `config help automation`, `trigger`, `task`, `event-source`, and `schedule`.

## Routing and loop prevention

- **One consumer per event:** put the deciding field directly on the firing document and filter on it so only the intended trigger wakes up.
- **Never feed your own trigger:** before enabling, trace what each task writes and which event sources watch those collections. Write to a different collection, or ensure the filter cannot match the task's own output.

## Sessions and concurrency

- Omit `session_id_template` for a new session per fire. For one continuing session per key, set `session_id_template` (e.g. `game:{{ doc.game_id }}:red`) with `create_session: true`; to post into an existing session, set `session_id_template` to that session ID.
- Pair concurrency with session shape: `queued_serial` with per-key continuing sessions, `serial` (skip while busy) with periodic refreshes, `latest_only` to supersede, or `parallel` (default) for independent fires.

## Scoped agents and safe rollout

- Avoid leaving recurring tasks on The Engineer: reuse an existing specialist role (check `config agent list` to avoid duplicates) or create a small scoped agent with only the `Tools` the task needs. Never let a task configure its own triggers.
- **Always pass `options.agent` explicitly on `config task create`** — omitting it defaults ownership to you, and `agent_did` cannot be changed later.
- Enable one trigger at a time, cause one real event, and inspect the resulting request, output, and fire count. Route failures needing human attention to the mailbox.
- If a trigger loops or fails to fire, follow `gents::troubleshoot`.
