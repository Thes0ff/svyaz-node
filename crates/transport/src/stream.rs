//! [`QuicBiStream`]: a QUIC bidirectional stream exposed as a plain
//! `AsyncRead + AsyncWrite` byte pipe.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use quinn::{RecvStream, SendStream};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// One QUIC bidirectional stream, usable by `hyper`'s HTTP/1.1 server/client and
/// by `tokio-tungstenite`.
pub struct QuicBiStream {
    send: SendStream,
    recv: RecvStream,
}

impl QuicBiStream {
    pub fn new(send: SendStream, recv: RecvStream) -> Self {
        Self { send, recv }
    }

    pub fn into_parts(self) -> (SendStream, RecvStream) {
        (self.send, self.recv)
    }
}

impl std::fmt::Debug for QuicBiStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QuicBiStream")
            .field("send", &self.send.id())
            .field("recv", &self.recv.id())
            .finish()
    }
}

fn write_error(error: quinn::WriteError) -> io::Error {
    use quinn::WriteError;
    match error {
        WriteError::Stopped(code) => io::Error::new(
            io::ErrorKind::ConnectionAborted,
            format!("stream stopped: {code}"),
        ),
        WriteError::ConnectionLost(error) => {
            io::Error::new(io::ErrorKind::ConnectionAborted, error)
        }
        WriteError::ClosedStream => io::Error::new(io::ErrorKind::BrokenPipe, "closed stream"),
        WriteError::ZeroRttRejected => {
            io::Error::new(io::ErrorKind::ConnectionAborted, "0-RTT rejected")
        }
    }
}

impl AsyncRead for QuicBiStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.recv).poll_read(cx, buf)
    }
}

impl AsyncWrite for QuicBiStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.send)
            .poll_write(cx, buf)
            .map_err(write_error)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.send).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.send).poll_shutdown(cx)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.send).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        true
    }
}
