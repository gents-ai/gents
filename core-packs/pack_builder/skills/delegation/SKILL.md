# Gents Delegation & Helper Agents (`gents::delegation`)

Delegate when a separate context, concurrent execution, or a recurring permission-isolated role pays off; otherwise finish directly. Reference syntax with `config help agent` and `config help agent-target`.

## Choosing or creating a helper

- Avoid creating duplicate agents: check `config agent list` and reuse an existing specialist role when one fits.
- For recurring or narrow jobs, create or clone a scoped specialist agent (`config agent create` / `agent clone`) with minimal `Tools`.
- To spawn a fresh session of your own role without cloning, use the built-in `engineer` target (or point an `AgentTarget` at your own `agent_did`).

## Wire delegation before calling `agent`

Delegating to a helper takes two steps (changes to your own `Tools` take effect on your **next turn**):

1. Create an `AgentTarget` (`name` is the alias passed to `agent new`; `agent_did` is the exact DID from `agent list` or the creation receipt; omit `target_node_did` for local helpers):

```json
{"argv": ["agent-target", "create", "reviewer"], "set": {"name": "reviewer", "agent_did": "<AGENT_DID>"}}
```

2. Read `config tools get`, preserve existing `agents` fields, and set **both** `agents.enabled: true` and `agents.target_ids` (selecting `target_ids` without `enabled: true` leaves delegation disabled):

```json
{"argv": ["tools", "update"], "set": {"agents": {"enabled": true, "target_ids": ["reviewer"]}}}
```

## Brief and verify

- **Boundary:** hand off self-contained work (a plugin, page, import, bulk reading, or independent check); keep the overall plan, shared schemas, and final handover. Never let two writers modify the same file or document.
- **Brief clearly:** state the goal, done criteria, relevant file paths (not pasted files), any `gents::*` skill to load, what not to touch, and what to report.
- **Workflows:** inside a background `workflow`, spawn only targets in `input.ceiling.targets` and read replies from `slots[slot].text`.
- **Verify proportionally:** verify helper outputs in proportion to risk before building on them.
