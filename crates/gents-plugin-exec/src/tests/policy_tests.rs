//! Native end-to-end tests for the `policy` resource. The Engineer's
//! managed-Agent signer drives a signed node, and DefraDB's held-bounded NAC
//! rule decides every change; these tests assert the receipts and refusals
//! the command reports around those decisions.

use gents_protocol::tool_names::CONFIG_TOOL_NAME;
use serde_json::{json, Value};

use std::sync::Arc;

use gents_documents::ConfigurationNodeBinding;
use gents_loop::tool::{ToolDyn, ToolError};
use gents_store::config_client::{ConfigAccess, NodePermission};
use gents_store::identity::NodeIdentity;
use gents_tools::builtin::self_config::{build_self_config_tools_with_runtime, SelfConfigRuntime};
use gents_tools::surface::SelfConfigToolConfig;

/// A signed node whose Engineer is the fixture Agent, reached through the
/// managed-Agent signer the config tool uses. The Agent's own baseline grants
/// come from its published document; every other node permission is granted
/// here by the runtime owner, as a User's init would.
struct PolicyFixture {
    db: gents_store::test_support::TestStore,
    user_access: ConfigAccess,
    agent: Arc<dyn NodeIdentity>,
    agent_did: String,
    node_binding: ConfigurationNodeBinding,
}

impl PolicyFixture {
    async fn new(name: &str) -> Self {
        let signed_home = gents_documents::test_support::SignedHome::start(
            name,
            gents_session::test_support::no_lifecycle_plugins(),
        )
        .await;
        let binding = gents_inference::test_support::default_agent(&signed_home).await;
        let (db, _user, user_access) = signed_home.into_parts();
        let agent =
            gents_store::identity::resolve_agent_identity(db.node_identity.as_ref(), &binding)
                .expect("fixture Agent is derived from the held runtime");
        let response = user_access.execute("{ Node { _docID } }").await.unwrap();
        let node_binding = ConfigurationNodeBinding {
            node_did: ::identity::Did::new(db.node_identity.did()).unwrap(),
            doc_id: response["data"]["Node"][0]["_docID"]
                .as_str()
                .unwrap()
                .to_owned(),
            enabled: true,
            default_agent_did: Some(binding.agent_did.clone()),
        };
        Self {
            db,
            user_access,
            agent,
            agent_did: binding.agent_did,
            node_binding,
        }
    }

    fn admin(&self) -> ConfigAccess {
        ConfigAccess::local_as(
            self.db.node.clone(),
            ::identity::Did::new(self.db.node_identity.did()).unwrap(),
        )
    }

    /// Grants the Engineer each permission as the runtime owner.
    async fn grant_engineer(&self, permissions: &[NodePermission]) {
        let engineer = ::identity::Did::new(self.agent_did.clone()).unwrap();
        for permission in permissions {
            self.admin()
                .grant_node_permission(&engineer, *permission)
                .await
                .unwrap();
        }
    }

    /// Grants the Engineer its modeled default-Agent sets, as init does, then
    /// each extra permission as the runtime owner.
    async fn grant_engineer_sets(&self, extra: &[NodePermission]) {
        crate::test_support::grant_modeled_direct_sets(
            &self.db.node,
            self.db.node_identity.did(),
            gents_store::identity::Recipient::DefaultAgent,
            &self.agent_did,
        )
        .await;
        self.grant_engineer(extra).await;
    }

    /// Publishes a second Agent through the User, as `install_sibling` does.
    async fn install_sibling(&self, display_name: &str) -> String {
        self.install_sibling_binding(display_name).await.agent_did
    }

    /// A sibling Agent's own managed-Agent access, as its tools act.
    async fn install_sibling_access(&self, display_name: &str) -> (String, ConfigAccess) {
        let binding = self.install_sibling_binding(display_name).await;
        let identity =
            gents_store::identity::resolve_agent_identity(self.db.node_identity.as_ref(), &binding)
                .expect("the sibling is derived from the held runtime");
        let access = ConfigAccess::local_managed_agent(
            self.db.node.clone(),
            ::identity::Did::new(binding.agent_did.clone()).unwrap(),
            identity.as_ref(),
        )
        .unwrap();
        (binding.agent_did, access)
    }

