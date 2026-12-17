//! What the machine and its sandboxes use: read from dine's cgroup, /proc,
//! the sandbox disk's filesystem and microsandbox's metrics, sampled by
//! dined at a fixed interval and pushed to watchers (docs/usage.md).

use std::path::Path;

/// dine's cgroup: the one with the tightest memory limit from dined's own
/// cgroup up (a systemd slice), or dined's own cgroup when none is capped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Group {
    pub memory_mib: u32,
    pub cap_mib: Option<u32>,
    /// `usage_usec` from its `cpu.stat`: CPU time used since it began.
    pub cpu_usec: Option<u64>,
}

/// Reads dine's group under `root` (normally /sys/fs/cgroup) from `own`, the
/// text of /proc/self/cgroup.
pub fn group(root: &Path, own: &str) -> Option<Group> {
    let path = own.lines().find_map(|l| l.strip_prefix("0::"))?.trim();
    let own_dir = root.join(path.trim_start_matches('/'));
    let num = |p: &Path| std::fs::read_to_string(p).ok()?.trim().parse::<u64>().ok();
    let mut dir = own_dir.clone();
    let mut capped: Option<(u64, std::path::PathBuf)> = None;
    while dir.starts_with(root) {
        if let Some(max) = num(&dir.join("memory.max"))
            && capped.as_ref().is_none_or(|(m, _)| max < *m)
        {
            capped = Some((max, dir.clone()));
        }
        if !dir.pop() {
            break;
        }
    }
    let (cap, dir) = match capped {
        Some((max, dir)) => (Some(max), dir),
        None => (None, own_dir),
    };
    let (memory_mib, cpu_usec) = cgroup_reading(&dir)?;
    Some(Group {
        memory_mib,
        cap_mib: cap.map(mib),
        cpu_usec,
    })
}

fn mib(bytes: u64) -> u32 {
    u32::try_from(bytes / (1024 * 1024)).unwrap_or(u32::MAX)
}

/// A cgroup's `memory.current` in MiB and its `cpu.stat` `usage_usec`.
pub fn cgroup_reading(dir: &Path) -> Option<(u32, Option<u64>)> {
    let current = std::fs::read_to_string(dir.join("memory.current"))
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()?;
    let usec = std::fs::read_to_string(dir.join("cpu.stat"))
        .ok()
        .and_then(|t| cpu_usec(&t));
    Some((mib(current), usec))
}

/// A cgroup's `memory.max` in MiB; `None` when it has none ("max").
pub fn cgroup_limit_mib(dir: &Path) -> Option<u32> {
    let text = std::fs::read_to_string(dir.join("memory.max")).ok()?;
    text.trim().parse::<u64>().ok().map(mib)
}

/// `usage_usec` from a cgroup v2 `cpu.stat`.
pub fn cpu_usec(text: &str) -> Option<u64> {
    text.lines()
        .find_map(|l| l.strip_prefix("usage_usec "))?
        .trim()
        .parse()
        .ok()
}

/// Turns cumulative CPU-time counters into cores in use, per key.
#[derive(Debug, Default)]
pub struct CpuMeter {
    last: std::collections::HashMap<String, (u64, std::time::Instant)>,
    /// The machine's last CPU ticks (`host_ticks`).
    ticks: Option<[u32; 4]>,
}

impl CpuMeter {
    /// Thousandths of a core used since the last reading of `key`; `None`
    /// on the first reading or after the counter went back.
    pub fn milli(&mut self, key: &str, usec: u64, at: std::time::Instant) -> Option<u32> {
        let prev = self.last.insert(key.to_owned(), (usec, at))?;
        let wall = at.checked_duration_since(prev.1)?.as_micros();
        let used = u128::from(usec.checked_sub(prev.0)?);
        (wall > 0).then(|| u32::try_from(used * 1000 / wall).unwrap_or(u32::MAX))
    }

    /// Thousandths of a core the whole machine used since the last reading,
    /// from its cumulative CPU ticks (user, system, idle, nice, as macOS's
    /// `host_statistics` counts them; 32-bit, so they wrap) and its `cores`.
    /// `None` on the first reading or when no tick passed.
    pub fn host_ticks(&mut self, now: [u32; 4], cores: u32) -> Option<u32> {
        let prev = self.ticks.replace(now)?;
        let d: Vec<u64> = (0..4)
            .map(|i| u64::from(now[i].wrapping_sub(prev[i])))
            .collect();
        let total: u64 = d.iter().sum();
        let busy = d[0] + d[1] + d[3];
        (total > 0)
            .then(|| u32::try_from(busy * 1000 * u64::from(cores) / total).unwrap_or(u32::MAX))
    }

    /// Forgets keys not in `keep`, such as removed sandboxes.
    pub fn retain(&mut self, keep: impl Fn(&str) -> bool) {
        self.last.retain(|k, _| keep(k));
    }
}

