use gents::runtime::agent::session_commands::run_session_command_reconciler;
use gents_lean_vocab::families::fold_queue_contracts_input_edit_endpoint as endpoint;
use gents_protocol::request_admission::{
    AgentRequestAdmissionRecord, AgentRequestCreate, RequestPurpose, RequestScope,
};
use gents_protocol::request_input::{QueueDelivery, QueuePolicy, QueueSource, RequestQueue};
use gents_protocol::session_input_edit::{
    SessionInputEdit, SessionInputEditOutcome, SessionInputEditReceipt, SESSION_INPUT_EDIT_VERSION,
};
use gents_session::request::lifecycle::{
    prepare_pending_user_edit, PendingMessageEdit, PendingQueueEdit,
};
use gents_store::config_client::ConfigAccess;
use gents_store::graphql::escape_graphql_string;
use gents_store::identity::NodeIdentity as _;
use nuclei::sync::CancellationToken;
use rapidhash::RapidHashMap;

use crate::support::{self};
use gents_store::test_support::snapshot_reader::SnapshotReader;
use gents_store::test_support::TestStore;
use gents_store::test_support::STALL_CEILING;

struct Stop(CancellationToken);
impl Drop for Stop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

async fn rows_as(
    access: &ConfigAccess,
    collection: &str,
    filter: &str,
    fields: &str,
) -> Vec<serde_json::Value> {
    access
        .execute(&format!(
            "{{ {collection}(filter: {filter}) {{ {fields} }} }}"
        ))
        .await
        .unwrap()["data"][collection]
        .as_array()
        .unwrap()
        .clone()
}

async fn wait_row_as(
    access: &ConfigAccess,
    collection: &str,
    field: &str,
    value: &str,
    fields: &str,
    required: &str,
) -> serde_json::Value {
    let mut changes = access.subscribe_changes(collection).await;
    loop {
        let found = rows_as(
            access,
            collection,
            &format!(
                "{{ {field}: {{ _eq: \"{}\" }} }}",
                escape_graphql_string(value)
            ),
            fields,
        )
        .await;
        if let Some(row) = found
            .into_iter()
            .find(|row| required.is_empty() || !row[required].is_null())
        {
            return row;
        }
        nuclei::time::timeout(STALL_CEILING, changes.recv())
            .await
            .unwrap_or_else(|_| {
                panic!("{collection}.{field}={value} did not appear with {required}; {collection} stalled for {STALL_CEILING:?}")
            });
    }
}

async fn signed_edit_targets(
    db: &TestStore,
    signer: &dyn gents_store::identity::NodeIdentity,
    node_did: &str,
    session_id: &str,
    replacements: &[AgentRequestCreate],
) -> (String, String, String, Vec<serde_json::Value>) {
    let access =
        ConfigAccess::local_as(db.node.clone(), ::identity::Did::new(signer.did()).unwrap());
    let (session_doc_id, agent_did, agent_doc_id) = access
        .transact_readonly("test.input_edit.targets", |txn| {
            Box::pin(async move {
                let session =
                    gents_store::config_client::agent_session::load_agent_session_owner_in_txn(
                        txn, node_did, session_id,
                    )
                    .await?
                    .expect("session exists");
                let (agent_doc, _) = gents_documents::read_desired_state_record_in_txn(
                    txn,
                    gents_store::collection::Collection::Agent,
                    node_did,
                    &session.session.agent_did,
                )
                .await?
                .expect("selected Agent exists");
                Ok::<_, anyhow::Error>((session.doc_id, session.session.agent_did, agent_doc))
            })
        })
        .await
        .unwrap();
    let mut evidence = Vec::with_capacity(replacements.len());
    for replacement in replacements {
        evidence.push(
            gents_store::config_client::prepare_request_evidence(
                signer,
                gents_store::config_client::client_request_input(replacement).unwrap(),
                gents_protocol::schemas::HomePolicyIds::node_store(),
            )
            .await
            .unwrap(),
        );
    }
    (session_doc_id, agent_did, agent_doc_id, evidence)
}

type Case = endpoint::InputEditCaseWire<
    String,
    String,
    String,
    SessionInputEditOutcome,
    String,
    String,
    String,
>;
type ModelEntry = endpoint::EntryWire<String, String, String, String>;
type ModelCommand = endpoint::CommandWire<String, String, String, String>;
type ModelAuthority = endpoint::Authority<String>;
type ModelReceipt = endpoint::Receipt<SessionInputEditOutcome>;
type Image = endpoint::EndpointImageWire<SessionInputEditOutcome>;
type Observation = endpoint::EndpointObservation<SessionInputEditOutcome>;

fn observed<O>(observation: Observation) -> O
where
    O: serde::de::DeserializeOwned,
{
    gents_lean_vocab::family::recode(&Some(observation))
}

fn case_of<T>(input: &T) -> Case
where
    T: serde::Serialize,
{
    gents_lean_vocab::family::recode(input)
}

/// One modeled signed edit: the queue it was authored against, the command,
/// the author's authority and the model clock the command's validity is read at.
struct Intent<'a> {
    pending: &'a [ModelEntry],
    command: &'a ModelCommand,
    authority: &'a ModelAuthority,
    now: u64,
}

