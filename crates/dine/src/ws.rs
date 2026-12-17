//! Sending and receiving on a tokio-websockets stream without futures-util.

use futures_core::Stream as _;
use futures_sink::Sink;
use std::future::poll_fn;
use std::pin::Pin;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_websockets::{Message, WebSocketStream};

/// Sends one message and flushes it.
pub async fn send<S: AsyncRead + AsyncWrite + Unpin>(
    ws: &mut WebSocketStream<S>,
    m: Message,
) -> anyhow::Result<()> {
    poll_fn(|cx| Pin::new(&mut *ws).poll_ready(cx)).await?;
    Pin::new(&mut *ws).start_send(m)?;
    poll_fn(|cx| Pin::new(&mut *ws).poll_flush(cx)).await?;
    Ok(())
}

/// The next message; None once the stream has ended.
pub async fn next<S: AsyncRead + AsyncWrite + Unpin>(
    ws: &mut WebSocketStream<S>,
) -> Option<Result<Message, tokio_websockets::Error>> {
    poll_fn(|cx| Pin::new(&mut *ws).poll_next(cx)).await
}

/// Sends a close frame and flushes it.
pub async fn close<S: AsyncRead + AsyncWrite + Unpin>(ws: &mut WebSocketStream<S>) {
    let _ = poll_fn(|cx| Pin::new(&mut *ws).poll_close(cx)).await;
}
