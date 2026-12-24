use gents_protocol::operations::mailbox::PreparedMailboxReply;
use gents_protocol::operations::request::{
    MessageSendInput, RequestOperationError, RequestReceipt,
};
use gents_protocol::request_input::RequestInput;
use gents_store::config_client::ConfigAccess;

/// Sends an admitted reply as a request the item caused, on the item's route.
/// The request owner refuses an item that cannot cause it. A caller that may
/// send the same reply again names its `request_id`.
pub async fn send_reply(
    access: &ConfigAccess,
    prepared: PreparedMailboxReply,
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
            session_id: prepared.session_id,
            agent_did: Some(prepared.agent_did),
            request_id,
            content: prepared.content,
            input: RequestInput {
                question_reply: prepared.question_reply,
                ..Default::default()
            },
            mailbox_item_id: Some(prepared.mailbox_item_id),
            ..Default::default()
        },
    )
    .await
}