/// What one sandbox uses right now.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Sample {
    pub memory_mib: Option<u32>,
    /// The most memory it has: the guest's size, or its cgroup's limit.
    pub memory_limit_mib: Option<u32>,
    /// What the guest reports it could still use (its `MemAvailable`).
    pub memory_available_mib: Option<u32>,
    pub cpu_milli: Option<u32>,
    /// What the host holds for the VM (msb's `memory_host_resident_bytes`).
    pub host_mib: Option<u32>,
}

impl Sample {
    /// This reading of a microVM against `size_mib`, the size dine gave it.
    /// dine applies every resize itself, so its size is the limit at once,
    /// while msb may go on reporting the size the VM had before a live
    /// resize. What the guest uses is that size less what it reports
    /// available, or msb's own reading when the guest reports nothing or
    /// still counts more free than a just-shrunk size.
    pub fn sized(self, size_mib: u32) -> Sample {
        Sample {
            memory_mib: self
                .memory_available_mib
                .and_then(|free| size_mib.checked_sub(free))
                .or(self.memory_mib),
            memory_limit_mib: Some(size_mib),
            ..self
        }
    }

    /// What this reading says the host holds for a VM of `size_mib`, for a
    /// host with no cgroup per sandbox to read (macOS): what msb reports
    /// the VM holds, else what its guest uses.
    pub fn held_mib(self, size_mib: u32) -> Option<u32> {
        self.host_mib.or(self.sized(size_mib).memory_mib)
    }
}

/// The sandbox name and sample in one line of `msb metrics --follow`.
/// Memory is what the guest reports in use, or what the host holds for it
/// when the guest reports nothing. Only running sandboxes count.
pub fn msb_metric(line: &str) -> Option<(String, Sample)> {
    #[derive(serde::Deserialize)]
    struct Line {
        name: String,
        state: String,
        cpu_percent: Option<f64>,
        memory_bytes: Option<u64>,
        memory_host_resident_bytes: Option<u64>,
        memory_limit_bytes: Option<u64>,
        memory_available_bytes: Option<u64>,
    }
    let l: Line = serde_json::from_str(line).ok()?;
    if l.state != "running" {
        return None;
    }
    let memory = l
        .memory_bytes
        .filter(|b| *b > 0)
        .or(l.memory_host_resident_bytes);
    Some((
        l.name,
        Sample {
            memory_mib: memory.map(mib),
            memory_limit_mib: l.memory_limit_bytes.filter(|b| *b > 0).map(mib),
            memory_available_mib: l.memory_available_bytes.map(mib),
            cpu_milli: l
                .cpu_percent
                .filter(|p| p.is_finite() && *p >= 0.0)
                .map(|p| (p * 10.0).round() as u32),
            host_mib: l.memory_host_resident_bytes.filter(|b| *b > 0).map(mib),
        },
    ))
}

/// The 1, 5 and 15 minute load averages from /proc/loadavg, times 100.
pub fn loadavg(text: &str) -> Option<[u32; 3]> {
    let mut it = text.split_whitespace().map(|w| {
        w.parse::<f64>()
            .ok()
            .filter(|f| f.is_finite() && *f >= 0.0)
            .map(|f| (f * 100.0).round() as u32)
    });
    Some([it.next()??, it.next()??, it.next()??])
}

/// What dined read about the machine in one sample.
#[derive(Debug, Clone, Copy)]
pub struct Host {
    /// `MemTotal` and `MemAvailable`, in MiB.
    pub meminfo: Option<(u32, u32)>,
    pub group: Option<Group>,
    /// Cores dine's group used since the last sample, in thousandths.
    pub cpu_milli: Option<u32>,
    pub cores: u32,
    pub load: [u32; 3],
    /// Size and free space of the filesystem holding sandbox disks, in MiB.
    pub disk_mib: (u64, u64),
    /// What sandboxes may hold in memory (see `admission`).
    pub memory_budget: crate::admission::Budget,
    pub memory_pressure: dine_proto::MemoryPressure,
    /// CPUs promised to sandboxes in all, as a multiple of the machine's.
    pub cpu_overcommit: f64,
}

/// One of the machine's sandboxes and its latest sample.
#[derive(Debug, Clone)]
pub struct Sandbox {
    pub workspace: dine_proto::WorkspaceId,
    pub state: dine_proto::SandboxState,
    pub size: dine_proto::Resources,
    pub sample: Option<Sample>,
    /// What it holds of the machine's memory (`crate::memory`).
    pub reserved: Option<dine_proto::SandboxMemory>,
}

