use gents_documents::{
    AgentContext, AgentTargetDocument, AgentTools, BashMode, BashTools, BuiltInTools,
    DatastoreToolSurfaceDocument, DatastoreTools, FileToolMode, FileTools, HostTools,
    SurfaceToolDecl, Tools,
};
use gents_session::command_policy::CommandExecutionMode;

use super::{engineer_self_config, ENGINEER_AGENT_TAG};

pub const ENGINEER_TARGET_ID: &str = "engineer";
pub const ENGINEER_DISPLAY_NAME: &str = "The Engineer";
pub const ENGINEER_DESCRIPTION: &str =
    "Builds what you need on this node: apps, automations and teams of agents.";

pub struct DefaultEngineerDocuments {
    pub tools: Tools,
    pub context: AgentContext,
    pub display_name: String,
    pub description: String,
    pub tags: Vec<String>,
    pub surface: DatastoreToolSurfaceDocument,
    pub own_target: AgentTargetDocument,
}

pub fn engineer_tools(
    tools: &mut Tools,
    node_did: &str,
    agent_did: &str,
    enable_defra_query: bool,
) -> (DatastoreToolSurfaceDocument, AgentTargetDocument) {
    let surface_id = "engineer-mailbox".to_string();
    let own_target = AgentTargetDocument {
        target_id: ENGINEER_TARGET_ID.to_string(),
        node_did: node_did.to_string(),
        target_node_did: node_did.to_string(),
        agent_did: agent_did.to_string(),
        name: ENGINEER_TARGET_ID.to_string(),
        description: Some(
            "Spawn an Engineer subagent in its own session for a focused standalone subtask (research, plugin, page, verification) and return its result."
                .to_string(),
        ),
        tags: Vec::new(),
    };
    tools.agents = Some(AgentTools {
        target_ids: vec![own_target.target_id.clone()],
        enabled: Some(true),
    });
    let built_ins = tools.built_ins.get_or_insert_with(Default::default);
    built_ins.enable_session_history_tool = Some(true);
    built_ins.enable_schema_tool = Some(true);
    built_ins.enable_p2p_tool = Some(true);
    built_ins.enable_p2p_mutations = Some(true);
    let datastore = tools.datastore.get_or_insert_with(Default::default);
    datastore.enable_defra_query = Some(enable_defra_query);
    datastore.datastore_tool_surface_ids = Some(vec![surface_id.clone()]);
    let surface = DatastoreToolSurfaceDocument {
        surface_id,
        node_did: node_did.to_string(),
        display_name: Some("Engineer escalations".to_string()),
        enabled: true,
        entries: Some(vec![SurfaceToolDecl::Create(
            gents_documents::mailbox_write_decl::canonical_mailbox_write_decl(),
        )]),
        created_at: None,
        tags: Vec::new(),
    };
    (surface, own_target)
}

pub fn wide_open_tools_id_for_node(node_did: &str) -> String {
    format!("{node_did}:wide-open")
}

pub fn wide_open_tools_document(node_did: &str) -> Tools {
    Tools {
        tools_id: wide_open_tools_id_for_node(node_did),
        node_did: node_did.to_string(),
        display_name: Some("Database queries and context budget".to_string()),
        built_ins: Some(BuiltInTools {
            enable_context_budget: Some(true),
            ..Default::default()
        }),
        datastore: Some(DatastoreTools {
            enable_defra_query: Some(true),
            ..Default::default()
        }),
        ..Default::default()
    }
}

pub fn default_engineer_documents(
    node_did: &str,
    agent_did: &str,
    tools_id: &str,
    context_id: &str,
) -> DefaultEngineerDocuments {
    default_engineer_documents_with_options(
        node_did,
        agent_did,
        tools_id,
        context_id,
        None,
        true,
        Vec::new(),
    )
}

pub fn default_engineer_documents_with_options(
    node_did: &str,
    agent_did: &str,
    tools_id: &str,
    context_id: &str,
    pinned_tool_root: Option<std::path::PathBuf>,
    enable_defra_query: bool,
    defra_query_collections: Vec<String>,
) -> DefaultEngineerDocuments {
    let mut tools = Tools {
        tools_id: tools_id.to_string(),
        node_did: node_did.to_string(),
        display_name: Some("Standard Write Tools".to_string()),
        host: Some(HostTools {
            root: pinned_tool_root.map(|path| path.to_string_lossy().to_string()),
            files: Some(FileTools {
                mode: FileToolMode::ReadWrite,
                ..Default::default()
            }),
            bash: Some(BashTools {
                mode: BashMode::Unrestricted,
                execution_mode: Some(CommandExecutionMode::WorkspaceWrite),
                background_enabled: true,
                ..Default::default()
            }),
            cli: Vec::new(),
            max_instruction_chars: None,
            max_background_tool_calls: None,
        }),
        remote: None,
        agents: None,
        built_ins: Some(BuiltInTools {
            enable_goal_tools: None,
            enable_goal_creation: None,
            enable_session_history_tool: None,
            enable_memory_tool: None,
            memory_recall: None,
            enable_external_import_tool: None,
            enable_schema_tool: None,
            enable_p2p_tool: None,
            enable_p2p_mutations: None,
            enable_context_budget: None,
        }),
        datastore: Some(DatastoreTools {
            write_collections: None,
            enable_defra_query: Some(false),
            defra_query_collections: (!defra_query_collections.is_empty())
                .then_some(defra_query_collections),
            datastore_tool_surface_ids: None,
        }),
        integrations: None,
        self_config: Some(engineer_self_config()),
        tags: Vec::new(),
        hidden_tool_names: Vec::new(),
    };
    let (surface, own_target) = engineer_tools(&mut tools, node_did, agent_did, enable_defra_query);
    let context = AgentContext {
        context_id: context_id.to_owned(),
        node_did: node_did.to_owned(),
        display_name: Some(ENGINEER_DISPLAY_NAME.to_owned()),
        description: None,
        system_prompt: Some(gents_core_packs::engineer_prompt().to_string()),
        tools_id: Some(tools_id.to_owned()),
        message_time_mode: None,
        compaction_id: None,
        skill_ids: Vec::new(),
        tags: Vec::new(),
    };
    DefaultEngineerDocuments {
        tools,
        context,
        display_name: ENGINEER_DISPLAY_NAME.to_owned(),
        description: ENGINEER_DESCRIPTION.to_owned(),
        tags: vec![ENGINEER_AGENT_TAG.to_string()],
        surface,
        own_target,
    }
}
