# Proofs

## Lean owners

A Lean owner is the definition that makes one decision: a pure function from
observed state to an action, with the theorems about it. Models live in
`Proofs/`, one directory per crate layer, and import only downward. When a
model and the Rust disagree, the model is changed first and the Rust follows.

## Building

`lake build` (in this directory, with the toolchain in `lean-toolchain`) builds
the `Proofs` library from `proofRoots` in `lakefile.lean` and runs the default
checks: `importClosure` refuses a module outside the roots' import closure,
`importLayers` refuses an import that points up the layers in
`.github/scripts/lean-import-layers.json` (which also records modules placed
away from their Rust owner, with the reason), and `canonicalOutputMap` checks
`contracts/canonical-output-map-*.json`. A module under `Proofs/` with its own
`main` is listed in `proofRoots`.

`make lean-packages` (run automatically by `make worktree`) provisions
`.lake/packages` from the shared manifest-keyed cache under the repository's
common `.git` directory or another matching worktree, or fetches Mathlib's
precompiled cache once. On macOS 15.4+ (including macOS 26/27),
`lake exe cache get` fails with
`dyld: __DATA_CONST segment missing SG_READ_ONLY flag` because Lean 4.18's
bundled LLVM 15 `ld64.lld` omits `SG_READ_ONLY` (fixed upstream in Lean 4 PR
#6063 / issue #7917). `make lean-packages` avoids the native `cache` binary by
running `lake build Cache.Main` and
`lake env lean --run .lake/packages/mathlib/Cache/Main.lean get`.

## Proof map

Each layer directory under `Proofs/` specifies one crate layer (the JSON above
names the crates); a model group keeps its path below the directory, so one
group can span layers.

| Directory | Models |
| --- | --- |
| `Shared` | Ids and time, provider-input shaping shared by `gents-protocol`, `gents-loop` and `gents-claude` (rendered capture, tool result text, account rotation, completion retry), canonical output state |
| `Store` | Store access and its errors (`AccessClassification`, `DecisionRead`, `StorageFailure`), persistence and storage observation, the write gate, home opening and handoff, key custody, subscriptions, schema installation and view admission (`SchemaInstall.lean`, `SchemaView.lean`), pack identity derivation (`Identity/PackIdentity.lean`), and the access policy (`Identity/`; `cargo run -p gents-lean-vocab --example regenerate_household_policy` writes its YAML into `crates/gents-schemas/schemas/agent/` through `GenerateHouseholdPolicy.lean` and `GenerateHouseholdPolicyV2.lean`), source workspace access and receipt trust (`Identity/SourceWorkspaceAccess.lean`), the schema migration gate (`Identity/SchemaMigrationGate.lean`), managed scratch (`Scratch.lean`, `tla/ScratchLease.tla`) |
| `Documents` | Configuration documents and their publication (`ApplyReconcile/`), defaults, desired state, application collection admission (`CollectionAdmission.lean`), skills, document views, source workspaces and their digest, paths, tree, budgets, tags and membership fence (`SourceWorkspace.lean`), voice profiles and dictionaries (`VoiceProfile.lean`, `VoiceDictionary.lean`) |
| `Inference` | Backend admission and inference calls, scheduling, accounts and their resolver, usage reads, inference recovery |
| `P2P` | Enrollment, transport admission of enrolled peers (`PeerAdmission.lean`, `tla/NativeReplicationRevocation.tla`), the peer listings (`Operations.lean`), the backpressure obligation model |
| `Pack` | Pack resolution, core packs, plugin wiring, grants and ownership, sandbox database budget (`SandboxDbBudget.lean`, `tla/SandboxDbBudget.tla`), source builds: placement, verdict, lens ABI and page bundle (`SourceBuild.lean`) |
| `Session` | Requests and execution leases, sessions, forks and recovery, the session queue, prompt assembly, compaction and transcripts, command policy, managed execution, workspaces, hooks, client turn-state derivation (`Client/`) |
| `Tools` | The tool surface, self-config and its grants, tool policy (`ToolPolicy/PluginServiceLifecycle.lean`, `tla/PackServiceLifecycle.tla`), root admission, edit matching, LSP and MCP health, agent experience memory and automatic session recall (`Memory/`), source install admission (`SourceInstall.lean`, `tla/SourceWorkspaceInstall.tla`), native replication of application collections (`P2pReplication.lean`, `tla/NativeReplicationRevocation.tla`) |
| `ToolCalls` | Tool dispatch, background tool rows, plugin jobs, trigger identity, tool-call recovery |
| `Automation` | Triggers and event delivery, callbacks, Goals and Goal automation, processes, hook instantiations |
| `Observe` | File inventory, retry summaries |
| `Runtime` | The completion loop and its retry, canonical output execution, inference-call composition, runtime reconcile and startup, backend health, evals and optimization, the cross-machine composition and the request/process properties (`Properties/`) |
| `Clients` | The client shell (`ClientShell/`), hands-free voice conversations (`Voice.lean`), observation and sync health, client identity metadata, outbox, installation repair, service lifecycle |
| `Conformance` | Family emitters, the contract program (`Contracts.lean`), the coverage ledger |

## What a theorem claims

Lean liveness is existential unless a theorem says otherwise: an
`*_eventually_*` or `*_convergence` name states that a finite legal path
exists, not that a fair scheduler takes it or that it finishes in bounded time.
Fair-scheduler progress belongs to TLA+, and deadlines and watchdogs to the
Rust owners. Time and the request, peer and node ids are abstract naturals
(`boundary.model.nat-typed-ids-time`). DefraDB storage, merge and event
delivery, the network, providers, external tools and the OS sandbox are
premises, each a `boundary.` entry in the coverage ledger.

## Conformance families

An owner becomes a family that Rust replays:

- `@[conformance_function]` marks a function over a finite domain; every input
  is a case.
- `@[conformance_family]` marks a `Conformance.Family` (`inputs`, `model`) when
  the domain is not finite; the inputs are chosen by hand.

A family's key is its declaration name in snake case with the components joined
by `_`; `crates/gents-lean-vocab/families.schema.json` lists every key with its
wire shape.

## Generated files

`make lean-regen` runs the model (`Proofs/Conformance/Contracts.lean`) and
writes `crates/gents-lean-vocab/families.schema.json` (from which the
`gents_lean_vocab::families::<key>` types are built),
`crates/gents-lean-vocab/src/generated.rs` (the snapshot decoders) and
`tla/generated/LeanDecision_*.tla` (the decision tables TLA+ specs read).
These files are regenerated, never edited. Tests load the snapshot from Lean
when they run.

## One consumer per family

Exactly one test that runs replays each family against the real production
function or real runtime/e2e fixture (`BootedRuntime`, `SignedHome`,
`ClaimedRequest` — see the root [AGENTS.md](../../../AGENTS.md)), never
against a test stand-in or a `#[cfg(test)]` production bypass, with
expectations taken only from the model. A consumer counts only in a Rust file
some target compiles (reached from a target root through `mod`, `#[path]` or
`include!`) or in a TypeScript test; a file outside every module tree is dead
source, and the structure test `every_rust_source_is_compiled` refuses a new
one.

```rust
gents_lean_vocab::families::<key>::replay(|input| production(input));
```

To find a family's consumer:

```bash
git grep -nw <key> -- crates apps packages ':!crates/gents-lean-vocab/families.schema.json'
```

## The scan

`crates/gents-lean-vocab/src/consumer_scan.rs` finds each family's consumer
from its key in sources that compile and refuses a family no test replays
unless the coverage ledger lists it, a ledger entry naming a consumed or
unemitted family, a family replayed by more than one test, and any new
`*_unreached` family. One command proves the layer closed (with the Makefile's `RUST_MIN_STACK`; read the test
count, a filter matching nothing passes):

```bash
cargo test -p gents-lean-vocab consumer_scan
```

## The coverage ledger

`Proofs/Conformance/CoverageLedger.lean` lists only what no test consumes; a
consumed family has no entry.

- `boundaries`: a permanent fact about the database, operating system, host,
  provider or WASM guest that no Gents test observes, with its reason. A name
  beginning `boundary.` is a premise; any other name is an emitted family whose
  cases only that fact decides.
- `openFamilies`: emitted families with no consumer, by name only. It is
  empty, and `OPEN` in the scan pins it so it never grows: a new family
  arrives with its consumer.

An owner emits one family over the cases production reaches; cases production
cannot express stay Lean theorems, not an `*_unreached` complement family.
`featureSurfaceRequirements` names each surface a feature reaches and one
consumed family whose test evidences it.

## Adding a family

1. Write or change the owner; no `sorry`.
2. Mark it `@[conformance_function]` or `@[conformance_family]` and run
   `make lean-regen`.
3. In the same change, write the test that replays it against the real
   production function or real e2e fixture (never a test stand-in or
   `#[cfg(test)]` bypass).
4. Run the scan.

## Downstream repositories

A repository that builds on Gents (a pack, the Engineer) keeps its models in
`<repo>/proofs`, a Lake package with its own package name (e.g.
`engineer_proofs`, `packs_proofs`) that requires this one from its Gents pin
(`require proofs from git "<gents url>" @ "<rev>" / "crates/gents/proofs"`)
and imports the seam models it extends (`Proofs.Pack.*`,
`Proofs.Conformance.Family`, etc. — not `Proofs.Conformance.Contracts.*`, so
it emits only its own conformance families). Its module root is prefixed with
the repository's name, and its contract program is
`<Repo>.Conformance.Contracts`, built as the `contracts` executable, so the
tools find it by name:

- `gents_lean_contract::ContractProject::for_root(proofs_dir, "<Repo>")` names
  that program, and `load_contract_snapshot_for`, `load_contract_json_for` and
  `load_contract_stdout_for_project` build and read it under the same locks and
  caches as Gents's own. `proofs_dir()` finds `<repo>/proofs` from any crate in
  the repository; `gents_proofs_dir()` and `ContractProject::gents()` find
  Gents's own `crates/gents/proofs` whatever `proofs/` surrounds it.
- `gents_lean_vocab::tla::render_modules_from_snapshots(&[..], tla)` renders
  the table of every owner the specs in `tla` name from disjoint snapshots
  (e.g. Gents's snapshot plus the downstream contract's); a key held by more
  than one snapshot is refused.
- `tla_check.py run`, `select` and `check-headers` take `--tla-dir` and
  `--repo-root` for the downstream specs, `--library-dir` (repeatable) for a
  module directory TLC searches after `<tla-dir>/generated`, such as the
  pinned `tla/generated` here, `--schema` and `--proofs-dir` (repeatable) for
  the family schemas and Lean roots the headers are checked against, and
  `--no-workspace-crates` for a repository without a Cargo workspace.
  `run-tlc.sh` reads `TLA_DIR` and `TLA_LIBRARY_DIRS`. A module name that two
  searched directories hold is refused, by `check-headers` and by `run` before
  it reads a recorded outcome; every named owner must be defined in its
  resolved table; a recorded outcome is keyed by every module the
  configuration reads and every Java operator override beside one; and a
  path a flag names must exist.

## TLA+

Specs live in `tla/`; [tla/AGENTS.md](tla/AGENTS.md) gives the header grammar,
the expected-result rule and the commands.
