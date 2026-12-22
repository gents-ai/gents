//! Minimal WHATWG Server-Sent Events (SSE) stream parser.
//!
//! Replaces `eventsource-stream` for GraphQL subscriptions (`gents-store`) and
//! MCP HTTP/SSE transports (`gents-session`).

use std::collections::VecDeque;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use futures::Stream;

/// One dispatched Server-Sent Event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub event: String,
    pub data: String,
    pub id: String,
    pub retry: Option<Duration>,
}

/// Error produced while decoding an SSE byte stream.
#[derive(Debug, thiserror::Error)]
pub enum EventStreamError<E> {
    #[error("UTF8 error: {0}")]
    Utf8(#[from] std::str::Utf8Error),
    #[error("Transport error: {0}")]
    Transport(E),
}

/// Extension trait turning any fallible byte-chunk stream into an [`EventStream`].
pub trait Eventsource: Sized {
    fn eventsource(self) -> EventStream<Self>;
}

impl<S, B, E> Eventsource for S
where
    S: Stream<Item = Result<B, E>>,
    B: AsRef<[u8]>,
{
    fn eventsource(self) -> EventStream<Self> {
        EventStream {
            stream: Box::pin(self),
            state: ParserState::default(),
            done: false,
        }
    }
}

/// Stream adapter yielding parsed SSE [`Event`]s from a byte-chunk stream.
pub struct EventStream<S> {
    stream: Pin<Box<S>>,
    state: ParserState,
    done: bool,
}

#[derive(Default)]
struct ParserState {
    /// Incomplete trailing UTF-8 bytes carried across chunk boundaries.
    pending_utf8: Vec<u8>,
    /// Characters accumulated for the current line before its terminator.
    line_buf: String,
    /// True once the initial chunk has been checked for a leading UTF-8 BOM.
    bom_checked: bool,
    /// True when the previous byte was `\r`, so a following `\n` is consumed as part of `\r\n`.
    skip_next_lf: bool,
    /// Current event's `event:` field (empty means default `"message"` on dispatch).
    event_type: String,
    /// Current event's accumulated `data:` payload.
    data: String,
    /// Whether at least one `data:` line was seen for the current event.
    has_data: bool,
    /// Last seen `id:` field (persists across events per the SSE specification).
    last_event_id: String,
    /// Last seen `retry:` duration for the current event.
    retry: Option<Duration>,
    /// Dispatched events queued to be yielded to the caller.
    ready: VecDeque<Event>,
}

impl ParserState {
    fn push_bytes(&mut self, chunk: &[u8]) -> Result<(), std::str::Utf8Error> {
        if chunk.is_empty() {
            return Ok(());
        }
        let mut combined;
        let slice = if self.pending_utf8.is_empty() {
            chunk
        } else {
            combined = std::mem::take(&mut self.pending_utf8);
            combined.extend_from_slice(chunk);
            combined.as_slice()
        };

        let mut offset = 0usize;
        while offset < slice.len() {
            match std::str::from_utf8(&slice[offset..]) {
                Ok(valid) => {
                    self.push_str(valid);
                    break;
                }
                Err(error) => {
                    let valid_len = error.valid_up_to();
                    if valid_len > 0 {
                        let valid = std::str::from_utf8(&slice[offset..offset + valid_len])
                            .expect("prefix up to valid_up_to is valid UTF-8");
                        self.push_str(valid);
                        offset += valid_len;
                    }
                    if error.error_len().is_none() {
                        // Incomplete multi-byte UTF-8 sequence at end of chunk; carry forward.
                        self.pending_utf8.extend_from_slice(&slice[offset..]);
                        break;
                    }
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    fn finish_eof(&mut self) -> Result<(), std::str::Utf8Error> {
        if !self.pending_utf8.is_empty() {
            let pending = std::mem::take(&mut self.pending_utf8);
            std::str::from_utf8(&pending)?;
        }
        Ok(())
    }

    fn push_str(&mut self, mut text: &str) {
        if !self.bom_checked {
            self.bom_checked = true;
            if let Some(stripped) = text.strip_prefix('\u{FEFF}') {
                text = stripped;
            }
        }
        for ch in text.chars() {
            if self.skip_next_lf {
                self.skip_next_lf = false;
                if ch == '\n' {
                    continue;
                }
            }
            match ch {
                '\r' => {
                    self.skip_next_lf = true;
                    let line = std::mem::take(&mut self.line_buf);
                    self.process_line(&line);
                }
                '\n' => {
                    let line = std::mem::take(&mut self.line_buf);
                    self.process_line(&line);
                }
                other => self.line_buf.push(other),
            }
        }
    }

    fn process_line(&mut self, line: &str) {
        if line.is_empty() {
            self.dispatch();
            return;
        }
        if line.starts_with(':') {
            return;
        }
        let (field, raw_value) = match line.split_once(':') {
            Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
            None => (line, ""),
        };
        match field {
            "event" => {
                self.event_type.clear();
                self.event_type.push_str(raw_value);
            }
            "data" => {
                self.data.push_str(raw_value);
                self.data.push('\n');
                self.has_data = true;
            }
            "id" => {
                if !raw_value.contains('\0') {
                    self.last_event_id.clear();
                    self.last_event_id.push_str(raw_value);
                }
            }
            "retry" => {
                if !raw_value.is_empty() && raw_value.bytes().all(|b| b.is_ascii_digit()) {
                    if let Ok(ms) = raw_value.parse::<u64>() {
                        self.retry = Some(Duration::from_millis(ms));
                    }
                }
            }
            _ => {}
        }
    }

    fn dispatch(&mut self) {
        if !self.has_data {
            self.event_type.clear();
            self.retry = None;
            return;
        }
        if self.data.ends_with('\n') {
            self.data.pop();
        }
        let event = if self.event_type.is_empty() {
            "message".to_owned()
        } else {
            std::mem::take(&mut self.event_type)
        };
        let data = std::mem::take(&mut self.data);
        self.has_data = false;
        let retry = self.retry.take();
        self.ready.push_back(Event {
            event,
            data,
            id: self.last_event_id.clone(),
            retry,
        });
    }
}

impl<S, B, E> Stream for EventStream<S>
where
    S: Stream<Item = Result<B, E>>,
    B: AsRef<[u8]>,
{
    type Item = Result<Event, EventStreamError<E>>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        loop {
            if let Some(event) = self.state.ready.pop_front() {
                return Poll::Ready(Some(Ok(event)));
            }
            if self.done {
                return Poll::Ready(None);
            }
            match self.stream.as_mut().poll_next(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Some(Ok(bytes))) => {
                    if let Err(utf8) = self.state.push_bytes(bytes.as_ref()) {
                        self.done = true;
                        return Poll::Ready(Some(Err(EventStreamError::Utf8(utf8))));
                    }
                }
                Poll::Ready(Some(Err(error))) => {
                    self.done = true;
                    return Poll::Ready(Some(Err(EventStreamError::Transport(error))));
                }
                Poll::Ready(None) => {
                    self.done = true;
                    if let Err(utf8) = self.state.finish_eof() {
                        return Poll::Ready(Some(Err(EventStreamError::Utf8(utf8))));
                    }
                    return Poll::Ready(None);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;

    #[nuclei::test]
    async fn parses_crlf_split_utf8_comments_id_and_retry() {
        let chunks: Vec<Result<&[u8], &'static str>> = vec![
            Ok(b"\xEF\xBB\xBF: keepalive\r\n\r\n"),
            Ok(b"event: next\r"),
            Ok(b"\nid: 42\r\nretry: 1500\r\ndata: caf\xC3"),
            Ok(b"\xA9\r\ndata: line2\r\n\r\n"),
            Ok(b"data: plain\n\n"),
        ];
        let mut stream = futures::stream::iter(chunks).eventsource();

        let first = stream.next().await.unwrap().unwrap();
        assert_eq!(first.event, "next");
        assert_eq!(first.data, "café\nline2");
        assert_eq!(first.id, "42");
        assert_eq!(first.retry, Some(Duration::from_millis(1500)));

        let second = stream.next().await.unwrap().unwrap();
        assert_eq!(second.event, "message");
        assert_eq!(second.data, "plain");
        assert_eq!(second.id, "42");
        assert_eq!(second.retry, None);

        assert!(stream.next().await.is_none());
    }

    #[nuclei::test]
    async fn surfaces_invalid_utf8_and_transport_errors() {
        let bad_utf8: Vec<Result<&[u8], &'static str>> = vec![Ok(b"data: \xff\xfe\n\n")];
        let mut stream = futures::stream::iter(bad_utf8).eventsource();
        assert!(matches!(
            stream.next().await,
            Some(Err(EventStreamError::Utf8(_)))
        ));

        let transport: Vec<Result<&[u8], &'static str>> = vec![Err("boom")];
        let mut stream = futures::stream::iter(transport).eventsource();
        assert!(matches!(
            stream.next().await,
            Some(Err(EventStreamError::Transport("boom")))
        ));
    }
}
