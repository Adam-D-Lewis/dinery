//! Measures every running sandbox's working set every `EVERY`, whether or
//! not anyone watches, for admission and for what the app shows
//! (`crate::memory`).

use super::Daemon;
use crate::admission::Holder;
use crate::memory::{Psi, Sample, Tracker, reserved, slice_dir, unit_working_set, working_set};
use crate::model::Workspace;
use dine_proto::{MachineMemory, MemoryPressure, SandboxMemory, SandboxState, WorkspaceId};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How often working sets are read.
pub const EVERY: Duration = Duration::from_secs(5);

/// The cgroup v2 mount; `DINE_CGROUP_ROOT` stands in for it in tests.
fn cgroup_root() -> PathBuf {
    std::env::var_os("DINE_CGROUP_ROOT").map_or_else(|| "/sys/fs/cgroup".into(), PathBuf::from)
}

/// `memory::RESUME_CALM`, or what `RESUME_CALM_ENV` says.
fn resume_calm() -> Duration {
    use crate::memory::{RESUME_CALM, RESUME_CALM_ENV};
    let text = std::env::var(RESUME_CALM_ENV).ok();
    match crate::pause::setting(RESUME_CALM_ENV, text.as_deref(), RESUME_CALM) {
        Ok(c) => c.unwrap_or(Duration::ZERO),
        Err(e) => {
            tracing::warn!("{e}; resuming after {RESUME_CALM:?} of ok memory pressure");
            RESUME_CALM
        }
    }
}