fn own_intent(case: &Case) -> Intent<'_> {
    Intent {
        pending: &case.initial.queue.pending,
        command: &case.command,
        authority: &case.authority,
        now: case.now,
    }
}

fn history_intent(case: &Case) -> Intent<'_> {
    let [step] = case.history.as_slice() else {
        panic!("{}: one recorded history step", case.name);
    };
    assert_eq!(step.kind, "apply", "{}", case.name);
    Intent {
        pending: &case.initial.queue.pending,
        command: step.command.as_ref().unwrap(),
        authority: step.authority.as_ref().unwrap(),
        now: step.now.unwrap(),
    }
}

/// One queued session seeded by the enrolled User through the signed client
/// endpoint, with the Lean model's request IDs bound to native identities.
#[derive(Clone)]
struct SeededSession {
    session_id: String,
    request_ids: RapidHashMap<u64, String>,
    doc_ids: RapidHashMap<u64, String>,
}

impl SeededSession {
    fn model_id(&self, native: &str) -> u64 {
        self.request_ids
            .iter()
            .find(|(_, bound)| bound.as_str() == native)
            .map(|(model, _)| *model)
            .unwrap_or_else(|| panic!("request {native} has no modeled identity"))
    }
}

/// The P2P edit route is gone: every edit is published by its author through
/// the signed client endpoint, and concurrency is two authors racing there.
struct EndpointEdits {
    db: TestStore,
    user: gents_store::identity::KeyIdentity,
    client: ConfigAccess,
    agent_did: String,
    agent_doc: String,
}

impl EndpointEdits {
    async fn start(name: &str) -> Self {
        let db = support::trial_store(name).await;
        let support::ManagedAgentFixture {
            user,
            access: client,
            agent,
            ..
        } = support::managed_agent_fixture(&db).await;
        let did = db.node_identity.did().to_owned();
        let agent_did = agent.did().to_owned();
        let agent_doc = client
            .transact_readonly("test.input_edit.agent", |txn| {
                let did = &did;
                let agent_did = &agent_did;
                Box::pin(async move {
                    Ok::<_, anyhow::Error>(
                        gents_documents::read_desired_state_record_in_txn(
                            txn,
                            gents_store::collection::Collection::Agent,
                            did,
                            agent_did,
                        )
                        .await?
                        .expect("fixture Agent")
                        .0,
                    )
                })
            })
            .await
            .unwrap();
        Self {
            db,
            user,
            client,
            agent_did,
            agent_doc,
        }
    }

    fn node_did(&self) -> &str {
        self.db.node_identity.did()
    }

    async fn reconciler(&self) -> (Stop, nuclei::Task<()>) {
        let cancel = CancellationToken::new();
        let snapshot = support::fixtures::session_command_agent_snapshot(&self.db).await;
        let task = nuclei::spawn(run_session_command_reconciler(
            self.db.node.clone(),
            self.db.node_identity.clone(),
            snapshot,
            cancel.clone(),
        ));
        let task = nuclei::spawn(async move { task.await.unwrap() });
        (Stop(cancel), task)
    }

    /// Seed the model's pending entries, in order, as the User's own signed
    /// requests. The model's active request is runtime state the endpoint does
    /// not author; the queue owner's unit conformance binds it.
    async fn seed(&self, session_id: &str, pending: &[ModelEntry]) -> SeededSession {
        let mut seeded = SeededSession {
            session_id: session_id.into(),
            request_ids: RapidHashMap::default(),
            doc_ids: RapidHashMap::default(),
        };
        let mut session_doc = None;
        for (arrival, entry) in pending.iter().enumerate() {
            let id = entry.request_id;
            assert_eq!(
                entry.requester_id,
                Some(1),
                "requester 1 is the enrolled User"
            );
            assert!(entry.fresh);
            let request_id = format!("{session_id}-{id}");
            let mut create = AgentRequestCreate::base(
                RequestPurpose::Normal,
                request_id.clone(),
                RequestScope::new(
                    self.node_did(),
                    self.user.did(),
                    &self.agent_did,
                    session_id,
                ),
                format!("message {id}"),
                &entry.execution_origin,
                (chrono::Utc::now() - chrono::Duration::minutes(1)
                    + chrono::Duration::seconds(arrival as i64))
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                AgentRequestAdmissionRecord::client(self.user.did()),
            );
            create.input.queue = Some(RequestQueue {
                source: serde_json::from_value(serde_json::json!(entry.source)).unwrap(),
                policy: serde_json::from_value(serde_json::json!(entry.policy)).unwrap(),
                delivery: serde_json::from_value(serde_json::json!(entry.delivery)).unwrap(),
                position: None,
                key: None,
                queued_after_request_id: entry
                    .queued_after
                    .map(|after| format!("{session_id}-{after}")),
                interrupted_request_id: None,
                background_completion_wake_version: None,
            });
            if session_doc.is_none() {
                session_doc = Some(
                    gents_session::request::lifecycle::reserve_goal_session(&self.client, &create)
                        .await
                        .unwrap(),
                );
            }
            create.session_doc_id = session_doc.clone();
            create.agent_doc_id = Some(self.agent_doc.clone());
            gents_session::request::admission::sign_agent_request_create(&self.user, &mut create)
                .await
                .unwrap();
            gents_session::request::lifecycle::submit_client_request(&self.client, &create)
                .await
                .unwrap();
            let row = wait_row_as(
                &self.client,
                "AgentRequest",
                "request_id",
                &request_id,
                "_docID",
                "",
            )
            .await;
            seeded.request_ids.insert(id, request_id);
            seeded
                .doc_ids
                .insert(id, row["_docID"].as_str().unwrap().to_owned());
        }
        seeded
    }

