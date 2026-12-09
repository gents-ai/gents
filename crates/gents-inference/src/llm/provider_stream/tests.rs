use super::*;
use bytes::Bytes;

fn response(chunks: Vec<http_client::Result<Bytes>>, status: u16) -> StreamingResponse {
    let body: gents_loop::provider::http::BoxedStream = Box::pin(futures::stream::iter(chunks));
    http_client::Response::builder()
        .status(status)
        .header("x-test", "preserved")
        .body(body)
        .unwrap()
}

#[nuclei::test]
async fn provider_stream_requires_explicit_terminal_across_all_chunk_boundaries() {
    for (protocol, payload) in [
        (
            ProviderStreamProtocol::ChatCompletions,
            "data: {\"choices\":[{\"delta\":{\"content\":\"héllo\"},\"finish_reason\":null}]}\r\n\r\ndata: [DONE]\r\n\r\n",
        ),
        (
            ProviderStreamProtocol::ChatCompletions,
            "data: {\"choices\":[{\"finish_reason\":\"stop\"}]}\n\n",
        ),
        (
            ProviderStreamProtocol::ChatCompletions,
            "data: {\"choices\":[{\"finish_reason\":\"tool_calls\"}]}\n\n",
        ),
        (
            ProviderStreamProtocol::Responses,
            "event: response.completed\ndata: {\"type\":\"response.completed\"}\n\n",
        ),
        (
            ProviderStreamProtocol::Anthropic,
            "event: message_stop\rdata: {\"type\":\"message_stop\"}\r\r",
        ),
    ] {
        for split in 0..=payload.len() {
            let chunks = vec![
                Ok(Bytes::copy_from_slice(&payload.as_bytes()[..split])),
                Ok(Bytes::copy_from_slice(&payload.as_bytes()[split..])),
            ];
            let guarded = guard_response(response(chunks, 200), Some(protocol), None);
            assert_eq!(guarded.headers()["x-test"], "preserved");
            let result = guarded.into_body().collect::<Vec<_>>().await;
            let actual: Vec<u8> = result
                .into_iter()
                .flat_map(|item| item.expect("explicit terminal accepted"))
                .collect();
            assert_eq!(actual, payload.as_bytes(), "split {split}");
        }
    }
}

#[nuclei::test]
async fn provider_stream_partial_empty_and_unterminated_final_are_unexpected_eof() {
    for payload in [
        "",
        "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n",
        "data: [DONE]",
        "data: {\"choices\":[{\"delta\":{\"content\":\"[DONE]\"},\"finish_reason\":null}]}\n\n",
    ] {
        let guarded = guard_response(
            response(vec![Ok(Bytes::copy_from_slice(payload.as_bytes()))], 200),
            Some(ProviderStreamProtocol::ChatCompletions),
            None,
        );
        let mut body = guarded.into_body();
        assert_eq!(body.next().await.unwrap().unwrap(), payload.as_bytes());
        let http_client::Error::Instance(error) = body.next().await.unwrap().unwrap_err() else {
            panic!("expected EOF instance error")
        };
        assert_eq!(
            error.downcast_ref::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::UnexpectedEof
        );
        assert!(body.next().await.is_none());
    }
}

#[nuclei::test]
async fn provider_stream_preserves_http_errors_and_non_completion_bodies() {
    for (status, protocol) in [
        (429, Some(ProviderStreamProtocol::ChatCompletions)),
        (200, None),
    ] {
        let guarded = guard_response(
            response(vec![Ok(Bytes::from_static(b"original error body"))], status),
            protocol,
            None,
        );
        assert_eq!(guarded.status().as_u16(), status);
        let result = guarded.into_body().collect::<Vec<_>>().await;
        assert_eq!(result.len(), 1);
        assert_eq!(
            result[0].as_ref().unwrap(),
            b"original error body".as_slice()
        );
    }
    let error = http_client::Error::Instance(Box::new(std::io::Error::other(
        "original transport failure",
    )));
    let result = guard_response(
        response(vec![Err(error)], 200),
        Some(ProviderStreamProtocol::ChatCompletions),
        None,
    )
    .into_body()
    .collect::<Vec<_>>()
    .await;
    assert_eq!(result.len(), 1);
    assert!(result[0]
        .as_ref()
        .unwrap_err()
        .to_string()
        .contains("original transport failure"));
}

async fn first_terminal<T>(transport: T) -> Result<(), String>
where
    T: gents_loop::provider::http::Transport + Clone + 'static,
{
    use gents_loop::provider::streaming::RawStreamingChoice;
    use gents_loop::provider::{ProviderClient, ProviderModel};
    let model = crate::clients::openai_chat::OpenAiChatClient::new(
        "test",
        "https://provider.invalid/v1",
        transport,
    )
    .unwrap()
    .completion_model("test");
    let request = gents_loop::provider::completion::CompletionRequest::prompt("hello");
    let mut stream = model.stream(&request, &Default::default()).await.unwrap();
    while let Some(item) = stream.next().await {
        match item {
            Err(error) => return Err(error.to_string()),
            Ok(RawStreamingChoice::FinalResponse(_)) => return Ok(()),
            _ => {}
        }
    }
    panic!("the stream produced neither error nor final response");
}

#[nuclei::test]
async fn a_response_ending_at_raw_http_eof_fails_with_or_without_the_guard() {
    use crate::rendered_request::RenderedRequestCapturingHttpClient;
    use crate::test_support::doubles::PartialChatTransport;
    let unguarded = first_terminal(PartialChatTransport { terminal: false }).await;
    let guarded = first_terminal(RenderedRequestCapturingHttpClient::new(
        PartialChatTransport { terminal: false },
    ))
    .await;
    for error in [unguarded.unwrap_err(), guarded.unwrap_err()] {
        assert!(
            error.contains("without an explicit protocol terminal event"),
            "{error}"
        );
    }
    assert!(first_terminal(RenderedRequestCapturingHttpClient::new(
        PartialChatTransport { terminal: true }
    ))
    .await
    .is_ok());
}
