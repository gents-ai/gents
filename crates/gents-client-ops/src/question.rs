use gents_protocol::operations::question::PreparedQuestionReply;
use gents_protocol::operations::request::{
    MessageSendInput, RequestOperationError, RequestReceipt,
};
use gents_protocol::request_input::RequestInput;
use gents_store::config_client::ConfigAccess;

/// Sends the reply as a request the question caused, in the session that
/// asked it. Submit and the claim decide whether it answers. A caller that
/// may send the same reply again names its `request_id`.
pub async fn send_reply(
    access: &ConfigAccess,
    prepared: PreparedQuestionReply,
    request_id: Option<String>,
) -> Result<RequestReceipt, RequestOperationError> {
    let signer = access
        .client_signer()
        .map_err(RequestOperationError::passthrough_error)?;
    gents::operations::request::send(
        access,
        &signer,
        MessageSendInput {
            node_did: prepared.node_did,
            session_id: Some(prepared.session_id),
            agent_did: Some(prepared.agent_did),
            request_id,
            content: prepared.content,
            input: RequestInput {
                question_reply: Some(prepared.question_reply),
                ..Default::default()
            },
            mailbox_item_id: Some(prepared.question_doc_id),
            ..Default::default()
        },
    )
    .await
}