    /// Build the intent's signed command for `seeded`, tampering only where the
    /// model's authority says the evidence is invalid.
    async fn command(
        &self,
        intent: &Intent<'_>,
        seeded: &mut SeededSession,
        command_id: &str,
    ) -> SessionInputEdit {
        let model = intent.command;
        let authority = intent.authority;
        let pending = intent
            .pending
            .iter()
            .map(|entry| entry.request_id)
            .collect::<Vec<_>>();
        let selected = pending
            .iter()
            .skip(usize::try_from(model.offset).unwrap())
            .take(usize::try_from(model.count).unwrap())
            .collect::<Vec<_>>();
        let mut edit = PendingQueueEdit {
            expected_request_doc_ids: pending
                .iter()
                .map(|id| seeded.doc_ids[id].clone())
                .collect(),
            selected_request_doc_ids: selected
                .iter()
                .map(|id| seeded.doc_ids[id].clone())
                .collect(),
            messages: model
                .replacements
                .iter()
                .zip(&selected)
                .map(|(replacement, id)| PendingMessageEdit {
                    authored_input: None,
                    request_doc_id: seeded.doc_ids[id].clone(),
                    content: format!("message {} intent {}", replacement.request_id, model.digest),
                })
                .collect(),
        };
        let mut native = prepare_pending_user_edit(
            &self.client,
            &self.user,
            AgentRequestAdmissionRecord::client(self.user.did()),
            self.node_did(),
            &seeded.session_id,
            self.user.did(),
            &edit,
        )
        .await
        .unwrap();
        edit.expected_request_doc_ids = model
            .expected
            .iter()
            .map(|id| seeded.doc_ids[id].clone())
            .collect();
        if !authority.replacements_valid {
            native[0].admission.signature[0] ^= 1;
        }
        for (replacement, create) in model.replacements.iter().zip(&native) {
            seeded
                .request_ids
                .insert(replacement.request_id, create.request_id.clone());
        }
        let now = intent.now;
        let instant = |value: u64| {
            let offset = chrono::Duration::seconds(i64::try_from(value).unwrap());
            if value <= now {
                chrono::Utc::now() - chrono::Duration::hours(1) + offset
            } else {
                chrono::Utc::now() + chrono::Duration::hours(1) + offset
            }
        };
        let (session_doc_id, agent_did, agent_doc_id, replacement_evidence) = signed_edit_targets(
            &self.db,
            &self.user,
            self.node_did(),
            &seeded.session_id,
            &native,
        )
        .await;
        let mut command = SessionInputEdit {
            expected_turn_doc_id: None,
            version: SESSION_INPUT_EDIT_VERSION,
            command_id: command_id.into(),
            requester_did: self.user.did().into(),
            requester_peer_id: None,
            node_did: self.node_did().into(),
            session_id: if authority.session_owned {
                seeded.session_id.clone()
            } else {
                format!("{}-foreign", seeded.session_id)
            },
            session_doc_id,
            agent_did,
            agent_doc_id,
            issued_at: instant(model.issued_at).to_rfc3339(),
            expires_at: instant(model.expires_at).to_rfc3339(),
            edit,
            replacements: native,
            replacement_evidence,
            replacement_credentials: Vec::new(),
            signature: Vec::new(),
        };
        command.signature = self.user.sign(&command.signing_payload()).await.unwrap();
        if !authority.signature_valid {
            command.signature[0] ^= 1;
        }
        command
    }

    async fn publish(&self, command: &SessionInputEdit) -> anyhow::Result<String> {
        gents_session::request::lifecycle::publish_edit_command(&self.client, command, &[]).await
    }

    async fn command_rows(&self, command_id: &str) -> Vec<serde_json::Value> {
        rows_as(
            &self.client,
            "AgentSessionInputEdit",
            &format!(
                "{{ command_id: {{ _eq: \"{}\" }} }}",
                escape_graphql_string(command_id)
            ),
            "_docID session_id intent_json receipt_json",
        )
        .await
    }

    /// The rows holding `command`'s ID in the session it names.
    async fn stored(&self, command: &SessionInputEdit) -> Vec<serde_json::Value> {
        let mut rows = self.command_rows(&command.command_id).await;
        rows.retain(|row| row["session_id"] == command.session_id.as_str());
        rows
    }

    async fn receipt(&self, command: &SessionInputEdit) -> (String, SessionInputEditReceipt) {
        let row = gents_store::test_support::read_when_changed(
            &self.client,
            "AgentSessionInputEdit",
            "receipt",
            async || {
                let rows = self.stored(command).await;
                match rows.iter().find(|row| !row["receipt_json"].is_null()) {
                    Some(row) => Ok(row.clone()),
                    None => Err(serde_json::Value::Array(rows)),
                }
            },
        )
        .await;
        let raw = row["receipt_json"].as_str().unwrap().to_owned();
        let receipt: SessionInputEditReceipt = serde_json::from_str(&raw).unwrap();
        receipt.validate_for(command).unwrap();
        assert!(self
            .db
            .node_identity
            .verify(
                self.node_did(),
                &receipt.signing_payload(),
                &receipt.signature
            )
            .await
            .unwrap());
        (raw, receipt)
    }

