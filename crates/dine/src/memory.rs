//! What each sandbox really holds of the host's memory, read from its own
//! unit's cgroup, and what admission counts it as holding (docs/pause.md).
//!
//! A sandbox's unit limit (its size plus the VM's own) stays its ceiling:
//! past it the kernel OOM-kills that sandbox only. But a sandbox seldom
//! uses its full size, so admission counts each one at its working set
//! (the unit's `memory.current` less the file cache the kernel can drop
//! first) at its peak over the last half hour, plus headroom, never past
//! its limit. A sandbox not measured long enough counts at its full limit.
//! A host with no cgroup per sandbox (macOS) reads what msb says each VM
//! holds of the host instead (`usage::Sample::held_mib`).
//! Guests give freed memory back to the host on their own: microsandbox's
//! VMs report free pages through their balloon device.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How far back a sandbox's peak working set reaches.
pub const WINDOW: Duration = Duration::from_secs(30 * 60);
/// How long a sandbox is measured before its working set counts instead
/// of its full limit: a sandbox just booted has not grown yet.
pub const WARMUP: Duration = Duration::from_secs(10 * 60);
/// Sets `WARMUP`, as a duration like `10m` (tests use `0s`).
pub const WARMUP_ENV: &str = "DINE_MEMORY_WARMUP";
/// Headroom on top of a peak: a quarter of it, at least this much.
const HEADROOM_MIB: u32 = 512;

/// What admission counts a sandbox of unit limit `limit_mib` as holding,
/// given its peak working set over `WINDOW` (`None`: not measured for
/// `WARMUP` yet): the peak plus headroom, never past the limit.
pub fn reserved(limit_mib: u32, peak_mib: Option<u32>) -> u32 {
    match peak_mib {
        None => limit_mib,
        Some(p) => p.saturating_add((p / 4).max(HEADROOM_MIB)).min(limit_mib),
    }
}

/// Whether sandboxes using `used_mib` together come too near what the host
/// backs for them (`budget`): within a twentieth of it, at least 256 MiB.
/// Then dined pauses the least recently active idle sandbox, before the
/// kernel has to kill anything.
pub fn short(used_mib: u32, budget: &crate::admission::Budget) -> bool {
    let room = budget.available_mib();
    used_mib > room.saturating_sub((room / 20).max(256))
}

/// Stall times the kernel reports for memory (PSI, `memory.pressure`):
/// the share of the last 10 seconds, in percent, in which some task, or
/// every task at once, waited for memory.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Psi {
    pub some_avg10: f32,
    pub full_avg10: f32,
}

impl Psi {
    /// The `avg10` values of a `memory.pressure` file's text.
    pub fn parse(text: &str) -> Option<Psi> {
        let avg10 = |kind: &str| -> Option<f32> {
            text.lines()
                .find_map(|l| l.strip_prefix(kind))?
                .split_whitespace()
                .find_map(|f| f.strip_prefix("avg10="))?
                .parse()
                .ok()
        };
        Some(Psi {
            some_avg10: avg10("some ")?,
            full_avg10: avg10("full ").unwrap_or(0.0),
        })
    }
}

/// Tight once sandboxes use this share of what the machine gives them.
pub const TIGHT_USED_PCT: u32 = 80;
/// Tight once some task waits for memory this share of the time (`some`).
pub const TIGHT_SOME_PCT: f32 = 20.0;
/// High once every task waits for memory at once this share of the time
/// (`full`): the machine thrashes. systemd-oomd kills at 60% over 30 s.
pub const HIGH_FULL_PCT: f32 = 10.0;

/// How short the machine is of memory, from what sandboxes use together
/// (`used_mib`) against `budget` and from the kernel's stall times.
pub fn pressure(
    used_mib: u32,
    budget: &crate::admission::Budget,
    psi: Option<Psi>,
) -> dine_proto::MemoryPressure {
    use dine_proto::MemoryPressure::*;
    let psi = psi.unwrap_or_default();
    let room = u64::from(budget.available_mib());
    if short(used_mib, budget) || psi.full_avg10 >= HIGH_FULL_PCT {
        High
    } else if u64::from(used_mib) * 100 >= room * u64::from(TIGHT_USED_PCT)
        || psi.some_avg10 >= TIGHT_SOME_PCT
    {
        Tight
    } else {
        Ok
    }
}

