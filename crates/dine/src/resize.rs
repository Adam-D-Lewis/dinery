//! Resizing a sandbox: what a change would do (live, restart, next start),
//! worked out before anything changes, and how much room the machine has.
//!
//! What microsandbox allows is in docs/resize.md: CPUs and memory change
//! live up to the maxima a VM booted with, a root disk grows live and never
//! shrinks. dined boots every VM with the whole machine as its maxima, so
//! after the first boot every CPU and memory change is live.

use crate::sandbox::{Host, Kind};
use dine_proto::{Capacity, Resize, ResizeHow, ResizePlan, Resources, SandboxState};
use std::path::Path;

/// The fewest MiB a sandbox may have, as `policy::apply` allows.
pub const MIN_MEMORY_MIB: u32 = 256;
/// microsandbox plugs memory in blocks of this size and rounds a target up
/// to whole blocks, so dined accepts only whole blocks.
const BLOCK_MIB: u32 = 128;
/// The live-shrink floor rounds up to this, a step the app's slider takes.
const MEMORY_STEP_MIB: u32 = 256;
/// Kept free above what programs use when memory shrinks live, so the
/// guest's page cache and new allocations have room.
const SHRINK_MARGIN_MIB: u32 = 128;

/// Everything `plan` needs to know about one sandbox and its machine.
#[derive(Debug, Clone)]
pub struct Facts<'a> {
    pub machine: &'a str,
    pub host: Host,
    pub kind: Kind,
    pub state: SandboxState,
    pub current: Resources,
    /// The CPUs and MiB the running VM can reach without a restart.
    pub boot_max: Option<(u32, u32)>,
    /// Memory in use inside the running sandbox.
    pub memory_used_mib: Option<u32>,
    pub capacity: Capacity,
}

/// What `r` would do to the sandbox `f` describes.
pub fn plan(f: &Facts, r: &Resize) -> ResizePlan {
    let target = Resources {
        cpus: r.cpus.unwrap_or(f.current.cpus),
        memory_mib: r.memory_mib.unwrap_or(f.current.memory_mib),
        disk_mib: r.disk_mib.or(f.current.disk_mib),
    };
    let c = &f.capacity;
    let promise_room = c.memory_limit_mib.saturating_sub(c.others_memory_mib);
    // Memory this sandbox could actually be backed with this moment.
    let free_room = f.current.memory_mib.saturating_add(c.memory_free_mib);
    let room = promise_room.min(free_room);
    let how = how(f, &target);
    // Shrinking live below what programs use makes the guest kill them.
    let floor = match (how, f.memory_used_mib) {
        (ResizeHow::Live | ResizeHow::Unchanged, Some(used)) => {
            round_up(used + SHRINK_MARGIN_MIB, MEMORY_STEP_MIB).min(f.current.memory_mib)
        }
        _ => MIN_MEMORY_MIB,
    };
    let min = Resources {
        cpus: 1,
        memory_mib: floor.max(MIN_MEMORY_MIB),
        disk_mib: f.current.disk_mib,
    };
    let max = Resources {
        cpus: c
            .cpus
            .min(c.cpus_limit.saturating_sub(c.others_cpus))
            .max(f.current.cpus)
            .max(1),
        memory_mib: room.max(f.current.memory_mib),
        disk_mib: f.current.disk_mib.map(|d| {
            let room = c.disk_free_mib.saturating_sub(c.disk_floor_mib);
            u32::try_from(u64::from(d) + room).unwrap_or(u32::MAX)
        }),
    };
    let refused = refusal(f, r, &target, (promise_room, free_room), floor, how);
    let warnings = match refused {
        Some(_) => vec![],
        None => warnings(f, &target),
    };
    let why = match (&refused, how) {
        (None, ResizeHow::Restart) => Some(restart_reason(f)),
        _ => None,
    };
    ResizePlan {
        current: f.current,
        target,
        how,
        why,
        refused,
        warnings,
        capacity: f.capacity,
        min,
        max,
        memory_used_mib: f.memory_used_mib,
        live_max: match (f.state, f.boot_max) {
            (SandboxState::Running, Some((cpus, memory_mib))) => Some(Resources {
                cpus,
                memory_mib,
                disk_mib: None,
            }),
            _ => None,
        },
    }
}

