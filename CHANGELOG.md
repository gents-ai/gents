# Changelog

All desktop crates and npm packages release together at `workspace.package.version`
(lockstep train). The bundled frontend and Rust bridge use generated types and
source consistency checks, not a separate runtime compatibility version.

## Unreleased

- P2P application replication is native: `DataPlanePairingDesired`, its
  `application_pairings` policy resource and `db p2p pairings
  preview|apply|revoke` (and `gents runtime p2p pairings applications|remove`)
  are removed. A Node administrator replicates application collections to an
  enrolled peer with `db p2p collections add|remove|pull|list` and fetches
  collection versions with `db p2p schema sync`; collections with a document
  policy replicate under the shared policy. The pairing reconciler manages only
  Gents-managed collections on an enrolled peer's replicator and removes the
  whole replicator when the enrollment is revoked or expires.

## 1.0.0-rc8 - 2026-12-15

- Desktop installer bundling fix: moved the `live-runner` test harness
  `bridge_runner` out of `apps/gents-desktop/src-tauri/src/bin/` into
  `examples/bridge_runner.rs` so `tauri-bundler` stops attempting to copy the
  ungenerated `bridge_runner` binary when packaging signed macOS `.dmg` and
  Linux `.deb`/`.AppImage` release installers (#4895).

## 1.0.0-rc7 - 2026-12-15

- Desktop release compatibility on Rust 1.100 and startup resilience: upgraded
  Tauri to 2.12.7 / `tauri-build` 2.7.6 (−22 workspace crates) and aligned mock
  IPC origins so signed macOS `.dmg` and Linux `.deb`/`.AppImage` release
  installers build cleanly (#4872), and allowed desktop startup to proceed when
  a system tray is unavailable (#4884).
- Major release binary size and compile-time reductions across CLI and desktop:
  - Switched `[profile.release]` to `opt-level = "s"` with `opt-level = 3`
    overrides on 9 hot crypto and embedding crates while keeping
    `overflow-checks = true`, `lto = "off"`, and `codegen-units = 16` (#4880).
  - De-monomorphized `gents-store` transaction retry engines and the
    `gents-loop` completion loop (−25 MiB `__TEXT,__text`, −131.9 MiB `.rlib`
    across workspace crates) (#4877).
  - Consolidated workspace crypto off `ring` onto `aws-lc-rs`, eliminated the
    dead macOS `__LINKEDIT` export trie (`-Wl,-no_exported_symbols`) across
    both `gents` CLI and `gents-desktop-tauri`, enabled release-only
    `-Wl,--icf=all` in `lld`/`mold` linker wrappers, boxed hot cross-crate
    `async fn` boundaries, and added `--remap-path-prefix` across release
    workflows (#4875, #4894).
  - Slimmed the desktop shell (`gents-desktop-tauri` / `gents-desktop-bridge`)
    by gating `gents-memory-embed` (68 MiB) behind the `memory-embed` feature,
    decoupling `account_recovery` from `vera-node`/`commonware`/`blst`,
    removing `__plugin-build` from desktop builds, and gating `bridge_runner`
    behind `live-runner` (#4881).
  - Bumped `defradb.rs` to `40b46ef0f524`, picking up `DynStore` erasure
    (`defradb.rs#4281`), `net` dropping `ring` (`defradb.rs#4274`), `bm25` /
    `async-graphql` slimming (`defradb.rs#4277`), and `ecdsa 0.17.1`
    (`defradb.rs#4282`) (−18 normal crates) (#4893).
- Faster developer, eval, and CI workflows: opt-in `cranelift-dev` Cargo
  profile (#4871), workspace `kache` unblocking across runners and
  `lint-variants` (#4873, #4874), single-pass check + unified native/macOS test
  builds (#4873), pooled-suite test stabilization (#4876), and batched/parallel
  eval transcript export (#4885).

## 1.0.0-rc6 - 2026-12-14

- End-to-end hands-free voice conversation stack: packs ship `VoiceProfile`
  configuration documents (`voice_profiles`) naming OpenAI-style transcription
  and speech endpoints, turn-end pause, approval phrases, and target
  `agent_slot` (#4767), backed by the core voice engine (#4768), `gents-shell`
  TUI voice controls (#4769), voice pack split (#4757), conversation context
  injection (#4800), and sentence-gap pacing (#4846).
- `afterburner` v0.3.4 and `nuclei` 0.5.10 alignment with slim embedder
  features, deduplicating the workspace onto a single `wasmtime` 51 /
  `cranelift` stack (−115 resolved crates) while keeping writable-page
  reclamation active (#4862), alongside updated `defradb.rs` and `vera.rs`
  pins (#4762, #4813).
- Multi-tenant ACP Lean/TLA+ model and tenant-scoped engineer / pooled eval
  runtime support (#4775, #4809, #4812, #4814, #4841, #4844, #4855, #4856),
  plus unified source workspaces and lens grants (#4773, #4785).
- In-flight requests survive agent `InferenceProfile` switches—adopting
  compatible changes at turn boundaries or cleanly pausing and resuming on
  incompatible switches (#4864); waiting requests return their worker slot to
  their concurrency level (#4859); and summary compaction preserves recent tool
  outputs verbatim while bounding retention targets to prevent runaway
  compaction loops (#4863).
- CLI, tools, MCP catalog, and service repair sweep (#4817), tool-surface and
  host-escape hardening (#4803, #4805, #4806), desktop composer layout and
  accessibility polish (#4795, #4815), and provider credit-limit surfacing
  (#4798, #4867).
- `db schema view create` refuses a view that would serve documents past
  their `@policy`: a view that stores a copy of its source (a materialized
  view or a `@downsample`, which DefraDB builds without access control) when
  its source collection, a relation or relation ID its query names, the
  parent of a `@chunk` collection it reads, or a view it reads has a
  `@policy`; a view of any storage that reads such a collection through an
  existing materialized view or `@downsample`; a view over a Gents-managed
  collection; and a view declaring its own `@policy`, a `@downsample`
  target's included, which keeps no reader from its rows. A virtual view
  (`@materialized(if: false)`)
  over a protected collection is admitted and shows each reader only what the
  source's policy allows; a refused `@downsample` has no such form.
  `db schema collection update` and `db schema version activate` refuse a
  change that would leave such a view, including one that gives a `@policy`
  to a collection a stored view already reads. The store owner
  (`ConfigAccess::add_schema_view`, `patch_collection_schema`,
  `activate_collection_version`) enforces the same rule for every caller and
  decides and publishes one such change at a time on a node, so two
  concurrent changes cannot each pass on definitions the other is replacing.
- The runtime service no longer crash-loops when the macOS Keychain refuses or
  doesn't answer for its keys at start-up (the store key, the identity or the
  home's signing keys). It waits and retries instead of exiting and being
  restarted by launchd, and carries on once the keys read.
  `gents runtime service status` and `gents status` say it is waiting, and
  repair names the wait. The launchd job doesn't pass `--no-keychain-prompts`
  yet; that comes in a later release (#4748).

## 1.0.0-rc5 - 2026-12-10

- The runtime migrates off Tokio onto `nuclei`, `edge`, and `workers` across the
  core crates, CLI, shell, and hosts (#4706, #4734).
- `gents-shell` ships the overhauled TUI with tabbed sessions, live streaming
  work/mailbox views, menus, and saved preferences (#4721).
- Desktop adds contextual notification permission prompts and pacing (#4722),
  menu-bar attention badges while work waits on the user (#4725), and a
  reduce-motion setting following the OS or always reduced (#4726).
- Task-started sessions take the task label as their initial placeholder title
  and let the session titler rename them once conversation content arrives
  (#4740).
- `gents-media-host` holds a voice conversation: the microphone and speaker
  open together, microphone audio streams out in 20 ms frames at the rate
  the client asks for, speech is queued in chunks and can be hushed at once,
  and on macOS Apple's voice processing removes the speaker's echo from the
  microphone. The media protocol moves to version 2: one-shot `capture`,
  `finish`, `play`, `stop` and `devices` give way to `open`, `speak`, `hush`
  and `close`, so clients of version 1 must upgrade with it.
- `agent sessions` rows add `latest_request_id` and `latest_request_lifecycle_state`:
  the session's newest request in any state, queued and finished ones
  included, with the same choice of request as `agent read`'s default view.
  Both are `null` when this node holds none of the session's requests, or
  when that session's latest request cannot be read; the rest of the
  listing is still returned.
  `request_id` and `lifecycle_state` still name only the running request,
  and the `started_you` row is unchanged.
- When the result of an `agent new` or `agent message` call is shortened to a
  stub in later history, the stub keeps the child's `session_id` and
  `request_id`, so the caller can still address the session and request it
  started. Stubs without these IDs read exactly as before.
- `agent read` accepts `options.request_id` without a session id. It looks
  the id up among the caller's own requests on this node and reads that
  request's session. Unknown ids, other callers' ids and ids whose session
  cannot be messaged all get the same refusal. `view=recent` and `cursor`
  still need a session id. A blank `session_id` is now refused with
  `session_id must be non-empty when provided`, and leaving out both ids
  with `session_id or options.request_id is required`.
- Enrollment requests may name one-time X25519 and ML-KEM-768 sealing keys and
  the address the requesting device listens on, and an approval may carry an
  answer sealed to both keys (hybrid X25519 + ML-KEM-768 with HKDF-SHA256 and
  AES-256-GCM). The enrollment record types and protocol version move to v3
  with them, so nodes that enroll each other must upgrade together: an
  invitation or record from a node on an earlier version is refused as an
  incompatible enrollment schema, in both directions.
- Embedded Vera deployment records now record key custody and device-list
  metadata; earlier embedded Vera homes (including pre-custody solo homes and
  earlier `host`/`follower` records) are refused as an earlier version without
  modifying the home. `--vera-rpc-port` is removed.
- A runtime whose request router has terminally failed now reports itself not
  ready until it restarts. The published readiness row moves to format 4,
  which adds `router_failed`, with the new not-ready reason `router_failed`.
  The flag is kept for the life of the process; if writing it fails, the
  write is retried (the wait doubles, up to 30 s) until it lands, and every
  later readiness write carries it too. The next process's startup claim
  clears it, including after a graceful stop.
  - `/healthz` answers 503; its runtime check now carries `reason` whenever it
    is not ready (`router_failed`, `process_not_ready`, `readiness_missing`,
    `storage_unavailable`, ...).
  - `/status` still answers 200, with `status: "unhealthy"` and `ok: false`.
  - `gents start` finds no agent that can run (after its usual bounded wait
    for readiness) and opens the shell, which lists no runnable agent and
    says "The node runtime's request router failed. Restart this node to
    accept work again." (also when the router failed before taking on its
    generation); the desktop readiness view says the same.
  - The config-activation acknowledgement refuses (503) while the router has
    failed.
  - The embedded runtime's start-up wait (`wait_for_runtime_ready`) does not
    report a node ready while its router has failed.
  - Readers that use the shared readiness projection treat the node as not
    ready: `gents_node_readiness_*` metrics, `/fleet/slots`, goal pushdown and
    `gents diagnose`.
  - Process-state displays are unchanged and still show the process state,
    which stays `ready` (`gents_runtime_process_state`, the `/fleet` agent
    list, the `/self` payload, `gents status`).

  Compatibility: this build still reads format 3 rows (as a router that has
  not failed) and rewrites a format 3 row as format 4 when it claims it at
  startup. Earlier releases (1.0.0-rc3, 1.0.0-rc4) read only format 3: they
  classify every format 4 row, healthy or not, as
  `readiness_version_unsupported`, so a mixed-version fleet or an older
  desktop sees upgraded nodes as unknown until it is upgraded too.
- The runtime no longer depends on `rig-core`: provider requests, responses,
  streaming and the OpenAI Responses, Chat Completions and OpenRouter wires are
  native to `gents-loop` and `gents-inference`. Request bodies and stream
  handling are unchanged.

## 1.0.0-rc4 - 2026-12-03

- Runtime peers use DefraDB’s PINC transport for enrollment and replication.
  Peer addresses use `<peer_id>@<ip>:<port>`, and the CLI accepts
  `--p2p-hub` and `--p2p-public-addr`. A saved Iroh configuration must be
  reconfigured before startup (#4419).
- Linux memory diagnostics can capture and compare process memory snapshots (#4503).
- The Harbor adapter includes a pinned FrontierHarness v1.1 recipe. Inference
  profiles can use their configured model when an OpenAI-compatible proxy
  advertises an empty or wildcard model catalog (#4519, #4520).
- The native service manager runs every host program it starts (`systemctl`
  included) with the application package's search lists removed. A desktop
  launched from an AppImage no longer loads the package's `libsystemd` and
  `libcrypto` into the host's service manager on a distribution newer than the
  one the package was built on, which had left the desktop unable to install
  or start its runtime (#4442).
- The Linux unit fences every status that means its program is gone — 126 and
  127, which `/usr/bin/env` returns for a missing or non-executable runtime,
  and systemd's 203 — and declares a start limit, so a unit whose `ExecStart`
  program is gone stops instead of restarting forever; a stale definition from
  an earlier install is replaced by the next install or start (#4442).
- Opening a store whose key is in the macOS login Keychain logs the read and
  waits at most 60 seconds for the Keychain. When the Keychain does not
  answer (an access dialog for a binary its item does not trust), the command
  exits 69 with a message naming the item and how to grant access instead of
  hanging without output (#4408).
- `gents server` sizes its store with `--store-memory server|desktop`, and
  `--write-buffer-mb` and `--write-buffers` now sit beside `--block-cache-mb`
  (also `GENTS_STORE_MEMORY`, `GENTS_BLOCK_CACHE_MB`, `GENTS_WRITE_BUFFER_MB`
  and `GENTS_WRITE_BUFFERS`, settable through a service environment file).
  The desktop client's store and the runtime service the desktop app installs
  on macOS use the desktop preset: a 64 MiB block cache and two 16 MiB
  memtables, against 512 MiB and two 32 MiB for servers (#4409).
- A pack's `${NAME}` / `${NAME:-default}` install-variable substitution now
  fills a number or a boolean field, not only text: the field's authored type
  decides, so `"threshold": "${FACTORY_COMPACTION_THRESHOLD:-0.3}"` decodes to
  the number `0.3` (or the value each dev supplies) while a text field whose
  substitution reads `"123"` stays the string `"123"`. Substituted text that is
  not the field's scalar is refused, naming the field's path and the variable.
  Breaking only for a pack that relied on such a substitution being rejected.
- The desktop app reads and saves the usage telemetry preference again. Its
  three commands were registered with no capability granting them, so Tauri's
  ACL refused every call: the setting reported that it could not be read and a
  consented app-open was never sent. The app's views now hold
  `product-telemetry` and the main view `product-telemetry-app-opened`, and the
  gate refuses a registered app command no production capability grants (#4446).
- A pack that ships several plugins offers one Enable for agent button, which
  asks which of its tools to enable, instead of repeating the same button on
  its line for every plugin (#4444).

## 1.0.0-rc3 - 2026-11-30

- Embedded core packs ship with the runtime: `pack_builder`, `web`,
  `dynamic_workflows`, `charts`, `data_tables` and `script` build with the
  release and embed in `gents`, so `gents init` installs them offline without
  the registry; pack archives declare their `gents_version` compatibility floor
  (#3744).
- Pack-declared collection ownership and lifecycle: pack manifests own the
  DefraDB collections they declare, with pre-validated schema patches, rollback
  on failed installs, and clean teardown on uninstall (#3572).
- Pack-declared application ACP policies and managed-agent callback ACP: packs
  can declare document access policies for their collections (applied through
  the Node actor), and callback and event-source dispatch enforces
  managed-agent ACP reads (#1048).
- Plugin retirement: completed the plugin retirement lifecycle so retiring a
  plugin stops dispatch cleanly and surfaces explicit recovery guidance (#3691).
- `gents --yolo` reuses the Engineer Agent with per-request approval and
  sandbox bypass instead of provisioning a separate agent, with hardened
  `unrestricted_run` admission, workspace sandboxing and steering isolation
  (#3629).
- Enrollment `deny` and `revoke` enforce ACP Node-administrator standing across
  every surface, and revoking a membership withdraws every generation's grant
  (#3681).
- CLI command grouping: grouped subcommands consistently across help text and
  Lean-backed `next_call` recovery hints (#3545).
- Registry `yank` POST requests now send an explicit `Content-Length: 0` header
  so proxies and registries that reject bodyless POSTs without it accept yanks
  (#4375).
- Linux command execution gains a Landlock and Seccomp sandbox for agent-run
  commands, paired with the `engineer_plugin_authoring` eval suite (#4334).
- Updated DefraDB (`b16f9c57`) and Vera (`faf4a4f`) pins, including scoped
  transactions, install-order shared collection ID derivation, and certified
  transport and denial checks (#4328).
- Runtime and store performance: eliminated event-stream and polling query
  amplification (#4354), bounded repeated source scans when appending tool
  output (#4355), removed quadratic Zanzibar reads, full-table child scans and
  unindexed tool-call queries (#4364), removed hot-path scans in session
  watchers, lease renewal and request claims (#4365), eliminated control
  watcher, EventSource and callback query storms (#4367), and eliminated
  observer, desktop bridge, P2P sweep and host query storms (#4368).
- Closed the remaining v1 Lean and TLA+ formal-model blockers, including
  immutable `CompactionEntry` source message version pinning, the 1.0 store
  migration contract, selected-Agent actor authority on private session paths,
  reasoning-block completion conformance, and partial-output terminal drain
  replay (#4338, #4342).
- Breaking: the harness pauses a Goal after 3 consecutive goal turns without
  progress, judged from what its Agent did, never its text: a turn makes
  progress when it changes the Goal or makes a tool call (name, canonical
  arguments, result) the previous turn did not. The Goal pauses as `paused`
  with reason `no_progress` and resumes like any paused Goal. A running
  background job before its deadline counts as waiting, not as no progress.
- Breaking: a Goal has a stop policy its user sets and its Agent cannot change
  (new `GoalStopPolicy` document, policy resource `goal_policies`): what one
  blocked report does (`stop_first`, the default; `confirm_once`, one
  confirmation turn first; `keep_trying`, the report is kept and the Goal goes
  on), a token ceiling (the enforced budget is the smaller of the Goal's own
  budget and the ceiling), a turn ceiling and `lifted`. Set it with `gents
  automation goal policy --session S`. The working Agent may now change or
  clear its own Goal's budget; the user's ceiling still bounds it. The
  Household policy ID changes, so an existing home is refused once.
- Eval seed stages take `expect_fire` (default `true`). With `false` the stage
  passes once the trial home is quiet with nothing fired for its seed, and
  fails if anything fires. A seed nothing fires for, in a trial runtime that
  kept running, now fails the subject (`model_acceptance`) instead of counting
  as infrastructure. A failed stage's verdicts carry what ended it in
  `raw.detail` (each failing trigger's recorded error, a seed nothing fired
  for), which `eval trial` prints. A `runs` capture reads every trigger-fired
  request that came into being while its stage ran, whoever started it, with
  its session, state, final message and tool results, selected by
  `trigger_id`, `source_collection` or `of_seed`. Breaking: `eval checks
  --json` prints `{"checks": [...], "stage_fields": [...]}`; the text output
  lists the stage fields after the checks.
- An Agent's request workers no longer follow its backend's `max_concurrent`.
  Each Agent runs up to eight requests at each of three causal levels (hop 0,
  hop 1, hop 2 and deeper), so a delegate, the delegate it starts, and other
  sessions start while the turn that caused them is open; only model calls
  wait for the backend, per call. A session's title audit (and any auxiliary
  request) waits in a lane of its own, so it no longer waits for the turn of
  its own session to end. `gents status` reports 24 workers per Agent.
  Plugin model calls take their permit from the same backend pool as agent
  calls (it was a second limiter of the same size), so a backend's server runs
  at most `max_concurrent` calls from one runtime, and a backend the runtime
  does not admit (unavailable, not yet probed) refuses plugin calls. Setup (`gents init`'s
  model choice, the shell and the desktop) recommends the unset default for a
  local server (it recommended 1) and 8 for hosted accounts.
- Breaking: every inference call records `first_token_at`, when the
  provider streamed the call's first text, reasoning or tool-call delta;
  response headers, keep-alives and message ids are not tokens. It is null for
  a call that was not streamed or that failed before a token, and each retry
  records its own. On the Claude Messages wire a tool call now streams its
  name as a tool-call delta when its block starts. A home whose
  `InferenceCall` predates the field is refused as an older home (exit code
  65) and left unchanged; start a new home.
- Eval trials report the subject's time to first token, from a call's
  `started_at` to its `first_token_at`: `subject_usage` holds the first
  request's (`first_request.first_token_ms`, unknown when that first call
  streamed no token) and the median over the subject's turns that streamed
  one (`median_first_token_ms`). `eval trial` prints both, `eval show` adds
  their medians per cell and run, and `eval compare` shows their change on
  passing trials.
- The Engineer creates document access policies. `config` `policy create`
  registers a policy it writes (resources with typed relations and union
  permissions; names beginning `Gents` are the runtime's) as the calling
  Agent, which needs node permission `add-dac-policy`, now in the default
  Agent's `policy-delegate` set. The receipt gives the `@policy` line that
  binds it to a new collection; `policy grant` and `policy revoke` change its
  relations per document. Under `self_config_no_lockout` an Agent no longer
  revokes its own document relations. On a home initialised earlier the
  Engineer was issued the set without `add-dac-policy`, so `policy create`
  is refused there.
- Eval trials record what the subject agent itself spent, beside the
  home-wide `usage`: each completion's `subject_usage` holds its first request's
  prompt tokens and estimated component split (tool schemas among them), its
  turns' input, output and cached tokens, its tool calls split into direct,
  `script` and inside-script calls with failures, and its wall, model and tool
  time in milliseconds. A count some call left unrecorded is null beside the
  number of calls that left it. `eval show` reports medians and totals per
  cell and run over the trials that are evidence and over the passing ones,
  `eval trial` prints the trial's figures, and `eval compare` shows the
  change on passing trials without gating on it.
- Breaking: one blocked report pauses a Goal. When the working Agent calls
  `update_goal` with status `blocked`, the Goal stops issuing continuation
  turns at once and waits for its user; it is resumable, not failed. The
  user's next message in the session resumes it, as does
  `gents automation goal resume-request`. The reason the Agent gave is kept as
  the Goal's `blocked_reason` for the user to read and is never compared
  between turns. The rule that blocked a Goal only after three consecutive
  byte-identical reasons is removed, with the Goal's
  `consecutive_blocked_audits`, `last_blocked_request_id`,
  `last_blocked_reason` and `blocked_audit_threshold` fields, the creation
  claim's and Task fire's threshold, and Task `goal_blocked_audit_threshold`.
- A Goal with a token budget pauses when it reaches it. A Goal has a budget
  only when one is set (by the person creating or editing it, the Task that
  fires it, or the Agent for its own Goal); there is no default budget, and a
  Goal without one has no token ceiling. Reaching it runs one wrap-up turn, in
  which the Agent is told to summarize what is done, what remains and what it
  would do next, and then pauses the Goal as `budget_limited`. A person raises
  the budget with `goal set --token-budget` or lifts it with
  `--clear-token-budget` (also while the Goal is blocked or budget-limited)
  and resumes it. A Task fire whose Goal pauses records that pause as the
  fire's outcome; the Goal stays resumable.
- Task `goal_max_infrastructure_retries` (non-negative, default 2) sets the
  infrastructure retry limit of the Goals a Task creates. Every Goal a Task
  creates pins it, including Task messages to an Agent. A Task that sets it
  without a goal objective is rejected. Goals a person starts or the model
  creates keep the default. Goal snapshots and the desktop's Goal view report
  it, and the desktop Tasks panel edits it. A Goal's creation claim records it
  beside its token budget, so a replayed creation that asks for another limit
  conflicts, as one with another budget does.
- Breaking: the successor budget of a request lineage (operator reissues and
  background wake redrives) is InferenceExecution `max_request_retries`
  (non-negative, default 3, zero allows none) instead of a value clients sign.
  `AgentRequest.max_retries` is removed. A request's first claim decides the
  budget (a retry successor inherits its parent's, title and access-review
  requests take zero) and the request's Node records it as its own
  `AgentRequestRetryBudget` document, signed by the Node, which only the Node
  may update or delete; the working Agent cannot raise it, and a reclaim never
  rewrites it, so a configuration change reaches only lineages claimed after
  it. A request with no Node-signed budget (never claimed) may still be
  reissued by an operator but is not redriven automatically. The desktop no
  longer projects the budget into retry eligibility; the reissue refusal names
  it. `ReissueReceipt.max_retries` is absent until the lineage has been
  claimed. New policy resource `request_retry_budgets` changes the Household
  policy ID.
- InferenceRetryPolicy `max_rate_limit_wait_ms` (default 300,000 ms) is the
  longest provider rate-limit wait the owned loop holds; a longer wait fails
  the request as the provider's usage limit, and `backoff_ms` steps may not
  exceed it. Title, access-review and compaction calls hold the Agent's cap.
- A failed InferenceCall records the provider-limit verdict in
  `provider_limit` (`throttled` or `usage_limited`) and, for a usage limit with
  a reported reset, `provider_limit_resets_at`, in the same write as its
  `failure_reason`, under the Agent's `max_rate_limit_wait_ms`. Blocked turns,
  a Goal's usage-limit stop and its resume at the reset read these fields
  instead of reclassifying the failure text (#3923).
- A usage-limited InferenceCall also records what the provider stated of the
  limit: `provider_limit_window_minutes`, `provider_limit_tokens_used` and
  `provider_limit_tokens_limit`, each only when stated (xAI's free-tier
  refusal states all three and is now recognised as a usage limit). The
  `provider_limits` tool and `config backend accounts` show an Agent the
  usage refusals still standing on its profiles, read as that Agent, with the
  config call that moves a refused profile; `gents accounts list` shows the
  operator every Agent's. A refusal stands until its reported reset passes or
  a later call on the same backend and model completes.
- A Task can run a host command instead of an agent: `command: {argv,
  timeout_secs}` in place of `agent_did` and `prompt_template` (a Task with
  both, or neither, is refused). Each fire of its schedule Trigger runs the
  command on the node, in the operator's tool root, through the task-hook
  runner (120 s default timeout, capped output), with no AgentRequest and no
  model turn. The fire budget holds as for an Agent's Task, and a command
  Task's schedule Trigger may set `max_fires_per_hour`; the Trigger's
  concurrency holds too: `serial` skips a fire while the command runs,
  `latest_only` interrupts it.
  Each run's state, exit status and output tail land in the Trigger's new
  `last_run`, which `gents automation task show` lists. Event Triggers and
  `gents automation task run` do not run command Tasks yet: an event source
  reads documents as the Task's agent, and a manual run writes a request for
  one. Publication refuses a command Task's Trigger with an event source or a
  `session_id_template` (and so `queued_serial`). A pack that ships a command
  Task, or changes one's command, installs only under the operator's grant:
  `--grant-authority`, on the local and the hosted install alike, or the pack
  authority an installing Agent holds, and an install preview lists those
  Tasks under `command_tasks` (#3951).
- Breaking: the last runtime environment switches are flags (#1764).
  `gents automation job promote --javy PATH` replaces `JAVY`;
  `gents server --ux-preview-assets PATH` and `gents config pack ux preview
  --assets PATH` replace `GENTS_UX_PREVIEW_ASSETS`; the desktop app's
  `--gents-bin PATH` launch argument replaces `GENTS_BIN`; `gents-desktop
  --tauri-bin PATH` replaces `GENTS_DESKTOP_TAURI_BIN`. Release desktop builds
  take product telemetry settings only at build time (`GENTS_UMAMI_*` while
  compiling), never from the running app's environment. The desktop bridge
  test runner takes only flags; its harness turns its variables into them.
- Breaking: `GENTS_REGISTRY` is no longer read. `gents server --registry URL`
  chooses the registry an Agent's `config pack` commands resolve and search
  from; a tool call still names none. `gents init`, bare `gents` setup,
  `gents config pack starter`, `pack prune` and `automation job promote` gain
  `--registry`, as every other pack and plugin command has. Without the flag
  the public registry is used (#1764).
- Breaking: `GENTS_DESKTOP_HOME` is no longer read. The desktop app takes a
  `--desktop-home PATH` launch argument, and `gents-desktop init`,
  `gents-client-host --home` and `gents runtime desktop reset --desktop-home`
  keep theirs; without one the platform's application data folder is used.
  `gents init --desktop-home PATH` keeps the CLI client identity that
  administers the new home in `PATH/cli` and records that folder in the home's
  `init.json` (`client_identity`), so every later command given that home
  signs with it on any platform. Desktop provisioning passes its own desktop
  home this way instead of refusing a root the process did not resolve (#1764).
- Breaking: `GENTS_HOME` is no longer read. `--home` is the only way to choose a
  node home; without it commands use the folder chosen at setup, then `~/.gents`
  (Lean `HomeResolution`). The macOS uninstall script takes `--home DIR` and
  otherwise removes the folder chosen at setup (#1764).
- Breaking: `gents runtime service install`, `stop`, `restart` and
  `uninstall`, and a managed update's helper, refuse to run when the service's
  running job is an ancestor of the calling process, which they observe from
  the service manager and the operating system instead of
  `GENTS_CALLER_RUNTIME_HOME`. Where that ancestry cannot be read (a sandboxed
  command, a platform other than macOS or Linux) they refuse while the job
  runs. Agent commands no longer receive `GENTS_CALLER_RUNTIME_HOME`,
  `GENTS_CALLER_SESSION_ID` or `GENTS_CALLER_REQUEST_ID`, and a managed update
  submitted from an Agent's shell no longer posts "Runtime update complete" or
  "Runtime update failed" to the submitting session; read
  `gents runtime service update-status` instead. Update plans and receipts no
  longer carry `session_id` or `request_id` (#3922).
- Breaking: no home is converted in place. A home from a development build
  between v1.0.0-rc1 and v1.0.0-rc2 whose `Task`, `RepositoryPlacement`,
  `ToolServiceRegistry`, `CallbackResult`, `IsolatedWorkspace`,
  `WorkspaceReceipt`, `PackInstallation` or `Trigger` predates its current
  fields, including one rc2 upgraded, is refused as an older home (exit code
  65) and left unchanged; start a new home. The schema-migration engine
  (`gents-migration`) is removed.
- `gents server --pack-watch-limit` (default 16) bounds the pack UX
  observation streams (`/packs/ux/watch`) one runtime serves at once; the
  bound was a fixed count shared by every runtime in the process (#1764).
- Tools `host.max_background_tool_calls` (1 to 8, unset 8) bounds the
  background calls one request holds at once: Bash runs, remote service calls
  and plugin jobs together. The refusal reports the configured limit.
- Tools `host.max_instruction_chars` (1 to 262,144, unset 32 KiB) bounds the
  AGENTS.md text an Agent places in its context, from live discovery and from a
  workspace's frozen instructions alike. A workspace now freezes each
  instruction file up to 256 KiB, and each reading Agent bounds it.
- A pack plugin's `limits.max_rounds` (1 to 256) raises its request rounds per
  invocation above the default of 64; like the other limits, a raise needs
  consent at install (#1764).

- InferenceBackend `client_version` sets the wire client version that ChatGPT Codex and
  Grok OAuth backends advertise, replacing the `GENTS_CHATGPT_CODEX_CLIENT_VERSION` and
  `GENTS_XAI_GROK_CLIENT_VERSION` environment overrides; unset, each client's built-in
  version is used. InferenceBackend `request_timeout_secs` (default 120s) bounds one plugin
  model call through that backend, and InferenceExecution `title_timeout_secs` (default
  10s) bounds one title-generation attempt, replacing fixed timeouts. The OAuth token
  endpoint overrides `GENTS_CLAUDE_OAUTH_TOKEN_URL`, `GENTS_XAI_OAUTH_TOKEN_URL`,
  `CODEX_REFRESH_TOKEN_URL_OVERRIDE`, `GENTS_XAI_OAUTH_DEVICE_URL` are removed; refresh
  takes its endpoint as an argument (#1764).
- An application pairing no longer reinstalls its collections on authority
  read before its author lost the P2P mutation grant: each install re-reads
  the author's authority after the operations before it, and a change to the
  author's Agent, context or tools wakes the pairing reconciler instead of
  waiting for the periodic sweep (30 s by default). Documents written between
  the withdrawal and that sweep can still reach the peer, because replicators
  check no grant when they push (#3825).
- Breaking for desktop package consumers: `desktop_peer_status_fetch`,
  `DesktopApiAdapter.fetchPeerStatus` and `PeerStatusFetchRequest` are
  removed. A node's connection is checked with `reconnectNode`
  (`desktop_node_reconnect`), which asks the client's observer and answers
  with the node's runtime connection; the `fleet-read` grant still governs
  what the client snapshot shows.
- A `gents` command never stops, starts, enables, disables or replaces a
  background service that runs another home's node, whatever its `HOME` or
  `--home`. Which home the loaded job serves is read from launchd's or
  systemd's own record of it (the definition it was loaded from and its
  `--home`), not from a file under the asking process's `HOME`; asked to
  change such a service, the command names the two calls that start a node
  beside it or move the service. Test builds no longer reach the machine's
  service manager at all.
- Breaking: the runtime no longer reads its behaviour from environment
  variables; each is a `gents server` flag (#1764). `--block-cache-mb`
  replaces `GENTS_BLOCK_CACHE_MB` and refuses zero.
  `--p2p-registry-heartbeat-ms`, `--p2p-pairing-sweep-ms`,
  `--p2p-endpoint-heartbeat-ms` and `--p2p-registry-stale-ms` replace
  `GENTS_REGISTRY_HEARTBEAT_MS`, `GENTS_PAIRING_SWEEP_MS`,
  `GENTS_ENDPOINT_HEARTBEAT_MS` and `GENTS_REGISTRY_STALE_MS`, and
  `--p2p-network-id` replaces `GENTS_NETWORK_ID`.
- Breaking: `gents server --system-log` replaces `GENTS_SYSTEM_LOG=1`. The
  installed launchd and systemd definitions pass the flag, and a definition
  without it gains it from `gents service repair` or a managed update. On
  macOS, setup and repair no longer report the service log as out of date
  after a managed update re-serializes the LaunchAgent.
- Breaking: `gents init` and the interactive backend setup take the inference
  endpoint only from `--inference-url` (or a preset); `INFERENCE_ENDPOINT` is
  no longer read.
- Breaking: `gents server --fs-runner PATH` replaces `GENTS_FS_RUNNER` to run
  the native filesystem tools through a standalone `gents-fs-runner`. Without
  it the serving executable runs them, and builds plugin source, through its
  own hidden commands (#1764).

## 1.0.0-rc2 - 2026-11-10

- Desktop: a relaunch after the first run reaches the app again instead of
  stopping at "Startup paused · The background node could not be checked". The
  readiness check now reads the local Node's status with the key that set that
  home up, which is the one the Node admits as its administrator; enrolling the
  desktop's own key never made it one (#3645).
- A restarting server now claims the readiness its home's previous process
  left behind, demoting that row's process state before it opens client
  access. A runtime killed without shutdown leaves `process_state: ready` at
  the old generation and the row carries no process identity, so until now
  the next server reported its dead predecessor as ready. `/healthz` and
  `/status` `ok` now report unhealthy, and `/healthz` returns 503, for the
  whole restart window that previously answered 200; `gents_node_readiness_*`
  metrics, `/fleet/slots` and the desktop readiness view report the same
  unknown `process_not_ready` state for that window. External probes and
  alerts built on `ready == 1` will trip on every restart until the new
  runtime publishes its own readiness. The predecessor's generations and
  agent entries stay readable for diagnosis (#3643).
- Auxiliary requests route again. The router selected a request's session
  under the request's own requester DID, but a title audit's or access
  review's requester is the selected Agent, not the client that opened the
  session, so every client-opened session's title request stayed pending and
  the request watcher re-served it after each cooldown without progress.
  Sessions now receive generated titles, a request whose session stays
  unreadable is failed with a reason after three routing attempts instead of
  being retried indefinitely, and a title audit whose session row is not
  readable is logged instead of silently counting as already titled (#3657).
- Breaking: a home created by v1.0.0-rc1 or v1.0.0-rc0 is not opened,
  converted or migrated. Starting on one stops before any write (exit code 65)
  and says to back it up or delete it and run `gents`: export any configuration
  you want to keep with the release that created it
  (`gents config export --root <dir>`), move or delete the old home, run
  `gents` to set up a fresh one, and re-apply with
  `gents config apply --root <dir>` (sessions, transcripts, and peer/client
  enrollments do not carry over).
- The Engineer builds what you ask for on its node: the data, the pages you
  open in the desktop, and the agents and schedules that keep it running. It
  was a configuration guide; its prompt and description are rewritten for
  the new role.
- A page is a `Page` document on the node: its id, display name, module,
  optional stylesheet, the datastore surfaces and tools it may call, and
  whether it is enabled. The `config` tool creates, reads, updates and
  deletes pages and lints one with `page lint ID`, so an agent can add a
  page without a pack or the filesystem. The desktop lists the selected
  node's pages beside the home's plugins and loads them under their declared
  grants, keeping each page's enable choice, storage and notification
  switches per node. A pack can ship pages in `pack_config.json` (`pages`).
- A plugin can be written on the node. Its source is a `PluginSource`
  document: a name, language, one entry file, input schema, data declaration
  and test cases. `config plugin build NAME` compiles it in the command
  sandbox, runs its cases and installs it as `node/NAME`; a failed build or
  case installs nothing and the source stays for the next edit. A pack can
  ship plugin sources in `pack_config.json` (`plugin_sources`).
- `pack export NAME` in the config tool and `gents config pack export` write
  documents that are live on a node, and what they reference, to a new pack
  directory. Agents become agent slots, DIDs become the variables an install
  rebinds, prompts and skills become sidecar files, and pages, plugin sources
  and the application collections they use come along. A plugin built on the
  node ships as the pack's own plugin source. A reference a pack cannot carry
  refuses the export by name before anything is written.
- A plugin can declare the `host_call` import (`host_imports`). The host
  suspends it for one tool call on the calling agent's own tools, or a bounded
  sleep, and resumes it with the result. Each call is recorded as a tool call
  under the plugin's, runs with the caller's authority when the agent's Tools
  select the plugin with `tool_calls: true`, and stops when the plugin stops.
  `gents/script` is built on it. A selected plugin that imports `host_call`
  can be started in the background with `spawn_process`.
- The config tool gains `pack wire PACKAGE`, with `pack preview wire` and
  `--remove`: an agent that holds the pack grant wires an installed pack's
  plugins, job block, agent targets and skills into its own Tools and Context,
  or into another agent's with the agent catalog grant, as
  `gents config pack wire` does. A Tools edit that selects a plugin the node
  has not installed is refused.
- An installed plugin can be retired: `pack remove` now works for a pack that
  ships plugins or depends on one that does. It is refused while a Tools
  document the caller can read still selects the plugin, and names each one
  and the call that unwires it (`pack wire PACKAGE --remove`).
- Breaking: a pack's agent slot no longer binds to an existing agent because
  their names match. It binds only when the installer names the agent's DID in
  that install's own arguments: `--bind-agent SLOT=AGENT_DID` on
  `gents config pack install`, or the install variable
  `GENTS_PACK_BIND_AGENT_<SLOT>` in the config tool's `options.var`. The
  process environment never binds a slot, and a dependency's same-named slot
  does not inherit the binding; otherwise the pack provisions its own agent.
  `pack export` returns both forms for the agents it was exported from
  (`bind_agents`), and the install preview lists the bindings.
- A Trigger can open one session per rendered key (`create_session`), and has
  a fire budget, `max_fires_per_hour` (default 1000): exhausting it disables
  the Trigger and records why in `last_status` and `last_error`.
  `trigger explain` in the config tool and `gents config trigger explain`
  say why a Trigger did or did not deliver a document.
- A request that meets a provider outage is parked instead of failed, and
  continues from the turns it already completed once the provider answers
  again (#3590).
- After setup the desktop shows a "Starter packs" card listing the
  Engineer's six starter packs and the permissions each requests. Approve
  them one by one or all at once; approving restarts the local node for a
  moment while the packs install. "Not now" closes the card, and the same
  list stays in the Packs screen.
- `config plugin run` runs an installed plugin the way its tool call does: the
  host serves the plugin's data requests under the calling agent's access (and
  model, HTTP and, when the agent's Tools select the plugin with them, tool
  calls) and re-invokes it with the answers, and the plugin's writes commit
  with the call. A request the command cannot serve is an error that names it
  and the call that does, instead of being returned as the plugin's output.
- `gents init --engineer` installs the Engineer's default packs into a fresh
  home: `gents/pack_builder`, `gents/web`, `gents/dynamic_workflows`,
  `gents/charts`, `gents/data_tables` and `gents/script`, resolved by name
  from the home's pack store and then the registry (nothing is bundled).
  `gents/script` runs a short script over the Engineer's own tools (waiting,
  trying logic, bulk changes); approving it wires it with `tool_calls: true`,
  and unapproved it is wired without that until the Engineer's own Tools
  turn it on. Init names them,
  asks per pack, with yes as the default, before granting the permissions
  its plugins request, wires
  plugins into the Engineer's Tools and attaches skills to its Context.
  Without a terminal, `--approve-default-packs` approves; otherwise a pack
  that requests permissions, or whose agents would be granted the
  Engineer's folder, is left uninstalled. `--no-default-packs` skips
  them. A pack that cannot be resolved or approved never fails init: it is
  listed under `default_packs.not_installed` with the command that installs
  it later: `gents config pack starter --approve <pack>`, which installs it
  as init does (run it with the runtime stopped). Without `--approve`,
  `gents config pack starter` lists each starter pack and what it requests.
- The `schema` tool can clean up application collections: `collection empty`
  deletes every document and keeps the definition, and `collection remove`
  deletes an empty collection, each behind a preview that states the loss.
  Both refuse Gents-managed collections. Remove also refuses a collection a
  datastore surface entry, a page data grant, an event source, an installed
  pack or a P2P pairing still names; empty lists those users in its preview. The schema tool grant now carries DefraDB's
  `truncate-collection` node permission. `config pack remove PACKAGE
  --with-collections` also removes the pack's collections that nothing else
  uses; the default still keeps them (#3572).
- A `gents` invocation and the desktop app that first touch one home at the
  same moment no longer fail with `persisting .../principal.json: No such
  file or directory`. Client identity metadata is staged under a name no
  other writer can pick and installed in one rename, so concurrent first-run
  writers cannot consume each other's staging file and no reader observes
  the metadata file missing (#3659).
- Rendered request captures cut the stable request fields (model, tool
  schemas, settings) apart from the message list, and close shared manifest
  groups after four entries at every second content key instead of eight at
  every sixteenth, choosing group boundaries from block content alone rather
  than from manifest node bytes. A session no longer stores its tool schemas
  again while its opening messages change, which previously depended on
  where the rolling hash fired around the Agent DID in the system prompt; a
  call rewrites a short manifest tail whose size no longer grows with the
  calls since its group last closed; and a payload's manifest shape no
  longer varies with its session's document IDs. Existing captures stay
  readable; the first capture after upgrading stores its leading block and
  manifests once more (#3605).
- P2P application-collection pairing returns as an explicit, per-node opt-in. The
  `p2p` tool's `pairings_list`, `pairings_get`, `pairings_preview`, `pairings_apply`
  and `pairings_revoke` replicate application collections with no document policy
  from this node to one enrolled peer; enrollment alone starts no sync. Protocol,
  runtime and credential collections, views and policy-bearing collections are
  refused. A pairing is bound to the enrollment it was applied under: a lease
  renewal keeps it, a revocation or expiry ends it, and a later approval of the
  same peer or a re-created network restores only discovery. It contributes
  only while its author is an enabled Agent holding the P2P mutation grant and
  only its author has written it. `gents p2p pairings applications` lists
  pairings with their status and `gents p2p pairings remove <PEER_ID>` lets the
  node's User delete any of them. `DataPlanePairingDesired` gains
  `enrollment_member_did`, `enrollment_sequence` and `enrollment_network_id` and
  moves to its own `application_pairings` policy resource, where only the
  authoring Agent may update a pairing and Node administration may delete it;
  the Household policy ID changes, so a store needs a fresh init.
- Breaking: the agent-facing `sync_documents` action and
  `Tools.built_ins.p2p_collections` grant are removed; a Tools document that
  still sets the field is rejected, and `gents pack wire` no longer writes it:
  delete it from stored Tools documents before upgrading. Enrollment approval
  now suggests `enrollment_history`. `gents p2p admin collections` and
  `gents p2p admin documents` are removed, `--profile` accepts only
  `discovery`, and `gents p2p templates list` no longer reports `replicate`
  delivery or peer-DID and unscoped scopes. Pairing reconciliation installs
  replicators only; it no longer installs or tears down DefraDB collection
  subscriptions, and `PeerPairingApplied.collections` is no longer written.
- Breaking: P2P no longer hydrates sessions or delivers file images between
  nodes. The `SessionHydrationRequest` collection leaves the schema baseline;
  existing homes keep any stored rows untouched. The operator file-inventory
  request (`DirectFileInventoryRequest`) drops `peer_id`, and a direct read's
  admission carries an empty `peer_id`. The generated `HydrationRequest`
  TypeScript type is now `FileInventoryRequest`.
- Breaking: the dormant peer inventory path is removed. The
  `FileImageHydrationRequest`, `FileImageHydrationReceipt`,
  `FileInventoryImageRequest` and `FileInventoryPage` collections leave the
  schema baseline; existing homes keep any stored rows untouched. A file
  inventory admission's request no longer carries `peer_id`.
- The CLI has seven top-level commands: `accounts`, `automation`, `config`,
  `runtime`, `sessions`, `status` and `utils`, and `gents --help` lists them
  with a description each. The old names stop working; there are no
  aliases, so update scripts that call them.

  | Old | New |
  | --- | --- |
  | `chat MESSAGE` | `gents -p MESSAGE`; interactive `chat` is gone |
  | `chat --session-id`, `--message-file`, `--output json` | `utils debug request submit --session-id`, `--content-file` |
  | `codex-login`, `grok-login`, `claude-login`, `claude-gateway-login` | `accounts login codex`, `grok`, `claude`, `claude-gateway` |
  | `cloud login` | `accounts login cloud` |
  | `codex-auth-probe`, `grok-auth-probe` | `accounts probe codex`, `grok` |
  | `accounts list`, `label`, `disable`, `remove` | unchanged |
  | `session ...` | `sessions ...` |
  | `goal`, `task`, `job`, `mailbox` | `automation goal`, `automation task`, `automation job`, `automation mailbox` |
  | `tools explain` | `config tools explain` |
  | `mcp register`, `mcp probe` | `config mcp register`, `config mcp probe` |
  | `pack ...`, `plugin ...`, `ux ...` | `config pack ...`, `config pack plugin ...`, `config pack ux ...` |
  | `server`, `service`, `provision`, `reset`, `diagnose`, `p2p`, `desktop`, `version` | `runtime server`, `runtime service`, and so on |
  | `query`, `write`, `export`, `document`, `schema` | `utils data query`, and so on |
  | `request`, `response`, `trace`, `background`, `fleet` | `utils debug request`, and so on |
  | `eval`, `optimization` | `utils eval`, `utils optimization` |
  | `codex` | removed; bare `gents` opens the built-in shell |
  | `init`, `prepare-runtime` | hidden, still work |

  `gents server` and `gents service` also still work, hidden: installed service
  definitions run `gents server`, and an updater of another version runs
  `gents service update-check`.
- `gents -p MESSAGE` sends one message to the home's default agent, or to
  `--agent DID`, prints only the reply and exits, as `claude -p` does. It brings
  up the runtime as bare `gents` does, needs no terminal on a home that is set
  up, and denies any approval the turn asks for.
- `gents PROMPT` opens the built-in shell with PROMPT as its first message, as
  `claude "query"` does. A PROMPT that is only a former command's name, such as
  `reset` or `codex`, is refused with the command's new name rather than sent.
- `gents --continue SESSION_ID` picks a session back up with the agent it had:
  in the built-in shell's first tab, or for one more turn with `-p MESSAGE`,
  which waits for a turn still running in that session. The shell takes no
  PROMPT with it; type the next turn once the session opens. When the shell
  closes, `gents` prints the `--continue` command for the session its center
  pane showed.
- `gents --yolo` opens the yolo agent, and `gents --yolo -p MESSAGE` messages it:
  a general-purpose agent with a copy of the default agent's tools, The
  Engineer's on a home `gents` set up. The first use makes it, later uses reuse
  it.
- `gents` with no command sets up a home on first run, brings up its runtime
  through the native service without enabling it at login, and opens the
  built-in shell. Setup seeds The
  Engineer with the desktop's default authority (the `yolo` tool package;
  commands run as you and the tool root is not a sandbox) and asks for a
  provider, then its connection method, from the desktop's catalog. After
  sign-in it lists the provider's models and asks each
  value the desktop offers for the chosen model, showing its default. Without a terminal it prints help and exits 2, as a missing
  subcommand did.
- `gents --agent DID` opens any runnable agent in the shell's first tab, in as
  many terminals side by side as you like, with no restart and no saved agent
  setting.
- First-run setup asks which folder agents should work in.
  It refuses the filesystem root and anything above the person's home, as the desktop
  does, and asks for confirmation before using the whole home.
- The Grok Build interface is removed. The runtime no longer serves the Grok
  socket, `gents runtime server` no longer takes `--grok-shim`,
  `--grok-shim-socket-path` or `--grok-shim-agent-id`. Agents' `config
  discovery scan` no longer reads Grok CLI configuration and refuses a `grok`
  source. Grok as a model provider, including `accounts login grok`, is
  unchanged.
- The Codex interface and the runtime's Codex app-server are removed. Bare
  `gents`, `gents PROMPT`, `gents --agent DID` and `gents --continue SESSION_ID`
  open the built-in shell, which reads and writes the runtime over its signed
  GraphQL endpoint, as the desktop does; `gents` waits for that endpoint and for
  an agent the runtime reports ready. Removed: `gents codex`, `gents config
  client set` and `show`, `gents runtime server --no-codex-shim` and its
  `--codex-shim-bind-addr`, `--codex-shim-port`, `--codex-shim-auth-token-env`,
  `--codex-shim-public-url`, `--codex-shim-agent-did`, `--codex-shim-timeout-secs`
  and `--codex-shim-poll-ms`, `gents shell --codex-remote`, the server's
  `codex_shim` ready output and `/healthz` `checks.codex_shim`. Scripts that pass
  `--no-codex-shim` must drop it. A `client.json` left in a home, naming Codex or
  Grok, is named when `gents` opens and otherwise ignored; delete it to stop the
  notice. Codex as a model provider, including `accounts login codex`, is
  unchanged.
- `get_goal` reads the session's requests once and writes a Goal revision
  only when the charged total or the active-time accrual actually changes.
  Its database work no longer grows with the number of earlier Goal checks
  in the session. Token accounting, including a paused Goal's, is unchanged.
- `gents` remembers the home setup chose. This also moves the desktop's default home.
- Shutting the runtime down stops the background processes it started. A
  process a turn started with `spawn_process` kept running after `gents
  server` exited; teardown now cancels each live execution and terminates its
  process group, or its Job Object on Windows, escalating past an ignored
  `SIGTERM`, while the node is still open so each one settles its own tool
  call. A child that put itself in its own session escapes any process-group
  scheme, and a server that is killed outright still leaves its processes to
  the next start's recovery sweep.
- A node that ran out of disk kept reporting itself ready. Its storage stops
  accepting writes until the process is restarted, and the readiness row health
  is read from is one of the writes it refuses, so the row froze on the last
  healthy snapshot. The runtime now keeps that fault in the process and
  `/healthz` and `/status` report it: unhealthy, with a `storage` check that
  says to free disk space and restart the node with the same history folder.
  Shutdown no longer reports the unwritable store as a teardown failure and is
  bounded as a whole, so the restart can take the home. Nothing is reset and no
  message is resent: a send whose outcome is unknown keeps its identity and is
  re-checked after the restart.
- Each chat chooses its own permissions. An approval mode and the commands it
  remembers were shared by every chat on the same agent and folder; each chat
  now keeps its own, beside an agent and folder default that still governs any
  chat that has not chosen. A selection made before this release is that
  default, so every chat keeps the mode, reviewer and allowed folders it had
  until one picks its own, and the desktop shows which chat a choice applies
  to. Work a chat delegates to another agent opens a chat of its own, so it
  follows the default rather than the chat that started it; raise the default
  if delegated work needs more.
- Stopping the native service waits for the runtime's own shutdown instead of
  about a second, so a stop that succeeds no longer reports `native supervisor
  did not confirm that the Gents job unloaded or became inactive`. Stop node in
  the desktop stops showing that error on macOS (#3652).

## 1.0.0-rc1 - 2026-11-03

- P2P DAG fetches rank providers by measured health, rotate past a provider
  that answers busy instead of waiting on it, cut a fetch's closure below the
  missing frontier so held history is not sent again, and log why a selective
  fetch made no progress (defradb.rs#2531, #2533, #2535, #2537). A node whose
  CAR serving lane is full answers busy; an rc0 peer reads that as an empty
  reply. Storage workers flush deferred reclamation before they idle
  (defradb.rs#2542). `/metrics` adds the admission saturation lane, busy
  rotations, provider demotions and cooldown skips, busy CAR answers, and each
  peer's busy rate.
- A session that a manual or automated Task delivery creates records the Task
  from its fire receipt, so the session summary still names the Task after a
  follow-up and task history includes the manual opening request. Existing
  sessions keep their provenance; a mismatched or ambiguous receipt names no
  Task.
- Recover stalled conversation and file synchronization without resetting saved
  history, including reconnects and duplicate enrollment route records.
- Improve mobile keyboard layout, touch targets, composer history, question
  focus, and mailbox navigation; preserve a session's selected folder when branching.
- `/metrics` renders the remaining P2P sync diagnostics (request dispatch lanes
  and saturation, pending-DAG registration and exhaustion, per-peer fetch health
  and liveness, CAR serving, head hints, inbound budgets, retry markers), the
  node's P2P identity, process memory (`process_resident_memory_bytes`, macOS
  `gents_process_phys_footprint_bytes`, Linux anon/file/shmem RSS), uptime, and
  the store directory size. `gents serve --metrics-addr ADDR:PORT` serves the
  exposition alone on a dedicated listener that Prometheus can scrape without
  runtime operator authorization: loopback serves it unauthenticated, a
  specific interface requires `--metrics-auth-token-env`, and wildcard
  addresses are refused. The runtime API's `/metrics` still requires the
  operator.

- Remove `gents chain` and the built-in Ethereum surface (`EthTool`,
  `ChainKeyBinding`, `EthSubmission`, `PackConfig.eth_tools`,
  `PackConfig.chain_key_bindings`, and `Tools.integrations.eth_tool_ids`).
  Existing homes keep their stored collections; no data is deleted. The
  extraction is tracked in [gents-ai/packs#50](https://github.com/gents-ai/packs/issues/50).

- Claude platform backends. Seven provider kinds (`ClaudeBedrock`,
  `ClaudeVertex`, `ClaudeFoundry`, `ClaudeAnthropicAws`, `ClaudeMantle`,
  `ClaudeGoogleCloud`, `ClaudeGateway`) join the Messages wire, with a typed
  `claude_platform` settings object on the backend (`region`, `project`,
  `location`, `workspace_id`, `resource`, and Foundry's `bearer_token`) from
  which each platform's default base URL derives. `ClaudeGateway`,
  `ClaudeFoundry`, `ClaudeAnthropicAws` and `ClaudeMantle` send with a static
  key or token (`api_key` or `environment` auth), the body, betas, model ids
  and headers Claude Code sends on that platform. `ClaudeBedrock` sends the
  Bedrock runtime request (the model in the path, the rewritten body, the
  region-prefix and inference-profile model id, the event-stream answer) with a
  bearer token or AWS credentials, and `ClaudeMantle` and `ClaudeAnthropicAws`
  also sign with AWS credentials. `ClaudeVertex` sends the `streamRawPredict`
  request (the model in the path, the rewritten body, the key file's quota
  project) and `ClaudeGoogleCloud` the Messages request under its workspace,
  both with access tokens minted from `google_credentials`. Backend auth gains
  `aws_credentials` (static keys, signed with AWS Signature Version 4) and
  `google_credentials` (a service account key or an authorized user file),
  stored secrets an agent can keep but never set. AWS profiles, SSO and
  instance credentials, and other Google credential types, are not read.
- `gents claude-gateway-login <url>` signs in to a Claude Code cloud gateway
  with its device authorization flow (the gateway's advertised same-origin
  endpoints, else `/oauth/device_authorization` and `/oauth/token`) and stores
  the account as a node OAuth credential of provider `claude-gateway`. A
  `ClaudeGateway` backend with `node_oauth` auth sends that account's JWT,
  refreshed with the gateway's refresh token five minutes before it expires,
  and marks its attribution from the JWT it sends; the static-token gateway
  backend is unchanged. Gateway certificate pinning and sign-out revocation
  are not done.
- `gents config backend pool <backend-id>` and the desktop backend editor
  switch a Claude subscription backend between one account and an account pool,
  and set whether the pool may use paid extra usage. Both call one operator
  write that replaces only the backend's `auth`; an agent still cannot add a
  pool or change its overage choice. Editing another field of a pool backend in
  the desktop no longer turns it back into a single-account backend.

## 1.0.0-rc0 - 2026-10-29

- A job plugin may declare `host_imports: ["run_script"]`. The host then
  links `gents::run_script` and `gents::read_result` into its artifact and,
  when the plugin asks, evaluates the call's own `script` in the embedded
  JavaScript engine and hands the answer back. No script text crosses the
  boundary, the import is linked only for a plugin that declares it, and a
  call without a script answers `no_script`. The `workflow` tool of
  `gents/dynamic_workflows` is now an ordinary Rust plugin over this import:
  it pins the script's digest, applies the default budget and words the
  failures itself. `script_runtime` is gone from plugin manifests (no release
  shipped it) and the host no longer runs a plugin's script for it.
- A dynamic call's step-0 pin must name its script: `script_id` is the
  sha256 of the exact `script` on the call and `source_digest` is `sha256:`
  plus that, or the step is refused `plugin_job_pin_mismatch`. The rule
  covers every job plugin whose call carries a `script`. `gents job promote`
  hashes the recorded script byte for byte (it used to trim it), so the
  pack's pin, the host's guard and promotion agree.
- Agents may interrupt sessions they started and same-node sessions opened by a Task trigger.
- `agent_message` receipts report `delivery` as `request`, `queue` or `steer`.
  An agent steer enters only the turn it was sent to; if that turn ends first,
  the message runs as a later turn in queue order.
- Stopping a background process that has not started yet cancels it before
  dispatch. The editor client can stop native background processes too.

- `gents job promote <address|tool_call_id> --name <snake_case>` installs a
  finished dynamic workflow run as a tool wired to its agent, so later calls
  run the script as an `installed` job. The generated pack lives at
  `<home>/packs/promoted/<name>`. It needs javy 8.1.1 to build the plugin
  artifact.
- The desktop run view has a Promote action on finished dynamic runs, and a
  Workflows section under the node's Automation group lists the installed
  workflow plugins and the dynamic scripts that ran, with run counts and the
  tool names they became. A script that is already promoted offers no
  second promotion. Only a completed run is promotable: a run that is still
  live or ended failed, cancelled or timed out is refused with
  `promote_not_completed` and a script with no completed run is not listed.
- `JobChildRow.target` is reported by `gents job show --output json` and
  carried in the desktop bindings.
- The graph system is removed: `gents graph`, graph packs (`kind: graph`,
  `graphs`, `graph_intents`, `graph_capabilities`, `compiler_version`), the
  native graph tools and the `enable_graph_tools` grant, the MCP graph reads
  (`--mcp-graph-tools`), the Grok graph-run pager and the graph fences in
  goals, triggers, callbacks and lifecycle. Workflows are job plugins. The
  `GraphDefinition`, `GraphRevision` and `GraphRun` collections are no longer
  registered; an existing home keeps its orphaned rows and nothing reads them.
  `MailboxItem.graph_run_id` stays in the schema, unwritten, so an existing
  home's MailboxItem lineage still matches; the `graph` mailbox source kind
  and session provenance `graph_run_id` are gone.
- `gents init --workflows` is removed and `gents init` no longer suggests
  installing `gents/rhai_workflows`: a workflow is an ordinary job plugin a
  content pack ships (`gents pack install <pack> --grant-authority`, then
  `gents pack wire <ns>/<plugin> --agent <agent> --targets-from <pack>`), and
  `gents pack new <name> --template workflow` scaffolds one.
- The Rhai-era job host surfaces are removed: plugin manifests no longer take
  `asset_mounts` or `catalog`, job policies no longer take `project_roots`,
  and the step input no longer carries `path`, `verified_script` or `mounts`.
  A job's origin is decided by its call: a call that carries a `script` is
  `dynamic` and the job policy gates it; any other call runs the plugin
  artifact and is `installed`. Job next-call hints name `gents job` verbs.
  Upgrade: a Tools document that still sets `job.policy.project_roots`
  loads in this release with the key ignored and dropped on the next write;
  remove it before the next release. `policy.trusted_packs` no longer
  affects a job's origin or admission; it remains the wiring default. The
  `next` hints a model sees in job receipts and refusals name `gents job`
  verbs (`gents job show`), not the plugin's own subcommands.

## 0.21.0 - 2026-10-23

- The desktop reads a session's transcript by message number, and one scroll
  owner draws it as a virtual list, so long sessions open and scroll without
  loading every row.
- Received task bodies show with explicit routing details instead of routing
  headers in the chat text.
- Cold Goal observations stay on the authorized replica.
- The rollback clock uses real time outside the modeled rollback interval.
- A fresh node stores far less per request. Reasoning-only stream growth,
  including Claude thinking audits and auxiliary sinks, flushes an
  `AgentOutputSegment` every five batch intervals instead of every one (about
  60% fewer segment documents on a live workload). Capture v4 lays out
  per-call fields (`context_accounting`, `effective_message_count`,
  `max_tokens` and its variants) after the growing lists and chunks strings of
  2 KB or more on their own, so a later turn no longer re-stores the front
  block or re-cuts history: turn-5 capture growth falls from 2.2-2.4x turn 1
  to 1.1-1.2x. A storage budget e2e test enforces these per-request bounds.
- Tool output appends, delivery, delivery replay and background completion
  notifications read segments by `request_doc_id` and `source` instead of
  scanning every segment on the node (20 s to 0.2 s on a 157k-segment store);
  session hydration stays on the `session_id` index, and the `/metrics`
  scrape reads finished inference calls through a new `(call_kind, ended_at)`
  index bounded to the scrape window.
- A Claude `stop_reason: refusal` ends the turn after one attempt with "the
  model declined to respond", including after partial output, instead of
  resampling until "completion produced no visible output: transport retry
  budget exhausted".
- DefraDB is pinned to main `42c13e35e`, which gives an embedded node's
  database the on-demand network edge so P2P pushes no longer panic on a
  pool worker.
- Rendered request captures (capture v4) store shared, content-defined
  manifest trees, so unchanged history is not stored again with each request;
  context reduction snapshots reference those pinned blocks, unsigned
  reasoning deltas coalesce into one transcript block, and closing references
  are interned once per message. Server and desktop must both run 0.21.0.
  Existing history is not rewritten.
- DefraDB is pinned to its Iroh-integrated main, which also fixes history
  pruning deleting blocks that retained documents still reference.
- A request's concurrent background admissions (spawns, background starts,
  foreground handoffs and plugin adoptions) now reserve capacity through one
  shared write, so they can no longer exceed the per-request ceiling of 8.
  A plugin job adoption refused at that ceiling now fails with
  `background_tool_budget_exceeded` (`serviceUnavailable`) instead of
  `plugin_job_policy_denied`.
- Spawn receipts report one `effective_timeout_secs`; `lifetime_secs` is
  removed.
- A budget-limited Goal whose claimed continuation has invalid evidence
  abandons its wrap-up and stays `budget_limited` instead of pausing.
- `agent_stop` and `agent_resume` stop and resume another session; a stopped
  session drains its queued requests, pauses its Goal and cancels its plugin
  jobs and background processes, and resume waits until they have settled.
- `Node.max_request_hop` no longer defaults to 8; when it is absent the
  causal-hop cap is disabled.
- `gents config export` writes `$` as `$$` in every `pack_config.json`
  string, so `gents config apply` reads the exported text back unchanged.
  Text containing `${VAR}` or `$$`, such as a hook's shell script, previously
  came back substituted after a round trip. Sidecar prompt files stay verbatim.
- `gents service install` takes `--http-addr`, `--http-port`,
  `--p2p-bind-addr`, `--p2p-port`, `--p2p-relay-mode` and `--p2p-discovery`
  (plus `--reset-network`), so a node running as the native service can listen
  on its tailnet address. They persist into `<home>/network.json`, which
  `gents server` reads for each of those flags it is not given; the launchd
  and systemd definitions still run only `gents server --home <home>`, so the
  settings survive reinstalls and desktop-managed updates and apply at the
  next start. The persisted HTTP address must be loopback or one interface,
  never `0.0.0.0`/`::`. `gents service status` adds the configured network.
- The Engineer's `p2p` tool adds `enrollment request`: with mutation
  authority and a peer's `/status` enrollment token, a node signs and delivers
  its own enrollment request, so the peer approves it with `enrollment approve`
  and pairs with `pairings apply` without the desktop app.
- Wiring a pack plugin (`gents pack wire`, `pack install --wire`, the
  desktop's Enable for agent) into an agent whose Tools enable the `p2p` tool
  adds the collections the plugin uses from its pack's own SDL to
  `built_ins.p2p_collections`, so the agent can pair them; unwiring leaves
  the grant. The p2p tool's grant error says that a new grant applies from
  the agent's next request.
- `enrollment_offer` takes `valid_for_secs` (1 to 3600, default 300), so an
  approver relaying offers by hand can give the joiner time to request; the
  request carries the offer's expiry. A joining node accepts offers valid up
  to an hour (it refused anything over 10 minutes), so joiners need this
  version. The `/status` offer stays at 5 minutes.
- The `p2p` tool adds `enrollment_deny`, which signs a refusal of a pending
  request. Its help says that enrollment is one-way, so pairing both ways
  needs each node enrolled in the other's network, and that an offer token is
  single use. The "no current authorized enrollment" error says the same, and
  approving a request whose offer another node also used now says to mint one
  offer per joining node.
- Under the `workspace_write` policy, `bash_unrestricted` says that `ps` and
  `kill` cannot see or signal processes the command did not start, that their
  `Operation not permitted` comes from the sandbox, and that programs opening
  a network monitor, such as a P2P `gents server`, fail to start there.
- `config` write and preview receipts report a text field longer than 2,048
  bytes as its `chars` and `sha256` instead of echoing it: a 16 KB
  `system_prompt` update returned 23 KB (the old and new prompts) and now
  returns under 1 KB, and the `sha256` checks the install against its file.
- The `p2p` tool's schema is a closed `action` enum (`status`,
  `network_list`, `pairings_apply`, `enrollment_offer`, `enrollment_request`,
  `enrollment_approve`, ...) with typed `peer_id`, `peer_did`, `collections`,
  `request_id`, `offer_token`, `doc_ids` and `details` fields, each described,
  and `topic` for help; its description lists each action's fields and the
  four-call joining sequence. Replies, `next_call` hints and errors use the
  same form. The previous `argv`/`options` form is still accepted.
- The `p2p` tool adds `enrollment offer`, which returns this node's signed
  offer token (valid 5 minutes), peer ID and DID for a joining node's
  `enrollment request`, so an Engineer no longer reads `/status` through bash;
  it needs mutation authority. `enrollment history` lists up to 50 current pending,
  approved, denied and revoked requests with decision times and signers. The
  enrollment help says approval admits the peer for the authorization lease.
- `gents init --engineer` turns on the `p2p` tool with mutations, so an
  Engineer can request and approve enrollments and manage its pairings
  without editing its Tools. Application collection grants
  (`p2p_collections`) stay empty until an operator adds them.
- `gents pack wire` (with `--targets-from` and `--remove`), `gents pack install
  --wire <agent>` and the desktop's Enable for agent action add a job plugin
  to an agent's Tools with a reviewed job block, without turning on direct
  `agent_new`; `pack install --expect-digest sha256:<hex>` refuses a pack whose
  content differs; `gents diagnose` reports `plugin_jobs` checks; `gents init`
  names the workflows install, and `gents init --workflows` performs it.
- The desktop shows a plugin job's progress on its tool row (state, phases,
  agents and budget, the outcome or pause reason with the next step), with
  Stop and Pause buttons and an Answer button that prefills the composer; the
  agent card labels job rows as workflows.
- The Grok pager's Workflows tab lists the workflows of every installed plugin
  that declares a catalog, instead of an error.
- The Grok pager shows each plugin job as a workflow run with its phases,
  agents and budget, tags the job's subagent cards with that run, and handles
  `/workflow stop`, `/workflow pause` and `/workflow runs` in the session.
- `gents job list|show|watch|stop|pause` read and control plugin jobs.
  `watch --until-terminal` waits for a job by its address
  (`session_id:tool_call_id`) and prints one answer-first line with the next
  call; `stop` and `pause` act only on a home whose server is not running.
- A session started by another session's tool call now records its opening
  request in its provenance when it is created, so Codex threads, Grok cards
  and the desktop show the request that opened it even when a later message
  from the same cause lands in the same second. Sessions created earlier keep
  the previous order by creation time and document id. Nodes that share
  sessions must upgrade together: older versions cannot read sessions created
  by this version, because their session provenance rejects unknown fields.
- A documents pack can now depend on another documents pack: `gents pack install`
  and the self-config install put the dependency in first (its schemas, plugins
  and documents, recorded as installed for its dependent) and release it with its
  last dependent; installing it yourself keeps it. Asset, plugin and nested
  dependencies are refused with the command that installs them directly. The
  scenario manifest key `graph_dependency_environment` is now
  `dependency_environment`; the old key is still accepted.
- A workflow job resume that names no job row now fails with
  `plugin_job_resume_unknown`, and one that names a row a later resume already
  continued fails with `plugin_job_resume_not_head` and names the newest row's
  address as the next call, instead of `plugin_job_policy_denied`. Refusals the
  job policy makes keep `plugin_job_policy_denied`.
- A workflow engine's `jobs[]` input lists the session's runs oldest first and
  carries each row's `adopted_at` and the `resume_of` row it continued, so
  resuming a run by its handle reaches its newest row.
- The plugin job recovery sweep no longer fails a just resumed workflow run as
  `plugin_job_stalled` before its first step runs; a run at rest with nothing
  live re-drives that step, and only a run that stalled after a step is ended.
- A plugin job's spawns, its `job.agent_targets` and its
  `policy.dynamic_targets` now name AgentTargets by their `target_id`, as the
  protocol and `gents pack wire --targets-from` already did; a workflow whose
  targets have a `target_id` different from their `agent_did` (such as
  code_review's) was refused `plugin_job_policy_denied` before any child
  started.
- The plugin job recovery sweep no longer fails a healthy workflow run as
  `plugin_job_stalled` while one of its steps is in flight; it decides a kill
  on facts re-read while no step of the run can start.
- A workflow child spawned with a relative `cwd` now starts in that folder
  under the run's working folder, the path its admission checked, instead of
  failing `request admission denied: resolve invocation cwd`.
- `gents pack scenario run` reads timelines and projections as the served
  home, so `expect.projections` no longer fail with `timeline query omitted
  required AgentRequest row array` on a node whose access control denies
  anonymous reads. `gents trace` now says when a read returned no data because
  the node probably denied it.
- `gents serve` no longer refuses to start when one agent's tools cannot be
  built, for example when its Tools names a plugin that is not installed. That
  agent reports unavailable with `tool_surface_unavailable` and its requests
  fail with that reason, while the other agents start; startup still refuses
  when every agent has an invalid tool surface (#2767).
- `gents pack install` and the self-config install refuse a documents pack
  whose Tools, or a documents dependency's Tools, name a plugin that neither
  the pack nor its dependencies ship and the node has not installed. The error
  names the plugin and the Tools document and says to install the pack that
  ships it or declare it as a dependency. Remote `--graphql` installs refuse
  plugin references and plugin-bearing packs because they cannot verify or
  publish files on the node; install these on the node with `--home` (#2767).
- Pack and plugin removal refuse to release plugins still selected by surviving
  agents. Removing an agent with its pack remains supported. Diagnose and the
  desktop show a safe tool-availability reason with a recovery step (#2767).

## 0.21.0-rc0 - 2026-10-17

- `agent_list` now returns startup targets only. `agent_session_list` discovers
  messageable sessions, including trigger-started work, with filters and paging
  while preserving message and interrupt authority (#2038).

- A request's first turn no longer resolves canonical replay evidence twice.
  The admission estimate's resolution is served to the immediately following
  dispatch and taken once, and every later assembly re-reads the store exactly
  as before. Within one resolution pass, the selected turns' capture rows and
  manifest-block field-commit witnesses are read in batched statements across
  the whole pass instead of one statement set per turn, cutting the per-turn
  fixed store cost of reasoning replay; a capture whose pinned blocks fail
  verification still degrades only its own turn (#2385).
- Narrowing the operator tool root no longer strands an existing behavior: a
  stored `Tools.host.root` grant that still contains the narrowed root now
  clamps to it at the selection/ceiling meet instead of failing startup, so a
  desktop "Change access" narrowing takes effect instead of crash-looping the
  service (#2410). The containing-grant tolerance applies only to a document's
  existing root being re-admitted; a write that sets a wider root stays
  strictly admitted, so a behavior cannot pre-position a grant that activates
  when the operator later widens authority. `gents init` stops copying the
  operator root into the default Tools document only while no WorkspaceRoot
  policy is configured (init.json stays the single record the server ceiling
  inherits); under an explicit policy init pins the resolved operator root,
  because the per-request execution guard refuses rootless host tools there.
  The desktop environment view now projects the meet-resolved effective root
  instead of the raw stored grant, service mode mirrors the startup
  root-admission diagnostic to the stderr sink runtime-errors.log captures —
  naming both roots — and a grant disjoint from the operator root still
  refuses.
- Breaking: installations are Nodes and their configured behaviors are Agents.
  Collections, document fields, CLI commands and flags, and desktop preferences
  use the new names (`gents config agent`, `--node-name`, `node_did`, `agent_did`).
  Persona requests are removed; Agent changes use authenticated configuration
  writes. Start with fresh stores and upgrade the desktop and all paired runtimes
  together; existing stores are not converted.
- A request refused before it is claimed — a skill outside its context
  allowlist, an invalid admission binding, an unavailable workspace — now
  projects its failed turn into the session inside the same refusal
  transaction (#2431). The session observation names the refused request, so
  the desktop keeps the submitted text, the refusal reason and Retry after it
  stops tracking the request, and a first message refused at admission mints
  its session instead of vanishing from the sidebar. The projection is
  best-effort: a session row or scoped request fact the runtime cannot decode
  leaves the session untouched and warns instead of rolling the refusal back
  to pending, and a version-skewed refused row that does not decode keeps its
  refusal and warns that its session projection was skipped.
- The desktop watches plugin approval queue changes in Rust and announces them
  to the access prompt (#2395), removing its one-second bridge poll. A separate
  native heartbeat keeps the listener fresh when the webview is hidden or
  suspended.
- Installing or removing a plugin an Agent's Tools document names now
  re-admits an Agent that was demoted for failing to build on the missing
  tool (#2338). The resolved plugin identity (version and digest) joins the
  runtime configuration fingerprint and the slot comparison. A plugins pack
  install, `gents plugin install` and their removes now write or delete a
  `PackInstallation` record marked by the new `plugin_store` field after
  the plugin store changes, which wakes the reconciler. Each plugin call
  re-reads its installed record, so a removed or replaced plugin fails
  closed on its next call even when its artifact is cached, and a changed
  grant or declaration is admitted again. Installed-pack listings and
  `gents pack outdated`/`update` skip such records, and `gents pack remove`
  refers them to `gents plugin remove`. An uninitialized home records
  nothing. The demotion log names installing a missing plugin as the fix.
  The `PackInstallation` schema changed: existing homes must be
  re-initialized.
- A scenario pack whose expected trigger's event source has no
  correlation_field is now refused at load — by `gents pack check` and by
  `gents pack scenario run`/`seed` — naming the trigger and event source
  (#2339). A run awaits its stages by the seeded job id, which only a
  correlation_field puts on the fired request, so such a pack previously
  ran until its await timeout expired.
- `gents config apply` and `gents server --apply-root` no longer refuse
  configurations the runtime serves: the pre-flight's `{{ doc.* }}`
  template-field check is now the publication owner's rule, so a
  per-document `emit_outcome` delivery of `CallbackResult` or
  `WorkspaceReceipt` accepts the `handoff_id`, `reply_session_id` and
  `attempt` fields the trigger engine injects, and `goal_objective_template`
  and `session_id_template` are judged by the same rule as the prompt
  (#2341). Refusals now read the publication owner's message.
- Per-document callback bindings no longer drop documents written before the
  callback engine starts (#2343). Like event triggers, each binding now
  checkpoints a receiving-node arrival cursor, seeded when its configuration
  is applied. Any arrival after registration is delivered once, including
  documents written while the node was down. A per-document invocation's
  idempotency key is now its binding, source collection and document (no
  source version), so an edit after admission is never admitted again.
  `EventSourceCursor` now names its typed `consumer` in place of
  `trigger_id`. Existing homes must be re-initialized.
- A saved message's `requestId` is the request's logical id, not its
  document id (#2342). The session snapshot joins the request row the
  message's `request_doc_id` names, so a pending turn and the message it
  publishes carry the same id; a message whose request row is not observed
  reports none. The desktop transcript collapses the app's own copy, the
  bridge's pending turn and the saved message into one row under the request
  they share, where the saved message was a row of its own. Only the
  request's prompt row joins that collapse: a user row it authors beside the
  prompt — the workspace instructions it carries — reports `ownsTurn: false`
  and stays a row of its own, the same ownership the bridge's pending turn
  already reconciles by.
- A runtime that cannot start because a behavior is unavailable now logs each
  blocking behavior's diagnostic; a `--tool-root` that does not admit the
  live `Tools.host.root` names both roots (#2296).
- Agent-scoped OAuth backends (Claude, ChatGPT, Grok) heal an expired access
  token on their own: the scheduled prober resolves its bearer through the
  credential owner, refreshing and persisting when stale, so an idle runtime no
  longer demotes a signed-in backend to unhealthy until restart (#2289).
- One tool-result image Claude would reject no longer fails the whole
  request. The Claude Messages body reads each image's size from its PNG,
  GIF, WebP or JPEG header and puts a note naming the reason in place of an
  image over 8000 px on a side, or one Claude's count limits leave out:
  the newest 20 images are kept, older ones only while every kept image is
  within 2000 px on a side, and at most 100 in all. A plugin
  result with image parts now replays on later turns as its bounded text
  parts plus a note per image, not as raw JSON with the image's base64.
- Capture storage stops re-signing the whole conversation (#2333). New
  `RenderedRequest` captures split the rendered provider body and the assembly
  trace into content-defined byte blocks stored once in a new
  `RenderedRequestBlock` collection, and the capture row carries a manifest of
  pinned references to them. Each provider call writes only the blocks its new
  content needs, so capture storage grows linearly with the conversation instead
  of repeating it on every turn; reads reassemble the body and verify each block
  against the field commit the manifest pinned. Captures already stored in the
  earlier formats keep decoding unchanged.
- `gents pack scenario run` can run a pack whose agent calls plugins from a
  dependency: `--with-pack` packs are stored after the run's `gents init`
  (which empties the home), dependencies install into the run's home before
  its node starts and applies the scenario pack (plugins install only on the
  node's own host, and the scenario's documents may name the dependency's),
  and `--grant-authority` reaches those installs.
- Removing an enrolled agent stays removed. Removal records the ended
  authorization generation locally, so the enrollment reconciler stops
  reinstalling and redialling the server every tick until the authorization
  lease expires or the network owner revokes; re-enrolling needs a fresh
  offer from the server's `/status`. The reconciler's own teardown of a peer
  whose route receipt is briefly unobserved does not retire it. The
  enrollment list also derives "approved" from the durable projection the
  reconciler uses, so a locally removed or revoked request stops listing as
  approved before its own expiry (#2295).

- Plugins reach the network through the host (#2300). A plugin whose granted
  manifold carries an `OutboundHttp` allow-list answers a call with
  `http_calls` request batches; the host performs the admitted ones and
  resumes it with `http_results`, for model tools and graph stages alike.
  Entries are hosts, `*.domain`, or IP literals, with optional `http://` and
  `:port`. Hostname entries reach public addresses only, checked on the
  addresses each connection resolves. The host follows no redirect; a 3xx
  goes back to the plugin, whose next request is admitted afresh. Only a
  literal IP entry grants an internal address. Requests carry no host proxy,
  cookies or credentials. Rounds, requests, body bytes and per-request time
  are capped. The guest never runs with `net`, and a pack
  declaring `OutboundFull` or a malformed entry is refused. Granting still
  goes through `--grant-authority`.

- Rig's completion-model and client traits, usage and error types no longer
  leak into the daemon, one-shot, title, compaction or backend admission code:
  those owners use native `ProviderModel`/`ProviderClient` handles and admission
  errors and usage, and a structure test keeps Rig paths behind their owners
  (#438). No behavior change.
- The owned loop's output stream is native: `LoopStreamItem` carries native
  text, reasoning, tool-call, tool-result and final items, and stream failures
  are `LoopStreamError` with a `LoopFailureCause`, so error classification,
  retry and stream processing no longer name Rig (#438). Failure messages are
  unchanged.
- iOS builds again: the DB Explorer window keeps its desktop-only title, size and
  focus calls off mobile targets, and CI checks the iOS simulator build on main.
- An older transcript page that lands while the reader scrolls is put back by a
  write only once the view has rested a full second (#2389). WebKitGTK starts a
  wheel's scroll late and stalls it between frames under load, so the previous
  150 ms stillness gate fired mid-flight, and WebKit, which stops its own
  scrolling at any write, cut the wheel short by up to a page. The rest bound is
  now the one the follow hook's attribution already uses, a late-starting key
  scroll holds the gate too, and a write WebKit drops leaves the rows hidden and
  is retried at the next rest rather than throwing the reader a page up. At
  rest the chained page fetch waits for a further upward move.

- Pack scenarios can allow folders for plugins (#2303). `experiment.json`
  takes `allowed_folders: [{"path", "access"}]`. Each path is relative to
  `init.tool_root`, stays inside it, and is created when missing. The folders
  are written to the run's home the way `gents plugin dirs add` writes them,
  before the server starts. A graph stage, which binds with no working folder,
  can then write where the scenario allows `read_write`, such as a data_tables
  export or a charts `chart-save` node.
- One plugin can read and write (#2301). `bind_dir.access` is now the most a
  plugin may use, and `bind_dir.write_fields` names the inputs that make a call
  write. A call that sets none of them asks only for `read`: it binds under a
  read-only or working folder and runs read-only even where writing is allowed.
  A writing call under a read-only folder is refused with the
  `gents plugin dirs add ... --access read_write` command, or the advice to call
  again without the write field. Packs no longer need a second `*_write`
  plugin.
- Plugin tools can return images (#2302). A result shaped
  `{"response", "parts": [{"type": "image", "data", "mimeType"}]}` reaches a
  Claude model as one text part plus whole image parts. Before this change, an
  image past the 50 KiB tool-result text bound was cut into broken text. OpenAI,
  Responses, Codex and xAI backends, which refuse images in tool results, get a
  note in place of each image. Before, the whole request failed. The shape is
  now part of the documented plugin ABI.
- Grok subscription backends advertise client version 1.0.46, above the
  proxy's floor (#2274). A 426 version gate now fails fast instead of burning
  the retry ladder, and `grok-auth-probe` and model discovery name the version
  gents sent and the `GENTS_XAI_GROK_CLIENT_VERSION` override.

- Fleet snapshots resolve every session starter, across all deployments, with
  one batched request read instead of two per started session, so the cost of
  a client snapshot no longer grows with the number of started sessions
  (#2291).

### Breaking

- Graph compilation refuses a requested `limits.max_total_invocations` outside
  `1..=1024` (`platform_limit_exceeded` at `/limits/max_total_invocations`).
  Pack build, check and install recompile shipped graphs, so a pack that asks
  for more, or for zero, stops installing.
- Graph compilation refuses `latest_only` concurrency on every graph edge
  (`invalid_edge_concurrency`), grouped or not: on a per-document edge it
  supersedes the trigger's in-flight requests and would cancel fan-out
  items, and on a grouped edge it never applies.
- Self-configuration selection changes and clones are now bounded by the
  operator-grant guard, as Tools writes are.

### Added

- `gents graph run --graph-id ID --digest sha256:…` runs an active graph by id,
  pinned to its revision; `graph run` and `graph watch` accept
  `--output ndjson` (one compact JSON object per line). The `run_graph` tool's
  `graph_id` runs select and prepare their entry like package runs.

### Fixed

- An interactive run's composed plugin children no longer fail up front when
  their call names a path outside the working and allowed folders; they file
  the operator's approval question and resume like a directly issued call,
  bounded by the parent request's deadline and the listening guard (#2453).
  Headless (graph or background) composed children are still denied without
  asking.
- Self-configuration no longer refuses edits of Tools that already carry
  `self_config.enable_pack_install`; a write may still raise the grant only
  when the invoking agent holds it.
### Added

- `gents server --enable-mcp --mcp-graph-tools` exposes the read-only
  `list_graphs`, `get_graph_run` and `get_graph_result` at `/mcp`. Each call
  must forward a caller-signed DefraDB bearer, whose DID selects whose graphs
  are listed and observed. The graph collections carry no per-caller policy,
  so this restricts no access, and the flag cannot be combined with
  `--mcp-query-collection`.

### Fixed

- A plugin bind path swapped to a FIFO between the scope check and the bind
  is now refused as not a file or folder instead of hanging the call on a
  read-open that only a writer would end (#2383). The bind's pin, the pinned
  folder and the name opened inside it all use nonblocking opens now, and the
  pin refuses any handle that is not the kind the scope resolved, so the swap
  race the pin already caught for symlinks fails closed promptly for FIFOs
  and kind swaps too.
- Codex background-terminal clean and process kill now stop running background
  tool calls.

## 0.20.0 - 2026-10-05

- Trimmed tool results are recoverable: `sessions` gains an `output`
  action that pages a tool call's full stored output by call_id, 16000 bytes
  at a time with a hash guard, including bytes cut from the model's 50 KiB
  view. The stub that replaces an earlier request's tool result now names
  that exact call. The `sessions` tool is on unless a Tools document sets
  `enable_session_history_tool` to false (#722).

- Desktop shell (macOS): a two-finger swipe goes back or forward. AppKit
  recognises the gesture, an arrow handle travels in from the pane's edge
  and fills as it nears the commit distance, and content that can still
  scroll sideways keeps the swipe until it reaches its edge.
- Desktop shell: Back and Forward in the window bar replace the session
  screen's back link, with a real forward cursor. Cmd+[ / Cmd+] on macOS,
  Alt+Left / Alt+Right on Windows and Linux, and mouse side buttons on all
  three.
- Desktop shell: a window bar across the top carries each screen's title,
  marks and actions; the side panel becomes a dock of tabbed surfaces
  (trace, workers) beside the pane, resized by a divider that
  settles with a spring and collapses to a tab; in a half-screen window the
  dock is a sheet, and on a phone a bottom sheet. The rail keeps its mark
  and settings at the foot.

- Desktop lists span nodes: the sessions list and the mailbox cover every
  node the client can see, with a node axis to narrow them, and each row
  wears the node and behavior it belongs to; the navigation panel shows the
  working node and recent sessions; the mailbox is grouped by urgency,
  searchable, and dismissable in bulk with a selection bar; a failed action
  is reported once where it happened, and the banner keeps only the
  client's own state.

- Desktop transcript: consecutive tool calls form one activity group that
  is placed once and only grows at its end; live text is revealed at a
  steady pace and held until its message arrives; a step opens only from
  its caret, shows its outcome on the row, and an edit its +/− tally;
  withheld reasoning is one line, not `[encrypted reasoning]`; a session
  shows one loading line until it is here; an armed mailbox reply is
  visible above the composer and can be put down.

- Desktop: opening a session from a mailbox item keeps the reply it armed;
  the route no longer re-selects a session the shell already holds. The
  design kit is pinned to gents-design `c211d60`.

- Plugins can declare bounded resource limits and read a directory explicitly
  bound for one call. Increased installed resource limits require
  `--grant-authority`; unchanged or reduced approved limits survive reinstall.
  Calls enforce host ceilings and refresh admission when declarations change.

### Breaking

- A pack never selects the agent's default behavior. Loading a pack whose
  `agent_principal` sets `default_behavior_id` (`gents pack install`, `pack
  check`, `pack scenario`, eval runs) fails and names it; packs ship
  `"agent_principal": {}`. The user picks the default ("Make default" in the
  desktop Behaviors panel, or their own `gents config apply` root), and eval
  and scenario harnesses select the behavior under test.
- The official packs (`code_review`, `mailbox`, `pipeline`, `security_scan`,
  `lsp_rust`, `grok_tui_port`, `repo_maintenance`, `defending_code`,
  `eval_author`, `prompt_proposer`, `web_deep_research`, `graph_pipeline`,
  `background_continuation`) no longer ship in the binary. They are published
  from gents-ai/packs to the registry; `gents pack install gents/<name>`
  (or the desktop Packs panel) fetches one into the home's store, and a bare
  name resolves from the store first, then the registry. `gents pack list`
  lists the home's store, so a fresh home lists nothing. The `make maintain`,
  `defend`, `grok-port` and `defend-page` targets moved to gents-ai/packs.
- Schema administration moves from `config schema` to the independent `schema`
  tool, explicitly granted by `Tools.built_ins.enable_schema_tool`. It exposes
  application collection creation and patches, version inspection/activation,
  inline WASM migrations, views, and materialization through DefraDB. Mutations
  require a preview digest; configuration and document permissions stay separate.
  The Engineer receives the schema grant on initialization.

- Every persistent store is encrypted at rest (DefraDB's AES-256-GCM value
  encryption): a gents home's data directory and the desktop client's store.
  `gents init` (including `--identity-only` and `gents provision`) creates a
  per-store key and records its custody in `init.json`; the desktop records
  its client store's key in `store-encryption.json`. On macOS the key is a
  login-keychain item; elsewhere it is an owner-only `keys/store.aes256` file.
  Existing plaintext stores upgrade in place, preserving identity, documents,
  history, and host recovery journals. Interrupted upgrades resume from durable
  intent; the original remains until the encrypted store opens successfully.
  Initialization records key custody before writing encrypted data, so a failed
  setup can retry with the same key. A store whose recorded key no longer exists
  is refused (exit status 65 and the desktop's existing reset flow). Reset retires
  the store and its recorded key together. A locked or denied Keychain is a
  retryable error and never offers a reset. `gents server` on a home that was
  never initialized is refused; run `gents init` first. Encryption protects
  the disk and backups, not reads through a running node. Indexed field values
  remain plaintext on disk.

- `gents server` (and the desktop's managed runtime) turns on DefraDB node
  access control owned by the home's principal. Anonymous HTTP writes, schema
  changes and P2P administration are refused; HTTP reads are still anonymous.
  The CLI signs as the home's principal only toward that home's own runtime
  endpoint or a loopback address, and the desktop only toward a runtime it
  hosts, so a client that cannot sign as the principal (another host, another
  home's key, the DefraDB Explorer) loses write and P2P admin access. A home
  whose identity backend is `macos-secure-enclave` can no longer be served;
  re-initialize it with a file or `macos-keychain` identity. Existing stores
  enable access control in place on their next start.

- `OAuthCredential` gains optional account fields (account reference,
  provider account key, label and connection time) by baseline re-pin; there
  is deliberately no migration step. A store created by an earlier build fails
  `ensure_migrations` with `UnknownLineage` for `OAuthCredential`: reset it
  and sign in again (#2116).

- `Goal` gains an optional `auto_resume_at_reset` field by baseline re-pin;
  there is deliberately no migration step. A store created by an earlier build
  fails `ensure_migrations` with `UnknownLineage` for `Goal`: reset it (#2121).

- `codex-login`, `claude-login` and `grok-login` accept only their own
  `--provider` value. Other values stored a sign-in that no backend read
  (#2119).

- `Tools.self_config.self_config_dry_run` is renamed `self_config_preview`
  (#2062). It grants the `config` preview verb; it never blocked writes. There
  is no alias: rewrite stored Tools documents and manifests that set the old
  key. The effective self-config read reports `preview` instead of `dry_run`.

- The Engineer is a full self-writing agent (#1796). Self-config no longer
  refuses edits that reference the Setup behavior: it may edit its own Tools,
  Context, profile and datastore surfaces and create Tasks, Triggers and
  EventSources that target itself. With `self_config_no_lockout` it is refused
  only a lockout: disabling its behavior or backend, turning off its
  self-config tool, or turning off an agents tool group it had. `config` gains
  `subagent-target` and `execution` resources (#2058, #2059). Configuration
  documents share list/get/create/update/delete; ordered batches retain earlier
  successful writes. `config validate` audits saved configuration and references
  for the authenticated principal, replacing the proposed-document `plan preview`
  workflow. Schema installation and deletion retain preview digests (#2152).
  `gents init --setup-steward` (the
  desktop first run) ships the Engineer with the agents tools, the sessions
  tool, read-only query and an `engineer-mailbox` escalation surface (#2060).
  `agent_message`, `agent_interrupt` and `agent_list` now follow
  `Tools.subagents.enabled` alone; `agent_new` still appears only when
  `target_ids` selects a target.

- DefraDB moves to defradb.rs `main` at `6d9aa9d9`, which includes the
  durable document-arrival journal behind #2041 (defradb.rs#1853). Collection
  identities now commit to `@immutable`, `@branchable` and any governance root,
  so collection versions differ from earlier builds: update the desktop and
  every paired runtime together, and start from a fresh home. DefraDB no longer
  serves the browser `/sync` endpoint; browsers sync as Iroh peers. BLS
  identities (now `bls_aug_v1`) are still refused as runtime identities.
  The pin is `02d252f8`, defradb.rs main with #1856: an indexed String field
  holding RFC3339 text is found by `_eq` and range filters again, so failed
  plugin callbacks are retried (#1963). It also brings strict ACP checks on
  replicated protected updates (#1827) and a fix for a lost document-change
  wake during concurrent draining.

- Durable trigger delivery (#2041) adds non-branchable `TriggerFire`,
  `EventSourceCursor`, and `FireOutcome` collections and updates the canonical
  schema baseline. v0.20 still requires a fresh home; this does not provide an
  additive migration for existing pre-0.20 stores.

- Sub-agents are ordinary sessions, and 0.20.0 requires a fresh home (#1937).
  `spawn_subagent`, `wait_subagent`, `read_subagent`, `list_subagents` and
  `cancel_subagent` are replaced by the agents tool group
  (`Tools.subagents.enabled`):
  - `agent_new {agent, prompt | task, title?}` starts an agent from the
    `SubagentTarget` allowlist on a task in the background;
  - `agent_message {session_id, message | task, interrupt?}` sends a message
    to an agent session you can reach; with `interrupt`, it first stops that
    session's current turn;
  - `agent_interrupt {session_id}` stops a session's current turn;
  - `agent_list {}` lists the agents you can start and the sessions you can
    reach.
  `agent_new` and `agent_message` return a receipt immediately; the call stays
  a running background tool until the request it caused ends, then the result
  arrives as a message in the calling conversation. Kill it with
  `cancel_process`. In 0.20 only the session that started another session may
  interrupt it. There is no foreground wait, workspace inheritance, cancel
  cascade or subagent bridge. The caused request records its caller in
  `caused_by_parent_*`, and `AgentPrincipal.max_request_hop` (default 8)
  bounds every agent-to-agent chain, including loops. A target on another
  principal is admitted there as a Peer request. `Tools.subagents` is now
  `{target_ids, enabled}`; the spawn, background, cross-principal and wait
  settings are rejected. `AgentToolCall` loses its child, cascade and
  cancel-policy fields. Existing stores are not migrated; update desktop and
  runtimes together.
- Tools document timeouts now take effect, and the ones that could not are
  gone (#1768). `host.bash` `timeout_secs` and `max_timeout_secs` set the
  foreground default and maximum, clamped to the host's
  `--command-timeout-secs` / `--command-timeout-max-secs`.
  `host.cli[].timeout_secs` replaces the CLI registration's timeout, clamped
  the same way. `background_timeout_secs` on `host.bash` and each remote
  service sets a `spawn_process` lifetime (at most 36,000s).
  `wait_timeout_secs` and `max_wait_timeout_secs` there set `wait_process`
  waits on that kind of handle (at most 600s). `integrations.lsp`
  `timeout_secs` and `max_timeout_secs` set LSP action timeouts (at most
  300s). Values above a ceiling are clamped, not rejected. Removed, and now
  rejected: `host.files.timeout_secs`, `built_ins.timeout_secs`,
  `datastore.timeout_secs`, `self_config.timeout_secs`,
  `subagents.wait_timeout_secs`, `subagents.max_wait_timeout_secs` and
  `integrations.lsp.rpc_timeout_secs`. Delete them from stored Tools
  documents before upgrading.
- `gents subagent list` JSON: `state` replaced by `edge_state` (null on
  root/forest rows) and `request_lifecycle_state`; table column `STATE` →
  `EDGE_STATE`/`REQUEST_STATE` (#1783).
- Reasoning retention, reasoning replay and detached title requests require a
  fresh home. Output segments keep typed reasoning, signatures and encrypted
  reasoning; `AgentRequest` (`purpose`) and `ProviderContextReduction`
  (`replay_associations_json`) have new collection baselines, and a desktop or
  runtime on the previous collections is refused as schema skew. Update desktop
  and paired runtimes together. Existing stores are not migrated (#1603).
- `PackInstallation` gains `required_by` and `explicit`, for `gents pack
  remove` dependency bookkeeping. New collection baseline: a store created by
  an earlier build fails to open with "unknown lineage ... export/import
  required". Export and re-import to carry installed packs forward.

### Added

- The Grok pager shows graph runs the model starts with `run_graph` in its
  Workflows panel and `/workflow runs`, as `workflow_updated` updates read
  from the canonical run view: stages are phases and stage requests are
  agents. A run that cannot be read is retried with backoff of at most 30
  seconds; a missing or unauthorized run ends with one failed update saying
  observation stopped. Runs started outside the session are not shown. A
  `run_graph` reply that would exceed the tool result limit leaves out the
  run's input, then the rest of its view, so the run stays visible.
- `gents eval watch` shows each trial live while its runner holds the home
  (#2089). Every few seconds the embedded executor reads the trial's home and
  writes a snapshot into its `progress.json` entry: tokens, requests, model
  turns, tool calls ok and failed with the top five tools, and rows per
  configuration collection and registered schema against the case's goal.
  The goal comes from each `captured_rows_count` check, and a case's optional
  `goal` map (collection to count, `schemas` for registered collections)
  replaces it per collection. The final snapshot is kept in the trial's
  `evidence.json`, and the runner rewrites `<run dir>/report.json` (the report
  plus each slot's evidence record) whenever a trial finishes, so the watch
  renders the summary, the in-flight trials and the finished trials without
  opening the node. Verdicts carry what they observed against what they
  expected (`behaviors observed 7 expected ≥9`) in `eval show --json`, `eval
  trial` and the watch. `eval watch --json` prints one object per render.
  Live fields appear only for runs started by a runner with this change.

- A plugin can call a model through the host. A pack declares an optional
  inference slot (`optional: true`, no behaviors) and names it in a plugin's
  `model_slot`; while the slot is bound, the plugin's input carries
  `"model_calls": true` and it may answer with `{"model_calls": {"requests":
  [...], "state": ...}}`. The host sends each request (prompt and PNG or JPEG
  images) to the bound profile's OpenAI-compatible chat completions endpoint at
  temperature 0, within the backend's `max_concurrent`, and calls the plugin
  again with `model_results` and its `state`. A call has at most 64 rounds of at
  most 64 requests (512 requests and 32 MiB of answers in all) inside its wall
  clock and fuel, and after two failed rounds in a row every further request
  fails at once. The backend's `max_concurrent` holds across all calls in the
  process. When the wall clock runs out during model requests, the plugin gets
  one final round to finish with what it has. A binding whose profile or
  backend is gone, disabled or lacks its key runs the plugin without a model
  and says so (`gents plugin run` prints one sentence). A pack that uses
  `optional` or `model_slot` needs this gents version. The endpoint and key
  never enter the sandbox. Bind with `gents pack install --inference-slot SLOT=PROFILE`,
  `gents plugin bind NAME PROFILE` or the desktop Packs panel; `gents plugin
  unbind` and "Not set" leave it unbound, and the plugin runs as before.

- Anthropic API keys as a backend (#2122): provider kind `AnthropicApiKey` on
  the native Messages wire, with `api_key` or `environment` auth. Each key is
  its own backend with its own admission, health and model catalog.
  `gents config backend --backend-preset anthropic` defaults to
  `ANTHROPIC_API_KEY`. Requests send `authorization: Bearer` and
  `anthropic-version`; the OAuth beta header is now sent only for Claude
  sign-ins. The endpoint is fixed at `https://api.anthropic.com/v1`; a
  different endpoint is refused. Keys that need `anthropic-workspace-id` are
  not supported. The desktop shows such a backend as an API-key backend; the
  setup wizard does not offer it yet. Nodes on a build without the tolerant
  backend decode (under Changed) fail to list backends once a peer has one.

- Several accounts per provider from the CLI (#2119). `codex-login`,
  `claude-login` and `grok-login`, and the sign-ins in `gents init` and the
  desktop, add the account you signed in to, or refresh it when it is already
  stored; the result JSON gains `label` and `result` (`added` or `refreshed`),
  and `--label` names or renames the account. A provider's second and later
  accounts each get their own backend, from the provider's default endpoint.
  `gents accounts list|label|disable|remove` manages them; `remove` deletes the
  tokens on this node and removes the backend sign-in created for the account
  unless a profile uses it. `gents diagnose` adds an `accounts` array to
  `checks.chatgpt_auth`, `xai_auth` and `claude_auth` (the existing fields
  still describe each provider's first account), backend rows name their
  account, and `codex-auth-probe` and `grok-auth-probe` print one block per
  account. A browser already signed in to an account may sign in to it again:
  the command then reports `refreshed` and says how to pick another account.
  Backends created for added accounts replicate to the agent's other nodes and
  appear in `gents config export`, but accounts stay on the node that signed
  in: elsewhere those backends fail closed, and `gents accounts list` marks
  them "account not on this node". On the desktop, Reconnect to a different
  account adds it instead of replacing the one shown, and each backend row
  shows and disconnects the account it references (a backend with no account
  reference: the provider's original account); and the desktop adds and
  manages them from each provider's rows (#2124). After you remove a provider's
  last account, the next sign-in becomes its original account again, and
  backends with no account reference use it, deliberately. Any sign-in that
  becomes a provider's original account (the first one on a node, or the first
  after removing the last) prints the profiles that use it, and the result JSON
  lists them in `profiles`.

- A profile names the account it runs on (#2120). `gents config profile set
  --file <profile.json> --account <account>` creates a profile on one of your
  accounts (by label, `credential_id` or `account_ref`; `--provider` narrows
  a label two providers share), `--provider <provider>` alone picks the
  provider's earliest-connected enabled account and says so, and
  `gents config profile set-account <profile> <account>` moves a profile to
  another account of the same provider.
  Creating a profile on, or moving it to, a disabled account or one that is
  not on this node is refused, and the error lists the enabled accounts; other
  edits of such a profile are allowed. `config profile list` and `show` name
  each profile's account and whether it is enabled, disabled or not on this
  node. When a turn is refused because its profile's (or its compaction
  profile's) account is disabled or not on this node, `gents chat` names the
  account and the `set-account` command; a sign-in whose refresh fails
  (expired or revoked), or that was disabled or removed while in use, fails
  with an error that names the account. `gents trace timeline` call rows gain
  `account`, the label of the account that served the call; a call from
  before the account was signed in at its backend shows none. Nothing moves a
  profile to another account except these commands.

- Provider usage is kept per node and provider account (#1525). ChatGPT and
  Claude subscription responses and OpenAI-compatible API-key responses record
  the usage headers the provider sends in a new local `ProviderAccountUsage`
  collection, owned by the agent and never stored on the sign-in. Usage for
  ChatGPT, Claude, Grok and OpenRouter accounts can also be read on demand;
  reads within the last few minutes are skipped, and nothing polls. An
  on-demand read renews an expired sign-in the
  same way a request would; if renewal fails the account shows its sign-in as
  expired.
  Usage is stale after 15 minutes and dropped after 60 minutes or at its reset
  time. The Codex app-server shim answers `account/rateLimits/read` from the
  stored usage of the session's account without calling the provider. Earlier
  builds open the store unchanged and ignore the new collection.
- `gents accounts list` shows each account's usage (#1525): the window, the
  percent used, the reset time with a countdown, where the number came from
  and how old it is, or "unknown", "not reported" or "no cap on this key"
  when there is no number. `--output json` adds `usage` and
  `read` to every row. With a runtime running, listing asks it to read
  ChatGPT, Claude, Grok and OpenRouter usage, skipping disabled accounts and
  accounts read in the last five minutes; `--refresh` fails instead when no
  runtime is running. The request is signed with the home identity and
  accepted only from the runtime's own operator, once. The model's
  config tool gains `backend accounts`, a read-only list of accounts and
  account-free backends with their state, the profiles that use them and
  their last stored usage; it shows no tokens, sign-in identities or ids,
  contacts no provider and cannot change accounts. `gents accounts remove`
  also deletes the removed account's stored usage. The Codex shim's
  `account/read` reports a ChatGPT session's stored plan (with no email)
  instead of an API key, and `account/rateLimits/read` reports only fresh
  credits, only a ChatGPT session's plan, and answers empty when usage
  cannot be read.
- A turn stopped by a usage limit, or by a disabled, removed or signed-out
  account, carries a structured blocked value (#2121): the reason, the
  account's label and provider, the profile and the behaviors that use it,
  the reset time when the provider reported one, and the command that moves
  the profile. `gents request show` and `gents goal show` print it (JSON
  `blocked`); "reset not reported" when there is no reset. A limit hit by a
  compaction call names the compaction profile's account. The failure text is
  unchanged. A Goal now reads the call that ended its request, so an earlier
  failed retry no longer hides a later usage limit. A recorded reset no
  longer moves when read later.
- Move a profile to another account in one step (#2121). `gents config
  profile set-account <profile>` lists the provider's other enabled accounts
  whose backend offers the profile's model, each with its stored usage (where
  it came from and how old it is) or "unknown", the behaviors and plugin model
  slots that use the profile and the cost: after the move the provider's
  prompt cache starts empty, so the next turns are slower and use more of the
  new account's quota. With an account it moves the profile, and every
  behavior, plugin slot and session on it uses that account from its next
  turn; `--with-compaction` also moves the other profiles of those behaviors
  that are on the same account. A disabled or removed account, another
  provider's account, or one whose catalog does not offer the model is
  refused; when no account qualifies the error says how to add one.
  `gents goal resume-on <account> --from <request>` moves the profile that
  hit a usage limit and resumes the Goal; retrying with the same `--from`
  returns the same continuation.
- A usage-limited Goal can resume by itself at the reset time the provider
  reported (#2121). `gents goal set --auto-resume on` turns it on per Goal
  (off by default; the model's goal tools cannot set it). The Goal resumes
  once, on the same account, when the reset passes; not when the provider
  reported no reset, not after its profile moved to another account, and not
  when that account is disabled or removed. A Goal limited again resumes at
  its new reset. A restart keeps the schedule. `gents goal show` shows
  `auto_resume_at_reset`.

- The desktop draws every signed-in account as its own backend row (#2124):
  its label, whether it is signed in, disabled or not on this node (or "off"
  when the backend is switched off), and a usage bar from the last stored
  observation. Opening the row shows each usage window with its reset
  countdown, source and age, or "unknown", "not reported" or "no cap on this
  key", and a Refresh button; opening the Providers page asks the runtime to
  read usage, and nothing polls. "Add another <Provider>" and "New backend"
  sign in a
  further account for every provider, with an optional label, and say whether
  the sign-in added an account or refreshed one already stored. The row menu
  renames, disconnects and removes an account. A row no longer shows a
  subscription as expired when its access token lapses, since the runtime
  renews it on use. The profile editor names subscription backends by provider
  and label, skips disabled and missing accounts, and a new profile starts on
  the provider's earliest-connected enabled account. "Refresh models" reads the
  row's own account.

- An xAI API key is a named backend option (#2123). `--backend-preset xai`
  configures an `OpenAiCompatible` backend at `https://api.x.ai/v1` on the
  Responses wire that reads its key from `XAI_API_KEY`; `--model-name` is
  required. The inference setup contract gains a Grok API-key connection.

- `gents pack remove` works for every pack kind, not only documents packs
  (#2067). Assets and plugins packs record their install at
  `<home>/pack-installs/<namespace>/<name>.json` and remove locally, with no
  node and no initialized home required; removal releases the cache version
  (keeping one with run history, reported under `retained`), the plugin
  records the pack still owns, and plugin bytes and imported archives nothing
  else references. Graph packs are recorded in the same `PackInstallation`
  used for documents packs and removed in one transaction: every revision the
  package produced (including retired ones) and their derived triggers are
  deleted, refused while any of the package's graphs has a run that has not
  reached a terminal status. Package SDL schemas cannot be dropped and are
  reported under `retained`, never silently kept without saying so. A
  documents pack's graph dependency is now tracked: installing it adds the
  dependent's coordinate to the dependency's `required_by`; removing the
  dependent releases its last non-explicit claim, and removing a still-
  required dependency directly is refused, naming the dependents. `gents
  pack outdated`/`update` and the desktop installed-pack list now include
  file-recorded installs alongside node-recorded ones.

- The `factory-setup` eval (#2089): one Engineer builds and proves the #1786
  crew on a fresh trial node from a single kickoff, setup only, with one subject
  pack per kickoff variant (`crates/gents/tests/fixtures/configurator_evals/factory_setup`).
  Two checks join the registry (version 3): `crew_spec_match` grades a declared
  configuration per category, and `handoff_delivery` is a harness gate over
  trigger fires, outcomes and sessions. An eval stage may set `settle` to keep
  observing until the trial home is quiet, and a `continuation` that prods a
  subject which ends its turn early (`max` prods until a named capture holds;
  the count is graded evidence, never a failure). Embedded trials now get file
  tools rooted at their own workspace, plus host bash confined there when the
  definition's `subject.host_bash` asks for it. Unrooted pack host tools are
  rooted there, a directory fixture asset materializes every file under it,
  and a trial runtime that stops during startup fails with its own error
  instead of waiting out the readiness timeout. The runner logs `trial
  started` (cell, trial, agent DID), and the config tool logs every call
  (`tool call`) and every write (`self-config write`) under
  `gents::self_config`.

- Task hooks configured on a Task now run (#1600). `before` hooks gate the
  request before the agent starts; `after_success`/`after_failure` run before
  the request's terminal is written, so a failing gate fails the request with
  the tail of the command's own output; `finally` hooks always run. After-hooks
  run after a workspace-bound request's seal and integration, so they cannot
  block those; hook time counts against the request deadline. Hooks apply
  to scheduled, event-fired and manual (`gents task run`, desktop) runs; a
  goal-backed Task's hooks wrap only its opening request. A user interrupt
  cancels a running `before`/`after_*` hook and interrupts the request, and a
  revocation such as LatestOnly supersession cancels it too; neither cancels
  cleanup. A hook's `timeout_secs` must be between 1 and 86400. A request whose Task was deleted or disabled after it
  was fired fails instead of running without its hooks. Each attempt is
  recorded on the host under `task-hooks/` in the data directory, so after a
  crash or restart the remaining cleanup runs once, a surviving hook command
  is stopped, and no attempted hook runs again (#1956).
- Document-triggered Tasks support durable `queued_serial` delivery, atomic
  fire deduplication, restart catch-up and delivery after re-enabling a trigger
  (#2041). Delivery follows receiving-node arrival order, including replicated
  arrivals. Existing `serial` retains its skip-when-busy behavior.
  `Trigger.session_id_template` and `gents config task run --continue-session`
  target an existing session and queue behind its current request (#1445).
  Task templates expose `session.session_id` and `request.request_id`; the
  sessions tool marks the caller's session with `is_current`.
  `Task.emit_outcome` opts into one `FireOutcome` when its request finishes,
  or when its Goal completes, blocks or exhausts its budget. Temporary pauses,
  usage limits and continuing Goal requests do not emit an outcome. A request
  ending before its Goal assignment is applied emits its request outcome; a
  replaced active assignment emits `superseded`. Tasks consuming `FireOutcome`
  cannot emit another outcome. Goal token budgets are off unless configured.
- The desktop sessions list nests work under the session that started it,
  including after that parent advances to another request (#2042).

- Tools documents can set file tool limits: `host.files.max_read_chars`
  (default 32,000 bytes, allowed 1 to 1,000,000) for `read_file`, and
  `host.files.max_list_entries` and `host.files.max_matches` (default 200,
  allowed 1 to 5,000) for `list_files`, `glob` and `grep`. Each is both the
  per-call default and the most a call can request. The desktop Tools editor
  shows them (#1764).
- `steer_subagent` can steer a background child that already finished
  (completed, failed or timed out). The steer queues a new request in the
  child's existing session, so the child continues with its transcript and
  tool results; the finished request and its bridge keep their outcome.
  `cancel_subagent` on the same child stops that work. A parent interrupt does
  not end a child's steerability. Cancelled children and children fenced by
  an unclaimed-spawn expiry still refuse steering (#1538).
- `gents optimization run --proposer behavior:<pack>[:<behavior>]` drives a
  job with a model-driven proposer from the bundled `prompt_proposer` pack,
  binding its inference slot to `--proposer-profile`.
  `--proposer-timeout-secs` bounds each reply; `scripted:<file>` works as
  before, and `--proposer` is still required.

### Changed

- Backend lists skip a backend whose `provider_kind` this build does not know,
  with a warning, instead of failing the whole list (#2122). A newer peer's
  backend no longer breaks an older node's fleet probe, directory projection,
  self-config listing or agent runtime snapshot. Behaviors and profiles on
  such a backend are left out of the directory, and in the agent's runtime
  they are reported unavailable (not pending). Looking up that backend by ID
  and `gents config` export still fail, naming the kind. Update older nodes
  before adding a backend of a new kind.

- Subscription (principal OAuth) backends can carry an optional account
  reference; without one they keep using the provider's original account.
  A backend with a reference uses that account, and never falls back to
  another one. The model's config tool cannot set or change a backend's
  account reference, and wherever it picks a profile or backend (profile,
  behavior, compaction, persona and pack slot) it can keep the current
  account, use an account-free backend, or move to another provider's default
  account. Stored backends, profiles and config exports are unchanged (#2116).

- Every reader of stored OAuth sign-ins (inference, health probes, readiness,
  `diagnose`, `init`, the auth probes, model discovery and the desktop account
  list) now picks the account through one resolver with a fixed order:
  earliest-connected enabled account first, older sign-ins without a
  connection time first, ties by credential id, never a disabled account. A
  backend's account reference resolves that account for the running agent; a
  backend without one uses the provider's original account. When the model
  moves a profile to another provider, that provider's default account is the
  resolver's first account. With one account per provider nothing changes
  (#2117).

- Sign-ins now store which provider account they belong to: the ChatGPT
  workspace membership, the Claude organization and account ids, or the Grok
  principal. ChatGPT and Grok sign-ins that lack it gain it on their next
  token refresh; Claude sign-ins at the next sign-in. A sign-in whose tokens do not
  show the account clears it: for ChatGPT and Grok the next refresh whose
  tokens show it fills it again, for Claude only a later sign-in that shows
  it. Nothing visible changes yet (#2117).

- Existing `OpenAiCompatible` backends at `https://api.x.ai/v1` (any case,
  trailing slash ignored; no other xAI host) are edited as Grok with an API
  key instead of as a local server, so their recommended concurrency is 8
  and top_p 0.95 (#2123). On the Responses wire only, requests to that
  endpoint now send `store: false` and request encrypted reasoning, as the
  Grok subscription transport already does, so xAI is asked not to retain
  them and reasoning still replays on the next turn.
  On that wire a profile's reasoning effort is sent only when the model's
  discovered catalog lists it (xAI advertises `capabilities.reasoning_effort`
  per model; grok-4.20 lists none and rejects any effort); otherwise it is
  omitted, the model's default applies, and `config profile show` and
  `diagnose` warn. Discovery at that endpoint now records each model's effort
  list and its `context_length` as the context window, so a profile without
  its own context window uses the advertised one after the next discovery,
  and compaction then starts relative to that window (set `context_window`
  on the profile to keep the old budget). Existing xAI backends send efforts
  again only after their next discovery (daemon startup probe or
  `gents config backend discover-models`); until then efforts are omitted.
  Other OpenAI-compatible servers are discovered as before. Backends on Chat
  Completions are relabelled but send the same requests as before, and
  runtimes older than this release keep sending stored requests from the
  same backend document.

- Interrupting a thread stops only its foreground turn and in-flight
  foreground calls. Background processes and subagents, including one the
  thread was waiting on, keep running and stay attached; an awaited subagent
  becomes background work whose completion is delivered to the session.
  Subagents and background processes stop only when explicitly cancelled:
  `cancel_subagent`, and `cancel_process` or the UI's background-task stop.
  Parent interrupts, failures, completion and restart recovery no longer
  interrupt or fail child requests, including queued ones; a subagent a failed
  or restarted parent was waiting on becomes background work whose completion
  is delivered to the session. Steering a subagent with `interrupt` no longer
  cancels that subagent's own subagents (#1624).
- The model gets its own reasoning back across turns, requests and restarts.
  Each provider request replays the longest run of completed, accepted turns
  whose Claude thinking or Responses encrypted reasoning still matches the
  accepted request that produced it (same issuer and route, same system, tools
  and earlier messages), decided from the durable request captures. Compaction,
  repaired input, a tool or system change and a provider switch end the run
  instead of sending reasoning the provider would reject; an interrupted turn
  replays none. A signature or decryption rejection strips all reasoning and
  retries once (#1603, #1693).
- Received reasoning, signatures and auxiliary provider output are kept for
  audit even when a turn fails, is interrupted or hits its request deadline,
  and conversation titles run as detached title requests with their own audit
  (#1603).
- Plain `gents init` enables the Engineer's self-config tools and graph tools,
  as the desktop first run does. The tool ceiling set at init still bounds what
  they can change. `--setup-steward` now only seeds the Engineer identity, the
  write package default and deferred inference (#1874).
- `write_file` no longer replaces an existing file blindly: pass the
  `content_hash` from your latest read (rejected if the file changed since) or
  `overwrite: true`. Creating new files is unchanged (#1605).
- A configured `max_output_chars` now also bounds what an interrupted
  command's diagnostic shows and how much a background command's completion
  notice summarizes (at most 4,000 bytes) (#1770). The value is read from the
  behavior's current Tools document when the output is presented, including
  after a restart; a behavior that no longer resolves uses the default.
- `list_files`, `glob` and `grep` return a truncated result when their output
  would exceed the filesystem runner's response budget (1.5 MiB), instead of
  failing the call. Glob and grep patterns longer than 4,096 bytes are refused
  with an error instead of crashing the runner (#1764).
- The subagent tree view shows three levels below its root when no depth is
  requested, the delegation depth limit, instead of eight. Explicit depths
  and the desktop cascade-cancel preview use the descendant walk's 32-level
  bound, matching what cancellation reaches (#1764).
- The default agent turn limit is 1,000, up from 250, so long-running work is
  not cut short by the built-in default. A max-turns failure now also names
  where the limit came from — the built-in default, an `InferenceExecution`
  document, or a programmatic `BehaviorBuilder::max_turns` — so the operator
  knows which knob to turn (#1539).

- GitHub Releases attach the gents CLI archives again, with per-OS checksum
  files: Linux x86_64 and aarch64, and a signed, notarized macOS arm64 build.
- The desktop transcript shows tool commands, arguments and output as they
  ran. It no longer hides text that mentions a credential-like word (such as
  `password` or `Authorization`) behind "Command hidden" or "Hidden because it
  looks like it contains a credential"; the stored transcript was never
  redacted (#1620).
- Publishing a datastore tool surface now refuses an output obligation whose
  `expected_count_field` names a field whose type cannot carry a number or a
  numeric string at all — a boolean, a list, a relation, or a field the target
  collection does not have — instead of accepting it and leaving the request to
  fail at run time. A configuration that names such a field stops applying. The
  check runs in the shared desired-state publication owner, so it covers
  `gents config apply`, the self-config tool and pack installs. An accepted type
  is not a promise that the count arrives: a `DateTime` field takes the string
  but rejects every all-digit value (#1735).
- The self-config `pack` tool's `remove` operation (`PackInstaller`) removes an
  installed graph package instead of refusing every call; it releases no
  plugin bytes or archive, since that tool has no filesystem home (use
  `gents pack remove` for that).

### Fixed

- Config errors identify nested field paths, misplaced fields and missing document
  selections, with executable help or discovery calls shared by single and batch
  operations. Trigger ownership errors no longer recommend the removed plan
  command. Schema-limit errors explain why deleting configuration cannot change
  an installed schema; host-root errors name the exact Tools field.
- An OpenRouter 402 no longer spends the transport retry budget. An exhausted
  key limit or credit balance (`error.metadata.limit_source`
  `openrouter_key_limit` or `openrouter_credits`, or a plain "Insufficient
  credits" 402) fails the turn at once with `provider usage limit reached
  (reset time not reported)`, and Goals pause as usage-limited. An in-flight
  budget 402 retries after its `Retry-After`; without one it is unchanged
  (#2118).


- A token refresh or a desktop Disconnect no longer re-creates a removed
  sign-in, re-enables a disabled one, or overwrites a sign-in made while the
  refresh was in flight (#2119). A rebuilt behavior on a re-created sign-in
  uses it, not the removed sign-in's cached token.

- A document trigger whose fire cannot be admitted no longer re-fires the same
  document without bound (#2094). A refused fire, such as an `emit_outcome`
  Task delivered a document without `handoff_id` or a template that fails to
  render, is recorded once on the Trigger (`last_status: error`,
  `last_error`), and the document stays pending until the configuration
  changes, the document is updated or the runtime restarts; it is never
  skipped. Transient admission
  failures retry on a capped backoff. Publication now refuses a Trigger that
  delivers a collection without a `String` `handoff_id` field to an
  `emit_outcome` Task.
- A plugin callback invocation cut off mid-run is no longer run a second time
  by recovery when its callback allows more than one attempt. Recovery records
  the action as `interrupted` in the invocation's journal and fails it; a
  failure the plugin reported is still retried.

- `max_request_hop` bounds call depth again, not the number of calls (#2065).
  An `agent_new`/`agent_message` result returned to the calling session keeps
  that session's hop; only the outward call climbs. A caller can make any
  number of sequential calls to a callee at depth one, while an A↔B message
  loop is still refused at the bound.

- Agent results and trigger fires reach sessions a paired client started
  (#2064). A completion wake, control continuation or automated trigger fire
  delivered into an existing session is written under the requester that owns the
  session, and admission refuses any other requester, so an `agent_new` result
  or a `session_id_template` fire lands in a desktop-created session instead of
  failing with "no AgentSession".

- Desktop observation retains other agents when a document is deleted and prevents
  an older reload from replacing a freshly observed request (#1960, #2054).

- `config apply` no longer refuses an event source whose `correlation_field` or
  group `expected_count` field is declared non-nillable (`String!`, `Int!`) with
  a false "does not exist", and accepts every field type a canonical count can
  come back through (`Float`, `JSON`, `ID`, `Blob`) instead of only `String` and
  `Int` (#1889).
- An event source whose `correlation_field` is not a `String` on its source
  collection, or whose group `expected_count` field names a type no count can
  come back through — a boolean, a list, or a field the collection does not
  have — is refused at publication instead of publishing it and leaving every
  delivered document deferred or the group uncompletable. The rule moved from
  the `gents config apply` pre-flight into the shared desired-state publication
  owner, so the self-config automation tool, pack installs, graph
  materialization and desktop writes refuse it too (#1955).

- Title audits dispatch only through the runtime watcher, preventing duplicate
  claim attempts while retaining received reasoning (#1916).
- A command that hits its own timeout no longer reports a duration shorter
  than that timeout: one arming instant now both sets the deadline and starts
  the measurement (#1929).
- `gents session fork` no longer opens the home's store without the claim
  every other opener takes: `gents init --overwrite` cannot wipe a store
  mid-fork, and a fork against a running runtime is refused with the holder
  diagnostic and the `--graphql` escape instead of the backend's own lock
  error (#1904).

- Stateless (`store:false`) Responses requests to xAI/Grok and ChatGPT Codex
  now always request `include: ["reasoning.encrypted_content"]`, even with no
  reasoning effort configured, so replayed reasoning resolves without
  server-side storage (#1862).
- Desktop onboarding explains what Gents keeps for you (a record of every step,
  so work can be reviewed and resumed) instead of saying every step is a
  document. After a subscription sign-in the next button reads "Find models"
  rather than asking to connect again, and the empty mailbox says what arrives
  there before offering to start a session (#1619).
- A running command's live output in the desktop transcript stays on its
  newest line unless you scroll up, and multi-line command output says how many
  lines it holds (#1620).
- A `spawn_process` process no longer outlives a runtime crash unnoticed, and
  `cancel_process` no longer reports `cancelled` for a process it did not
  stop. The runtime records each spawned process (pid, process group and OS
  start time) in its store directory; after a restart it stops a surviving
  process it can prove it owns, and settles the row as `failed` with reason
  `process_lost` when it cannot, instead of leaving it `running`.
  `cancel_process` returns `cancelled` only once the process is observed
  gone, `lost` when this runtime could not prove it owned the process, and
  `unverified` when the process is still running after the signal. Deleting
  the task or trigger that started a run stops that run's background
  processes (reason `task_deleted`) (#1858).
- Claude, Codex and Grok subscription usage limits now fail the turn at once
  with the provider's reset time (`provider usage limit reached (resets at
  …)`) instead of retrying and reporting an exhausted retry budget. Short
  rate limits still retry, after the provider's `Retry-After` rather than a
  fixed 60 seconds, and Goals pause as usage-limited on the same
  classification (#1422).
- A durable Goal no longer spends its infrastructure retries while its behavior
  is unavailable. Continuation, including a claimed continuation recovered
  after a restart, waits for the runtime's behavior readiness and records why
  it is waiting; a continuation rejected before execution because the behavior
  was unavailable is re-issued without a charge once readiness is republished;
  and a behavior that stays unavailable after reconciliation settles pauses the
  Goal with that reason instead of waiting forever (#1345).
- CLI integration tests recover from a port taken between allocation and the
  server's bind, instead of failing the run (#1641).
- A runtime with one permanently invalid behavior it is not using now settles
  instead of waiting forever. Reference visibility is decided by whether the
  referenced documents exist, not by whether every behavior's inference
  selection is valid; runnability is still decided separately and an invalid
  behavior stays unavailable (#1756).
- Collection introspection now names a non-nillable field `Int!` instead of
  reporting the bare `NON_NULL` wrapper kind, so `defra_query` discovery and the
  new obligation check both read the field's actual type (#1735).
- Task `prompt_template` and `goal_objective_template` are refused at configure
  time when they name a filter, test or function the template engine does not
  provide, instead of being accepted and failing on every trigger fire with
  `template render error: unknown filter`. Every name the template spells out is
  checked, so a conditional branch does not hide one, and so is the filter or
  test `map`, `select`, `reject`, `selectattr` and `rejectattr` resolve from a
  quoted argument. Names still reported only when the task fires: a method call
  on a value (`{{ doc.name.upper() }}`); a call on a name the template binds
  only in a branch that did not run
  (`{% if doc.fmt %}{% set f = doc.fmt %}{% endif %}{{ f() }}`); and one of
  those filter arguments whenever a single quoted literal is not what reaches
  the lookup - a dynamic value (`{{ items | map(doc.filter_name) }}`), a
  conditional or short-circuit (`{{ items | map('a' if doc.flag else 'b') }}`),
  an argument splat (`{{ items | map(*args.spec) }}`), or a later argument
  carrying one (`{{ items | map('nosuchfilter', range(*doc.z)) }}`) (#1744).
- Task templates can use `tojson`. The template engine's `json` feature is
  enabled, so the filter the configurator already emits resolves instead of
  being rejected. It escapes `<`, `>`, `&` and `'` as `\uXXXX` sequences, which
  reach the model as written (#1744).
- A pack scenario sidecar reference can no longer resolve outside its pack
  directory: the CLI holds sidecar paths to the same canonical asset-path rule
  the pack loader uses (#1642).
- `gents subagent list --root` works while a fan-out is still running. Each row
  reports the parent bridge's `edge_state` (`running`,
  `awaiting_child_materialization`, `pending_child_authorization`, ...) apart
  from the child request's own `request_lifecycle_state`, instead of failing
  to decode the edge as a request (#1783).
- `last_progress_age_ms` no longer reports a working request as stalled
  between tool batches. Progress is the newest of the claim, any tool call's
  start or completion, and any inference call's start or end for that request,
  so the age no longer jumps back to `claimed_at` when a tool call finishes
  (#1782).
- The agent loop stops re-running a tool call that failed three times in a row
  with the same arguments and error. The next identical call returns a notice
  instead of running, and repeating it again ends the request with a
  `repeated_tool_failure` reason instead of spinning to the turn cap (#1734).
- Truncated tool output no longer drops an oversized line that follows a short
  one: the model sees as much of that line as fits (its start, or its end for
  shell output), and the notice says how many of its bytes are shown (#1726).
- A stale `list_subagents` cursor no longer ends the parent request. A cursor
  that names no subagent in scope restarts the listing and reports
  `stale_cursor`, and settling a failed spawn no longer rewrites its start
  time, so cursors handed out earlier keep resolving (#1808).
- A spawned subagent is created and claimed within about a second on an
  idle runtime, however long its parent's run has been. To find the spawn
  arguments, creating a child reloaded the parent's whole run, including
  every earlier child's transcript, one spawn at a time, and claiming it
  reloaded the parent's whole session. A long orchestrator's children waited
  minutes, and background spawns hit their 60 s unclaimed deadline (#1807).
- When the request deadline stops a configured CLI tool, its result shows the
  output captured so far, followed by the deadline, instead of only the
  deadline. A command stopped by its own timeout keeps the last part of its
  output, marked `[Showing last N of M bytes]`, instead of the first part (#1669).
- The isolated-workspace spawn tests now pass on Linux hosts. They check
  whether the host can enforce the WorkspaceWrite sandbox. Where it can't
  (Linux, until #1601 adds one), they assert that the runtime refuses a
  ReadWrite-bound request with the explicit "requires an enforceable
  WorkspaceWrite sandbox on this host" failure before any provider turn,
  tool call or child workspace (#1846).
- `read_transcript_terminal_flag_tracks_child_lifecycle` no longer
  intermittently sees a `pending` child. It now waits until the child's claim
  (`processing`) is durable before reading the transcript (#1847).
- A command whose CRLF output runs past the output limit no longer fails to
  record its result. The shown part keeps each line's `\r`, so it is exactly
  the start of the captured output (#1867).
- A bash call rejected by its command policy no longer becomes `running`
  first. The policy is checked before dispatch, and the call goes straight
  from `pending` to `failed` (`policyDenied`). The same check runs before
  `spawn_process` admits a background command. Tool calls settled before
  dispatch (policy rejection, pre-dispatch failure or cancellation) no longer
  record a made-up `started_at` or `latency_ms` (#1801).
- A CLI tool call outside its approved argv prefixes, and a `call_tool` or
  `describe_tool` call on an MCP service or tool this behavior did not select,
  no longer become `running` first: both policies are now checked before
  dispatch, so the call goes straight from `pending` to `failed`
  (`policyDenied`), including as a `spawn_process` target (#1893).
- A background subagent spawned on this runtime's own principal no longer
  fails after 60 seconds while it waits to be claimed; it stays queued and
  attached to its spawn. A cross-principal spawn that no host claims in time
  fails with the new `spawnUnclaimed` failure class instead of
  `serviceUnavailable`. Whichever deadline gives up on an unconfirmed child
  records a cancel intent in the same write, so a child that materializes or
  is claimed later is refused or interrupted instead of running unsupervised,
  and `list_subagents` reports such a spawn as `stopping` until its child has
  stopped (#1807).
- A spawn's cancel intent now refuses the claim only of the child its bridge
  receipt resolves through parent lineage and target principal, as the cancel
  mirror and acknowledgement already did. A pending request that names the
  bridge with another parent or principal is no longer interrupted by it
  (#1922).
- Desktop: starting or restarting the local agent from Local server settings,
  Add agent, or the menu bar no longer reports a runtime that is still
- Desktop: starting or restarting the local agent from Local server settings
  or the menu bar no longer reports a runtime that is still
  updating its data as a failure. It shows "Updating data…" and waits, and the
  menu bar's Restart Agent waits for the update instead of interrupting it
  (#1762).
- Desktop: Add agent no longer claims to create a second local agent under a
  new name while reusing the existing one. It reconnects this computer's
  local agent by its real name, reports success only once the agent is listed,
  and keeps the dialog open with the reason when that fails. First-run setup
  shows an existing home's agent name instead of an editable name it would
  ignore, and fails clearly rather than continuing under another name (#1615).
- Desktop: in a narrow window the session side panel and the fork notice take
  their turn with the shell's popovers, so opening one after the sync or
  context popover no longer stacks two dialogs (#1778).
- Desktop: stopping a request that has children no longer shows an
  "Interrupt requested" notification. Like a direct Stop, it shows
  "Stopping…" until the request is terminal and then the stopped notice;
  only a failure is announced, in plain language (#1616).
- Desktop: finished subagents keep their details in the session transcript,
  and workers spawned by earlier requests stay visible after a new message is
  sent. Rendered tool calls now name the request that issued them (#1784).
- Desktop: a model profile's context window can be raised again. The editor
  no longer sends the profile's own saved limits as the model's advertised
  facts, which made the saved value the ceiling; limits a backend does not
  advertise stay editable, bounded by an advertised maximum. The context meter
  shows the configured window as the runtime resolves it, and reports a window
  the runtime rejects instead of presenting it as in use (#1618).
- Desktop onboarding shows the recommended reasoning effort as a default that
  can be changed later; the selector sits with the other adjustable settings
  and says it applies to new requests (#1618).
- Desktop: a local agent's subagent sessions open with their messages and
  tool calls. The transcript was read under the desktop's own requester scope,
  but a subagent the agent spawns for itself is requested by the agent, so the
  read matched nothing; the agent's operator now reads such a session under
  its own scope (#1537).
- Desktop: a subagent session shows the parent work that spawned it, also
  after the parent moves on or completes. Its lineage is rooted at the exact
  request document its provenance names, through the agent-scoped lineage
  owner, instead of comparing that document id with a logical request id
  (#1834).
- A foreground `spawn_subagent` whose child is never confirmed no longer
  blocks its parent until the parent's own deadline. It carries the same
  unclaimed-spawn bound as a cross-principal spawn on every route; when the
  bound passes the parent's turn receives a non-retryable `spawn_unclaimed`
  result and the child is fenced (#1830).

## 0.19.0 - 2026-09-24

This release changes how conversations are stored. Earlier stores are not
carried forward: start from a fresh `~/.gents`, and update the desktop app and
every runtime you pair with to 0.19.0 together.

### Breaking

- Conversations use one canonical transcript: messages and output segments
  are immutable, append-only records with exact provider input, and tool calls
  keep their lifecycle state separately (#1571). Data from earlier versions is
  not migrated.
- The desktop compares the collection versions it replicates with an agent
  runtime's. It refuses to enroll with a runtime whose replicated collections
  differ, and its sync status shows "Update required", naming the differing
  collections, when the managed runtime it starts differs, instead of
  accepting messages the runtime can never receive. Versions whose replicated
  collections match stay compatible (#1122, #1729). Checks on remote-peer
  reconnect follow in a later release.
- A provider that goes silent no longer holds a request until its deadline.
  The new InferenceExecution `provider_idle_timeout_secs` (default 300s)
  bounds how long an attempt's provider connection may deliver no bytes,
  including the wait for response headers; expiry fails the attempt and
  follows the configured completion retry policy. Keepalives and thinking
  output count as activity. Queueing for a backend slot, tool execution and
  retry backoff are not bounded by it, and `stream_liveness_timeout_secs`
  now only sets the execution lease. The profile editor shows both fields
  (#1365, #1733).
- Live tests and evals choose their model endpoint from inference target files
  (`GENTS_EVAL_TARGET`). The old `GENTS_D4F_*` and provider environment
  variables are gone.
- A behavior set as default must be enabled. A stored config with a disabled
  default fails its next apply until you enable that behavior or choose
  another default (#1718).

### Added

- The desktop window can be as narrow as half of a 1440pt display. Navigation
  and side panels become menus and sheets at narrow widths (#1717).
- "Make default" enables the behavior and sets it as the default in one step.
- When the desktop finds a home an earlier version created, it says so and
  offers to back it up and start fresh (the default: the old home moves to a
  dated folder beside it), delete it and start fresh, or keep it and quit.
  Only the files a Gents runtime writes are moved or deleted, and the panel
  lists them first; other agents' homes, backups and your own files in
  `~/.gents` stay in place. `gents server` refuses such a store before
  writing its schema and exits with status 65 (67 for a store another,
  possibly newer, version extended), which systemd does not restart.
- `gents eval` measures a behavior against an eval definition pack. Each
  trial runs in a fresh embedded home against an inference target, grading is
  deterministic, and runs can be resumed. `gents eval init` interviews a model
  to draft, validate and optionally pilot a new definition pack.
- `gents optimization` runs prompt optimization jobs over eval runs. The
  promotion gates are modeled in Lean; the paired sign-flip permutation test
  they consult runs in Rust. A job is promotable only when its baseline pack
  matches the live configuration. Promotion publishes only if the frozen
  configuration is unchanged, and revert only if the promoted prompt is.
- Tools documents can set how much command output a completed call returns:
  `host.bash.max_output_chars` and `host.cli[].max_output_chars` bound stdout
  and stderr, each (UTF-8 bytes; default 16,000, allowed 1 to 1,000,000).
  Runtimes older than 0.19.0 reject documents that set them.

### Changed

- The README covers installing the desktop app. Build-from-source steps are in
  DEVELOPMENT.md.
- A backend rewrite no longer interrupts admission. Calls already running
  finish on the connection they started with, and new calls use the new one.
  Concurrency stays within `max_concurrent` across rewrites and outages
  (#1366, #897). Rotating only an API key now rebuilds the behavior's client.
- GitHub Releases attach the desktop installers and their checksums. CLI
  archives, install notes, debug symbols, build metrics, and desktop npm
  packages stay off the release page. The container image takes the Linux
  CLI from the release workflow's artifacts.
- The execution lease defaults to two minutes instead of 30, so crash recovery
  takes over sooner (#1626).
- The ChatGPT subscription advertises Codex client 0.157.0, which unlocks the
  GPT-6 models. New setups default to `gpt-6-astra` for the ChatGPT
  subscription, `claude-opus-5-5` for the Claude subscription, and `grok-4.7`
  for the Grok subscription.

### Fixed

- A tool that returns one line larger than the output limit shows a UTF-8-safe
  prefix or suffix instead of nothing.
- Desktop startup waits for a background agent that is still booting instead
  of failing, and shows how long it has waited. It fails when the service
  stops, when it keeps exiting (with the exit reason), or after five minutes,
  and then offers Try again, Restart agent, or continuing without it. Stop and
  Restart work while a start is waiting (#1607, #1609).
- On macOS, desktop startup detects that Gents still needs approval under
  Login Items & Extensions, explains what to allow, offers a button that opens
  that settings pane, and continues once Gents is allowed (#1608).
- Desktop status reports a background agent that exits a few seconds into
  boot as failed, with its exit reason, instead of waiting five minutes. On
  Linux, a unit systemd gave up on is reported with its exit cause, and Start
  clears its failed state (#1745).
- Two runtimes can no longer open one store: `gents server` and `gents init`
  hold an exclusive lock beside the data directory (`data.lock`). When another agent serves port 9191,
  setup, startup, Stop and Restart name its DID and home and say how to stop
  or move it; Stop and Restart of the desktop's own agent are never blocked by
  it. `gents server` for a non-default home warns when it takes port 9191
  without `--http-port` (#1746).
- On macOS, a start that launchd refuses before Gents is approved waits for
  approval and retries instead of failing. Approval revoked while the agent
  runs is shown on the agent screen, and after approval at launch the desktop
  starts an agent that is enabled at login with its reviewed access (#1748).
- Claude sign-in no longer discards a completed login when the runtime is not
  serving (#1614).
- "New Behaviour" is no longer stored before you save it (#1610). The code
  diff no longer marks every change as removed (#1617).
- `gents chat` shows when the agent is working, and keeps tool activity apart
  from answers (#1622).
- An admission rejection ends the request, so Codex clients no longer wait
  forever (#1637). Requests waiting in InputRequired are recovered (#1628).
  Steering input durability is proven again (#1627).
- First-run setup keeps each finished step visible with a one-line result and
  pauses on the completed list before moving on.
- Several test flakes and cancellation contracts are fixed (#1613, #1638,
  #1723, #1728).

### Security

- If you stored inline API keys under an earlier version, rotate them (#1394).

### Known issues

- A desktop build that isn't signed with the release identity can sit on
  "Starting the secure client…" instead of reporting that it can't read its
  keychain identity (#1739). Install the published release.

## 0.18.5 - 2026-09-22

### Added

- `gents cloud login --cloud <host>` signs this machine in to a gents cloud
  with a device code and stores the workspace token as an `OAuthCredential`.
- Self-config can preview a native graph proposal through the existing graph
  permission gate without publishing it.

### Fixed

- An AppImage desktop install copies its runtime to
  `~/.local/share/gents/desktop/runtime/gents` and runs the user service from
  that copy. Opening a newer AppImage refreshes the copy, and start or
  restart rewrites a stopped service definition so it does not keep a
  temporary `/tmp/.mount_*` path.
- Desktop startup treats a managed service as ready once it publishes its
  identity, instead of waiting out GraphQL probes that are still starting.
  On macOS the background item is attributed to Gents rather than the
  code-signing name.
- Admit a tool root that is a real descendant of the reviewed root, and reject
  sibling prefixes, traversal, and paths that escape the anchor.

## 0.18.4 - 2026-09-21

### Fixed

- Advertise live `tool_ceiling` and `tool_root` on `GET /status` so desktop
  start can match the initialized identity and reviewed host authority. 0.18.3
  omitted those fields and failed first-run and existing-home start with
  "native runtime readiness did not match".
- Continue an existing `~/.gents` home in desktop setup instead of presenting
  it as a brand-new agent.

### Changed

- GitHub Releases now ship only user-facing installers and CLI archives: macOS
  DMG, Linux `.deb`/AppImage, platform `gents-*.tar.gz` plus checksums and
  install notes. dSYM, build-metrics, and desktop npm tarballs remain workflow
  artifacts.

## 0.18.3 - 2026-09-18

### Fixed

- Verify Linux desktop sidecars through the canonical `gents version` command.

## 0.18.2 - 2026-09-18

### Changed

- Losslessly delta-encode witnessed request captures while preserving existing
  capture readability, reducing repeated transcript storage without a history
  rewrite.
- Reduce streaming progress and reasoning-preview volume, quiet idle runtime
  logging, and delegate managed runtime lifetime and logs to native user
  services.

### Fixed

- Restore signed macOS desktop packaging on release runners using Python 3.14.
- Include the vendored DefraDB Explorer assets in the Linux runtime image.

## 0.18.1 - 2026-09-18

### Added

- Embed the DefraDB Explorer: `gents serve` hosts the vendored embedded build
  at `/explorer/` on its HTTP listener (same-origin with the DefraDB API), and
  the desktop settings menu gains a Developer → DB Explorer option that opens
  it for the managed runtime in a dedicated window (bridge contract 7.10,
  `desktop_open_db_explorer`).

### Fixed

- Return the runtime control watcher to idle after a successful visible
  reconcile instead of polling the full configuration graph every second.
  Failed reloads and transient resolution errors continue to retry, and local
  operator configuration writes still hot-reload.

## 0.17.0 - 2026-09-11

### Changed

- Resolve runtime, CLI, desktop, and bundled-pack configuration through one
  canonical document model. `AgentSession` is the durable session, behaviors
  select context and inference profiles, tools own their nested settings, and
  tasks, triggers, schedules, and event sources share one desired-state owner.
- Remove the duplicate conversation, deployment, approval-hold, graph-config,
  validator, migration, and desktop configuration machinery superseded by the
  canonical owners. The full refactor removes more than 24,000 net lines.
- Keep the application/database boundary explicit: Gents selects authorized
  sessions and projects locally available documents; DefraDB owns delivery,
  reconnect catch-up, retries, and backpressure.

### Fixed

- Bound embedded transaction phases and route storage timeouts through the
  standard retry classifier without claiming ambiguous transactions committed.
- Converge hydration after failed or ambiguous delivery and terminal writes,
  with idempotent repeat delivery and durable periodic recovery instead of
  readiness heartbeats.
- Coalesce native document-change bursts, remove per-lease global scans, and
  keep sticky observer resync without event-drop amplification.
- Batch durable collection subscription changes and startup restoration while
  preserving Go-compatible DefraDB semantics. Failed live topic installation
  and removal now retry in-process from durable desired state.
- Scope pairing reconciliation wakes and skip redundant migration baselines,
  eliminating broad application replay and repeated startup work.

### Performance and validation

- Cover fresh and 2,500-revision enrollment, streaming, offline reopen, local
  transcript pagination, and independent database-to-observer projection in
  the canonical mobile integration suite.
- Verify all writes persist under a deterministic 32-writer hot-document load
  and that the next canonical write remains live.
- Measure clean client startup at 51-116 ms, collection subscription setup at
  3-16 ms, steady request delivery at 95-243 ms, and offline reply recovery at
  0.78-1.05 seconds, with no event-drop recovery in deterministic runs.
- Complete a fresh server, client, enrollment, real P2P, live inference, and
  client-visible conversation in 10.86 seconds against
  `GLM-5.3-Flash-NVFP4`.

### Upgrade

- Upgrade phone/desktop clients and agent runtimes together. Preserve stores,
  DIDs, identities, and enrollment state; do not wipe or re-pair installations.
  Mixed pre-0.17 canonical configuration models are not supported.

## 0.16.4 - 2026-09-09

### Fixed

- Deliver local chat commits through DefraDB's native replication path without
  a redundant application gossip rebroadcast.
- Flush streaming responses on a 100 ms deadline, persist the first update
  immediately, and keep retry wakeups out of document-change metrics.
- Drive observer refreshes from database changes and project the foreground
  session directly, avoiding periodic full-session polling and reloads.
- Track the live selected session across route changes and remove redundant
  startup schema, migration, and subscription work.
- Use the merged DefraDB and Regolith releases that provide native catch-up,
  backpressure, and current Iroh transport behavior.
- Route discovered-model catalog updates through the canonical committed-write
  owner instead of the read-only GraphQL helper.

### Validation

- Cover clean and aged pairing, foreground delivery, offline recovery,
  transcript convergence, and local pagination in the canonical enrollment
  integration suite, including hard local latency budgets.

### Upgrade

- Upgrade phone/desktop clients and runtimes together while preserving stores,
  identities, and enrollment state. Mixed historical wire protocols remain
  unsupported.

## 0.16.2 - 2026-09-08

### Fixed

- Let DefraDB own durable reconnect recovery and immediate replication wakeups;
  remove redundant application-wide replay and unchanged readiness heartbeats.
- Batch deep-history merge writes and remove the extra pre-send delay.
- Preserve HTTP transaction-conflict retries using DefraDB's own classifier.
- Verify fresh and aged enrollment, completed conversations, offline reply
  recovery, transcript continuity, and local pagination with canonical tests.

### Upgrade

- Upgrade phone/desktop clients and runtimes together. The updated DefraDB
  dependency uses multiplexed Iroh; mixed old/new protocol peers are not
  supported. Preserve existing stores, identities, and enrollment state.

## 0.16.1 - 2026-09-07

### Fixed

- Enrollment data-plane routes honor the `client-to-runtime` /
  `runtime-to-client` suffix so phone and desktop chat requests reach the
  runtime. Unsuffixed enrollment base routes still default to
  runtime-to-client.
- Consumption clients keep last-known-good behavior readiness when the
  local replica of `AgentBehaviorReadiness` is older than 45s, instead of
  treating lease lag as "the agent is gone." Local host runtimes still
  fail closed.
- Pending enrollment copy is "Waiting for pairing request acceptance",
  and Add Agent stays available while a request is outstanding. Enrolled
  peers use the advertised agent name instead of "Enrolled Agent."
- Default behavior for chat no longer requires a gossiped
  `AgentPrincipal`; the principal stays on the node.
- iOS builds compile the grok shim (`O_NOFOLLOW`) and auto-start a fresh
  mobile client so enrollment can run.

## 0.16.0 - 2026-09-07

### Added

- Claude Max / Claude.ai subscription backend: native Anthropic Messages HTTP
  wire, first-party `gents claude-login` PKCE, credential-expiry health probe,
  and `discover-models --write` (#1398, #1399, #1400).
- Desktop bridge 6.2: `MCPServiceHealthView.displayState` (`healthy | stale |
  unreachable`) is the only MCP health classification; the desktop's
  synthetic `stuck` state is removed.

### Breaking changes

- `AgentRequest.status` is removed; `lifecycle_state` is the only request
  state column and `gents_protocol::request_lifecycle::RequestLifecycleState`
  is its only owner (#1330). The pre-claim `workspace_binding_pending` status
  is now the lifecycle state `workspaceBindingPending`. `AgentRequest` is a
  client-authored collection that evolves only by baseline re-pin, so
  existing stores fail `ensure_migrations` with `UnknownLineage` for
  `AgentRequest` after upgrading and must be reset or export/imported; there
  is deliberately no migration step.
- Desktop bridge contract 5.2 -> 6.0: `SubagentNodeView`, `TaskRunResult`,
  and `TaskRunSummaryView` lose their request `status` field. Clients on an
  older contract are rejected.
- CLI JSON output drops the duplicate request `status` fields
  (`SubagentTreeNode.status`, `SessionHistoryRow.latest_request_status`,
  `RequestShowHeader.status`, `ChildRequestView.status`,
  `GraphRunRequestView.status`); read `lifecycle_state` instead.
- External projections expose request state once in their native vocabulary:
  OpenAI-Codex request items drop `lifecycle_state` (keep `status`), ATIF
  request extras drop `status` (keep `lifecycle_state`), and Amy trace records
  drop `request_lifecycle_state` (keep `request_status`). Session-history rows
  rename session `status` to `session_status` and keep request state separately
  as `latest_request_lifecycle_state`.

### Fixed

- Config documents are validated by one owner regardless of write path;
  `gents config behavior set` now rejects unknown backends, models,
  tool selections and profiles.
- `/healthz` and `gents fleet-slots` now report backends the local prober has
  vetoed as degraded/not accepting, matching admission.
- `Goal.tokens_used` now reports the charged total (input incl. cached +
  output), matching the request ledger; `/self` utilization is measured
  against the effective input budget.
- A backend whose API-key environment variable is unset now fails loudly on
  every path (previously the probers silently attempted unauthenticated calls).

## 0.15.0 - 2026-09-01

### Breaking changes

- Advance the Rust and npm desktop package train together to 0.15.0 and the
  desktop bridge contract from 1.5 to 4.0.
- Replace the retired Lark/RocksDB storage backends with Regolith through the
  DefraDB v0.19.0 cutover. Existing legacy data directories are rejected at
  startup; reset runtime state, or use Gents v0.14.0 to export data first.
- Remove legacy bearer pairing, local mobile-runtime request creation, and
  unsigned authority paths. Enrollment, routing, readiness, and mobile
  requests now require authenticated runtime-owned state (#1310-#1313).

### Mobile authority and hydration

- Bind enrollment signatures, leases, revocation, replay protection, and
  generation changes to the final authority boundary, and prevent offline or
  accumulated authorizations from starving an active enrollment (#1312).
- Make the runtime the sole readiness authority and require requester-bound,
  terminally complete two-node hydration with explicit ordering and counts
  before the desktop projects success (#1310, #1311).
- Tag and authenticate every request source, remove the mobile local-runtime
  path, and replace compatibility pairing UI with status-based enrollment
  controls and actionable hold diagnostics (#1313).

### Runtime, research, and reliability

- Add the web deep-research graph pack, external dependency projection, live
  qualification harness, and the open-source research gateway integration
  (#1277, #1294, #1296).
- Harden Ethereum wallet submission and mobile first-run, idle hydration, and
  viewport ownership behavior (#1282, #1283, #1297, #1309).
- Evaluate readiness freshness against an injected observation clock so stale
  state still fails closed without making deterministic CLI tests wall-clock
  dependent (#1317).

### Dependencies

- Upgrade every DefraDB crate to the v0.19.0 tag (`03e1035f`), adopt Regolith
  as the sole durable backend, require transport-routable gossip origins, and
  enable verified post-merge rebroadcast for Gents' multi-hop deployments.

## 0.14.0 - 2026-08-28

### Bridge contract

- Advance the Rust and npm desktop package train together to 0.14.0 and the
  additive desktop bridge contract from 1.3 to 1.5.
- Add owner-scoped mailbox commands plus truthful session hydration and
  global sync-health projections, including explicit progress, stalled, and
  schema-skew evidence for mobile clients (#1205, #1248-#1252).

### Mobile and desktop

- Move transcript projection into bounded database queries and preserve
  request-owned session hydration across reconnects and app backgrounding
  (#1212, #1248-#1252).
- Bind iOS bearer readiness and issuer records to stable endpoint identity,
  and harden the native readiness acceptance harness (#1235-#1237).
- Publish a development-signed arm64 iOS IPA for registered-device testing
  alongside the CLI and desktop package artifacts.

### Runtime, graphs, and CLI

- Add the Lean-fenced graph execution contract, immutable graph runs, bundled
  code-review package, and graph quickstart (#1225-#1230).
- Share desired-state application through the runtime, lengthen long-running
  agent deadlines, and reject liveness windows that cannot expire before the
  request deadline (#1219, #1240, #1264).
- Hydrate materialized `response show` output consistently with wait/chat and
  scope Codex shim skill toggles to the bound agent (#1242, #1260).

### Reliability and maintainability

- Fail closed on occupied or ambiguous server ports, synchronize runtime and
  bridge readiness on durable events, and route flaky fixture writes through
  bounded transaction-conflict retry (#1243, #1253, #1254, #1257-#1259).
- Split the Codex shim, owned completion loop, desired-state validator, bearer
  pairing, and P2P reconciliation into domain-focused production and test
  modules while preserving their public and observability contracts.
- Retire stale Operations-drawer journeys and replace blind background-tool
  polling with event-backed terminal-state diagnostics (#1241, #1268).

### Dependencies

- Advance DefraDB to `81ff3cee`, including upstream schema relation/default,
  query ordering/join, P2P replay-marker, filtered truncate, and embedded HTTP
  schema-operation fixes.

## 0.13.0 - 2026-08-25

### Bridge contract

- Advance the Rust and npm desktop package train together to 0.13.0 and the
  desktop bridge contract from 0.9 to 1.3.
- Make client-authored requests the sole session creation path, removing the
  `desktop_session_fork` projection, and add revisioned live-session deltas,
  bounded transcript-page evidence, exact-total markers, and observer merge
  counters (#1160, #1154, #1203).

### Mobile and desktop

- Add request-owned remote session hydration with explicit pending, stalled,
  schema-skew, and terminal states; keep recovery truthful across mobile
  backgrounding and reconnects (#1154).
- Bound long-session work at the database query, bridge payload, and React
  rendering seams: query transcript pages at the tip and backward cursor,
  preserve tool-call boundaries, coalesce live response updates, and avoid
  remounting previously rendered rows (#1184, #1185, #1203).
- Centralize reliable multi-server pairing and replace repeated full-store
  replication scans with explicit document-set replay (#1186).

### Runtime and formal foundation

- Add Lean-fenced isolated workspaces, callback planning and execution,
  request-scoped tool roots, frozen instruction provenance, and explicit
  cleanup receipts for agent-owned workspace lifecycles (#1164-#1174).
- Publish the graph pipeline foundation, pure intent compiler, task-backed
  graph routes, and bounded graph tool surface (#1190-#1193).
- Discover live `AGENTS.md` instructions for unbound requests and tighten the
  graph-native defending-code review pack (#1173).

### CLI, testing, and reliability

- Keep explicit transport log filters intact and expand live pairing,
  hydration, pagination, and inference acceptance coverage (#1188, #1154,
  #1203).
- Add repeatable mobile interaction artifacts and structural budgets while
  keeping noisy wall-clock measurements report-only (#1203).

### Dependencies

- Advance DefraDB to `54b629b1`, including explicit document-set P2P replay;
  this revision is the direct child of the current DefraDB `main` head.

## 0.12.0 - 2026-08-20

### Bridge contract

- Keep the additive desktop bridge contract at 0.9 and advance the Rust and
  npm desktop package train together to 0.12.0.

### P2P and mobile

- Make mobile pairing converge across reconnects, layered filters, reverse
  pairings, and repeated reconcile passes; close fleet convergence
  amplification and pin DefraDB's merged replication-ownership fix (#1145,
  #1156, #1157).
- Eagerly replicate the requester-scoped session index to paired mobile peers
  and retry index synchronization from the P2P supervisor (#1141, #1148).
- Clarify mobile configuration back-navigation and skip disabled P2P metrics
  polling (#1146, #1130).

### Runtime and formal foundation

- Add correlated event-trigger fan-in, reliable background subagent
  continuations, and an optional native LSP tool for coding behaviors (#1113,
  #1117, #1115).
- Unify durable descendant authorization and projections, bound terminal
  GraphQL persistence retries, and centralize GraphQL validation and run
  provenance (#1124, #1132, #1136).
- Add bounded datastore query surfaces and keep client-authored conversation
  collections compatible with fresh stores (#1125, #1151, #1155).

### Agents, demos, and tooling

- Add the repository review harness plus executable maintenance, security-scan,
  and live code-review demo surfaces (#1121, #1135, #1151, #1155).
- Replace cluster triage labels with program milestones and enforce roadmap
  horizons through the issue-hygiene automation (#1107).

### Build and reliability

- Replace RocksDB with Lark, narrow DefraDB feature consumption, and improve
  release build attribution and artifact measurement (#1101, #1109, #1119).
- Consolidate integration-test binaries, make live gates explicit, and repair
  the post-merge conformance and migration fences (#1140, #1149, #1150).

### Dependencies

- Advance DefraDB to the ownership-corrected `f928b300` revision.

## 0.11.0 - 2026-08-11

### Bridge contract

- Advance the additive desktop bridge contract from 0.5 to 0.9: Grok OAuth
  login, managed local-server lifecycle and tray events, and provider-account
  inventory/disconnect controls (#973, #1013, #1089).
- Advance the Rust and npm desktop package train together to 0.11.0.

### Runtime and formal foundation

- Make schema provenance and signing DefraDB-native, and persist the exact
  rendered provider request before send (#1087, #1059).
- Add deterministic inference seeds and request-wide token budgets (#1062).
- Extend the Lean-fenced runtime foundation across prompt assembly, compaction,
  admission slot accounting, tool-call CAS transitions, recovery, and
  background/subagent lifecycle convergence (#999, #998, #1007, #1006).
- Align durable tool outcomes across timeline projections and add
  Harbor-compatible ATIF trace export (#1095, #1098, #988).

### Agents, configuration, and automation

- Add persona request flows, reusable directory persona and inference-profile
  catalogs, and safer self-configuration ergonomics (#1028, #1014, #1050,
  #1052, #1056, #1057).
- Add document-driven EventTrigger graph experiments and capture consumers
  for persisted runtime facts (#1081, #1080).

### Providers, CLI, and desktop

- Add Grok/xAI subscription OAuth across the runtime, CLI, and desktop (#973,
  #974), plus provider-account settings and disconnect controls (#1089).
- Make local desktop agent onboarding optional and add managed-server controls
  (#1013).
- Align CLI initialization and lineage behavior with signed provenance, while
  retaining compatibility with older provenance JSON (#1094, #1092).

### Build and reliability

- Split and cache Rust CI workloads, slim the CLI dependency graph, and add
  release dependency/binary metrics (#1011, #1024, #1097).
- Favor faster local and release builds with non-LTO profiles and parallel code
  generation; harden runtime cancellation, bridge reconciliation, and
  resource-contended conformance startup (#1097).

### Dependencies

- Advance DefraDB to v0.18.0 (`61e429fc`).

## 0.10.1 - 2026-07-30

### Dependencies

- Advance DefraDB to v0.17.4 (`f9e21c68`), following the v0.17.3 pin from #972.

### Runtime and reliability

- Stabilize mobile chat and stop synthetic agent turns (#930).
- Complete native backgrounding for subagents and tools with real GLM E2E (#937, #945).
- Fix machine pairing replicator install: `source_did` must be `@immutable` (#939).
- Hard-fail materialize + restore post-migration CI gates; complete and pin the
  runtime migration baseline catalog (#947, #949).

### Cleanup

- Integration cleanup pass for runtime, desktop, CLI, and tests (#970, #971).
- Clippy and harness hygiene for trigger tests (#961).

## 0.10.0 - 2026-07-29

### Bridge contract

- 0.5 (additive): merged #871 inference onboarding —
  `desktop_probe_inference_endpoint`, `desktop_codex_login`, and
  `desktop_codex_login_cancel` under `config-write`; new one-shot
  `desktop://codex-login-url` event.
- Inference onboarding request, response, and login-URL event payloads now come
  from generated Rust bindings instead of handwritten TypeScript mirrors.
- Local runtime initialization/reset is serialized with client start/shutdown
  and rejects storage mutation while a client is live.

### Runtime reliability

- Request interrupt latches use the standard bounded DefraDB
  transaction-conflict retry, eliminating an observed cascade-conformance flake.

### Bridge contract 0.4

- Additive: `Pairing` error code; fingerprint permission inventory aligned with
  grantable `[[set]]` entries (`core`, `client-lifecycle`, bundles).
- `BridgeConfig::default().snapshot_grants` is **fail-closed** `core_only()`.
- Documented v1 process-wide snapshot grant model (not per-caller ACL).

### Bridge contract 0.3

- Additive: structured `BridgeError` on command error paths; `SnapshotGrants`
  projection at the snapshot builder seam; `native-e2e` cargo feature.
- Command failures now serialize as `{ code, message, retryable }`; the client
  accepts both structured errors and legacy bare strings during migration.
- `RenderedTimelineItem` variant fields now serialize in camelCase, repairing
  the latent Rust/frontend mismatch (`itemKey`, not `item_key`).
- Breaking for pre-package bridge consumers: `desktop_peer_status_fetch`
  accepts a saved `peerId`, not an arbitrary `serverAddress`; arbitrary-address
  probing is restricted to the fleet-admin command.
- See prior entries for 0.2 (`desktop_bridge_contract`, address probe, and the
  saved-peer status lookup).

### Packages

- New npm workspace packages, distributed as GitHub Release tarballs:
  - `@source-inc/gents-desktop-client` — typed transport, shared store, errors, testing
  - `@source-inc/gents-desktop-ui` — accessible shared primitives
  - `@source-inc/gents-desktop-chat` — chat projection, components, and styles
  - `@source-inc/gents-desktop-fleet` — discovery, pairing, health, and peer UI
  - `@source-inc/gents-desktop-operations` — rail, holds, health, lineage, traces
  - `@source-inc/gents-desktop-tokens` — semantic CSS tokens
- Fixture host `apps/fixture-host` consumes all packages, renders bridge session
  snapshots, and registers a file-backed domain operations tab without
  `runtime-admin`. It proves package/plugin composition; the automated two-node
  Amygdala journey remains downstream evidence.
- Tag releases attach clean-install-verified npm tarballs to the GitHub Release;
  downstreams pin those assets exactly.

### Downstream update workflow

1. Bump the git tag pin for `gents-desktop-bridge` and npm pins to the same `vX.Y.Z`.
2. Read the **Bridge contract** section for additive vs breaking diffs.
3. Run contract + e2e + visual gates (fixture host is the template).
4. Merge.

## Compatibility matrix

| Tag        | Bridge crate | npm packages | contract_version | Notes                                         |
| ---------- | ------------ | ------------ | ---------------- | --------------------------------------------- |
| v0.16.0    | 0.16.0       | 0.16.0       | 6.3              | Claude subscription backend; packs catalog; write owner |
| v0.15.0    | 0.15.0       | 0.15.0       | 4.0              | Authenticated mobile authority; Regolith; DefraDB v0.19.0 |
| v0.14.0    | 0.14.0       | 0.14.0       | 1.5              | Mobile sync health, graph review, clarity refactors; DefraDB `81ff3cee` |
| v0.13.0    | 0.13.0       | 0.13.0       | 1.3              | Hydration, bounded mobile transcripts, graph pipeline; DefraDB `54b629b1` |
| v0.12.0    | 0.12.0       | 0.12.0       | 0.9              | Mobile pairing convergence; eager session index; DefraDB `f928b300` |
| v0.11.0    | 0.11.0       | 0.11.0       | 0.9              | DefraDB v0.18.0; signed provenance and build metrics |
| v0.10.1    | 0.10.1       | 0.10.1       | 0.5              | DefraDB v0.17.4; mobile/subagent/migration fixes |
| v0.10.0    | 0.10.0       | 0.10.0       | 0.5              | Reusable desktop packages implemented in #878 |

## 0.8.0

Baseline before reusable package extraction (pre-#877 implementation).