    async fn pending(&self, session_id: &str) -> Vec<String> {
        gents_session::request::lifecycle::pending_user_queue(
            &self.client,
            self.node_did(),
            session_id,
            self.user.did(),
        )
        .await
        .unwrap()
        .entries
        .into_iter()
        .map(|entry| entry.request_id)
        .collect()
    }

    async fn session_rows(&self, session_id: &str) -> Vec<serde_json::Value> {
        let mut rows = rows_as(
            &self.client,
            "AgentRequest",
            &format!(
                "{{ session_id: {{ _eq: \"{}\" }} }}",
                escape_graphql_string(session_id)
            ),
            "_docID request_id content lifecycle_state superseded_by_request_doc_id",
        )
        .await;
        rows.sort_by(|left, right| left["_docID"].as_str().cmp(&right["_docID"].as_str()));
        rows
    }

    /// Two barrier edits the restarted reconciler must decide prove it swept
    /// past every earlier command.
    async fn barrier(&self, suffix: &str, intent: &Intent<'_>) {
        for index in ["one", "two"] {
            let session = format!("barrier-{suffix}-{index}");
            let mut seeded = self.seed(&session, intent.pending).await;
            let command = self
                .command(intent, &mut seeded, &format!("barrier-{suffix}-{index}"))
                .await;
            self.publish(&command).await.unwrap();
            let (_, receipt) = self.receipt(&command).await;
            assert_eq!(receipt.outcome, SessionInputEditOutcome::Applied);
        }
    }

    /// The receipt that answers `command`, if its row holds one signed by the
    /// node for this exact intent, in the model's identities.
    async fn answered(
        &self,
        seeded: &SeededSession,
        model: &ModelCommand,
        command: &SessionInputEdit,
    ) -> Option<ModelReceipt> {
        let rows = self.stored(command).await;
        assert!(rows.len() <= 1, "one physical command per ID in a session");
        let raw = rows.first()?["receipt_json"].as_str()?.to_owned();
        let receipt: SessionInputEditReceipt = serde_json::from_str(&raw).unwrap();
        receipt.validate_for(command).ok()?;
        assert!(self
            .db
            .node_identity
            .verify(
                self.node_did(),
                &receipt.signing_payload(),
                &receipt.signature
            )
            .await
            .unwrap());
        Some(endpoint::Receipt {
            command_id: model.id,
            digest: model.digest,
            outcome: receipt.outcome,
            request_ids: receipt
                .request_ids
                .iter()
                .map(|id| seeded.model_id(id))
                .collect(),
        })
    }

    async fn queue(&self, seeded: &SeededSession) -> (Vec<u64>, Vec<u64>) {
        let pending = self
            .pending(&seeded.session_id)
            .await
            .iter()
            .map(|id| seeded.model_id(id))
            .collect();
        let mut terminal = Vec::new();
        for row in self.session_rows(&seeded.session_id).await {
            let state: gents_protocol::request_lifecycle::RequestLifecycleState =
                serde_json::from_value(row["lifecycle_state"].clone()).unwrap();
            if state.is_terminal() {
                assert_eq!(row["lifecycle_state"], "superseded", "replaced input");
                terminal.push(seeded.model_id(row["request_id"].as_str().unwrap()));
            }
        }
        terminal.sort_unstable();
        (pending, terminal)
    }

    /// The session's queue and the receipts answering `commands`.
    async fn image(
        &self,
        seeded: &SeededSession,
        commands: &[(&ModelCommand, &SessionInputEdit)],
    ) -> Image {
        let (pending, terminal) = self.queue(seeded).await;
        let mut receipts = Vec::new();
        for (model, command) in commands {
            if let Some(receipt) = self.answered(seeded, model, command).await {
                receipts.push(receipt);
            }
        }
        Image {
            pending,
            terminal,
            receipts,
        }
    }
}

