//! Samples every sandbox's CPU and memory every `EVERY`, always, into
//! `crate::vitals` (docs/usage.md#vitals); while anyone watches, adds the
//! machine's own use and hands it to `Watch { usage: true }` streams.
//! Watchers never cause reads of their own; they share one sample.

use super::Daemon;
use crate::sandbox::Backend;
use crate::usage::{CpuMeter, Host, Sample, Sandbox, group, msb_metric, summarize};
use dine_proto::{HostUsage, SandboxState, Vitals, WorkspaceId};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::AsyncBufReadExt;
use tokio::sync::watch;

/// How often dined samples, and how often watchers hear.
pub const EVERY: Duration = Duration::from_secs(3);
/// A sandbox msb has not reported on for this long has no sample.
const STALE: Duration = Duration::from_secs(10);

/// msb's latest reading of each running sandbox, by sandbox name, and when
/// it came.
pub(super) type Latest = Arc<Mutex<HashMap<String, (Sample, Instant)>>>;

/// The reading of `latest` for sandbox `name` at `now`, unless stale.
pub(super) fn fresh(latest: &Latest, name: &str, now: Instant) -> Option<Sample> {
    latest
        .lock()
        .unwrap()
        .get(name)
        .filter(|(_, at)| now.duration_since(*at) < STALE)
        .map(|(s, _)| *s)
}

impl Daemon {
    /// The latest sample, `None` until the first one.
    pub fn usage_subscribe(&self) -> watch::Receiver<Option<Arc<HostUsage>>> {
        self.usage.subscribe()
    }

    /// `Vitals`: sandbox `id`'s readings over a range, and what happened
    /// to it then.
    pub(super) async fn vitals(
        &self,
        id: &WorkspaceId,
        from_ms: Option<u64>,
        to_ms: Option<u64>,
        max_points: Option<u32>,
    ) -> anyhow::Result<dine_proto::Response> {
        self.require(id)?;
        // Off the async threads, holding only this sandbox's files lock.
        let a = tokio::task::spawn_blocking({
            let (store, id) = (self.vitals.clone(), id.clone());
            move || store.query(&id, from_ms, to_ms, max_points, super::now_ms())
        })
        .await??;
        Ok(dine_proto::Response::Vitals {
            workspace: id.clone(),
            every_ms: EVERY.as_millis() as u32,
            step_ms: a.step_ms,
            samples: a.samples,
            ooms: a.ooms,
            events: a.events,
            kept_from_ms: a.kept_from_ms,
        })
    }

    /// Sandbox `id`'s current reading, for `List`.
    pub(super) fn vitals_now(&self, id: &WorkspaceId) -> Option<Vitals> {
        self.vitals.latest(id, super::now_ms())
    }

    /// Notes an out-of-memory kill of `process` in sandbox `id`.
    pub(super) fn vitals_oom(&self, id: &WorkspaceId, at_ms: u64, process: &str) {
        if let Err(e) = self.vitals.oom(id, at_ms, process) {
            tracing::warn!("{id}: keeping an OOM kill in its vitals: {e}");
        }
    }

    /// Deletes sandbox `id`'s vitals, with the sandbox.
    pub(super) fn vitals_remove(&self, id: &WorkspaceId) {
        self.vitals.remove(id);
    }

    /// Hourly, and at start: folds each sandbox's readings older than a day
    /// into minutes and drops minutes older than 90 days
    /// (`vitals_file::compact`), and deletes the history of sandboxes that
    /// are gone.
    pub(super) async fn vitals_compact_loop(self: Arc<Self>) {
        loop {
            let d = self.clone();
            let _ = tokio::task::spawn_blocking(move || d.vitals_compact()).await;
            tokio::time::sleep(Duration::from_secs(3600)).await;
        }
    }

    fn vitals_compact(&self) {
        let ids = self.vitals.on_disk();
        let now_s = u32::try_from(super::now_ms() / 1000).unwrap_or(u32::MAX);
        for id in ids {
            if self.get(&id).is_none() {
                self.vitals_remove(&id);
                continue;
            }
            // Holding only this sandbox's files lock.
            let began = Instant::now();
            match self.vitals.compact(&id, now_s) {
                Ok(()) => tracing::debug!("{id}: vitals compacted in {:?}", began.elapsed()),
                Err(e) => tracing::warn!("{id}: compacting its vitals: {e}"),
            }
        }
    }

