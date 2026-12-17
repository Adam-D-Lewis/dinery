//! Resizing a sandbox's CPUs, memory and disk. `plan` says what would
//! happen; `resize` does it: live through `msb modify`, or a restart on the
//! sandbox's own disk that resumes its agents.

use super::Daemon;
use crate::model::Workspace;
use crate::policy::apply;
use crate::resize::{Facts, boot_max, cpu_overcommit, machine, meminfo, plan};
use crate::sandbox::{As, Backend, Host, Kind, Modify};
use dine_proto::{
    Capacity, Policy, PolicyChange, Resize, ResizeHow, ResizePlan, Resources, SandboxState,
    WorkspaceId,
};
use std::sync::Arc;

impl Daemon {
    /// The boot maxima for a VM with `p` (`resize::boot_max`).
    pub(super) fn boot_max(&self, msb: &Backend, p: &Policy) -> (u32, u32) {
        let m = machine(&msb.disk_dir());
        boot_max(Host::here(), &m, p.cpus, p.memory_mib)
    }

    /// The machine's room, and what this machine's other live sandboxes
    /// hold. Memory is in the terms `plan` compares a guest's size against:
    /// what others hold counts their VMs' own memory too (`admission`), and
    /// the limit leaves out this sandbox's VM's own.
    fn capacity(&self, msb: &Backend, except: &WorkspaceId) -> Capacity {
        let m = machine(&msb.disk_dir());
        let budget = crate::admission::Budget::of_host(&msb.disk_dir());
        let (mut others, mut cpus) = (0, 0);
        let all = self.workspaces.lock().unwrap();
        for w in all.values() {
            if self.holds(w) && &w.id != except {
                others += 1;
                cpus += w.policy.cpus;
            }
        }
        // What the others really hold, as admission counts it.
        let held = self
            .holders(&all, except)
            .iter()
            .map(|h| h.reserved_mib)
            .fold(0, u32::saturating_add);
        drop(all);
        Capacity {
            cpus: m.cpus,
            memory_mib: m.memory_mib,
            memory_free_mib: m.memory_free_mib,
            memory_limit_mib: budget
                .available_mib()
                .saturating_sub(crate::units::VM_OVERHEAD_MIB),
            cpus_limit: (f64::from(m.cpus) * cpu_overcommit()) as u32,
            disk_free_mib: m.disk_free_mib,
            disk_floor_mib: crate::disk::space(&msb.disk_dir())
                .map_or(0, |(total, _)| crate::disk::floor_mib(total)),
            others,
            others_cpus: cpus,
            others_memory_mib: held,
        }
    }

    async fn plan_for(&self, msb: &Backend, w: &Workspace, r: &Resize) -> ResizePlan {
        let name = w.id.sandbox_name();
        let running = w.state == SandboxState::Running;
        let boot_max = match running {
            true => msb.boot_max(&name).await.unwrap_or_else(|e| {
                tracing::warn!("reading the boot maxima of {name}: {e:#}");
                None
            }),
            false => None,
        };
        let memory_used_mib = match running {
            true => msb
                .exec(&name, As::Root, &["cat", "/proc/meminfo"])
                .await
                .ok()
                .and_then(|t| meminfo(&t))
                .map(|(total, available)| total.saturating_sub(available)),
            false => None,
        };
        let kind = msb.kind();
        let machine = self.name();
        let facts = Facts {
            machine: &machine,
            host: Host::here(),
            kind,
            state: w.state,
            current: current(kind, &w.policy),
            boot_max,
            memory_used_mib,
            capacity: self.capacity(msb, &w.id),
        };
        plan(&facts, r)
    }

    pub(super) async fn resize_plan(
        &self,
        id: &WorkspaceId,
        r: &Resize,
    ) -> anyhow::Result<ResizePlan> {
        let w = self.require(id)?;
        let msb = self.msb_for(&w)?;
        Ok(self.plan_for(&msb, &w, r).await)
    }

