use std::sync::Arc;

use futures::StreamExt;
use serde_json::Value;

use crate::provider::http::{self as http_client, StreamingResponse};
use crate::provider::sse::EventParser;
use crate::provider_activity::ProviderActivity;

pub const UNTERMINATED_EOF: &str =
    "provider stream ended without an explicit protocol terminal event";

#[derive(Clone, Copy, Debug)]
pub enum ProviderStreamProtocol {
    ChatCompletions,
    Responses,
    Anthropic,
    GoogleInteractions,
}

impl ProviderStreamProtocol {
    pub fn for_path(path: &str) -> Option<Self> {
        if path.ends_with("/chat/completions") {
            Some(Self::ChatCompletions)
        } else if path.ends_with("/responses") {
            Some(Self::Responses)
        } else if path.ends_with("/messages") {
            Some(Self::Anthropic)
        } else if path.ends_with("/interactions")
            || path.ends_with("/interactions:createPerUserQuota")
        {
            Some(Self::GoogleInteractions)
        } else {
            None
        }
    }
}

/// Refuse raw EOF without a terminal event; provider adapters can otherwise
/// synthesize a successful final response from a truncated stream. The
/// activity settles only at the event that ends the response, so the idle
/// watchdog covers every chunk awaited before it.
pub fn guard_response(
    response: StreamingResponse,
    protocol: Option<ProviderStreamProtocol>,
    activity: Option<Arc<ProviderActivity>>,
) -> StreamingResponse {
    if let Some(activity) = &activity {
        activity.observe_http_status(response.status().as_u16());
    }
    let protocol = protocol.filter(|_| response.status().is_success());
    if protocol.is_none() && activity.is_none() {
        return response;
    }
    let (parts, body) = response.into_parts();
    let events = protocol.map(|protocol| (EventParser::default(), TerminalEvidence::new(protocol)));
    let stream = futures::stream::unfold(
        (body, events, activity, false),
        |(mut body, mut events, activity, ended)| async move {
            if ended {
                return None;
            }
            let settle = |activity: &Option<Arc<ProviderActivity>>| {
                if let Some(activity) = activity {
                    activity.settle();
                }
            };
            match body.next().await {
                Some(Ok(bytes)) => {
                    if let Some(activity) = &activity {
                        activity.touch();
                        activity.observe_bytes_received(bytes.len() as u64);
                    }
                    if let Some((parser, evidence)) = events.as_mut() {
                        evidence.feed(parser, &bytes);
                        if let Some(activity) = &activity {
                            activity.observe_wire_event(
                                evidence.last_sse_event.as_deref(),
                                evidence.finish_reason.as_deref(),
                            );
                        }
                        if evidence.token_limit_reached {
                            if let Some(activity) = &activity {
                                activity.observe_token_limit();
                            }
                        }
                        if evidence.ended {
                            settle(&activity);
                        }
                    }
                    Some((Ok(bytes), (body, events, activity, false)))
                }
                Some(Err(error)) => {
                    settle(&activity);
                    Some((Err(error), (body, events, activity, true)))
                }
                None => {
                    if events.as_ref().is_some_and(|(_, evidence)| {
                        crate::execution_policy::provider_eof_is_failure(evidence.terminal)
                    }) {
                        if let Some(activity) = &activity {
                            activity.observe_unterminated_eof();
                        }
                        let error = std::io::Error::new(
                            std::io::ErrorKind::UnexpectedEof,
                            UNTERMINATED_EOF,
                        );
                        Some((
                            Err(http_client::Error::Instance(Box::new(error))),
                            (body, events, activity, true),
                        ))
                    } else {
                        settle(&activity);
                        None
                    }
                }
            }
        },
    );
    http_client::Response::from_parts(parts, Box::pin(stream))
}

/// What a protocol's events say about its response's end. The one reader of
/// that evidence: the transport guard and the wire decoders both ask it.
pub struct TerminalEvidence {
    protocol: ProviderStreamProtocol,
    /// An event showed the response complete: a body ending now is whole.
    pub terminal: bool,
    /// The event that ends the response was read: nothing follows it.
    pub ended: bool,
    pub token_limit_reached: bool,
    pub last_sse_event: Option<String>,
    pub finish_reason: Option<String>,
}

impl TerminalEvidence {
    pub fn new(protocol: ProviderStreamProtocol) -> Self {
        Self {
            protocol,
            terminal: false,
            ended: false,
            token_limit_reached: false,
            last_sse_event: None,
            finish_reason: None,
        }
    }

