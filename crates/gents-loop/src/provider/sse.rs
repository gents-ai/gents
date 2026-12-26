use futures::StreamExt;
use http::StatusCode;
use serde_json::Value;

use super::completion::StreamEnd;
use super::error::CompletionError;
use super::http::{BoxedStream, Error, HeaderValue, Result, StreamingResponse};
use super::streaming::{ModelStream, RawStreamingChoice};
use crate::provider_stream::{ProviderStreamProtocol, TerminalEvidence, UNTERMINATED_EOF};

pub const EVENT_STREAM: &str = "text/event-stream";

/// The most bytes one event may hold before its blank line.
pub const MAX_EVENT_BYTES: usize = 1024 * 1024;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("provider stream event exceeds {MAX_EVENT_BYTES} bytes")]
pub struct EventTooLarge;

/// The `data` payloads of a server-sent event body, fed as the bytes arrive.
/// An event is dispatched at its blank line, so a body cut inside an event
/// yields nothing for it. An event over [`MAX_EVENT_BYTES`] is refused as
/// soon as it crosses the bound, and reading resumes at the next event.
#[derive(Default)]
pub struct EventParser {
    line: Vec<u8>,
    data: Option<String>,
    event_bytes: usize,
    oversized: bool,
    previous_cr: bool,
    /// A line of the event ended and its break is charged if another follows.
    line_break: bool,
    started: bool,
}

impl EventParser {
    pub fn push(&mut self, bytes: &[u8]) -> Vec<std::result::Result<String, EventTooLarge>> {
        let mut events = Vec::new();
        for &byte in bytes {
            if std::mem::take(&mut self.previous_cr) && byte == b'\n' {
                continue;
            }
            if byte == b'\r' || byte == b'\n' {
                self.previous_cr = byte == b'\r';
                self.line_break = !self.line.is_empty() && !self.oversized;
                events.extend(self.finish_line().map(Ok));
            } else if self.oversized {
                self.line.resize(1, 0);
            } else if self.charge() {
                self.line.push(byte);
            } else {
                self.line.resize(1, 0);
                events.push(Err(EventTooLarge));
            }
        }
        events
    }

    /// Whether the event holds one more byte of a line, and with it the
    /// break from the line before.
    fn charge(&mut self) -> bool {
        let bytes = 1 + usize::from(std::mem::take(&mut self.line_break));
        if self.event_bytes + bytes > MAX_EVENT_BYTES {
            self.oversized = true;
            self.data = None;
            return false;
        }
        self.event_bytes += bytes;
        true
    }

    fn finish_line(&mut self) -> Option<String> {
        let line = std::mem::take(&mut self.line);
        let line = if std::mem::replace(&mut self.started, true) {
            line.as_slice()
        } else {
            line.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&line)
        };
        if line.is_empty() {
            self.event_bytes = 0;
            self.oversized = false;
            return self.data.take();
        }
        if self.oversized {
            return None;
        }
        if let Some(value) = line.strip_prefix(b"data") {
            let value = match value.strip_prefix(b":") {
                Some(value) => value.strip_prefix(b" ").unwrap_or(value),
                None if value.is_empty() => value,
                None => return None,
            };
            let value = String::from_utf8_lossy(value);
            match self.data.as_mut() {
                Some(data) => {
                    data.push('\n');
                    data.push_str(&value);
                }
                None => self.data = Some(value.into_owned()),
            }
        }
        None
    }
}

/// A provider answer that is not an event stream is a failure of the call.
pub fn check_response(response: StreamingResponse) -> Result<StreamingResponse> {
    if response.status() != StatusCode::OK {
        return Err(Error::InvalidStatusCode(response.status()));
    }
    let content_type = response
        .headers()
        .get(http::header::CONTENT_TYPE)
        .cloned()
        .unwrap_or_else(|| HeaderValue::from_static(""));
    let essence = content_type
        .to_str()
        .ok()
        .and_then(|value| value.split(';').next())
        .map(|value| value.trim().to_ascii_lowercase());
    if essence.as_deref() == Some(EVENT_STREAM) {
        Ok(response)
    } else {
        Err(Error::InvalidContentType(content_type))
    }
}

pub type Items = Vec<RawStreamingChoice<StreamEnd>>;

/// The state machine of one wire's event stream. [`TerminalEvidence`] reads
/// each event first: it owns where the response ends.
pub trait EventDecoder: Send + 'static {
    const PROTOCOL: ProviderStreamProtocol;

    fn event(&mut self, event: &Value) -> std::result::Result<Items, CompletionError>;

    /// What the stream ends with once its terminal event is read: the tool
    /// calls it made, and the final response.
    fn finish(self) -> std::result::Result<Items, CompletionError>;
}

