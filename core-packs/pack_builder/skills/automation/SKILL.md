# Gents Automation (`gents::automation`)

An `EventSource` (new documents in a collection) or `Schedule` (timer) fires a `Trigger`, which runs a `Task` on an agent with a prompt rendered from the firing document. Reference syntax and field shapes via `config help automation`, `trigger`, `task`, `event-source`, and `schedule`.

## Routing and loop prevention

- **One consumer per event**: put the deciding field on the firing document and filter on it so only the intended trigger wakes up.
- **Never feed your own trigger**: before enabling, trace what each task writes and which event sources watch those collections. Write to a different collection, or ensure the filter cannot match the task's own output.

## Sessions and concurrency

- **New session per fire** (default): for independent runs.
- **Continuing session per key**: set `session_id_template` (e.g. `game:{{ doc.game_id }}:red`) with `create_session: true`; the first fire creates it. To post into an existing session, set `session_id_template` to that session ID.
- **Concurrency**: `parallel` (default), `queued_serial` (in-order queue—pair with per-key continuing sessions), `serial` (skip while busy—pair with periodic refreshes), `latest_only` (supersede).
- A trigger disables itself at `max_fires_per_hour` and records why in `last_status` and `last_error`.

## Scoped agents and safe rollout

- Start with `config agent list`: reuse an existing specialist role or create a small scoped agent rather than leaving tasks running as The Engineer. Always pass `options.agent` explicitly on `config task create` (omitting it defaults ownership to you, and `agent_did` cannot be changed later).
- Keep automated agents small: grant only the `Tools` the task needs; never let a task configure its own triggers. Route failures that need human attention to the mailbox.
- Enable one trigger at a time, cause one real event, and inspect the resulting request and output. Count the fires.
- If fires or sessions are multiplying, **disable the trigger first** before investigating.
- If nothing fired, run `config trigger explain ID` and trace the first broken step before changing anything: source document exists → event source enabled on the right collection → filter matches → trigger enabled and linked to an enabled task → fire recorded (`last_status`/`last_error`) → request state → agent's `Tools` resolved.