fn how(f: &Facts, t: &Resources) -> ResizeHow {
    if *t == f.current {
        return ResizeHow::Unchanged;
    }
    if f.state == SandboxState::Stopped {
        return ResizeHow::NextStart;
    }
    let (cpus, mem) = (
        t.cpus != f.current.cpus,
        t.memory_mib != f.current.memory_mib,
    );
    match (f.kind, f.boot_max) {
        (Kind::Gvisor, _) if cpus || mem => ResizeHow::Restart,
        (Kind::Gvisor, _) => ResizeHow::Live,
        (Kind::Msb, Some((max_cpus, max_mem))) if t.cpus <= max_cpus && t.memory_mib <= max_mem => {
            ResizeHow::Live
        }
        (Kind::Msb, _) if cpus || mem => ResizeHow::Restart,
        // Only the disk changes, and it grows live.
        (Kind::Msb, _) => ResizeHow::Live,
        // Refused (`refusal`).
        (Kind::Sprite, _) => ResizeHow::NextStart,
    }
}

fn refusal(
    f: &Facts,
    r: &Resize,
    t: &Resources,
    (promise_room, free_room): (u32, u32),
    floor: u32,
    how: ResizeHow,
) -> Option<String> {
    let c = &f.capacity;
    let m = f.machine;
    if f.kind == Kind::Sprite && how != ResizeHow::Unchanged {
        return Some(
            "A Sprite's size cannot change yet; make a new one with the size you want.".into(),
        );
    }
    match f.state {
        SandboxState::Creating => {
            return Some("It is still being created; resize it once it runs.".into());
        }
        SandboxState::Restarting => {
            return Some("It is restarting; resize it once it runs again.".into());
        }
        SandboxState::Failed => {
            return Some("It failed; start it again before resizing it.".into());
        }
        SandboxState::Running | SandboxState::Stopped => {}
    }
    if t.cpus == 0 || t.cpus > c.cpus {
        return Some(format!(
            "{m} has {}; pick 1 to {}.",
            cpus_words(c.cpus),
            c.cpus
        ));
    }
    if t.cpus > f.current.cpus && c.others_cpus + t.cpus > c.cpus_limit {
        let at_most = c
            .cpus_limit
            .saturating_sub(c.others_cpus)
            .max(f.current.cpus);
        return Some(format!(
            "Other sandboxes on {m} hold {} of the {} it can promise ({} of its own, shared); this one can have at most {at_most}.",
            cpus_words(c.others_cpus),
            cpus_words(c.cpus_limit),
            cpus_words(c.cpus),
        ));
    }
    if t.memory_mib < MIN_MEMORY_MIB {
        return Some(format!(
            "A sandbox needs at least {}.",
            size(MIN_MEMORY_MIB)
        ));
    }
    if let Some(why) = over_guest_max(f.host, m, t.memory_mib) {
        return Some(why);
    }
    if r.memory_mib.is_some_and(|m| !m.is_multiple_of(BLOCK_MIB)) {
        return Some(format!("Memory goes in steps of {}.", size(BLOCK_MIB)));
    }
    if t.memory_mib > f.current.memory_mib && t.memory_mib > promise_room {
        return Some(match c.others {
            0 => format!(
                "{m} can back {} of sandbox memory ({} of memory, less what it keeps for itself and the VM's own).",
                size(c.memory_limit_mib),
                size(c.memory_mib)
            ),
            _ => format!(
                "Other sandboxes on {m} hold {} of the {} it can back ({} of memory, less what it keeps for itself and the VM's own); this one can have at most {}.",
                size(c.others_memory_mib),
                size(c.memory_limit_mib),
                size(c.memory_mib),
                size(promise_room)
            ),
        });
    }
    if t.memory_mib > f.current.memory_mib && t.memory_mib > free_room {
        return Some(format!(
            "{m} has {} free right now; this one can have at most {} until other sandboxes release memory.",
            size(c.memory_free_mib),
            size(free_room)
        ));
    }
    if how == ResizeHow::Live && t.memory_mib < floor {
        let used = f.memory_used_mib.unwrap_or_default();
        return Some(format!(
            "The sandbox uses {} now; below {} Linux would stop programs to make room.",
            size(used),
            size(floor)
        ));
    }
    if let Some(want) = r.disk_mib {
        let Some(have) = f.current.disk_mib else {
            return Some(format!(
                "Sandboxes on {m} run with gVisor and use its disk directly, with no size of their own."
            ));
        };
        if want < have {
            return Some(format!("A disk only grows: this one has {}.", size(have)));
        }
        let room = c.disk_free_mib.saturating_sub(c.disk_floor_mib);
        if u64::from(want - have) > room && c.disk_floor_mib > 0 {
            return Some(format!(
                "{m} has {} of free disk and keeps {} free so running agents go on writing; this disk can grow to {} at most. Free space on {m} first.",
                size64(c.disk_free_mib),
                size64(c.disk_floor_mib),
                size64(u64::from(have) + room)
            ));
        }
        if u64::from(want - have) > c.disk_free_mib {
            return Some(format!(
                "{m} has {} of free disk; this disk can grow to {} at most.",
                size64(c.disk_free_mib),
                size64(u64::from(have) + c.disk_free_mib)
            ));
        }
    }
    None
}

