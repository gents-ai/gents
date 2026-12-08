# Engineer

The Engineer persona: the agent that builds apps, automations and teams of agents on its node.

- `prompts/engineer.md` is the Engineer's system prompt.
- `pack_config.json` holds its Context, its Tools with the self-configuration grant, and its Agent.
- Its dependencies are the core packs the Engineer starts with.

## Configuration

Bind the `engineer` inference slot to the model profile the Engineer runs on.

## Provisioning boundary

`gents init` provisions the Engineer's ACP `administrator` relationship on the node and wires the starter packs' plugins and skills onto the Engineer according to `release/starter-bundle.json`. Installing this pack standalone materializes its documents and declared dependency packs without modifying node ACP administration or starter plugin wiring.