/// How long memory pressure stays ok before a sandbox paused for memory
/// with work left comes back, and between two such resumes: the next
/// samples show what the last one uses.
pub const RESUME_CALM: Duration = Duration::from_secs(30);
/// Sets `RESUME_CALM`, as a duration like `30s` (tests use `1s`).
pub const RESUME_CALM_ENV: &str = "DINE_MEMORY_RESUME_CALM";

/// Whether a paused sandbox that may use `cost_mib` (its unit limit) fits
/// next to live sandboxes counted at `used_mib`: even at its limit they stay under
/// the tight line, far below where the guard pauses (`short`), so its
/// resume cannot bring a pause back.
pub fn room_to_resume(used_mib: u32, cost_mib: u32, budget: &crate::admission::Budget) -> bool {
    u64::from(used_mib) + u64::from(cost_mib)
        <= u64::from(budget.available_mib()) * u64::from(TIGHT_USED_PCT) / 100
}

/// The cgroup of the service manager that holds the sandboxes' `slice`
/// (and dined): its stall times are those of dined and every sandbox.
pub fn manager_dir(slice: &Path) -> Option<&Path> {
    slice
        .ancestors()
        .nth(slice_path(crate::units::SLICE).components().count())
}

/// The slice holding every sandbox's unit, found from dined's own cgroup
/// (`own`, the text of /proc/self/cgroup) under the cgroup mount `root`:
/// the slice sits next to dined's unit under the same service manager, so
/// it is in the nearest of dined's ancestors that has it.
pub fn slice_dir(root: &Path, own: &str) -> Option<PathBuf> {
    let path = own.lines().find_map(|l| l.strip_prefix("0::"))?.trim();
    let mut dir = root.join(path.trim_start_matches('/'));
    let nested = slice_path(crate::units::SLICE);
    loop {
        let slice = dir.join(&nested);
        if slice.is_dir() {
            return Some(slice);
        }
        if dir == root || !dir.pop() || !dir.starts_with(root) {
            return None;
        }
    }
}

/// Where systemd puts slice `name` below its manager's root: each dash
/// nests it in the slice named by what comes before (systemd.slice(5)),
/// so `dine-sandboxes.slice` is `dine.slice/dine-sandboxes.slice`.
fn slice_path(name: &str) -> PathBuf {
    let stem = name.strip_suffix(".slice").unwrap_or(name);
    stem.match_indices('-')
        .map(|(i, _)| format!("{}.slice", &stem[..i]))
        .chain([name.to_owned()])
        .collect()
}

/// What one sample of a sandbox reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sample {
    /// Its working set in MiB.
    pub mib: u32,
    /// How long its newest unit has run, from the boot time in the unit's
    /// name (`units::scope_name`): how long its VM has run, which a dined
    /// restart does not change.
    pub up: Option<Duration>,
}

/// The working set of sandbox `sandbox`'s units in `slice`, in MiB: each
/// unit's `memory.current` less its `inactive_file`. A sandbox has more
/// than one unit only for a moment, while a restart boots its new VM.
/// `None` when it has no unit there.
pub fn working_set(slice: &Path, sandbox: &str) -> Option<Sample> {
    let prefix = format!("{sandbox}-");
    let mut total: Option<u64> = None;
    let mut newest: Option<u128> = None;
    for e in std::fs::read_dir(slice).ok()?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(rest) = name
            .strip_prefix(&prefix)
            .and_then(|r| r.strip_suffix(".scope"))
        else {
            continue;
        };
        if let Some(b) = unit_working_set(&e.path()) {
            total = Some(total.unwrap_or(0) + b);
            let born = rest.split('-').next().and_then(|ms| ms.parse().ok());
            newest = newest.max(born);
        }
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_millis();
    Some(Sample {
        mib: mib(total?),
        up: newest.map(|b| Duration::from_millis(now.saturating_sub(b) as u64)),
    })
}

/// The OOM score adjustment of every process in a sandbox's unit: above
/// dined's, the relay's and the rest of the host's (0), so when the machine
/// itself runs out the kernel takes a VM, never one of them. Kubernetes
/// does the same for pods that may use more than they asked for.
pub const SANDBOX_OOM_SCORE_ADJ: i32 = 500;

