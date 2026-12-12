use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use chrono::Utc;
use gents_lean_vocab::{families, family};
use gents_protocol::file_changes::content_hash;
use gents_protocol::graphql::graphql_rows_from_response;
use gents_protocol::schemas::{
    NODE, NODE_NAME, SOURCE_FILE, SOURCE_FILE_NAME, SOURCE_RECEIPT, SOURCE_RECEIPT_NAME,
    SOURCE_WORKSPACE, SOURCE_WORKSPACE_NAME,
};
use gents_store::config_client::{
    ConfigAccess, ConfigApplyTxn, ConfigClientError, TransactionFailure,
};
use gents_store::identity::NodeIdentity as _;
use gents_store::node_extension::Extensions;
use gents_store::test_support::{grant_operator_user, test_identity};
use serde::Deserialize;
use serde_json::{json, Value};

use super::store::{create, deletable_files, delete_in, indexed_files, update, IndexRow};
use super::*;
use crate::test_support::{AdmitAllProfiles, SignedHome};

type Outcome<T> = Result<T, SourceWorkspaceError>;

#[test]
fn path_admission_matches_the_lean_model() {
    families::source_workspace_path_admission::replay(|input| path_admitted(&input.path));
}

#[test]
fn tree_check_matches_the_lean_model() {
    families::source_workspace_tree_check::replay(|input| tree_checked(&input.paths));
}

#[test]
fn tags_match_the_lean_model() {
    use families::source_workspace_tags::TagsOutput;
    families::source_workspace_tags::replay(|input| {
        let stored = admitted_tags(&input.tags);
        TagsOutput {
            admitted: stored.is_some(),
            stored: stored.unwrap_or_default(),
        }
    });
}

#[test]
fn budgets_match_the_lean_model() {
    use families::source_workspace_budgets::BudgetInput;
    families::source_workspace_budgets::replay(|input: &BudgetInput<Content>| {
        workspace_budgets_admitted(&family::recode::<_, Vec<FileFacts>>(&input.files))
    });
}

#[test]
fn canonical_specs_match_the_lean_model() {
    families::source_workspace_canonical_specs::replay(|input| {
        canonical_spec(&serde_json::from_str::<Value>(&input.spec).ok()?)
    });
}

#[test]
fn the_file_index_matches_the_lean_model() {
    use families::source_workspace_file_index::{IndexOutput, IndexedFile};
    families::source_workspace_file_index::replay(|input| {
        let rows: Vec<IndexRow> = input
            .rows
            .iter()
            .map(|row| IndexRow {
                doc_id: row.doc_id.clone(),
                path: row.path.clone(),
            })
            .collect();
        IndexOutput {
            files: indexed_files(&rows).map(|files| {
                files
                    .into_iter()
                    .map(|(doc_id, path)| IndexedFile { doc_id, path })
                    .collect()
            }),
            deletable: deletable_files(&rows),
        }
    });
}

#[test]
fn attestation_matches_the_lean_model() {
    use families::identity_source_workspace_access_attested_by_node::Input;
    families::identity_source_workspace_access_attested_by_node::replay(
        |input: &Input<OwnerRead>| attested_by_node(input.owner_read),
    );
}

#[test]
fn delete_digest_admission_matches_the_lean_model() {
    families::identity_source_workspace_access_delete_digest_admitted_cases::replay(|input| {
        delete_digest_admitted(&input.expected_digest, &input.current_digest)
    });
}

#[test]
fn workspace_delete_digest_changes_on_malformed_file_edits() {
    let header = SourceWorkspaceDocument {
        workspace_id: "probe".into(),
        node_did: "did:key:node".into(),
        kind: SourceKind::Plugin,
        display_name: None,
        description: None,
        spec: json!({"ratio": 1.5}),
        tags: Vec::new(),
        membership_rev: 1,
        file_count: 1,
        created_at: "2026-01-01T00:00:00.000Z".into(),
        updated_at: "2026-01-01T00:00:00.000Z".into(),
    };
    let tree_a = SourceTree {
        header: header.clone(),
        files: vec![StoredFile {
            doc_id: "f1".into(),
            document: SourceFileDocument {
                workspace_doc_id: "ws1".into(),
                path: "src/main.js".into(),
                created_at: "2026-01-01T00:00:00.000Z".into(),
                text: Some("a".into()),
                blob: Some("deadbeef".into()),
            },
        }],
    };
    let mut tree_b = tree_a.clone();
    tree_b.files[0].document.text = Some("b".into());
    assert_eq!(tree_a.digest(), None);
    assert_eq!(tree_b.digest(), None);
    assert_ne!(
        workspace_delete_digest("ws1", &tree_a),
        workspace_delete_digest("ws1", &tree_b),
        "malformed file edits must still invalidate workspace_delete_digest"
    );
}

#[test]
fn workspace_delete_digest_is_canonical_over_spec_key_order_and_binds_file_count() {
    let spec_a: Value = serde_json::from_str(
        r#"{"language":"js","data":{"ops":["query"],"collections":["Item"]}}"#,
    )
    .unwrap();
    let spec_b: Value = serde_json::from_str(
        r#"{"data":{"collections":["Item"],"ops":["query"]},"language":"js"}"#,
    )
    .unwrap();
    let make_tree = |spec: Value, file_count: u64| SourceTree {
        header: SourceWorkspaceDocument {
            workspace_id: "probe".into(),
            node_did: "did:key:node".into(),
            kind: SourceKind::Plugin,
            display_name: None,
            description: None,
            spec,
            tags: Vec::new(),
            membership_rev: 1,
            file_count,
            created_at: "2026-01-01T00:00:00.000Z".into(),
            updated_at: "2026-01-01T00:00:00.000Z".into(),
        },
        files: Vec::new(),
    };
    let tree_a = make_tree(spec_a, 1);
    let tree_b = make_tree(spec_b, 1);
    let tree_c = make_tree(tree_a.header.spec.clone(), 2);
    assert_eq!(
        workspace_delete_digest("ws1", &tree_a),
        workspace_delete_digest("ws1", &tree_b),
        "reordered spec keys must produce the same delete digest"
    );
    assert_ne!(
        workspace_delete_digest("ws1", &tree_a),
        workspace_delete_digest("ws1", &tree_c),
        "file_count must be bound into the delete digest"
    );
}

/// `AccessClassification.documentsWrapped`.
#[test]
fn a_store_failure_keeps_its_access_classification() {
    use gents_store::config_client::access_classification_fixture::{
        classify_owner, AccessClassification, AccessFailure, Erasure,
    };
    families::access_classification_documents_wrapped::replay::<
        AccessClassification,
        String,
        Erasure,
        AccessFailure,
    >(|input| match input.wrapper.as_str() {
        "source_workspace_error_store" => classify_owner(
            input.erasure,
            SourceWorkspaceError::Store(input.failure.error()),
        ),
        other => panic!(
            "documents owner variant {other} has no constructor here; add it with its \
             `AccessClassification.DocumentsWrapper` constructor"
        ),
    });
}

#[derive(Deserialize)]
struct Object {
    resource: String,
    id: String,
    owner: String,
}

