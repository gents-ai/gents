use anyhow::Result;
use gents_loop::tool::ToolDyn;
use gents_protocol::tool_names::CONFIG_TOOL_NAME;
use gents_store::graphql::escape_graphql_string;
use gents_store::node_scope::ContextCalls as _;
use gents_tools::builtin::self_config::*;
use gents_tools::surface::SelfConfigToolConfig;
use serde_json::{json, Value};
use std::sync::Arc;

pub fn test_plugins() -> Arc<crate::plugin::executor::PluginExecutor> {
    Arc::new(crate::plugin::executor::PluginExecutor::default())
}

pub fn config(categories: &[&str]) -> SelfConfigToolConfig {
    SelfConfigToolConfig {
        enabled: true,
        agent_did: "beh-test".to_string(),
        memory_enabled: false,
        categories: categories.iter().map(|c| c.to_string()).collect(),
        no_lockout: false,
        preview: false,
        enable_pack_install: false,
        enable_pack_authority: false,
        enable_schema_tool: false,
        process_ceiling: Default::default(),
        selected_plugins: Vec::new(),
        ceiling_plugins: None,
        registry_url: None,
        plugin_builder: None,
        ux_preview_assets: None,
    }
}

/// Grants `subject` the direct sets `GrantSet::for_recipient` gives
/// `recipient`, as the runtime owner does at init. The fixture Agent is its
/// Node's default Agent, so it holds the modeled default-Agent sets.
pub async fn grant_modeled_direct_sets(
    db: &gents_store::test_support::TestStore,
    recipient: gents_store::identity::Recipient,
    subject: &str,
) {
    let admin = gents_store::config_client::ConfigAccess::local_as(
        db.node.clone(),
        identity::Did::new(db.node_identity.did()).unwrap(),
    );
    let subject = identity::Did::new(subject).unwrap();
    gents_store::identity::GrantSet::for_recipient(recipient)
        .grant_direct(&admin, &subject)
        .await
        .unwrap();
}

/// Grants `subject` the node permissions the init Engineer holds through the
/// tool sources of its preset Tools: every self-config category and a
/// datastore query surface, as the production tool-source projection derives
/// them. A fixture Agent that authors its own Engineer-like Tools must already
/// hold these: the native held-bounded rule refuses a self-granted tool source.
pub async fn grant_engineer_tool_source_permissions(
    db: &gents_store::test_support::TestStore,
    subject: &str,
) {
    use gents_tools::surface::{EndpointScope, ToolPolicySurface};
    let mut self_config = ToolPolicySurface::secure_minimal();
    self_config.self_config = true;
    self_config.self_config_categories = EndpointScope::all();
    let mut query = ToolPolicySurface::secure_minimal();
    query.query_tools = EndpointScope::only_map(std::collections::BTreeMap::from([(
        ("tool".to_owned(), "collection".to_owned()),
        Default::default(),
    )]));
    let mut permissions = [self_config, query]
        .iter()
        .flat_map(|surface| surface.covered_node_operation_sources(false))
        .map(|source| source.permission)
        .collect::<Vec<_>>();
    permissions.sort_by_key(|permission| permission.as_str());
    permissions.dedup();
    let admin = gents_store::config_client::ConfigAccess::local_as(
        db.node.clone(),
        identity::Did::new(db.node_identity.did()).unwrap(),
    );
    let subject = identity::Did::new(subject).unwrap();
    for permission in permissions {
        admin
            .grant_node_permission(&subject, permission)
            .await
            .unwrap();
    }
}

pub struct SelfConfigFixture {
    pub db: gents_store::test_support::TestStore,
    pub user_access: gents_store::config_client::ConfigAccess,
    pub agent: Arc<dyn gents_store::identity::NodeIdentity>,
    pub agent_did: String,
    pub node_binding: gents_documents::ConfigurationNodeBinding,
}

