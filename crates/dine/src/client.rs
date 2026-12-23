//! Talks to dined. One stream per request.

use crate::wire::{read_frame, write_frame};
use dine_proto::term::{TermDecoder, TermFrame};
use dine_proto::{AgentId, AgentStatus, AttachHello, Request, Response};
use std::path::Path;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::UnixStream;

pub trait Stream: AsyncRead + AsyncWrite + Unpin + Send + 'static {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + 'static> Stream for T {}

pub struct Client {
    stream: Box<dyn Stream>,
    /// The CLI's: what it sends is signed with its device key when the
    /// control plane needs that (`device_key::sign_value`).
    cli: bool,
}

/// `e`, said as dined dropping the request when that is what it is: a
/// broken pipe before the request went, a reset or end of file before the
/// answer came (dined stopped or restarted meanwhile), all said alike. The
/// I/O error stays underneath, for a caller that tells them apart (an
/// older dined closes a request it does not know: `cli_resize`).
fn lost(e: anyhow::Error) -> anyhow::Error {
    use std::io::ErrorKind::{BrokenPipe, ConnectionAborted, ConnectionReset, UnexpectedEof};
    match e.downcast_ref::<std::io::Error>().map(std::io::Error::kind) {
        Some(BrokenPipe | ConnectionAborted | ConnectionReset | UnexpectedEof) => {
            e.context("dined closed the connection before it answered (it may be restarting)")
        }
        _ => e,
    }
}

impl Client {
    /// This machine's dined, or the machine `dine --on` aimed at.
    pub async fn connect(socket: &Path) -> anyhow::Result<Client> {
        if let Some(r) = crate::remote::get() {
            return Ok(Client {
                stream: r.stream().await?,
                cli: true,
            });
        }
        let s = UnixStream::connect(socket).await.map_err(|e| {
            anyhow::anyhow!(
                "cannot reach dined at {}: {e}. Is it running? Start it with `dine daemon`.",
                socket.display()
            )
        })?;
        Ok(Client {
            stream: Box::new(s),
            cli: true,
        })
    }

    /// This machine's dined, for dine's own checks of it (the deploy
    /// gate): what it sends is never signed with the CLI's device key, so
    /// a device key dine refuses (`device_key::load`) cannot fail them.
    /// dined answers it as any local client without a device key; it
    /// trusts it no more.
    pub async fn local(socket: &Path) -> anyhow::Result<Client> {
        let s = UnixStream::connect(socket)
            .await
            .map_err(|e| anyhow::anyhow!("cannot reach dined at {}: {e}", socket.display()))?;
        Ok(Client::from_stream(s))
    }

    pub fn from_stream(stream: impl Stream) -> Client {
        Client {
            stream: Box::new(stream),
            cli: false,
        }
    }

    /// `req`, signed when the CLI sends it and it needs that.
    async fn outgoing(cli: bool, req: serde_json::Value) -> anyhow::Result<serde_json::Value> {
        let mut req = req;
        if cli {
            // Boxed: signing asks dined which machine this is, through a
            // `Client` of its own.
            Box::pin(crate::device_key::sign_value(
                &crate::paths::Paths::from_env(),
                &mut req,
            ))
            .await?;
        }
        Ok(req)
    }

    /// The stream itself, for one that `raw` switched to its own frames.
    pub fn into_stream(self) -> Box<dyn Stream> {
        self.stream
    }

    /// A request already in JSON form, such as one a device signed.
    pub async fn request_value(mut self, req: &serde_json::Value) -> anyhow::Result<Response> {
        let req = Self::outgoing(self.cli, req.clone()).await?;
        let sent = match write_frame(&mut self.stream, &req).await {
            Ok(()) => read_frame(&mut self.stream).await,
            Err(e) => Err(e),
        };
        match sent {
            Ok(r) => Ok(r),
            Err(e) => Err(Self::failed(self.cli, e).await),
        }
    }

    /// `e`, a request that failed on its way: the machine `dine --on`
    /// aimed at refusing this device, when it did (`Remote::refusal`),
    /// else as `lost` says it.
    async fn failed(cli: bool, e: anyhow::Error) -> anyhow::Error {
        if cli
            && let Some(r) = crate::remote::get()
            && let Some(why) = r.refusal().await
        {
            return e.context(why);
        }
        lost(e)
    }

    pub async fn request(self, req: &Request) -> anyhow::Result<Response> {
        let v = serde_json::to_value(req)?;
        self.request_value(&v).await
    }

    pub async fn attach(
        mut self,
        agent: &AgentId,
        interactive: bool,
        cols: u16,
        rows: u16,
    ) -> anyhow::Result<Attached> {
        match self
            .request_keep(&Request::Attach {
                agent: agent.clone(),
            })
            .await?
        {
            Response::Ok => {}
            Response::Error { message } => anyhow::bail!(message),
            other => anyhow::bail!("unexpected reply {other:?}"),
        }
        let mut a = Attached {
            stream: self.stream,
            dec: TermDecoder::default(),
            status: None,
            exit: None,
        };
        a.send(TermFrame::Hello(AttachHello {
            interactive,
            cols,
            rows,
            activity: false,
            proofs: false,
            from: None,
        }))
        .await?;
        Ok(a)
    }