/// Every endpoint-authored, fresh-identity case the model decides, published
/// concurrently by the User while the reconciler runs.
#[nuclei::test(threads = 4)]
async fn generated_client_edits_publish_concurrently_with_signed_effect_and_receipt() {
    let edits = EndpointEdits::start("input-edit-endpoint").await;
    let cases = gents_lean_vocab::families::fold_queue_contracts_input_edit_endpoint::cases::<
        String,
        String,
        String,
        SessionInputEditOutcome,
        String,
        String,
        String,
    >();
    let mut prepared = Vec::new();
    for case in &cases {
        let input = &case.input;
        let mut seeded = edits
            .seed(
                &format!("client-{}", input.name),
                &input.initial.queue.pending,
            )
            .await;
        let command = edits
            .command(
                &own_intent(input),
                &mut seeded,
                &format!("edit-{}", input.name),
            )
            .await;
        let before = edits.image(&seeded, &[(&input.command, &command)]).await;
        prepared.push((seeded, command, before));
    }
    let (_stop, worker) = edits.reconciler().await;
    let published = futures::future::join_all(
        prepared
            .iter()
            .map(|(_, command, _)| edits.publish(command)),
    )
    .await;
    for ((case, (seeded, command, before)), published) in cases.iter().zip(prepared).zip(published)
    {
        let input = &case.input;
        published.unwrap_or_else(|error| panic!("{}: endpoint publication: {error:#}", input.name));
        edits.receipt(&command).await;
        let after = edits.image(&seeded, &[(&input.command, &command)]).await;
        let receipt = edits.answered(&seeded, &input.command, &command).await;
        case.check(observed(Observation {
            before,
            after,
            receipt,
        }));
    }
    for case in gents_lean_vocab::families::fold_queue_contracts_input_edit_endpoint_refused::cases::<
        String,
        String,
        String,
        SessionInputEditOutcome,
        String,
        String,
        String,
    >() {
        let input = case_of(&case.input);
        let mut seeded = edits
            .seed(
                &format!("client-{}", input.name),
                &input.initial.queue.pending,
            )
            .await;
        let command = edits
            .command(
                &own_intent(&input),
                &mut seeded,
                &format!("edit-{}", input.name),
            )
            .await;
        assert!(
            edits.publish(&command).await.is_err(),
            "{}: the command shape owner refuses a foreign session",
            input.name
        );
        assert!(edits.command_rows(&command.command_id).await.is_empty());
        let (pending, terminal) = edits.queue(&seeded).await;
        case.check(Some(
            gents_lean_vocab::families::fold_queue_contracts_input_edit_endpoint_refused::EndpointRefusedObservation {
                after: gents_lean_vocab::families::fold_queue_contracts_input_edit_endpoint_refused::EndpointQueueWire {
                    pending,
                    terminal,
                },
            },
        ));
    }
    drop(_stop);
    worker.await;
}

/// The same signed intent raced twice through the endpoint is one physical
/// command: the unique command identity admits exactly one create, the edit
/// applies once, and a restarted reconciler replays its receipt unchanged.
#[nuclei::test(threads = 4)]
async fn same_signed_edit_published_concurrently_applies_and_replays_once() {
    let edits = EndpointEdits::start("same-edit-endpoint").await;
    for case in gents_lean_vocab::families::fold_queue_contracts_input_edit_concurrent_replay::cases::<
        String,
        String,
        String,
        SessionInputEditOutcome,
        String,
        String,
        String,
    >() {
        let input = case_of(&case.input);
        let intent = history_intent(&input);
        let mut seeded = edits.seed("same-intent", intent.pending).await;
        let command = edits
            .command(&intent, &mut seeded, "same-intent-command")
            .await;
        let (left, right) = nuclei::join!(edits.publish(&command), edits.publish(&command));
        assert_eq!(
            usize::from(left.is_ok()) + usize::from(right.is_ok()),
            1,
            "exactly one racing publication is admitted: {left:?} / {right:?}"
        );
        assert_eq!(edits.command_rows(&command.command_id).await.len(), 1);
        let (stop, worker) = edits.reconciler().await;
        let (raw, _) = edits.receipt(&command).await;
        drop(stop);
        worker.await;
        let before = edits.image(&seeded, &[(&input.command, &command)]).await;
        let rows_before = edits.session_rows(&seeded.session_id).await;
        assert_eq!(
            rows_before
                .iter()
                .filter(|row| row["request_id"] == command.replacements[0].request_id)
                .count(),
            1,
            "the replacement exists once"
        );

        let (stop, worker) = edits.reconciler().await;
        edits.barrier("same-intent", &intent).await;
        drop(stop);
        worker.await;
        let rows = edits.command_rows(&command.command_id).await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["receipt_json"], raw, "replayed receipt is final");
        assert_eq!(edits.session_rows(&seeded.session_id).await, rows_before);
        let after = edits.image(&seeded, &[(&input.command, &command)]).await;
        let receipt = edits.answered(&seeded, &input.command, &command).await;
        case.check(observed(Observation {
            before,
            after,
            receipt,
        }));
    }
}

/// Two different intents racing for one command ID in one session: the
/// endpoint's unique identity ensures only one physical document exists, so
/// that one is decided as a lone fresh command and the loser has no effect.
#[nuclei::test(threads = 4)]
async fn different_edit_intents_racing_for_one_command_id_admit_one() {
    let edits = EndpointEdits::start("racing-edit-endpoint").await;
    for case in gents_lean_vocab::families::fold_queue_contracts_input_edit_racing_intents::cases::<
        String,
        String,
        String,
        SessionInputEditOutcome,
        String,
        String,
        String,
    >() {
        let input = case_of(&case.input);
        let intent = own_intent(&input);
        let mut left_session = edits.seed("racing", intent.pending).await;
        let mut right_session = left_session.clone();
        let left = edits
            .command(&intent, &mut left_session, "racing-command")
            .await;
        let right = edits
            .command(&intent, &mut right_session, "racing-command")
            .await;
        assert_ne!(
            serde_json::to_value(&left).unwrap(),
            serde_json::to_value(&right).unwrap()
        );
        let before = edits.image(&left_session, &[(&input.command, &left)]).await;
        let (left_published, right_published) =
            nuclei::join!(edits.publish(&left), edits.publish(&right));
        assert_eq!(
            usize::from(left_published.is_ok()) + usize::from(right_published.is_ok()),
            1,
            "exactly one racing intent is admitted: {left_published:?} / {right_published:?}"
        );
        let rows = edits.command_rows("racing-command").await;
        assert_eq!(rows.len(), 1, "one physical command document");
        let (winner, winner_session, loser) = if left_published.is_ok() {
            (&left, &left_session, &right)
        } else {
            (&right, &right_session, &left)
        };
        let (stop, worker) = edits.reconciler().await;
        edits.receipt(winner).await;
        edits.barrier("racing", &intent).await;
        drop(stop);
        worker.await;
        assert!(
            edits
                .session_rows(&winner_session.session_id)
                .await
                .iter()
                .all(|row| loser
                    .replacements
                    .iter()
                    .all(|replacement| row["request_id"] != replacement.request_id.as_str())),
            "the refused intent has no effect"
        );
        let after = edits
            .image(winner_session, &[(&input.command, winner)])
            .await;
        let receipt = edits.answered(winner_session, &input.command, winner).await;
        case.check(observed(Observation {
            before,
            after,
            receipt,
        }));
    }
}

