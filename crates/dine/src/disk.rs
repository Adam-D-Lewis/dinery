//! The disk dined's state and the sandboxes live on: when it counts as low
//! (a notice for the owner, `dine ls`, `dine doctor`), the floor no new or
//! grown sandbox may take it under (admission), and the biggest folders
//! on it, so the notice says where the space went.

use dine_proto::DirUse;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const MIB: u64 = 1024 * 1024;
/// Low below 10% free, but never asks for more than 20 GiB free.
const LOW_PCT: u64 = 10;
const LOW_MAX_MIB: u64 = 20 * 1024;
/// The floor: 5% free, never more than 10 GiB.
const FLOOR_PCT: u64 = 5;
const FLOOR_MAX_MIB: u64 = 10 * 1024;
/// Below this, a low disk may be told again.
const QUIET_MS: u64 = 3_600_000;
/// How many folders a notice names.
pub const BIGGEST: usize = 5;

fn env_mib(name: &str) -> Option<u64> {
    std::env::var(name).ok().and_then(|v| v.parse().ok())
}

/// Free space below this is low (`DINE_DISK_LOW_MIB` sets it).
pub fn low_below_mib(total_mib: u64) -> u64 {
    env_mib("DINE_DISK_LOW_MIB").unwrap_or((total_mib * LOW_PCT / 100).min(LOW_MAX_MIB))
}

/// No sandbox is made or grown when it would leave less than this free
/// (`DINE_DISK_FLOOR_MIB` sets it).
pub fn floor_mib(total_mib: u64) -> u64 {
    env_mib("DINE_DISK_FLOOR_MIB").unwrap_or((total_mib * FLOOR_PCT / 100).min(FLOOR_MAX_MIB))
}

/// Total and free MiB of the filesystem holding `path` (free as an
/// unprivileged user may use it).
pub fn space(path: &Path) -> Option<(u64, u64)> {
    let s = rustix::fs::statvfs(path).ok()?;
    let mib = |blocks: u64| blocks.saturating_mul(s.f_frsize) / MIB;
    Some((mib(s.f_blocks), mib(s.f_bavail)))
}

/// Whether to tell the owner: once when the disk turns low, then not again
/// until it recovered, nor within an hour.
#[derive(Debug, Default)]
pub struct Watch {
    told: bool,
    last_told_ms: Option<u64>,
}

impl Watch {
    pub fn observe(&mut self, low: bool, now_ms: u64) -> bool {
        if !low {
            self.told = false;
            return false;
        }
        let quiet = self
            .last_told_ms
            .is_some_and(|t| now_ms.saturating_sub(t) < QUIET_MS);
        if self.told || quiet {
            return false;
        }
        self.told = true;
        self.last_told_ms = Some(now_ms);
        true
    }
}

/// What a walk may cost: entries looked at and time.
#[derive(Debug, Clone, Copy)]
pub struct Budget {
    pub entries: u64,
    pub time: Duration,
}

impl Default for Budget {
    fn default() -> Budget {
        Budget {
            entries: 2_000_000,
            time: Duration::from_secs(30),
        }
    }
}

/// The biggest folders directly under each of `roots`, by the space their
/// files take on disk (sparse files count what they hold, a file with
/// several links once, in the first folder by name), staying on the roots' filesystems and never
/// following a link: each folder is opened by its handle and name, so a
/// folder swapped for a link mid-walk is not followed. Past `budget` the
/// walk stops and the sizes are what it saw: at least that.
pub fn biggest(roots: &[PathBuf], budget: Budget) -> Vec<DirUse> {
    use std::os::unix::fs::MetadataExt;
    let mut left = budget.entries;
    let deadline = Instant::now() + budget.time;
    let mut seen = std::collections::HashSet::new();
    let mut done = std::collections::HashSet::new();
    let mut out: Vec<DirUse> = Vec::new();
    for root in roots {
        let Ok(dev) = std::fs::symlink_metadata(root).map(|m| m.dev()) else {
            continue;
        };
        let Ok(children) = std::fs::read_dir(root) else {
            continue;
        };
        // In name order, not the order the filesystem lists them: a file
        // linked from two folders then always counts in the same one.
        let mut children: Vec<PathBuf> = children.flatten().map(|c| c.path()).collect();
        children.sort();
        for path in children {
            if left == 0 || Instant::now() > deadline {
                break;
            }
            // Another root is listed on its own, not inside this one.
            if roots.contains(&path) || !done.insert(path.clone()) {
                continue;
            }
            let Ok(m) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if !m.is_dir() || m.dev() != dev {
                continue;
            }
            let bytes = walk(&path, dev, &mut left, deadline, &mut seen);
            out.push(DirUse {
                path: path.to_string_lossy().into_owned(),
                mib: bytes / MIB,
            });
        }
    }
    out.sort_by(|a, b| b.mib.cmp(&a.mib).then_with(|| a.path.cmp(&b.path)));
    out.truncate(BIGGEST);
    out
}

/// What the files under `dir` take on disk, in MiB, never following a
/// link or leaving its filesystem: a sandbox's own folder.
pub fn used_mib(dir: &Path, budget: Budget) -> Option<u64> {
    used_bytes(dir, budget).map(|b| b / MIB)
}