    /// Plans `r` and applies it. A restart runs in the background and
    /// reports through the workspace's state, like a policy change.
    pub(super) async fn resize(
        self: &Arc<Self>,
        id: &WorkspaceId,
        r: &Resize,
    ) -> anyhow::Result<ResizePlan> {
        let held = self.lock_for(id).lock_owned().await;
        let w = self.require(id)?;
        let msb = self.msb_for(&w)?;
        let plan = self.plan_for(&msb, &w, r).await;
        if let Some(why) = &plan.refused {
            anyhow::bail!("{why}");
        }
        // A restart ends everything in the sandbox: never over work running.
        if plan.how == ResizeHow::Restart
            && w.state == dine_proto::SandboxState::Running
            && let Some(why) = self.work_running(&w, None).await
        {
            anyhow::bail!(
                "{id} needs a restart for these sizes, which would cut off work: {why}. Try again once it is done"
            );
        }
        let (from, to) = (plan.current, plan.target);
        let mut policy = apply(
            &w.policy,
            &PolicyChange::Resources {
                cpus: Some(to.cpus),
                memory_mib: Some(to.memory_mib),
            },
        )?;
        policy.disk_mib = to.disk_mib;
        let delta = Resize {
            cpus: (to.cpus != from.cpus).then_some(to.cpus),
            memory_mib: (to.memory_mib != from.memory_mib).then_some(to.memory_mib),
            disk_mib: to.disk_mib.filter(|_| to.disk_mib != from.disk_mib),
        };
        let name = id.sandbox_name();
        match (plan.how, msb.kind()) {
            (ResizeHow::Unchanged, _) => {}
            (_, Kind::Sprite) => anyhow::bail!("a Sprite's size cannot change yet"),
            (ResizeHow::Live, Kind::Msb) => {
                // The VM's unit holds the larger of the two sizes while the
                // guest changes, so it is never killed for memory it was given.
                let (old, new) = (from.memory_mib, to.memory_mib);
                msb.set_unit_memory(&name, old.max(new)).await?;
                let m = Modify {
                    resize: delta,
                    ..Modify::default()
                };
                msb.modify(&name, &m).await?;
                self.update(id, |w| w.policy = policy);
                if new < old {
                    msb.set_unit_memory(&name, new).await?;
                }
            }
            (ResizeHow::NextStart, Kind::Msb) => {
                let m = Modify {
                    resize: delta,
                    boot_max: Some(self.boot_max(&msb, &policy)),
                    ..Modify::default()
                };
                msb.modify(&name, &m).await?;
                self.update(id, |w| w.policy = policy);
            }
            (ResizeHow::Restart, Kind::Msb) => {
                let boot_max = self.boot_max(&msb, &policy);
                let memory_mib = policy.memory_mib;
                let Some(w) = self.update(id, |w| w.policy = policy) else {
                    anyhow::bail!("no workspace {id}");
                };
                self.set_state(
                    id,
                    SandboxState::Restarting,
                    Some("restarting with the new sizes".into()),
                );
                self.stop_monitors(id);
                let d = self.clone();
                let id = id.clone();
                tokio::spawn(async move {
                    let _held = held;
                    let result = async {
                        let m = Modify {
                            resize: delta,
                            boot_max: Some(boot_max),
                            restart: Some(memory_mib),
                            ..Modify::default()
                        };
                        msb.modify(&name, &m).await?;
                        d.boot(&msb, &w, super::lifecycle::Fresh::No).await?;
                        let why =
                            super::lifecycle::cut_off("Your sandbox restarted with new sizes");
                        d.resume_agents(&msb, &id, Some(&why), false).await
                    }
                    .await;
                    d.finish(&id, result).await;
                });
            }
            // gVisor takes new limits when it boots the same disk again.
            (_, Kind::Gvisor) => {
                self.update(id, |w| {
                    w.policy = policy;
                    w.pending_policy = true;
                });
                drop(held);
                if plan.how == ResizeHow::Restart {
                    tokio::spawn(self.clone().rebuild(id.clone()));
                }
            }
        }
        Ok(plan)
    }
}

/// A sandbox's sizes as its policy records them. msb disks start at the
/// base's size and change only through a resize; gVisor disks have none.
pub(super) fn current(kind: Kind, p: &Policy) -> Resources {
    Resources {
        cpus: p.cpus,
        memory_mib: p.memory_mib,
        disk_mib: match kind {
            Kind::Msb => Some(p.disk_mib.unwrap_or(crate::base::DISK_MIB)),
            Kind::Gvisor | Kind::Sprite => None,
        },
    }
}
