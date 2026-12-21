//! When each device of the fleet was last used (docs/api.md, `devices`).
//!
//! Every machine notes the last request of each device key that reaches
//! it, in memory: a map insert per request, never a write to disk. A
//! worker tells the control plane what it noted (`Request::DevicesUsed`)
//! once a period; the control plane keeps each device's latest and saves
//! them once a period, and when dined stops, to `FILE` in the data
//! directory. That file is new and of its own: no row of the database
//! and nothing an older build reads, so a build from before this ignores
//! it and the control plane's database is never changed by it. A revoked
//! device's record is dropped at once and never saved again.

use dine_proto::{DeviceUsed, LastUsed, Via};
use iroh::PublicKey;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

/// The control plane's record, in its data directory.
pub const FILE: &str = "device-use.json";

/// How often a worker tells and the control plane saves: every minute
/// (`DINE_DEVICE_USE_EVERY_MS` for tests).
pub fn every() -> Duration {
    std::env::var("DINE_DEVICE_USE_EVERY_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .map_or(Duration::from_secs(60), Duration::from_millis)
}

#[derive(Default)]
pub struct DeviceUse {
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    last: HashMap<PublicKey, LastUsed>,
    /// Noted since the worker last told, or since the last save.
    changed: HashSet<PublicKey>,
}

impl DeviceUse {
    /// The record saved at `path`, without the keys `keep` refuses (no
    /// longer devices of the fleet). Nothing when there is none, or it
    /// does not read: it is only ever a record of use.
    pub fn load(path: &Path, keep: impl Fn(&PublicKey) -> bool) -> DeviceUse {
        let saved: BTreeMap<String, LastUsed> = match std::fs::read(path) {
            Ok(b) => serde_json::from_slice(&b).unwrap_or_else(|e| {
                tracing::warn!("{} does not read, starting a new one: {e}", path.display());
                BTreeMap::new()
            }),
            Err(_) => BTreeMap::new(),
        };
        let last = saved
            .into_iter()
            .filter_map(|(k, u)| Some((k.parse::<PublicKey>().ok()?, u)))
            .filter(|(k, _)| keep(k))
            .collect();
        DeviceUse {
            inner: Mutex::new(Inner {
                last,
                changed: HashSet::new(),
            }),
        }
    }

    /// Notes a request by `key`, unless one noted already is as recent.
    pub fn note(&self, key: PublicKey, used: LastUsed) {
        let mut i = self.inner.lock().unwrap();
        if i.last.get(&key).is_some_and(|u| u.at_ms >= used.at_ms) {
            return;
        }
        i.last.insert(key, used);
        i.changed.insert(key);
    }

    /// `key`'s last request noted here.
    pub fn last(&self, key: &PublicKey) -> Option<LastUsed> {
        self.inner.lock().unwrap().last.get(key).cloned()
    }

    /// On a worker: what was noted since it last told, now marked told.
    /// `untold` puts them back when telling failed.
    pub fn take_changed(&self) -> Vec<DeviceUsed> {
        let mut i = self.inner.lock().unwrap();
        let keys: Vec<PublicKey> = i.changed.drain().collect();
        keys.into_iter()
            .filter_map(|k| {
                Some(DeviceUsed {
                    key: k.to_string(),
                    last: i.last.get(&k)?.clone(),
                })
            })
            .collect()
    }

    /// Marks `used` (from `take_changed`) as still to tell.
    pub fn untold(&self, used: &[DeviceUsed]) {
        let mut i = self.inner.lock().unwrap();
        for u in used {
            if let Ok(k) = u.key.parse() {
                i.changed.insert(k);
            }
        }
    }

    /// Drops the records of the keys `keep` refuses (devices revoked).
    /// Returns whether any went.
    fn prune_locked(i: &mut Inner, keep: impl Fn(&PublicKey) -> bool) -> bool {
        let held = i.last.len();
        i.last.retain(|k, _| keep(k));
        i.changed.retain(|k| keep(k));
        i.last.len() != held
    }

    /// Drops the records of the keys `keep` refuses (devices revoked).
    pub fn prune(&self, keep: impl Fn(&PublicKey) -> bool) {
        DeviceUse::prune_locked(&mut self.inner.lock().unwrap(), keep);
    }

    /// On the control plane: drops the records `keep` refuses, then
    /// writes the record to `path` if anything changed since the last save.
    pub fn save(&self, path: &Path, keep: impl Fn(&PublicKey) -> bool) -> std::io::Result<()> {
        let mut i = self.inner.lock().unwrap();
        let pruned = DeviceUse::prune_locked(&mut i, keep);
        if i.changed.is_empty() && !pruned {
            return Ok(());
        }
        let all: BTreeMap<String, &LastUsed> =
            i.last.iter().map(|(k, u)| (k.to_string(), u)).collect();
        let json = serde_json::to_vec_pretty(&all).expect("serializes");
        crate::fsutil::write_private(path, &json)?;
        i.changed.clear();
        Ok(())
    }
}

/// How the connection `conn` reaches this machine now: through a relay,
/// or directly from a private or a public address.
pub fn via(conn: &iroh::endpoint::Connection) -> Via {
    let paths = conn.paths();
    let path = paths
        .iter()
        .find(|p| p.is_selected())
        .or_else(|| paths.iter().next());
    match path.as_ref().map(|p| p.remote_addr()) {
        Some(iroh::TransportAddr::Ip(a)) if crate::exposure::is_local(a.ip()) => Via::Lan,
        Some(iroh::TransportAddr::Ip(_)) => Via::Direct,
        _ => Via::Relay,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn used(at_ms: u64, machine: &str) -> LastUsed {
        LastUsed {
            at_ms,
            machine: machine.into(),
            via: Via::Relay,
        }
    }

    #[test]
    fn an_older_note_never_replaces_a_newer_one() {
        let d = DeviceUse::default();
        let k = iroh::SecretKey::generate().public();
        d.note(k, used(20, "m1"));
        d.note(k, used(10, "m2"));
        assert_eq!(d.last(&k), Some(used(20, "m1")));
        d.note(k, used(30, "m2"));
        assert_eq!(d.last(&k), Some(used(30, "m2")));
    }

    #[test]
    fn a_worker_tells_each_change_once_and_again_after_a_failure() {
        let d = DeviceUse::default();
        let k = iroh::SecretKey::generate().public();
        d.note(k, used(10, "m1"));
        let told = d.take_changed();
        assert_eq!(told.len(), 1);
        assert!(d.take_changed().is_empty());
        d.untold(&told);
        assert_eq!(d.take_changed(), told);
    }

    #[test]
    fn the_record_is_saved_only_when_changed_and_without_keys_no_longer_kept() {
        let dir = std::env::temp_dir().join(format!("dine-device-use-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(FILE);
        let (a, b) = (
            iroh::SecretKey::generate().public(),
            iroh::SecretKey::generate().public(),
        );
        let d = DeviceUse::default();
        d.save(&path, |_| true).unwrap();
        assert!(!path.exists(), "saved with nothing noted");
        d.note(a, used(10, "m1"));
        d.note(b, used(11, "m1"));
        d.save(&path, |k| *k != b).unwrap();
        let back = DeviceUse::load(&path, |_| true);
        assert_eq!(back.last(&a), Some(used(10, "m1")));
        assert_eq!(back.last(&b), None);
        // Revoked since, nothing else changed: saved again without it.
        d.save(&path, |k| *k != a && *k != b).unwrap();
        assert_eq!(DeviceUse::load(&path, |_| true).last(&a), None);
        let _ = std::fs::remove_dir_all(dir);
    }
}
