//! Lean `Identity.OwnerStaged.overHttp` and `applyOverHttp` over real signed
//! HTTP: a node serves the owner-staged route on its loopback endpoint, as the
//! serving runtime and offline commands do, and decides each modeled
//! requester's command exactly as that requester's embedded transaction does.

use std::sync::{Arc, Mutex};

use gents_protocol::owner_staged::{
    OwnerStagedChange, OwnerStagedCommand, SeedEventCursorCommand, SeedEventCursorRequest,
    EVENT_CURSOR_SEED_PATH, OWNER_STAGED_COMMAND_VERSION, OWNER_STAGED_PATH,
};
use net::http::StatusCode;
use serde_json::Value;

use crate::config_client::{
    ConfigAccess, ConfigApplyTxn, ConfigClientError, ConfigRelationshipGrant, GraphqlEndpoint,
    OwnerStagedRoute, PairingObservation, PairingReadReason,
};
use crate::identity::NodeIdentity;

/// A runtime node whose Node row is owned by `user` and administered by `admin`,
/// another Node administered by `other_admin`, and three pairing
/// observations: runtime-owned, foreign-owned and missing. Every requester is
/// a managed Agent so its embedded request can be signed too.
struct Fixture {
    node: Arc<defra_node::Node>,
    runtime: Arc<dyn NodeIdentity>,
    user: Arc<dyn NodeIdentity>,
    admin: Arc<dyn NodeIdentity>,
    outsider: Arc<dyn NodeIdentity>,
    other_admin: Arc<dyn NodeIdentity>,
    target: identity::Did,
    route: String,
    foreign: String,
    missing: String,
    graphql: String,
    keys: tempfile::TempDir,
}

fn did(value: &str) -> identity::Did {
    identity::Did::new(value).unwrap()
}

fn endpoint(graphql: &str, key: &dyn NodeIdentity) -> GraphqlEndpoint {
    GraphqlEndpoint::as_principal(graphql, key.did())
        .with_client_signing_capability(key.client_signing_capability().unwrap())
        .unwrap()
}

/// A family's generated cases, loaded off this current-thread runtime: the
/// first load runs the Lean generator as a synchronous process, and while it
/// holds the thread the client's pooled connections cannot observe the node
/// closing them when idle, so the next request reuses a closed one.
async fn generated<T, F>(cases: F) -> Vec<T>
where
    T: Send + 'static,
    F: FnOnce() -> Vec<T> + Send + 'static,
{
    nuclei::task::spawn_blocking(cases).join().await.unwrap()
}

fn pairing(author: &str, peer: &str) -> String {
    format!(
        r#"mutation {{ create_PeerPairingDesired(input: {{node_did: "{author}", actor_did: "{author}",
        peer_id: "{peer}", source: "enrollment", collections: ["AgentSessionInputEdit"],
        replicator_addresses: ["{peer}-address"], parent_linked: false}}) {{_docID}} }}"#,
        author = crate::graphql::escape_graphql_string(author),
    )
}

impl Fixture {
    async fn start() -> Self {
        let keys = tempfile::tempdir().unwrap();
        let runtime: Arc<dyn NodeIdentity> = Arc::new(
            crate::identity::KeyIdentity::load_or_create(keys.path().join("runtime.key"), None)
                .unwrap(),
        );
        let runtime_did = did(runtime.did());
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let graphql = format!("http://{}/api/v0/graphql", listener.local_addr().unwrap());
        let route = OwnerStagedRoute::new();
        let fence_route = route.clone();
        let node = Arc::new(
            defra_node::Node::builder()
                .enable_signing()
                .with_node_identity_did(runtime.did())
                .with_node_acp_owner(runtime.did().to_owned())
                .with_http(
                    defra_node::HttpConfig::with_listener(listener)
                        .unwrap()
                        .with_authenticated_routes(route.router())
                        .with_router_transform(Arc::new(move |router| {
                            fence_route.wrap_relationship_fence(router)
                        })),
                )
                .build()
                .await
                .unwrap(),
        );
        route.serve(&node, runtime.clone());
        crate::schema::ensure_runtime_schemas(&node).await.unwrap();
        let managed = || -> Arc<dyn NodeIdentity> {
            let binding = crate::identity::provision_agent_identity(runtime.as_ref()).unwrap();
            crate::identity::resolve_agent_identity(runtime.as_ref(), &binding).unwrap()
        };
        let (user, admin, outsider, other_admin, target) =
            (managed(), managed(), managed(), managed(), managed());
        let stranger: Arc<dyn NodeIdentity> = Arc::new(
            crate::identity::KeyIdentity::load_or_create(keys.path().join("stranger.key"), None)
                .unwrap(),
        );
        let runtime_access = ConfigAccess::local_as(node.clone(), runtime_did.clone());
        for actor in [&user, &admin, &outsider, &other_admin, &target, &stranger] {
            crate::identity::GrantSet::OperatorUser
                .grant(&runtime_access, &did(actor.did()))
                .await
                .unwrap();
        }
        let user_access = ConfigAccess::Graphql(endpoint(&graphql, user.as_ref()));
        for (node_did, administrator) in [(runtime.did(), &admin), (stranger.did(), &other_admin)] {
            let created = user_access
                .write(
                    "test.owner_staged_route.node",
                    &format!(
                        r#"mutation {{ create_Node(input: {{node_did: "{}"}}) {{_docID}} }}"#,
                        crate::graphql::escape_graphql_string(node_did)
                    ),
                )
                .await
                .unwrap();
            let created =
                gents_protocol::graphql::extract_mutation_doc_id(&created, "Node").unwrap();
            user_access
                .add_actor_relationship(
                    "Node",
                    &created,
                    "administrator",
                    &did(administrator.did()),
                )
                .await
                .unwrap();
            if node_did == runtime.did() {
                for relation in ["runtime_reader", "tenant_creator"] {
                    user_access
                        .add_actor_relationship("Node", &created, relation, &runtime_did)
                        .await
                        .unwrap();
                }
            }
        }
        let route = runtime_access
            .write(
                "test.owner_staged_route.route",
                &pairing(runtime.did(), "route"),
            )
            .await
            .unwrap();
        let route =
            gents_protocol::graphql::extract_mutation_doc_id(&route, "PeerPairingDesired").unwrap();
        // The runtime may read the foreign observation, so only its owner
        // check refuses it.
        let stranger_access = ConfigAccess::Graphql(endpoint(&graphql, stranger.as_ref()));
        let foreign = stranger_access
            .write(
                "test.owner_staged_route.foreign",
                &pairing(stranger.did(), "foreign"),
            )
            .await
            .unwrap();
        let foreign =
            gents_protocol::graphql::extract_mutation_doc_id(&foreign, "PeerPairingDesired")
                .unwrap();
        stranger_access
            .add_actor_relationship("PeerPairingDesired", &foreign, "route_reader", &runtime_did)
            .await
            .unwrap();
        let missing = Mutex::new(None);
        let discarded = runtime_access
            .transact_write("test.owner_staged_route.missing", |txn| {
                let (missing, runtime_did) = (&missing, &runtime_did);
                Box::pin(async move {
                    let created = txn
                        .execute(&pairing(runtime_did.as_str(), "missing"))
                        .await?;
                    *missing.lock().unwrap() =
                        Some(gents_protocol::graphql::extract_mutation_doc_id(
                            &created,
                            "PeerPairingDesired",
                        )?);
                    Err::<(), anyhow::Error>(anyhow::anyhow!("discard the missing observation"))
                })
            })
            .await;
        assert!(discarded.is_err());
        let missing = missing
            .into_inner()
            .unwrap()
            .expect("missing observation ID");
        Self {
            node,
            runtime,
            user,
            admin,
            outsider,
            other_admin,
            target: did(target.did()),
            route,
            foreign,
            missing,
            graphql,
            keys,
        }
    }

    fn requester(&self, name: &str) -> &Arc<dyn NodeIdentity> {
        match name {
            "user" => &self.user,
            "admin" => &self.admin,
            "outsider" => &self.outsider,
            "other-admin" => &self.other_admin,
            other => panic!("unknown modeled requester {other}"),
        }
    }

    fn document(&self, name: &str) -> &str {
        match name {
            "route" => &self.route,
            "foreign" => &self.foreign,
            "missing" => &self.missing,
            other => panic!("unknown modeled observation {other}"),
        }
    }

    fn client(&self, key: &dyn NodeIdentity) -> ConfigAccess {
        ConfigAccess::Graphql(endpoint(&self.graphql, key))
    }

    fn change(&self, doc: &str) -> OwnerStagedChange {
        OwnerStagedChange::PairingReader {
            observation: PairingObservation::Desired,
            doc_id: doc.to_owned(),
            reason: PairingReadReason::RouteAdmission,
            reader_did: self.target.to_string(),
        }
    }

    async fn readable(&self) -> Vec<String> {
        let response = ConfigAccess::local_as(self.node.clone(), self.target.clone())
            .execute("{ PeerPairingDesired { _docID } }")
            .await
            .unwrap();
        gents_protocol::graphql::graphql_rows_from_response(&response, "PeerPairingDesired")
            .into_iter()
            .filter_map(|row| row["_docID"].as_str().map(str::to_owned))
            .collect()
    }

