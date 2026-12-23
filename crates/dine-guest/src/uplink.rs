//! `dine-guest uplink`: dined runs it in each sandbox and holds its stdin
//! and stdout. It listens on `<run dir>/dined.sock`, where `dine` in the
//! sandbox connects, and carries each request up the pipe as a numbered
//! `Up` frame, and each `Down` reply back to the connection that asked.
//! It holds nothing secret: dined knows which sandbox asks from the pipe.

use dine_proto::Response;
use dine_proto::delegate::{Down, SandboxRequest, Up};
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How long one request may wait for dined's reply. Listing every machine
/// or booting on another one takes seconds, not minutes.
const REPLY_TIMEOUT: Duration = Duration::from_secs(300);

pub fn socket_path() -> PathBuf {
    crate::run_dir().join("dined.sock")
}

type Pending = Arc<Mutex<HashMap<u32, mpsc::Sender<Response>>>>;

/// Serves until dined closes the pipe, then removes the socket if it is
/// still this uplink's.
pub fn serve() -> io::Result<()> {
    let path = socket_path();
    let listener = crate::listen_private(&path)?;
    let ino = std::fs::metadata(&path)?.ino();
    let pending: Pending = Arc::default();
    let up = Arc::new(Mutex::new(io::stdout()));
    let next = Arc::new(AtomicU32::new(1));
    {
        let pending = pending.clone();
        std::thread::spawn(move || {
            for conn in listener.incoming().flatten() {
                let (pending, up, next) = (pending.clone(), up.clone(), next.clone());
                std::thread::spawn(move || {
                    let _ = answer(conn, &pending, &up, &next);
                });
            }
        });
    }
    // Replies from dined, until it goes away.
    let mut stdin = io::stdin().lock();
    while let Ok(d) = read_frame::<Down>(&mut stdin) {
        if let Some(tx) = pending.lock().unwrap().remove(&d.id) {
            let _ = tx.send(d.response);
        }
    }
    // A newer uplink may have taken the path over.
    if std::fs::metadata(&path).is_ok_and(|m| m.ino() == ino) {
        let _ = std::fs::remove_file(&path);
    }
    Ok(())
}

fn answer(
    mut conn: UnixStream,
    pending: &Pending,
    up: &Mutex<io::Stdout>,
    next: &AtomicU32,
) -> io::Result<()> {
    conn.set_read_timeout(Some(Duration::from_secs(30)))?;
    let request: SandboxRequest = read_frame(&mut conn)?;
    let id = next.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = mpsc::channel();
    pending.lock().unwrap().insert(id, tx);
    {
        let mut out = up.lock().unwrap();
        out.write_all(&dine_proto::frame::encode(&Up { id, request }))?;
        out.flush()?;
    }
    let response = rx.recv_timeout(REPLY_TIMEOUT).unwrap_or_else(|_| {
        pending.lock().unwrap().remove(&id);
        Response::Error {
            message: "dined did not answer in time".into(),
        }
    });
    conn.write_all(&dine_proto::frame::encode(&response))?;
    conn.flush()
}

/// Reads one length-prefixed JSON frame.
pub fn read_frame<T: serde::de::DeserializeOwned>(r: &mut impl Read) -> io::Result<T> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len)?;
    let len = u32::from_be_bytes(len) as usize;
    if len > dine_proto::frame::MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("frame of {len} bytes is too large"),
        ));
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)?;
    serde_json::from_slice(&body).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Sends one request to the uplink at `path` and reads the reply.
pub fn request(path: &Path, req: &SandboxRequest) -> io::Result<Response> {
    let mut s = UnixStream::connect(path)?;
    s.write_all(&dine_proto::frame::encode(req))?;
    s.flush()?;
    read_frame(&mut s)
}