fn warnings(f: &Facts, t: &Resources) -> Vec<String> {
    let c = &f.capacity;
    let mut out = vec![];
    let shared = c.others_cpus + t.cpus;
    if t.cpus > f.current.cpus && shared > c.cpus {
        out.push(format!(
            "Sandboxes on {} would hold {} on its {}; they slow each other down when all are busy.",
            f.machine,
            cpus_words(shared),
            c.cpus
        ));
    }
    out
}

fn restart_reason(f: &Facts) -> String {
    let c = &f.capacity;
    match (f.kind, f.boot_max) {
        (Kind::Gvisor, _) => {
            "gVisor sandboxes take new CPU and memory limits when they restart.".into()
        }
        (Kind::Msb, Some((cpus, mem))) => format!(
            "It booted with room for {} and {}; after this restart, changes up to {} apply live.",
            cpus_words(cpus),
            size(mem),
            if c.cpus >= cpus && c.memory_mib >= mem {
                "the whole machine"
            } else {
                "these sizes"
            }
        ),
        (Kind::Msb, None) => "It restarts to take the new sizes.".into(),
        (Kind::Sprite, _) => String::new(),
    }
}

/// "1 CPU", "4 CPUs".
pub fn cpus_words(n: u32) -> String {
    match n {
        1 => "1 CPU".into(),
        n => format!("{n} CPUs"),
    }
}

/// A size in the app's words: "512 MB", "2 GB", "1.5 GB".
pub fn size(mib: u32) -> String {
    size64(u64::from(mib))
}

/// `size` of a `u64`, for disks.
pub fn size64(mib: u64) -> String {
    if mib < 1024 {
        format!("{mib} MB")
    } else if mib.is_multiple_of(1024) {
        format!("{} GB", mib / 1024)
    } else if mib.is_multiple_of(256) {
        // Exact for the sizes the app's sliders take: 1.25, 1.5, 1.75 GB.
        let hundredths = mib * 100 / 1024;
        let text = format!("{}.{:02}", hundredths / 100, hundredths % 100);
        format!("{} GB", text.trim_end_matches('0'))
    } else {
        let tenths = (mib * 10 + 512) / 1024;
        match tenths % 10 {
            0 => format!("{} GB", tenths / 10),
            d => format!("{}.{d} GB", tenths / 10),
        }
    }
}

