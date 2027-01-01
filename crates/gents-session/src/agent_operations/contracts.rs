use gents_documents::patch::SelfConfigTarget;
use serde_json::{json, Value};

fn family_target(name: &str) -> Option<SelfConfigTarget> {
    match name {
        "context" => Some(SelfConfigTarget::AgentContext),
        "sampling" => Some(SelfConfigTarget::InferenceSampling),
        "retry-policy" => Some(SelfConfigTarget::InferenceRetryPolicy),
        "compaction" => Some(SelfConfigTarget::Compaction),
        "task" => Some(SelfConfigTarget::Task),
        "trigger" => Some(SelfConfigTarget::Trigger),
        "schedule" => Some(SelfConfigTarget::Schedule),
        "event-source" => Some(SelfConfigTarget::EventSource),
        _ => None,
    }
}

fn patch_contract(target: SelfConfigTarget, field_shapes: Value) -> Value {
    json!({
        "collection": target.collection_name(),
        "writable_fields": target.writable_fields(),
        "protected_fields": target.protected_fields(),
        "field_shapes": field_shapes,
        "contract_source": "Top-level fields come from canonical serde configuration metadata. Nested field inventories and advertised enum values are conformance-tested against the canonical Rust types; every preview/apply performs full typed decode and validation.",
        "semantics": "--set replaces one top-level field with the supplied JSON value; nested objects are complete typed values, not recursive merge patches. --clear removes an optional top-level field. Omitted fields are preserved.",
    })
}

