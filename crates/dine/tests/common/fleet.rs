//! Two real dineds on one host, each with a stand-in msb: the first machine
//! of the fleet is its control plane, the other a worker. They reach each
//! other directly (`DINE_PEERS_FILE`), with no relay.

use super::fake::World;
use super::{Dine, udp_ports};
use std::path::{Path, PathBuf};

pub const RELAY: &str = "https://relay.example.invalid./";

/// Fields drop in order: the worker removes its sandboxes while the control
/// plane still answers. The other way round, each `dine rm` on the worker
/// waited 50 s for the stopped control plane.
pub struct Fleet {
    pub worker: World,
    pub cp: World,
    pub peers: PathBuf,
    pub keys: [iroh::PublicKey; 2],
}

impl Fleet {
    /// Tells both machines where the other listens now, after a restart.
    pub fn write_peers(&self) {
        let mut lines = String::new();
        for (k, m) in self.keys.iter().zip([&self.cp, &self.worker]) {
            for p in udp_ports(m.d.pid()) {
                lines.push_str(&format!("{k} 127.0.0.1:{p}\n"));
            }
        }
        std::fs::write(&self.peers, lines).unwrap();
    }
}

pub fn msb_env(msb: &Path, peers: &Path) -> Vec<(String, String)> {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake-msb.sh");
    vec![
        ("DINE_BACKEND".into(), "msb".into()),
        ("DINE_MSB".into(), script.display().to_string()),
        ("DINE_GUEST".into(), script.display().to_string()),
        ("FAKE_MSB".into(), msb.display().to_string()),
        ("MSB_HOME".into(), msb.display().to_string()),
        ("DINE_PEERS_FILE".into(), peers.display().to_string()),
    ]
}

/// Both machines' keys and one fleet log naming both, saved before either
/// starts; `prepare` may add old state to each data directory.
pub fn fleet_with(prepare_cp: impl FnOnce(&Path), prepare_worker: impl FnOnce(&Path)) -> Fleet {
    fleet_env(Vec::new(), prepare_cp, prepare_worker)
}

/// `fleet_with`, both dineds also given `env`.
pub fn fleet_env(
    env: Vec<(String, String)>,
    prepare_cp: impl FnOnce(&Path),
    prepare_worker: impl FnOnce(&Path),
) -> Fleet {
    fleet_of(env.clone(), env, false, prepare_cp, prepare_worker)
}

/// A fleet whose control plane runs in LAN-open mode (`Dine::start_activated`),
/// as the machine the app and the HTTPS proxy reach, each machine given
/// its own environment.
#[allow(dead_code)]
pub fn fleet_lan_open(cp_env: Vec<(String, String)>, worker_env: Vec<(String, String)>) -> Fleet {
    let mut cp_env = cp_env;
    cp_env.push(("DINE_LAN_ORIGINS".into(), super::ws::ORIGIN.into()));
    fleet_of(cp_env, worker_env, true, |_| {}, |_| {})
}

/// Two machines not in one fleet yet: each runs as the only machine of a
/// fleet of its own (and so as its own control plane), as a fresh install
/// does. With the control plane's key, to stand in for it while the worker
/// joins (an invite needs a relay, which tests have not).
#[allow(dead_code)]
pub fn not_joined_yet() -> (Fleet, iroh::SecretKey) {
    let ka = iroh::SecretKey::generate();
    let f = fleet_keys(
        Vec::new(),
        Vec::new(),
        false,
        |_| {},
        |_| {},
        ka.clone(),
        false,
    );
    (f, ka)
}

fn fleet_of(
    cp_env: Vec<(String, String)>,
    worker_env: Vec<(String, String)>,
    cp_lan_open: bool,
    prepare_cp: impl FnOnce(&Path),
    prepare_worker: impl FnOnce(&Path),
) -> Fleet {
    let ka = iroh::SecretKey::generate();
    fleet_keys(
        cp_env,
        worker_env,
        cp_lan_open,
        prepare_cp,
        prepare_worker,
        ka,
        true,
    )
}

fn fleet_keys(
    cp_env: Vec<(String, String)>,
    worker_env: Vec<(String, String)>,
    cp_lan_open: bool,
    prepare_cp: impl FnOnce(&Path),
    prepare_worker: impl FnOnce(&Path),
    ka: iroh::SecretKey,
    joined: bool,
) -> Fleet {
    let tag = format!("{}-{}", std::process::id(), super::unique());
    let peers = std::env::temp_dir().join(format!("dine-cp-peers-{tag}"));
    std::fs::write(&peers, "").unwrap();
    let kb = iroh::SecretKey::generate();
    let mut log = dine::fleet::Fleet::genesis(&ka, "cp", RELAY, 1);
    if joined {
        log.add_machine(&ka, kb.public(), "worker", RELAY, 2)
            .unwrap();
    }
    let alone = dine::fleet::Fleet::genesis(&kb, "worker", RELAY, 1);
    let seed = |home: &Path, key: &iroh::SecretKey| {
        let log = match joined || key.public() == ka.public() {
            true => &log,
            false => &alone,
        };
        let data = home.join("data");
        std::fs::create_dir_all(&data).unwrap();
        let hex: String = key.to_bytes().iter().map(|b| format!("{b:02x}")).collect();
        std::fs::write(data.join("identity"), hex).unwrap();
        std::fs::write(data.join("fleet.json"), serde_json::to_vec(log).unwrap()).unwrap();
    };
    let start = |name: &str,
                 key: &iroh::SecretKey,
                 env: &[(String, String)],
                 lan_open: bool,
                 prepare: Box<dyn FnOnce(&Path)>| {
        let msb_dir = super::TempDir::new(&format!("dine-cp-msb-{name}-{tag}"));
        let msb = msb_dir.0.clone();
        let mut vars = msb_env(&msb, &peers);
        vars.extend(env.iter().cloned());
        let fill = |h: &Path| {
            seed(h, key);
            prepare(&h.join("data"));
        };
        let d = match lan_open {
            true => Dine::start_activated(vars, fill),
            false => Dine::start_with(vars, fill),
        };
        World::of(d, msb_dir)
    };
    let cp = start("cp", &ka, &cp_env, cp_lan_open, Box::new(prepare_cp));
    let worker = start("worker", &kb, &worker_env, false, Box::new(prepare_worker));
    let f = Fleet {
        cp,
        worker,
        peers,
        keys: [ka.public(), kb.public()],
    };
    f.write_peers();
    f
}

impl Drop for Fleet {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.peers);
        let _ = std::fs::remove_dir_all(&self.cp.msb);
        let _ = std::fs::remove_dir_all(&self.worker.msb);
    }
}