impl SelfConfigFixture {
    pub async fn new(name: &str) -> Self {
        let db = gents_store::test_support::TestStore::start(
            name,
            gents_session::test_support::no_lifecycle_plugins(),
        )
        .await;
        Self::from_db(db, name).await
    }

    pub async fn from_db(db: gents_store::test_support::TestStore, name: &str) -> Self {
        let signed_home = gents_documents::test_support::SignedHome::enroll(db, name).await;
        let binding = gents_inference::test_support::default_agent(&signed_home).await;
        let (db, _user, user_access) = signed_home.into_parts();
        let agent =
            gents_store::identity::resolve_agent_identity(db.node_identity.as_ref(), &binding)
                .expect("fixture Agent is derived from the held runtime");
        let response = user_access.execute("{ Node { _docID } }").await.unwrap();
        let node_binding = gents_documents::ConfigurationNodeBinding {
            node_did: identity::Did::new(db.node_identity.did()).unwrap(),
            doc_id: response["data"]["Node"][0]["_docID"]
                .as_str()
                .unwrap()
                .to_owned(),
            enabled: true,
            default_agent_did: Some(binding.agent_did.clone()),
        };
        grant_modeled_direct_sets(
            &db,
            gents_store::identity::Recipient::DefaultAgent,
            &binding.agent_did,
        )
        .await;
        Self {
            db,
            user_access,
            agent,
            agent_did: binding.agent_did,
            node_binding,
        }
    }

    /// The fixture Agent holds what the init Engineer holds through its preset
    /// Tools (`grant_engineer_tool_source_permissions`).
    pub async fn grant_engineer_tool_sources(&self) {
        grant_engineer_tool_source_permissions(&self.db, &self.agent_did).await;
    }

    pub async fn grant_selected_configuration(&self) {
        self.user_access
            .transact_write("test.self_config.grant_selected", |txn| {
                let owner = self.db.node_identity.did();
                let agent = &self.agent_did;
                Box::pin(async move {
                    gents_documents::grant_selected_self_configuration(txn, owner, agent).await
                })
            })
            .await
            .expect("User grants selected configuration to the Agent");
    }

    pub async fn install_sibling(&self, display_name: &str) -> String {
        let user = identity::Did::new(self.user_access.actor_did().unwrap()).unwrap();
        let binding = gents_store::identity::provision_agent_identity_authorized(
            &self.db.node,
            self.db.node_identity.as_ref(),
            &user,
        )
        .await
        .unwrap();
        gents_inference::test_support::install_test_agent_binding_with_access(
            self.db.node_identity.did(),
            display_name,
            &binding,
            &self.user_access,
        )
        .await;
        binding.agent_did
    }

    /// The User publishes `root` as the selected WorkspaceRoot that the Agent
    /// may use, so Tools.host.root admission has an allowed root to match.
    pub async fn publish_workspace_root(&self, root: &std::path::Path) {
        let root = std::fs::canonicalize(root).expect("canonical workspace root");
        gents_tools::surface::set_workspace_root_with_readers(
            &self.user_access,
            self.db.node_identity.did(),
            &root.to_string_lossy(),
            None,
            true,
            std::slice::from_ref(&self.agent_did),
        )
        .await
        .expect("User publishes the selected WorkspaceRoot");
    }

    /// Publishes a directory in the fixture home as this Agent's selected
    /// WorkspaceRoot. On a signed Node the WorkspaceRoot policy is always
    /// configured, so Tools with host tools need such an admitted root.
    pub async fn admitted_workspace_root(&self) -> String {
        let root = self.db.data_path().join("workspace-root");
        std::fs::create_dir_all(&root).unwrap();
        self.publish_workspace_root(&root).await;
        std::fs::canonicalize(&root)
            .unwrap()
            .to_string_lossy()
            .into_owned()
    }

    pub async fn grant_node_reader(&self) {
        self.user_access
            .add_actor_relationship(
                "Node",
                &self.node_binding.doc_id,
                "runtime_reader",
                &identity::Did::new(&self.agent_did).unwrap(),
            )
            .await
            .unwrap();
    }