/// `used_mib`, in bytes.
pub fn used_bytes(dir: &Path, budget: Budget) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    let dev = std::fs::symlink_metadata(dir).ok()?.dev();
    let mut left = budget.entries;
    let deadline = Instant::now() + budget.time;
    Some(walk(dir, dev, &mut left, deadline, &mut Default::default()))
}

fn walk(
    dir: &Path,
    dev: u64,
    left: &mut u64,
    deadline: Instant,
    seen: &mut std::collections::HashSet<(u64, u64)>,
) -> u64 {
    use rustix::fs::{AtFlags, CWD, Dir, Mode, OFlags, openat, statat};
    use std::ffi::CString;
    use std::rc::Rc;
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let Ok(top) = openat(CWD, dir, flags, Mode::empty()) else {
        return 0;
    };
    let mut total = 0u64;
    // Folders still to read: their parent's handle and their name.
    let mut stack: Vec<(Rc<rustix::fd::OwnedFd>, Option<CString>)> = vec![(Rc::new(top), None)];
    while let Some((parent, name)) = stack.pop() {
        let fd = match name {
            None => parent,
            Some(n) => match openat(&*parent, n.as_c_str(), flags, Mode::empty()) {
                Ok(fd) => Rc::new(fd),
                Err(_) => continue,
            },
        };
        let Ok(mut d) = Dir::read_from(&*fd) else {
            continue;
        };
        while let Some(Ok(e)) = d.read() {
            let name = e.file_name();
            if name == c"." || name == c".." {
                continue;
            }
            if *left == 0 || Instant::now() > deadline {
                return total;
            }
            *left -= 1;
            let Ok(st) = statat(&*fd, name, AtFlags::SYMLINK_NOFOLLOW) else {
                continue;
            };
            // `dev_t` is u64 on Linux and i32 on macOS; std's `dev()`, which
            // `dev` came from, widens it the same way.
            #[allow(clippy::unnecessary_cast)]
            let st_dev = st.st_dev as u64;
            if st.st_nlink > 1 && !seen.insert((st_dev, st.st_ino)) {
                continue;
            }
            total += (st.st_blocks as u64).saturating_mul(512);
            let is_dir = st.st_mode & 0o170000 == 0o040000;
            if is_dir && st_dev == dev {
                stack.push((fd.clone(), Some(name.to_owned())));
            }
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn low_is_ten_percent_free_but_never_more_than_twenty_gib() {
        // A full machine: 600 GB, 6 GB free.
        assert_eq!(low_below_mib(600 * 1024), 20 * 1024);
        // A 20 GB disk is low only below 2 GB, not always.
        assert_eq!(low_below_mib(20 * 1024), 2048);
        assert_eq!(floor_mib(600 * 1024), 10 * 1024);
        assert_eq!(floor_mib(20 * 1024), 1024);
    }

    #[test]
    fn a_low_disk_is_told_once_until_it_recovers_and_not_within_an_hour() {
        let mut w = Watch::default();
        assert!(!w.observe(false, 0));
        assert!(w.observe(true, 1_000));
        assert!(!w.observe(true, 2_000), "told twice");
        assert!(!w.observe(false, 3_000));
        assert!(!w.observe(true, 4_000), "again within the hour");
        assert!(!w.observe(false, 5_000));
        assert!(w.observe(true, 1_000 + QUIET_MS));
    }

    #[test]
    fn the_biggest_folders_are_named_by_what_they_hold() {
        let root = std::env::temp_dir().join(format!("dine-disk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (dir, mib) in [("cache", 3), ("work/deep/er", 5), ("small", 1)] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
            std::fs::write(root.join(dir).join("f"), vec![7u8; mib * MIB as usize]).unwrap();
        }
        // A sparse file takes nothing.
        let f = std::fs::File::create(root.join("small/sparse")).unwrap();
        f.set_len(1 << 30).unwrap();
        std::os::unix::fs::symlink("/", root.join("link")).unwrap();
        // A second link to work's file adds nothing.
        std::fs::hard_link(root.join("work/deep/er/f"), root.join("cache/again")).unwrap();
        let got = biggest(std::slice::from_ref(&root), Budget::default());
        let names: Vec<(String, u64)> = got
            .iter()
            .map(|d| (d.path.rsplit('/').next().unwrap().to_owned(), d.mib))
            .collect();
        // Folders are walked in name order, so a file with two links counts
        // in the first by name: cache holds its 3 MiB and work's 5.
        assert_eq!(
            names,
            [("cache".into(), 8), ("small".into(), 1), ("work".into(), 0)],
            "a hard link counted twice, a sparse file counted or a link followed"
        );
        // Out of budget: it stops, and says what it saw.
        let none = biggest(
            std::slice::from_ref(&root),
            Budget {
                entries: 0,
                time: Duration::from_secs(1),
            },
        );
        assert!(none.iter().all(|d| d.mib == 0), "{none:?}");
        let _ = std::fs::remove_dir_all(&root);
    }
}
