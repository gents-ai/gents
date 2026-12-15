import Proofs.Conformance.ContractTypes

/-!
The coverage ledger. Every family the snapshot emits is replayed by exactly one
native test, which the consumer scan in `gents-lean-vocab` finds from the
family's snapshot key; a consumed family has no entry here. The ledger lists
only what no test consumes: `boundaries`, facts about the database, operating
system, host, provider or WASM guest that no Gents test observes, each with its
reason; and `openFamilies`, emitted families that have no consumer.
-/

namespace Conformance.Contracts

inductive Surface where
  | agentFacing
  | operatorCli
  | operatorUi
  | api
  | runtimeInternal
  deriving Repr, DecidableEq

def Surface.toString : Surface → String
  | Surface.agentFacing => "agentFacing"
  | Surface.operatorCli => "operatorCli"
  | Surface.operatorUi => "operatorUi"
  | Surface.api => "api"
  | Surface.runtimeInternal => "runtimeInternal"

def Surface.toJson (surface : Surface) : String :=
  jsonString surface.toString

/-- An unconsumed coverage item that stays unconsumed: a name beginning
`boundary.` is a premise about something outside Gents; any other name is an
emitted family whose cases only such a premise decides. -/
structure Boundary where
  name : String
  reason : String
  deriving Repr

def Boundary.toJson (boundary : Boundary) : String :=
  "{"
    ++ "\"name\":" ++ jsonString boundary.name ++ ","
    ++ "\"reason\":" ++ jsonString boundary.reason
    ++ "}"