    async fn command(
        &self,
        signer: &dyn NodeIdentity,
        doc: &str,
        grant: bool,
    ) -> OwnerStagedCommand {
        let mut command = OwnerStagedCommand {
            version: OWNER_STAGED_COMMAND_VERSION,
            audience: endpoint(&self.graphql, signer).audience().unwrap(),
            change: self.change(doc),
            grant,
            signer_did: signer.did().to_owned(),
            issued_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            nonce: uuid::Uuid::new_v4().simple().to_string(),
            sig: Vec::new(),
        };
        command.sig = signer.sign(&command.signing_payload()).await.unwrap();
        command
    }

    async fn seed_command(
        &self,
        signer: &dyn NodeIdentity,
        seed: SeedEventCursorRequest,
    ) -> SeedEventCursorCommand {
        let mut command = SeedEventCursorCommand {
            version: OWNER_STAGED_COMMAND_VERSION,
            audience: endpoint(&self.graphql, signer).audience().unwrap(),
            seed,
            signer_did: signer.did().to_owned(),
            issued_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            nonce: uuid::Uuid::new_v4().simple().to_string(),
            sig: Vec::new(),
        };
        command.sig = signer.sign(&command.signing_payload()).await.unwrap();
        command
    }

    async fn post_seed(
        &self,
        command: &SeedEventCursorCommand,
        bearer: Option<&dyn NodeIdentity>,
    ) -> (StatusCode, Value) {
        let mut url = url::Url::parse(&self.graphql).unwrap();
        url.set_path(EVENT_CURSOR_SEED_PATH);
        let request = net::http::Client::new(crate::test_support::test_edge())
            .post(url)
            .json(command);
        let request = match bearer {
            Some(key) => endpoint(&self.graphql, key)
                .authorize_runtime(request)
                .await
                .unwrap(),
            None => request,
        };
        let response = request.send().await.unwrap();
        assert_eq!(response.headers()["cache-control"], "no-store");
        let status = response.status();
        (status, response.json().await.unwrap())
    }

    async fn post(
        &self,
        command: &OwnerStagedCommand,
        bearer: Option<&dyn NodeIdentity>,
    ) -> (StatusCode, Value) {
        let mut url = url::Url::parse(&self.graphql).unwrap();
        url.set_path(OWNER_STAGED_PATH);
        let request = net::http::Client::new(crate::test_support::test_edge())
            .post(url)
            .json(command);
        let request = match bearer {
            Some(key) => endpoint(&self.graphql, key)
                .authorize_runtime(request)
                .await
                .unwrap(),
            None => request,
        };
        let response = request.send().await.unwrap();
        assert_eq!(response.headers()["cache-control"], "no-store");
        let status = response.status();
        (status, response.json().await.unwrap())
    }

    /// The requester's own embedded configuration transaction.
    async fn embedded(
        &self,
        key: &dyn NodeIdentity,
        doc: &str,
        grant: bool,
    ) -> Result<(), ConfigClientError> {
        ConfigAccess::local_managed_agent(self.node.clone(), did(key.did()), key)?
            .request_owner_staged(&self.change(doc), grant)
            .await
    }

    async fn embedded_outcome(&self, key: &dyn NodeIdentity, doc: &str) -> (&'static str, bool) {
        let result = self.embedded(key, doc, true).await;
        let outcome = error_outcome(&result, doc);
        let staged = self.readable().await == vec![doc.to_owned()];
        if staged {
            self.embedded(key, doc, false).await.unwrap();
        }
        (outcome, staged)
    }

    async fn direct(&self, key: &dyn NodeIdentity, change: &OwnerStagedChange) -> bool {
        let client = self.client(key);
        let direct = client
            .transact_write("test.owner_staged_route.direct", |txn| {
                Box::pin(native_change(txn, change, false))
            })
            .await
            .is_ok();
        if direct {
            client
                .transact_write("test.owner_staged_route.direct_undo", |txn| {
                    Box::pin(native_change(txn, change, true))
                })
                .await
                .unwrap();
        }
        direct
    }

    async fn reads(&self, subject: &identity::Did, collection: &str, doc: &str) -> bool {
        let response = ConfigAccess::local_as(self.node.clone(), subject.clone())
            .execute(&format!("{{ {collection} {{ _docID }} }}"))
            .await
            .unwrap();
        gents_protocol::graphql::graphql_rows_from_response(&response, collection)
            .iter()
            .any(|row| row["_docID"].as_str() == Some(doc))
    }
}

async fn native_change(
    txn: &ConfigApplyTxn<'_>,
    change: &OwnerStagedChange,
    delete: bool,
) -> Result<(), ConfigClientError> {
    let actor = |collection: &'static str, doc: &str, relation: &'static str, target: &str| {
        let target = did(target);
        let doc = doc.to_owned();
        async move {
            if delete {
                txn.delete_actor_relationship(collection, &doc, relation, &target)
                    .await
            } else {
                txn.add_actor_relationship(collection, &doc, relation, &target)
                    .await
            }
        }
    };
    match change {
        OwnerStagedChange::EventCursorWriter {
            cursor_doc_id,
            agent_did,
        } => actor("EventSourceCursor", cursor_doc_id, "writer", agent_did).await,
        OwnerStagedChange::PlacementReader {
            placement_doc_id,
            reader_did,
        } => {
            actor(
                "RepositoryPlacement",
                placement_doc_id,
                "reader",
                reader_did,
            )
            .await
        }
        OwnerStagedChange::ConfigurationReader {
            configuration,
            doc_id,
            agent_did,
        } => actor(configuration.collection(), doc_id, "reader", agent_did).await,
        OwnerStagedChange::PairingReader {
            observation,
            doc_id,
            reason,
            reader_did,
        } => {
            actor(
                observation.collection(),
                doc_id,
                super::super::pairing_reader::reader_relation(*reason),
                reader_did,
            )
            .await
        }
        OwnerStagedChange::WorkspaceSelection {
            agent_doc_id,
            callback_doc_id,
        } => {
            let target = ("configuration", callback_doc_id.as_str(), "reader");
            if delete {
                txn.delete_entity_set_relationship(
                    "Agent",
                    agent_doc_id,
                    "workspace_selected_by",
                    target.0,
                    target.1,
                    target.2,
                )
                .await
            } else {
                txn.add_entity_set_relationship(
                    "Agent",
                    agent_doc_id,
                    "workspace_selected_by",
                    target.0,
                    target.1,
                    target.2,
                )
                .await
            }
        }
    }
}

fn fixture_callback_agents(
    _node_did: &str,
    callback: &Value,
) -> Option<std::collections::BTreeSet<String>> {
    let agents = &callback["handler"]["workspace_agents"];
    Some(
        ["writer_agent_did", "integrator_agent_did"]
            .into_iter()
            .filter_map(|field| agents[field].as_str())
            .chain(
                agents["readers"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|reader| reader["agent_did"].as_str()),
            )
            .map(str::to_owned)
            .collect(),
    )
}

fn route_outcome(status: StatusCode, body: &Value) -> &'static str {
    match (status, body["code"].as_str()) {
        (StatusCode::OK, _) => "staged",
        (StatusCode::FORBIDDEN, Some("denied")) => "denied",
        (StatusCode::CONFLICT, Some("unmanaged")) => "unmanaged",
        (StatusCode::FORBIDDEN, Some(_)) => "forbidden",
        (StatusCode::MISDIRECTED_REQUEST, Some("misdirected")) => "misdirected",
        _ => panic!("unexpected route response {status}: {body}"),
    }
}

fn error_outcome(result: &Result<(), ConfigClientError>, doc: &str) -> &'static str {
    let collection = PairingObservation::Desired.collection();
    match result {
        Ok(()) => "staged",
        Err(ConfigClientError::OwnerStagedRelationshipDenied {
            collection: refused,
            doc_id,
        }) if refused == collection && doc_id == doc => "denied",
        Err(ConfigClientError::OwnerStagedRelationshipUnmanaged {
            collection: refused,
            doc_id,
        }) if refused == collection && doc_id == doc => "unmanaged",
        Err(error) => panic!("unexpected owner-staged error: {error:#}"),
    }
}

