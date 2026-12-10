use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::BytesMut;
use futures::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};

/// Default maximum frame length matching `LengthDelimitedCodec::new()` (8 MiB).
pub const DEFAULT_MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;
const READ_CHUNK_BYTES: usize = 8 * 1024;

/// Cancel-safe 4-byte big-endian length-delimited frame reader over a
/// `futures::io::AsyncRead` stream. Bytes already read from the stream stay in
/// `read_buf` if `next_frame` is dropped mid-frame inside a `select!`.
pub struct FrameReader<R> {
    reader: R,
    read_buf: BytesMut,
    scratch: Box<[u8]>,
}

impl<R> FrameReader<R> {
    pub fn new(reader: R) -> Self {
        Self {
            reader,
            read_buf: BytesMut::new(),
            scratch: vec![0u8; READ_CHUNK_BYTES].into_boxed_slice(),
        }
    }

    pub fn into_inner(self) -> R {
        self.reader
    }
}

impl<R> FrameReader<R>
where
    R: AsyncRead + Unpin,
{
    /// Reads one 4-byte big-endian length-prefixed frame, returning `Ok(None)`
    /// on a clean EOF at a frame boundary and an error on a truncated
    /// header/body or a frame larger than `max_bytes`.
    pub async fn next_frame(&mut self, max_bytes: usize) -> io::Result<Option<BytesMut>> {
        loop {
            if self.read_buf.len() >= 4 {
                let length = u32::from_be_bytes([
                    self.read_buf[0],
                    self.read_buf[1],
                    self.read_buf[2],
                    self.read_buf[3],
                ]) as usize;
                if length > max_bytes {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("frame length {length} exceeds maximum {max_bytes}"),
                    ));
                }
                let total = 4usize.checked_add(length).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "frame length overflow")
                })?;
                if self.read_buf.len() >= total {
                    let mut frame = self.read_buf.split_to(total);
                    let _ = frame.split_to(4);
                    return Ok(Some(frame));
                }
            }

            let read = self.reader.read(&mut self.scratch).await?;
            if read == 0 {
                if self.read_buf.is_empty() {
                    return Ok(None);
                }
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated length-delimited frame",
                ));
            }
            self.read_buf.extend_from_slice(&self.scratch[..read]);
        }
    }
}

/// A thin 4-byte big-endian length-delimited frame reader/writer over any
/// `futures::io` stream.
pub struct FrameStream<S> {
    inner: FrameReader<S>,
    max_bytes: usize,
}

impl<S> FrameStream<S> {
    pub fn new(inner: S, max_bytes: usize) -> Self {
        Self {
            inner: FrameReader::new(inner),
            max_bytes,
        }
    }

    pub fn with_default_max(inner: S) -> Self {
        Self::new(inner, DEFAULT_MAX_FRAME_BYTES)
    }

    pub fn into_inner(self) -> S {
        self.inner.into_inner()
    }
}

impl<S> FrameStream<S>
where
    S: AsyncRead + Unpin,
{
    pub async fn next(&mut self) -> Option<io::Result<BytesMut>> {
        self.inner.next_frame(self.max_bytes).await.transpose()
    }
}

impl<S> FrameStream<S>
where
    S: AsyncWrite + Unpin,
{
    pub async fn send(&mut self, payload: impl AsRef<[u8]>) -> io::Result<()> {
        write_frame(&mut self.inner.reader, payload.as_ref(), self.max_bytes).await
    }

    pub async fn close(&mut self) -> io::Result<()> {
        self.inner.reader.close().await
    }
}

/// Combines a separate reader and writer into one `AsyncRead + AsyncWrite`
/// stream.
pub struct JoinStream<R, W> {
    reader: R,
    writer: W,
}

impl<R, W> JoinStream<R, W> {
    pub fn new(reader: R, writer: W) -> Self {
        Self { reader, writer }
    }
}

impl<R, W> AsyncRead for JoinStream<R, W>
where
    R: AsyncRead + Unpin,
    W: Unpin,
{
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.reader).poll_read(cx, buf)
    }
}

impl<R, W> AsyncWrite for JoinStream<R, W>
where
    R: Unpin,
    W: AsyncWrite + Unpin,
{
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.writer).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.writer).poll_flush(cx)
    }

    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.writer).poll_close(cx)
    }
}

/// Writes one 4-byte big-endian length-prefixed frame and flushes `writer`.
pub async fn write_frame<W>(writer: &mut W, payload: &[u8], max_bytes: usize) -> io::Result<()>
where
    W: AsyncWrite + Unpin,
{
    if payload.len() > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("frame length {} exceeds maximum {max_bytes}", payload.len()),
        ));
    }
    let length = u32::try_from(payload.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "frame exceeds u32::MAX"))?;
    writer.write_all(&length.to_be_bytes()).await?;
    writer.write_all(payload).await?;
    writer.flush().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[nuclei::test]
    async fn split_frame_interrupted_by_select_decodes_intact() {
        let (mut writer, reader_io) = nuclei::io::duplex(64);
        let mut reader = FrameReader::new(reader_io);
        let (interrupt_tx, mut interrupt_rx) = nuclei::sync::mpsc::channel::<u8>(4);

        let payload = b"hello cancel-safe ipc frame";
        let mut wire = Vec::with_capacity(4 + payload.len());
        wire.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        wire.extend_from_slice(payload);

        // Deliver header split across two chunks and payload split across two chunks,
        // firing an unrelated select! branch between each chunk.
        let chunks = [&wire[..2], &wire[2..7], &wire[7..15], &wire[15..]];
        let mut next_chunk = 0usize;
        let mut interruptions = 0usize;

        writer.write_all(chunks[next_chunk]).await.unwrap();
        writer.flush().await.unwrap();
        next_chunk += 1;
        interrupt_tx.send(1).await.unwrap();

        let decoded = loop {
            nuclei::select! {
                biased;
                Some(_) = interrupt_rx.recv() => {
                    interruptions += 1;
                    if next_chunk < chunks.len() {
                        writer.write_all(chunks[next_chunk]).await.unwrap();
                        writer.flush().await.unwrap();
                        next_chunk += 1;
                        if next_chunk < chunks.len() {
                            interrupt_tx.send(1).await.unwrap();
                        }
                    }
                }
                frame = reader.next_frame(1024) => {
                    break frame.unwrap().unwrap();
                }
            }
        };

        assert_eq!(interruptions, 3);
        assert_eq!(&decoded[..], payload);
    }

    #[nuclei::test]
    async fn oversized_frame_is_rejected_without_reading_body() {
        let (mut writer, reader_io) = nuclei::io::duplex(64);
        let mut reader = FrameReader::new(reader_io);
        writer.write_all(&u32::MAX.to_be_bytes()).await.unwrap();
        writer.flush().await.unwrap();

        let error = reader.next_frame(1024).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }
}
