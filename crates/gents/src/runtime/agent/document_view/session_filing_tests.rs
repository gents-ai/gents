use crate::runtime::agent::DocumentRuntimeOptions;
use crate::test_support::running_runtime::{AgentRuntimeHome, BootedRuntime};
use gents_inference::test_support::scripted_backend::ScriptedBackend;
use gents_session::session::{HistoryObservation, HistoryObservationRows};
use gents_store::config_client::ConfigAccess;
use gents_store::identity::{GrantSet, KeyIdentity, NodeIdentity as _};
use gents_store::test_support::relationships::{actor_in_txn, resource_in_txn};
use serde_json::{json, Map, Value};

#[derive(Clone, Copy, PartialEq, Debug, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum Actor {
    OtherAgent,
    SessionWriter,
    Replier,
}

#[derive(Clone, Copy, PartialEq, Debug, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum Filing {
    Nowhere,
    OwnSession,
    AnothersSession,
}

#[derive(Clone, Copy, PartialEq, Debug, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum Resource {
    Children,
    GoalControls,
    SessionInterrupts,
    DeliveredRequests,
    SessionAccessGrants,
}

impl Resource {
    const fn policy_name(self) -> &'static str {
        match self {
            Self::Children => "children",
            Self::GoalControls => "goal_controls",
            Self::SessionInterrupts => "session_interrupts",
            Self::DeliveredRequests => "delivered_requests",
            Self::SessionAccessGrants => "session_access_grants",
        }
    }
}

fn gated_relation_of(collection: &str) -> &'static str {
    if sdl_of(collection).is_some_and(|sdl| sdl.contains(r#"@policy(relation: "session")"#)) {
        "session"
    } else {
        "parent"
    }
}

struct Scope {
    home: AgentRuntimeHome,
    backend: ScriptedBackend,
    actor: Actor,
    access: ConfigAccess,
    did: String,
    agent_doc: String,
    session_agent: (String, String),
    node_doc: String,
}

fn short(error: impl std::fmt::Display) -> String {
    format!("{error:#}")
        .replace('\n', " ")
        .chars()
        .take(170)
        .collect()
}

pub(super) fn sdl_of(collection: &str) -> Option<&'static str> {
    gents_protocol::schemas::ALL
        .iter()
        .chain(gents_protocol::schemas::RUNTIME_ALL)
        .copied()
        .chain([
            gents_protocol::schemas::EXTERNAL_IMPORT_CURSOR,
            gents_protocol::schemas::SESSION_SEARCH_CHUNK,
        ])
        .find(|sdl| {
            [' ', '\n']
                .iter()
                .any(|end| sdl.contains(&format!("type {collection}{end}")))
        })
}

async fn one_doc(access: &ConfigAccess, query: &str, root: &str) -> String {
    let rows = access.execute(query).await.unwrap();
    rows["data"][root][0]["_docID"].as_str().unwrap().to_owned()
}

impl Scope {
    async fn start(actor: Actor) -> Self {
        let backend = ScriptedBackend::start("default", vec![]).unwrap();
        let name = format!("create-scope-{actor:?}").to_lowercase();
        let home = AgentRuntimeHome::start(
            &name,
            None,
            backend.endpoint(),
            4,
            gents_inference::backends::registry::HEALTHY_PROBE_STATUS,
        )
        .await;
        let node_access = home.home.node_access();
        let agent_doc = one_doc(
            &home.home.user_access,
            &format!(
                r#"{{ Agent(filter: {{agent_did: {{_eq: "{}"}}}}) {{ _docID }} }}"#,
                home.binding.agent_did
            ),
            "Agent",
        )
        .await;
        let node_doc = one_doc(&node_access, "{ Node { _docID } }", "Node").await;
        let key = || {
            KeyIdentity::load_or_create(
                std::env::temp_dir().join(format!("{name}-{}.key", uuid::Uuid::new_v4())),
                None,
            )
            .unwrap()
        };
        let mut session_agent = (home.binding.agent_did.clone(), agent_doc.clone());
        let (access, did) = match actor {
            Actor::OtherAgent => {
                let (_, agent) = home.add_agent_with_tools(json!({})).await;
                let own = format!(
                    r#"{{ Agent(filter: {{agent_did: {{_eq: "{}"}}}}) {{ _docID }} }}"#,
                    agent.did()
                );
                session_agent = (
                    agent.did().to_owned(),
                    one_doc(&home.home.user_access, &own, "Agent").await,
                );
                (
                    home.access_for_agent(agent.as_ref()),
                    agent.did().to_owned(),
                )
            }
            Actor::SessionWriter | Actor::Replier => {
                let key = key();
                let did = key.did().parse().unwrap();
                GrantSet::AgentBaseline
                    .grant(&node_access, &did)
                    .await
                    .unwrap();
                actor_in_txn(
                    &home.home.user_access,
                    "Agent",
                    &agent_doc,
                    "session_writer",
                    &did,
                    false,
                )
                .await
                .unwrap();
                (home.home.client_access(&key), key.did().to_owned())
            }
        };
        Self {
            home,
            backend,
            actor,
            access,
            did,
            agent_doc,
            session_agent,
            node_doc,
        }
    }

