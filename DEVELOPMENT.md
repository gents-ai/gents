# Development

Building Gents from source. To use Gents, install the desktop app as
described at [docs.gents.xyz](https://docs.gents.xyz) instead.

## Requirements

- **Rust** — via [rustup](https://rustup.rs), which installs the toolchain
  pinned in `rust-toolchain.toml`.
- **C/C++ toolchain** — `cc`, `c++`, and `make` (native crypto dependencies).
- **CMake** — `brew install cmake` or `apt-get install cmake`.
- **protoc** — `brew install protobuf` or `apt-get install protobuf-compiler`.
- **OpenSSL headers, `pkg-config`, and `perl`** — `brew install openssl pkg-config`
  or `apt-get install pkg-config libssl-dev perl`.
- **Git with HTTPS access to GitHub** — DefraDB dependencies are public, pinned
  revisions.
- **Lean** (proofs only) — [`elan`](https://github.com/leanprover/elan).
- **Desktop app** (optional) — Node.js 22+ with `npm`, and the
  [Tauri 2 prerequisites](https://v2.tauri.app/start/prerequisites/). On
  Debian/Ubuntu: `apt-get install libgtk-3-dev libwebkit2gtk-4.1-dev libsoup-3.0-dev libjavascriptcoregtk-4.1-dev`.
  To build without the GTK toolchain, use
  `cargo build --workspace --exclude gents-desktop-tauri`.

## Build and test

```bash
make help                                    # curated build/test targets
make test-agent                              # runtime crates (the CI runtime suite)
make test-eval-drivers                       # eval and optimization drivers (gents-eval)
cargo check --workspace --all-targets
cargo test --workspace                       # everything
cd crates/gents/proofs && lake build         # Lean proofs
```

Desktop app, from the repository root:

```bash
npm ci                                       # npm workspaces
make desktop-native-dev                      # run the Tauri app
npm --prefix apps/gents-desktop run test:ui  # deterministic UI gate
make desktop-native-build                    # distributable bundle
```

Use `make desktop-native-build` rather than a raw `tauri build`: it builds and
stages the target-suffixed CLI sidecar that the bundle's `externalBin` requires.
Launch the app with `--desktop-home` naming an empty directory to exercise first-run setup
without touching your own node.

`AGENTS.md` holds the working rules for changes; the
[proof map](crates/gents/proofs/AGENTS.md) identifies the modeled surfaces.

## Start a Vera home with device enrollment

Build the CLI with `cargo build -p gents-cli --features vera`. For a new home,
pass `--document-acp vera --create-transport-group` to `gents init` alongside
your usual model and identity options. The client signs the creation of its
device group and the admission of this runtime. The JSON result includes
`transport_group.account` (the client DID) and `transport_group.group` (the
document ID for later membership changes).

Start the same home with `gents server --transport-account <client-DID>`.
The server checks the account's certified assignment before opening a listener.
Registry, endpoint, directory and enrollment operations check membership again
when they run. Revoking the runtime's membership stops subsequent publication.
A Vera home started without the account option leaves peer publication idle.

By default a Vera home runs in process with its Node as the sole operator.
To create a home its account's devices will share, pass `--document-acp vera
--shared` to `gents init`. Administrative changes then require signatures from
both the account and this device's Node, and this device starts as the
active one. Every device of a shared home runs its own embedded node.

To add a backup, take the signed invitation from the active runtime's
`/status` response at `enrollment.token` and the account DID from init's
`transport_group.account`. Run this on the joining device.

```sh
gents runtime p2p enrollment join-device "$INVITATION" --account "$ACCOUNT_DID" --listen "$BACKUP_ADDRESS"
```

Use an address the active device can reach. For two processes on the same
machine, use loopback and distinct ports. The joining command prints a request
ID and the device DID, then waits. Approve that request on the account client.

```sh
gents runtime p2p enrollment pair-device "$REQUEST_ID" --device "$DEVICE_DID"
```

The desktop onboarding form takes the same invitation and account DID in a
Vera-enabled build. Approve the displayed device in the active home's
**Sharing** screen. Start the backup after setup reports that it joined.

```mermaid
sequenceDiagram
    participant B as Joining device
    participant A as Active device
    participant C as Account client
    participant V as Vera
    B->>A: Signed invitation and pairing request over PINC
    C->>A: Register candidate Node and sign admission
    A->>A: Save the exact signed approval and sealed answer
    A->>V: Finalize the device change
    B->>A: Read its signed approval
    A-->>B: Sealed answer
    B->>B: Install and publish the protected backup
```

Before admission, the joining device uses an authenticated PINC stream for
the signed request and sealed answer. It saves the original request and its
one-time opening key in encrypted local storage. Repeating the joining
command after restart resumes that request. The active device can finish
publishing an approval it durably staged before expiry. A new approval still
requires a current invitation.

The account client verifies the signed request and registers the candidate
Node. On the active device, `prepare_pending_pairing` prepares the admission
challenge and `approve_prepared_pairing` applies the signed change. The
joining device calls `open_pairing` and checks that the approval binds its
Node and account. `initialize_paired` catches up and builds the protected
backup in a staging directory. The installer publishes the directory after
the store closes and records its provenance. An interrupted publication can
resume from the same invitation after checking the stored identity, account,
and protection record.

On startup the backup restores its account-registered `Node` over PINC.
Vera can follow the active device and participate in role changes while the
local agent is being configured. The foreground server reports
`agent_configuration_required`, and `/status` exposes that field while the
lifecycle is `awaiting_agent_configuration`. The runtime signs that phase in
its control receipt. The account can read the backup's Node
and use the shared-home controls under the existing authorization. The host
watches for a default-agent selection for this Node and starts the agent
runtime when it can read the selection. Pairing leaves inference settings
and credentials on the device where they were configured.

To remove a backup from the active home, the account client runs
`gents runtime p2p enrollment remove-device "$GROUP_ID" "$DEVICE_DID"`. The
group ID comes from init's `transport_group.group`. Pairing with
`--replace-device "$OLD_DEVICE_DID"` removes the old device before admitting
the replacement. Removal withdraws Vera and transport access, then settles
the active runtime's enrollment approval before clearing the local roster
entry.

The active role moves between a shared home's devices by term certificates
that Vera checks. The record of every device that runs a node keeps the
home's genesis record and the account-signed registration of its Node, the
creating device's included, so any device can take either part. A switch
(`take_over` and `follow` in `document_acp`) is recorded pending before Vera
is asked, and a handover before its certificate leaves the device; the part
is recorded once Vera switched. A start tries the pending part first: a
takeover Vera never accepted starts again as the backup it was, a device
another holds a later term than starts as that device's backup, and a
handover that issued no certificate is resumed. Pairing a device again
removes the key it was listed under before from the deployment's state once
the new one is listed, and its entry keeps the earlier key (`replaced`).

The devices ask each other over a channel on the peer transport their
nodes share (`gents_p2p::device_channel`): letters signed with the sender's
transport key, naming the home, the device asked, a nonce and the time.
The device asked acts only on a letter a device its state lists signed for
it within a minute, under a nonce it has not accepted, and approves a term
change or takes the home over only when the change names the sender or
itself. A device asks where another stands, for its approval and to take
the home over. `leave` hands the home to the most caught-up backup that
answers, the two devices approving, and keeps it active when none answers;
`take_over_when_gone` has a backup whose newest block is older than the
switching freshness and whose active device does not answer take the home
over when it leads among the backups that answer, another backup
approving. The last backup can recover with the account key using
`gents runtime p2p recover-device --confirm-data-loss`. The active runtime
attempts handover on graceful stop and, on macOS, before sleep. The runtime
watches for a certified demotion and for loss of the active device. Pairing
stores PINC peer addresses, and listed devices can refresh their own route
over the signed channel.

A Vera home keeps its node's validator key and consensus share, and the
device key the account's other devices know this device by, where it keeps
its store key: in the login keychain beside a keychain store key, and
otherwise sealed under the store key in `data/vera/signing`. The node
directory holds none of them.

A shared home's record lists the account's devices: each device's key, the
address its node is reached at and its part. The active device admits every
other listed device as a backup, and a backup follows the listed active
device. The active device starts with switching from its first start, also
while it lists no other device, so a device paired later is admitted on the
running node; a home that is not shared starts without it and takes no
device.

The stored list is what a home's node runs with (`DeviceList` in
`document_acp/devices.rs`): every start configures the node with it, and
pairing writes the new device into it before it asks the running node to admit
the device (`document_acp/device_sync.rs`). A process that ends between the two
starts again on the stored list, so the device is admitted from the next start.
A set the node does not answer in time is asked again, after 250 ms doubling up
to 30 s, until the node holds the stored list, also when the pairing call was
dropped meanwhile. A list the node refuses, or does not take before it stops,
is stored without the new device again. A pairing whose process ended before
it finished leaves the device listed under a key nobody holds; pairing the
device again replaces that entry.

Each device keeps a local address book. Vera's finalized device list governs
membership. The signed device channel refreshes a listed device's PINC
address once the peers can reach each other.

A device's node listens for the account's other devices on a port the system
picks at the home's first start. The home records the address the node bound
and asks for the same port at every later start, since the other devices keep
dialing the listed address. If another program holds the port at a later
start, what happens depends on who dials it. The active device of a home that
lists a backup keeps its port, because the other devices are not told of
another: the open waits for the port, for under four seconds, and then ends
with "this home is unavailable: port N is in use by another program". The
home's record is left as it was, and the next open waits again and starts on
the same port once it is free. Any other device, in a home that lists no
backup or a backup itself, takes a new port; the home records it, lists this
device at it and stays on it. A backup that moved dials the active device as
before and is found again, and a home that moved before it listed a backup
hands the backup its current port when the backup is paired. The listener
binds loopback unless the server's peer
transport binds another interface (`--p2p-bind-addr`), which the listener then
binds too.

`gents server --reach-me-at <IP:PORT>` (or `reach_me_at` in `network.json`)
states the address the other devices dial instead of the listener's, as when a
router forwards a port to this device. The home lists the device at it and its
node announces it; the listener keeps its own port, which the forwarder must
target. A changed address takes a restart of this device, and the other
devices use it once their own lists name it. `home_reach` in `document_acp`
reports the listener, the listed address and who can dial it by its form: only
this machine for loopback, nobody for an address that names no host, other
machines otherwise. Whether a connection to it arrives is not checked.

A device that stays on runs a hub for the account's other devices with
`gents server --always-on <IP:PORT>`, at a fixed port (port 0 is refused,
since the other devices keep dialing the listed address): it relays their topic messages, among
them the key exchange of encrypted documents, and their sessions, at that
UDP address, under a key kept in `hub-secret-key` in the home. On a shared
home its entry in the device list names the hub, and every device's node
names the hubs its list names unless `--p2p-hub` (or `network.json`) names
hubs, which replace them. A device's list changes only by pairing, so a hub
started after a device paired is not in that device's list.

## Read the documents assigned to a node

On an embedded Vera home, use the receiving node's local `ConfigAccess`.
Defra checks its `DacStatus` permission and requires the query subject to match
the authenticated DID. For example, to read this node's inventory from one issuer:

```rust
let assignments = access.certified_assignments(defra_node::AssignmentQuery {
    policy: policy_id,
    resource,
    relation,
    subject: node_did,
    issuer: issuer_did,
    not_before: last_accepted_position,
}).await?;
```

Use `assignments.object_ids` and `assignments.position` from that single answer.
A successful empty set clears the inventory for this scope. If a proof is
unavailable or fails verification, preserve the last accepted inventory. Pass
its position (term, height and block hash) as the floor on the next read.

A workload owner can use `watch_assignments` to reconcile running work. Its
`AssignmentRuntime` adapter supplies the collection-specific signature checks
and start/stop operations. If revision B is withdrawn before the body of C
arrives, the watcher saves C’s certified revision before stopping B. After a
restart it finishes outstanding stops even while the authority is unreachable,
and rejects an older view when reads resume. The applied
inventory advances after the stop succeeds. C can start once its body is verified.

The watcher is a Rust API for workload owners. `gents utils debug fleet slots`
reports a snapshot and does not start a watcher. The restart test uses a real
embedded Vera provider and reopens Defra from disk. Its workload adapter tracks
running IDs and body availability in memory. A fleet integration must supply
the adapter that verifies its signed documents and controls its running work.
[Receiver API](crates/gents-store/src/config_client/assignment_receiver.rs) ·
[Restart and withdrawal tests](crates/gents-store/src/identity/enrollment_grant/withdrawal_tests.rs)