    async fn install_sibling_binding(
        &self,
        display_name: &str,
    ) -> gents_protocol::agent_identity::AgentIdentityBinding {
        let user = ::identity::Did::new(self.user_access.actor_did().unwrap()).unwrap();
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
        binding
    }

    async fn agent_doc_id(&self, agent_did: &str) -> String {
        let query = format!(
            r#"{{ Agent(filter: {{agent_did: {{_eq: "{}"}}}}) {{ _docID }} }}"#,
            gents_store::graphql::escape_graphql_string(agent_did),
        );
        let response = self.user_access.execute(&query).await.unwrap();
        response["data"]["Agent"][0]["_docID"]
            .as_str()
            .expect("the Agent document exists")
            .to_owned()
    }

    /// The config tool as an Agent with `categories`, the policy grant
    /// `no_lockout` setting, and the managed-Agent signer.
    fn tools(&self, categories: &[&str], no_lockout: bool) -> Vec<Box<dyn ToolDyn>> {
        let config = SelfConfigToolConfig {
            enabled: true,
            agent_did: self.agent_did.clone(),
            memory_enabled: false,
            categories: categories.iter().map(|c| c.to_string()).collect(),
            no_lockout,
            preview: false,
            enable_pack_install: false,
            enable_pack_authority: false,
            write_collections: std::collections::BTreeSet::new(),
            enable_schema_tool: false,
            host_bash_write: false,
            process_ceiling: Default::default(),
            selected_plugins: Vec::new(),
            ceiling_plugins: None,
            registry_url: None,
            plugin_builder: None,
            ux_preview_assets: None,
            tenant_bounded: false,
            tenant_catalog_acp: false,
        };
        build_self_config_tools_with_runtime(
            SelfConfigRuntime {
                usage_cache: Arc::default(),
                node: self.db.node.clone(),
                node_did: self.db.node_identity.did().to_owned(),
                identity: Some(self.agent.clone()),
                runtime_identity: Some(self.db.node_identity.clone()),
                plugins: Arc::new(crate::executor::PluginExecutor::default()),
                tasks: Arc::new(gents_session::task_run::NoTaskRunService),
                skill_pointers: Arc::default(),
            },
            &config,
            Some(self.node_binding.clone()),
        )
    }
}

fn config(tools: &[Box<dyn ToolDyn>]) -> &dyn ToolDyn {
    tools
        .iter()
        .find(|tool| tool.name() == CONFIG_TOOL_NAME)
        .expect("config tool is registered")
        .as_ref()
}