/// A later intent reusing an applied command ID in its session: the endpoint
/// refuses the second physical document outright, no receipt answers it, and
/// the prior receipt and the queue stand.
#[nuclei::test(threads = 4)]
async fn late_command_id_twin_in_the_session_is_refused() {
    let edits = EndpointEdits::start("late-twin-endpoint").await;
    for case in gents_lean_vocab::families::fold_queue_contracts_input_edit_late_twin::cases::<
        String,
        String,
        String,
        SessionInputEditOutcome,
        String,
        String,
        String,
    >() {
        let input = case_of(&case.input);
        let prior_intent = history_intent(&input);
        let mut prior_session = edits.seed("late", prior_intent.pending).await;
        let mut late_session = prior_session.clone();
        let prior = edits
            .command(&prior_intent, &mut prior_session, "late-command")
            .await;
        let late = edits
            .command(&own_intent(&input), &mut late_session, "late-command")
            .await;
        edits.publish(&prior).await.unwrap();
        let (stop, worker) = edits.reconciler().await;
        let (raw, _) = edits.receipt(&prior).await;
        let before = edits
            .image(&prior_session, &[(prior_intent.command, &prior)])
            .await;
        let rows_before = edits.session_rows(&prior_session.session_id).await;
        assert!(
            edits.publish(&late).await.is_err(),
            "a second physical document under an applied command ID is refused"
        );
        edits.barrier("late-twin", &prior_intent).await;
        drop(stop);
        worker.await;
        let rows = edits.command_rows("late-command").await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["receipt_json"], raw, "prior receipt is final");
        assert_eq!(
            edits.session_rows(&prior_session.session_id).await,
            rows_before
        );
        let after = edits
            .image(&prior_session, &[(prior_intent.command, &prior)])
            .await;
        let receipt = edits.answered(&late_session, &input.command, &late).await;
        case.check(observed(Observation {
            before,
            after,
            receipt,
        }));
    }
}

/// A command ID applied in one session and used in another names two commands:
/// the second is admitted and decided on its own session's queue, and the
/// first keeps its receipt and its session's rows.
#[nuclei::test(threads = 4)]
async fn one_command_id_in_two_sessions_is_two_commands() {
    let edits = EndpointEdits::start("two-session-command-id").await;
    for case in gents_lean_vocab::families::fold_queue_contracts_input_edit_other_session::cases::<
        String,
        String,
        String,
        SessionInputEditOutcome,
        String,
        String,
        String,
    >() {
        let input = case_of(&case.input);
        let [first_step, turn] = input.history.as_slice() else {
            panic!("{}: one applied command, then another session", input.name);
        };
        assert_eq!(
            (first_step.kind.as_str(), turn.kind.as_str()),
            ("apply", "other_session")
        );
        let first_intent = Intent {
            pending: &input.initial.queue.pending,
            command: first_step.command.as_ref().unwrap(),
            authority: first_step.authority.as_ref().unwrap(),
            now: first_step.now.unwrap(),
        };
        assert_eq!(first_intent.command.id, input.command.id);
        let mut first_session = edits.seed("shared-id-first", first_intent.pending).await;
        let mut second_session = edits
            .seed("shared-id-second", &input.initial.queue.pending)
            .await;
        let first = edits
            .command(&first_intent, &mut first_session, "shared-command")
            .await;
        edits.publish(&first).await.unwrap();
        let (stop, worker) = edits.reconciler().await;
        let (first_raw, first_receipt) = edits.receipt(&first).await;
        assert_eq!(first_receipt.outcome, SessionInputEditOutcome::Applied);
        let first_rows = edits.session_rows(&first_session.session_id).await;

        let second = edits
            .command(&own_intent(&input), &mut second_session, "shared-command")
            .await;
        let before = edits
            .image(&second_session, &[(&input.command, &second)])
            .await;
        edits
            .publish(&second)
            .await
            .expect("another session's use of the ID is no collision");
        edits.receipt(&second).await;
        drop(stop);
        worker.await;

        assert_eq!(edits.command_rows("shared-command").await.len(), 2);
        let stored = edits.stored(&first).await;
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0]["receipt_json"], first_raw, "first receipt stands");
        assert_eq!(
            edits.session_rows(&first_session.session_id).await,
            first_rows,
            "the first session is unchanged"
        );
        let after = edits
            .image(&second_session, &[(&input.command, &second)])
            .await;
        let receipt = edits
            .answered(&second_session, &input.command, &second)
            .await;
        case.check(observed(Observation {
            before,
            after,
            receipt,
        }));
    }
}

