//! Who let which device into the fleet (docs/pairing.md). The fleet log
//! records only the control plane, which signs every `AddClient`, so the
//! control plane keeps, for each device let in by someone's approval, the
//! device that approval came through and the person who gave it. When the
//! approving device leaves the fleet (revoked anywhere), or the person is
//! no longer listed as an owner, the devices they let in leave too, and so
//! on down the chain: a stolen phone's or a removed owner's additions go
//! with them.

use iroh::PublicKey;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

/// Whose say let a device in: the device it came through (a device, or a
/// sign-in gateway), and the person signed in there, when one was.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approver {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<PublicKey>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub person: Option<String>,
}

/// On disk: `[device, approving device]` as before people were recorded,
/// or `{device, by}`.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Entry {
    Old(String, String),
    New { device: PublicKey, by: Approver },
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PairedBy {
    by: BTreeMap<PublicKey, Approver>,
}

/// The control plane's database document that holds the record, so it
/// moves with the control plane's state.
pub const DOC: &str = "paired-by";

impl PairedBy {
    pub fn load(path: &Path) -> PairedBy {
        let list: Vec<Entry> = std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        PairedBy::from_list(list)
    }

    /// The record as `to_json` wrote it, from a database document.
    pub fn from_value(v: serde_json::Value) -> PairedBy {
        PairedBy::from_list(serde_json::from_value(v).unwrap_or_default())
    }

    fn from_list(list: Vec<Entry>) -> PairedBy {
        PairedBy {
            by: list
                .into_iter()
                .filter_map(|e| match e {
                    Entry::Old(d, a) => Some((
                        d.parse().ok()?,
                        Approver {
                            device: Some(a.parse().ok()?),
                            person: None,
                        },
                    )),
                    Entry::New { device, by } => Some((device, by)),
                })
                .collect(),
        }
    }

    pub fn to_json(&self) -> Vec<u8> {
        let list: Vec<Entry> = self
            .by
            .iter()
            .map(|(d, a)| Entry::New {
                device: *d,
                by: a.clone(),
            })
            .collect();
        serde_json::to_vec(&list).expect("serializes")
    }

    /// `device` was let in on `approver`'s say. Nothing is kept for an
    /// approval with neither a device nor a person (the owner at the
    /// control plane).
    pub fn record(&mut self, device: PublicKey, approver: Approver) {
        if approver.device.is_some() || approver.person.is_some() {
            self.by.insert(device, approver);
        }
    }

    /// Who let `device` in, when someone's approval did.
    pub fn approver(&self, device: &PublicKey) -> Option<&Approver> {
        self.by.get(device)
    }

    /// Devices still in the fleet whose approving device is not, or whose
    /// approving person is no longer an owner (`owner`): they must be
    /// revoked. Call again after revoking them, for the next link of a
    /// chain.
    pub fn orphans(
        &self,
        member: impl Fn(&PublicKey) -> bool,
        owner: impl Fn(&str) -> bool,
    ) -> Vec<PublicKey> {
        self.by
            .iter()
            .filter(|(d, a)| {
                member(d)
                    && (a.device.is_some_and(|k| !member(&k))
                        || a.person.as_deref().is_some_and(|p| !owner(p)))
            })
            .map(|(d, _)| *d)
            .collect()
    }

    /// Forgets devices that left the fleet, whatever made them leave.
    pub fn forget_gone(&mut self, member: impl Fn(&PublicKey) -> bool) {
        self.by.retain(|d, _| member(d));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iroh::SecretKey;
    use std::collections::BTreeSet;

    fn k() -> PublicKey {
        SecretKey::generate().public()
    }

    fn by(device: PublicKey) -> Approver {
        Approver {
            device: Some(device),
            person: None,
        }
    }

    /// A person no longer an owner takes what they let in along, whichever
    /// device it came through.
    #[test]
    fn a_person_no_longer_an_owner_takes_what_they_let_in() {
        let (gateway, laptop) = (k(), k());
        let mut p = PairedBy::default();
        p.record(
            laptop,
            Approver {
                device: Some(gateway),
                person: Some("bob@example.com".into()),
            },
        );
        let members: BTreeSet<PublicKey> = [gateway, laptop].into();
        assert!(p.orphans(|x| members.contains(x), |_| true).is_empty());
        assert_eq!(
            p.orphans(|x| members.contains(x), |e| e != "bob@example.com"),
            vec![laptop]
        );
    }

    #[test]
    fn a_record_from_before_people_were_kept_still_loads() {
        let (phone, tablet) = (k(), k());
        let path = std::env::temp_dir().join(format!("paired-old-{}.json", std::process::id()));
        std::fs::write(&path, format!("[[\"{tablet}\",\"{phone}\"]]")).unwrap();
        let p = PairedBy::load(&path);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(p.approver(&tablet), Some(&by(phone)));
    }

    #[test]
    fn revoking_an_approver_takes_the_chain_it_let_in() {
        let (phone, tablet, laptop, desk) = (k(), k(), k(), k());
        let mut p = PairedBy::default();
        p.record(tablet, by(phone));
        p.record(laptop, by(tablet));
        let mut members: BTreeSet<PublicKey> = [phone, tablet, laptop, desk].into();
        let orphans =
            |p: &PairedBy, m: &BTreeSet<PublicKey>| p.orphans(|x| m.contains(x), |_| true);
        assert!(orphans(&p, &members).is_empty());

        members.remove(&phone);
        assert_eq!(orphans(&p, &members), vec![tablet]);
        members.remove(&tablet);
        assert_eq!(orphans(&p, &members), vec![laptop]);
        members.remove(&laptop);
        assert!(orphans(&p, &members).is_empty());
        assert!(
            members.contains(&desk),
            "a device nobody's approval let in stays"
        );
    }

    #[test]
    fn the_record_survives_a_restart_and_drops_what_left() {
        let (phone, tablet) = (k(), k());
        let mut p = PairedBy::default();
        p.record(tablet, by(phone));
        let path = std::env::temp_dir().join(format!("paired-by-{}.json", std::process::id()));
        std::fs::write(&path, p.to_json()).unwrap();
        let mut back = PairedBy::load(&path);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(back, p);
        assert_eq!(back.approver(&tablet), Some(&by(phone)));
        back.forget_gone(|_| false);
        assert_eq!(back, PairedBy::default());
        assert_eq!(
            PairedBy::load(Path::new("/nonexistent/x.json")),
            PairedBy::default()
        );
    }
}
