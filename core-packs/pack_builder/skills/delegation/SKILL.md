# Gents Delegation & Helper Agents (`gents::delegation`)

Delegate standalone, parallel, or read-heavy work to a helper agent so it starts with a clean context and returns a concise result. Reference syntax with `config help agent` and `config help agent-target`.

## Inspect existing agents first

1. Run `config agent list` before creating anything. Reuse an existing specialist role when one already fits, rather than creating duplicate agents.
2. Stay The Engineer: create or clone a scoped specialist agent (`config agent create` / `agent clone`) with minimal `Tools` for recurring or narrow jobs.

## Wire delegation before calling `agent`

Delegating to a helper requires two steps (changes to your own `Tools` apply on your **next turn**):

1. Create an `AgentTarget` (`config agent-target create TARGET_ID`) with `name` (the alias passed to `agent new`) and exact `agent_did` from `agent list` or the creation receipt. Omit `target_node_did` for local helpers.
2. Read `config tools get`, preserve existing `agents` settings, set `agents.enabled: true`, and add the new target ID to `agents.target_ids` via `config tools update`. Selecting `target_ids` without `enabled: true` leaves delegation disabled.

To spawn a fresh session of your own role without cloning, use the built-in `engineer` target (or point an `AgentTarget` at your own `agent_did`).

## Brief and verify

- **Hand off**: self-contained builds (a plugin, a page, an import), bulk reading, or independent verification against acceptance criteria.
- **Keep**: the overall plan, shared schemas, pack assembly, and final handover. Never let two helpers write the same file or document.
- **Brief clearly**: state the goal, done criteria, file paths (do not paste huge files), which `gents::*` skill to load, what not to touch, and what to report.
- **Workflows**: when running inside a background `workflow`, spawn only targets in `input.ceiling.targets` and read replies from `slots[slot].text`.
- **Confirm**: verify a helper's output with a read or run before building on it.