pub fn help_patch_contracts(resource: Option<&str>) -> Value {
    if let Some(name) = resource {
        let family = match name {
            "context" => Some("agent"),
            "sampling" | "retry-policy" | "compaction" => Some("profile"),
            "task" | "trigger" | "schedule" | "event-source" => Some("automation"),
            _ => None,
        };
        if let Some(family) = family {
            let target = family_target(name).expect("resource metadata");
            return Value::Array(
                help_patch_contracts(Some(family))
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|contract| contract["collection"] == target.collection_name())
                    .cloned()
                    .collect(),
            );
        }
    }
    let contracts = match resource {
        Some("skill") => vec![patch_contract(
            SelfConfigTarget::Skill,
            json!({
                "name":"string|null; skill name",
                "description":"string|null; when to use this skill",
                "instructions":"string|null; Markdown instructions",
                "source_directory":"string|null; resolved local SKILL.md parent; supporting-file base, never an access grant",
                "tool_refs":"array<string>; tool dependencies, default []; never tool grants",
                "covers":"array<string>; default []; help paths it covers, a tool then topic words (\"config trigger\"); their help and first failing call name it",
                "display_name":"string|null; display label",
                "interface_json":"string|null; serialized interface metadata",
                "enabled":"boolean; default true",
                "tags":"array<string>; default []"
            }),
        )],
        Some("page") => vec![patch_contract(
            SelfConfigTarget::Page,
            json!({
                "display_name":"string|null; the label people see",
                "description":"string|null; what the page is for",
                "module":"string (required); one plain ES module, stored as given (no JSX or TypeScript; those compile only from a file), at most 1024 KiB. Its default export is {id, name, register(ctx)} and id equals the page ID. See [\"help\",\"page\",\"contributions\"]",
                "css":"string|null; a stylesheet for the page's frame, at most 1024 KiB",
                "data":"array<{surface: DatastoreToolSurface ID, tools: [tool_name]}>|null; the only datastore tools the page may run",
                "capabilities":"array<string>|null; optional host capability grants declared by the page (supported: [\"eval\"])",
                "enabled":"boolean; default true. false unloads the page and withdraws its data access",
                "tags":"array<string>; default []"
            }),
        )],
        Some("datastore") => vec![patch_contract(
            SelfConfigTarget::DatastoreToolSurface,
            json!({
                "display_name":"string|null",
                "enabled":"boolean; default true",
                "entries":"array<SurfaceToolDecl>|null (reads use {entries:[...]} envelope). Create: {tool_name,collection,description?,fields:[{name,required?,fill?:correlation|{source_field:str}|{literal:scalar}}],output_obligation?:{scope:request|trigger,minimum_writes?:int>=1,expected_count_field?}}. Upsert: {kind:\"upsert\",tool_name,collection,key_fields:[\"fieldName\"] (strings, not objects),fields,description?} (signer-owned docs only). Update: {kind:\"update\",tool_name,collection,fields,key_fields?:[\"fieldName\"] (omit for _docID),description?,output_obligation?} (ACP update, never creates/deletes). Delete: {kind:\"delete\",tool_name,collection,key_fields?:[\"fieldName\"] (omit for _docID),fields?:[fill objs for key_fields],description?} (ACP delete, removes at most one document). Query: {kind:\"query\",tool_name,collection,description?,fields:[str],filter_fields?:[field objs]}. fill fields are automatically filled (never model arguments; what fill means: [\"help\",\"datastore\"]); other fields are model arguments. output_obligation gates request completion (request=all, trigger=every trigger firing on that agent — do not attach a periodic/digest obligation to a toolset shared with per-event triggers); omit for inbox/general tools (watching input can retrigger). Surface writes validate syntax; Tools selection checks collisions; calls validate schemas. Register schemas first, then bind and exercise.",
                "tags":"array<string>; default []"
            }),
        )],
        Some("agent") => vec![
            patch_contract(
                SelfConfigTarget::Agent,
                json!({
                    "display_name": "string|null",
                    "description": "string|null",
                    "context_id": "existing same-node AgentContext ID|null",
                    "inference_profile_id": "existing same-node InferenceProfile ID (required); never another account of the current provider",
                    "enabled": "boolean; default true",
                    "tags": "array<string>; default [] (UI/discovery labels only)",
                }),
            ),
            patch_contract(
                SelfConfigTarget::AgentContext,
                json!({
                    "display_name": "string|null",
                    "description": "string|null",
                    "system_prompt": "literal string|null; never template-evaluated",
                    "message_time_mode": "none|user|user_and_tools|all|null; default none; add recorded UTC times to provider messages",
                    "tools_id": "existing same-node Tools ID|null; null grants no tools",
                    "compaction_id": "existing same-node CompactionConfig ID|null; null uses runtime compaction defaults",
                    "skill_ids": "array<existing same-node Skill ID>; default []",
                    "tags": "array<string>; default []",
                }),
            ),
        ],
        Some("tools") => vec![patch_contract(
            SelfConfigTarget::Tools,
            json!({
                "display_name": "string|null",
                "host": {"root":"string|null; required for host tools under WorkspaceRoot", "max_instruction_chars":"integer 1..262144|null; default 32768; AGENTS.md bytes", "max_background_tool_calls":"integer 1..8|null; default 8; per request", "files":{"mode":"Off|ReadOnly|ReadWrite (default Off)","max_read_chars":"integer 1..1000000|null; default 32000; read bytes","max_list_entries":"integer 1..5000|null; default 200","max_matches":"integer 1..5000|null; default 200; glob and grep"}, "bash":{"mode":"Off|ReadOnly|Unrestricted; default Off; ReadOnly still runs shell commands","execution_mode":"read_only|workspace_write|artifact_write|unrestricted|null","network_mode":format!("{}|null. Loopback requires workspace_write or artifact_write.", gents_loop::tool_policy::CommandNetworkMode::ALL.map(|mode| mode.as_str()).join("|")),"allowed_argv_prefixes":"array<array<string>>|null","forbidden_argv_prefixes":"array<array<string>>|null","read_only_commands":"array<string>|null","background_enabled":"boolean; default false","timeout_secs":"positive integer|null; default --command-timeout-secs (120); clamped to the host maximum","max_timeout_secs":"positive integer|null; default timeout_secs, else the host maximum; clamped to --command-timeout-max-secs","background_timeout_secs":"positive integer|null; default 36000; clamped to 36000","wait_timeout_secs":"positive integer|null; default 30","max_wait_timeout_secs":"positive integer|null; default 600; clamped to 600","max_output_chars":"integer 1..1000000|null; default 16000; per stream"}, "cli":[{"name":"string; host-registered CLI tool name (cli default [])","timeout_secs":"positive integer|null; default registration (10); clamped to --command-timeout-max-secs","max_output_chars":"integer 1..1000000|null; default registration (16000); per stream"}]},
                "remote": {"services":"array<{mcp_service_id:string,tool_names:array<string>,style:flat|discovery(default),required:boolean(default false),background_tool_names:array<string>,connect_timeout_secs?:integer,discovery_timeout_secs?:integer,timeout_secs?:integer,stale_timeout_secs?:integer,background_timeout_secs?:integer (default 36000; clamped to 36000),wait_timeout_secs?:integer (default 30),max_wait_timeout_secs?:integer (default 600; clamped to 600)}>; default []"},
                "agents": {"target_ids":"array<existing same-node AgentTarget ID>; default []; the agents `agent new` may address (create them with agent-target)","enabled":"boolean|null; enables the `agent` tool (list, message, sessions, read, interrupt, stop, resume, plus new when target_ids selects a target)"},
                "built_ins": {"enable_goal_tools":"boolean|null","enable_goal_creation":"boolean|null","enable_session_history_tool":"boolean|null","enable_memory_tool":"boolean|null","memory_recall":{"inject":"boolean|null; default false; adds matching memory to each request and needs enable_memory_tool","top_k":"integer 1..50|null; default 8; facts kept","max_fact_chars":"integer 1..32000|null; default 2400","max_experience_chars":"integer 1..32000|null; default 1600","inject_sessions":"boolean|null; default false; adds excerpts of the requester's earlier sessions with this agent and needs enable_session_history_tool","inject_imported_sessions":"boolean|null; default false; the same for sessions imported from other programs","max_session_chars":"integer 1..32000|null; default 2400; both session sources together"},"enable_external_import_tool":"boolean|null","enable_schema_tool":"boolean|null","enable_p2p_tool":"boolean|null","enable_p2p_mutations":"boolean|null","enable_context_budget":"boolean|null"},
                "datastore": {
                    "enable_defra_query": "boolean|null; raw `db query` only",
                    "defra_query_collections": "array<string>|null; `db query` ([]/null = all)",
                    "write_collections": "array<collection>|null; raw `db mutate` writes only (empty denies; operator-managed only)",
                    "datastore_tool_surface_ids": "array<existing same-node DatastoreToolSurface ID>|null; surface tools; needs neither raw grant",
                },
                "integrations": {"lsp":{"config":"JSON encoded as a string|null","timeout_secs":"positive integer|null; default 20","max_timeout_secs":"positive integer|null; default 300; clamped to 300"},"plugins":"array<{plugin: installed namespace/name, digest: sha256:<hex>|null, job: {agent_targets: non-empty array<existing AgentTarget ID>, max_live: 1..64; default 8, max_spawns: 1..1024; default 128, max_messages_per_slot: 0..16; default 4, result_bytes: 1024..1048576; default 65536, max_wall_secs: 60..86400; default 7200, policy: {dynamic: off|check|run; default check, dynamic_targets: array<ID> within agent_targets unless dynamic is off, trusted_packs: array<pack coordinate>}}|null}>|null; the plugin must declare job: true; Tools updates require native document authorization"},
                "self_config": {"enable_self_config":"boolean|null; absent is disabled","self_config_categories":"array<node|agent|tools|profile|backend|mcp_service|automation|policy>|null; absent selects agent, tools, profile; node grants the agent catalog; agent permits only current-agent configuration","self_config_no_lockout":"boolean|null","self_config_preview":"boolean|null; grants the preview verb","enable_pack_install":"boolean|null; raise it only if you hold it; keep a stored true when rewriting self_config","enable_pack_authority":"boolean|null; pack installs grant what plugins ask for and pack build and test compile plugin source in the command sandbox; raise it only if you hold it; keep a stored true when rewriting self_config"},
                "hidden_tool_names": "array<tool name>|null; granted tools the model reaches only through script (select script with tool_calls: true); never script, load_skill, process, agent",
                "tags": "array<string>; default []",
            }),
        )],
        Some("profile") => vec![
            patch_contract(
                SelfConfigTarget::InferenceProfile,
                json!({
                    "display_name":"string|null","description":"string|null","backend_id":"existing same-node backend ID; never another account of the current provider","model_name":"string","reasoning_effort":"none|minimal|low|medium|high|xhigh|max|ultra|null","service_tier":"default|fast|null; OpenAI-compatible and ChatGPT backends only","replay_plaintext_reasoning":"boolean|null; enable only if the Chat Completions model template accepts assistant reasoning (reasoning on vLLM, reasoning_content on OpenAI-compatible backends)","notify_on_switch":"boolean|null; default true; suppresses switch notice rendering only","context_window":"positive integer <= the model's advertised maximum context window, when the backend advertises one|null","max_output_tokens":"positive integer|null","sampling_id":"existing same-node sampling ID|null","execution_id":"existing same-node execution ID|null","tags":"array<string>; default []"
                }),
            ),
            patch_contract(
                SelfConfigTarget::InferenceSampling,
                json!({
                    "display_name":"string|null","temperature":"number >= 0|null","top_p":"number 0..1|null","top_k":"positive integer|null","seed":"integer >= 0|null","min_p":"number 0..1|null","frequency_penalty":"number -2..2|null","presence_penalty":"number -2..2|null","repetition_penalty":"number > 0|null","tags":"array<string>; default []"
                }),
            ),
            patch_contract(
                SelfConfigTarget::InferenceExecution,
                json!({
                    "display_name":"string|null","max_turns":format!("positive integer|null; default {}", gents_inference::resolved::DEFAULT_MAX_TURNS),"max_total_tokens":"positive integer|null; null is unlimited","max_invalid_tool_calls":format!("positive integer|null; invalid-argument, unknown-tool and policy-denied calls one request may make before it stops; default {}", gents_loop::loop_stream::DEFAULT_MAX_INVALID_TOOL_CALLS),"repeated_tool_failure_limit":format!("positive integer|null; identical failing calls (same tool, arguments and error) run before the next repeat is refused; default {}", gents_loop::loop_stream::DEFAULT_REPEATED_TOOL_FAILURE_LIMIT),"max_request_retries":format!("non-negative integer|null; reissues and background redrives one request lineage may take, pinned at the request's first claim; default {}", gents_documents::inference_defaults::DEFAULT_REQUEST_MAX_RETRIES),"stream_batch_ms":format!("positive integer|null; persistence batching interval, {}x for reasoning-only output; default 1000 ms", crate::request::streaming::REASONING_BATCH_FACTOR),"stream_liveness_timeout_secs":format!("positive integer|null; renewed execution lease, independent of provider output; default {} seconds and less than deadline", gents_documents::inference_defaults::DEFAULT_STREAM_LIVENESS_TIMEOUT_SECS),"provider_idle_timeout_secs":format!("positive integer|null; maximum provider transport silence, not total request duration; default {} seconds", gents_inference::resolved::DEFAULT_PROVIDER_IDLE_TIMEOUT_SECS),"title_timeout_secs":format!("positive integer|null; title-generation attempt timeout; default {} seconds", gents_inference::resolved::DEFAULT_TITLE_TIMEOUT_SECS),"deadline_duration_secs":format!("positive integer|null; total wall time for one request across model/tool turns, not the whole session; default 86400; at most {}", gents_documents::MAX_DEADLINE_DURATION_SECS),"retry_policy_id":"existing same-node retry policy ID|null; null uses request-origin retry defaults","tags":"array<string>; default []"
                }),
            ),
            patch_contract(
                SelfConfigTarget::InferenceRetryPolicy,
                json!({
                    "display_name":"string|null","max_transport_retries":"integer >= 0|null","backoff_ms":"array<positive integer>|null","max_resample_retries":"integer >= 0|null","allow_repair":"boolean|null","interactive_max_retries":"integer >= 0|null; transport retries for interactive requests, in place of max_transport_retries","max_rate_limit_wait_ms":format!("positive integer|null; longest provider rate-limit wait held before the request fails as usage-limited; backoff_ms entries may not exceed it; default {} ms", gents_loop::provider_limit::LONG_RATE_LIMIT_WAIT.as_millis()),"tags":"array<string>; default []"
                }),
            ),
            patch_contract(
                SelfConfigTarget::Compaction,
                json!({
                    "display_name":"string|null","strategy":"StripToolResults|StripThenSummarize|null; absent uses StripThenSummarize","threshold":"number 0..1|null; default 0.75","keep_recent_tokens":"non-negative integer|null","tool_result_max_chars":"positive integer|null","summary_max_output_tokens":"positive integer|null","summary_file_list_max":"non-negative integer|null","inference_profile_id":"existing same-node profile ID|null; never another account of the current provider","prune_mode":"off|cache_ttl|null; default cache_ttl (sticky cross-request tool-result pruning only when prompt cache is cold)","prune_cache_ttl_seconds":"positive integer|null; optional override for provider prompt-cache TTL in seconds","tags":"array<string>; default []"
                }),
            ),
        ],
        Some("backend") => vec![patch_contract(
            SelfConfigTarget::InferenceBackend,
            json!({
                "name":"string","provider_kind":"OpenAiCompatible|Vllm|OpenRouter|ChatGptCodex|XaiGrokOAuth|ClaudeCliSubscription|AnthropicApiKey|AnthropicCompatible|ClaudeBedrock|ClaudeVertex|ClaudeFoundry|ClaudeAnthropicAws|ClaudeMantle|ClaudeGoogleCloud|ClaudeGateway","openai_wire_api":"chat_completions|responses|null","endpoint":"URL string","claude_platform":"{region,project,location,workspace_id,resource,bearer_token} only the fields the Claude platform kind uses|null","auth":"{kind:unauthenticated}|{kind:environment,variable:string}|{kind:node_oauth}; raw api_key and cloud credential values and node_oauth account_ref are operator-managed","connect_timeout_secs":format!("positive integer|null; default {}", gents_documents::inference_defaults::DEFAULT_CONNECT_TIMEOUT_SECS),"discovery_timeout_secs":format!("positive integer|null; default {}", gents_documents::inference_defaults::DEFAULT_DISCOVERY_TIMEOUT_SECS),"request_timeout_secs":format!("positive integer|null; plugin model call timeout through this backend; default {}", gents_documents::inference_defaults::DEFAULT_REQUEST_TIMEOUT_SECS),"client_version":"string without whitespace|null; default built-in per provider","max_concurrent":format!("positive integer|null; default {}", gents_documents::inference_defaults::DEFAULT_MAX_CONCURRENT),"max_queue_depth":format!("integer >= 0|null; default {}", gents_documents::inference_defaults::DEFAULT_MAX_QUEUE_DEPTH),"enabled":"boolean; default true","tags":"array<string>; default []"
            }),
        )],
        Some("mcp-service") => vec![patch_contract(
            SelfConfigTarget::ToolServiceRegistry,
            json!({
                "display_name":"string|null","description":"string|null","hostname":"string|null","tailscale_ip":"string|null","lan_ip":"string|null","mcp_port":"integer|null","mcp_path":"string|null; absent uses endpoint root","endpoint_url":"string|null; full http(s) URL, overrides address/port/path","send_node_did":"boolean; default false","enabled":"boolean; default true","tags":"array<string>; default []"
            }),
        )],
        Some("automation") => vec![
            patch_contract(
                SelfConfigTarget::Task,
                json!({
                    "display_name":"string|null","description":"string|null","prompt_template":"string; rendered per invocation; writing the watched collection re-triggers it","emit_outcome":"boolean; true writes FireOutcome (terminal_state: completed|failed|superseded|dead|interrupted, never \"success\"). Default false; leave false for consumers","outcome_readers":"array<{agent_did:same-node Agent}>; only Agents granted read on FireOutcomes; default []","goal_objective_template":"string|null; starts a durable goal until goal update completes it; requires built_ins.enable_goal_tools","goal_token_budget":"positive integer|null; absent means unlimited","goal_max_infrastructure_retries":"integer >= 0|null; default 2","hooks":"array<{hook_id:string,phase:before|after_success|after_failure|finally,command:nonempty array<string>,timeout_secs?:positive integer}>; default []","enabled":"boolean; default true","output_schema_ref":"string|null","tags":"array<string>; default []"
                }),
            ),
            patch_contract(
                SelfConfigTarget::Schedule,
                json!({
                    "display_name":"string|null","cadence":"{kind:interval,interval_secs:positive integer}|{kind:cron,expression:string,timezone:string,missed_run_policy?:latest_only}|{kind:once,at:RFC 3339 timestamp}","tags":"array<string>; default []"
                }),
            ),
            patch_contract(
                SelfConfigTarget::Trigger,
                json!({
                    "display_name":"string|null","description":"string|null","task_id":"existing task ID owned by selected agent","source":"{kind:schedule,schedule_id:string}|{kind:event,event_source_id:string}","enabled":"boolean; default true","concurrency":"parallel|queued_serial|serial|latest_only|null; default parallel; controls overlap, not session destination; queued_serial needs an event source or an explicit scheduled session destination","session_id_template":"string|null; template rendering an existing session ID; event or schedule sources; target must be open and use the Task agent. Null creates a session per fire. Independent of concurrency","create_session":"boolean|null; create the rendered session on first fire instead of refusing a missing one","max_fires_per_hour":"positive integer|null; default 1000; at the limit the Trigger disables itself and records why","tags":"array<string>; default []"
                }),
            ),
            patch_contract(
                SelfConfigTarget::EventSource,
                json!({
                    "display_name":"string|null","source_collection":"collection name","event_kind":"created|null","filter":format!("string|null; GraphQL object ({}; % in _like; repeat keys via _and)", gents_protocol::graphql::DEFRADB_FILTER_OPERATORS_HELP),"correlation_field":"field name|null","group":"{expected_count?:pos int|{source_field:string},timeout_secs?:pos int,min_count?:pos int}|null","workspace_authority":"workspace authority|null","tags":"array<string>; []"
                }),
            ),
        ],
        Some("agent-target") => vec![patch_contract(
            SelfConfigTarget::AgentTarget,
            json!({
                "name":"string; the agent name `agent new` exposes","target_node_did":"node DID; omit on create for a local helper (authenticated node). Set explicitly for remote targets. Omitted on update preserves the destination; never infer identity from a document ID","agent_did":"agent ID on target_node_did; must exist when local","description":"string|null","tags":"array<string>; default []"
            }),
        )],
        Some("execution") => help_patch_contracts(Some("profile"))
            .as_array()
            .into_iter()
            .flatten()
            .filter(|contract| contract["collection"] == "InferenceExecution")
            .cloned()
            .collect(),
        _ => Vec::new(),
    };
    Value::Array(contracts)
}

pub fn field_shape(collection: &str, path: &str) -> Option<Value> {
    let contract = [
        "agent",
        "tools",
        "datastore",
        "skill",
        "page",
        "profile",
        "backend",
        "mcp-service",
        "automation",
        "agent-target",
    ]
    .into_iter()
    .flat_map(|resource| match help_patch_contracts(Some(resource)) {
        Value::Array(contracts) => contracts,
        _ => Vec::new(),
    })
    .find(|contract| contract["collection"] == collection)?;
    let mut shape = &contract["field_shapes"];
    let path = path.replace('[', ".[");
    for segment in path.split('.').filter(|segment| !segment.is_empty()) {
        shape = if segment.starts_with('[') {
            match shape {
                Value::Array(items) => items.first()?,
                other => other,
            }
        } else {
            shape.get(segment)?
        };
    }
    Some(shape.clone())
}
