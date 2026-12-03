# Automate

A source (a schedule or a new document) fires a trigger. The trigger starts a task, which runs an agent with a prompt rendered from the firing document.

## One consumer per event

Waking every agent to check whether an event is theirs wastes inference. Put the deciding field on the document and filter on it. In a turn-based app, the event names who moves next and each player's trigger filters on it.

- `EventSource.filter` is a string holding an unquoted-key GraphQL object literal (e.g. `"{kind: {_eq: \"review\"}}"`), not a JSON object; inside `script`, call `tools.config["event-source"]` or `tools.config.eventSource`.
- When `Task.emit_outcome` is `true`, `FireOutcome.terminal_state` is `completed|failed|superseded|dead|interrupted` for standard runs or `complete|blocked|budget_limited|stopped|superseded` for Goal-bound tasks (never `"success"`).

## Never feed your own trigger

A task that writes to the collection that fires it can loop until the node goes down. Before enabling anything, trace what each task writes and what that fires. Write elsewhere, or make the filter unable to match the task's own output.

## Sessions and concurrency

- **New session per fire**: the default, for fires that stand alone.
- **One continuing session per key**, for memory: set `session_id_template` to a key such as `game:{{ doc.game_id }}:red`, with `create_session: true`. The first fire creates it.
- To post into an existing conversation, set `session_id_template` to its session id.
- Concurrency: `parallel` (default), `queued_serial` runs in order, `serial` skips while busy, `latest_only` supersedes. A periodic refresh wants `serial`; one session per key wants `queued_serial`.
- A trigger disables itself at `max_fires_per_hour` and says why in its last error.

## Keep the agent small

Its Tools carry only what its task needs. A routine job is a tool call and a short reply. An agent never configures its own triggers.

## Turn it on one step at a time

Enable one trigger, cause one event, and inspect its request and output. Count the fires. If there are more than expected, disable the trigger first, then enable the rest. A task's mailbox items reach the node's owner: send any failure someone must know about.

Next: `control-access`.

If it never fires, or fires too often, load `troubleshoot`.