    /// Runs for as long as dined: one `msb metrics --follow` (or the gVisor
    /// cgroups) read every `EVERY`.
    pub(super) async fn usage_loop(self: Arc<Self>) {
        let mut meter = CpuMeter::default();
        let latest = self.msb_samples.clone();
        let mut follow: Option<tokio::task::JoinHandle<()>> = None;
        let mut warned: Option<Instant> = None;
        let mut failed_sample: Option<Instant> = None;
        let mut tick = tokio::time::interval(EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            if let Backend::Msb(m) = &self.msb
                && follow.as_ref().is_none_or(|t| t.is_finished())
            {
                follow = Some(tokio::spawn(follow_msb(m.clone(), latest.clone())));
            }
            let rows = self.sandboxes_now(&mut meter, &latest).await;
            let d = self.clone();
            let kept = rows.clone();
            let failed = tokio::task::spawn_blocking(move || d.record_vitals(&kept))
                .await
                .ok()
                .flatten();
            if let Some(e) = failed
                && warned.is_none_or(|t: Instant| t.elapsed() > Duration::from_secs(600))
            {
                tracing::warn!("keeping sandboxes' vitals: {e}");
                warned = Some(Instant::now());
            }
            if self.usage.receiver_count() == 0 {
                continue;
            }
            // A failed sample is said, not fatal: the loop goes on, so the
            // app keeps getting this machine's use once it reads again.
            let mut u = match self.machine_now(&mut meter, rows).await {
                Ok(u) => u,
                Err(e) => {
                    if failed_sample.is_none_or(|t: Instant| t.elapsed() > Duration::from_secs(600))
                    {
                        tracing::error!("sampling this machine's use: {e}");
                        failed_sample = Some(Instant::now());
                    }
                    continue;
                }
            };
            u.watchdog = Some(self.watchdog_stats());
            self.usage.send_replace(Some(Arc::new(u)));
        }
    }

    /// Adds each running sandbox's reading to its history, and its starts,
    /// stops and resizes; the last error, if any.
    fn record_vitals(&self, rows: &[Sandbox]) -> Option<std::io::Error> {
        let at_ms = super::now_ms();
        let store = &self.vitals;
        let mut failed = None;
        for r in rows {
            let reading = r.sample.map(|s| Vitals {
                at_ms,
                memory_mib: s.memory_mib,
                memory_limit_mib: s.memory_limit_mib,
                cpu_milli: s.cpu_milli,
                memory_max_mib: None,
                cpu_max_milli: None,
            });
            let running = r.state == SandboxState::Running;
            self.note_cpu(
                &r.workspace,
                running,
                r.sample.and_then(|s| s.cpu_milli),
                at_ms,
            );
            if let Err(e) = store.observe(&r.workspace, running, r.size.memory_mib, reading, at_ms)
            {
                failed = Some(e);
            }
        }
        failed
    }

    /// Every sandbox, with the latest sample of each running one.
    async fn sandboxes_now(&self, meter: &mut CpuMeter, latest: &Latest) -> Vec<Sandbox> {
        let gvisor = matches!(self.msb, Backend::Gvisor(_));
        let sandboxes: Vec<_> = self
            .workspaces
            .lock()
            .unwrap()
            .values()
            .map(|w| {
                (
                    w.id.clone(),
                    w.state,
                    crate::daemon::resize::current(self.msb.kind(), &w.policy),
                    self.sandbox_memory(w),
                )
            })
            .collect();
        let reports = latest.lock().unwrap().clone();
        let read = move |m: &mut CpuMeter| {
            let now = Instant::now();
            let rows = sandboxes
                .into_iter()
                .map(|(id, state, size, reserved)| {
                    let name = id.sandbox_name();
                    let sample = (state == SandboxState::Running)
                        .then(|| match gvisor {
                            true => gvisor_sample(m, &name, now),
                            false => reports
                                .get(&name)
                                .filter(|(_, at)| now.duration_since(*at) < STALE)
                                .map(|(s, _)| s.sized(size.memory_mib)),
                        })
                        .flatten();
                    Sandbox {
                        workspace: id,
                        state,
                        size,
                        reserved: Some(reserved),
                        sample,
                    }
                })
                .collect::<Vec<_>>();
            m.retain(|k| k.is_empty() || rows.iter().any(|r| r.workspace.sandbox_name() == k));
            rows
        };
        if !gvisor {
            return read(meter);
        }
        // Cgroup files are read off the async threads.
        let mut m = std::mem::take(meter);
        let (rows, m) = tokio::task::spawn_blocking(move || (read(&mut m), m))
            .await
            .expect("sampling does not panic");
        *meter = m;
        rows
    }