#[derive(Deserialize)]
struct Relation {
    resource: String,
    id: String,
    relation: String,
    actor: Option<String>,
}

#[derive(Deserialize)]
struct State {
    objects: Vec<Object>,
    relations: Vec<Relation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Event {
    None,
    RevokeReader,
    DeleteWorkspace,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Operation {
    Read,
    Create,
    Update,
    Delete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Route {
    Embedded,
    Http,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Writer {
    PutNew,
    RemoveA,
    EditA,
    EditB,
    GrantReader,
    RevokeReader,
    DeleteWorkspace,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum DeleteResult {
    Deleted,
    NotFound,
    Refused,
}

fn unregistered_doc_id() -> String {
    format!("bae-{}", uuid::Uuid::new_v4())
}

/// The model's actors on one real home: `user` owns the Node, `runtime` is
/// the hosting Node's key, `author` a managed Agent whose tools carry
/// `delete-document`, and the rest are enrolled keys that hold nothing until
/// a relationship names them.
struct Actors {
    home: SignedHome,
    node_doc: String,
    other_node_doc: String,
    dids: BTreeMap<&'static str, String>,
    accesses: BTreeMap<&'static str, ConfigAccess>,
    probes: AtomicUsize,
}

const FILE_PATH: &str = "assets/file.bin";
const OTHER_PATH: &str = "assets/other.bin";
const FILE_BYTES: &[u8] = &[0x67, 0x65];

/// One workspace of the model's fixture and the documents around it.
struct Seeded {
    ws: String,
    file: String,
    attested: String,
    user_written: String,
    foreign: String,
}

async fn relate(
    access: &ConfigAccess,
    collection: &'static str,
    doc_id: &str,
    relation: &'static str,
    actor: identity::Did,
    granted: bool,
) {
    access
        .transact_write("test.source.relate", |txn| {
            let actor = &actor;
            Box::pin(async move {
                if granted {
                    txn.add_actor_relationship(collection, doc_id, relation, actor)
                        .await?;
                } else {
                    txn.delete_actor_relationship(collection, doc_id, relation, actor)
                        .await?;
                }
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .unwrap_or_else(|error| panic!("{relation} on {collection}: {error:#}"));
}

/// How the store answered a write that names one document.
#[derive(Debug)]
enum Answer {
    Applied,
    /// Authorization refused the write, or it reached no document its actor
    /// may write.
    Refused,
    /// The database rejected what the write carried.
    Rejected(SourceWorkspaceError),
}

fn answered<T>(asked: &str, result: Outcome<T>) -> Answer {
    let store = |error: &SourceWorkspaceError, ask: fn(&ConfigClientError) -> bool| {
        error.config_client_error().is_some_and(ask)
    };
    match result {
        Ok(_) => Answer::Applied,
        Err(SourceWorkspaceError::NotApplied { .. }) => Answer::Refused,
        Err(error)
            if error.permission_denied()
                || store(&error, ConfigClientError::is_create_refused)
                || store(&error, ConfigClientError::is_missing_or_denied_write) =>
        {
            Answer::Refused
        }
        Err(error) if store(&error, ConfigClientError::is_graphql_rejection) => {
            Answer::Rejected(error)
        }
        Err(error) => panic!("{asked}: {error:?}"),
    }
}

/// Whether authorization let the write through; any other failure is not an
/// answer.
fn admitted<T>(asked: &str, result: Outcome<T>) -> bool {
    match answered(asked, result) {
        Answer::Applied => true,
        Answer::Refused => false,
        Answer::Rejected(error) => panic!("{asked}: the database rejected the write: {error:?}"),
    }
}

impl Actors {
    async fn start(name: &str) -> Self {
        let home = SignedHome::start(name, Extensions::none()).await;
        let author = home.create_agent("Author", &AdmitAllProfiles).await;
        let mut dids = BTreeMap::new();
        let mut accesses = BTreeMap::new();
        dids.insert("user", home.user.did().to_owned());
        accesses.insert("user", home.user_access.clone());
        dids.insert("runtime", home.node_did().to_owned());
        accesses.insert("runtime", home.node_access());
        dids.insert("author", author.agent_did.clone());
        accesses.insert("author", home.agent_access(&author));
        for name in [
            "admin",
            "peer",
            "stranger",
            "other_user",
            "other_runtime",
            "gatekeeper",
        ] {
            let key = test_identity(name);
            grant_operator_user(&home.node, home.node_identity.as_ref(), &key).await;
            dids.insert(name, key.did().to_owned());
            accesses.insert(name, home.client_access(&key));
        }
        let node_did = home.node_did().to_owned();
        let node_doc = home
            .user_access
            .transact_readonly("test.source.node", |txn| {
                let node_did = &node_did;
                Box::pin(async move { crate::desired_state::find_node_doc_id(txn, node_did).await })
            })
            .await
            .expect("the Node is read")
            .expect("the Node is published");
        let other_runtime = dids["other_runtime"].clone();
        let other_node_doc = accesses["other_user"]
            .transact_write("test.source.other_node", |txn| {
                let other_runtime = &other_runtime;
                Box::pin(async move {
                    create(txn, NODE_NAME, NODE, json!({ "node_did": other_runtime })).await
                })
            })
            .await
            .expect("another Node is published");
        let actors = Self {
            home,
            node_doc,
            other_node_doc,
            dids,
            accesses,
            probes: AtomicUsize::new(0),
        };
        relate(
            actors.access("user"),
            NODE_NAME,
            &actors.node_doc,
            "administrator",
            actors.did("admin"),
            true,
        )
        .await;
        actors
            .access("runtime")
            .grant_node_permission(
                &actors.did("author"),
                gents_store::config_client::NodePermission::DocumentDelete,
            )
            .await
            .expect("the author's tools carry delete-document");
        relate(
            actors.access("other_user"),
            NODE_NAME,
            &actors.other_node_doc,
            "attestor",
            actors.did("other_runtime"),
            true,
        )
        .await;
        actors
    }

    fn access(&self, actor: &str) -> &ConfigAccess {
        self.accesses
            .get(actor)
            .unwrap_or_else(|| panic!("unknown actor {actor}"))
    }

    fn did(&self, actor: &str) -> identity::Did {
        let did = self
            .dids
            .get(actor)
            .unwrap_or_else(|| panic!("unknown actor {actor}"));
        identity::Did::new(did.as_str()).expect("actor DID")
    }

    async fn workspace(
        &self,
        workspace_id: &str,
        kind: SourceKind,
        spec: Value,
        tags: &[String],
    ) -> String {
        let (node_doc, node_did) = (&self.node_doc, &self.dids["runtime"]);
        self.access("author")
            .transact_write("test.source.workspace", |txn| {
                let spec = &spec;
                Box::pin(async move {
                    create_workspace(
                        txn,
                        node_doc,
                        &NewWorkspace {
                            workspace_id,
                            node_did,
                            kind,
                            display_name: None,
                            description: None,
                            spec,
                            tags,
                        },
                        Utc::now(),
                    )
                    .await
                })
            })
            .await
            .expect("the author creates a workspace")
    }

    async fn put(
        &self,
        actor: &str,
        ws: &str,
        path: &str,
        content: FileContent<'_>,
    ) -> Outcome<String> {
        self.access(actor)
            .transact_write("test.source.put", |txn| {
                Box::pin(async move { put_file(txn, ws, path, content, Utc::now()).await })
            })
            .await
    }

    async fn receipt(&self, actor: &str, node_doc: &str, ws: &str) -> Outcome<String> {
        self.receipt_numbered(actor, node_doc, ws, 1).await
    }

    async fn receipt_numbered(
        &self,
        actor: &str,
        node_doc: &str,
        ws: &str,
        sequence: u64,
    ) -> Outcome<String> {
        let receipt = SourceReceiptDocument {
            node_doc_id: node_doc.to_owned(),
            workspace_doc_id: ws.to_owned(),
            receipt_id: uuid::Uuid::new_v4().to_string(),
            attempt_id: uuid::Uuid::new_v4().to_string(),
            sequence,
            phase: "build".into(),
            kind: SourceKind::Plugin,
            source_digest: content_hash(b""),
            inputs: Value::Null,
            toolchain: Value::Null,
            outcome: "verified".into(),
            cases: Value::Null,
            checks: Value::Null,
            archive_digest: None,
            artifact_digest: None,
            artifact_bytes: None,
            build_receipt_id: None,
            installed_ref: None,
            requester_did: self.dids[actor].clone(),
            caused_by_request_doc_id: None,
            caused_by_tool_call_doc_id: None,
            created_at: Utc::now().to_rfc3339(),
        };
        self.access(actor)
            .transact_write("test.source.receipt", |txn| {
                let receipt = &receipt;
                Box::pin(async move { create_receipt(txn, receipt).await })
            })
            .await
    }

    /// A file filed under `ws` by nothing but the create gate.
    async fn file_under(&self, actor: &str, ws: &str) -> Outcome<String> {
        let path = format!(
            "src/probe{}.js",
            self.probes.fetch_add(1, Ordering::Relaxed)
        );
        self.access(actor)
            .transact_write("test.source.file_under", |txn| {
                let path = &path;
                Box::pin(async move {
                    create(
                        txn,
                        SOURCE_FILE_NAME,
                        SOURCE_FILE,
                        json!({
                            "_workspaceID": ws,
                            "path": path,
                            "created_at": Utc::now().to_rfc3339(),
                        }),
                    )
                    .await
                })
            })
            .await
    }

    async fn seed(&self, workspace_id: &str) -> Seeded {
        let ws = self
            .workspace(
                workspace_id,
                SourceKind::Plugin,
                json!({ "language": "js" }),
                &[],
            )
            .await;
        let file = self
            .put("author", &ws, FILE_PATH, FileContent::Blob(FILE_BYTES))
            .await
            .expect("the author puts a file");
        for reader in ["peer", "admin"] {
            let reader = self.did(reader);
            self.access("author")
                .transact_write("test.source.reader", |txn| {
                    let (ws, reader) = (&ws, &reader);
                    Box::pin(async move { grant_reader(txn, ws, reader).await })
                })
                .await
                .expect("the author grants a reader");
        }
        let attested = self
            .receipt("runtime", &self.node_doc, &ws)
            .await
            .expect("the Node attests");
        let user_written = self
            .receipt("user", &self.node_doc, &ws)
            .await
            .expect("the Node's owner passes the gate");
        let foreign = self
            .receipt("other_runtime", &self.other_node_doc, &ws)
            .await
            .expect("another Node attests under its own Node");
        self.access("other_runtime")
            .transact_write("test.source.foreign_workspace", |txn| {
                let (foreign, ws) = (&foreign, &ws);
                Box::pin(async move {
                    txn.add_resource_relationship(
                        SOURCE_RECEIPT_NAME,
                        foreign,
                        "workspace",
                        "source_workspaces",
                        ws,
                    )
                    .await?;
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await
            .expect("the replicated receipt names its workspace");
        Seeded {
            ws,
            file,
            attested,
            user_written,
            foreign,
        }
    }

    async fn tree(&self, actor: &str, ws: &str) -> Outcome<Option<SourceTree>> {
        self.access(actor)
            .transact_readonly("test.source.tree", |txn| {
                Box::pin(async move { read_tree(txn, ws).await })
            })
            .await
    }

    async fn assert_deleted_without_readers(&self, name: &str, seeded: &Seeded) {
        assert!(
            !self
                .reads("runtime", SOURCE_WORKSPACE_NAME, &seeded.ws)
                .await,
            "{name}"
        );
        for reader in ["stranger", "peer"] {
            assert!(
                !self
                    .reads(reader, SOURCE_RECEIPT_NAME, &seeded.attested)
                    .await,
                "{name}: {reader} reads a receipt of the deleted workspace"
            );
        }
    }

    async fn reads(&self, actor: &str, collection: &'static str, doc_id: &str) -> bool {
        self.access(actor)
            .transact_readonly("test.source.read", |txn| {
                Box::pin(
                    async move { Ok::<_, anyhow::Error>(visible(txn, collection, doc_id).await?) },
                )
            })
            .await
            .unwrap_or_else(|error| panic!("{actor} reads {collection}: {error:#}"))
    }

    /// External premise: the pinned DefraDB signs a User's update over the
    /// document's history as that User reads it, and fails the signing,
    /// naming no denial, when the User reads none of it. Only an update that
    /// failed there by an actor who reads no row of the document is answered
    /// as not applied.
    async fn updates(
        &self,
        actor: &str,
        collection: &'static str,
        schema: &'static str,
        doc_id: &str,
        input: Value,
    ) -> Outcome<()> {
        self.access(actor)
            .transact_write("test.source.update", |txn| {
                let input = &input;
                Box::pin(async move {
                    let read = visible(txn, collection, doc_id).await?;
                    let updated = update(txn, collection, schema, doc_id, input.clone()).await;
                    let unsigned = updated.as_ref().is_err_and(|error| {
                        matches!(
                            error.config_client_error(),
                            Some(ConfigClientError::ClientSignedSnapshotHistory(_))
                        )
                    });
                    if unsigned && !read {
                        return Err(SourceWorkspaceError::NotApplied {
                            collection,
                            doc_id: doc_id.to_owned(),
                        });
                    }
                    updated
                })
            })
            .await
    }

    /// Whether `actor` deletes the document, asked of a transaction that is
    /// then abandoned, so the fixture keeps it for the next question. The
    /// answer is recorded only by a question that ran to its end.
    async fn deletes(
        &self,
        actor: &str,
        collection: &'static str,
        schema: &'static str,
        doc_id: &str,
    ) -> bool {
        let answer = Mutex::new(None);
        let abandoned = self
            .access(actor)
            .transact_write("test.source.delete", |txn| {
                let answer = &answer;
                Box::pin(async move {
                    let deleted = visible(txn, collection, doc_id).await?
                        && match txn
                            .delete_document_with_schema(collection, doc_id, schema)
                            .await
                        {
                            Ok(()) => !visible(txn, collection, doc_id).await?,
                            Err(error)
                                if error.is_permission_denied()
                                    || error.is_missing_or_denied_write() =>
                            {
                                false
                            }
                            Err(error) => return Err(error.into()),
                        };
                    answer.lock().unwrap().replace(deleted);
                    Err::<(), anyhow::Error>(anyhow::anyhow!("the question keeps the document"))
                })
            })
            .await;
        let answer = answer.lock().unwrap().take();
        answer.unwrap_or_else(|| panic!("{actor} asks to delete {collection}: {abandoned:?}"))
    }

    /// The named `update` permission, as the store answers the Node about
    /// `actor`. A receipt's SDL refuses every field, so no update of one
    /// shows what its policy allows.
    async fn holds_update(&self, actor: &str, collection: &'static str, doc_id: &str) -> bool {
        let actor = self.did(actor);
        self.access("runtime")
            .transact_readonly("test.source.holds", |txn| {
                let actor = &actor;
                Box::pin(async move {
                    Ok::<_, anyhow::Error>(
                        visible(txn, collection, doc_id).await?
                            && txn
                                .actor_holds_document_permission(
                                    actor,
                                    collection,
                                    &[doc_id.to_owned()],
                                    defra_node::DocumentAccessMode::Named {
                                        permission: "update".into(),
                                        node_permission: acp::nac::NodePermission::DocumentUpdate,
                                    },
                                )
                                .await?,
                    )
                })
            })
            .await
            .expect("the Node observes a permission")
    }

    /// Whether `owner` owns the document, read as that owner.
    async fn owns(&self, owner: &str, collection: &'static str, doc_id: &str) -> bool {
        let owner = self.did(owner);
        self.access("runtime")
            .transact_readonly("test.source.owner", |txn| {
                let owner = &owner;
                Box::pin(async move {
                    Ok::<_, SourceWorkspaceError>(
                        observed_owner(txn, owner, collection, doc_id)
                            .await?
                            .as_deref()
                            == Some(owner.as_str()),
                    )
                })
            })
            .await
            .expect("the Node reads an owner")
    }
}

async fn visible(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    collection: &str,
    doc_id: &str,
) -> Result<bool, gents_store::config_client::ConfigClientError> {
    let response = txn
        .execute_with_variables(
            &format!("query($id: [ID!]) {{ {collection}(docID: $id) {{ _docID }} }}"),
            &json!({ "id": [doc_id] }),
        )
        .await?;
    Ok(!graphql_rows_from_response(&response, collection).is_empty())
}

/// Who creates, reads, updates and deletes a workspace, its files and its
/// receipts, before and after a reader's revocation and the workspace's
/// delete, each made by the production operation on a real home.
#[nuclei::test]
async fn access_matches_the_lean_model() {
    let actors = Actors::start("source-access").await;
    let mut homes: Vec<((Event, String), Seeded)> = Vec::new();
    for case in families::source_workspace_access_access::cases::<Event, Operation>() {
        let input = &case.input;
        assert_eq!(
            (input.workspace.as_str(), input.files.as_slice()),
            ("ws", &["file".to_owned()][..])
        );
        let key = (input.event, input.revoked.clone());
        if !homes.iter().any(|(known, _)| *known == key) {
            let seeded = actors.seed(&format!("ws-{}", homes.len())).await;
            let state: State = family::recode(&input.state);
            for object in &state.objects {
                let (collection, doc_id) = match (object.resource.as_str(), object.id.as_str()) {
                    ("nodes", "node") => (NODE_NAME, &actors.node_doc),
                    ("nodes", "other_node") => (NODE_NAME, &actors.other_node_doc),
                    ("source_workspaces", "ws") => (SOURCE_WORKSPACE_NAME, &seeded.ws),
                    ("source_files", "file") => (SOURCE_FILE_NAME, &seeded.file),
                    ("source_receipts", "attested") => (SOURCE_RECEIPT_NAME, &seeded.attested),
                    ("source_receipts", "user_written") => {
                        (SOURCE_RECEIPT_NAME, &seeded.user_written)
                    }
                    ("source_receipts", "foreign") => (SOURCE_RECEIPT_NAME, &seeded.foreign),
                    other => panic!("unknown object {other:?}"),
                };
                assert!(
                    actors.owns(&object.owner, collection, doc_id).await,
                    "{} {} is owned by {}",
                    object.resource,
                    object.id,
                    object.owner
                );
            }
            match input.event {
                Event::None => {}
                Event::RevokeReader => {
                    let revoked = actors.did(&input.revoked);
                    actors
                        .access("author")
                        .transact_write("test.source.revoke", |txn| {
                            let (ws, revoked) = (&seeded.ws, &revoked);
                            Box::pin(async move { revoke_reader(txn, ws, revoked).await })
                        })
                        .await
                        .expect("the author revokes a reader");
                }
                Event::DeleteWorkspace => {
                    delete_workspace(actors.access("author"), &seeded.ws, Utc::now())
                        .await
                        .expect("the author deletes the workspace");
                }
            }
            homes.push((key.clone(), seeded));
        }
        let seeded = &homes
            .iter()
            .find(|(known, _)| *known == key)
            .expect("a seeded home")
            .1;
        let actor = input.actor.as_str();
        let (collection, schema, doc_id) = match (input.resource.as_str(), input.id.as_str()) {
            ("source_workspaces", "ws") | ("source_files", "ws") => {
                (SOURCE_WORKSPACE_NAME, SOURCE_WORKSPACE, &seeded.ws)
            }
            ("source_files", "file") => (SOURCE_FILE_NAME, SOURCE_FILE, &seeded.file),
            ("source_receipts", "attested") => {
                (SOURCE_RECEIPT_NAME, SOURCE_RECEIPT, &seeded.attested)
            }
            ("source_receipts", "node") => (NODE_NAME, NODE, &actors.node_doc),
            other => panic!("unknown document {other:?}"),
        };
        let observed = match (input.operation, input.resource.as_str()) {
            (Operation::Create, "source_files") => {
                admitted(&input.name, actors.file_under(actor, doc_id).await)
            }
            (Operation::Create, "source_receipts") => {
                admitted(&input.name, actors.receipt(actor, doc_id, &seeded.ws).await)
            }
            (Operation::Read, _) => actors.reads(actor, collection, doc_id).await,
            (Operation::Update, "source_receipts") => {
                actors.holds_update(actor, collection, doc_id).await
            }
            (Operation::Update, "source_files" | "source_workspaces") => {
                let change = if input.resource == "source_files" {
                    json!({ "blob": gents_protocol::file_changes::blob_hex(FILE_BYTES) })
                } else {
                    json!({ "description": "asked" })
                };
                admitted(
                    &input.name,
                    actors
                        .updates(actor, collection, schema, doc_id, change)
                        .await,
                )
            }
            (Operation::Delete, _) => actors.deletes(actor, collection, schema, doc_id).await,
            other => panic!("unknown question {other:?}"),
        };
        case.check(observed);
    }
}

/// The owner read on both routes of a real home: embedded as the reader the
/// case names, and over the User-signed HTTP endpoint.
#[nuclei::test]
async fn receipt_trust_matches_the_lean_model() {
    use families::source_workspace_access_receipt_trust::TrustOutput;
    let actors = Actors::start("source-receipt-trust").await;
    let seeded = actors.seed("ws").await;
    for case in families::source_workspace_access_receipt_trust::cases::<OwnerRead, Route>() {
        let input = &case.input;
        let receipt = match input.owner.as_deref() {
            Some("runtime") => seeded.attested.clone(),
            Some("user") => seeded.user_written.clone(),
            Some("other_runtime") => seeded.foreign.clone(),
            None => unregistered_doc_id(),
            Some(other) => panic!("unknown receipt owner {other}"),
        };
        let (reader, node) = (actors.did(&input.reader), actors.did(&input.node));
        let access = match input.route {
            Route::Embedded => {
                ConfigAccess::local_as(actors.home.node.clone(), actors.did(&input.principal))
            }
            Route::Http => actors.access(&input.principal).clone(),
        };
        if input.route == Route::Embedded {
            assert_eq!(
                actors
                    .reads(&input.reader, SOURCE_RECEIPT_NAME, &receipt)
                    .await,
                input.visible && input.owner.is_some(),
                "{}",
                input.name
            );
        }
        let read = access
            .transact_readonly("test.source.trust", |txn| {
                let (reader, node, receipt) = (&reader, &node, &receipt);
                Box::pin(async move {
                    read_owner_as(txn, reader, node, SOURCE_RECEIPT_NAME, receipt).await
                })
            })
            .await
            .unwrap_or_else(|error| panic!("{}: {error:?}", input.name));
        case.check(TrustOutput {
            read,
            attested: attested_by_node(read),
        });
    }
}

/// The build's trust in a file, over each state of the model: realized by
/// the file's own creator and by the Node owner's grant and withdrawal of
/// `administrator`.
#[nuclei::test]
async fn file_writer_trust_matches_the_lean_model() {
    const ADMIN_PATH: &str = "assets/admin.bin";
    let actors = Actors::start("source-file-writer").await;
    let seeded = actors.seed("ws").await;
    let runtime = actors.did("runtime");
    let mut administers = true;
    let mut admin_file: Option<(String, String)> = None;
    let administer = |granted: bool| {
        relate(
            actors.access("user"),
            NODE_NAME,
            &actors.node_doc,
            "administrator",
            actors.did("admin"),
            granted,
        )
    };
    for case in families::source_workspace_access_file_writer_trust::cases() {
        let input = &case.input;
        let state: State = family::recode(&input.state);
        let wanted_administers = state.relations.iter().any(|relation| {
            (
                relation.resource.as_str(),
                relation.id.as_str(),
                relation.relation.as_str(),
            ) == ("nodes", "node", "administrator")
                && relation.actor.as_deref() == Some("admin")
        });
        let wanted_owner = state
            .objects
            .iter()
            .find(|object| object.resource == "source_files" && object.id == "admin_file")
            .map(|object| object.owner.clone());
        if admin_file.as_ref().map(|(owner, _)| owner) != wanted_owner.as_ref() {
            if admin_file.take().is_some() {
                actors
                    .access("author")
                    .transact_write("test.source.repair", |txn| {
                        let ws = &seeded.ws;
                        Box::pin(async move { delete_file(txn, ws, ADMIN_PATH, Utc::now()).await })
                    })
                    .await
                    .expect("the workspace's owner deletes the file");
            }
            if let Some(owner) = wanted_owner {
                if owner == "admin" && !administers {
                    administer(true).await;
                    administers = true;
                }
                let doc_id = actors
                    .put(
                        &owner,
                        &seeded.ws,
                        ADMIN_PATH,
                        FileContent::Blob(FILE_BYTES),
                    )
                    .await
                    .expect("a writer of the workspace puts a file");
                admin_file = Some((owner, doc_id));
            }
        }
        if administers != wanted_administers {
            administer(wanted_administers).await;
            administers = wanted_administers;
        }
        let file = match input.file.as_str() {
            "file" => seeded.file.clone(),
            "admin_file" => admin_file
                .as_ref()
                .expect("the state holds admin_file")
                .1
                .clone(),
            "unread" => unregistered_doc_id(),
            other => panic!("unknown file {other}"),
        };
        assert_eq!(input.workspace, "ws");
        let trusted = actors
            .access("runtime")
            .transact_readonly("test.source.writer", |txn| {
                let (runtime, ws, file) = (&runtime, &seeded.ws, &file);
                Box::pin(async move { file_writer_current(txn, runtime, ws, file).await })
            })
            .await
            .unwrap_or_else(|error| panic!("{}: {error:?}", input.name));
        case.check(trusted);
    }
}

/// The receipt gate, met by a key that holds no bypass: the Node's `attest`,
/// whether or not the workspace the receipt names is registered.
#[nuclei::test]
async fn the_receipt_gate_matches_the_lean_model() {
    let actors = Actors::start("source-receipt-gate").await;
    let seeded = actors.seed("ws").await;
    let mut attests = false;
    for case in families::identity_source_workspace_access_passes_receipt_gate::cases() {
        let input = &case.input;
        if attests != input.attestor {
            relate(
                actors.access("user"),
                NODE_NAME,
                &actors.node_doc,
                "attestor",
                actors.did("gatekeeper"),
                input.attestor,
            )
            .await;
            attests = input.attestor;
        }
        let workspace = if input.workspace_registered {
            seeded.ws.clone()
        } else {
            unregistered_doc_id()
        };
        let filed = actors
            .receipt("gatekeeper", &actors.node_doc, &workspace)
            .await;
        case.check(admitted("gatekeeper files a receipt", filed));
    }
}

/// The workspace's delete through the production operation, by each actor of
/// the fixture: what it answered, whether the workspace is still there and
/// who reads its receipt afterwards.
#[nuclei::test]
async fn workspace_deletion_matches_the_lean_model() {
    use families::source_workspace_access_workspace_deletion as deletion;
    let actors = Actors::start("source-delete").await;
    let cases = deletion::cases::<DeleteResult>();
    for (index, case) in cases.into_iter().enumerate() {
        let input = &case.input;
        assert_eq!(
            (input.workspace.as_str(), input.files.as_slice()),
            ("ws", &["file".to_owned()][..])
        );
        let seeded = actors.seed(&format!("ws-{index}")).await;
        let deleted = delete_workspace(actors.access(&input.actor), &seeded.ws, Utc::now()).await;
        let result = match deleted {
            Ok(()) => DeleteResult::Deleted,
            Err(SourceWorkspaceError::WorkspaceMissing { .. }) => DeleteResult::NotFound,
            refused => match answered(&input.name, refused) {
                Answer::Refused => DeleteResult::Refused,
                other => panic!("{}: {other:?}", input.name),
            },
        };
        let live = actors
            .reads("runtime", SOURCE_WORKSPACE_NAME, &seeded.ws)
            .await;
        let mut receipt_readers = Vec::new();
        for reader in ["author", "user", "admin", "runtime", "peer", "stranger"] {
            if actors
                .reads(reader, SOURCE_RECEIPT_NAME, &seeded.attested)
                .await
            {
                receipt_readers.push(reader.to_owned());
            }
        }
        case.check(deletion::DeleteOutput {
            result,
            live,
            receipt_readers,
        });
    }
}

/// One workspace of a fence case: its owner's access and the keys a change
/// of its readers names.
struct Fenced<'a> {
    author: &'a ConfigAccess,
    ws: &'a str,
    granted: identity::Did,
    revoked: identity::Did,
}

impl<'a> Fenced<'a> {
    async fn seed(actors: &'a Actors, seeded: &'a Seeded) -> Self {
        actors
            .put(
                "author",
                &seeded.ws,
                OTHER_PATH,
                FileContent::Blob(FILE_BYTES),
            )
            .await
            .expect("the author puts a second file");
        Self {
            author: actors.access("author"),
            ws: &seeded.ws,
            granted: actors.did("stranger"),
            revoked: actors.did("peer"),
        }
    }

    /// One writer's statements in `txn`. `mark` names the file a put creates
    /// and is the content an edit writes.
    async fn write(&self, txn: &ConfigApplyTxn<'_>, writer: Writer, mark: &str) -> Outcome<()> {
        let now = Utc::now();
        let content = FileContent::Blob(mark.as_bytes());
        match writer {
            Writer::PutNew => put_file(txn, self.ws, &format!("assets/{mark}.bin"), content, now)
                .await
                .map(drop),
            Writer::RemoveA => delete_file(txn, self.ws, FILE_PATH, now).await,
            Writer::EditA => put_file(txn, self.ws, FILE_PATH, content, now)
                .await
                .map(drop),
            Writer::EditB => put_file(txn, self.ws, OTHER_PATH, content, now)
                .await
                .map(drop),
            Writer::GrantReader => grant_reader(txn, self.ws, &self.granted).await,
            Writer::RevokeReader => revoke_reader(txn, self.ws, &self.revoked).await,
            Writer::DeleteWorkspace => delete_in(self.author, txn, self.ws, now).await,
        }
    }

    async fn commit(&self, writer: Writer, mark: &str) -> Outcome<()> {
        self.author
            .transact_signed_conflict_rebuild("test.source.fence.beside", |txn| {
                Box::pin(async move { self.write(txn, writer, mark).await })
            })
            .await
    }

    /// Runs `later` in a transaction that `earlier` commits beside, after its
    /// first write and before its commit. Returns how many times `later` ran
    /// and how it ended.
    async fn race(&self, later: Writer, earlier: Writer) -> (usize, Outcome<()>) {
        let attempts = AtomicUsize::new(0);
        let (ended, paused) = ConfigApplyTxn::with_concurrent_write_before_commit(
            self.author
                .transact_signed_conflict_rebuild("test.source.fence", |txn| {
                    let attempts = &attempts;
                    Box::pin(async move {
                        attempts.fetch_add(1, Ordering::SeqCst);
                        self.write(txn, later, "later").await
                    })
                }),
            async {
                self.commit(earlier, "earlier")
                    .await
                    .unwrap_or_else(|error| panic!("{earlier:?} commits beside: {error:?}"));
            },
        )
        .await;
        assert!(paused, "{earlier:?} commits inside {later:?}");
        (attempts.load(Ordering::SeqCst), ended)
    }
}

/// Each pair of a workspace's writers on a real home: whether the one that
/// began first runs again because the other committed beside it.
#[nuclei::test]
async fn writers_are_fenced_as_the_lean_model_orders_them() {
    let actors = Actors::start("source-fence").await;
    let cases = families::source_workspace_writer_fence::cases::<Writer>();
    for (index, case) in cases.into_iter().enumerate() {
        let (later, earlier) = (case.input.later, case.input.earlier);
        let seeded = actors.seed(&format!("ws-{index}")).await;
        let fenced = Fenced::seed(&actors, &seeded).await;
        let (attempts, ended) = fenced.race(later, earlier).await;
        assert!(
            attempts > 1 || ended.is_ok(),
            "{later:?} beside {earlier:?} ran once and failed: {ended:?}"
        );
        case.check(attempts > 1);
    }
}

/// A reader granted beside the workspace's delete, in either order, reads no
/// receipt of the workspace once both have finished; granted with no delete
/// beside it, the same reader does.
#[nuclei::test]
async fn no_reader_granted_beside_a_delete_reads_the_workspaces_receipts() {
    let actors = Actors::start("source-delete-grant").await;
    let kept = actors.seed("kept").await;
    let granted = actors.did("stranger");
    actors
        .access("author")
        .transact_write("test.source.grant", |txn| {
            let (ws, granted) = (&kept.ws, &granted);
            Box::pin(async move { grant_reader(txn, ws, granted).await })
        })
        .await
        .expect("the author grants a reader");
    assert!(
        actors
            .reads("stranger", SOURCE_RECEIPT_NAME, &kept.attested)
            .await
    );

    let seeded = actors.seed("grant-first").await;
    let fenced = Fenced::seed(&actors, &seeded).await;
    let (deleted, paused) = ConfigApplyTxn::with_concurrent_write_before_commit(
        delete_workspace(fenced.author, &seeded.ws, Utc::now()),
        async {
            fenced
                .commit(Writer::GrantReader, "earlier")
                .await
                .expect("the grant commits inside the delete");
        },
    )
    .await;
    assert!(paused, "the grant commits inside the delete");
    deleted.expect("the delete runs again over the grant");
    actors
        .assert_deleted_without_readers("grant-first", &seeded)
        .await;

    let seeded = actors.seed("delete-first").await;
    let fenced = Fenced::seed(&actors, &seeded).await;
    let (attempts, granted) = fenced
        .race(Writer::GrantReader, Writer::DeleteWorkspace)
        .await;
    assert_eq!(attempts, 2);
    assert!(
        matches!(granted, Err(SourceWorkspaceError::WorkspaceMissing { .. })),
        "{granted:?}"
    );
    actors
        .assert_deleted_without_readers("delete-first", &seeded)
        .await;
}

fn text_of<'a>(tree: &'a SourceTree, path: &str) -> Option<&'a str> {
    tree.files
        .iter()
        .find(|file| file.document.path == path)
        .and_then(|file| file.document.text.as_deref())
}

/// A User authors text over its signed endpoint: creates a file, edits it,
/// empties it, creates an empty one and deletes one, reading each back. Only
/// a change of which files there are moves the header.
#[nuclei::test]
async fn a_user_authors_text_files() {
    const PATH: &str = "src/main.js";
    const EMPTY: &str = "src/empty.js";
    let actors = Actors::start("source-text").await;
    let ws = actors
        .workspace("ws", SourceKind::Plugin, json!({ "language": "js" }), &[])
        .await;
    let tree = || async {
        actors
            .tree("user", &ws)
            .await
            .expect("the User reads the tree")
            .expect("the workspace exists")
    };

    let created = actors
        .put("user", &ws, PATH, FileContent::Text("export default 1;\n"))
        .await
        .expect("a User creates a text file");
    let after_create = tree().await;
    assert_eq!(text_of(&after_create, PATH), Some("export default 1;\n"));

    let edited = actors
        .put("user", &ws, PATH, FileContent::Text("export default 2;\n"))
        .await
        .expect("a User edits a text file");
    assert_eq!(edited, created);
    let after_edit = tree().await;
    assert_eq!(text_of(&after_edit, PATH), Some("export default 2;\n"));
    assert_eq!(
        after_edit.header.membership_rev,
        after_create.header.membership_rev
    );
    assert_ne!(after_edit.digest(), after_create.digest());

    actors
        .put("user", &ws, EMPTY, FileContent::Text(""))
        .await
        .expect("a User creates an empty text file");
    actors
        .put("user", &ws, PATH, FileContent::Text(""))
        .await
        .expect("a User empties a text file");
    let emptied = tree().await;
    assert_eq!(text_of(&emptied, PATH), Some(""));
    assert_eq!(text_of(&emptied, EMPTY), Some(""));
    assert_eq!(emptied.tree_check(), TreeCheck::Admitted);
    assert_eq!(emptied.budget(), Budget::Admitted);
    assert!(emptied.digest().is_some());
    assert_eq!(
        emptied.header.membership_rev,
        after_create.header.membership_rev + 1
    );

    actors
        .access("user")
        .transact_write("test.source.delete_file", |txn| {
            let ws = &ws;
            Box::pin(async move { delete_file(txn, ws, PATH, Utc::now()).await })
        })
        .await
        .expect("a User deletes a text file");
    let after_delete = tree().await;
    assert_eq!(
        after_delete
            .files
            .iter()
            .map(|file| file.document.path.as_str())
            .collect::<Vec<_>>(),
        [EMPTY]
    );
    assert_eq!(
        after_delete.header.membership_rev,
        emptied.header.membership_rev + 1
    );
}

/// External premise: the SDL admits a file without a path. Such a file
/// refuses the snapshot and every put, and is deleted with its workspace.
#[nuclei::test]
async fn a_file_without_a_path_refuses_the_snapshot_and_is_deleted_with_its_workspace() {
    let actors = Actors::start("source-pathless").await;
    let seeded = actors.seed("ws").await;
    let pathless = actors
        .access("author")
        .transact_write("test.source.pathless", |txn| {
            let ws = &seeded.ws;
            Box::pin(async move {
                create(
                    txn,
                    SOURCE_FILE_NAME,
                    SOURCE_FILE,
                    json!({ "_workspaceID": ws, "created_at": Utc::now().to_rfc3339() }),
                )
                .await
            })
        })
        .await
        .expect("a file is stored without a path");

    let snapshot = actors.tree("author", &seeded.ws).await;
    assert!(
        matches!(snapshot, Err(SourceWorkspaceError::FileIndex)),
        "{snapshot:?}"
    );
    let put = actors
        .put("author", &seeded.ws, "src/new.js", FileContent::Text("new"))
        .await;
    assert!(
        matches!(put, Err(SourceWorkspaceError::FileIndex)),
        "{put:?}"
    );

    delete_workspace(actors.access("author"), &seeded.ws, Utc::now())
        .await
        .expect("the owner deletes the damaged workspace");
    for file in [&pathless, &seeded.file] {
        assert!(!actors.reads("runtime", SOURCE_FILE_NAME, file).await);
    }
}

/// A tree is refused while it is read once it holds more files than the
/// limit, before any file's content is read, or more bytes than the budget.
#[nuclei::test]
async fn a_tree_over_a_budget_is_refused_as_it_is_read() {
    let actors = Actors::start("source-over-budget").await;
    let spec = json!({ "language": "js" });

    let heavy = actors
        .workspace("heavy", SourceKind::Plugin, spec.clone(), &[])
        .await;
    let largest = "x".repeat(MAX_TEXT_BYTES as usize);
    for index in 0..=MAX_WORKSPACE_BYTES / MAX_TEXT_BYTES {
        actors
            .put(
                "author",
                &heavy,
                &format!("src/f{index}.js"),
                FileContent::Text(&largest),
            )
            .await
            .expect("each file is within its own budget");
    }
    let read = actors.tree("author", &heavy).await;
    assert!(
        matches!(
            read,
            Err(SourceWorkspaceError::Budget {
                budget: Budget::WorkspaceTooLarge
            })
        ),
        "{:?}",
        read.map(|tree| tree.map(|tree| tree.files.len()))
    );

    let crowded = actors
        .workspace("crowded", SourceKind::Plugin, spec, &[])
        .await;
    actors
        .access("author")
        .transact_write("test.source.crowd", |txn| {
            let ws = &crowded;
            Box::pin(async move {
                for index in 0..=MAX_FILES {
                    create(
                        txn,
                        SOURCE_FILE_NAME,
                        SOURCE_FILE,
                        json!({
                            "_workspaceID": ws,
                            "path": format!("src/f{index}.js"),
                            "created_at": Utc::now().to_rfc3339(),
                        }),
                    )
                    .await?;
                }
                Ok::<_, SourceWorkspaceError>(())
            })
        })
        .await
        .expect("files enter the workspace outside its operations");
    let read = actors.tree("author", &crowded).await;
    assert!(
        matches!(
            read,
            Err(SourceWorkspaceError::Tree {
                check: TreeCheck::TooManyFiles
            })
        ),
        "{:?}",
        read.map(|tree| tree.map(|tree| tree.files.len()))
    );
}

async fn stored_tree(
    access: &ConfigAccess,
    node_did: &str,
    workspace_id: &str,
    tree: &families::source_workspace_same_digest::Tree<SourceKind>,
) -> SourceTree {
    let spec: Value = serde_json::from_str(&tree.spec).expect("the case's spec is JSON");
    let now = Utc::now().to_rfc3339();
    let mut header = json!({
        "workspace_id": workspace_id,
        "node_did": node_did,
        "kind": tree.kind.as_str(),
        "display_name": tree.display_name,
        "description": tree.description,
        "spec": spec,
        "membership_rev": 0,
        "file_count": 0,
        "created_at": now,
        "updated_at": now,
    });
    if !tree.tags.is_empty() {
        header["tags"] = json!(tree.tags);
    }
    let ws = access
        .transact_write("test.source.digest_header", |txn| {
            let header = &header;
            Box::pin(async move {
                create(txn, SOURCE_WORKSPACE_NAME, SOURCE_WORKSPACE, header.clone()).await
            })
        })
        .await
        .expect("the header is stored as the case wrote it");
    for file in &tree.files {
        access
            .transact_write("test.source.digest_file", |txn| {
                let ws = &ws;
                Box::pin(async move {
                    put_file(
                        txn,
                        ws,
                        &file.path,
                        FileContent::Text(&file.text),
                        Utc::now(),
                    )
                    .await
                })
            })
            .await
            .expect("the file is put");
    }
    let stored = access
        .transact_readonly("test.source.digest_tree", |txn| {
            let ws = &ws;
            Box::pin(async move { read_tree(txn, ws).await })
        })
        .await
        .expect("the tree is read")
        .expect("the workspace exists");
    for file in &tree.files {
        let hash = stored
            .files
            .iter()
            .find(|stored| stored.document.path == file.path)
            .and_then(|stored| stored.document.hash());
        assert_eq!(hash.as_deref(), Some(file.hash.as_str()), "{}", file.path);
    }
    assert_eq!(
        stored.digest(),
        stored
            .digest_preimage()
            .map(|preimage| content_hash(preimage.as_bytes()))
    );
    stored
}

/// The digest of each pair of workspaces, over the header and files a real
/// store returned: equal exactly when the model says so, and each the
/// SHA-256 of the model's bytes.
#[nuclei::test]
async fn digests_match_the_lean_model() {
    use families::source_workspace_same_digest::DigestOutput;
    let home = SignedHome::start("source-digest", Extensions::none()).await;
    let author = home.agent_access(&home.create_agent("Author", &AdmitAllProfiles).await);
    let cases = families::source_workspace_same_digest::cases::<SourceKind>();
    for (index, case) in cases.into_iter().enumerate() {
        let input = &case.input;
        let left = stored_tree(
            &author,
            home.node_did(),
            &format!("case-{index}-left"),
            &input.left,
        )
        .await;
        let right = stored_tree(
            &author,
            home.node_did(),
            &format!("case-{index}-right"),
            &input.right,
        )
        .await;
        let digest = left.digest();
        case.check(DigestOutput {
            same: digest.is_some() && digest == right.digest(),
            left: left.digest_preimage(),
            right: right.digest_preimage(),
        });
    }
}

/// External premise: a `[String!] @index` field answers an `_and` of `_any`
/// matches, one per tag, with the documents that carry every tag.
#[nuclei::test]
async fn a_workspace_is_found_by_every_tag_it_carries() {
    use gents_protocol::document_query::{fields::source_workspace, Filter, Query, Selection};
    let actors = Actors::start("source-tags").await;
    let tags = |tags: &[&str]| tags.iter().map(|tag| (*tag).to_owned()).collect::<Vec<_>>();
    let spec = json!({ "language": "js" });
    let both = actors
        .workspace(
            "both",
            SourceKind::Plugin,
            spec.clone(),
            &tags(&["ui", "team:core"]),
        )
        .await;
    actors
        .workspace("one", SourceKind::Plugin, spec.clone(), &tags(&["ui"]))
        .await;
    actors
        .workspace("none", SourceKind::Plugin, spec, &[])
        .await;
    let rendered = Query::select(Selection::doc_id())
        .filter(Filter::all([
            Filter::contains(source_workspace::TAGS, "ui"),
            Filter::contains(source_workspace::TAGS, "team:core"),
        ]))
        .render();
    assert!(rendered.document.contains("_and"), "{}", rendered.document);
    let response = actors
        .access("author")
        .transact_readonly("test.source.tags", |txn| {
            let rendered = &rendered;
            Box::pin(async move { Ok::<_, anyhow::Error>(txn.run(rendered).await?) })
        })
        .await
        .expect("the tag query answers");
    let found: Vec<String> = graphql_rows_from_response(&response, SOURCE_WORKSPACE_NAME)
        .iter()
        .filter_map(|row| row["_docID"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(found, [both]);
}

/// External premises: a receipt is created under the Node after its
/// workspace is deleted and still names the workspace's document; and no
/// field of a receipt takes an update, its owner's included.
#[nuclei::test]
async fn a_receipt_is_written_after_its_workspace_and_never_changed() {
    let actors = Actors::start("source-receipt-premise").await;
    let seeded = actors.seed("ws").await;
    delete_workspace(actors.access("author"), &seeded.ws, Utc::now())
        .await
        .expect("the author deletes the workspace");
    assert!(
        !actors
            .reads("runtime", SOURCE_WORKSPACE_NAME, &seeded.ws)
            .await
    );
    assert!(
        !actors
            .reads("runtime", SOURCE_FILE_NAME, &seeded.file)
            .await
    );
    let retired = actors
        .receipt("runtime", &actors.node_doc, &seeded.ws)
        .await
        .expect("the Node attests after the workspace is gone");
    let response = actors
        .access("runtime")
        .transact_readonly("test.source.retired", |txn| {
            let retired = &retired;
            Box::pin(async move {
                Ok::<_, anyhow::Error>(
                    txn.execute_with_variables(
                        "query($id: [ID!]) { SourceReceipt(docID: $id) { _workspaceID outcome } }",
                        &json!({ "id": [retired] }),
                    )
                    .await?,
                )
            })
        })
        .await
        .expect("the receipt is read");
    let rows = graphql_rows_from_response(&response, SOURCE_RECEIPT_NAME);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["_workspaceID"].as_str(), Some(seeded.ws.as_str()));
    assert!(
        actors
            .holds_update("runtime", SOURCE_RECEIPT_NAME, &retired)
            .await
    );
    for field in [
        "outcome",
        "source_digest",
        "phase",
        "artifact_digest",
        "installed_ref",
    ] {
        let changed = actors
            .updates(
                "runtime",
                SOURCE_RECEIPT_NAME,
                SOURCE_RECEIPT,
                &retired,
                json!({ field: "changed" }),
            )
            .await;
        let answer = answered(field, changed);
        assert!(
            matches!(answer, Answer::Rejected(_)),
            "{field} is immutable: {answer:?}"
        );
    }
}

/// A row another creator wrote that does not decode as a receipt neither
/// hides the Node's receipts nor reorders them: every owner is read first,
/// only the Node's rows are decoded, and they are ordered by the sequence each
/// records rather than by when they were written.
#[nuclei::test]
async fn the_nodes_receipts_are_read_past_a_malformed_foreign_row() {
    let actors = Actors::start("source-receipt-owner-first").await;
    let seeded = actors.seed("ws").await;
    let earlier_attempt = actors
        .receipt_numbered("runtime", &actors.node_doc, &seeded.ws, 0)
        .await
        .expect("the Node attests an earlier attempt last");
    let malformed = actors
        .access("other_runtime")
        .transact_write("test.source.malformed", |txn| {
            let (node, ws) = (&actors.other_node_doc, &seeded.ws);
            Box::pin(async move {
                let doc = create(
                    txn,
                    SOURCE_RECEIPT_NAME,
                    SOURCE_RECEIPT,
                    json!({
                        "_nodeID": node,
                        "_workspaceID": ws,
                        "receipt_id": "malformed",
                        "attempt_id": "malformed",
                        "sequence": 99,
                        "phase": "build",
                        "kind": "not-a-kind",
                        "source_digest": "not-a-digest",
                        "outcome": "verified",
                        "requester_did": "did:key:forger",
                        "created_at": Utc::now().to_rfc3339(),
                    }),
                )
                .await?;
                txn.add_resource_relationship(
                    SOURCE_RECEIPT_NAME,
                    &doc,
                    "workspace",
                    "source_workspaces",
                    ws,
                )
                .await?;
                Ok::<_, anyhow::Error>(doc)
            })
        })
        .await
        .expect("another Node writes a row no receipt decodes as");
    let node = actors.did("runtime");
    let read = actors
        .access("runtime")
        .transact_readonly("test.source.attested", |txn| {
            let (node, ws) = (&node, &seeded.ws);
            Box::pin(async move { attested_receipts(txn, node, ws, Some("build")).await })
        })
        .await
        .expect("the Node's receipts are read past the malformed row");
    assert_eq!(
        read.own
            .iter()
            .map(|receipt| receipt.doc_id.as_str())
            .collect::<Vec<_>>(),
        [earlier_attempt.as_str(), seeded.attested.as_str()]
    );
    assert!(
        read.others
            .iter()
            .any(|(doc, owner)| *doc == malformed && *owner == OwnerRead::Other),
        "{:?}",
        read.others
    );
}