/// A new sandbox's CPUs and MiB: the machine's own choice (`set`, from
/// `dine machine set --sandbox-cpus/--sandbox-memory`), else a share of
/// the machine big enough for builds and test runs to use real cores: half
/// its CPUs (4 to 16) and a quarter of its memory (4 to 16 GB). Never more
/// CPUs than the machine has, nor more memory than it can back for one
/// sandbox (`most_memory_mib`, see `admission`). CPUs are shared (see
/// `ratio`), so a big share costs others nothing while it is idle.
pub fn default_size(
    most_memory_mib: u32,
    machine_cpus: u32,
    machine_memory_mib: u32,
    set: (Option<u32>, Option<u32>),
) -> (u32, u32) {
    let cpus = set.0.unwrap_or((machine_cpus / 2).clamp(4, 16));
    let memory = set
        .1
        .unwrap_or((machine_memory_mib / 4).clamp(4096, 16 * 1024));
    let most = most_memory_mib / BLOCK_MIB * BLOCK_MIB;
    (
        cpus.clamp(1, machine_cpus.max(1)),
        (memory / BLOCK_MIB * BLOCK_MIB)
            .min(most)
            .max(MIN_MEMORY_MIB),
    )
}

/// CPUs promised to sandboxes in all, as a multiple of the machine's. CPUs
/// are shared, so promising more only slows sandboxes down when all are
/// busy. Memory is never promised past what the host backs (`admission`).
pub const CPU_OVERCOMMIT_ENV: &str = "DINE_CPU_OVERCOMMIT";
pub const DEFAULT_CPU_OVERCOMMIT: f64 = 4.0;

/// An overcommit ratio from the environment's text: `default` when absent
/// or not a number, and never below 1 (never promise less than the machine has).
pub fn ratio(text: Option<&str>, default: f64) -> f64 {
    text.and_then(|t| t.trim().parse::<f64>().ok())
        .filter(|r| r.is_finite())
        .unwrap_or(default)
        .max(1.0)
}

/// This machine's CPU overcommit ratio.
pub fn cpu_overcommit() -> f64 {
    ratio(
        std::env::var(CPU_OVERCOMMIT_ENV).ok().as_deref(),
        DEFAULT_CPU_OVERCOMMIT,
    )
}

fn round_up(n: u32, step: u32) -> u32 {
    n.div_ceil(step) * step
}

/// `MemTotal` and `MemAvailable` from `/proc/meminfo`, in MiB.
pub fn meminfo(text: &str) -> Option<(u32, u32)> {
    let field = |name: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(name)?.trim().strip_suffix("kB"))
            .and_then(|kb| kb.trim().parse::<u64>().ok())
            .map(|kb| u32::try_from(kb / 1024).unwrap_or(u32::MAX))
    };
    Some((field("MemTotal:")?, field("MemAvailable:")?))
}

/// A Mac's memory from `sysctl -n hw.memsize` (bytes) and `vm_stat`: its
/// total, and as available its free, inactive and speculative pages (what
/// macOS hands out before it swaps), in MiB.
pub fn vm_stat(memsize: &str, vm_stat: &str) -> Option<(u32, u32)> {
    let mib = |bytes: u64| u32::try_from(bytes / (1024 * 1024)).unwrap_or(u32::MAX);
    let total: u64 = memsize.trim().parse().ok()?;
    let page: u64 = vm_stat
        .lines()
        .next()?
        .split_once("page size of ")?
        .1
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    let pages = |name: &str| {
        vm_stat
            .lines()
            .find_map(|l| l.strip_prefix(name)?.trim().strip_suffix('.'))
            .and_then(|n| n.trim().parse::<u64>().ok())
    };
    let free = pages("Pages free:")? + pages("Pages inactive:")? + pages("Pages speculative:")?;
    Some((mib(total), mib(free.saturating_mul(page))))
}

