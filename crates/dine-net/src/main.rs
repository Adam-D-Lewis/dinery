//! `dine-net --fd N`: microsandbox's network engine for one gVisor
//! sandbox. dined starts it as an unprivileged user with the settings on
//! stdin (`dine_net::Settings`) and an `AF_PACKET` socket as descriptor N.

use std::io::Read;

/// The most dined sends on stdin.
const MAX_SETTINGS: u64 = 1 << 20;

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    // Nothing it starts may gain privileges; no other process of its user
    // (other sandboxes' dine-nets run as the same one) may read its memory
    // or descriptors, and no crash writes its memory to a core file.
    // SAFETY: plain prctl and setrlimit calls.
    unsafe {
        libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0);
        libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0);
        let none = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        libc::setrlimit(libc::RLIMIT_CORE, &none);
    }
    let args: Vec<String> = std::env::args().collect();
    let fd = match args.as_slice() {
        [_, flag, n] if flag == "--fd" => n.parse::<i32>().ok(),
        _ => None,
    };
    let Some(fd) = fd else {
        eprintln!("usage: dine-net --fd N, the settings on stdin");
        std::process::exit(2);
    };
    let mut text = String::new();
    if let Err(e) = std::io::stdin()
        .take(MAX_SETTINGS)
        .read_to_string(&mut text)
    {
        eprintln!("dine-net: reading the settings: {e}");
        std::process::exit(2);
    }
    let settings: dine_net::Settings = match serde_json::from_str(&text) {
        Ok(s) => s,
        // serde's message can quote the input, which holds values.
        Err(e) => {
            eprintln!(
                "dine-net: the settings are not valid (line {}, column {})",
                e.line(),
                e.column()
            );
            std::process::exit(2);
        }
    };
    drop(text);
    if let Err(e) = dine_net::run(settings, fd) {
        eprintln!("dine-net: {e}");
        std::process::exit(1);
    }
}