/// `body` decoded by `decoder` up to its terminal event; later bytes are not
/// awaited. A transport failure, an event that cannot be read and a body
/// ending without terminal evidence each end the stream with that failure
/// and no final response.
pub fn decode<D>(body: BoxedStream, decoder: D) -> ModelStream
where
    D: EventDecoder,
{
    async_stream::stream! {
        let mut body = body;
        let mut decoder = decoder;
        let mut parser = EventParser::default();
        let mut evidence = TerminalEvidence::new(D::PROTOCOL);
        'body: while let Some(chunk) = body.next().await {
            let chunk = match chunk {
                Ok(chunk) => chunk,
                Err(error) => {
                    yield Err(CompletionError::HttpError(error));
                    return;
                }
            };
            for data in parser.push(&chunk) {
                let items = data
                    .map_err(|error| error.to_string())
                    .and_then(|data| {
                        evidence.read(&data).map_err(|error| {
                            format!("provider stream event is not JSON: {error}")
                        })
                    })
                    .map_err(CompletionError::ResponseError)
                    .and_then(|event| match event {
                        Some(event) => decoder.event(&event),
                        None => Ok(Vec::new()),
                    });
                match items {
                    Ok(items) => {
                        for item in items {
                            yield Ok(item);
                        }
                    }
                    Err(error) => {
                        yield Err(error);
                        return;
                    }
                }
                if evidence.ended {
                    break 'body;
                }
            }
        }
        drop(body);
        if crate::execution_policy::provider_eof_is_failure(evidence.terminal) {
            yield Err(CompletionError::ResponseError(UNTERMINATED_EOF.to_owned()));
            return;
        }
        match decoder.finish() {
            Ok(items) => {
                for mut item in items {
                    if let RawStreamingChoice::FinalResponse(end) = &mut item {
                        end.token_limit_reached = evidence.token_limit_reached;
                    }
                    yield Ok(item);
                }
            }
            Err(error) => yield Err(error),
        }
    }
    .boxed()
}

#[cfg(test)]
pub(crate) mod replay {
    use super::*;
    use crate::provider::streaming::ToolCallDeltaContent;

    pub(crate) type Replayed =
        Vec<std::result::Result<RawStreamingChoice<StreamEnd>, CompletionError>>;

    /// What `decoder` yields for `body` delivered `chunk` bytes at a time.
    pub(crate) async fn items<D>(body: &str, chunk: usize, decoder: D) -> Replayed
    where
        D: EventDecoder,
    {
        let chunks: Vec<Result<bytes::Bytes>> = body
            .as_bytes()
            .chunks(chunk.max(1))
            .map(|chunk| Ok(bytes::Bytes::copy_from_slice(chunk)))
            .collect();
        decode(futures::stream::iter(chunks).boxed(), decoder)
            .collect()
            .await
    }

    /// What `decoder` yields for `body` on a connection the server then
    /// keeps open, or `None` when it still awaits more of the body.
    pub(crate) fn kept_alive<D>(body: &str, decoder: D) -> Option<Replayed>
    where
        D: EventDecoder,
    {
        use futures::FutureExt;
        let sent = futures::stream::iter([Ok(bytes::Bytes::copy_from_slice(body.as_bytes()))]);
        decode(sent.chain(futures::stream::pending()).boxed(), decoder)
            .collect()
            .now_or_never()
    }

    /// `items` as one line each, without the ids minted per run.
    pub(crate) fn trace(items: &Replayed) -> Vec<String> {
        items
            .iter()
            .map(|item| match item {
                Err(error) => format!("error {error}"),
                Ok(RawStreamingChoice::Message(text)) => format!("text {text}"),
                Ok(RawStreamingChoice::ReasoningDelta { id, reasoning }) => {
                    format!("thinking {id:?} {reasoning}")
                }
                Ok(RawStreamingChoice::Reasoning { id, content }) => {
                    format!("reasoning {id:?} {content:?}")
                }
                Ok(RawStreamingChoice::ToolCallDelta { id, content, .. }) => match content {
                    ToolCallDeltaContent::Name(name) => format!("name {id} {name}"),
                    ToolCallDeltaContent::Delta(delta) => format!("arguments {id} {delta}"),
                },
                Ok(RawStreamingChoice::ToolCall(call)) => format!(
                    "call {} {:?} {} {} raw={:?} signature={:?}",
                    call.id,
                    call.call_id,
                    call.name,
                    call.arguments,
                    call.raw_arguments,
                    call.signature
                ),
                Ok(RawStreamingChoice::MessageId(id)) => format!("message {id}"),
                Ok(RawStreamingChoice::FinalResponse(end)) => format!(
                    "end in={:?} out={:?} cached={:?} reasoning={:?} charged={:?}",
                    end.token_usage.input_tokens,
                    end.token_usage.output_tokens,
                    end.cached_input_tokens,
                    end.token_usage.reasoning_output_tokens,
                    end.usage.map(|usage| usage.total_tokens)
                ),
            })
            .collect()
    }