    async fn create(&self, collection: &str, input: Value) -> Result<String, String> {
        let sdl = sdl_of(collection).ok_or("no schema")?;
        let mutation = format!(
            "mutation($input: {collection}MutationInputArg!) {{ create_{collection}(input: $input) {{ _docID }} }}"
        );
        let variables = json!({ "input": input });
        let managed = self.actor == Actor::OtherAgent;
        let response = self
            .access
            .transact_write("test.create", |txn| {
                let (mutation, variables) = (&mutation, &variables);
                Box::pin(async move {
                    if managed {
                        txn.execute_with_variables(mutation, variables).await
                    } else {
                        txn.execute_client_signed_create(mutation, variables, sdl)
                            .await
                    }
                })
            })
            .await
            .map_err(|error| {
                let denied = error.is_permission_denied() || error.is_create_refused();
                format!("denied={denied} {}", short(error))
            })?;
        gents_store::graphql::created_doc_id(&response, collection).map_err(short)
    }

    async fn link(
        &self,
        collection: &str,
        doc: &str,
        relation: &str,
        resource: &str,
        parent: &str,
    ) -> Result<(), gents_store::config_client::ConfigClientError> {
        resource_in_txn(
            &self.access,
            collection,
            doc,
            relation,
            resource,
            parent,
            false,
        )
        .await
    }

    async fn session_doc(&self, session: &str) -> String {
        one_doc(
            &self.home.home.user_access,
            &format!(
                r#"{{ AgentSession(filter: {{session_id: {{_eq: "{session}"}}}}) {{ _docID }} }}"#
            ),
            "AgentSession",
        )
        .await
    }