def boundaries : List Boundary :=
  [ { name := "boundary.backend-health.admission-freshness"
    , reason := "A successful models-endpoint probe shows only that the provider's endpoint answered; whether its other operations work, whether it stays reachable and whether every replica is fresh are the provider's. A probe that times out while a call admitted to the backend receives response items supplies no health event (`Proofs.BackendHealth.probeEvent`): the premise is that a backend streaming an answer is serving even when its models endpoint is slow, which `a_busy_backend_whose_models_probes_time_out_stays_routable` evidences for a backend whose models endpoint is held while it streams." }
  , { name := "boundary.command-policy.declared-effects"
    , reason := "Where a kernel profile contains a read-only command, what an allowlisted binary does with accepted arguments decides only whether it starts (`CommandPolicy.read_only_effects_are_bounded_by_the_read_only_profile`). A host with no sandbox backend runs every read-only command under its validators and launch options alone (`CommandPolicy.read_only_without_a_backend_has_no_kernel_profile`), and nothing there excludes the credential namespace, which only a profile enforces (`CommandPolicy.contained_commands_protect_credentials`). There the premise is that an allowlisted binary given accepted arguments and the launch options only reads, and reaches the network only as `curl` and `tailscale`; `read_only_launch_options_stop_configured_programs_and_writes` evidences git starting no configured fsmonitor hook, external diff or textconv filter, sed refusing a writing script and curl refusing a non-HTTP scheme. It does not cover a git filter driver that `.gitattributes` names, which `git diff` and `git status` start; configuration the user owns, such as `~/.curlrc` and git's global and system configuration; an option spelling a binary version accepts that the validator does not know; and commands a configured allowed prefix admits beyond the allowlist. Read-only mode starts no language server (`Lsp.read_only_runs_no_server`); other modes run one under their own sandbox (`Lsp.serverSandbox`), and unrestricted commands with the authority the user granted." }
  , { name := "boundary.command-policy.kernel-sandbox"
    , reason := "The host kernel enforces the sandbox profile the command policy selects — Seatbelt on macOS and Landlock plus Seccomp-BPF on Linux (ABI v1+ for filesystem containment and credential exclusion, ABI v4+ plus Seccomp-BPF AF_INET/AF_INET6 denial for offline network containment, and ABI v6+ for cross-sandbox signal scoping where available) — and every process the command starts inherits it; a host with no sandbox backend refuses workspace and artifact commands and a write workspace binding. `workspace_write_bash_contains_writes_to_tool_root` and `artifact_managed_command_enforces_source_inode_and_network_boundaries` evidence writes outside the writable root refused; `command_isolation_seatbelt_matches_lean` protected credentials under every profile, refused network and the read-only profile's refused write; `read_only_bash_cannot_read_a_protected_credential` a credential read refused through the read-only tool; `read_only_profile_refuses_writes_the_command_and_its_children_attempt` the writes of sed's `w` command, curl's cookie jar, header dump, trace, libcurl source and output files, a `git grep -O` program, a configured fsmonitor hook and external diff, and a spawned shell refused; `read_only_bash_git_runs_under_the_read_only_profile` a git clean filter's write refused through the read-only tool; and `read_only_profile_keeps_non_readers_offline_and_outside_processes_unsignalled` and `workspace_write_bash_cannot_signal_a_process_outside_its_sandbox` connections and signals to processes the command did not start refused. A system service the command reaches over Mach IPC on macOS, or cross-process signaling on Linux kernels below Landlock ABI v6, acts outside the kernel profile." }
  , { name := "boundary.count-carrier.non-null-id"
    , reason := "DefraDB refuses a non-null ID field declaration, so no count carrier of that schema is ever stored; `defradb_refuses_a_non_null_id_count_carrier` evidences the refusal." }
  , { name := "boundary.event-delivery.fair-substrate"
    , reason := "Delivery liveness assumes the database and the host scheduler eventually run every rescan and handler; scheduler fairness is not a property a finite trace can show." }
  , { name := "boundary.mcp-retry.declared-idempotency"
    , reason := "Whether an MCP tool that advertises `readOnlyHint: true` or `idempotentHint: true` actually has no duplicate side effects when replayed with identical arguments after a dropped transport is a property of the remote MCP server; Gents trusts the declared annotations only when explicitly positive and fails closed when annotations are absent or `idempotentHint` is false (`ToolExecution.McpRetry.classifyAnnotations`, `ToolExecution.McpRetry.uncertain_effect_retries_only_when_replay_safe`)." }
  , { name := "boundary.model.nat-typed-ids-time"
    , reason := "Models represent identifiers and times as natural numbers: native identifiers are taken as unique and faithfully parsed, and the clocks of different hosts are not assumed to agree." }
  , { name := "boundary.p2p-backpressure.queued-admission"
    , reason := "DefraDB retains gossip heads that exceed inbound admission limits within its deferral budget and revisits them as pending DAG slots free. Upstream requirement defra.p2p.gossip_admission and the GossipAdmission TLA+ model own this behavior. In defradb.rs, refused_gossip_heads_are_kept_durably_and_promoted_when_a_slot_frees observes refusal and promotion at a full per-peer quota, a_gossip_burst_over_the_admission_limits_loses_no_document checks delivery of a burst larger than both the rate and pending-DAG budgets, and a_gossip_head_past_the_deferral_budget_is_reported checks the drop report once the durable budget is exhausted. Request/reply pushes refused at capacity remain the sender's obligation, which fan_in_pushlog_admission_no_silent_divergence checks while the durable retry ladder makes progress." }
  , { name := "boundary.p2p-backpressure.acknowledged-pending-heads"
    , reason := "DefraDB owns the durable pending-head obligation from the success acknowledgement until merge or replacement by a head that covers it. The P2PDelivery and PendingDagRestart TLA+ models check obligation ownership across restarts. In defradb.rs, persist_failure_nacks_the_push_and_keeps_nothing_registered checks failed persistence, complete_at_arrival_head_is_durable_before_ack_and_restart and sibling_heads_from_one_sender_are_both_durable check restoration in a fresh sync manager, and the p2p_admission_restart scenario hub_restart_recovers_success_acked_pending_dags checks recovery of the acknowledged root on a reopened store." }
  , { name := "boundary.p2p-backpressure.stalled-block-fetch"
    , reason := "DefraDB bounds the fetch work that holds a receiver slot, then schedules another attempt if the head remains pending. Its P2PDelivery TLA+ model checks slot release on a stalled fetch. In defradb.rs, a_root_acked_after_restart_takes_the_first_slot_a_stalled_catch_up_frees checks that an unresponsive provider cannot keep its receiver fetch slot across retry backoff. The PINC transport uses rooted block sync. Its inbound stream test a_stream_that_stalls_inside_its_length_is_stopped checks that a peer that stops sending a frame is reset at the idle deadline." }
  , { name := "boundary.plugin-data.transaction"
    , reason := "DefraDB enforces a unique index at commit: of two concurrent transactions that insert the same unique key, one commits and the other is refused; `defradb_unique_index_refuses_a_concurrent_duplicate_insert` evidences it." }
  , { name := "boundary.plugin-job.guest-determinism"
    , reason := "The WASM guest supplies its step function, output schema and resume bookkeeping; core takes the guest's behaviour as given and does not establish its determinism." }
  , { name := "boundary.plugin-job.single-step-driver"
    , reason := "A node's store admits one runtime process at a time through an operating-system advisory lock, which in-process plugin job step coalescing relies on; `a_second_holder_cannot_lock_a_store` evidences the lock." }
  , { name := "boundary.prompt-assembly.service-tier"
    , reason := "Whether a provider account and model accept a requested service tier, and the speed delivered, are the provider's; conformance checks only which carriers Gents sends a tier to." }
  , { name := "boundary.rendered-capture.key-encoding-injectivity"
    , reason := "The durable capture key is the SHA-256 digest of a canonical JSON array of the identity tuple, so distinct tuples have distinct keys while SHA-256 is collision-free." }
  , { name := "boundary.schema-view.native-view-handler"
    , reason := "DefraDB's own HTTP handlers create a view (`POST /api/v0/view`), patch a collection (`PATCH /api/v0/collections`) and activate a collection version (`POST /api/v0/collections/default`), alone or inside a transaction the caller commits, for any caller that reaches the served node holding the `view-add` or `patch-collection` node permission, without consulting `SchemaView.refusal` or `SchemaView.changeRefusal` and without the node's schema-change gate. Gents decides only what its store owner creates, patches or activates (`ConfigAccess::add_schema_view`, `patch_collection_schema`, `activate_collection_version`), and that owner over HTTP reaches these same routes, its decision and its publication being separate requests. Enforcing the rule where DefraDB installs a definition is an upstream defradb.rs change." }
  , { name := "boundary.schema-view.copy-snapshot"
    , reason := "DefraDB builds a materialized view's cache and bootstraps a downsample after the view's definitions commit, from the collections active at that later moment (`add_view`, `build_view_cache`), and a later refresh rebuilds the cache the same way. `SchemaView.refusal` and `SchemaView.changeRefusal` decide over the definitions read before the create, patch or activation runs. The store owner's embedded access holds the node's schema-change gate from that decision until DefraDB has published the change and built the copy (`tla/SchemaViewAdmission.tla`), so no create, patch or activation of that owner on the node lands in between. A change published outside the gate does: a direct call to DefraDB's own handlers (`boundary.schema-view.native-view-handler`), which the store owner's HTTP access also is, or a native refresh after a later such change. Copying from the admitted versions, or revalidating under a fence that covers the copy, is an upstream defradb.rs change." }
  , { name := "boundary.storage.observation-daemon-visible"
    , reason := "Models take a mutation's outcome from DefraDB's answer rather than modelling its commit algorithm: an acknowledged commit reads back, and a typed refusal (a conflict, a unique-index violation, a validation error) leaves nothing, which `defradb_unique_index_refuses_a_concurrent_duplicate_insert` evidences; an I/O or transport failure leaves the commit indeterminate, and Gents treats it as unknown and never repeats it (`TransactionReplay.clientMayRepeat`, `Configuration.clientSignedWriteMayRetry`)." }
  , { name := "boundary.tool-policy.path-namespace"
    , reason := "Gents opens a root by its path when an operation starts (the tool root, a directory or file an operator names to the CLI, the store and the home) and resolves everything beneath it through directory handles (`PathNamespace`): the kernel looks one name up in the directory a handle refers to without following a link there, and a held handle keeps naming its directory when that directory is renamed, so a concurrent swap cannot redirect an operation out of the root. The native file tools, pack authoring (scaffold, add, export, check, build, test, verify), pack installation from a path, the store's extraction, skill import, UX lint and preview, and configuration discovery act through held handles, and tree operations (walk, remove, copy, stage-then-rename) act on each entry relative to the held directory that listed it (`tree_walk_holds_only_handles_beneath_the_root`); `the_kernel_resolves_one_component_beneath_a_held_directory_without_following_it` evidences the premise. Outside that: a change to a root's own path or its ancestors, an object another process moves out of a root after an operation reached it, and programs Gents runs that resolve paths themselves: the commands an Agent runs (their working directory), language servers (document URIs), the sandboxed plugin builder, whose Afterburner package load and compile (`afterburner_build::load_and_validate`, `dispatch_compile`) and toolchains read the staged source and write the artifact by path, confined by the command sandbox to the tool root; and the WASI plugin host, which preopens a folder bound to a plugin by its path once `BoundDir::recheck` and the approval recheck have compared it with the path consent named, because Afterburner's `WasiCommandOpts::preopen_ro` and `preopen_rw` take only a path." }
  , { name := "boundary.trigger.dispatch-source-delivery"
    , reason := "DefraDB change notifications and subscription events can be delayed, dropped or redelivered, and host schedule ticks can be late or missed. `generated_event_source_convergence_reaches_fixed_point` evidences a dropped notification delivered once by the next rescan and a redelivered or late one delivering nothing, and `schedule_cursor_advances_as_the_cadence_model` a late tick catching up or skipping missed occurrences as the cadence decides." }
  ]