    /// `events` as an event-stream body, one `data:` event each.
    pub(crate) fn body(events: &[serde_json::Value]) -> String {
        events
            .iter()
            .map(|event| format!("data: {event}\n\n"))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn events(body: &[u8], chunk: usize) -> Vec<std::result::Result<String, EventTooLarge>> {
        let mut parser = EventParser::default();
        body.chunks(chunk)
            .flat_map(|chunk| parser.push(chunk))
            .collect()
    }

    #[test]
    fn events_are_framed_the_same_however_the_bytes_arrive() {
        let cases: [(&str, &[u8], &[&str]); 7] = [
            ("line feeds", b"data: one\n\ndata: two\n\n", &["one", "two"]),
            (
                "carriage return line feeds",
                b"data: one\r\n\r\ndata: two\r\n\r\n",
                &["one", "two"],
            ),
            (
                "lone carriage returns",
                b"data: one\r\rdata: two\r\r",
                &["one", "two"],
            ),
            (
                "several data lines",
                b"event: x\ndata: {\ndata:  \"a\": 1\ndata\ndata:}\n\n",
                &["{\n \"a\": 1\n\n}"],
            ),
            ("a byte order mark", b"\xEF\xBB\xBFdata: one\n\n", &["one"]),
            (
                "comments and other fields",
                b": ping\n\nid: 7\nretry: 5\ndatax: no\n\ndata: one\n\n",
                &["one"],
            ),
            (
                "a body cut inside an event",
                b"data: one\n\ndata: cut\n",
                &["one"],
            ),
        ];
        for (name, body, expected) in cases {
            for chunk in [1, 2, 3, body.len()] {
                let read: Vec<String> = events(body, chunk)
                    .into_iter()
                    .map(|event| event.unwrap())
                    .collect();
                assert_eq!(read, expected, "{name} in {chunk}-byte chunks");
            }
        }
    }

    #[test]
    fn an_event_over_the_bound_is_refused_at_once_and_the_next_event_is_read() {
        let mut parser = EventParser::default();
        let within = [
            b"data: ".as_slice(),
            &vec![b'x'; MAX_EVENT_BYTES - 6],
            b"\n\n",
        ]
        .concat();
        assert_eq!(
            parser.push(&within).len(),
            1,
            "an event at the bound is read"
        );

        let mut read = parser.push(b"data: ");
        read.extend(parser.push(&vec![b'x'; MAX_EVENT_BYTES - 6]));
        assert!(read.is_empty());
        assert_eq!(
            parser.push(b"x"),
            [Err(EventTooLarge)],
            "refused before its end"
        );
        for _ in 0..3 {
            assert!(parser.push(&vec![b'x'; MAX_EVENT_BYTES]).is_empty());
            assert!(parser.line.len() <= 1 && parser.data.is_none());
        }
        assert_eq!(
            parser.push(b"\ndata: lost\n\ndata: next\n\n"),
            [Ok("next".to_owned())]
        );

        let lines = [
            b"data: a\n".as_slice(),
            &vec![b'x'; MAX_EVENT_BYTES],
            b"\n\n",
        ]
        .concat();
        assert_eq!(
            parser.push(&lines),
            [Err(EventTooLarge)],
            "an event's lines share one bound"
        );

        let mut parser = EventParser::default();
        let line = [b"data: ".as_slice(), &vec![b'x'; MAX_EVENT_BYTES / 2 - 6]].concat();
        let two_lines = [line.as_slice(), b"\r\n", &line, b"\r\n\r\n"].concat();
        assert_eq!(
            parser.push(&two_lines),
            [Err(EventTooLarge)],
            "the break between an event's lines counts toward its bound"
        );
        let within = [line.as_slice(), b"\n", &line[1..], b"\n\n"].concat();
        assert_eq!(
            parser.push(&within).len(),
            1,
            "its last line break and blank line do not"
        );
    }
}