/// Republishing the identical signed intent after its receipt: the endpoint
/// refuses the second document, and the recorded receipt answers it unchanged.
#[nuclei::test(threads = 4)]
async fn identical_edit_republished_after_receipt_is_refused() {
    let edits = EndpointEdits::start("identical-edit-endpoint").await;
    for case in
        gents_lean_vocab::families::fold_queue_contracts_input_edit_identical_republish::cases::<
            String,
            String,
            String,
            SessionInputEditOutcome,
            String,
            String,
            String,
        >()
    {
        let input = case_of(&case.input);
        let intent = history_intent(&input);
        let mut seeded = edits.seed("identical", intent.pending).await;
        let command = edits
            .command(&intent, &mut seeded, "identical-command")
            .await;
        edits.publish(&command).await.unwrap();
        let (stop, worker) = edits.reconciler().await;
        let (raw, _) = edits.receipt(&command).await;
        let before = edits.image(&seeded, &[(&input.command, &command)]).await;
        let rows_before = edits.session_rows(&seeded.session_id).await;
        assert!(
            edits.publish(&command).await.is_err(),
            "the identical intent is one command identity"
        );
        edits.barrier("identical", &intent).await;
        drop(stop);
        worker.await;
        let rows = edits.command_rows(&command.command_id).await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["receipt_json"], raw);
        assert_eq!(edits.session_rows(&seeded.session_id).await, rows_before);
        let after = edits.image(&seeded, &[(&input.command, &command)]).await;
        let receipt = edits.answered(&seeded, &input.command, &command).await;
        case.check(observed(Observation {
            before,
            after,
            receipt,
        }));
    }
}