    async fn turn(&self, session: &str, request: &str, content: &str) -> (String, String) {
        let doc = self
            .home
            .submit_request(&self.home.binding.agent_did, request, session, content)
            .await;
        let query =
            format!(r#"{{ AgentRequest(docID: "{doc}") {{ lifecycle_state failure_reason }} }}"#);
        let rows = gents_store::test_support::rows_when(
            &self.home.home.user_access,
            "AgentRequest",
            &query,
            |data| {
                data["AgentRequest"][0]["lifecycle_state"]
                    .as_str()
                    .is_some_and(|state| {
                        ["completed", "failed", "superseded", "dead", "interrupted"]
                            .contains(&state)
                    })
            },
        )
        .await;
        (doc, rows["AgentRequest"][0].to_string())
    }

    async fn sequences(&self, session: &str) -> Vec<i64> {
        self.home
            .home
            .user_access
            .execute(&format!(
                r#"{{ AgentMessage(filter: {{session_id: {{_eq: "{session}"}}}}, order: [{{sequence: ASC}}]) {{ sequence }} }}"#
            ))
            .await
            .unwrap()["data"]["AgentMessage"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|row| row["sequence"].as_i64())
            .collect()
    }

    fn sent(&self, marker: &str) -> usize {
        self.backend
            .observed_completion_bodies()
            .iter()
            .filter(|body| body.to_string().contains(marker))
            .count()
    }

    async fn grant_readers(&self, collection: &str, doc: &str) {
        for did in [
            self.home.home.user.did(),
            self.home.binding.agent_did.as_str(),
        ] {
            actor_in_txn(
                &self.access,
                collection,
                doc,
                "reader",
                &did.parse().unwrap(),
                false,
            )
            .await
            .unwrap();
        }
    }

    async fn own_session(&self) -> String {
        let id = format!("own-{}", uuid::Uuid::new_v4());
        let mut input = self.filled("AgentSession", &id, "", "");
        let (agent_did, agent_doc) = &self.session_agent;
        input["agent_did"] = json!(agent_did);
        input["_agentID"] = json!(agent_doc);
        self.create("AgentSession", input).await.unwrap()
    }

    fn filled(
        &self,
        collection: &str,
        session: &str,
        session_doc: &str,
        request_doc: &str,
    ) -> Value {
        let sdl = sdl_of(collection).unwrap();
        let mut out = Map::new();
        let start = [' ', '\n']
            .iter()
            .find_map(|end| sdl.find(&format!("type {collection}{end}")))
            .unwrap();
        let body = &sdl[start..];
        for line in body
            .lines()
            .skip(1)
            .take_while(|line| !line.starts_with('}'))
        {
            let Some((name, rest)) = line.trim().split_once(':') else {
                continue;
            };
            let kind = rest.split_whitespace().next().unwrap_or_default();
            let value = match (name, kind) {
                ("node_did", _) => json!(self.home.home.node_did()),
                ("agent_did", _) => json!(self.home.binding.agent_did),
                ("session_id", _) => json!(session),
                ("session_doc_id", _) => json!(session_doc),
                ("agent_doc_id", _) => json!(self.agent_doc),
                ("node_doc_id", _) => json!(self.node_doc),
                ("request_doc_id", _) => json!(request_doc),
                ("tenant_id", _) => json!(""),
                ("requester_did", _) => json!(self.home.home.user.did()),
                ("creator_did", _) => json!(self.did),
                ("lifecycle_state", _) => json!("completed"),
                ("status", _) => json!("paused"),
                ("enabled", _) => json!(false),
                ("filed_under", _) => {
                    out.insert("_filed_underID".into(), json!(session_doc));
                    continue;
                }
                (_, "String") => json!(format!("row-{}", uuid::Uuid::new_v4())),
                (_, "Int") => json!(7777),
                (_, "Boolean") => json!(false),
                (_, "DateTime") => json!("2026-01-01T00:00:00Z"),
                _ => continue,
            };
            out.insert(name.into(), value);
        }
        Value::Object(out)
    }
}

fn filed_collections() -> Vec<&'static str> {
    let filed = gents_protocol::schemas::IDENTITY_POLICY_BINDINGS
        .iter()
        .map(|(collection, _)| *collection)
        .filter(|collection| {
            sdl_of(collection).is_some_and(|sdl| sdl.contains("filed_under: AgentSession"))
        })
        .collect::<Vec<_>>();
    assert!(filed.contains(&"AgentMessage"));
    filed
}

struct FiledScope {
    scope: Scope,
    runtime: BootedRuntime,
    request: String,
    other: String,
    own: String,
}

impl FiledScope {
    async fn start(actor: Actor) -> Self {
        let scope = Scope::start(actor).await;
        let runtime = BootedRuntime::boot(&scope.home, DocumentRuntimeOptions::default()).await;
        let (request, _) = scope.turn("other", "r-other", "first").await;
        let other = scope.session_doc("other").await;
        let own = scope.own_session().await;
        if actor == Actor::Replier {
            let did: identity::Did = scope.did.parse().unwrap();
            actor_in_txn(
                &scope.home.home.user_access,
                "Agent",
                &scope.agent_doc,
                "session_writer",
                &did,
                true,
            )
            .await
            .unwrap();
            actor_in_txn(
                &scope.home.home.user_access,
                "AgentSession",
                &other,
                "replier",
                &did,
                false,
            )
            .await
            .unwrap();
        }
        Self {
            other,
            own,
            scope,
            runtime,
            request,
        }
    }
}