/// Raises every process in each unit of `slice` to `SANDBOX_OOM_SCORE_ADJ`,
/// for VMs booted, adopted or left by an older dined alike. A process
/// may raise its own user's processes' scores but never lower them.
pub fn deprioritize(slice: &Path) {
    let Ok(units) = std::fs::read_dir(slice) else {
        return;
    };
    for unit in units.flatten() {
        let procs = std::fs::read_to_string(unit.path().join("cgroup.procs")).unwrap_or_default();
        for pid in procs.lines().filter_map(|l| l.trim().parse::<u32>().ok()) {
            let f = format!("/proc/{pid}/oom_score_adj");
            let now: Option<i32> = std::fs::read_to_string(&f)
                .ok()
                .and_then(|t| t.trim().parse().ok());
            if now.is_some_and(|n| n < SANDBOX_OOM_SCORE_ADJ) {
                let _ = std::fs::write(&f, SANDBOX_OOM_SCORE_ADJ.to_string());
            }
        }
    }
}

/// One cgroup's working set in bytes.
pub fn unit_working_set(dir: &Path) -> Option<u64> {
    let current: u64 = std::fs::read_to_string(dir.join("memory.current"))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    let inactive = std::fs::read_to_string(dir.join("memory.stat"))
        .ok()
        .and_then(|t| {
            t.lines()
                .find_map(|l| l.strip_prefix("inactive_file "))
                .and_then(|v| v.trim().parse::<u64>().ok())
        })
        .unwrap_or(0);
    Some(current.saturating_sub(inactive))
}

fn mib(bytes: u64) -> u32 {
    u32::try_from(bytes / (1024 * 1024)).unwrap_or(u32::MAX)
}

/// Each running sandbox's working-set samples over `WINDOW`, by sandbox name.
#[derive(Debug)]
pub struct Tracker {
    warmup: Duration,
    seen: HashMap<String, Series>,
}

impl Default for Tracker {
    fn default() -> Tracker {
        Tracker::new(WARMUP)
    }
}

#[derive(Debug)]
struct Series {
    /// When its warmup began: its VM's boot, or its first sample since it
    /// last went unmeasured when the boot is not known.
    since: Instant,
    samples: VecDeque<(Instant, u32)>,
}

impl Tracker {
    /// A tracker whose sandboxes count at their full limit for `warmup`.
    pub fn new(warmup: Duration) -> Tracker {
        Tracker {
            warmup,
            seen: HashMap::new(),
        }
    }

    /// `WARMUP`, or what `WARMUP_ENV` says.
    pub fn from_env() -> Tracker {
        let text = std::env::var(WARMUP_ENV).ok();
        let warmup = match crate::pause::setting(WARMUP_ENV, text.as_deref(), WARMUP) {
            Ok(w) => w.unwrap_or(Duration::ZERO),
            Err(e) => {
                tracing::warn!("{e}; counting sandboxes at full size for {WARMUP:?}");
                WARMUP
            }
        };
        Tracker::new(warmup)
    }

    /// Records `sandbox`'s working set at `at`. Its warmup counts from its
    /// VM's boot when the sample knows it (`up`), else from its first sample.
    pub fn record(&mut self, sandbox: &str, sample: Sample, at: Instant) {
        let s = self
            .seen
            .entry(sandbox.to_owned())
            .or_insert_with(|| Series {
                since: at,
                samples: VecDeque::new(),
            });
        if let Some(booted) = sample.up.and_then(|u| at.checked_sub(u)) {
            s.since = booted;
        }
        s.samples.push_back((at, sample.mib));
        while s
            .samples
            .front()
            .is_some_and(|(t, _)| at.saturating_duration_since(*t) > WINDOW)
        {
            s.samples.pop_front();
        }
    }

    /// Forgets sandboxes not in `keep`: stopped or gone, so a sandbox that
    /// starts again is measured afresh.
    pub fn retain(&mut self, keep: impl Fn(&str) -> bool) {
        self.seen.retain(|k, _| keep(k));
    }

    /// `sandbox`'s latest working set.
    pub fn latest(&self, sandbox: &str) -> Option<u32> {
        self.seen.get(sandbox)?.samples.back().map(|(_, m)| *m)
    }

    /// `sandbox`'s peak over `WINDOW`, once measured for the warmup.
    pub fn peak(&self, sandbox: &str, now: Instant) -> Option<u32> {
        let s = self.seen.get(sandbox)?;
        if now.saturating_duration_since(s.since) < self.warmup {
            return None;
        }
        s.samples.iter().map(|(_, m)| *m).max()
    }
}
