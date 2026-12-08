# Gents Node & Peer Administration (`gents::node_admin`)

Use this skill only for operator-requested node maintenance or P2P peer administration. For routine configuration and application work, stay on native tools (`read`, `edit`, `write`, `script`) instead of shelling out to the `gents` CLI.

## Own-node service updates

- **Never stop, restart, uninstall, or reinstall your own service.**
- To update this node when asked by the operator: run `gents runtime service update` (check `--help` first and always pass `--home <node-home>` so commands target the intended home rather than an ambient default).
- The command returns **acceptance, not completion**: report the operation ID, end your turn so the updater can retire the idle runtime, and inspect `gents runtime service update-status --home <node-home> <op_id>` after reconnect before claiming success.

## P2P enrollment and pairings

- Act on other nodes only when asked. Approve or deny only what the operator requested after verifying identity (`peer_did`).
- To enroll a node or replicate data between nodes, read `db` help topics `["help", "p2p", "enrollment"]` and `["help", "p2p", "pairings"]` first (and `["help", "p2p", "scope"]` before promising sharing limits).