#[nuclei::test]
async fn session_rows_are_filed_as_the_lean_model_accepts_them() {
    let other_agent = FiledScope::start(Actor::OtherAgent).await;
    let session_writer = FiledScope::start(Actor::SessionWriter).await;
    let replier = FiledScope::start(Actor::Replier).await;
    for case in
        gents_lean_vocab::families::session_filing_accepts::cases::<Filing, Resource, Actor>()
    {
        let home = match case.input.writer {
            Actor::OtherAgent => &other_agent,
            Actor::SessionWriter => &session_writer,
            Actor::Replier => &replier,
        };
        let session = match case.input.filing {
            Filing::Nowhere | Filing::OwnSession => &home.own,
            Filing::AnothersSession => &home.other,
        };
        let target_resource = case.input.resource.policy_name();
        let collections: Vec<&'static str> = gents_protocol::schemas::IDENTITY_POLICY_BINDINGS
            .iter()
            .filter_map(|(collection, resource)| {
                (*resource == target_resource
                    && sdl_of(collection)
                        .is_some_and(|sdl| sdl.contains("filed_under: AgentSession")))
                .then_some(*collection)
            })
            .collect();
        assert!(
            !collections.is_empty(),
            "resource {target_resource} must bind at least one session-filed collection"
        );
        let mut accepted = rapidhash::RapidHashSet::default();
        for collection in collections {
            let mut input = home
                .scope
                .filled(collection, "other", session, &home.request);
            if case.input.filing == Filing::Nowhere {
                input.as_object_mut().unwrap().remove("_filed_underID");
            }
            let filed = home.scope.create(collection, input).await;
            assert!(
                filed
                    .as_ref()
                    .err()
                    .is_none_or(|error| error.starts_with("denied=true")),
                "{:?} {:?} {:?} {collection}: {filed:?}",
                case.input.writer,
                case.input.filing,
                case.input.resource
            );
            accepted.insert(filed.is_ok());
            assert_eq!(
                accepted.len(),
                1,
                "{:?} {:?} {collection}",
                case.input.filing,
                case.input.resource
            );
        }
        case.check(accepted.contains(&true));
    }
    other_agent.runtime.shutdown().await.unwrap();
    session_writer.runtime.shutdown().await.unwrap();
    replier.runtime.shutdown().await.unwrap();
}

async fn a_row_under_ones_own_session_is_not_relinked(actor: Actor) {
    let scope = Scope::start(actor).await;
    let runtime = BootedRuntime::boot(&scope.home, DocumentRuntimeOptions::default()).await;
    let (request, _) = scope.turn("other", "r-other", "first").await;
    let other = scope.session_doc("other").await;
    let own = scope.own_session().await;
    for collection in filed_collections() {
        let input = scope.filled(collection, "other", &own, &request);
        let doc = scope.create(collection, input).await.unwrap();
        let relation = gated_relation_of(collection);
        let error = scope
            .link(collection, &doc, relation, "sessions", &other)
            .await
            .expect_err(&format!(
                "{collection} must not relink {relation} to another session"
            ));
        assert!(
            error.is_permission_denied() || error.is_create_refused(),
            "{collection} ({relation}) failed for non-authorization reason: {error:#}"
        );
    }
    runtime.shutdown().await.unwrap();
}

