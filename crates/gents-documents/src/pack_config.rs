use super::*;
use serde::{Deserialize, Serialize};

macro_rules! config_bundle {
    (
        $(#[$($attr:tt)*])*
        $vis:vis struct $name:ident { $($field:tt)* }
        nullable lists { $($list_vis:vis $list:ident: Vec<$item:ident>,)* }
    ) => {
        $(#[$($attr)*])*
        $vis struct $name {
            $($field)*
            $(
                #[serde(
                    default,
                    deserialize_with = "super::serde_helpers::deserialize_default_on_null",
                    skip_serializing_if = "Vec::is_empty"
                )]
                #[cfg_attr(feature = "typescript", ts(as = "Option<_>", optional = nullable))]
                #[cfg_attr(feature = "schema-gen", schemars(transform = crate::accepts_null))]
                $list_vis $list: Vec<$item>,
            )*
        }
    };
}

config_bundle! {
    /// Canonical materialized document bundle for packs (no node root, default
    /// agent selection, or operator-owned inference documents). Validate
    /// ownership, references, unknown authoring keys, and resource bounds before
    /// persistence.
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
    #[serde(deny_unknown_fields)]
    #[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
    pub struct PackConfig {}
    nullable lists {
        pub agents: Vec<Agent>,
        pub contexts: Vec<AgentContext>,
        pub compactions: Vec<CompactionConfig>,
        pub tools: Vec<Tools>,
        pub agent_targets: Vec<AgentTargetDocument>,
        pub skills: Vec<SkillDocument>,
        pub datastore_tool_surfaces: Vec<DatastoreToolSurfaceDocument>,
        pub tool_service_registries: Vec<ToolServiceRegistry>,
        pub projection_acp_bindings: Vec<ProjectionAcpBinding>,
        pub tasks: Vec<Task>,
        pub triggers: Vec<Trigger>,
        pub schedules: Vec<Schedule>,
        pub event_sources: Vec<EventSource>,
        pub callbacks: Vec<Callback>,
        pub callback_bindings: Vec<CallbackBinding>,
        pub callback_modules: Vec<CallbackModule>,
        pub repository_placements: Vec<RepositoryPlacement>,
        pub eval_definitions: Vec<EvalDefinition>,
        pub pages: Vec<PageDocument>,
        pub voice_profiles: Vec<VoiceProfile>,
        pub voice_dictionaries: Vec<VoiceDictionary>,
    }
}

config_bundle! {
    /// Full desired-state snapshot of a node (`config export` / `config apply`),
    /// including the `Node` document, `DefaultAgentSelection`, and operator-owned
    /// inference documents that packs never author.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    #[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
    #[serde(deny_unknown_fields)]
    #[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
    pub struct NodeExportConfig {
        pub node: Node,
        /// The Node's default Agent selection. Absent leaves the stored selection
        /// unchanged.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "typescript", ts(optional = nullable))]
        pub default_agent_selection: Option<DefaultAgentSelection>,
    }
    nullable lists {
        pub agents: Vec<Agent>,
        pub contexts: Vec<AgentContext>,
        pub compactions: Vec<CompactionConfig>,
        pub tools: Vec<Tools>,
        pub agent_targets: Vec<AgentTargetDocument>,
        pub skills: Vec<SkillDocument>,
        pub datastore_tool_surfaces: Vec<DatastoreToolSurfaceDocument>,
        pub inference_backends: Vec<InferenceBackend>,
        pub inference_profiles: Vec<InferenceProfile>,
        pub inference_sampling: Vec<InferenceSampling>,
        pub inference_execution: Vec<InferenceExecution>,
        pub inference_retry_policies: Vec<InferenceRetryPolicy>,
        pub tool_service_registries: Vec<ToolServiceRegistry>,
        pub projection_acp_bindings: Vec<ProjectionAcpBinding>,
        pub tasks: Vec<Task>,
        pub triggers: Vec<Trigger>,
        pub schedules: Vec<Schedule>,
        pub event_sources: Vec<EventSource>,
        pub callbacks: Vec<Callback>,
        pub callback_bindings: Vec<CallbackBinding>,
        pub callback_modules: Vec<CallbackModule>,
        pub repository_placements: Vec<RepositoryPlacement>,
        pub eval_definitions: Vec<EvalDefinition>,
        pub pages: Vec<PageDocument>,
        pub voice_profiles: Vec<VoiceProfile>,
        pub voice_dictionaries: Vec<VoiceDictionary>,
    }
}