/// Puts one sample together: what is used, what running sandboxes are
/// promised and the most that may be promised, and each sandbox, the
/// heaviest first.
pub fn summarize(h: &Host, sandboxes: Vec<Sandbox>) -> dine_proto::HostUsage {
    use dine_proto::{CpuUsage, DiskUsage, MemoryUsage, SandboxState, SandboxUsage};
    let (total, available) = h.meminfo.unwrap_or((0, 0));
    let cap = h.group.and_then(|g| g.cap_mib);
    let used = h
        .group
        .map_or(total.saturating_sub(available), |g| g.memory_mib);
    let live = |s: &Sandbox| {
        matches!(
            s.state,
            SandboxState::Running | SandboxState::Restarting | SandboxState::Creating
        )
    };
    let committed = |f: fn(&Sandbox) -> u32| sandboxes.iter().filter(|s| live(s)).map(f).sum();
    let mut rows: Vec<SandboxUsage> = sandboxes
        .iter()
        .map(|s| {
            let sample = s.sample.filter(|_| s.state == SandboxState::Running);
            SandboxUsage {
                workspace: s.workspace.clone(),
                state: s.state,
                memory_mib: sample.and_then(|x| x.memory_mib),
                cpu_milli: sample.and_then(|x| x.cpu_milli),
                memory_limit_mib: sample.and_then(|x| x.memory_limit_mib),
                size: s.size,
                reserved: s.reserved,
                paused: None,
            }
        })
        .collect();
    rows.sort_by_key(|r| std::cmp::Reverse((r.memory_mib.unwrap_or(0), r.cpu_milli.unwrap_or(0))));
    dine_proto::HostUsage {
        memory: MemoryUsage {
            used_mib: used,
            cap_mib: cap,
            host_total_mib: total,
            host_available_mib: available,
            committed_mib: crate::admission::committed(
                sandboxes.iter().map(|s| (s.state, s.size.memory_mib)),
            ),
            limit_mib: h.memory_budget.available_mib(),
            pressure: h.memory_pressure,
            reserved_mib: sandboxes
                .iter()
                .filter_map(|s| s.reserved.map(|r| r.reserved_mib))
                .fold(0, u32::saturating_add),
            sandboxes_used_mib: sandboxes
                .iter()
                .filter_map(|s| s.reserved.and_then(|r| r.used_mib))
                .fold(0, u32::saturating_add),
        },
        cpu: CpuUsage {
            cores: h.cores,
            used_milli: h.cpu_milli,
            load_centi: h.load,
            committed: committed(|s| s.size.cpus),
            limit: (f64::from(h.cores) * h.cpu_overcommit) as u32,
        },
        disk: DiskUsage {
            total_mib: h.disk_mib.0,
            free_mib: h.disk_mib.1,
            committed_mib: sandboxes
                .iter()
                .filter_map(|s| s.size.disk_mib)
                .map(u64::from)
                .sum(),
        },
        sandboxes: rows,
        watchdog: None,
    }
}

/// The machine's cumulative CPU ticks (user, system, idle, nice) from
/// `host_statistics(HOST_CPU_LOAD_INFO)`. macOS only: Linux counts dine's
/// own cgroup instead (`Group::cpu_usec`).
#[cfg(target_os = "macos")]
pub fn host_cpu_ticks() -> Option<[u32; 4]> {
    use std::sync::OnceLock;
    // Each mach_host_self() call adds a send right, so it is asked once.
    static HOST: OnceLock<libc::mach_port_t> = OnceLock::new();
    // SAFETY: mach_host_self takes nothing and returns this task's port
    // for the host.
    #[allow(deprecated, unsafe_code)]
    let host = *HOST.get_or_init(|| unsafe { libc::mach_host_self() });
    let mut info = libc::host_cpu_load_info {
        cpu_ticks: [0; libc::CPU_STATE_MAX as usize],
    };
    let mut count = libc::HOST_CPU_LOAD_INFO_COUNT;
    // SAFETY: `info` is a host_cpu_load_info, `count` its size in
    // integers, as HOST_CPU_LOAD_INFO asks.
    #[allow(unsafe_code)]
    let r = unsafe {
        libc::host_statistics(
            host,
            libc::HOST_CPU_LOAD_INFO,
            (&mut info as *mut libc::host_cpu_load_info).cast(),
            &mut count,
        )
    };
    let t = info.cpu_ticks;
    (r == libc::KERN_SUCCESS).then(|| {
        [
            t[libc::CPU_STATE_USER as usize],
            t[libc::CPU_STATE_SYSTEM as usize],
            t[libc::CPU_STATE_IDLE as usize],
            t[libc::CPU_STATE_NICE as usize],
        ]
    })
}

/// The 1, 5 and 15 minute load averages, times 100, from getloadavg(3)
/// (macOS has no /proc/loadavg).
#[cfg(target_os = "macos")]
pub fn host_loadavg() -> Option<[u32; 3]> {
    let mut l = [0f64; 3];
    // SAFETY: room for the three averages asked for.
    #[allow(unsafe_code)]
    let n = unsafe { libc::getloadavg(l.as_mut_ptr(), 3) };
    (n == 3).then(|| l.map(|x| (x * 100.0).round() as u32))
}