    /// The machine's own use, with `sandboxes` as read this time.
    async fn machine_now(
        &self,
        meter: &mut CpuMeter,
        sandboxes: Vec<Sandbox>,
    ) -> Result<HostUsage, tokio::task::JoinError> {
        let disk_dir = self.msb.disk_dir();
        let memory_pressure = self.pressure();
        let mut m = std::mem::take(meter);
        let (u, m) = tokio::task::spawn_blocking(move || {
            let g = group(
                Path::new("/sys/fs/cgroup"),
                &std::fs::read_to_string("/proc/self/cgroup").unwrap_or_default(),
            );
            let cores = std::thread::available_parallelism().map_or(1, |n| n.get() as u32);
            // macOS has no cgroups: the CPU is the whole machine's there.
            #[cfg(target_os = "macos")]
            let (cpu_milli, load) = (
                crate::usage::host_cpu_ticks().and_then(|t| m.host_ticks(t, cores)),
                crate::usage::host_loadavg(),
            );
            #[cfg(not(target_os = "macos"))]
            let (cpu_milli, load) = (
                g.and_then(|g| m.milli("", g.cpu_usec?, Instant::now())),
                std::fs::read_to_string("/proc/loadavg")
                    .ok()
                    .and_then(|t| crate::usage::loadavg(&t)),
            );
            let host = Host {
                meminfo: crate::resize::host_memory(),
                group: g,
                cpu_milli,
                cores,
                load: load.unwrap_or_default(),
                disk_mib: rustix::fs::statvfs(&disk_dir)
                    .map(|s| {
                        let mib = |blocks: u64| blocks.saturating_mul(s.f_frsize) / (1024 * 1024);
                        (mib(s.f_blocks), mib(s.f_bavail))
                    })
                    .unwrap_or((0, 0)),
                memory_budget: crate::admission::Budget::of_host(&disk_dir),
                memory_pressure,
                cpu_overcommit: crate::resize::cpu_overcommit(),
            };
            (summarize(&host, sandboxes), m)
        })
        .await?;
        *meter = m;
        Ok(u)
    }
}

/// A gVisor sandbox's own cgroup: what it holds, its limit and its cores.
fn gvisor_sample(m: &mut CpuMeter, name: &str, now: Instant) -> Option<Sample> {
    let dir = crate::gvisor::cgroup_dir(name);
    let (memory_mib, usec) = crate::usage::cgroup_reading(&dir)?;
    Some(Sample {
        memory_mib: Some(memory_mib),
        memory_limit_mib: crate::usage::cgroup_limit_mib(&dir),
        memory_available_mib: None,
        host_mib: None,
        cpu_milli: usec.and_then(|u| m.milli(name, u, now)),
    })
}

/// Keeps `latest` filled from one `msb metrics --follow` until it ends.
async fn follow_msb(m: crate::sandbox::MsbCli, latest: Latest) {
    let mut child = match m.metrics_follow(EVERY) {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!("starting msb metrics: {e}");
            tokio::time::sleep(Duration::from_secs(30)).await;
            return;
        }
    };
    let Some(out) = child.stdout.take() else {
        return;
    };
    let mut lines = tokio::io::BufReader::new(out).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        if let Some((name, s)) = msb_metric(&line) {
            latest.lock().unwrap().insert(name, (s, Instant::now()));
        }
    }
    let status = child.wait().await;
    tracing::warn!("msb metrics ended ({status:?}); restarting it shortly");
    // An msb without metrics would otherwise be restarted every sample.
    tokio::time::sleep(Duration::from_secs(30)).await;
}