    /// Sends a request that switches the stream to raw bytes (`Tunnel`).
    pub async fn raw(&mut self, req: &Request) -> anyhow::Result<&mut Box<dyn Stream>> {
        match self.request_keep(req).await? {
            Response::Ok => Ok(&mut self.stream),
            Response::Error { message } => anyhow::bail!(message),
            other => anyhow::bail!("unexpected reply {other:?}"),
        }
    }

    /// A request whose stream goes on after its reply (`WorkPackStream`):
    /// the reply, and the stream.
    pub async fn request_then(
        mut self,
        req: &Request,
    ) -> anyhow::Result<(Response, Box<dyn Stream>)> {
        let r = self.request_keep(req).await?;
        Ok((r, self.stream))
    }

    /// `request_then` for a request already in JSON form.
    pub async fn request_value_then(
        mut self,
        req: &serde_json::Value,
    ) -> anyhow::Result<(Response, Box<dyn Stream>)> {
        let req = Self::outgoing(self.cli, req.clone()).await?;
        write_frame(&mut self.stream, &req).await?;
        let r = read_frame(&mut self.stream).await?;
        Ok((r, self.stream))
    }

    async fn request_keep(&mut self, req: &Request) -> anyhow::Result<Response> {
        let req = Self::outgoing(self.cli, serde_json::to_value(req)?).await?;
        write_frame(&mut self.stream, &req).await?;
        read_frame(&mut self.stream).await
    }
}

pub type StreamReader = tokio::io::ReadHalf<Box<dyn Stream>>;
pub type StreamWriter = tokio::io::WriteHalf<Box<dyn Stream>>;

pub struct Attached {
    stream: Box<dyn Stream>,
    dec: TermDecoder,
    pub status: Option<AgentStatus>,
    pub exit: Option<i32>,
}

impl Attached {
    pub async fn next_frame(&mut self) -> anyhow::Result<Option<TermFrame>> {
        let mut buf = [0u8; 32 * 1024];
        loop {
            if let Some(f) = self.dec.next_frame()? {
                match &f {
                    TermFrame::Status(s) => self.status = Some(*s),
                    TermFrame::Exit(c) => self.exit = Some(*c),
                    _ => {}
                }
                return Ok(Some(f));
            }
            let n = self.stream.read(&mut buf).await?;
            if n == 0 {
                return Ok(None);
            }
            self.dec.push(&buf[..n]);
        }
    }

    /// Next terminal output, recording status and exit frames on the way.
    pub async fn next_output(&mut self) -> anyhow::Result<Option<Vec<u8>>> {
        loop {
            match self.next_frame().await? {
                None => return Ok(None),
                Some(TermFrame::Data(d)) => return Ok(Some(d)),
                Some(_) => {}
            }
        }
    }

    pub async fn send(&mut self, f: TermFrame) -> anyhow::Result<()> {
        self.stream.write_all(&f.encode()).await?;
        self.stream.flush().await?;
        Ok(())
    }

    pub async fn send_input(&mut self, bytes: &[u8]) -> anyhow::Result<()> {
        self.send(TermFrame::Data(bytes.to_vec())).await
    }

    pub fn split(self) -> (StreamReader, StreamWriter, TermDecoder) {
        let (r, w) = tokio::io::split(self.stream);
        (r, w, self.dec)
    }
}

#[cfg(test)]
mod lost_tests {
    use super::*;

    /// A request dined drops (it stops, or restarts for an update) reads
    /// the same however the drop shows: before the request went (a broken
    /// pipe) or before the answer came (end of file, a reset). Before,
    /// each showed as its own OS error ("Broken pipe (os error 32)"), and
    /// a caller waiting out a restart could not tell it from a failure.
    #[tokio::test]
    async fn a_request_dined_drops_says_dined_closed_the_connection() {
        // Gone before the request is sent.
        let (mine, theirs) = tokio::io::duplex(64);
        drop(theirs);
        let e = Client::from_stream(mine)
            .request(&Request::Fleet)
            .await
            .unwrap_err();
        assert!(e.to_string().contains("dined closed the connection"), "{e}");
        // Gone after it read the request, before answering.
        let (mine, mut theirs) = tokio::io::duplex(64 * 1024);
        let dined = tokio::spawn(async move {
            let _: serde_json::Value = read_frame(&mut theirs).await.unwrap();
        });
        let e = Client::from_stream(mine)
            .request(&Request::Fleet)
            .await
            .unwrap_err();
        dined.await.unwrap();
        assert!(e.to_string().contains("dined closed the connection"), "{e}");
    }
}