impl Daemon {
    pub(super) async fn working_set_loop(self: Arc<Self>) {
        let mut tick = tokio::time::interval(EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut warned: Option<Instant> = None;
        let calm_for = resume_calm();
        // Since when pressure has been ok, or the last resume after it.
        let mut calm: Option<Instant> = None;
        loop {
            tick.tick().await;
            let running: Vec<(String, u32)> = self
                .workspaces
                .lock()
                .unwrap()
                .values()
                .filter(|w| w.state == SandboxState::Running)
                .map(|w| (w.id.sandbox_name(), w.policy.memory_mib))
                .collect();
            let msb = self.msb_samples.clone();
            let gvisor = matches!(self.msb, crate::sandbox::Backend::Gvisor(_));
            let (read, psi) = tokio::task::spawn_blocking(move || {
                let root = cgroup_root();
                let own = std::fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
                let slice = slice_dir(&root, &own);
                if let Some(slice) = &slice {
                    crate::memory::deprioritize(slice);
                }
                let psi = slice
                    .as_deref()
                    .and_then(crate::memory::manager_dir)
                    .and_then(|m| std::fs::read_to_string(m.join("memory.pressure")).ok())
                    .and_then(|t| Psi::parse(&t));
                let at = Instant::now();
                let read = running
                    .into_iter()
                    .filter_map(|(name, size_mib)| {
                        let ws = match gvisor {
                            true => unit_working_set(&crate::gvisor::cgroup_dir(&name)).map(|b| {
                                Sample {
                                    mib: u32::try_from(b >> 20).unwrap_or(u32::MAX),
                                    up: None,
                                }
                            }),
                            // A host with no cgroup per sandbox (macOS):
                            // what msb reports the VM holds.
                            false => slice
                                .as_deref()
                                .and_then(|s| working_set(s, &name))
                                .or_else(|| {
                                    let held =
                                        super::usage::fresh(&msb, &name, at)?.held_mib(size_mib)?;
                                    Some(Sample {
                                        mib: held,
                                        up: None,
                                    })
                                }),
                        };
                        Some((name, ws?))
                    })
                    .collect::<Vec<_>>();
                (read, psi)
            })
            .await
            .unwrap_or_default();
            let now = Instant::now();
            {
                let mut t = self.memory.lock().unwrap();
                t.retain(|n| read.iter().any(|(m, _)| m == n));
                for (name, mib) in &read {
                    t.record(name, *mib, now);
                }
            }
            let used = read.iter().map(|(_, m)| m.mib).fold(0, u32::saturating_add);
            let budget = crate::admission::Budget::of_host(&self.msb.disk_dir());
            let level = crate::memory::pressure(used, &budget, psi);
            let was = std::mem::replace(&mut *self.memory_pressure.lock().unwrap(), level);
            if level != was {
                let psi = psi.unwrap_or_default();
                tracing::warn!(
                    "memory pressure {was:?} -> {level:?}: sandboxes use {used} MiB of the {} MiB this machine gives them; tasks stalled for memory {:.1}% (some) and {:.1}% (full) of the last 10 s",
                    budget.available_mib(),
                    psi.some_avg10,
                    psi.full_avg10
                );
                self.changed();
            }
            calm = match level {
                MemoryPressure::Ok => Some(calm.unwrap_or(now)),
                _ => None,
            };
            if !self.draining()
                && calm.is_some_and(|t| now.duration_since(t) >= calm_for)
                && let Some((id, why, counted, cost)) = self.unfinished_to_resume(&budget)
            {
                tracing::info!(
                    "{id}: resuming after its memory pause: {why}; memory pressure has been Ok for {calm_for:?} and sandboxes count for {counted} MiB of the {} MiB this machine gives them, room for the {cost} MiB it may use",
                    budget.available_mib()
                );
                // One at a time: the next ones wait for calm samples again.
                calm = Some(now);
                tokio::spawn(
                    self.clone()
                        .resume(id, super::lifecycle::Resume::Unfinished),
                );
            }
            if self.draining() || level < MemoryPressure::High {
                continue;
            }
            // One at a time: the next sample shows whether it was enough.
            match self
                .pause_least_recent(dine_proto::PauseReason::Memory)
                .await
            {
                Some(id) => tracing::warn!(
                    "sandboxes use {used} MiB of the {} MiB this machine backs for them: paused {id}, the least recently active idle one",
                    budget.available_mib()
                ),
                None if warned.is_none_or(|t| now.duration_since(t) > Duration::from_secs(60)) => {
                    warned = Some(now);
                    tracing::warn!(
                        "sandboxes use {used} MiB of the {} MiB this machine backs for them, and none is idle to pause: {}",
                        budget.available_mib(),
                        self.why_none_pausable(dine_proto::PauseReason::Memory)
                    );
                }
                None => {}
            }
        }
    }

    /// The sandbox paused for memory longest ago that left work unfinished
    /// (`pause::left_unfinished`), why, what live sandboxes count for and
    /// what it may use, when it fits next to them (`memory::room_to_resume`)
    /// and admission takes it. Each live sandbox counts at what it uses, one
    /// still warming up (just resumed or booting) at least at its limit, so
    /// one resume's growth is never mistaken for room. The oldest waits for
    /// room; none behind it goes first.
    fn unfinished_to_resume(
        &self,
        budget: &crate::admission::Budget,
    ) -> Option<(WorkspaceId, String, u32, u32)> {
        let all = self.workspaces.lock().unwrap();
        let counted = {
            let t = self.memory.lock().unwrap();
            let now = Instant::now();
            all.values()
                .filter(|w| self.holds(w))
                .map(|w| {
                    let name = w.id.sandbox_name();
                    let latest = t.latest(&name).unwrap_or(0);
                    match t.peak(&name, now) {
                        Some(_) => latest,
                        None => latest.max(crate::admission::Budget::cost(w.policy.memory_mib)),
                    }
                })
                .fold(0, u32::saturating_add)
        };
        let (w, why) = all
            .values()
            .filter(|w| w.state == SandboxState::Stopped)
            .filter(|w| {
                w.paused
                    .as_ref()
                    .is_some_and(|p| p.why == dine_proto::PauseReason::Memory)
            })
            .filter_map(|w| Some((w, crate::pause::left_unfinished(w)?)))
            .min_by_key(|(w, _)| w.paused.as_ref().map(|p| p.at_ms))?;
        let cost = crate::admission::Budget::cost(w.policy.memory_mib);
        if !crate::memory::room_to_resume(counted, cost, budget) {
            return None;
        }
        if let Err(e) = self.admit(&all, &w.id, w.policy.memory_mib) {
            tracing::debug!("{}: not resumed yet: {e:#}", w.id);
            return None;
        }
        Some((w.id.clone(), why, counted, cost))
    }

    /// The machine's memory as a whole: what live sandboxes hold and use
    /// against what it gives them, and how short it is.
    pub(crate) fn machine_memory(&self) -> MachineMemory {
        let budget = crate::admission::Budget::of_host(&self.msb.disk_dir());
        let live: Vec<SandboxMemory> = {
            let all = self.workspaces.lock().unwrap();
            let t = self.memory.lock().unwrap();
            let now = Instant::now();
            all.values()
                .filter(|w| self.holds(w))
                .map(|w| self.memory_of(&t, w, now))
                .collect()
        };
        MachineMemory {
            held_mib: live
                .iter()
                .map(|m| m.reserved_mib)
                .fold(0, u32::saturating_add),
            used_mib: live
                .iter()
                .filter_map(|m| m.used_mib)
                .fold(0, u32::saturating_add),
            available_mib: budget.available_mib(),
            cap_mib: budget.cap_mib,
            reserve_mib: budget.reserve_mib,
            pressure: self.pressure(),
        }
    }

    /// How short the machine is of memory, as of the last sample.
    pub(crate) fn pressure(&self) -> MemoryPressure {
        *self.memory_pressure.lock().unwrap()
    }

    /// What sandbox `w` holds of the machine's memory now.
    pub(crate) fn sandbox_memory(&self, w: &Workspace) -> SandboxMemory {
        self.memory_of(&self.memory.lock().unwrap(), w, Instant::now())
    }

    fn memory_of(&self, t: &Tracker, w: &Workspace, now: Instant) -> SandboxMemory {
        let limit = crate::admission::Budget::cost(w.policy.memory_mib);
        let name = w.id.sandbox_name();
        let live = self.holds(w);
        SandboxMemory {
            reserved_mib: match live {
                true => reserved(limit, t.peak(&name, now)),
                false => 0,
            },
            used_mib: t.latest(&name).filter(|_| live),
            limit_mib: limit,
        }
    }

    /// The live sandboxes in `all` but `except`, and what each holds.
    pub(super) fn holders(
        &self,
        all: &std::collections::BTreeMap<WorkspaceId, Workspace>,
        except: &WorkspaceId,
    ) -> Vec<Holder> {
        let t = self.memory.lock().unwrap();
        let now = Instant::now();
        all.values()
            .filter(|w| &w.id != except && self.holds(w))
            .map(|w| {
                let m = self.memory_of(&t, w, now);
                Holder {
                    sandbox: w.id.to_string(),
                    name: match w.projects.is_empty() {
                        true => w.name.clone(),
                        false => w
                            .projects
                            .iter()
                            .map(|p| p.name.as_str())
                            .collect::<Vec<_>>()
                            .join(", "),
                    },
                    reserved_mib: m.reserved_mib,
                    used_mib: m.used_mib,
                    idle: self.is_pausable(w),
                }
            })
            .collect()
    }

    /// Whether `dine pause` would pause `w` now to give its memory back:
    /// the very rule it applies (`pause::check`), so a refusal never offers
    /// a sandbox the pause then refuses.
    pub(super) fn is_pausable(&self, w: &Workspace) -> bool {
        self.seen().check(w, dine_proto::PauseReason::Asked).is_ok()
    }
}