    /// The events of `bytes`, up to the one that ends the response. An event
    /// that cannot be read is no evidence.
    pub fn feed(&mut self, parser: &mut EventParser, bytes: &[u8]) {
        if self.ended {
            return;
        }
        for data in parser.push(bytes).into_iter().flatten() {
            let _ = self.read(&data);
            if self.ended {
                return;
            }
        }
    }

    /// One event's `data`: its JSON, or `None` for a blank event and for
    /// Chat Completions' `[DONE]`.
    pub fn read(&mut self, data: &str) -> Result<Option<Value>, serde_json::Error> {
        let data = data.trim();
        if data.is_empty() {
            return Ok(None);
        }
        if matches!(self.protocol, ProviderStreamProtocol::ChatCompletions) && data == "[DONE]" {
            self.last_sse_event = Some("[DONE]".to_owned());
            self.terminal = true;
            self.ended = true;
            return Ok(None);
        }
        if matches!(self.protocol, ProviderStreamProtocol::GoogleInteractions) && data == "[DONE]" {
            return Ok(None);
        }
        let value: Value = serde_json::from_str(data)?;
        let kind = value.get("type").and_then(Value::as_str);
        match self.protocol {
            ProviderStreamProtocol::ChatCompletions => {
                if let Some(event) = kind.or_else(|| value.get("object").and_then(Value::as_str)) {
                    self.last_sse_event = Some(event.to_owned());
                }
                let reason = |choice: &Value| {
                    choice
                        .get("finish_reason")
                        .and_then(Value::as_str)
                        .filter(|reason| !reason.is_empty())
                        .map(str::to_owned)
                };
                let choices = value.get("choices").and_then(Value::as_array);
                let mut reasons = choices.into_iter().flatten().map(reason);
                let first = reasons.next().flatten();
                let observed_reason = first.clone().or_else(|| reasons.find_map(|r| r));
                self.token_limit_reached |= first.as_deref() == Some("length");
                if let Some(finish) = observed_reason {
                    self.finish_reason = Some(finish);
                    self.terminal = true;
                }
            }
            ProviderStreamProtocol::Responses => {
                if let Some(event) = kind {
                    self.last_sse_event = Some(event.to_owned());
                }
                let token_limit = kind == Some("response.incomplete")
                    && value["response"]["incomplete_details"]["reason"] == "max_output_tokens";
                self.token_limit_reached |= token_limit;
                if kind == Some("response.completed") {
                    let status = value["response"]["status"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .unwrap_or("response.completed");
                    self.finish_reason = Some(status.to_owned());
                } else if kind == Some("response.incomplete") {
                    let reason = value["response"]["incomplete_details"]["reason"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .unwrap_or("incomplete");
                    self.finish_reason = Some(reason.to_owned());
                } else if kind == Some("response.failed") {
                    self.finish_reason = Some("failed".to_owned());
                }
                self.ended |= token_limit || kind == Some("response.completed");
                self.terminal |= self.ended;
            }
            ProviderStreamProtocol::Anthropic => {
                if let Some(event) = kind {
                    self.last_sse_event = Some(event.to_owned());
                }
                if kind == Some("message_delta") {
                    if let Some(reason) = value["delta"]["stop_reason"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                    {
                        self.finish_reason = Some(reason.to_owned());
                        self.token_limit_reached |= reason == "max_tokens";
                    }
                }
                self.ended |= kind == Some("message_stop");
                self.terminal |= self.ended;
            }
            ProviderStreamProtocol::GoogleInteractions => {
                let event_type = value.get("event_type").and_then(Value::as_str);
                if event_type == Some("interaction.completed") {
                    self.token_limit_reached |= value["interaction"]["status"] == "incomplete";
                    self.ended = true;
                    self.terminal = true;
                }
            }
        }
        Ok(Some(value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;

    #[nuclei::test]
    async fn responses_terminal_evidence_matches_lean() {
        #[derive(serde::Deserialize)]
        struct Case {
            delimited: bool,
            event_type: String,
            reason: Option<String>,
            termination: Option<String>,
        }
        let cases: Vec<Case> = serde_json::from_str(include_str!(
            "../../gents/tests/fixtures/responses_termination.json"
        ))
        .unwrap();
        for case in cases {
            let event = serde_json::json!({
                "type": case.event_type,
                "response": {
                    "incomplete_details": case.reason.as_ref().map(|reason| {
                        serde_json::json!({"reason": reason})
                    })
                }
            });
            let payload = format!("data: {event}{}", if case.delimited { "\n\n" } else { "" });
            for split in 0..=payload.len() {
                let activity = Arc::new(ProviderActivity::default());
                let body: http_client::BoxedStream = Box::pin(futures::stream::iter([
                    Ok(Bytes::copy_from_slice(&payload.as_bytes()[..split])),
                    Ok(Bytes::copy_from_slice(&payload.as_bytes()[split..])),
                ]));
                let response = http_client::Response::builder()
                    .status(200)
                    .body(body)
                    .unwrap();
                let received = guard_response(
                    response,
                    Some(ProviderStreamProtocol::Responses),
                    Some(activity.clone()),
                )
                .into_body()
                .collect::<Vec<_>>()
                .await;
                assert_eq!(
                    received.iter().any(Result::is_err),
                    case.termination.is_none(),
                    "{} {:?} delimited={} split={split}",
                    case.event_type,
                    case.reason,
                    case.delimited
                );
                let bytes: Vec<_> = received
                    .into_iter()
                    .filter_map(Result::ok)
                    .flatten()
                    .collect();
                assert_eq!(bytes, payload.as_bytes());
                assert_eq!(
                    activity.token_limit_reached(),
                    case.termination.as_deref() == Some("token_limit")
                );
            }
        }
    }

    #[nuclei::test]
    async fn the_activity_settles_only_at_the_event_that_ends_the_response() {
        use crate::provider_activity::ActivityPhase;
        let (sender, receiver) = futures::channel::mpsc::unbounded::<http_client::Result<Bytes>>();
        let body: http_client::BoxedStream = Box::pin(receiver);
        let activity = Arc::new(ProviderActivity::default());
        let response = http_client::Response::builder()
            .status(200)
            .body(body)
            .unwrap();
        let mut guarded = guard_response(
            response,
            Some(ProviderStreamProtocol::ChatCompletions),
            Some(activity.clone()),
        )
        .into_body();
        let oversized = [
            b"data: ".as_slice(),
            &vec![b'x'; crate::provider::sse::MAX_EVENT_BYTES],
            b"\n\n",
        ]
        .concat();
        let send = |bytes: &[u8]| {
            sender
                .unbounded_send(Ok(Bytes::copy_from_slice(bytes)))
                .unwrap()
        };
        send(b"data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n");
        guarded.next().await.unwrap().unwrap();
        assert!(
            matches!(activity.phase(), ActivityPhase::Active(_)),
            "the usage chunk and [DONE] are still awaited under the idle watchdog"
        );
        send(&oversized);
        guarded.next().await.unwrap().unwrap();
        assert!(matches!(activity.phase(), ActivityPhase::Active(_)));
        send(b"data: [DONE]\n\n");
        guarded.next().await.unwrap().unwrap();
        assert_eq!(activity.phase(), ActivityPhase::Settled);
    }

    #[nuclei::test]
    async fn token_limit_observation_uses_the_selected_protocol_event() {
        for (protocol, payload, expected) in [
            (ProviderStreamProtocol::Anthropic,
                "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"max_tokens\"}}\n\ndata: {\"type\":\"message_stop\"}\n\n", true),
            (ProviderStreamProtocol::Anthropic,
                "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\ndata: {\"type\":\"message_stop\"}\n\n", false),
            (ProviderStreamProtocol::Anthropic,
                "data: {\"type\":\"content_block_delta\",\"delta\":{\"stop_reason\":\"max_tokens\"}}\n\ndata: {\"type\":\"message_stop\"}\n\n", false),
            (ProviderStreamProtocol::ChatCompletions,
                "data: {\"choices\":[{\"finish_reason\":\"stop\"},{\"finish_reason\":\"length\"}]}\n\n", false),
            (ProviderStreamProtocol::ChatCompletions,
                "data: {\"choices\":[{\"delta\":{\"content\":\"length\"},\"finish_reason\":null}]}\n\ndata: [DONE]\n\n", false),
            (ProviderStreamProtocol::Responses,
                "data: {\"type\":\"response.completed\",\"finish_reason\":\"length\"}\n\n", false),
        ] {
            for split in 0..=payload.len() {
                let activity = Arc::new(ProviderActivity::default());
                let body: http_client::BoxedStream = Box::pin(futures::stream::iter([
                    Ok(Bytes::copy_from_slice(&payload.as_bytes()[..split])),
                    Ok(Bytes::copy_from_slice(&payload.as_bytes()[split..])),
                ]));
                let response = http_client::Response::builder().status(200).body(body).unwrap();
                let received = guard_response(response, Some(protocol), Some(activity.clone()))
                    .into_body().collect::<Vec<_>>().await;
                let bytes: Vec<u8> = received.into_iter().flat_map(Result::unwrap).collect();
                assert_eq!(bytes, payload.as_bytes());
                assert_eq!(activity.token_limit_reached(), expected, "{protocol:?} split {split}");
            }
        }
    }
}
