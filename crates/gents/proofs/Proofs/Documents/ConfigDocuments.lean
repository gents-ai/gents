import Mathlib.Data.List.Basic

namespace ConfigDocuments

/-- Canonical document vocabulary shared by apply and self-configuration models.
Fields describe the spec at ce3aaf12; nested groups are atomic values here, with
semantic validation owned by the resolver. This is a formal view, not another
runtime/config implementation. Observations are excluded from desired fields. -/

inductive Collection where
  | node
  | defaultAgentSelection
  | agent
  | agentContext
  | compaction
  | skill
  | datastoreToolSurface
  | tools
  | agentTarget
  | inferenceBackend
  | inferenceProfile
  | inferenceSampling
  | inferenceExecution
  | inferenceRetryPolicy
  | toolServiceRegistry
  | projectionAcpBinding
  | task
  | schedule
  | eventSource
  | trigger
  | callback
  | callbackBinding
  | callbackModule
  | repositoryPlacement
  | evalDefinition
  | page
  | pluginSource
  | voiceProfile
  | voiceDictionary
  deriving DecidableEq, Repr

def all : List Collection :=
  [.node, .defaultAgentSelection, .agent, .agentContext, .compaction, .skill, .datastoreToolSurface, .tools, .agentTarget, .inferenceBackend, .inferenceProfile, .inferenceSampling, .inferenceExecution, .inferenceRetryPolicy, .toolServiceRegistry, .projectionAcpBinding, .task, .schedule, .eventSource, .trigger, .callback, .callbackBinding, .callbackModule, .repositoryPlacement, .evalDefinition, .page, .pluginSource, 
  .voiceProfile, .voiceDictionary]

/-- One formal catalog row per canonical document; projections below serve
existing consumers without parallel name/key/field tables. -/
structure DocumentSpec where
  collectionName : String
  /-- Logical key within node_did; this is not global database uniqueness. -/
  uniqueField : String
  category : String
  fields : List String

