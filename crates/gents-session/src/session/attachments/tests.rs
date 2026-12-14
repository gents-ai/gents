use std::sync::atomic::{AtomicUsize, Ordering};

use gents_lean_vocab::families::{
    attachment_staging_decide as decide, attachment_staging_read_outcome as read_outcome,
};
use gents_protocol::request_admission::{
    AgentRequestAdmissionRecord, AgentRequestCreate, RequestPurpose, RequestScope,
};
use gents_protocol::request_input::RequestAttachment;
use gents_store::identity::{KeyIdentity, NodeIdentity};
use gents_store::test_support::paused_transaction::{PausedTransaction, TransactionCheckpoint};

use super::*;
use crate::test_support::AgentHome;

const STAGE: &str = "test.attachments.stage";

fn file(name: &str, bytes: &[u8]) -> AttachmentFile {
    RequestAttachment {
        name: name.into(),
        media_type: "text/plain".into(),
        data: STANDARD.encode(bytes),
    }
    .freeze()
    .unwrap()
}

/// A published session of the home's User with its default Agent.
async fn session(home: &AgentHome, session_id: &str) -> String {
    let create = AgentRequestCreate::base(
        RequestPurpose::Normal,
        session_id,
        RequestScope::new(
            home.node_did(),
            home.user.did(),
            home.agent_did(),
            session_id,
        ),
        "read it",
        "interactive",
        "2026-11-04T00:00:00Z",
        AgentRequestAdmissionRecord::client(home.user.did()),
    );
    crate::request::lifecycle::client::reserve_client_targets(&home.user_access, &create)
        .await
        .unwrap()
        .0
}

async fn stage(
    access: &ConfigAccess,
    session: &str,
    references: &[AttachmentReference],
    files: &[AttachmentFile],
) -> anyhow::Result<()> {
    access
        .transact_signed_conflict_rebuild(STAGE, |txn| {
            Box::pin(
                async move { Ok(stage_attachments_in_txn(txn, session, references, files).await?) },
            )
        })
        .await
}

async fn stored_ids(access: &ConfigAccess, session: &str) -> Vec<String> {
    let response = access
        .execute(&format!(
            r#"{{ Attachment(filter: {{ session_doc_id: {{ _eq: "{session}" }} }}) {{ _docID }} }}"#
        ))
        .await
        .unwrap();
    rows(&response, "Attachment")
        .iter()
        .map(|row| row["_docID"].as_str().unwrap().to_owned())
        .collect()
}

fn refusal(error: &anyhow::Error) -> &AttachmentStorageError {
    gents_protocol::error_chain::find_source(error.as_ref()).expect("an attachment refusal")
}

