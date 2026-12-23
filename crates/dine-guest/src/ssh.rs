//! SSH from inside the sandbox, made by dined. `ssh` here is dine-guest
//! under that name: it sends its arguments and its input up the SSH relay,
//! and prints what comes back. dined makes the connection on the host with
//! the key it holds, so nothing secret ever passes through here: not the
//! key, not a signature, not the session's keys.
//!
//! `dine-guest ssh-relay` is held open by dined while the sandbox has SSH
//! keys granted. It listens on `<run dir>/ssh.sock` and carries each
//! `ssh`'s frames up the pipe, numbered, and dined's answers back down.

use dine_proto::frame::encode;
use dine_proto::ssh::{SshDown, SshUp};
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

pub fn socket_path() -> PathBuf {
    crate::run_dir().join("ssh.sock")
}

fn b64(b: &[u8]) -> String {
    data_encoding::BASE64.encode(b)
}

fn unb64(s: &str) -> Vec<u8> {
    data_encoding::BASE64
        .decode(s.as_bytes())
        .unwrap_or_default()
}

type Conns = Arc<Mutex<HashMap<u32, UnixStream>>>;

/// Serves until dined closes the pipe. Then every `ssh` it carried ends.
pub fn relay() -> io::Result<()> {
    let path = socket_path();
    let listener = crate::listen_private(&path)?;
    let ino = std::fs::metadata(&path)?.ino();
    let conns: Conns = Arc::default();
    let up = Arc::new(Mutex::new(io::stdout()));
    let next = Arc::new(AtomicU32::new(1));
    {
        let conns = conns.clone();
        std::thread::spawn(move || {
            for c in listener.incoming().flatten() {
                let id = next.fetch_add(1, Ordering::Relaxed);
                let Ok(writer) = c.try_clone() else { continue };
                conns.lock().unwrap().insert(id, writer);
                let (conns, up) = (conns.clone(), up.clone());
                std::thread::spawn(move || {
                    let _ = carry_up(c, id, &up);
                    let mut out = up.lock().unwrap();
                    let _ = out.write_all(&encode(&SshUp::Close { conn: id }));
                    let _ = out.flush();
                    drop(out);
                    conns.lock().unwrap().remove(&id);
                });
            }
        });
    }
    let mut stdin = io::stdin().lock();
    while let Ok(d) = crate::uplink::read_frame::<SshDown>(&mut stdin) {
        let id = d.conn();
        let exit = matches!(d, SshDown::Exit { .. });
        let mut map = conns.lock().unwrap();
        if let Some(c) = map.get_mut(&id)
            && (c.write_all(&encode(&d)).is_err() || exit)
        {
            let _ = c.shutdown(std::net::Shutdown::Both);
            map.remove(&id);
        }
    }
    for c in conns.lock().unwrap().values() {
        let _ = c.shutdown(std::net::Shutdown::Both);
    }
    if std::fs::metadata(&path).is_ok_and(|m| m.ino() == ino) {
        let _ = std::fs::remove_file(&path);
    }
    Ok(())
}

/// One `ssh`'s frames, renumbered as login `id`.
fn carry_up(mut c: UnixStream, id: u32, up: &Mutex<io::Stdout>) -> io::Result<()> {
    loop {
        let mut f: SshUp = crate::uplink::read_frame(&mut c)?;
        match &mut f {
            SshUp::Open { conn, .. }
            | SshUp::Stdin { conn, .. }
            | SshUp::Eof { conn }
            | SshUp::Close { conn } => *conn = id,
        }
        let mut out = up.lock().unwrap();
        out.write_all(&encode(&f))?;
        out.flush()?;
    }
}

/// `ssh ARGS...` in the sandbox. Returns the remote command's exit code.
pub fn shim(args: &[String]) -> i32 {
    let Ok(mut s) = UnixStream::connect(socket_path()) else {
        eprintln!(
            "ssh: this sandbox has no SSH key granted. Grant one to it in the dine app (Access), or with dine cred grant"
        );
        return 255;
    };
    use std::io::IsTerminal;
    let tty = io::stdin().is_terminal();
    // A flag cluster with t (-t, -tt, -qt), not the value of -o, -p or -l.
    let wants_tty = args.iter().take_while(|a| a.starts_with('-')).any(|a| {
        !a.starts_with("--")
            && !a.starts_with("-o")
            && !a.starts_with("-p")
            && !a.starts_with("-l")
            && a.contains('t')
    });
    let open = SshUp::Open {
        conn: 0,
        args: args.to_vec(),
        tty,
    };
    if s.write_all(&encode(&open)).is_err() {
        return 255;
    }
    let raw = (tty && wants_tty).then(raw_mode).flatten();
    if let Ok(mut w) = s.try_clone() {
        std::thread::spawn(move || {
            let mut stdin = io::stdin();
            let mut buf = vec![0u8; 32 * 1024];
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) | Err(_) => {
                        let _ = w.write_all(&encode(&SshUp::Eof { conn: 0 }));
                        return;
                    }
                    Ok(n) => {
                        let f = SshUp::Stdin {
                            conn: 0,
                            data: b64(&buf[..n]),
                        };
                        if w.write_all(&encode(&f)).is_err() {
                            return;
                        }
                    }
                }
            }
        });
    }
    let code = loop {
        match crate::uplink::read_frame::<SshDown>(&mut s) {
            Ok(SshDown::Stdout { data, .. }) => {
                let mut o = io::stdout();
                let _ = o.write_all(&unb64(&data));
                let _ = o.flush();
            }
            Ok(SshDown::Stderr { data, .. }) => {
                let _ = io::stderr().write_all(&unb64(&data));
            }
            Ok(SshDown::Exit { code, .. }) => break code,
            Err(_) => {
                eprintln!("ssh: dined closed the connection");
                break 255;
            }
        }
    };
    if let Some(orig) = raw {
        let _ =
            rustix::termios::tcsetattr(io::stdin(), rustix::termios::OptionalActions::Now, &orig);
    }
    code
}

/// Puts the terminal in raw mode for a remote terminal; the old settings.
fn raw_mode() -> Option<rustix::termios::Termios> {
    let orig = rustix::termios::tcgetattr(io::stdin()).ok()?;
    let mut raw = orig.clone();
    raw.make_raw();
    rustix::termios::tcsetattr(io::stdin(), rustix::termios::OptionalActions::Now, &raw).ok()?;
    Some(orig)
}