/-- Each name is an emitted family that no native test consumes. The consumer
scan refuses a family missing from this list and a name here that a test
consumes, so the list only shrinks: a new family arrives with its consumer. -/
def openFamilies : List String := []

/-- A surface a feature reaches, and the consumed family whose replaying test
evidences it. -/
structure SurfaceEvidence where
  surface : Surface
  family : String
  deriving Repr

def SurfaceEvidence.toJson (evidence : SurfaceEvidence) : String :=
  "{"
    ++ "\"surface\":" ++ Surface.toJson evidence.surface ++ ","
    ++ "\"family\":" ++ jsonString evidence.family
    ++ "}"

structure FeatureSurfaceRequirement where
  feature : String
  required : List SurfaceEvidence
  deriving Repr

def FeatureSurfaceRequirement.toJson (req : FeatureSurfaceRequirement) : String :=
  "{"
    ++ "\"feature\":" ++ jsonString req.feature ++ ","
    ++ "\"required\":" ++ jsonArray (req.required.map SurfaceEvidence.toJson)
    ++ "}"

def featureSurfaceRequirements : List FeatureSurfaceRequirement :=
  [ { feature := "request-lifecycle"
    , required :=
        [ ⟨Surface.agentFacing, "request_state_terminal"⟩
        , ⟨Surface.runtimeInternal, "request_state_vocabulary"⟩
        , ⟨Surface.operatorUi, "client_shell_contracts_desktop"⟩
        ]
    }
  , { feature := "request-execution-lease"
    , required :=
        [ ⟨Surface.agentFacing, "request_execution_lease_contracts_provider_eof"⟩
        , ⟨Surface.runtimeInternal, "request_execution_lease_contracts_provider_eof"⟩
        ]
    }
  , { feature := "process-lifecycle"
    , required :=
        [ ⟨Surface.runtimeInternal, "process_state_vocabulary"⟩
        ]
    }
  , { feature := "inference-call"
    , required :=
        [ ⟨Surface.runtimeInternal, "inference_call_state_vocabulary"⟩
        ]
    }
  , { feature := "completion-retry"
    , required :=
        [ ⟨Surface.agentFacing, "count_carrier_value"⟩
        , ⟨Surface.runtimeInternal, "count_carrier_value"⟩
        ]
    }
  , { feature := "account-rotation"
    , required :=
        [ ⟨Surface.runtimeInternal, "account_rotation_contracts_selection"⟩
        ]
    }
  , { feature := "tool-call"
    , required :=
        [ ⟨Surface.agentFacing, "tool_execution_tool_call_state_vocabulary"⟩
        , ⟨Surface.runtimeInternal, "tool_execution_tool_call_state_terminal"⟩
        ]
    }
  , { feature := "composed-invariants"
    , required :=
        [ ⟨Surface.runtimeInternal, "composed_termination_linked"⟩
        ]
    }
  , { feature := "managed-exec"
    , required :=
        [ ⟨Surface.agentFacing, "contracts_managed_exec_liveness_exec"⟩
        ]
    }
  , { feature := "task-hooks"
    , required :=
        [ ⟨Surface.runtimeInternal, "task_hooks_contracts_admission"⟩
        ]
    }
  , { feature := "pairing-reconcile"
    , required :=
        [ ⟨Surface.runtimeInternal, "scope_collection_rules_template_rules"⟩
        ]
    }
  , { feature := "file-inventory"
    , required :=
        [ ⟨Surface.runtimeInternal, "contracts_file_inventory_closure"⟩
        ]
    }
  , { feature := "authenticated-enrollment"
    , required :=
        [ ⟨Surface.runtimeInternal, "enrollment_core_trace"⟩
        , ⟨Surface.operatorUi, "enrollment_pending_requests_startup"⟩
        ]
    }
  , { feature := "runtime-reconcile"
    , required :=
        [ ⟨Surface.runtimeInternal, "reconcile_phase_vocabulary"⟩
        ]
    }
  , { feature := "session-recovery"
    , required :=
        [ ⟨Surface.runtimeInternal, "session_operations_reissue_decision"⟩
        ]
    }
  , { feature := "background-tools"
    , required :=
        [ ⟨Surface.agentFacing, "process_stop_unrecorded_cancel"⟩
        , ⟨Surface.operatorUi, "contracts_tool_output_canonical_source"⟩
        ]
    }
  , { feature := "interrupt-and-cancel"
    , required :=
        [ ⟨Surface.agentFacing, "tool_execution_cancel_cause_vocabulary"⟩
        , ⟨Surface.operatorUi, "tool_execution_cancel_cause_vocabulary"⟩
        ]
    }
  , { feature := "session-control"
    , required :=
        [ ⟨Surface.agentFacing, "session_control_contracts_interrupt_idle"⟩
        , ⟨Surface.runtimeInternal, "session_control_contracts_interrupt_idle"⟩
        ]
    }
  , { feature := "lifecycle-hooks"
    , required :=
        [ ⟨Surface.runtimeInternal, "hooks_contracts_owed_trace"⟩
        ]
    }
  , { feature := "mcp-health"
    , required :=
        [ ⟨Surface.runtimeInternal, "contracts_mcp_health_transition"⟩
        , ⟨Surface.operatorUi, "contracts_mcp_health_view"⟩
        ]
    }
  , { feature := "identity-permission"
    , required :=
        [ ⟨Surface.runtimeInternal, "client_agent_journal_recovery"⟩
        , ⟨Surface.api, "agent_identity_permission_decide"⟩
        ]
    }
  , { feature := "apply-reconcile"
    , required :=
        [ ⟨Surface.operatorCli, "initialization_initial_inference"⟩
        ]
    }
  , { feature := "eval"
    , required :=
        [ ⟨Surface.operatorCli, "eval_outcome_kind_vocabulary"⟩
        ]
    }
  , { feature := "optimization"
    , required :=
        [ ⟨Surface.operatorCli, "optimization_alpha_effective"⟩
        ]
    }
  , { feature := "event-delivery"
    , required :=
        [ ⟨Surface.runtimeInternal, "trigger_delivery_arrival_cursor"⟩
        ]
    }
  , { feature := "triggers"
    , required :=
        [ ⟨Surface.runtimeInternal, "trigger_delivery_fire_admission"⟩
        , ⟨Surface.operatorCli, "trigger_contracts_manual_run"⟩
        , ⟨Surface.operatorUi, "trigger_contracts_recent_run"⟩
        ]
    }
  , { feature := "compaction"
    , required :=
        [ ⟨Surface.agentFacing, "contracts_compaction_reducer_gate"⟩
        ]
    }
  , { feature := "transcript"
    , required :=
        [ ⟨Surface.agentFacing, "transcript_cases_native_completion"⟩
        , ⟨Surface.operatorUi, "transcript_cases_snapshot_projection"⟩
        ]
    }
  , { feature := "prompt-assembly"
    , required :=
        [ ⟨Surface.agentFacing, "contracts_queued_steering_trace_publication"⟩
        , ⟨Surface.runtimeInternal, "compaction_checkpoint_claude_output_config"⟩
        ]
    }
  , { feature := "rendered-capture"
    , required :=
        [ ⟨Surface.runtimeInternal, "contracts_rendered_capture"⟩
        , ⟨Surface.operatorCli, "contracts_rendered_capture"⟩
        , ⟨Surface.operatorUi, "contracts_rendered_capture"⟩
        ]
    }
  , { feature := "canonical-output"
    , required :=
        [ ⟨Surface.runtimeInternal, "worker_capacity_contracts_transition"⟩
        , ⟨Surface.agentFacing, "native_execution_contracts_script"⟩
        , ⟨Surface.operatorUi, "title_text_summary"⟩
        ]
    }
  , { feature := "client-shell"
    , required :=
        [ ⟨Surface.operatorUi, "contracts_request_progress"⟩
        ]
    }
  , { feature := "durable-goals"
    , required :=
        [ ⟨Surface.agentFacing, "contracts_goal_create"⟩
        , ⟨Surface.runtimeInternal, "goals_status_vocabulary"⟩
        , ⟨Surface.operatorCli, "goal_delivery_input_manual_task_run"⟩
        , ⟨Surface.operatorUi, "goal_session_observation_contracts_presentation"⟩
        ]
    }
  , { feature := "command-policy"
    , required :=
        [ ⟨Surface.agentFacing, "contracts_command_policy_validation"⟩
        , ⟨Surface.operatorUi, "contracts_command_policy_validation"⟩
        ]
    }
  , { feature := "tool-policy"
    , required :=
        [ ⟨Surface.agentFacing, "contracts_tool_policy_composition"⟩
        , ⟨Surface.operatorUi, "contracts_tool_policy_composition"⟩
        ]
    }
  , { feature := "self-config"
    , required :=
        [ ⟨Surface.agentFacing, "contracts_self_config_field_table"⟩
        ]
    }
  , { feature := "recovery"
    , required :=
        [ ⟨Surface.runtimeInternal, "recovery_sweeps_request"⟩
        ]
    }
  , { feature := "fleet-slot-accounting"
    , required :=
        [ ⟨Surface.runtimeInternal, "fleet_slot_accounting_contribution"⟩
        , ⟨Surface.api, "fleet_slot_accounting_bound"⟩
        ]
    }
  , { feature := "storage-observation"
    , required :=
        [ ⟨Surface.runtimeInternal, "hook_persistence_mutation"⟩
        ]
    }
  , { feature := "persistence-failure-policy"
    , required :=
        [ ⟨Surface.runtimeInternal, "persistence_state_failure_policy_vocabulary"⟩
        ]
    }
  , { feature := "backend-health"
    , required :=
        [ ⟨Surface.runtimeInternal, "contracts_backend_health_transition"⟩
        , ⟨Surface.operatorCli, "contracts_backend_health_transition"⟩
        , ⟨Surface.operatorUi, "backend_health_admission_display"⟩
        ]
    }
  , { feature := "isolated-workspaces"
    , required :=
        [ ⟨Surface.runtimeInternal, "operator_base_freeze_contracts_freeze"⟩
        ]
    }
  , { feature := "mailbox"
    , required :=
        [ ⟨Surface.agentFacing, "mailbox_status_vocabulary"⟩
        , ⟨Surface.operatorCli, "mailbox_status_vocabulary"⟩
        , ⟨Surface.operatorUi, "mailbox_status_vocabulary"⟩
        , ⟨Surface.api, "mailbox_status_vocabulary"⟩
        , ⟨Surface.runtimeInternal, "mailbox_status_vocabulary"⟩
        ]
    }
  , { feature := "plugin-jobs"
    , required :=
        [ ⟨Surface.agentFacing, "plugin_job_source_boundary_dispatch"⟩
        , ⟨Surface.runtimeInternal, "plugin_job_admission"⟩
        , ⟨Surface.operatorCli, "plugin_job_lineage_starting"⟩
        , ⟨Surface.operatorUi, "plugin_job_lineage_opening"⟩
        ]
    }
  ]

def coverageLedgerJson : String :=
  "{"
    ++ "\"boundaries\":" ++ jsonArray (boundaries.map Boundary.toJson) ++ ","
    ++ "\"open\":" ++ jsonStringArray openFamilies
    ++ "}"

def featureSurfaceRequirementsJson : String :=
  jsonArray (featureSurfaceRequirements.map FeatureSurfaceRequirement.toJson)

theorem boundaries_have_reasons :
    boundaries.all (fun boundary => !boundary.reason.isEmpty) = true := by native_decide

theorem ledger_names_are_distinct :
    ((boundaries.map Boundary.name) ++ openFamilies).Nodup := by native_decide

theorem features_are_distinct :
    (featureSurfaceRequirements.map FeatureSurfaceRequirement.feature).Nodup := by native_decide

end Conformance.Contracts
