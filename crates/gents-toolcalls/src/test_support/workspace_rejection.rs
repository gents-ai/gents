use anyhow::Result;
use gents_session::workspace::WorkspaceBindingDoc;
use gents_store::config_client::ConfigAccess;
use gents_store::graphql::escape_graphql_string;
use gents_store::identity::NodeIdentity;
use serde_json::Value;
use std::sync::Arc;

#[derive(Clone, Copy, Debug)]
pub enum RejectionOwner {
    FreshAdmission,
    ClaimAdmission,
}

pub struct Fixture {
    pub node: Arc<defra_node::Node>,
    pub request: gents_protocol::row::AgentRequest,
    pub binding: WorkspaceBindingDoc,
    pub access: ConfigAccess,
    pub user_access: ConfigAccess,
    pub agent: Arc<dyn NodeIdentity>,
    pub _workspace_dir: tempfile::TempDir,
    pub _home: gents_store::test_support::TestStore,
}

impl Fixture {
    pub async fn new() -> Self {
        let db = gents_store::test_support::TestStore::start(
            "workspace-rejection",
            gents_session::test_support::no_lifecycle_plugins(),
        )
        .await;
        let signed_home =
            gents_documents::test_support::SignedHome::enroll(db, "workspace-rejection-user").await;
        let agent_binding = gents_inference::test_support::default_agent(&signed_home).await;
        let node = signed_home.node.clone();
        let identity = signed_home.node_identity.clone();
        let agent =
            gents_store::identity::resolve_agent_identity(identity.as_ref(), &agent_binding)
                .unwrap();
        let agent_did: identity::Did = agent.did().parse().unwrap();
        signed_home
            .node_access()
            .grant_node_permission(
                &agent_did,
                gents_store::config_client::NodePermission::DocumentDelete,
            )
            .await
            .unwrap();
        let access = signed_home.agent_access(&agent_binding);
        // Claim verification of a ReadWrite request loads the complete
        // workspace and its local placement, as the workspace owner publishes them.
        let workspace_dir = tempfile::tempdir().unwrap();
        let workspace = gents_session::workspace::IsolatedWorkspaceDoc {
            path_capability: gents_session::workspace::WorkspacePathCapability::exact_paths(vec![])
                .unwrap(),
            workspace_id: "cleanup-workspace".into(),
            work_unit_id: "cleanup-work-unit".into(),
            repository_id: "cleanup-repository".into(),
            base_sha: "base".into(),
            branch: "cleanup-branch".into(),
            creation_policy: "git_worktree_diff".into(),
            adapter: "git_worktree".into(),
            owner_node_did: identity.did().into(),
            writer_principal: agent.did().into(),
            integrator_principal: agent.did().into(),
            instruction_manifest: "{}".into(),
            seal_hash: None,
            lifecycle_state: "ready".into(),
            caused_by_invocation_id: "cleanup-invocation".into(),
            caused_by_correlation: "cleanup-correlation".into(),
            route: Default::default(),
        };
        let placement = gents_session::workspace::WorkspacePlacementDoc {
            workspace_id: workspace.workspace_id.clone(),
            owner_node_did: identity.did().into(),
            host_path: workspace_dir.path().to_string_lossy().into_owned(),
            repository_placement_id: "cleanup-repository-placement".into(),
            adapter: "git_worktree".into(),
            adapter_version: "1".into(),
            dirty_base: false,
            dirty_base_summary: String::new(),
            provisioning_state: "ready".into(),
            observed_tree_hash: String::new(),
        };
        let workspace_doc = access
            .transact_write("test.workspace_rejection_workspace", |txn| {
                let workspace = &workspace;
                let placement = &placement;
                Box::pin(async move {
                    let response = txn
                        .execute(
                            &gents_session::workspace::isolated_workspace_upsert_mutation(
                                workspace,
                            ),
                        )
                        .await?;
                    let doc = gents_store::graphql::mutation_documents(
                        &response,
                        "upsert_IsolatedWorkspace",
                    )?
                    .and_then(|rows| {
                        rows.first()
                            .and_then(|row| row["_docID"].as_str())
                            .map(str::to_owned)
                    })
                    .expect("workspace physical ID");
                    let agent_query = {
                        use gents_protocol::document_query::{
                            fields::agent as fields, Filter, Query, Selection,
                        };
                        Query::select(Selection::doc_id())
                            .filter(Filter::eq(
                                fields::AGENT_DID,
                                workspace.writer_principal.as_str(),
                            ))
                            .render()
                    };
                    let agents = txn.run(&agent_query).await?;
                    txn.add_resource_relationship(
                        "IsolatedWorkspace",
                        &doc,
                        "parent",
                        "agents",
                        agents["data"]["Agent"][0]["_docID"]
                            .as_str()
                            .expect("workspace Agent physical ID"),
                    )
                    .await?;
                    txn.add_actor_relationship(
                        "IsolatedWorkspace",
                        &doc,
                        "writer",
                        &workspace.writer_principal.parse()?,
                    )
                    .await?;
                    let response = txn
                        .execute(
                            &gents_session::workspace::workspace_placement_upsert_mutation(
                                placement,
                                "2026-09-01T00:00:00Z",
                            ),
                        )
                        .await?;
                    let placement_doc = gents_store::graphql::mutation_documents(
                        &response,
                        "upsert_WorkspacePlacement",
                    )?
                    .and_then(|rows| {
                        rows.first()
                            .and_then(|row| row["_docID"].as_str())
                            .map(str::to_owned)
                    })
                    .expect("placement physical ID");
                    txn.add_resource_relationship(
                        "WorkspacePlacement",
                        &placement_doc,
                        "parent",
                        "workspaces",
                        &doc,
                    )
                    .await?;
                    Ok::<_, anyhow::Error>(doc)
                })
            })
            .await
            .unwrap();
        let owner_did = identity.did().to_owned();
        let claimed = gents_session::test_support::ClaimedRequest::client_signed_reserved(
            &signed_home,
            &agent_binding,
        )
        .ids("workspace-rejected-request", "session")
        .content("work")
        .created_at("2026-09-01T00:00:00Z")
        .spec(move |spec| {
            spec.workspace = Some(gents_session::request::lifecycle::WorkspaceLineage {
                workspace_id: Some("cleanup-workspace".to_string()),
                workspace_owner_node_did: Some(owner_did),
                workspace_authority: Some("readWrite".to_string()),
                workspace_seal_hash: None,
            });
        })
        .drive(gents_session::test_support::Stage::Admitted)
        .await;
        let (home, _, user_access) = signed_home.into_parts();
        let request = claimed.lifecycle.request().clone();
        let doc_id = request.doc_id.clone();
        let binding = WorkspaceBindingDoc {
            workspace_doc_id: Some(workspace_doc),
            binding_id: gents_session::workspace::binding_id_for(
                "cleanup-workspace",
                &request.request_id,
            ),
            workspace_id: "cleanup-workspace".to_owned(),
            request_id: request.request_id.clone(),
            request_doc_id: doc_id,
            authority: "readWrite".to_string(),
            owner_node_did: identity.did().to_string(),
            seal_hash: None,
            lifecycle_state: "active".to_string(),
        };
        let fixture = Self {
            node,
            request,
            binding,
            access,
            user_access,
            agent,
            _workspace_dir: workspace_dir,
            _home: home,
        };
        fixture.write_binding(&fixture.binding).await;
        fixture
    }

