# Gents Access Control (`gents::access`)

Access control has two layers: **Tools grants** (which collections an agent can reach) and **ACP policies** (which individual documents an identity can read, update, or delete across every tool). Reference syntax with `config help policy`, `db help schema collections policy`, and `db help p2p scope`.

## Plan access (when defining a new policy)

For new collections or sharing boundaries, list who reads, who writes, and who must never see each collection (common shapes: private to owner, shared by named app agents, per-record owner, or append-only log).

- Grant each agent only the minimum `defra_query_collections` and `write_collections` (or narrow `DatastoreToolSurface` entries) its role needs.
- Avoid granting broad `db` writes or `config` grants to a routine worker agent when a scoped surface suffices.

## Per-document ACP invariants

1. Check `db help schema collections policy` and `db help p2p scope` before promising sharing limits; if a requested node-sharing boundary cannot be enforced, say so upfront.
2. Bind `@policy(id: "...", resource: "...")` when creating the collection: **policy binding is fixed at creation**, and **materialized views cannot carry ACP policies**. Create policies with `config policy create` and manage per-document access with `config policy grant` / `revoke`.
3. **A document belongs to the identity that creates it.** Never claim a restriction is verified until you test it with **both an allowed identity and a denied identity** — an allowed read proves only half.