def documentSpec : Collection → DocumentSpec
  | .node => ⟨"Node", "node_did", "node", ["node_did", "display_name", "enabled", "created_at", "created_by", "tags", "max_request_hop", "avatar"]⟩
  | .defaultAgentSelection => ⟨"DefaultAgentSelection", "node_did", "node", ["node_did", "default_agent_did", "updated_at"]⟩
  | .agent => ⟨"Agent", "agent_did", "agent", ["agent_did", "creation_nonce", "node_did", "display_name", "description", "context_id", "inference_profile_id", "enabled", "tags", "request_workers", "created_at"]⟩
  | .agentContext => ⟨"AgentContext", "context_id", "agent", ["context_id", "node_did", "display_name", "description", "system_prompt", "message_time_mode", "tools_id", "compaction_id", "skill_ids", "tags"]⟩
  | .compaction => ⟨"CompactionConfig", "compaction_id", "profile", ["compaction_id", "node_did", "display_name", "strategy", "threshold", "keep_recent_tokens", "tool_result_max_chars", "summary_max_output_tokens", "summary_file_list_max", "inference_profile_id", "prune_mode", "prune_cache_ttl_seconds", "tags"]⟩
  | .skill => ⟨"Skill", "skill_id", "tools", ["skill_id", "node_did", "name", "description", "instructions", "source_directory", "tool_refs", "covers", "display_name", "interface_json", "enabled", "created_at", "tags"]⟩
  | .datastoreToolSurface => ⟨"DatastoreToolSurface", "surface_id", "tools", ["surface_id", "node_did", "display_name", "enabled", "entries", "created_at", "tags"]⟩
  | .tools => ⟨"Tools", "tools_id", "tools", ["tools_id", "node_did", "display_name", "host", "remote", "agents", "built_ins", "datastore", "integrations", "self_config", "tags", "hidden_tool_names"]⟩
  | .agentTarget => ⟨"AgentTarget", "target_id", "tools", ["target_id", "node_did", "target_node_did", "agent_did", "name", "description", "tags"]⟩
  | .inferenceBackend => ⟨"InferenceBackendMetadata", "backend_id", "backend", ["node_did", "backend_id", "name", "provider_kind", "openai_wire_api", "endpoint", "auth", "claude_platform", "client_version", "connect_timeout_secs", "discovery_timeout_secs", "request_timeout_secs", "max_concurrent", "max_queue_depth", "enabled", "tags"]⟩
  | .inferenceProfile => ⟨"InferenceProfile", "profile_id", "profile", ["node_did", "profile_id", "display_name", "description", "backend_id", "model_name", "reasoning_effort", "service_tier", "replay_plaintext_reasoning", "context_window", "max_output_tokens", "sampling_id", "execution_id", "tags"]⟩
  | .inferenceSampling => ⟨"InferenceSampling", "sampling_id", "profile", ["node_did", "sampling_id", "display_name", "temperature", "top_p", "top_k", "seed", "min_p", "frequency_penalty", "presence_penalty", "repetition_penalty", "tags"]⟩
  | .inferenceExecution => ⟨"InferenceExecution", "execution_id", "profile", ["node_did", "execution_id", "display_name", "max_turns", "max_total_tokens", "max_invalid_tool_calls", "repeated_tool_failure_limit", "max_request_retries", "stream_batch_ms", "stream_liveness_timeout_secs", "provider_idle_timeout_secs", "title_timeout_secs", "deadline_duration_secs", "retry_policy_id", "tags"]⟩
  | .inferenceRetryPolicy => ⟨"InferenceRetryPolicy", "retry_policy_id", "profile", ["node_did", "retry_policy_id", "display_name", "max_transport_retries", "backoff_ms", "max_resample_retries", "allow_repair", "interactive_max_retries", "max_rate_limit_wait_ms", "tags"]⟩
  | .toolServiceRegistry => ⟨"ToolServiceRegistry", "service_id", "mcp_service", ["service_id", "node_did", "display_name", "description", "hostname", "tailscale_ip", "lan_ip", "mcp_port", "mcp_path", "endpoint_url", "send_node_did", "enabled", "tags"]⟩
  | .projectionAcpBinding => ⟨"ProjectionAcpBinding", "binding_id", "node", ["binding_id", "node_did", "agent_did", "projection_id", "policy_id", "staged_policy_id", "previous_policy_id", "resource_map_json", "enabled", "tags"]⟩
  | .task => ⟨"Task", "task_id", "automation", ["node_did", "task_id", "display_name", "description", "agent_did", "prompt_template", "command", "emit_outcome", "outcome_readers", "goal_objective_template", "goal_token_budget", "goal_max_infrastructure_retries", "hooks", "enabled", "output_schema_ref", "created_at", "updated_at", "tags"]⟩
  | .schedule => ⟨"Schedule", "schedule_id", "automation", ["node_did", "schedule_id", "display_name", "cadence", "created_at", "updated_at", "tags"]⟩
  | .eventSource => ⟨"EventSource", "event_source_id", "automation", ["node_did", "event_source_id", "display_name", "source_collection", "event_kind", "filter", "correlation_field", "group", "workspace_authority", "created_at", "updated_at", "tags"]⟩
  | .trigger => ⟨"Trigger", "trigger_id", "automation", ["node_did", "trigger_id", "display_name", "description", "task_id", "source", "session_id_template", "create_session", "max_fires_per_hour", "enabled", "concurrency", "created_at", "updated_at", "tags"]⟩
  | .callback => ⟨"Callback", "callback_id", "automation", ["callback_id", "node_did", "display_name", "description", "handler", "capabilities", "enabled", "tags"]⟩
  | .callbackBinding => ⟨"CallbackBinding", "binding_id", "automation", ["binding_id", "node_did", "event_source_id", "callback_id", "input_fields", "enabled", "tags"]⟩
  | .callbackModule => ⟨"CallbackModule", "module_id", "automation", ["module_id", "node_did", "abi_version", "artifact_bytes", "canonical_args", "signer_did", "provenance", "enabled", "fuel_limit", "memory_pages", "max_input_bytes", "max_output_bytes", "tags"]⟩
  | .repositoryPlacement => ⟨"RepositoryPlacement", "repository_id", "automation", ["repository_id", "node_did", "host_path", "enabled", "tags"]⟩
  | .evalDefinition => ⟨"EvalDefinition", "definition_id", "automation", ["definition_id", "node_did", "comparability_version", "title", "subject", "fixtures", "cases", "updated_at", "tags"]⟩
  | .page => ⟨"Page", "page_id", "tools", ["page_id", "node_did", "display_name", "description", "module", "css", "data", "enabled", "created_at", "tags"]⟩
  | .pluginSource => ⟨"PluginSource", "plugin_id", "tools", ["plugin_id", "node_did", "description", "language", "source", "input_schema", "data", "tests", "created_at", "tags"]⟩
  | .voiceProfile => ⟨"VoiceProfile", "voice_profile_id", "tools", ["voice_profile_id", "node_did", "display_name", "description", "agent_did", "language", "transcription", "speech", "turn", "dictionary_ids", "created_at", "tags"]⟩
  | .voiceDictionary => ⟨"VoiceDictionary", "dictionary_id", "tools", ["dictionary_id", "node_did", "display_name", "description", "say", "yes", "no", "fillers", "rest", "phantoms", "trailing", "sounds", "corrections", "rewrites", "glossary", "numbers", "created_at", "tags"]⟩

abbrev Collection.collectionName (c : Collection) := (documentSpec c).collectionName
abbrev Collection.uniqueField (c : Collection) := (documentSpec c).uniqueField
abbrev Collection.category (c : Collection) := (documentSpec c).category
abbrev Collection.fields (c : Collection) := (documentSpec c).fields

end ConfigDocuments
