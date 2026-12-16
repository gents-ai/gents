use std::collections::VecDeque;
use std::fmt::Display;
use std::io::{self, Write};
use std::pin::Pin;
use std::task::{ready, Context, Poll};

use async_tungstenite::tungstenite::{
    client::IntoClientRequest,
    protocol::frame::{
        coding::{Data, OpCode},
        Frame,
    },
    protocol::WebSocketConfig,
    Message,
};
use db::stream::signing::{
    converse, json, ClientFrame, ClientSigningError, ServerFrame, SignedGraph, SignedRequest,
};
use db::stream::FrameError;
use futures::{Sink, Stream, StreamExt};
use query::executor::{QueryRequest, QueryResponse};
use serde_json::Value;

const MAX_FRAME: usize = 1024 * 1024;
const MAX_MESSAGE: usize = 16 * 1024 * 1024;
const CHUNK_SIZE: usize = 256 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum ClientSignedTransportError {
    #[error("invalid signing endpoint or authorization header: {0}")]
    Request(String),
    #[error(transparent)]
    Session(#[from] ClientSigningError),
}

fn session(error: db::Error) -> ClientSignedTransportError {
    match error {
        db::Error::ClientSigning(error) => ClientSignedTransportError::Session(error),
        other => {
            ClientSignedTransportError::Session(ClientSigningError::Protocol(other.to_string()))
        }
    }
}

pub(super) fn websocket_request(
    url: &str,
    authorization: &str,
) -> Result<http::Request<()>, ClientSignedTransportError> {
    let mut handshake = url
        .into_client_request()
        .map_err(|error| ClientSignedTransportError::Request(error.to_string()))?;
    let mut auth = authorization
        .parse::<http::HeaderValue>()
        .map_err(|error| ClientSignedTransportError::Request(error.to_string()))?;
    auth.set_sensitive(true);
    handshake
        .headers_mut()
        .insert(http::header::AUTHORIZATION, auth);
    Ok(handshake)
}

pub(super) fn websocket_config() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_FRAME))
}

pub(super) async fn execute_with_socket<S, E, G>(
    socket: S,
    request: QueryRequest,
    txn_id: Option<&str>,
    graph: &mut G,
) -> Result<QueryResponse, ClientSignedTransportError>
where
    S: Sink<Message, Error = E> + Stream<Item = Result<Message, E>> + Unpin,
    E: Display,
    G: SignedGraph,
{
    let request = SignedRequest::new(request, txn_id, graph).map_err(session)?;
    converse(&mut ClientSocket::new(socket), request, graph)
        .await
        .map_err(session)
}

#[derive(Default)]
struct BoundedBuffer {
    bytes: Vec<u8>,
    exceeded: bool,
}

impl Write for BoundedBuffer {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.len() > MAX_MESSAGE - self.bytes.len() {
            self.exceeded = true;
            return Err(io::Error::other("signing message too large"));
        }
        self.bytes.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn encode(value: &Value) -> Result<Vec<Message>, FrameError> {
    let mut buffer = BoundedBuffer::default();
    if let Err(error) = serde_json::to_writer(&mut buffer, value) {
        return Err(if buffer.exceeded {
            FrameError::TooLarge
        } else {
            FrameError::Protocol(error.to_string())
        });
    }
    let data = buffer.bytes;
    if data.len() <= CHUNK_SIZE {
        let text =
            String::from_utf8(data).map_err(|error| FrameError::Protocol(error.to_string()))?;
        return Ok(vec![Message::Text(text.into())]);
    }
    let chunks = data.chunks(CHUNK_SIZE);
    let count = chunks.len();
    Ok(chunks
        .enumerate()
        .map(|(index, chunk)| {
            let opcode = if index == 0 {
                Data::Text
            } else {
                Data::Continue
            };
            let frame = Frame::message(chunk.to_vec(), OpCode::Data(opcode), index + 1 == count);
            Message::Frame(frame)
        })
        .collect())
}

fn connection<E>(error: E) -> FrameError
where
    E: Display,
{
    FrameError::Connection(error.to_string())
}

struct ClientSocket<S> {
    socket: S,
    queue: VecDeque<Message>,
}

impl<S> ClientSocket<S> {
    fn new(socket: S) -> Self {
        Self {
            socket,
            queue: VecDeque::new(),
        }
    }

    fn poll_drain<E>(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), FrameError>>
    where
        S: Sink<Message, Error = E> + Unpin,
        E: Display,
    {
        while !self.queue.is_empty() {
            ready!(Pin::new(&mut self.socket).poll_ready(cx)).map_err(connection)?;
            if let Some(message) = self.queue.pop_front() {
                Pin::new(&mut self.socket)
                    .start_send(message)
                    .map_err(connection)?;
            }
        }
        Poll::Ready(Ok(()))
    }
}

impl<S, E> Sink<ClientFrame> for ClientSocket<S>
where
    S: Sink<Message, Error = E> + Unpin,
    E: Display,
{
    type Error = FrameError;

    fn poll_ready(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), FrameError>> {
        self.get_mut().poll_drain(cx)
    }

    fn start_send(self: Pin<&mut Self>, frame: ClientFrame) -> Result<(), FrameError> {
        let messages = encode(&json::encode_client(&frame))?;
        self.get_mut().queue.extend(messages);
        Ok(())
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), FrameError>> {
        let this = self.get_mut();
        ready!(this.poll_drain(cx))?;
        Pin::new(&mut this.socket)
            .poll_flush(cx)
            .map_err(connection)
    }

    fn poll_close(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), FrameError>> {
        let this = self.get_mut();
        ready!(this.poll_drain(cx))?;
        Pin::new(&mut this.socket)
            .poll_close(cx)
            .map_err(connection)
    }
}

impl<S, E> Stream for ClientSocket<S>
where
    S: Stream<Item = Result<Message, E>> + Unpin,
    E: Display,
{
    type Item = Result<ServerFrame, FrameError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let Some(message) = ready!(self.get_mut().socket.poll_next_unpin(cx)) else {
            return Poll::Ready(None);
        };
        Poll::Ready(Some(message.map_err(connection).and_then(|message| {
            let Message::Text(text) = message else {
                return Err(FrameError::Protocol("expected a text message".into()));
            };
            if text.len() > MAX_MESSAGE {
                return Err(FrameError::TooLarge);
            }
            let value = serde_json::from_str(&text)
                .map_err(|error| FrameError::Protocol(error.to_string()))?;
            json::decode_server(value).map_err(|error| match error {
                db::Error::StreamFrame(error) => error,
                other => FrameError::Protocol(other.to_string()),
            })
        })))
    }
}
