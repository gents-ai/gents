use crate::client_runtime::ClientRuntime;
use gents_observe::client_projection::query::{load_chat_patch, SelectedSessionRead};
use gents_protocol::request_input::RequestAttachment;
use gents_session::session::attachments::read_attachment;
use gents_store::client_error::BridgeError;
use gents_store::config_client::agent_session::load_agent_session_owner;
use gents_store::config_client::ConfigAccess;

/// Attachment names are display metadata. Reads use the authorized retained
/// message or request, never a host filesystem path supplied by a client.
pub async fn request_attachments(
    core: &ClientRuntime,
    node_did: &str,
    session_id: &str,
    request_id: &str,
    message_key: Option<&str>,
    index: Option<u32>,
) -> Result<Vec<RequestAttachment>, BridgeError> {
    if let Some(reason) = core.session_unreadable_reason(node_did) {
        return Err(BridgeError::untyped(reason));
    }
    let access = core
        .operator_observation_graphql(node_did)
        .map(ConfigAccess::Graphql)
        .ok_or_else(|| BridgeError::untyped("Connect to the runtime to read this session."))?;
    let references = if let Some(message_key) = message_key {
        super::message_attachments(core, session_id, node_did, message_key).await?
    } else {
        let read = load_chat_patch(&access, node_did, session_id, Some(request_id), None, &[])
            .await
            .map_err(BridgeError::classify_transport_error)?;
        let SelectedSessionRead::Visible(read) = read else {
            return Err(unavailable());
        };
        let mut rows = read.requests.iter().filter(|row| {
            row.request_id == request_id
                && row.session_id.as_deref() == Some(session_id)
                && row.node_did.as_deref() == Some(node_did)
        });
        let row = rows.next().ok_or_else(|| {
            BridgeError::untyped("Attachment request is unavailable or unreadable")
        })?;
        if rows.next().is_some() {
            return Err(BridgeError::untyped(
                "Attachment request identity is ambiguous",
            ));
        }
        row.input
            .as_ref()
            .map(|input| input.attachments.clone())
            .unwrap_or_default()
    };
    let references = select_attachments(references, index)?;
    if references.is_empty() {
        return Ok(Vec::new());
    }
    let session = load_agent_session_owner(&access, node_did, session_id)
        .await
        .map_err(BridgeError::classify_transport_error)?
        .ok_or_else(unavailable)?;
    let mut attachments = Vec::with_capacity(references.len());
    for reference in references {
        let data = read_attachment(&access, &session.doc_id, &reference.key(), &reference.name)
            .await
            .map_err(|error| BridgeError::classify_transport_error(error.into()))?;
        attachments.push(reference.open(data));
    }
    Ok(attachments)
}

fn unavailable() -> BridgeError {
    BridgeError::untyped("Attachment session is unavailable or unreadable")
}

/// Native requests can hold more encoded bytes than a client-host frame. A
/// reader can select one attachment without terminating its shared connection.
fn select_attachments<A>(
    mut attachments: Vec<A>,
    index: Option<u32>,
) -> Result<Vec<A>, BridgeError> {
    if let Some(index) = index {
        let index = index as usize;
        if index >= attachments.len() {
            return Err(BridgeError::untyped(
                "This attachment is not present in the retained message",
            ));
        }
        attachments = vec![attachments.remove(index)];
    }
    Ok(attachments)
}

pub(crate) fn bounded_attachment_response(
    attachments: Vec<RequestAttachment>,
) -> Result<Vec<RequestAttachment>, BridgeError> {
    let size = serde_json::to_vec(&attachments)
        .map_err(|e| BridgeError::untyped(e.to_string()))?
        .len();
    if size > crate::host::protocol::MAX_FRAME_BYTES - 64 * 1024 {
        return Err(BridgeError::untyped(
            "Read attachments individually using their index; this message exceeds one client frame",
        ));
    }
    Ok(attachments)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[nuclei::test]
    async fn attachment_read_uses_the_authenticated_runtime_and_exact_session() {
        use base64::{engine::general_purpose::STANDARD, Engine};
        let home = tempfile::tempdir().unwrap();
        let core = std::sync::Arc::new(
            ClientRuntime::start_with_paths_and_options(
                gents_store::client_journal::paths::DesktopPaths::from_root(home.path()),
                crate::client_test_support::file_journal_options(),
            )
            .await
            .unwrap(),
        );
        let runtime = gents::client_test_support::ServedRuntimeHome::start_unpublished_for(
            std::sync::Arc::new(core.node_identity().clone()),
        )
        .await;
        runtime.publish_node(serde_json::json!({})).await;
        let agent = runtime.publish_chat_agent().await;
        core.stop_observer_for_test().await;
        crate::client_test_support::connect_runtime(&runtime, &core).await;
        let node_did = runtime.node_did().to_owned();
        let requester = core.node_identity().did().to_owned();
        let access = runtime.user_access();
        let image = RequestAttachment {
            name: "../not-a-file-to-open.png".into(),
            media_type: "image/png".into(),
            data: STANDARD.encode(b"\x89PNG\r\nretained test bytes"),
        };
        let mut create = gents_protocol::request_admission::AgentRequestCreate::base(
            gents_protocol::request_admission::RequestPurpose::Normal,
            "image-request",
            gents_protocol::request_admission::RequestScope::new(
                &node_did,
                &requester,
                &agent.agent_did,
                "image-session",
            ),
            "",
            "interactive",
            "2026-10-28T00:00:00Z",
            gents_protocol::request_admission::AgentRequestAdmissionRecord::client(&requester),
        );
        let file = image.clone().freeze().unwrap();
        create.input.attachments = vec![file.reference().clone()];
        create.session_doc_id = Some(
            gents_session::request::lifecycle::reserve_goal_session(&access, &create)
                .await
                .unwrap(),
        );
        create.agent_doc_id = Some(runtime.agent_doc_id(&agent).await);
        gents_session::request::admission::sign_agent_request_create(
            core.node_identity(),
            &mut create,
        )
        .await
        .unwrap();
        gents_session::request::lifecycle::submit_client_request_with_files(
            &access,
            &create,
            &[file],
        )
        .await
        .unwrap();
        core.refresh_node(&node_did).await.unwrap();
        assert_eq!(
            request_attachments(
                &core,
                &node_did,
                "image-session",
                "image-request",
                None,
                Some(0)
            )
            .await
            .unwrap(),
            vec![image]
        );
        assert!(request_attachments(
            &core,
            &node_did,
            "different-session",
            "image-request",
            None,
            Some(0)
        )
        .await
        .is_err());
        assert!(request_attachments(
            &core,
            "did:fixture:other",
            "image-session",
            "image-request",
            None,
            Some(0)
        )
        .await
        .is_err());
        core.shutdown().await.unwrap();
        runtime.shutdown().await;
    }

    #[test]
    fn attachment_reads_bound_frames_and_preserve_selected_frozen_bytes() {
        let file = |name: &str, data: String| RequestAttachment {
            name: name.into(),
            media_type: "image/png".into(),
            data,
        };
        let files = vec![
            file("one.png", "a".repeat(5_592_404)),
            file("two.png", "b".repeat(5_592_404)),
        ];
        assert!(bounded_attachment_response(files.clone()).is_err());
        for index in [0, 1] {
            assert_eq!(
                bounded_attachment_response(
                    select_attachments(files.clone(), Some(index)).unwrap()
                )
                .unwrap(),
                vec![files[index as usize].clone()]
            );
        }
        assert!(select_attachments(files, Some(2)).is_err());
        assert!(select_attachments::<RequestAttachment>(vec![], None)
            .unwrap()
            .is_empty());
    }
}