#[nuclei::test]
async fn persisted_edit_survives_database_reopen_and_receipt_replay_is_idempotent() {
    use gents_store::identity::NodeIdentity as _;
    let mut db = support::trial_store("input-edit-reopen").await;
    let did = db.node_identity.did().to_owned();
    // The enrolled User created this Agent and edits its own queued input.
    let support::ManagedAgentFixture {
        user,
        access: mut client,
        agent,
        ..
    } = support::managed_agent_fixture(&db).await;
    let agent_doc = client
        .transact_readonly("test.input_edit.agent", |txn| {
            let did = &did;
            let agent_did = agent.did();
            Box::pin(async move {
                Ok::<_, anyhow::Error>(
                    gents_documents::read_desired_state_record_in_txn(
                        txn,
                        gents_store::collection::Collection::Agent,
                        did,
                        agent_did,
                    )
                    .await?
                    .expect("fixture Agent")
                    .0,
                )
            })
        })
        .await
        .unwrap();
    let session = "edit-reopen-session";
    let mut original = AgentRequestCreate::base(
        RequestPurpose::Normal,
        "reopen-original",
        RequestScope::new(&did, user.did(), agent.did(), session),
        "original durable message",
        "interactive",
        "2026-10-10T00:00:00Z",
        AgentRequestAdmissionRecord::client(user.did()),
    );
    original.input.queue = Some(RequestQueue {
        delivery: QueueDelivery::Steer,
        position: None,
        source: QueueSource::User,
        policy: QueuePolicy::Append,
        key: None,
        queued_after_request_id: None,
        interrupted_request_id: None,
        background_completion_wake_version: None,
    });
    original.session_doc_id = Some(
        gents_session::request::lifecycle::reserve_goal_session(&client, &original)
            .await
            .unwrap(),
    );
    original.agent_doc_id = Some(agent_doc);
    gents_session::request::admission::sign_agent_request_create(&user, &mut original)
        .await
        .unwrap();
    gents_session::request::lifecycle::submit_client_request(&client, &original)
        .await
        .unwrap();
    let created = client
        .execute(r#"{ AgentRequest(filter: {request_id: {_eq: "reopen-original"}}) {_docID} }"#)
        .await
        .unwrap();
    let original_doc = created["data"]["AgentRequest"][0]["_docID"]
        .as_str()
        .unwrap()
        .to_owned();
    let edit = PendingQueueEdit {
        expected_request_doc_ids: vec![original_doc.clone()],
        selected_request_doc_ids: vec![original_doc.clone()],
        messages: vec![PendingMessageEdit {
            authored_input: None,
            request_doc_id: original_doc.clone(),
            content: "replacement durable message".into(),
        }],
    };
    let replacements = prepare_pending_user_edit(
        &client,
        &user,
        AgentRequestAdmissionRecord::client(user.did()),
        &did,
        session,
        user.did(),
        &edit,
    )
    .await
    .unwrap();
    let (session_doc_id, agent_did, agent_doc_id, replacement_evidence) =
        signed_edit_targets(&db, &user, &did, session, &replacements).await;
    let now = chrono::Utc::now();
    let mut command = SessionInputEdit {
        expected_turn_doc_id: None,
        version: SESSION_INPUT_EDIT_VERSION,
        command_id: "edit-before-reopen".into(),
        requester_did: user.did().into(),
        requester_peer_id: None,
        node_did: did.clone(),
        session_id: session.into(),
        session_doc_id,
        agent_did,
        agent_doc_id,
        issued_at: (now - chrono::Duration::seconds(1)).to_rfc3339(),
        expires_at: (now + chrono::Duration::minutes(5)).to_rfc3339(),
        edit,
        replacements,
        replacement_evidence,
        replacement_credentials: Vec::new(),
        signature: vec![],
    };
    command.signature = user.sign(&command.signing_payload()).await.unwrap();
    gents_session::request::lifecycle::publish_edit_command(&client, &command, &[])
        .await
        .unwrap();
    db.simulate_process_crash().await.unwrap();
    assert_eq!(db.node_identity.did(), did);
    client = db.client_access(&user);
    let cancel = CancellationToken::new();
    let _stop = Stop(cancel.clone());
    let task = nuclei::spawn(run_session_command_reconciler(
        db.node.clone(),
        db.node_identity.clone(),
        support::fixtures::session_command_agent_snapshot(&db).await,
        cancel.clone(),
    ));
    let row = wait_row_as(
        &client,
        "AgentSessionInputEdit",
        "command_id",
        &command.command_id,
        "receipt_json",
        "receipt_json",
    )
    .await;
    let receipt_json = row["receipt_json"].as_str().unwrap().to_owned();
    let receipt: SessionInputEditReceipt = serde_json::from_str(&receipt_json).unwrap();
    receipt.validate_for(&command).unwrap();
    assert!(db
        .node_identity
        .verify(&did, &receipt.signing_payload(), &receipt.signature)
        .await
        .unwrap());
    assert_eq!(receipt.outcome, SessionInputEditOutcome::Applied);
    assert_eq!(
        receipt.request_ids,
        vec![command.replacements[0].request_id.clone()]
    );
    cancel.cancel();
    task.await.unwrap();
    let fields = "_docID request_id content lifecycle_state superseded_by_request_doc_id";
    let before = rows_as(&client, "AgentRequest", "{}", fields).await;
    assert_eq!(before.len(), 2);
    let old = before
        .iter()
        .find(|row| row["_docID"] == original_doc)
        .unwrap();
    assert_eq!(old["content"], "original durable message");
    assert_eq!(old["lifecycle_state"], "superseded");
    assert_eq!(
        old["superseded_by_request_doc_id"],
        receipt.request_doc_ids[0]
    );
    let replacement = before
        .iter()
        .find(|row| row["_docID"] == receipt.request_doc_ids[0])
        .unwrap();
    assert_eq!(replacement["content"], "replacement durable message");
    db.simulate_process_crash().await.unwrap();
    client = db.client_access(&user);
    let mut stale = command.clone();
    stale.command_id = "edit-after-reopen-stale".into();
    stale.replacements = prepare_pending_user_edit(
        &client,
        &user,
        AgentRequestAdmissionRecord::client(user.did()),
        &did,
        session,
        user.did(),
        &PendingQueueEdit {
            expected_request_doc_ids: receipt.request_doc_ids.clone(),
            selected_request_doc_ids: receipt.request_doc_ids.clone(),
            messages: vec![PendingMessageEdit {
                authored_input: None,
                request_doc_id: receipt.request_doc_ids[0].clone(),
                content: "stale replacement".into(),
            }],
        },
    )
    .await
    .unwrap();
    stale.replacement_evidence =
        signed_edit_targets(&db, &user, &did, session, &stale.replacements)
            .await
            .3;
    stale.signature = user.sign(&stale.signing_payload()).await.unwrap();
    gents_session::request::lifecycle::publish_edit_command(&client, &stale, &[])
        .await
        .unwrap();
    let cancel = CancellationToken::new();
    let _stop = Stop(cancel.clone());
    let task = nuclei::spawn(run_session_command_reconciler(
        db.node.clone(),
        db.node_identity.clone(),
        support::fixtures::session_command_agent_snapshot(&db).await,
        cancel.clone(),
    ));
    let rejected = wait_row_as(
        &client,
        "AgentSessionInputEdit",
        "command_id",
        &stale.command_id,
        "receipt_json",
        "receipt_json",
    )
    .await;
    let rejected: SessionInputEditReceipt =
        serde_json::from_str(rejected["receipt_json"].as_str().unwrap()).unwrap();
    rejected.validate_for(&stale).unwrap();
    assert!(db
        .node_identity
        .verify(&did, &rejected.signing_payload(), &rejected.signature)
        .await
        .unwrap());
    assert_eq!(rejected.outcome, SessionInputEditOutcome::Rejected);
    let after = rows_as(&client, "AgentRequest", "{}", fields).await;
    assert_eq!(after, before);
    let replay = wait_row_as(
        &client,
        "AgentSessionInputEdit",
        "command_id",
        &command.command_id,
        "receipt_json",
        "receipt_json",
    )
    .await;
    assert_eq!(replay["receipt_json"], receipt_json);
    cancel.cancel();
    task.await.unwrap();
    assert_eq!(rows_as(&client, "AgentRequest", "{}", fields).await, before);
}
