# Gents Access Control (`gents::access`)

Access control has two layers on Gents: **Tools grants** (which collections an agent can reach) and **ACP policies** (which individual documents an identity can read, update, or delete across every tool). Reference syntax with `config help policy` and `db help schema collections policy`.

## Write the permission table first

Before creating collections or tools, list for each collection: who reads, who writes, and who must never see it. Common shapes:

- **Private**: only the owner/installer.
- **Shared by app agents**: only the named agents read and write.
- **Per-record owner**: each identity sees only its own records.
- **Append-only log**: authorized writers add entries; nobody updates or deletes them.

## Least-privilege Tools grants

- Grant each agent only the minimum `defra_query_collections` and `write_collections` (or narrow `DatastoreToolSurface` entries) its role requires.
- Never grant broad `db` write access or `config` grants to a routine worker agent when a scoped surface or single collection suffices.

## Per-document ACP enforcement

1. Check `db help schema collections policy` and `db help p2p scope` before promising sharing limits. If a requested node-sharing boundary cannot be enforced, say so upfront and offer what the node can enforce.
2. Create the policy with `config policy create`, bind `@policy(id: "...", resource: "...")` when creating the collection (fixed at creation; materialized views cannot carry ACP policies), then manage per-document access with `config policy grant` / `revoke`.
3. A document belongs to the identity that creates it. Never call a restriction verified until you test it with **both an allowed identity and a denied identity** — a success alone proves only half.