/// `Ok` is the receipt object; `Err` is the typed failure object, whose
/// `recovery.next_call` names the next command.
async fn run(tool: &dyn ToolDyn, argv: Value) -> std::result::Result<Value, Value> {
    match tool
        .call(
            argv.to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
    {
        Ok(text) => Ok(serde_json::from_str(&text).expect("policy success is JSON")),
        Err(ToolError::ToolCallError(error)) => {
            Err(serde_json::from_str(&error.to_string()).expect("policy failure is typed JSON"))
        }
        Err(error) => panic!("unexpected tool error: {error}"),
    }
}

fn policy_get(subject: &str) -> Value {
    json!({"argv": ["policy", "get", "--subject", subject]})
}

fn grant_node(subject: &str, permission: &str) -> Value {
    json!({"argv": ["policy", "grant", "--subject", subject, "--permission", permission]})
}

fn revoke_node(subject: &str, permission: &str) -> Value {
    json!({"argv": ["policy", "revoke", "--subject", subject, "--permission", permission]})
}

fn permission_names(view: &Value) -> Vec<String> {
    view["node_permissions"]
        .as_array()
        .expect("node_permissions list")
        .iter()
        .map(|entry| entry["permission"].as_str().unwrap().to_owned())
        .collect()
}

fn assert_refused_with_policy_get(failure: &Value, verb: &str, permission: &str) {
    let message = failure["error"].as_str().expect("error message");
    assert!(
        message.contains(&format!(
            "policy {verb} refused for node permission {permission}"
        )),
        "{message}"
    );
    assert_eq!(
        failure["recovery"]["next_call"],
        json!({"argv": ["policy", "get"]}),
        "{failure}"
    );
}

#[nuclei::test]
async fn engineer_grants_held_permission_to_sibling_and_policy_get_shows_it() {
    let fixture = PolicyFixture::new("policy-grant-held").await;
    let sibling = fixture.install_sibling("Reviewer").await;
    // The policy delegate set holds get-collection.
    fixture.grant_engineer_sets(&[]).await;
    let tools = fixture.tools(&["policy"], false);
    let tool = config(&tools);

    let receipt = run(tool, grant_node(&sibling, "get-collection"))
        .await
        .expect("a held permission under add-nac-relation is admitted");
    assert_eq!(
        receipt["answer"].as_str().unwrap(),
        format!("Granted node permission get-collection to {sibling}.")
    );
    let access = receipt["effective_access"].as_str().unwrap();
    assert!(
        access.contains("still holds it through: direct grant"),
        "{access}"
    );
    assert_eq!(receipt["metadata"]["acting_agent_did"], fixture.agent_did);
    assert_eq!(receipt["metadata"]["subject_did"], sibling);
    assert!(receipt["config_execution"].is_object(), "{receipt}");

    let view = run(tool, policy_get(&sibling)).await.unwrap();
    let granted = view["node_permissions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["permission"] == "get-collection" && entry["via"] == "direct grant");
    assert!(granted, "{view}");
}

#[nuclei::test]
async fn engineer_grant_of_non_held_permission_is_refused_naming_policy_get() {
    let fixture = PolicyFixture::new("policy-grant-not-held").await;
    let sibling = fixture.install_sibling("Reviewer").await;
    fixture.grant_engineer_sets(&[]).await;
    let tools = fixture.tools(&["policy"], false);
    let tool = config(&tools);

    let failure = run(tool, grant_node(&sibling, "delete-document"))
        .await
        .expect_err("the Engineer does not hold delete-document");
    assert_refused_with_policy_get(&failure, "grant", "delete-document");
    let message = failure["error"].as_str().unwrap();
    assert!(message.contains("You hold:"), "{message}");
    assert!(message.contains("add-nac-relation"), "{message}");

    let view = run(tool, policy_get(&sibling)).await.unwrap();
    assert!(
        !permission_names(&view).contains(&"delete-document".to_owned()),
        "{view}"
    );
}

#[nuclei::test]
async fn engineer_grant_of_admin_class_permission_is_refused_even_when_held() {
    let fixture = PolicyFixture::new("policy-grant-admin-class").await;
    let sibling = fixture.install_sibling("Reviewer").await;
    // The Engineer holds the admin-class permissions it tries to delegate, so
    // only the admin-class rule can refuse these grants.
    fixture
        .grant_engineer_sets(&[NodePermission::DacBypass])
        .await;
    let tools = fixture.tools(&["policy"], false);
    let tool = config(&tools);

    for permission in ["bypass-dac", "add-nac-relation"] {
        let failure = run(tool, grant_node(&sibling, permission))
            .await
            .expect_err("admin-class permissions are never delegated");
        assert_refused_with_policy_get(&failure, "grant", permission);
    }

    let view = run(tool, policy_get(&sibling)).await.unwrap();
    let names = permission_names(&view);
    assert!(!names.contains(&"bypass-dac".to_owned()), "{view}");
    assert!(!names.contains(&"add-nac-relation".to_owned()), "{view}");
}

#[nuclei::test]
async fn engineer_revokes_held_permission_and_receipt_states_access_honestly() {
    let fixture = PolicyFixture::new("policy-revoke-held").await;
    let sibling = fixture.install_sibling("Reviewer").await;
    fixture
        .grant_engineer_sets(&[NodePermission::DocumentDelete])
        .await;
    let tools = fixture.tools(&["policy"], false);
    let tool = config(&tools);
    run(tool, grant_node(&sibling, "delete-document"))
        .await
        .expect("grant succeeds before the revoke");

    let receipt = run(tool, revoke_node(&sibling, "delete-document"))
        .await
        .expect("a held permission under delete-nac-relation is revoked");
    assert_eq!(
        receipt["answer"].as_str().unwrap(),
        format!("Revoked node permission delete-document from {sibling}.")
    );
    assert_eq!(
        receipt["effective_access"].as_str().unwrap(),
        "The subject no longer holds it through any path."
    );
    let assumptions = receipt["assumptions"].as_array().unwrap();
    assert!(
        assumptions.iter().any(|note| note
            .as_str()
            .unwrap()
            .contains("Grants carry no provenance")),
        "{receipt}"
    );

    let view = run(tool, policy_get(&sibling)).await.unwrap();
    assert!(
        !permission_names(&view).contains(&"delete-document".to_owned()),
        "{view}"
    );
}

#[nuclei::test]
async fn policy_explain_names_the_real_denial_and_the_grant_that_would_allow_it() {
    let fixture = PolicyFixture::new("policy-explain-denial").await;
    let sibling = fixture.install_sibling("Reviewer").await;
    fixture.grant_engineer_sets(&[]).await;
    let tools = fixture.tools(&["policy"], false);
    let tool = config(&tools);

    // Self: the Engineer does not hold delete-document, so the denial is real.
    let denial = run(
        tool,
        json!({"argv": ["policy", "explain", "--permission", "delete-document"]}),
    )
    .await
    .unwrap();
    assert_eq!(
        denial["answer"].as_str().unwrap(),
        "no: you do not hold node permission delete-document."
    );
    let how = denial["how_to_proceed"].as_str().unwrap();
    assert!(
        how.contains("You do not hold delete-document, so you cannot delegate it."),
        "{how}"
    );

    // Admin-class: the explanation says delegation never applies.
    let admin_class = run(
        tool,
        json!({"argv": ["policy", "explain", "--permission", "bypass-dac"]}),
    )
    .await
    .unwrap();
    let how = admin_class["how_to_proceed"].as_str().unwrap();
    assert!(how.contains("admin-class"), "{how}");

    // A held permission with add-nac-relation names the grant that allows it.
    fixture
        .grant_engineer(&[NodePermission::DocumentDelete])
        .await;
    let allowed_path = run(
        tool,
        json!({"argv": ["policy", "explain", "--subject", sibling, "--permission", "delete-document"]}),
    )
    .await
    .unwrap();
    let how = allowed_path["how_to_proceed"].as_str().unwrap();
    assert!(
        how.contains(&format!(
            "policy grant --subject {sibling} --permission delete-document"
        )),
        "{how}"
    );
}

#[nuclei::test]
async fn explain_reports_missing_add_nac_relation_when_permission_is_held() {
    let fixture = PolicyFixture::new("policy-explain-no-operation").await;
    let sibling = fixture.install_sibling("Reviewer").await;
    fixture
        .grant_engineer(&[
            NodePermission::NacStatus,
            NodePermission::CollectionGet,
            NodePermission::DocumentDelete,
        ])
        .await;
    let tools = fixture.tools(&["policy"], false);
    let tool = config(&tools);

    let explained = run(
        tool,
        json!({"argv": ["policy", "explain", "--subject", sibling, "--permission", "delete-document"]}),
    )
    .await
    .unwrap();
    let how = explained["how_to_proceed"].as_str().unwrap();
    assert!(
        how.contains("You hold the permission but not add-nac-relation"),
        "{how}"
    );
}

#[nuclei::test]
async fn agent_without_policy_category_is_refused_even_with_native_operation() {
    let fixture = PolicyFixture::new("policy-no-category").await;
    let sibling = fixture.install_sibling("Reviewer").await;
    fixture.grant_engineer_sets(&[]).await;
    // Native grants alone do not open the resource; the category gate applies first.
    let tools = fixture.tools(&["tools"], false);
    let tool = config(&tools);

    let grant = run(tool, grant_node(&sibling, "get-collection"))
        .await
        .expect_err("policy is not granted to this Agent");
    assert!(
        grant["error"]
            .as_str()
            .unwrap()
            .contains("policy configuration is not granted"),
        "{grant}"
    );
    let get = run(tool, policy_get(&sibling))
        .await
        .expect_err("policy get is gated by the same category");
    assert!(
        get["error"]
            .as_str()
            .unwrap()
            .contains("policy configuration is not granted"),
        "{get}"
    );
}

#[nuclei::test]
async fn policy_get_on_another_subject_is_refused_without_nac_status() {
    let fixture = PolicyFixture::new("policy-read-refusal").await;
    let sibling = fixture.install_sibling("Reviewer").await;
    let tools = fixture.tools(&["policy"], false);
    let tool = config(&tools);

    let failure = run(tool, policy_get(&sibling))
        .await
        .expect_err("another subject's grants need NacStatus");
    let message = failure["error"].as_str().unwrap();
    assert!(
        message.contains("cannot read the node permissions of"),
        "{message}"
    );
    assert_eq!(
        failure["recovery"]["next_call"],
        json!({"argv": ["policy", "get"]})
    );
    // Reading your own permissions needs no NacStatus.
    run(tool, json!({"argv": ["policy", "get"]}))
        .await
        .expect("policy get on self is always readable");
}

#[nuclei::test]
async fn engineer_grants_document_relation_through_manager_relation() {
    let fixture = PolicyFixture::new("policy-document-relation").await;
    let reviewer = fixture.install_sibling("Reviewer").await;
    let helper = fixture.install_sibling("Helper").await;
    fixture.grant_engineer_sets(&[]).await;
    // `administrator` on an Agent manages `config_writer`, so the Engineer
    // may add or remove that relation on this document and nothing else.
    let doc = fixture.agent_doc_id(&reviewer).await;
    fixture
        .user_access
        .add_actor_relationship(
            "Agent",
            &doc,
            "administrator",
            &::identity::Did::new(fixture.agent_did.clone()).unwrap(),
        )
        .await
        .unwrap();
    let tools = fixture.tools(&["policy"], false);
    let tool = config(&tools);
    let argv = |verb: &str, subject: &str| {
        json!({"argv": [
            "policy", verb,
            "--collection", "Agent",
            "--doc", doc.as_str(),
            "--relation", "config_writer",
            "--subject", subject,
        ]})
    };

    let receipt = run(tool, argv("grant", &helper))
        .await
        .expect("a manager of config_writer may grant it on the document");
    assert_eq!(
        receipt["answer"].as_str().unwrap(),
        format!("Granted relation config_writer on Agent document {doc} to {helper}.")
    );
    assert_eq!(
        receipt["effective_access"].as_str().unwrap(),
        "A direct relationship of this kind remains for the subject on this document."
    );

    let check = run(tool, argv("check", &helper)).await.unwrap();
    assert!(
        check["answer"].as_str().unwrap().starts_with("yes:"),
        "{check}"
    );

    let revoked = run(tool, argv("revoke", &helper))
        .await
        .expect("the same manager may revoke the direct relation");
    let access = revoked["effective_access"].as_str().unwrap();
    assert!(
        access.contains("was not evaluated"),
        "a removed direct relation must not claim the subject lost every path: {access}"
    );
}

#[nuclei::test]
async fn policy_revoke_of_own_lockout_permissions_is_refused_under_no_lockout() {
    let fixture = PolicyFixture::new("policy-self-lockout").await;
    fixture
        .grant_engineer_sets(&[NodePermission::DocumentDelete])
        .await;
    let tools = fixture.tools(&["policy"], true);
    let tool = config(&tools);
    let self_revoke =
        |permission: &str| json!({"argv": ["policy", "revoke", "--permission", permission]});

    // The Agent's baseline read grant is kept against its own revoke.
    let baseline = run(tool, self_revoke("read-document"))
        .await
        .expect_err("self_config_no_lockout keeps the baseline read grant");
    assert!(
        baseline["error"]
            .as_str()
            .unwrap()
            .contains("self_config_no_lockout keeps node permission read-document on this agent"),
        "{baseline}"
    );

    // The policy delegation grant is also kept against its own revoke.
    let delegation = run(tool, self_revoke("add-nac-relation"))
        .await
        .expect_err("self_config_no_lockout keeps the delegation grant");
    assert!(
        delegation["error"]
            .as_str()
            .unwrap()
            .contains("self_config_no_lockout keeps node permission add-nac-relation"),
        "{delegation}"
    );

    // The delegate's get-collection is kept too: native relationship changes
    // outside a transaction require it.
    let read = run(tool, self_revoke("get-collection"))
        .await
        .expect_err("self_config_no_lockout keeps the delegate's get-collection");
    assert!(
        read["error"]
            .as_str()
            .unwrap()
            .contains("self_config_no_lockout keeps node permission get-collection"),
        "{read}"
    );

    // A permission outside the protected sets may still be revoked from self.
    let receipt = run(tool, self_revoke("delete-document"))
        .await
        .expect("an unprotected permission may be revoked from self");
    assert_eq!(
        receipt["answer"].as_str().unwrap(),
        "Revoked node permission delete-document from you."
    );
}

/// Lean `SelfConfig.catalog_refusal_words_name_the_node` and
/// `catalog_is_not_self_granted`: the refusal's words are words the policy
/// tool answers for the Node, and its next call confirms what the Agent holds.
#[nuclei::test]
async fn the_catalog_refusal_names_what_the_policy_tool_answers() {
    let fixture = PolicyFixture::new("policy-catalog-words").await;
    fixture.grant_engineer_sets(&[]).await;
    let tools = fixture.tools(&["agent", "policy"], false);
    let tool = config(&tools);
    let [permission, administrator] = gents_protocol::operations::agent::CATALOG_REFUSAL_WORDS;
    let check = |word: &str| json!({"argv": ["policy", "check", "--permission", word]});

    let refusal = run(
        tool,
        json!({"argv": ["agent", "default", fixture.agent_did]}),
    )
    .await
    .expect_err("an Agent without the catalog cannot choose the default");
    let message = refusal["error"].as_str().unwrap();
    for word in [permission, administrator] {
        assert!(message.contains(word), "{message}");
    }
    assert!(
        message.contains(&format!(
            "policy grant --subject {} --permission {administrator}",
            fixture.agent_did
        )),
        "{message}"
    );
    assert!(
        message.contains("gents config agent grant-node-admin"),
        "{message}"
    );
    assert_eq!(refusal["recovery"]["next_call"], check(permission));

    let lacking = run(tool, check(permission))
        .await
        .expect("the refusal's next call is answered");
    assert!(
        lacking["answer"].as_str().unwrap().starts_with(&format!(
            "no: you do not hold permission {permission} on Node document"
        )),
        "{lacking}"
    );
    assert!(
        lacking["how_to_proceed"]
            .as_str()
            .unwrap()
            .contains(administrator),
        "{lacking}"
    );
    for relation in [administrator, "agent_manager"] {
        let answered = match run(tool, check(relation)).await {
            Ok(answer) | Err(answer) => answer.to_string(),
        };
        assert!(!answered.contains("unknown permission"), "{answered}");
    }
    let view = run(tool, json!({"argv": ["policy", "get"]})).await.unwrap();
    assert!(
        view["node_document_permissions"]
            .as_array()
            .unwrap()
            .contains(&json!({"permission": permission, "held": false})),
        "{view}"
    );

    fixture
        .user_access
        .transact_write("test.policy.grant_node_administration", |txn| {
            let node_did = fixture.db.node_identity.did();
            let agent_did = &fixture.agent_did;
            Box::pin(async move {
                gents_documents::grant_node_administration(txn, node_did, agent_did).await
            })
        })
        .await
        .unwrap();
    let held = run(tool, check(permission)).await.unwrap();
    assert!(
        held["answer"].as_str().unwrap().starts_with(&format!(
            "yes: you hold permission {permission} on Node document"
        )),
        "{held}"
    );
}

#[nuclei::test]
async fn an_agent_never_removes_a_relation_of_a_session_it_published() {
    let fixture = PolicyFixture::new("policy-session-custody").await;
    fixture.grant_engineer_sets(&[]).await;
    let agent_access = ConfigAccess::local_managed_agent(
        fixture.db.node.clone(),
        ::identity::Did::new(fixture.agent_did.clone()).unwrap(),
        fixture.agent.as_ref(),
    )
    .unwrap();
    let agent_doc = fixture.agent_doc_id(&fixture.agent_did).await;
    let user = ::identity::Did::new(fixture.user_access.actor_did().unwrap()).unwrap();
    let session = agent_access
        .transact_write("test.policy.publish_session", |txn| {
            let node_did = fixture.db.node_identity.did();
            let agent_did = fixture.agent_did.as_str();
            let agent_doc = agent_doc.as_str();
            let user = &user;
            Box::pin(async move {
                let created = txn
                    .execute_with_variables(
                        "mutation($input: AgentSessionMutationInputArg!) { create_AgentSession(input: $input) { _docID } }",
                        &json!({"input": gents_store::test_support::filed_input_in_txn(txn, "AgentSession", serde_json::json!({"node_did": node_did, "session_id": "custody",
                            "requester_did": user.as_str(), "agent_did": agent_did})).await}),
                    )
                    .await?;
                let doc = gents_store::graphql::created_doc_id(&created, "AgentSession")?;
                txn.add_resource_relationship("AgentSession", &doc, "parent", "agents", agent_doc)
                    .await?;
                txn.add_actor_relationship("AgentSession", &doc, "reader", user)
                    .await?;
                Ok::<_, anyhow::Error>(doc)
            })
        })
        .await
        .unwrap();
    let tools = fixture.tools(&["policy"], false);
    let tool = config(&tools);

    for relation in ["reader", "parent"] {
        let failure = run(
            tool,
            json!({"argv": [
                "policy", "revoke", "--subject", user.as_str(),
                "--collection", "AgentSession", "--doc", session.as_str(),
                "--relation", relation,
            ]}),
        )
        .await
        .expect_err("an Agent's removal of a session relation is refused");
        let message = failure["error"].as_str().expect("error message");
        assert!(
            message.contains(&format!(
                "policy revoke refused for relation {relation} on AgentSession document {session}"
            )),
            "{failure}"
        );
        assert_eq!(
            failure["recovery"]["next_call"],
            json!({"argv": [
                "policy", "check", "--subject", user.as_str(),
                "--collection", "AgentSession", "--doc", session.as_str(),
                "--relation", relation,
            ]}),
            "{failure}"
        );
    }

    let relationships = agent_access
        .list_document_relationships("AgentSession", &session)
        .await
        .unwrap();
    assert!(
        relationships
            .iter()
            .any(|row| row.relation == "reader" && row.subject == user.as_str()),
        "{relationships:?}"
    );
    let kept = run(
        tool,
        json!({"argv": [
            "policy", "check", "--subject", user.as_str(),
            "--collection", "AgentSession", "--doc", session.as_str(),
            "--relation", "reader",
        ]}),
    )
    .await
    .unwrap();
    assert!(
        kept["answer"].as_str().unwrap().starts_with("yes:"),
        "{kept}"
    );
    let visible = fixture
        .user_access
        .execute(&format!(
            r#"{{ AgentSession(filter: {{_docID: {{_eq: "{}"}}}}) {{ _docID }} }}"#,
            gents_store::graphql::escape_graphql_string(&session),
        ))
        .await
        .unwrap();
    assert_eq!(
        visible["data"]["AgentSession"].as_array().map(Vec::len),
        Some(1),
        "{visible}"
    );
}

async fn order_items(access: &ConfigAccess) -> Vec<String> {
    let rows = access.execute("{ ShopOrder { item } }").await.unwrap();
    rows["data"]["ShopOrder"]
        .as_array()
        .expect("ShopOrder rows")
        .iter()
        .map(|row| row["item"].as_str().unwrap().to_owned())
        .collect()
}

/// Lean `Identity.ApplicationPolicy.orders_shared_read_only`, through native
/// DefraDB: the Engineer registers a policy, a collection binds it, the
/// Engineer's order is invisible to the analyst until a `reader` grant, which
/// lets it read and not update, and the revoke takes the read away.
#[nuclei::test]
async fn engineer_creates_a_document_policy_and_shares_one_order_read_only() {
    let fixture = PolicyFixture::new("policy-create-document").await;
    let (analyst_did, analyst) = fixture.install_sibling_access("Analyst").await;
    let tools = fixture.tools(&["policy"], false);
    let tool = config(&tools);
    let create = json!({"argv": ["policy", "create"], "options": {"definition": {
        "name": "Orders access",
        "resources": [{
            "name": "orders",
            "relations": [{"name": "reader", "types": ["actor"]}, {"name": "writer", "types": ["actor"]}],
            "permissions": [
                {"name": "read", "relations": ["reader", "writer"]},
                {"name": "update", "relations": ["writer"]},
                {"name": "delete"},
            ],
        }],
    }}});

    let unheld = run(tool, create.clone())
        .await
        .expect_err("an Agent without add-dac-policy cannot register a policy");
    assert_eq!(
        unheld["recovery"]["next_call"],
        json!({"argv": ["policy", "check", "--permission", "add-dac-policy"]}),
        "{unheld}"
    );

    fixture.grant_engineer_sets(&[]).await;
    let receipt = run(tool, create)
        .await
        .expect("the policy delegate set holds add-dac-policy");
    let directive = receipt["attach"][0].as_str().expect("one attach line");
    fixture
        .admin()
        .add_collection(&format!("type ShopOrder {directive} {{ item: String }}"))
        .await
        .unwrap();
    let engineer = ConfigAccess::local_managed_agent(
        fixture.db.node.clone(),
        ::identity::Did::new(fixture.agent_did.clone()).unwrap(),
        fixture.agent.as_ref(),
    )
    .unwrap();
    let created = engineer
        .write(
            "test.policy.create_order",
            r#"mutation { create_ShopOrder(input: {item: "lamp"}) { _docID } }"#,
        )
        .await
        .unwrap();
    let order = gents_store::graphql::created_doc_id(&created, "ShopOrder").unwrap();
    assert!(order_items(&analyst).await.is_empty());

    let relation = |verb: &str| {
        json!({"argv": [
            "policy", verb, "--subject", analyst_did, "--collection", "ShopOrder",
            "--doc", order, "--relation", "reader",
        ]})
    };
    run(tool, relation("grant"))
        .await
        .expect("the order's owner grants reader");
    assert_eq!(order_items(&analyst).await, ["lamp"]);
    let update = r#"mutation { update_ShopOrder(input: {item: "changed"}) { _docID } }"#;
    let _ = analyst.write("test.policy.update_order", update).await;
    assert_eq!(order_items(&engineer).await, ["lamp"]);
    engineer
        .write("test.policy.update_order", update)
        .await
        .expect("the owner updates its order");
    assert_eq!(order_items(&analyst).await, ["changed"]);

    run(tool, relation("revoke"))
        .await
        .expect("the owner revokes the grant");
    assert!(order_items(&analyst).await.is_empty());
    assert_eq!(order_items(&engineer).await, ["changed"]);
}