    /// Lean `SelfConfig.ActorGrants.catalog`: the Node's owner gives this
    /// Agent `nodes#administrator`, the one grant of `manage_agents` on the
    /// Node.
    pub async fn grant_node_administration(&self) {
        self.user_access
            .add_actor_relationship(
                "Node",
                &self.node_binding.doc_id,
                "administrator",
                &identity::Did::new(&self.agent_did).unwrap(),
            )
            .await
            .unwrap();
    }

    pub async fn grant_account_fixture_selections(
        &self,
        documents: &[(gents_store::collection::Collection, String, bool)],
    ) {
        self.user_access
            .transact_write("test.account_choice.grant_selections", |txn| {
                Box::pin(async move {
                    let actor = identity::Did::new(&self.agent_did)?;
                    for (collection, id, write) in documents {
                        let (doc, _) = gents_documents::read_desired_state_record_in_txn(
                            txn,
                            *collection,
                            self.node_did(),
                            id,
                        )
                        .await?
                        .expect("account choice configuration exists");
                        txn.add_actor_relationship(
                            collection.graphql_type(),
                            &doc,
                            "selection_manager",
                            &actor,
                        )
                        .await?;
                        if *write {
                            txn.add_actor_relationship(
                                collection.graphql_type(),
                                &doc,
                                "writer",
                                &actor,
                            )
                            .await?;
                        }
                    }
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await
            .unwrap();
    }

    pub async fn grant_selected_backend_writer(&self) {
        let backend_id = format!("{}:backend", self.agent_did());
        let response = self.user_access.execute(&format!(
            r#"{{ InferenceBackendMetadata(filter: {{backend_id: {{_eq: "{}"}}}}) {{ _docID }} }}"#,
            escape_graphql_string(&backend_id),
        )).await.unwrap();
        let doc_id = response["data"]["InferenceBackendMetadata"][0]["_docID"]
            .as_str()
            .expect("selected backend metadata exists");
        self.user_access
            .add_actor_relationship(
                "InferenceBackendMetadata",
                doc_id,
                "writer",
                &identity::Did::new(&self.agent_did).unwrap(),
            )
            .await
            .unwrap();
    }

    pub async fn grant_agent_delete(&self) {
        gents_store::config_client::ConfigAccess::local_as(
            self.db.node.clone(),
            identity::Did::new(self.db.node_identity.did()).unwrap(),
        )
        .grant_node_permission(
            &identity::Did::new(&self.agent_did).unwrap(),
            gents_store::config_client::NodePermission::DocumentDelete,
        )
        .await
        .unwrap();
    }

    pub async fn grant_agent_relation_delete(&self) {
        gents_store::config_client::ConfigAccess::local_as(
            self.db.node.clone(),
            identity::Did::new(self.db.node_identity.did()).unwrap(),
        )
        .grant_node_permission(
            &identity::Did::new(&self.agent_did).unwrap(),
            gents_store::config_client::NodePermission::DacRelationDelete,
        )
        .await
        .unwrap();
    }

    pub async fn grant_user_relation_delete(&self) {
        let admin = gents_store::config_client::ConfigAccess::local_as(
            self.db.node.clone(),
            identity::Did::new(self.db.node_identity.did()).unwrap(),
        );
        let user = identity::Did::new(self.user_access.actor_did().unwrap()).unwrap();
        admin
            .grant_node_permission(
                &user,
                gents_store::config_client::NodePermission::DacRelationDelete,
            )
            .await
            .unwrap();
    }

    pub async fn grant_agent_schema(&self) {
        self.grant_agent_node_permissions(&[
            gents_store::config_client::NodePermission::CollectionGet,
            gents_store::config_client::NodePermission::CollectionPatch,
        ])
        .await;
    }

    /// Grants the agent each node permission, as the Node.
    pub async fn grant_agent_node_permissions(
        &self,
        permissions: &[gents_store::config_client::NodePermission],
    ) {
        let admin = self.node_access();
        let actor = identity::Did::new(&self.agent_did).unwrap();
        for permission in permissions {
            admin
                .grant_node_permission(&actor, *permission)
                .await
                .unwrap();
        }
    }

    /// The Node's own access to the store.
    pub fn node_access(&self) -> gents_store::config_client::ConfigAccess {
        gents_store::config_client::ConfigAccess::local_as(
            self.db.node.clone(),
            identity::Did::new(self.db.node_identity.did()).unwrap(),
        )
    }

    pub fn schema_tool(&self) -> gents_tools::builtin::schema_help::SchemaTool {
        self.schema_tool_at(None)
    }

    /// The agent's schema tool over the plugin home `home`, where verified
    /// source builds are kept.
    pub fn schema_tool_at(
        &self,
        home: Option<&std::path::Path>,
    ) -> gents_tools::builtin::schema_help::SchemaTool {
        gents_tools::builtin::schema_help::SchemaTool::for_managed_agent(
            self.db.node.clone(),
            self.db.node_identity.did(),
            home,
            self.agent.as_ref(),
        )
        .unwrap()
    }

    pub async fn grant_sibling_configuration(&self, sibling: &str) {
        self.grant_user_relation_delete().await;
        self.user_access
            .transact_write("test.self_config.grant_sibling", |txn| {
                let owner = self.db.node_identity.did();
                let actor = &self.agent_did;
                Box::pin(async move {
                    gents_documents::grant_selected_self_configuration(txn, owner, sibling).await?;
                    let (doc_id, _) = gents_documents::read_desired_state_record_in_txn(
                        txn,
                        gents_store::collection::Collection::Agent,
                        owner,
                        sibling,
                    )
                    .await?
                    .expect("sibling Agent exists");
                    txn.delete_actor_relationship(
                        "Agent",
                        &doc_id,
                        "config_writer",
                        &identity::Did::new(sibling)?,
                    )
                    .await?;
                    txn.add_actor_relationship(
                        "Agent",
                        &doc_id,
                        "config_writer",
                        &identity::Did::new(actor)?,
                    )
                    .await?;
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await
            .unwrap();
    }

    /// The User makes the Agent an `administrator` of `target`'s Agent, the
    /// relation that manages `session_writer` there.
    pub async fn grant_agent_administration(&self, target: &str) {
        self.user_access
            .transact_write("test.self_config.grant_agent_administration", |txn| {
                let owner = self.db.node_identity.did();
                let actor = &self.agent_did;
                Box::pin(async move {
                    let (doc_id, _) = gents_documents::read_desired_state_record_in_txn(
                        txn,
                        gents_store::collection::Collection::Agent,
                        owner,
                        target,
                    )
                    .await?
                    .expect("target Agent exists");
                    txn.add_actor_relationship(
                        "Agent",
                        &doc_id,
                        "administrator",
                        &identity::Did::new(actor)?,
                    )
                    .await?;
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await
            .unwrap();
    }

    pub async fn grant_pack_install(&self) {
        self.grant_pack_install_to(&self.agent_did).await;
    }

    pub async fn grant_pack_install_to(&self, agent_did: &str) {
        use gents_documents::apply_desired_state_plan;
        use gents_documents::{
            read_desired_state_record_in_txn, DesiredStateApplyDocument, DesiredStateApplyPlan,
        };
        let tools_id = format!("{agent_did}:tools");
        self.user_access
            .transact_write("test.self_config.grant_pack_install", |txn| {
                let tools_id = &tools_id;
                let owner = self.db.node_identity.did();
                Box::pin(async move {
                    let (_, mut tools) = read_desired_state_record_in_txn(
                        txn,
                        gents_store::collection::Collection::Tools,
                        owner,
                        tools_id,
                    )
                    .await?
                    .expect("selected Tools exists");
                    tools["self_config"] =
                        json!({"enable_self_config": true, "enable_pack_install": true});
                    let plan = DesiredStateApplyPlan::new(vec![DesiredStateApplyDocument {
                        collection: gents_store::collection::Collection::Tools,
                        add: tools.clone(),
                        update: tools,
                    }])?;
                    apply_desired_state_plan(
                        txn,
                        &plan,
                        &gents_inference::resolved::ProviderProfilePolicy,
                    )
                    .await
                })
            })
            .await
            .unwrap();
    }

    pub fn agent_did(&self) -> &str {
        &self.agent_did
    }

    pub fn node_did(&self) -> &str {
        self.db.node_identity.did()
    }

    /// Make the fixture User the native admin, as init makes the init User
    /// (`Identity.GrantSets.only_init_user_is_admin`).
    pub async fn grant_user_native_admin(&self) {
        let owner = gents_store::config_client::ConfigAccess::local_as(
            self.db.node.clone(),
            identity::Did::new(self.db.node_identity.did()).unwrap(),
        );
        owner
            .grant_node_admin(&identity::Did::new(self.user_access.actor_did().unwrap()).unwrap())
            .await
            .unwrap();
    }

    /// Turn native node ACP off as its owner, keeping its relationships.
    pub async fn disable_native_nac(&self) {
        let owner = defra_core::RequestContext::default()
            .with_identity(Some(self.db.node_identity.did().to_string()));
        self.db.node.disable_nac_as(&owner).await.unwrap();
    }

    /// The fixture Agent's own signed access.
    pub fn agent_access(&self) -> gents_store::config_client::ConfigAccess {
        gents_store::config_client::ConfigAccess::local_managed_agent(
            self.db.node.clone(),
            identity::Did::new(&self.agent_did).unwrap(),
            self.agent.as_ref(),
        )
        .unwrap()
    }

    pub fn user_access(&self) -> &gents_store::config_client::ConfigAccess {
        &self.user_access
    }

    pub async fn update_signed_configuration(
        &self,
        collection: gents_store::collection::Collection,
        id: &str,
        patch: Value,
    ) {
        let schema = match collection {
            gents_store::collection::Collection::AgentContext => {
                gents_protocol::schemas::AGENT_CONTEXT
            }
            gents_store::collection::Collection::InferenceProfile => {
                gents_protocol::schemas::INFERENCE_PROFILE
            }
            gents_store::collection::Collection::Node => gents_protocol::schemas::NODE,
            gents_store::collection::Collection::DefaultAgentSelection => {
                gents_protocol::schemas::DEFAULT_AGENT_SELECTION
            }
            gents_store::collection::Collection::Tools => gents_protocol::schemas::TOOLS,
            _ => panic!("no fixture schema for {}", collection.graphql_type()),
        };
        self.user_access
            .transact_write("test.self_config.signed_fixture_update", |txn| {
                let patch = &patch;
                Box::pin(async move {
                    let (doc, _) = gents_documents::read_desired_state_record_in_txn(
                        txn, collection, self.node_did(), id,
                    )
                    .await?
                    .expect("fixture document exists");
                    let name = collection.graphql_type();
                    let doc = gents_store::graphql::escape_graphql_string(&doc);
                    txn.execute_client_signed_update(
                        &format!(r#"mutation($input: {name}MutationInputArg!) {{ update_{name}(docID: "{doc}", input: $input) {{ _docID }} }}"#),
                        &json!({"input": patch}),
                        schema,
                    )
                    .await?;
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await
            .unwrap();
    }

    pub fn core(&self) -> SelfConfigCore {
        SelfConfigCore::new(
            self.db.node.clone(),
            self.db.node_identity.did().to_owned(),
            self.agent_did.clone(),
        )
        .unwrap()
        .with_runtime_identity(Some(self.db.node_identity.clone()))
        .with_agent_signer(self.agent.managed_agent_signer())
        .with_node_binding(Some(self.node_binding.clone()))
    }

    pub async fn add_collection(&self, sdl: &str) {
        self.node_access()
            .add_collection(&gents_protocol::schemas::HomePolicyIds::node_store().render(sdl))
            .await
            .unwrap();
    }

    pub fn tools(&self, categories: &[&str]) -> Vec<Box<dyn ToolDyn>> {
        let mut grants = config(categories);
        grants.agent_did = self.agent_did.clone();
        grants.preview = true;
        self.tools_with_config(&grants)
    }

    pub fn tools_with_config(&self, grants: &SelfConfigToolConfig) -> Vec<Box<dyn ToolDyn>> {
        self.tools_with_plugins(grants, test_plugins())
    }

    pub fn tools_with_plugins(
        &self,
        grants: &SelfConfigToolConfig,
        plugins: Arc<crate::plugin::executor::PluginExecutor>,
    ) -> Vec<Box<dyn ToolDyn>> {
        self.built(grants, plugins, Arc::default())
    }

    /// The config tool as a surface builds it for a caller whose catalog
    /// `skill_pointers` holds.
    pub fn tools_with_skills(
        &self,
        grants: &SelfConfigToolConfig,
        skill_pointers: Arc<gents_tools::skill_pointer::SkillPointers>,
    ) -> Vec<Box<dyn ToolDyn>> {
        self.built(grants, test_plugins(), skill_pointers)
    }

    fn built(
        &self,
        grants: &SelfConfigToolConfig,
        plugins: Arc<crate::plugin::executor::PluginExecutor>,
        skill_pointers: Arc<gents_tools::skill_pointer::SkillPointers>,
    ) -> Vec<Box<dyn ToolDyn>> {
        assert_eq!(grants.agent_did, self.agent_did);
        build_self_config_tools_with_runtime(
            SelfConfigRuntime {
                usage_cache: Arc::default(),
                node: self.db.node.clone(),
                node_did: self.db.node_identity.did().to_owned(),
                identity: Some(self.agent.clone()),
                runtime_identity: Some(self.db.node_identity.clone()),
                plugins,
                tasks: Arc::new(gents_tools::task_run::NoTaskRunService),
                skill_pointers,
            },
            grants,
            Some(self.node_binding.clone()),
        )
    }
}

/// Every config tool access is the invoking Agent's managed signer (Lean
/// `Identity.AgentBlockSigning.configToolRoute`); the modeled cases name the
/// actor and signer each core is built with.
pub async fn config_call(
    tools: &[Box<dyn ToolDyn>],
    argv: &[&str],
) -> Result<String, gents_loop::tool::ToolError> {
    tools
        .iter()
        .find(|tool| tool.name() == CONFIG_TOOL_NAME)
        .expect("config registered")
        .call(
            json!({ "argv": argv }).to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
}

/// A digest names a stored pack. One the store does not hold is answered
/// with where a just-built pack is, not an OS error and a home path.
pub fn node_identity(label: &str) -> std::sync::Arc<dyn gents_store::identity::NodeIdentity> {
    let tempdir = tempfile::tempdir().expect("identity tempdir");
    std::sync::Arc::new(
        gents_store::identity::KeyIdentity::load_or_create(
            tempdir.path().join(format!("{label}.key")),
            None,
        )
        .expect("test identity"),
    )
}

pub async fn call_config_tool(
    tools: &[Box<dyn gents_loop::tool::ToolDyn>],
    argv: Vec<String>,
) -> Result<String, String> {
    let tool = tools
        .iter()
        .find(|tool| tool.name() == CONFIG_TOOL_NAME)
        .expect("config registered");
    tool.call(
        json!({"argv": argv}).to_string(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .map_err(|error| format!("{error:#}"))
}

pub fn take_agent_tool(
    tools: Vec<Box<dyn gents_loop::tool::ToolDyn>>,
) -> Box<dyn gents_loop::tool::ToolDyn> {
    tools
        .into_iter()
        .find(|tool| tool.name() == CONFIG_TOOL_NAME)
        .expect("config registered")
}