async fn a_row_naming_another_session_has_no_effect_there(actor: Actor) {
    let scope = Scope::start(actor).await;
    let runtime = BootedRuntime::boot(&scope.home, DocumentRuntimeOptions::default()).await;
    let user = scope.home.home.user.did().to_owned();
    let node = scope.home.home.node_did().to_owned();
    let (request, _) = scope.turn("other", "r-other-1", "COVERED-PROMPT").await;
    let own = scope.own_session().await;
    let filed = |mut row: Value| {
        row["_filed_underID"] = json!(own);
        row
    };
    let sequences = scope.sequences("other").await;
    let last = *sequences.last().unwrap();
    let observation = HistoryObservation {
        request_id: &request,
        session_id: "other",
        node_did: &node,
        requester_did: Some(&user),
        text: "FOREIGN-MESSAGE",
        message_key_suffix: "foreign",
        sequence: (last + 1).try_into().unwrap(),
        tool_call: None,
    };
    let segment = scope
        .create(
            "AgentOutputSegment",
            filed(HistoryObservationRows::segment(observation)),
        )
        .await
        .unwrap();
    let message = scope
        .create(
            "AgentMessage",
            filed(HistoryObservationRows::header(observation, &segment)),
        )
        .await
        .unwrap();
    let compaction = scope
        .create(
            "CompactionEntry",
            filed(json!({
                "compaction_key": gents_session::session::compaction_key(&node, "other", Some(&user), 1),
                "session_id": "other", "node_did": node, "requester_did": user,
                "request_id": "r-other-1", "request_doc_id": request, "sequence": 1,
                "summary": "FOREIGN-SUMMARY", "files_read": "[]", "files_modified": "[]",
                "messages_compacted": last, "compacted_through_sequence": last,
                "original_tokens": 10, "compacted_tokens": 1, "created_at": "2026-01-01T00:00:00Z"
            })),
        )
        .await
        .unwrap();
    let chunk = scope
        .create(
            "SessionSearchChunk",
            filed(json!({
                "chunk_key": "foreign", "session_id": "other", "session_doc_id": own,
                "node_did": node, "agent_did": scope.home.binding.agent_did,
                "requester_did": user, "creator_did": scope.did, "parent_linked": true,
                "chunk_index": 70, "turn_start": 1, "turn_end": 2, "text": "zorpforeign chunk",
                "content_hash": "foreign", "created_at": "2026-01-01T00:00:00Z"
            })),
        )
        .await
        .unwrap();
    for (collection, doc) in [
        ("AgentOutputSegment", &segment),
        ("AgentMessage", &message),
        ("CompactionEntry", &compaction),
        ("SessionSearchChunk", &chunk),
    ] {
        scope.grant_readers(collection, doc).await;
    }

    let (_, state) = scope.turn("other", "r-other-2", "second").await;
    assert!(state.contains("\"completed\""), "{state}");
    assert_eq!(scope.sent("FOREIGN-MESSAGE"), 0);
    assert_eq!(scope.sent("FOREIGN-SUMMARY"), 0);
    let transcript = gents_session::session::load_history_with_access(
        &scope.home.home.user_access,
        "other",
        &node,
        Some(&user),
    )
    .await
    .unwrap();
    let transcript = format!("{transcript:?}");
    assert!(transcript.contains("COVERED-PROMPT") && transcript.contains("second"));
    assert!(!transcript.contains("FOREIGN-MESSAGE"));
    for did in [user.as_str(), scope.home.binding.agent_did.as_str()] {
        let found = gents_tools::native::build_session_history_tool(
            scope.home.home.node.clone(),
            &node,
            did.parse().unwrap(),
        )
        .call(
            json!({"argv": ["search", "zorpforeign"], "options": {"limit": 5}}).to_string(),
            &gents_loop::tool::ToolCallEnvelope::new(None),
        )
        .await
        .unwrap();
        assert!(!found.contains("zorpforeign chunk"), "{found}");
    }
    runtime.shutdown().await.unwrap();
}

#[nuclei::test]
async fn an_agents_row_is_not_relinked_to_another_session() {
    a_row_under_ones_own_session_is_not_relinked(Actor::OtherAgent).await;
}

#[nuclei::test]
async fn a_participants_row_is_not_relinked_to_another_session() {
    a_row_under_ones_own_session_is_not_relinked(Actor::SessionWriter).await;
}

#[nuclei::test]
async fn an_agents_row_naming_another_session_has_no_effect() {
    a_row_naming_another_session_has_no_effect_there(Actor::OtherAgent).await;
}

#[nuclei::test]
async fn a_participants_row_naming_another_session_has_no_effect() {
    a_row_naming_another_session_has_no_effect_there(Actor::SessionWriter).await;
}