/// This machine's memory, total and available, in MiB: /proc/meminfo on
/// Linux, sysctl and vm_stat on macOS.
pub fn host_memory() -> Option<(u32, u32)> {
    if cfg!(target_os = "macos") {
        let run = |cmd: &str, args: &[&str]| {
            std::process::Command::new(cmd)
                .args(args)
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        };
        return vm_stat(
            &run("/usr/sbin/sysctl", &["-n", "hw.memsize"])?,
            &run("/usr/bin/vm_stat", &[])?,
        );
    }
    meminfo(&std::fs::read_to_string("/proc/meminfo").ok()?)
}

/// The boot maxima, CPUs and MiB, for a VM of `cpus` and `memory_mib` on
/// `host`: the whole machine, so later CPU and memory changes apply live
/// (a VM costs nothing for maxima it does not use, docs/resize.md), but
/// never more memory than the host can map into a guest.
pub fn boot_max(host: Host, m: &Machine, cpus: u32, memory_mib: u32) -> (u32, u32) {
    let memory = m.memory_mib.max(memory_mib);
    let memory = host
        .guest_memory_max_mib()
        .map_or(memory, |most| memory.min(most));
    (m.cpus.max(cpus), memory)
}

/// Why `machine` (a `host`) cannot run a sandbox of `memory_mib`, if the
/// size passes the most guest memory its hypervisor maps.
pub fn over_guest_max(host: Host, machine: &str, memory_mib: u32) -> Option<String> {
    let most = host.guest_memory_max_mib()?;
    (memory_mib > most).then(|| {
        format!(
            "{machine} runs sandboxes of at most {}: its hypervisor cannot map more guest memory.",
            size(most)
        )
    })
}

/// The machine's own room, before other sandboxes are counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Machine {
    pub cpus: u32,
    pub memory_mib: u32,
    pub memory_free_mib: u32,
    pub disk_free_mib: u64,
}

/// Reads this machine's CPUs, memory and the free space on the filesystem
/// that holds `disk_dir`. Under a cgroup memory limit (a systemd slice, a
/// container) the limit counts, since sandboxes start inside it.
pub fn machine(disk_dir: &Path) -> Machine {
    let cpus = std::thread::available_parallelism().map_or(1, |n| n.get() as u32);
    let (mut total, mut free) = host_memory().unwrap_or((0, 0));
    let own = std::fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    if let Some((limit, left)) = cgroup_memory(Path::new("/sys/fs/cgroup"), &own) {
        total = total.min(limit);
        free = free.min(left);
    }
    let disk_free_mib = rustix::fs::statvfs(disk_dir)
        .map(|s| s.f_bavail.saturating_mul(s.f_frsize) / (1024 * 1024))
        .unwrap_or(0);
    Machine {
        cpus,
        memory_mib: total,
        memory_free_mib: free,
        disk_free_mib,
    }
}

/// The tightest cgroup v2 memory limit from the cgroup named in `own` (the
/// text of /proc/self/cgroup) up to `root`, and what is left under it, in MiB.
pub fn cgroup_memory(root: &Path, own: &str) -> Option<(u32, u32)> {
    let path = own.lines().find_map(|l| l.strip_prefix("0::"))?.trim();
    let mut dir = root.join(path.trim_start_matches('/'));
    let read = |p: &Path| std::fs::read_to_string(p).ok()?.trim().parse::<u64>().ok();
    let mut best: Option<(u64, u64)> = None;
    while dir.starts_with(root) {
        if let (Some(max), Some(used)) = (
            read(&dir.join("memory.max")),
            read(&dir.join("memory.current")),
        ) {
            let left = max.saturating_sub(used);
            best = Some(match best {
                Some((m, l)) => (m.min(max), l.min(left)),
                None => (max, left),
            });
        }
        if !dir.pop() {
            break;
        }
    }
    let mib = |b: u64| u32::try_from(b / (1024 * 1024)).unwrap_or(u32::MAX);
    best.map(|(m, l)| (mib(m), mib(l)))
}
