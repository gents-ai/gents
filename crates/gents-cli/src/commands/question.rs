use anyhow::Result;
use gents_protocol::operations::question::{
    PreparedQuestionReply, QuestionListScope, QuestionOperationError,
};
use gents_protocol::operations::request::{MessageSendInput, RequestReceipt};
use gents_protocol::question::QuestionResponse;
use gents_protocol::request_input::RequestInput;
use gents_session::operations::question as operations;
use gents_store::config_client::ConfigAccess;

use crate::cli::args::{QuestionAnswerArgs, QuestionCommand, QuestionItemArgs, QuestionListArgs};
use crate::cli::output_format::OutputFormat;
use crate::operation_failure::OperationFailure;
use crate::request_helpers::client_signer;
use crate::{print_json, resolve_config_access};

pub(crate) async fn dispatch(command: QuestionCommand) -> Result<()> {
    match command {
        QuestionCommand::List(args) => list(args).await,
        QuestionCommand::Show(args) => show(args).await,
        QuestionCommand::Answer(args) => answer(args).await,
    }
}

async fn list(args: QuestionListArgs) -> Result<()> {
    args.output
        .ensure_supported("automation question list", &[OutputFormat::Json])?;
    let (access, _) =
        resolve_config_access(args.access.home.as_deref(), args.access.graphql.as_deref()).await?;
    let scope = if args.all {
        QuestionListScope::All
    } else {
        QuestionListScope::Open
    };
    let questions = operations::list(&access, scope).await.map_err(failure)?;
    print_json(&serde_json::to_value(questions)?)
}

async fn show(args: QuestionItemArgs) -> Result<()> {
    args.output
        .ensure_supported("automation question show", &[OutputFormat::Json])?;
    let (access, _) =
        resolve_config_access(args.access.home.as_deref(), args.access.graphql.as_deref()).await?;
    let question = operations::get(&access, &args.doc_id)
        .await
        .map_err(failure)?;
    print_json(&serde_json::to_value(question)?)
}

async fn answer(args: QuestionAnswerArgs) -> Result<()> {
    args.item
        .output
        .ensure_supported("automation question answer", &[OutputFormat::Json])?;
    let graphql = gents_service::home_state::resolve_graphql_endpoint(
        args.item.access.graphql.as_deref(),
        args.item.access.home.as_deref(),
    )
    .await?;
    let access = ConfigAccess::Graphql(graphql);
    let question = operations::get(&access, &args.item.doc_id)
        .await
        .map_err(failure)?;
    let prepared = operations::prepare_reply(
        &question,
        QuestionResponse {
            option_ids: args.options,
            free_text: args.text,
            skip: args.skip,
        },
    )
    .map_err(failure)?;
    let submitted = send_reply(&access, prepared).await?;
    print_json(&serde_json::json!({
        "request_id": submitted.request_id,
        "request_doc_id": submitted.request_doc_id,
        "session_id": submitted.session_id,
        "question_doc_id": question.doc_id,
    }))
}

/// Sends the reply as a request the question caused, in the session that
/// asked it. Submit and the claim decide whether it answers.
async fn send_reply(
    access: &ConfigAccess,
    prepared: PreparedQuestionReply,
) -> Result<RequestReceipt> {
    let signer = client_signer(access)?;
    let receipt = gents::operations::request::send(
        access,
        &signer,
        MessageSendInput {
            node_did: prepared.node_did,
            session_id: Some(prepared.session_id),
            agent_did: Some(prepared.agent_did),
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
    .map_err(OperationFailure::from)?;
    Ok(receipt)
}

/// A refused question operation, shown with the command that corrects it.
fn failure(error: QuestionOperationError) -> anyhow::Error {
    let next = error.recovery();
    crate::commands::refusal::Refusal::new(error, next).into()
}