/// Lean `Conformance.OwnerStaged.pairing`, with `outcome` decided in the
/// requester's embedded transaction and `http` answered by a signed command to
/// the served route, and `Conformance.OwnerStaged.routeCommands`.
#[nuclei::test]
async fn owner_staged_route_replays_generated_cases_over_signed_http() {
    let f = Fixture::start().await;
    let mut denied_bodies: Vec<(String, StatusCode, Value)> = Vec::new();
    for case in generated(gents_lean_vocab::families::owner_staged_pairing::cases).await {
        let input = &case.input;
        let key = f.requester(&input.requester).clone();
        let doc = f.document(&input.document).to_owned();
        assert!(f.readable().await.is_empty(), "{input:?}");
        let direct = f.direct(key.as_ref(), &f.change(&doc)).await;
        let (outcome, staged) = f.embedded_outcome(key.as_ref(), &doc).await;
        let (status, body) = f
            .post(
                &f.command(key.as_ref(), &doc, true).await,
                Some(key.as_ref()),
            )
            .await;
        let http = route_outcome(status, &body);
        let readable = f.readable().await == vec![doc.clone()];
        assert_eq!(readable, http == "staged", "{input:?}: {body}");
        if http == "denied" {
            denied_bodies.push((input.requester.clone(), status, body));
        }
        if readable {
            let (status, body) = f
                .post(
                    &f.command(key.as_ref(), &doc, false).await,
                    Some(key.as_ref()),
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{input:?}: {body}");
            assert!(f.readable().await.is_empty(), "{input:?}");
        }
        case.check(
            gents_lean_vocab::families::owner_staged_pairing::PairingOutput {
                direct,
                staged,
                outcome: outcome.to_owned(),
                http: http.to_owned(),
            },
        );
    }
    // No existence oracle: a denied requester gets the identical response for
    // the runtime-owned, missing and foreign observations.
    for requester in ["outsider", "other-admin"] {
        let responses: Vec<_> = denied_bodies
            .iter()
            .filter(|(name, ..)| name == requester)
            .map(|(_, status, body)| (*status, body.clone()))
            .collect();
        assert_eq!(responses.len(), 3, "{requester}");
        assert!(
            responses.windows(2).all(|pair| pair[0] == pair[1]),
            "{responses:?}"
        );
    }

    // `decideCommand`: the command must address this endpoint, the bearer
    // must be the signer and the signature valid.
    let user = f.user.clone();
    for case in generated(gents_lean_vocab::families::owner_staged_route_commands::cases).await {
        let input = &case.input;
        let mut command = f.command(user.as_ref(), &f.route, true).await;
        if !input.authority_matches {
            command.audience = "attacker.example".into();
        }
        if !input.signature_valid {
            command.sig[0] ^= 1;
        } else {
            command.sig = user.sign(&command.signing_payload()).await.unwrap();
        }
        let bearer = match input.caller.as_str() {
            "signer" => Some(user.as_ref()),
            "other" => Some(f.admin.as_ref()),
            "anonymous" => None,
            other => panic!("unknown modeled caller {other}"),
        };
        let (status, body) = f.post(&command, bearer).await;
        let decision = route_outcome(status, &body);
        let staged = f.readable().await == vec![f.route.clone()];
        assert_eq!(staged, decision == "staged", "{input:?}: {body}");
        case.check(
            gents_lean_vocab::families::owner_staged_route_commands::CommandOutput {
                decision: decision.to_owned(),
            },
        );
        if staged {
            let (status, _) = f
                .post(
                    &f.command(user.as_ref(), &f.route, false).await,
                    Some(user.as_ref()),
                )
                .await;
            assert_eq!(status, StatusCode::OK);
        }
    }

    // A command changed after signing, or replayed, is refused before it is
    // interpreted.
    let mut tampered = f.command(user.as_ref(), &f.route, true).await;
    tampered.change = OwnerStagedChange::PlacementReader {
        placement_doc_id: f.route.clone(),
        reader_did: f.target.to_string(),
    };
    let (status, body) = f.post(&tampered, Some(user.as_ref())).await;
    assert_eq!(
        (status, body["code"].as_str()),
        (StatusCode::FORBIDDEN, Some("invalidSignature"))
    );
    let command = f.command(user.as_ref(), &f.route, true).await;
    let (status, _) = f.post(&command, Some(user.as_ref())).await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = f.post(&command, Some(user.as_ref())).await;
    assert_eq!(
        (status, body["code"].as_str()),
        (StatusCode::FORBIDDEN, Some("invalidSignature"))
    );
    let (status, _) = f
        .post(
            &f.command(user.as_ref(), &f.route, false).await,
            Some(user.as_ref()),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(f.readable().await.is_empty());
    // A route transaction never runs as the runtime itself.
    assert!(matches!(
        ConfigAccess::local_as(f.node.clone(), did(f.runtime.did()))
            .request_verified_client_owner_staged(&f.change(&f.route), true)
            .await,
        Err(ConfigClientError::TransactionActorMismatch)
    ));
    f.node.shutdown().await.unwrap();
}

/// Lean `Conformance.OwnerStaged.httpApply`: in a client's HTTP configuration
/// transaction a refused revocation aborts the apply before its documents
/// commit, and a refused grant is the apply's `CommittedRelationshipsIncomplete`
/// error after they commit, with that grant pending.
#[nuclei::test]
async fn http_apply_orders_revocations_before_and_grants_after_commit() {
    let f = Fixture::start().await;
    for case in generated(gents_lean_vocab::families::owner_staged_http_apply::cases).await {
        let input = &case.input;
        let key = f.requester(&input.requester).clone();
        let direction = input.direction.as_str();
        let grant = match direction {
            "grant" => true,
            "revoke" | "replan" => false,
            other => panic!("unknown modeled direction {other}"),
        };
        let marker = format!("did:key:z{}", uuid::Uuid::new_v4().simple());
        // `replan`: a concurrent writer commits `changed` between PLAN and
        // WRITE, after which the apply also derives revoking the foreign
        // observation's reader.
        let changed = format!("did:key:z{}", uuid::Uuid::new_v4().simple());
        // The requester's own concurrent writer, so WRITE can read its row.
        let writer = f.client(key.as_ref());
        let passes = std::sync::atomic::AtomicUsize::new(0);
        let client = f.client(key.as_ref());
        let applied = client
            .transact_write("test.owner_staged_route.apply", |txn| {
                let (marker, changed, writer, passes) = (&marker, &changed, &writer, &passes);
                let f = &f;
                Box::pin(async move {
                    // This callback states the replay contract: it re-reads
                    // its inputs and every pass signs afresh.
                    txn.authorize_planned_replay();
                    let pass = passes.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                    txn.execute_client_signed_create(
                        "mutation($input: NodeMutationInputArg!) { create_Node(input: $input) { _docID } }",
                        &serde_json::json!({"input": {"node_did": format!("{marker}:{pass}")}}),
                        gents_protocol::schemas::NODE,
                    )
                    .await?;
                    let seen = txn
                        .execute(&format!(
                            r#"{{ Node(filter: {{node_did: {{_eq: "{changed}"}}}}) {{_docID}} }}"#
                        ))
                        .await?;
                    let seen =
                        !gents_protocol::graphql::graphql_rows_from_response(&seen, "Node")
                            .is_empty();
                    txn.request_owner_staged(&f.change(&f.route), grant).await?;
                    if direction == "replan" {
                        if seen {
                            txn.request_owner_staged(&f.change(&f.foreign), false).await?;
                        } else {
                            writer
                                .write(
                                    "test.owner_staged_route.concurrent",
                                    &format!(
                                        r#"mutation {{ create_Node(input: {{node_did: "{changed}"}}) {{_docID}} }}"#
                                    ),
                                )
                                .await?;
                        }
                    }
                    Ok(())
                })
            })
            .await;
        let result = match &applied {
            Ok(()) => "applied",
            Err(ConfigClientError::OwnerStagedRelationshipDenied { doc_id, .. })
                if doc_id == &f.route =>
            {
                "aborted"
            }
            Err(ConfigClientError::OwnerStagedPlanChanged { revoked: 1 }) => "plan_changed",
            Err(ConfigClientError::CommittedRelationshipsIncomplete {
                creator,
                pending,
                source,
            }) => {
                assert_eq!(creator, key.did(), "{input:?}");
                assert_eq!(
                    pending,
                    &vec![ConfigRelationshipGrant::OwnerStaged {
                        change: f.change(&f.route)
                    }],
                    "{input:?}"
                );
                assert!(
                    matches!(
                        source.as_ref(),
                        ConfigClientError::OwnerStagedRelationshipDenied { .. }
                    ),
                    "{input:?}: {source:?}"
                );
                "committed_incomplete"
            }
            Err(error) => panic!("{input:?}: unexpected apply error {error:#}"),
        };
        // PLAN commits nothing; WRITE runs only after its revocations were
        // sent, so a refused revocation aborts before any write attempt. Each
        // pass writes its own marker row: only the committing pass's row
        // exists, and a discarded PLAN's row is absent.
        let passes = passes.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(
            passes,
            if grant || result == "aborted" { 1 } else { 2 },
            "{input:?}"
        );
        let mut present = Vec::new();
        for pass in 1..=passes {
            let rows = client
                .execute(&format!(
                    r#"{{ Node(filter: {{node_did: {{_eq: "{marker}:{pass}"}}}}) {{_docID}} }}"#
                ))
                .await
                .unwrap();
            if !gents_protocol::graphql::graphql_rows_from_response(&rows, "Node").is_empty() {
                present.push(pass);
            }
        }
        assert!(
            present.is_empty() || present == vec![passes],
            "{input:?}: {present:?}"
        );
        let readable = f.readable().await == vec![f.route.clone()];
        case.check(
            gents_lean_vocab::families::owner_staged_http_apply::ApplyOutput {
                result: result.to_owned(),
                committed: !present.is_empty(),
                readable,
            },
        );
        if readable {
            f.client(f.user.as_ref())
                .request_owner_staged(&f.change(&f.route), false)
                .await
                .unwrap();
        }
    }
    f.node.shutdown().await.unwrap();
}

async fn runtime_node_doc(f: &Fixture) -> String {
    let runtime = ConfigAccess::local_as(f.node.clone(), did(f.runtime.did()));
    let response = runtime
        .execute(&format!(
            r#"{{ Node(filter: {{node_did: {{_eq: "{}"}}}}) {{_docID}} }}"#,
            f.runtime.did()
        ))
        .await
        .unwrap();
    gents_protocol::graphql::graphql_rows_from_response(&response, "Node")[0]["_docID"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// Create one document in `access`'s transaction and link it to the runtime's
/// Node, as its owner does.
async fn create_linked(
    access: &ConfigAccess,
    collection: &str,
    input: Value,
    node_doc: &str,
) -> String {
    access
        .transact_write("test.owner_staged_route.create", |txn| {
            let input = &input;
            Box::pin(async move {
                let created = txn
                    .execute_with_variables(
                        &format!(
                            "mutation($input: {collection}MutationInputArg!) {{ create_{collection}(input: $input) {{ _docID }} }}"
                        ),
                        &serde_json::json!({ "input": input }),
                    )
                    .await?;
                let doc = gents_protocol::graphql::extract_mutation_doc_id(&created, collection)?;
                txn.add_resource_relationship(collection, &doc, "parent", "nodes", node_doc)
                    .await?;
                Ok::<_, anyhow::Error>(doc)
            })
        })
        .await
        .unwrap()
}

/// A requester's grant over signed HTTP, or in its verified embedded
/// transaction with or without the runtime's derivation proof.
async fn staged_grant(
    f: &Fixture,
    key: &dyn NodeIdentity,
    change: &OwnerStagedChange,
    transport: &str,
) -> &'static str {
    let result = match transport {
        "http" => f.client(key).request_owner_staged(change, true).await,
        "embedded" | "no_proof" => {
            let access = ConfigAccess::local_as(f.node.clone(), did(key.did()));
            let access = if transport == "embedded" {
                access.with_runtime_agent_proof(crate::identity::RuntimeAgentProof::new(
                    f.runtime.clone(),
                ))
            } else {
                access
            };
            access
                .request_verified_client_owner_staged(change, true)
                .await
        }
        other => panic!("unknown transport {other}"),
    };
    match result {
        Ok(()) => "staged",
        Err(ConfigClientError::OwnerStagedRelationshipDenied { .. }) => "denied",
        Err(ConfigClientError::OwnerStagedRelationshipUnmanaged { .. }) => "unmanaged",
        Err(ConfigClientError::OwnerStagedTargetRefused { .. }) => "out_of_kind",
        Err(error) => panic!("unexpected owner-staged error {error:#}"),
    }
}

async fn genuine_agent(f: &Fixture, runtime_access: &ConfigAccess) -> Arc<dyn NodeIdentity> {
    let runtime = f.runtime.clone();
    let binding = crate::identity::provision_agent_identity(runtime.as_ref()).unwrap();
    agent_row(
        runtime_access,
        runtime.did(),
        &binding.agent_did,
        &binding.creation_nonce,
    )
    .await
    .unwrap();
    let agent = crate::identity::resolve_agent_identity(runtime.as_ref(), &binding).unwrap();
    crate::identity::GrantSet::OperatorUser
        .grant(runtime_access, &did(agent.did()))
        .await
        .unwrap();
    agent
}

async fn agent_row(
    runtime_access: &ConfigAccess,
    node_did: &str,
    agent_did: &str,
    nonce: &str,
) -> Result<String, ConfigClientError> {
    let created = runtime_access
        .write(
            "test.owner_staged_route.agent_row",
            &format!(
                r#"mutation {{ create_Agent(input: {{node_did: "{node_did}", agent_did: "{agent_did}", creation_nonce: "{nonce}", inference_profile_id: "profile", enabled: true}}) {{_docID}} }}"#
            ),
        )
        .await?;
    Ok(gents_protocol::graphql::extract_mutation_doc_id(&created, "Agent").unwrap())
}

/// Lean `Conformance.OwnerStaged.agentRows`
/// (`Identity.OwnerStaged.owner_rows_follow_the_derivation_proof`), replayed
/// on real Agent rows and placements over signed HTTP and embedded: the
/// runtime never stages as a DID a forged row names, as a foreign DID under a
/// genuine nonce, or as any Agent without its derivation proof; a genuine
/// Agent's placement is staged. Local writes keep `agent_did` unique, so a
/// duplicated genuine row arises only from a replicated merge: here its second
/// local write is refused.
#[nuclei::test]
async fn forged_agent_row_never_makes_the_runtime_stage_as_its_did() {
    let f = Fixture::start().await;
    let runtime = f.runtime.clone();
    let runtime_access = ConfigAccess::local_as(f.node.clone(), did(runtime.did()));
    let node_doc = runtime_node_doc(&f).await;
    let key = |name: &str| -> Arc<dyn NodeIdentity> {
        Arc::new(
            crate::identity::KeyIdentity::load_or_create(f.keys.path().join(name), None).unwrap(),
        )
    };
    let (victim, foreign) = (key("victim.key"), key("foreign.key"));
    for actor in [&victim, &foreign] {
        crate::identity::GrantSet::OperatorUser
            .grant(&runtime_access, &did(actor.did()))
            .await
            .unwrap();
    }
    let agent = genuine_agent(&f, &runtime_access).await;
    let genuine_nonce = {
        let response = runtime_access
            .execute(&format!(
                r#"{{ Agent(filter: {{agent_did: {{_eq: "{}"}}}}) {{creation_nonce}} }}"#,
                agent.did()
            ))
            .await
            .unwrap();
        gents_protocol::graphql::graphql_rows_from_response(&response, "Agent")[0]["creation_nonce"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    agent_row(
        &runtime_access,
        runtime.did(),
        victim.did(),
        &"f".repeat(64),
    )
    .await
    .unwrap();
    agent_row(
        &runtime_access,
        runtime.did(),
        foreign.did(),
        &genuine_nonce,
    )
    .await
    .unwrap();
    assert!(
        agent_row(&runtime_access, runtime.did(), agent.did(), &genuine_nonce)
            .await
            .is_err(),
        "a second local row for a genuine Agent must be refused by its unique index"
    );
    for case in generated(gents_lean_vocab::families::owner_staged_agent_rows::cases).await {
        let input = &case.input;
        let owner = match input.path.as_str() {
            "forged_agent_row" => &victim,
            "genuine_nonce_foreign_did" => &foreign,
            "no_proof" | "derived_agent_row" => &agent,
            other => panic!("unknown modeled path {other}"),
        };
        let requester = match input.requester.as_str() {
            "admin" => f.admin.as_ref(),
            other => panic!("unknown modeled requester {other}"),
        };
        let transports: &[&str] = if input.path == "no_proof" {
            &["no_proof"]
        } else {
            &["http", "embedded"]
        };
        for transport in transports {
            let placement = create_linked(
                &f.client(owner.as_ref()),
                "RepositoryPlacement",
                serde_json::json!({
                    "repository_id": format!("{}-{transport}", input.path),
                    "node_did": runtime.did(),
                    "host_path": "/tmp/repository",
                    "enabled": true,
                    "readers": [{"agent_did": f.target.as_str()}],
                }),
                &node_doc,
            )
            .await;
            let change = OwnerStagedChange::PlacementReader {
                placement_doc_id: placement.clone(),
                reader_did: f.target.to_string(),
            };
            let direct = f.direct(requester, &change).await;
            let outcome = staged_grant(&f, requester, &change, transport).await;
            let staged = f.reads(&f.target, "RepositoryPlacement", &placement).await;
            case.check(
                gents_lean_vocab::families::owner_staged_agent_rows::RelationOutput {
                    direct,
                    staged,
                    outcome: outcome.to_owned(),
                },
            );
        }
    }
    f.node.shutdown().await.unwrap();
}

/// Lean `Conformance.OwnerStaged.targets`
/// (`Identity.OwnerStaged.out_of_kind_targets_are_refused`), replayed on real
/// runtime-owned documents over signed HTTP and in the requester's embedded
/// transaction: a cursor writer must be an Agent the runtime controls, a
/// placement reader must be declared by the placement, a workspace selection
/// must name a Callback bound to the Agent (its configuration selects the
/// Agent), and a writer of the cursor (document `update` without Node
/// authority) is denied.
#[nuclei::test]
async fn owner_staged_targets_follow_their_operation_kind() {
    let f = Fixture::start().await;
    crate::node_extension::attach_all(
        &f.node,
        &crate::node_extension::Extensions::of(Arc::new(
            crate::config_client::CallbackAgentSelection(fixture_callback_agents),
        )),
    )
    .unwrap();
    let runtime = f.runtime.clone();
    let runtime_did = did(runtime.did());
    let runtime_access = ConfigAccess::local_as(f.node.clone(), runtime_did.clone());
    let node_doc = runtime_node_doc(&f).await;
    // The cursor's current writer and the Agent it is rebound to.
    let writer = genuine_agent(&f, &runtime_access).await;
    let sibling = genuine_agent(&f, &runtime_access).await;
    let sibling_doc = {
        let response = runtime_access
            .execute(&format!(
                r#"{{ Agent(filter: {{agent_did: {{_eq: "{}"}}}}) {{_docID}} }}"#,
                sibling.did()
            ))
            .await
            .unwrap();
        gents_protocol::graphql::graphql_rows_from_response(&response, "Agent")[0]["_docID"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    runtime_access
        .transact_write("test.owner_staged_route.agent_parent", |txn| {
            let (sibling_doc, node_doc) = (&sibling_doc, &node_doc);
            Box::pin(async move {
                txn.add_resource_relationship("Agent", sibling_doc, "parent", "nodes", node_doc)
                    .await
            })
        })
        .await
        .unwrap();
    let mut documents = Vec::new();
    for index in 0..2 {
        let cursor = create_linked(
            &runtime_access,
            "EventSourceCursor",
            serde_json::json!({
                "cursor_key": format!("cursor-{index}"),
                "owner_did": runtime.did(),
                "consumer": {"agent_did": writer.did()},
                "source_collection": "Node",
            }),
            &node_doc,
        )
        .await;
        runtime_access
            .transact_write("test.owner_staged_route.cursor_writer", |txn| {
                let (cursor, writer) = (&cursor, did(writer.did()));
                Box::pin(async move {
                    txn.add_actor_relationship("EventSourceCursor", cursor, "writer", &writer)
                        .await
                })
            })
            .await
            .unwrap();
        documents.push(cursor);
    }
    let placement = create_linked(
        &runtime_access,
        "RepositoryPlacement",
        serde_json::json!({
            "repository_id": "declared",
            "node_did": runtime.did(),
            "host_path": "/tmp/declared",
            "enabled": true,
            "readers": [{"agent_did": f.target.as_str()}],
        }),
        &node_doc,
    )
    .await;
    let mut triggers = Vec::new();
    for index in 0..2 {
        triggers.push(
            create_linked(
                &runtime_access,
                "Trigger",
                serde_json::json!({
                    "node_did": runtime.did(),
                    "trigger_id": format!("reader-{index}"),
                    "task_id": "task",
                }),
                &node_doc,
            )
            .await,
        );
    }
    // A Callback selects the workspace Agents its handler names
    // (`workspace_selection::selected_agents`): `bound` names the sibling,
    // `unbound` names another Agent.
    let mut callbacks = Vec::new();
    for (callback, selected) in [("bound", sibling.did()), ("unbound", writer.did())] {
        callbacks.push(
            create_linked(
                &runtime_access,
                "Callback",
                serde_json::json!({
                    "callback_id": callback, "node_did": runtime.did(), "enabled": true,
                    "handler": {"kind": "built_in", "emitter": "create_workspace", "workspace_agents": {
                        "writer_agent_did": selected, "integrator_agent_did": selected}},
                    "capabilities": ["create_workspace", "observe_dirty_base"],
                }),
                &node_doc,
            )
            .await,
        );
    }
    for callback in &callbacks {
        crate::test_support::relationships::actor_in_txn(
            &runtime_access,
            "Callback",
            callback,
            "reader",
            &f.target,
            false,
        )
        .await
        .unwrap();
    }
    let outsider = did(f.outsider.did());
    let sibling_did = did(sibling.did());
    for ((transport, cursor), trigger) in ["http", "embedded"]
        .into_iter()
        .zip(&documents)
        .zip(&triggers)
    {
        for case in generated(gents_lean_vocab::families::owner_staged_targets::cases).await {
            let input = &case.input;
            let (change, subject, collection, doc) = match input.path.as_str() {
                "event_cursor_rebind" => (
                    OwnerStagedChange::EventCursorWriter {
                        cursor_doc_id: cursor.clone(),
                        agent_did: sibling.did().to_owned(),
                    },
                    &sibling_did,
                    "EventSourceCursor",
                    cursor,
                ),
                "event_cursor_outsider_writer" => (
                    OwnerStagedChange::EventCursorWriter {
                        cursor_doc_id: cursor.clone(),
                        agent_did: f.outsider.did().to_owned(),
                    },
                    &outsider,
                    "EventSourceCursor",
                    cursor,
                ),
                "declared_placement_readers" => (
                    OwnerStagedChange::PlacementReader {
                        placement_doc_id: placement.clone(),
                        reader_did: f.target.to_string(),
                    },
                    &f.target,
                    "RepositoryPlacement",
                    &placement,
                ),
                "placement_undeclared_reader" => (
                    OwnerStagedChange::PlacementReader {
                        placement_doc_id: placement.clone(),
                        reader_did: f.outsider.did().to_owned(),
                    },
                    &outsider,
                    "RepositoryPlacement",
                    &placement,
                ),
                "workspace_selection" => (
                    OwnerStagedChange::WorkspaceSelection {
                        agent_doc_id: sibling_doc.clone(),
                        callback_doc_id: callbacks[0].clone(),
                    },
                    &f.target,
                    "Agent",
                    &sibling_doc,
                ),
                "workspace_unbound_callback" => (
                    OwnerStagedChange::WorkspaceSelection {
                        agent_doc_id: sibling_doc.clone(),
                        callback_doc_id: callbacks[1].clone(),
                    },
                    &f.target,
                    "Agent",
                    &sibling_doc,
                ),
                "configuration_reader" => (
                    OwnerStagedChange::ConfigurationReader {
                        configuration: gents_protocol::owner_staged::SelectedConfiguration::Trigger,
                        doc_id: trigger.clone(),
                        agent_did: sibling.did().to_owned(),
                    },
                    &sibling_did,
                    "Trigger",
                    trigger,
                ),
                "configuration_outsider_reader" => (
                    OwnerStagedChange::ConfigurationReader {
                        configuration: gents_protocol::owner_staged::SelectedConfiguration::Trigger,
                        doc_id: trigger.clone(),
                        agent_did: f.outsider.did().to_owned(),
                    },
                    &outsider,
                    "Trigger",
                    trigger,
                ),
                other => panic!("unknown modeled path {other}"),
            };
            let requester: &dyn NodeIdentity = match input.requester.as_str() {
                "user" => f.user.as_ref(),
                "outsider" => f.outsider.as_ref(),
                "agent" => writer.as_ref(),
                other => panic!("unknown modeled requester {other}"),
            };
            assert!(
                !f.reads(subject, collection, doc).await,
                "{input:?} {transport}"
            );
            let direct = f.direct(requester, &change).await;
            let outcome = staged_grant(&f, requester, &change, transport).await;
            let staged = f.reads(subject, collection, doc).await;
            case.check(
                gents_lean_vocab::families::owner_staged_targets::RelationOutput {
                    direct,
                    staged,
                    outcome: outcome.to_owned(),
                },
            );
            if outcome == "staged" {
                let revoked = if transport == "http" {
                    f.client(requester)
                        .request_owner_staged(&change, false)
                        .await
                } else {
                    ConfigAccess::local_as(f.node.clone(), did(requester.did()))
                        .with_runtime_agent_proof(crate::identity::RuntimeAgentProof::new(
                            runtime.clone(),
                        ))
                        .request_verified_client_owner_staged(&change, false)
                        .await
                };
                revoked.unwrap();
            }
        }
    }
    f.node.shutdown().await.unwrap();
}

/// Lean `Conformance.OwnerStaged.hostAccess`
/// (`Identity.OwnerStaged.host_access_stages_only_controlled_cursor_writers`):
/// a hosted Agent holding Node administration grants a runtime-owned cursor's
/// writer in its own embedded transaction. Through the access the host builds
/// from the Agent's derived signer it stages a sibling Agent and refuses a
/// forged row's DID and an outsider by kind; through an embedded transaction
/// without the runtime key every target is refused by kind.
#[nuclei::test]
async fn host_access_stages_only_controlled_cursor_writers() {
    let f = Fixture::start().await;
    let runtime = f.runtime.clone();
    let runtime_access = ConfigAccess::local_as(f.node.clone(), did(runtime.did()));
    let node_doc = runtime_node_doc(&f).await;
    let requester = genuine_agent(&f, &runtime_access).await;
    let requester_did = did(requester.did());
    f.client(f.user.as_ref())
        .add_actor_relationship("Node", &node_doc, "administrator", &requester_did)
        .await
        .unwrap();
    let sibling = genuine_agent(&f, &runtime_access).await;
    let forged: Arc<dyn NodeIdentity> = Arc::new(
        crate::identity::KeyIdentity::load_or_create(f.keys.path().join("forged.key"), None)
            .unwrap(),
    );
    for permission in [
        crate::config_client::NodePermission::CollectionGet,
        crate::config_client::NodePermission::DocumentRead,
    ] {
        runtime_access
            .grant_node_permission(&did(forged.did()), permission)
            .await
            .unwrap();
    }
    agent_row(
        &runtime_access,
        runtime.did(),
        forged.did(),
        &"f".repeat(64),
    )
    .await
    .unwrap();
    let cursor = create_linked(
        &runtime_access,
        "EventSourceCursor",
        serde_json::json!({
            "cursor_key": "host-access",
            "owner_did": runtime.did(),
            "consumer": {"agent_did": requester.did()},
            "source_collection": "Node",
        }),
        &node_doc,
    )
    .await;
    let host_access = ConfigAccess::local_with_agent_signer(
        f.node.clone(),
        requester_did.clone(),
        requester.managed_agent_signer().unwrap(),
    )
    .unwrap();
    let foreign_access = ConfigAccess::local_as(f.node.clone(), requester_did.clone());
    for case in generated(gents_lean_vocab::families::owner_staged_host_access::cases).await {
        let input = &case.input;
        let target = did(match input.target.as_str() {
            "sibling" => sibling.did(),
            "user" => forged.did(),
            "outsider" => f.outsider.did(),
            other => panic!("unknown modeled target {other}"),
        });
        let change = OwnerStagedChange::EventCursorWriter {
            cursor_doc_id: cursor.clone(),
            agent_did: target.to_string(),
        };
        assert!(
            !f.reads(&target, "EventSourceCursor", &cursor).await,
            "{input:?}"
        );
        let request = |grant: bool| {
            let change = &change;
            let (host_access, foreign_access) = (&host_access, &foreign_access);
            async move {
                match input.carrier.as_str() {
                    "host_access" => {
                        host_access
                            .transact_write("test.owner_staged_route.host_access", |txn| {
                                Box::pin(
                                    async move { txn.request_owner_staged(change, grant).await },
                                )
                            })
                            .await
                    }
                    "foreign" => {
                        foreign_access
                            .request_verified_client_owner_staged(change, grant)
                            .await
                    }
                    other => panic!("unknown modeled carrier {other}"),
                }
            }
        };
        let outcome = match request(true).await {
            Ok(()) => "staged",
            Err(ConfigClientError::OwnerStagedRelationshipDenied { .. }) => "denied",
            Err(ConfigClientError::OwnerStagedRelationshipUnmanaged { .. }) => "unmanaged",
            Err(ConfigClientError::OwnerStagedTargetRefused { .. }) => "out_of_kind",
            Err(error) => panic!("{input:?}: unexpected owner-staged error {error:#}"),
        };
        let staged = f.reads(&target, "EventSourceCursor", &cursor).await;
        assert_eq!(staged, outcome == "staged", "{input:?}");
        case.check(
            gents_lean_vocab::families::owner_staged_host_access::HostOutput {
                outcome: outcome.to_owned(),
            },
        );
        if staged {
            request(false).await.unwrap();
        }
    }
    f.node.shutdown().await.unwrap();
}

/// `Identity.OwnerStaged.applyOverHttp` plan guards and route nonce authority:
/// - Unconfirmed PLAN discard revokes nothing and does not rerun.
/// - Dispatched client-signed graph without replay authorization revokes nothing.
/// - Unauthorized signed commands are denied before consuming a nonce, while an
///   authorized command consumes its nonce once.
#[nuclei::test]
async fn owner_staged_plan_guards_and_unauthorized_nonce_protection() {
    let f = Fixture::start().await;
    f.client(f.user.as_ref())
        .request_owner_staged(&f.change(&f.route), true)
        .await
        .unwrap();
    assert_eq!(f.readable().await, vec![f.route.clone()]);

    let passes = std::sync::atomic::AtomicUsize::new(0);
    let client = f.client(f.admin.as_ref());
    let reached = Arc::new(nuclei::sync::Notify::new());
    let cleanup = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let applied = crate::config_client::ConfigApplyTxn::with_rollback_failure_retry_boundary(
        reached,
        cleanup,
        client.transact_write("test.owner_staged_route.unconfirmed", |txn| {
            let (passes, change) = (&passes, f.change(&f.route));
            Box::pin(async move {
                txn.authorize_planned_replay();
                passes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                txn.request_owner_staged(&change, false).await
            })
        }),
    )
    .await;
    assert!(
        matches!(applied, Err(ConfigClientError::OwnerStagedPlanUnconfirmed)),
        "{applied:?}"
    );
    assert_eq!(passes.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(f.readable().await, vec![f.route.clone()]);

    let marker = format!("did:key:z{}", uuid::Uuid::new_v4().simple());
    let replay_passes = std::sync::atomic::AtomicUsize::new(0);
    let applied = client
        .transact_write("test.owner_staged_route.unauthorized_replay", |txn| {
            let (passes, marker, change) = (&replay_passes, &marker, f.change(&f.route));
            Box::pin(async move {
                passes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                txn.execute_client_signed_create(
                    "mutation($input: NodeMutationInputArg!) { create_Node(input: $input) { _docID } }",
                    &serde_json::json!({"input": {"node_did": marker}}),
                    gents_protocol::schemas::NODE,
                )
                .await?;
                txn.request_owner_staged(&change, false).await
            })
        })
        .await;
    assert!(
        matches!(
            applied,
            Err(ConfigClientError::OwnerStagedPlanReplayUnauthorized)
        ),
        "{applied:?}"
    );
    assert_eq!(replay_passes.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(f.readable().await, vec![f.route.clone()]);

    let runtime = ConfigAccess::local_as(f.node.clone(), did(f.runtime.did()));
    let nonces = || async {
        let response = runtime
            .execute("{ EnrollmentOperatorNonce { _docID } }")
            .await
            .unwrap();
        gents_protocol::graphql::graphql_rows_from_response(&response, "EnrollmentOperatorNonce")
            .len()
    };
    let before = nonces().await;
    for doc in [&f.route, &f.missing, &f.foreign] {
        let command = f.command(f.outsider.as_ref(), doc, true).await;
        let (status, body) = f.post(&command, Some(f.outsider.as_ref())).await;
        assert_eq!(route_outcome(status, &body), "denied", "{body}");
    }
    assert_eq!(nonces().await, before);
    let command = f.command(f.admin.as_ref(), &f.route, true).await;
    let (status, body) = f.post(&command, Some(f.admin.as_ref())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(nonces().await, before + 1);
    let (status, body) = f.post(&command, Some(f.admin.as_ref())).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "replayed nonce: {body}");
    f.node.shutdown().await.unwrap();
}

/// Lean `Conformance.OwnerStaged.cursorSeed`
/// (`Identity.OwnerStaged.seedCursorDecision`): replays the production embedded
/// dispatch (`seed_node_event_source_cursor` with `force = false`) across
/// runtime, User, Node-admin, controlled Agent, outsider, and tenant-scoped
/// seeds, plus signed HTTP `/config/event-cursor/seed`, verifying writer read
/// authority, admin revocation, and idempotent re-seed preservation.
#[nuclei::test]
async fn cursor_seed_matches_lean_across_transports() {
    let f = Fixture::start().await;
    let runtime = f.runtime.clone();
    let runtime_did = did(runtime.did());
    let runtime_access = ConfigAccess::local_as(f.node.clone(), runtime_did.clone())
        .with_runtime_agent_proof(crate::identity::RuntimeAgentProof::new(runtime.clone()));
    let node_doc = runtime_node_doc(&f).await;
    let tenant_doc = create_linked(
        &runtime_access,
        "Tenant",
        serde_json::json!({
            "_nodeID": node_doc,
            "tenant_id": "tenant-a",
            "node_did": runtime.did(),
            "display_name": "Tenant A",
            "created_at": "2026-01-01T00:00:00Z",
        }),
        &node_doc,
    )
    .await;
    runtime_access
        .add_actor_relationship("Tenant", &tenant_doc, "tenant_owner", &did(f.user.did()))
        .await
        .unwrap();
    let agent = genuine_agent(&f, &runtime_access).await;
    let sibling = genuine_agent(&f, &runtime_access).await;
    let agent_did = did(agent.did());
    let sibling_did = did(sibling.did());
    let outsider_did = did(f.outsider.did());
    let agent_access = ConfigAccess::local_with_agent_signer(
        f.node.clone(),
        agent_did.clone(),
        agent.managed_agent_signer().unwrap(),
    )
    .unwrap();
    let seed_direct = |access: &ConfigAccess,
                       seed: &SeedEventCursorRequest,
                       parent_res: &'static str,
                       parent_doc: &str| {
        let access = access.clone();
        let seed = seed.clone();
        let parent_doc = parent_doc.to_owned();
        async move {
            let cursor = gents_protocol::trigger_delivery::EventSourceCursor {
                cursor_key: seed.cursor_key(),
                owner_did: seed.owner_did.clone(),
                consumer: seed.consumer.clone(),
                source_collection: seed.source_collection.clone(),
                after: seed.after.clone(),
            };
            let existing = access
                .execute(&format!(
                    r#"{{ EventSourceCursor(filter: {{cursor_key: {{_eq: "{}"}}}}, limit: 2) {{ _docID }} }}"#,
                    crate::graphql::escape_graphql_string(&cursor.cursor_key),
                ))
                .await
                .unwrap();
            if let Some(doc_id) = existing["data"]["EventSourceCursor"]
                .as_array()
                .and_then(|rows| rows.first())
                .and_then(|row| row["_docID"].as_str())
                .filter(|id| !id.is_empty())
            {
                return doc_id.to_owned();
            }
            let writer = did(&seed.writer_agent_did);
            access
                .transact_write("test.owner_staged_route.direct_seed", |txn| {
                    let (cursor, parent_doc, writer) = (&cursor, &parent_doc, &writer);
                    Box::pin(async move {
                        let created = txn
                            .execute_client_signed_create(
                                "mutation($input: EventSourceCursorMutationInputArg!) { create_EventSourceCursor(input: $input) { _docID } }",
                                &serde_json::json!({ "input": cursor }),
                                gents_protocol::schemas::EVENT_SOURCE_CURSOR,
                            )
                            .await?;
                        let doc_id =
                            crate::graphql::created_doc_id(&created, "EventSourceCursor")?;
                        let parent_rel = if parent_res == "tenants" {
                            "tenant_parent"
                        } else {
                            "parent"
                        };
                        txn.add_resource_relationship(
                            "EventSourceCursor",
                            &doc_id,
                            parent_rel,
                            parent_res,
                            parent_doc,
                        )
                        .await?;
                        txn.add_actor_relationship("EventSourceCursor", &doc_id, "writer", writer)
                            .await?;
                        Ok::<_, anyhow::Error>(doc_id)
                    })
                })
                .await
                .unwrap()
        }
    };

    for (index, case) in generated(gents_lean_vocab::families::owner_staged_cursor_seed::cases)
        .await
        .into_iter()
        .enumerate()
    {
        let input = &case.input;
        let writer_did = match input.writer.as_str() {
            "agent" => &agent_did,
            "sibling" => &sibling_did,
            "outsider" => &outsider_did,
            other => panic!("unknown modeled writer {other}"),
        };
        let trigger_id = if input.tenant_scoped {
            gents_protocol::trigger_delivery::scoped_automation_key(
                "tenant-a",
                &format!("seed-emb-{index}"),
            )
        } else {
            format!("seed-emb-{index}")
        };
        let seed = SeedEventCursorRequest {
            owner_did: runtime.did().to_owned(),
            consumer: gents_protocol::event_delivery::EventConsumer::Trigger { trigger_id },
            source_collection: "Node".into(),
            after: "0".into(),
            writer_agent_did: writer_did.to_string(),
        };

        let run_embedded = |seed: &SeedEventCursorRequest| {
            let seed = seed.clone();
            let runtime_access = runtime_access.clone();
            let agent_access = agent_access.clone();
            let node = f.node.clone();
            let runtime = runtime.clone();
            let requester_did = match input.requester.as_str() {
                "runtime" => runtime_did.clone(),
                "agent" => agent_did.clone(),
                "user" => did(f.user.did()),
                "admin" => did(f.admin.did()),
                "outsider" => outsider_did.clone(),
                other => panic!("unknown modeled requester {other}"),
            };
            async move {
                match input.requester.as_str() {
                    "runtime" => {
                        runtime_access
                            .transact_write("test.owner_staged_route.seed_runtime", |txn| {
                                let seed = &seed;
                                Box::pin(
                                    async move { txn.seed_node_event_source_cursor(seed).await },
                                )
                            })
                            .await
                    }
                    "agent" => {
                        agent_access
                            .transact_write("test.owner_staged_route.seed_agent", |txn| {
                                let seed = &seed;
                                Box::pin(
                                    async move { txn.seed_node_event_source_cursor(seed).await },
                                )
                            })
                            .await
                    }
                    "user" | "admin" | "outsider" => {
                        let outcome = std::sync::Arc::new(std::sync::Mutex::new(None));
                        let outcome_ref = outcome.clone();
                        let result = ConfigAccess::local_as(node, requester_did)
                            .with_runtime_agent_proof(crate::identity::RuntimeAgentProof::new(
                                runtime,
                            ))
                            .transact_verified_client_owner_staged(
                                "test.owner_staged_route.seed_verified",
                                |txn| {
                                    let seed = &seed;
                                    let outcome_ref = outcome_ref.clone();
                                    Box::pin(async move {
                                        let res = txn.seed_node_event_source_cursor(seed).await?;
                                        *outcome_ref.lock().unwrap() = Some(res);
                                        Ok(())
                                    })
                                },
                            )
                            .await;
                        result.map(|()| outcome.lock().unwrap().take().unwrap())
                    }
                    other => panic!("unknown modeled requester {other}"),
                }
            }
        };

        let embedded_result = run_embedded(&seed).await;
        let outcome = match &embedded_result {
            Ok(crate::config_client::EventCursorSeedOutcome::Direct) => "direct",
            Ok(crate::config_client::EventCursorSeedOutcome::Staged { .. }) => "staged",
            Ok(crate::config_client::EventCursorSeedOutcome::Deferred) => {
                panic!("embedded transaction never defers cursor seed")
            }
            Err(ConfigClientError::OwnerStagedRelationshipDenied { .. }) => "denied",
            Err(ConfigClientError::OwnerStagedTargetRefused { .. }) => "out_of_kind",
            Err(error) => panic!("{input:?}: unexpected embedded error {error:#}"),
        };
        let cursor_doc = match embedded_result {
            Ok(crate::config_client::EventCursorSeedOutcome::Staged { doc_id, .. }) => Some(doc_id),
            Ok(crate::config_client::EventCursorSeedOutcome::Direct) => {
                let (access, parent_res, parent_doc) =
                    match (input.requester.as_str(), input.tenant_scoped) {
                        ("runtime", false) => (runtime_access.clone(), "nodes", node_doc.as_str()),
                        ("agent", false) => (agent_access.clone(), "nodes", node_doc.as_str()),
                        ("user", true) => {
                            (f.client(f.user.as_ref()), "tenants", tenant_doc.as_str())
                        }
                        other => panic!("unexpected direct seed requester/scope {other:?}"),
                    };
                Some(seed_direct(&access, &seed, parent_res, parent_doc).await)
            }
            Ok(crate::config_client::EventCursorSeedOutcome::Deferred) => unreachable!(),
            Err(_) => None,
        };
        let (writer_readable, admin_can_revoke, reseed_preserves_revocation) = match cursor_doc {
            Some(doc_id) => {
                let readable = f.reads(writer_did, "EventSourceCursor", &doc_id).await;
                let change = OwnerStagedChange::EventCursorWriter {
                    cursor_doc_id: doc_id.clone(),
                    agent_did: writer_did.to_string(),
                };
                let _ = ConfigAccess::local_as(f.node.clone(), did(f.admin.did()))
                    .with_runtime_agent_proof(crate::identity::RuntimeAgentProof::new(
                        runtime.clone(),
                    ))
                    .request_verified_client_owner_staged(&change, false)
                    .await;
                let after_revoke = f.reads(writer_did, "EventSourceCursor", &doc_id).await;
                let reseed_result = run_embedded(&seed).await;
                if let Ok(crate::config_client::EventCursorSeedOutcome::Direct) = reseed_result {
                    let (access, parent_res, parent_doc) =
                        match (input.requester.as_str(), input.tenant_scoped) {
                            ("runtime", false) => {
                                (runtime_access.clone(), "nodes", node_doc.as_str())
                            }
                            ("agent", false) => (agent_access.clone(), "nodes", node_doc.as_str()),
                            ("user", true) => {
                                (f.client(f.user.as_ref()), "tenants", tenant_doc.as_str())
                            }
                            other => panic!("unexpected direct reseed requester/scope {other:?}"),
                        };
                    let _ = seed_direct(&access, &seed, parent_res, parent_doc).await;
                }
                let after_reseed = f.reads(writer_did, "EventSourceCursor", &doc_id).await;
                (readable, !after_revoke, after_reseed == after_revoke)
            }
            None => (false, false, true),
        };
        case.check(
            gents_lean_vocab::families::owner_staged_cursor_seed::CursorSeedOutput {
                outcome: outcome.to_owned(),
                writer_readable,
                admin_can_revoke,
                reseed_preserves_revocation,
            },
        );

        if !input.tenant_scoped && matches!(input.requester.as_str(), "user" | "admin" | "outsider")
        {
            let requester: &dyn NodeIdentity = match input.requester.as_str() {
                "user" => f.user.as_ref(),
                "admin" => f.admin.as_ref(),
                "outsider" => f.outsider.as_ref(),
                _ => unreachable!(),
            };
            let http_seed = SeedEventCursorRequest {
                owner_did: runtime.did().to_owned(),
                consumer: gents_protocol::event_delivery::EventConsumer::Trigger {
                    trigger_id: format!("seed-http-{index}"),
                },
                source_collection: "Node".into(),
                after: "0".into(),
                writer_agent_did: writer_did.to_string(),
            };
            let http_outcome = match f
                .client(requester)
                .request_seed_event_cursor(&http_seed)
                .await
            {
                Ok(()) => "staged",
                Err(ConfigClientError::OwnerStagedRelationshipDenied { .. }) => "denied",
                Err(ConfigClientError::OwnerStagedTargetRefused { .. }) => "out_of_kind",
                Err(error) => panic!("{input:?} http: unexpected error {error:#}"),
            };
            assert_eq!(http_outcome, outcome, "HTTP parity for {input:?}");
        }
    }
    f.node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn cursor_seed_route_enforces_nonces_idempotency_tenant_rejection_and_hosted_pack_upgrade() {
    let f = Fixture::start().await;
    let runtime = f.runtime.clone();
    let runtime_did = did(runtime.did());
    let runtime_access = ConfigAccess::local_as(f.node.clone(), runtime_did.clone())
        .with_runtime_agent_proof(crate::identity::RuntimeAgentProof::new(runtime.clone()));
    let agent = genuine_agent(&f, &runtime_access).await;
    let agent_did = did(agent.did());

    let nonces = || async {
        let response = runtime_access
            .execute("{ EnrollmentOperatorNonce { _docID } }")
            .await
            .unwrap();
        gents_protocol::graphql::graphql_rows_from_response(&response, "EnrollmentOperatorNonce")
            .len()
    };

    let seed = SeedEventCursorRequest {
        owner_did: runtime.did().to_owned(),
        consumer: gents_protocol::event_delivery::EventConsumer::Trigger {
            trigger_id: "nonce-test-trigger".into(),
        },
        source_collection: "Node".into(),
        after: "0".into(),
        writer_agent_did: agent_did.to_string(),
    };
    let before = nonces().await;
    let outsider_cmd = f.seed_command(f.outsider.as_ref(), seed.clone()).await;
    let (status, body) = f.post_seed(&outsider_cmd, Some(f.outsider.as_ref())).await;
    assert_eq!(route_outcome(status, &body), "denied", "{body}");
    assert_eq!(nonces().await, before);

    let tenant_seed = SeedEventCursorRequest {
        consumer: gents_protocol::event_delivery::EventConsumer::Trigger {
            trigger_id: gents_protocol::trigger_delivery::scoped_automation_key(
                "tenant-a",
                "tenant-trig",
            ),
        },
        ..seed.clone()
    };
    let tenant_cmd = f.seed_command(f.user.as_ref(), tenant_seed.clone()).await;
    let (status, body) = f.post_seed(&tenant_cmd, Some(f.user.as_ref())).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "invalidCommand", "{body}");
    assert_eq!(nonces().await, before);
    assert!(matches!(
        runtime_access.request_seed_event_cursor(&tenant_seed).await,
        Err(ConfigClientError::OwnerStagedRelationshipDenied { .. })
    ));

    let user_cmd = f.seed_command(f.user.as_ref(), seed.clone()).await;
    let (status, body) = f.post_seed(&user_cmd, Some(f.user.as_ref())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(nonces().await, before + 1);
    let (status, body) = f.post_seed(&user_cmd, Some(f.user.as_ref())).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "replayed nonce: {body}");

    let cursor_key = seed.cursor_key();
    let rows = runtime_access
        .execute(&format!(
            r#"{{ EventSourceCursor(filter: {{cursor_key: {{_eq: "{}"}}}}, limit: 2) {{ _docID after }} }}"#,
            crate::graphql::escape_graphql_string(&cursor_key),
        ))
        .await
        .unwrap();
    let doc_id = rows["data"]["EventSourceCursor"][0]["_docID"]
        .as_str()
        .unwrap()
        .to_owned();
    runtime_access
        .write(
            "test.owner_staged_route.advance_cursor_after",
            &format!(
                r#"mutation {{ update_EventSourceCursor(docID: "{}", input: {{ after: "5" }}) {{ _docID }} }}"#,
                crate::graphql::escape_graphql_string(&doc_id),
            ),
        )
        .await
        .unwrap();
    f.client(f.admin.as_ref())
        .request_owner_staged(
            &OwnerStagedChange::EventCursorWriter {
                cursor_doc_id: doc_id.clone(),
                agent_did: agent_did.to_string(),
            },
            false,
        )
        .await
        .unwrap();
    assert!(!f.reads(&agent_did, "EventSourceCursor", &doc_id).await);

    f.client(f.user.as_ref())
        .request_seed_event_cursor(&seed)
        .await
        .unwrap();
    let after_reseed = runtime_access
        .execute(&format!(
            r#"{{ EventSourceCursor(filter: {{cursor_key: {{_eq: "{}"}}}}, limit: 2) {{ _docID after }} }}"#,
            crate::graphql::escape_graphql_string(&cursor_key),
        ))
        .await
        .unwrap();
    assert_eq!(after_reseed["data"]["EventSourceCursor"][0]["after"], "5");
    assert!(!f.reads(&agent_did, "EventSourceCursor", &doc_id).await);

    let local_seed = SeedEventCursorRequest {
        consumer: gents_protocol::event_delivery::EventConsumer::Trigger {
            trigger_id: "local-request-seed".into(),
        },
        ..seed.clone()
    };
    runtime_access
        .request_seed_event_cursor(&local_seed)
        .await
        .unwrap();
    let local_rows = runtime_access
        .execute(&format!(
            r#"{{ EventSourceCursor(filter: {{cursor_key: {{_eq: "{}"}}}}, limit: 2) {{ _docID }} }}"#,
            crate::graphql::escape_graphql_string(&local_seed.cursor_key()),
        ))
        .await
        .unwrap();
    assert_eq!(
        local_rows["data"]["EventSourceCursor"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "Local request_seed_event_cursor must create the runtime-owned cursor"
    );

    let pack_user = ConfigAccess::local_as(f.node.clone(), did(f.user.did()))
        .with_runtime_agent_proof(crate::identity::RuntimeAgentProof::new(runtime.clone()));
    let scope = crate::config_client::PackApprovalScope {
        node_did: runtime.did().to_owned(),
        pack_digests: vec!["sha256:pack".into()],
        nonce: "pack-nonce".into(),
    };
    let approver = Arc::new(crate::test_support::doubles::UnusedPackApprover);
    let legacy_seed = SeedEventCursorRequest {
        owner_did: runtime.did().to_owned(),
        consumer: gents_protocol::event_delivery::EventConsumer::Trigger {
            trigger_id: "hosted-pack-trigger".into(),
        },
        source_collection: "Node".into(),
        after: "0".into(),
        writer_agent_did: agent_did.to_string(),
    };
    let legacy_doc_id = pack_user
        .transact_verified_pack_with_approver(
            "test.owner_staged_route.hosted_pack_install",
            scope.clone(),
            approver.clone(),
            |txn| {
                let legacy_seed = &legacy_seed;
                Box::pin(async move {
                    match txn
                        .approved_interpreter()?
                        .seed_node_event_source_cursor(legacy_seed)
                        .await?
                    {
                        crate::config_client::EventCursorSeedOutcome::Staged { doc_id, .. } => {
                            Ok::<_, ConfigClientError>(doc_id)
                        }
                        other => {
                            panic!("expected Staged cursor on hosted pack install, got {other:?}")
                        }
                    }
                })
            },
        )
        .await
        .unwrap();
    assert!(
        f.reads(&agent_did, "EventSourceCursor", &legacy_doc_id)
            .await
    );

    let migrated_seed = SeedEventCursorRequest {
        source_collection: "Agent".into(),
        ..legacy_seed.clone()
    };
    let migrated_doc_id = pack_user
        .transact_verified_pack_with_approver(
            "test.owner_staged_route.hosted_pack_upgrade",
            scope,
            approver,
            |txn| {
                let legacy_doc_id = &legacy_doc_id;
                let agent_did = &agent_did;
                let migrated_seed = &migrated_seed;
                Box::pin(async move {
                    let interpreter = txn.approved_interpreter()?;
                    interpreter
                        .request_owner_staged(
                            &OwnerStagedChange::EventCursorWriter {
                                cursor_doc_id: legacy_doc_id.clone(),
                                agent_did: agent_did.to_string(),
                            },
                            false,
                        )
                        .await?;
                    match interpreter
                        .seed_node_event_source_cursor(migrated_seed)
                        .await?
                    {
                        crate::config_client::EventCursorSeedOutcome::Staged { doc_id, .. } => {
                            Ok::<_, ConfigClientError>(doc_id)
                        }
                        other => {
                            panic!("expected Staged cursor on hosted pack upgrade, got {other:?}")
                        }
                    }
                })
            },
        )
        .await
        .unwrap();
    assert!(
        !f.reads(&agent_did, "EventSourceCursor", &legacy_doc_id)
            .await
    );
    assert!(
        f.reads(&agent_did, "EventSourceCursor", &migrated_doc_id)
            .await
    );

    let replay_client = ConfigAccess::Graphql(
        endpoint(&f.graphql, f.user.as_ref())
            .with_pack_replay(Arc::new(crate::test_support::doubles::UnusedPackReplay))
            .unwrap(),
    );
    replay_client
        .transact_write("test.owner_staged_route.pack_replay_lockstep", |txn| {
            let legacy_doc_id = &legacy_doc_id;
            let agent_did = &agent_did;
            let migrated_seed = &migrated_seed;
            Box::pin(async move {
                txn.request_owner_staged(
                    &OwnerStagedChange::EventCursorWriter {
                        cursor_doc_id: legacy_doc_id.clone(),
                        agent_did: agent_did.to_string(),
                    },
                    false,
                )
                .await?;
                assert_eq!(
                    txn.seed_node_event_source_cursor(migrated_seed).await?,
                    crate::config_client::EventCursorSeedOutcome::Deferred
                );
                Ok::<_, ConfigClientError>(())
            })
        })
        .await
        .unwrap();

    f.node.shutdown().await.unwrap();
}