/// Creates one document under `session` as a client signs it, whatever it says.
async fn child(
    access: &ConfigAccess,
    collection: &str,
    schema: &str,
    session: &str,
    mut input: serde_json::Value,
) {
    input["session_doc_id"] = session.into();
    let variables = serde_json::json!({ "input": input });
    let mutation = format!(
        "mutation($input: {collection}MutationInputArg!) {{ create_{collection}(input: $input) {{ _docID }} }}"
    );
    access
        .transact_write("test.attachments.child", |txn| {
            let (mutation, variables) = (&mutation, &variables);
            Box::pin(async move {
                let created = txn
                    .execute_client_signed_create(mutation, variables, schema)
                    .await?;
                let doc_id = gents_store::graphql::created_doc_id(&created, collection)?;
                txn.add_resource_relationship(collection, &doc_id, "parent", "sessions", session)
                    .await?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .unwrap();
}

#[nuclei::test]
async fn staging_follows_the_lean_decision() {
    let home = AgentHome::start("attachment-staging-decision").await;
    let session = session(&home, "staging").await;
    let access = &home.user_access;
    let cases = decide::cases::<&str>();
    assert_eq!(cases.len(), 4);
    for (index, case) in cases.into_iter().enumerate() {
        let name = format!("notes-{index}.txt");
        let files = [file(&name, name.as_bytes())];
        let references = [files[0].reference().clone()];
        if case.input.held {
            stage(access, &session, &references, &files).await.unwrap();
        }
        let before = stored_ids(access, &session).await;
        let given: &[AttachmentFile] = if case.input.bytes_given { &files } else { &[] };
        let staged = stage(access, &session, &references, given).await;
        let after = stored_ids(access, &session).await;
        case.check(match staged {
            Ok(()) if after == before => "reuse",
            Ok(()) => {
                assert_eq!(after.len(), before.len() + 1);
                "create"
            }
            Err(error) => {
                assert_eq!(after, before);
                assert_eq!(
                    refusal(&error).to_string(),
                    format!("The file {name} is not stored in this session. Attach it again.")
                );
                "refuse"
            }
        });
    }

    let files = [file("held.txt", b"held")];
    let held = files[0].reference().clone();
    stage(access, &session, std::slice::from_ref(&held), &files)
        .await
        .unwrap();
    let resized = AttachmentReference { size: 5, ..held };
    let refused = stage(access, &session, &[resized], &files).await;
    assert!(matches!(
        refusal(&refused.unwrap_err()),
        AttachmentStorageError::Changed { .. }
    ));
}

#[nuclei::test]
async fn reading_follows_the_lean_outcome() {
    let home = AgentHome::start("attachment-read-outcome").await;
    let session = session(&home, "reading").await;
    let access = &home.user_access;
    let cases = read_outcome::cases::<&str>();
    assert_eq!(cases.len(), 8);
    for (index, case) in cases.into_iter().enumerate() {
        let bytes = format!("file {index}").into_bytes();
        let mut key = AttachmentKey::of(&bytes);
        if case.input.found {
            let mut stored = bytes.clone();
            if !case.input.digest_matches {
                stored[0] = b'F';
            }
            let data = STANDARD.encode(&stored);
            child(
                access,
                schemas::ATTACHMENT_NAME,
                schemas::ATTACHMENT,
                &session,
                serde_json::json!({"digest": key.digest, "size": key.size, "data": data}),
            )
            .await;
        }
        if !case.input.size_matches {
            key.size += 1;
        }
        let read = read_attachment(access, &session, &key).await;
        let in_txn = access
            .transact_readonly("test.attachments.read", |txn| {
                let (session, key) = (&session, &key);
                Box::pin(async move {
                    Ok::<_, anyhow::Error>(
                        read_attachment_in_txn(txn, session, key)
                            .await
                            .map_err(|refused| refused.to_string()),
                    )
                })
            })
            .await
            .unwrap();
        assert_eq!(in_txn, read.as_ref().cloned().map_err(ToString::to_string));
        case.check(match read {
            Ok(data) => {
                assert_eq!(STANDARD.decode(data).unwrap(), bytes);
                "bytes"
            }
            Err(AttachmentStorageError::Missing { digest }) => {
                assert_eq!(digest, key.digest);
                "missing"
            }
            Err(AttachmentStorageError::Changed { digest }) => {
                assert_eq!(digest, key.digest);
                "changed"
            }
            Err(error) => panic!("unmodeled refusal {error}"),
        });
    }
}

#[nuclei::test]
async fn a_file_named_twice_is_stored_once() {
    let home = AgentHome::start("attachment-named-twice").await;
    let session = session(&home, "twice").await;
    let files = [file("first.txt", b"same"), file("second.txt", b"same")];
    let references = [files[0].reference().clone(), files[1].reference().clone()];
    stage(&home.user_access, &session, &references, &files)
        .await
        .unwrap();
    assert_eq!(stored_ids(&home.user_access, &session).await.len(), 1);
    for reference in references {
        assert_eq!(
            read_attachment(&home.user_access, &session, &reference.key())
                .await
                .unwrap(),
            files[0].data()
        );
    }
}

/// Both senders read the file as absent and hold its create at their commit.
/// The first commit lands, the second aborts as a conflict, and its rebuild
/// finds the file held (`TransactionFence.a_unique_index_fences_twin_arrivals`).
#[nuclei::test]
async fn two_overlapping_sends_of_one_file_both_land() {
    let home = AgentHome::start("attachment-overlapping-sends").await;
    let session = session(&home, "overlap").await;
    let files = [file("shared.txt", b"shared")];
    let references = [files[0].reference().clone()];
    let mut senders = [(); 2].map(|()| {
        PausedTransaction::named_attempts(
            &[STAGE],
            stage(&home.user_access, &session, &references, &files),
        )
    });
    for sender in &mut senders {
        for reached in [
            TransactionCheckpoint::Begin(STAGE),
            TransactionCheckpoint::Commit(STAGE),
        ] {
            assert_eq!(sender.next_checkpoint().await, Some(reached));
        }
    }
    let [first, mut second] = senders;
    first.finish().await.unwrap();
    assert_eq!(
        second.next_checkpoint().await,
        Some(TransactionCheckpoint::Begin(STAGE)),
        "the second sender is rebuilt"
    );
    second.finish().await.unwrap();
    assert_eq!(stored_ids(&home.user_access, &session).await.len(), 1);
    assert_eq!(
        read_attachment(&home.user_access, &session, &references[0].key())
            .await
            .unwrap(),
        files[0].data()
    );
}

/// A sender that read the session before its twin's whole send landed still
/// creates the file, aborts at its commit and is rebuilt.
#[nuclei::test]
async fn a_send_begun_before_its_twin_landed_is_rebuilt() {
    let home = AgentHome::start("attachment-twin-landed").await;
    let session = session(&home, "landed").await;
    let files = [file("shared.txt", b"shared")];
    let references = [files[0].reference().clone()];
    let attempts = AtomicUsize::new(0);
    home.user_access
        .transact_signed_conflict_rebuild("test.attachments.late_stage", |txn| {
            let (access, session) = (&home.user_access, &session);
            let (references, files, attempts) = (&references, &files, &attempts);
            Box::pin(async move {
                txn.execute("{ Attachment { _docID } }").await?;
                if attempts.fetch_add(1, Ordering::Relaxed) == 0 {
                    stage(access, session, references, files).await?;
                }
                stage_attachments_in_txn(txn, session, references, files).await?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .unwrap();
    assert_eq!(attempts.into_inner(), 2);
    assert_eq!(stored_ids(&home.user_access, &session).await.len(), 1);
}

#[nuclei::test]
async fn a_reader_of_the_session_reads_its_files_and_others_do_not() {
    let home = AgentHome::start("attachment-readers").await;
    let session = session(&home, "readers").await;
    let files = [file("private.txt", b"private")];
    let reference = files[0].reference().clone();
    stage(
        &home.user_access,
        &session,
        std::slice::from_ref(&reference),
        &files,
    )
    .await
    .unwrap();
    child(
        &home.user_access,
        schemas::AGENT_MESSAGE_NAME,
        schemas::AGENT_MESSAGE,
        &session,
        serde_json::json!({"message_key": "readers", "session_id": "readers",
            "node_did": home.node_did(), "sequence": 0}),
    )
    .await;

    let [reader, other] = [(); 2].map(|()| KeyIdentity::generate().unwrap());
    for user in [&reader, &other] {
        gents_store::test_support::grant_operator_user(
            &home.node,
            home.node_identity.as_ref(),
            user,
        )
        .await;
    }
    home.user_access
        .add_actor_relationship(
            schemas::AGENT_SESSION_NAME,
            &session,
            "reader",
            &identity::Did::new(reader.did()).unwrap(),
        )
        .await
        .unwrap();
    for (person, access, reads) in [
        ("the User", home.user_access.clone(), true),
        ("the session's Agent", home.agent_access.clone(), true),
        ("a reader", home.client_access(&reader), true),
        ("another User", home.client_access(&other), false),
    ] {
        let messages = access.execute("{ AgentMessage { _docID } }").await.unwrap();
        assert_eq!(
            !rows(&messages, schemas::AGENT_MESSAGE_NAME).is_empty(),
            reads,
            "{person} and the message"
        );
        match read_attachment(&access, &session, &reference.key()).await {
            Ok(data) => {
                assert!(reads, "{person} read the file");
                assert_eq!(data, files[0].data());
            }
            Err(AttachmentStorageError::Missing { .. }) => {
                assert!(!reads, "{person} cannot read the file");
            }
            Err(error) => panic!("{person}: {error}"),
        }
    }
}

#[nuclei::test]
async fn no_references_means_no_statement() {
    let home = AgentHome::start("attachment-no-references").await;
    let files = [file("unnamed.txt", b"unnamed")];
    let (staged, counts) = gents_store::config_client::count_statements(stage(
        &home.user_access,
        "no-session",
        &[],
        &files,
    ))
    .await;
    staged.unwrap();
    assert_eq!(counts.total(), 0, "{counts:?}");
}
