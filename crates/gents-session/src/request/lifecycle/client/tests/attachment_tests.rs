use super::*;
use crate::session::attachments::AttachmentStorageError;
use crate::test_support::AgentHome;
use gents_protocol::request_input::{AttachmentFile, RequestAttachment, RequestInput};

fn note(name: &str, data: &str) -> RequestAttachment {
    RequestAttachment {
        name: name.into(),
        media_type: "text/plain".into(),
        data: data.into(),
    }
}

/// `request_id` signed with the references of `attachments`, and their files.
async fn signed(
    home: &AgentHome,
    request_id: &str,
    attachments: Vec<RequestAttachment>,
) -> (AgentRequestCreate, Vec<AttachmentFile>) {
    let (input, files) = RequestInput {
        attachments,
        ..Default::default()
    }
    .freeze()
    .unwrap();
    let mut create = AgentRequestCreate::base(
        RequestPurpose::Normal,
        request_id,
        RequestScope::new(
            home.home.node_did(),
            home.home.user.did(),
            home.agent_did(),
            "files",
        ),
        "read it",
        "interactive",
        "2026-11-04T00:00:00Z",
        AgentRequestAdmissionRecord::client(home.home.user.did()),
    );
    create.input = input;
    create.retry_key = Some(client_request_key(home.home.user.did(), request_id));
    let (session, agent) = reserve_client_targets(&home.home.user_access, &create)
        .await
        .unwrap();
    create.session_doc_id = Some(session);
    create.agent_doc_id = Some(agent);
    crate::request::admission::sign_agent_request_create(&home.home.user, &mut create)
        .await
        .unwrap();
    (create, files)
}

/// How many requests and files the User's home holds.
async fn stored(home: &AgentHome) -> (usize, usize) {
    let rows = home
        .home
        .user_access
        .execute("{ AgentRequest { _docID } Attachment { _docID } }")
        .await
        .unwrap();
    let count = |name: &str| rows["data"][name].as_array().unwrap().len();
    (count("AgentRequest"), count("Attachment"))
}

#[nuclei::test]
async fn a_send_and_its_file_commit_together() {
    let home = AgentHome::start("send-commits-its-file").await;
    let access = &home.home.user_access;
    let (create, files) = signed(
        &home,
        "two-files",
        vec![note("one.txt", "b25l"), note("two.txt", "dHdv")],
    )
    .await;
    send_client_request(access, &create, &files[..1])
        .await
        .unwrap_err();
    assert_eq!(stored(&home).await, (0, 0), "a refused send stored a file");
    send_client_request(access, &create, &files).await.unwrap();
    assert_eq!(stored(&home).await, (1, 2));
}

#[nuclei::test]
async fn a_reference_the_session_does_not_hold_is_refused() {
    let home = AgentHome::start("send-names-a-missing-file").await;
    let (create, _) = signed(&home, "missing", vec![note("notes.txt", "bm90ZXM=")]).await;
    let refused = send_client_request(&home.home.user_access, &create, &[])
        .await
        .unwrap_err();
    assert!(matches!(refused, ClientSubmissionError::Rejected(_)));
    let reason =
        gents_protocol::error_chain::find_source::<AttachmentStorageError>(&refused).unwrap();
    let text = reason.to_string();
    assert!(
        text.contains("notes.txt") && text.contains("Attach it again."),
        "{text}"
    );
    assert_eq!(stored(&home).await, (0, 0));
}

#[nuclei::test]
async fn a_send_repeated_after_a_lost_reply_stores_one_file() {
    let home = AgentHome::start("send-repeats-its-file").await;
    let access = &home.home.user_access;
    let (create, files) = signed(&home, "repeated", vec![note("notes.txt", "bm90ZXM=")]).await;
    let (_, fired) =
        gents_store::config_client::ConfigApplyTxn::with_post_commit_receipt_loss_for_operation(
            Some("request.client.submit"),
            submit_client_request_with_files(access, &create, &files),
        )
        .await;
    assert!(fired, "the send's reply was not lost");
    assert_eq!(
        send_client_request(access, &create, &files).await.unwrap(),
        "repeated"
    );
    assert_eq!(stored(&home).await, (1, 1));
}