    pub async fn write_binding(&self, binding: &WorkspaceBindingDoc) {
        self.access
            .transact_write("test.workspace_rejection_binding", |txn| {
                Box::pin(async move {
                    let parent = binding
                        .workspace_doc_id
                        .as_deref()
                        .expect("fixture workspace binding");
                    let response = txn
                        .execute(
                            &gents_session::workspace::workspace_binding_upsert_mutation(binding),
                        )
                        .await?;
                    let rows = gents_store::graphql::mutation_documents(
                        &response,
                        "upsert_WorkspaceBinding",
                    )?
                    .expect("binding mutation returned a document");
                    assert_eq!(rows.len(), 1);
                    let doc = rows[0]["_docID"].as_str().expect("binding physical ID");
                    txn.add_resource_relationship(
                        "WorkspaceBinding",
                        doc,
                        "parent",
                        "workspaces",
                        parent,
                    )
                    .await?;
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await
            .unwrap();
    }

    pub fn lifecycle(&self) -> gents_session::request::lifecycle::RequestLifecycle {
        let mut lifecycle =
            gents_session::request::lifecycle::RequestLifecycle::new_with_execution_binding(
                self.node.clone(),
                self.request.clone(),
                60,
                gents_session::request::lifecycle::ExecutionOrigin::Interactive,
                "backend",
            );
        lifecycle.bind_managed_agent(self.agent.as_ref()).unwrap();
        lifecycle
    }

    pub async fn rejection_outcome(
        &self,
        doc_id: &str,
    ) -> Result<gents_session::request::admission::PendingRejectionOutcome> {
        Ok(
            gents_session::request::admission::terminalize_pending_request_rejection(
                &self.node,
                doc_id,
                &self.request.node_did,
                &self.request.agent_did,
                self.agent.as_ref(),
                "workspace placement is unavailable",
                "test.workspace_rejection_outcome",
            )
            .await?,
        )
    }

    pub async fn reject(&self, owner: RejectionOwner) -> Result<()> {
        match owner {
            RejectionOwner::FreshAdmission => {
                gents_session::request::admission::terminalize_pending_request_rejection(
                    &self.node,
                    &self.request.doc_id,
                    &self.request.node_did,
                    &self.request.agent_did,
                    self.agent.as_ref(),
                    "workspace placement is unavailable",
                    "test.workspace_rejection",
                )
                .await
                .map(|_| ())
                .map_err(Into::into)
            }
            RejectionOwner::ClaimAdmission => {
                self.lifecycle()
                    .reject_admission("workspace placement is unavailable")
                    .await
            }
        }
    }

    pub async fn observe(&self) -> Value {
        let doc_id = escape_graphql_string(&self.request.doc_id);
        self.access.execute(
            &format!(r#"{{
                AgentRequest(filter: {{ _docID: {{ _eq: "{doc_id}" }} }}) {{ lifecycle_state failure_reason terminal_output }}
                WorkspaceBinding(order: {{ binding_id: ASC }}) {{ binding_id workspace_id request_id request_doc_id owner_node_did authority lifecycle_state }}
            }}"#),
        )
        .await
        .unwrap()
        ["data"].clone()
    }
}
