//! Reading what the machine and its sandboxes use, from fixture copies of
//! the cgroup, /proc and microsandbox texts dined reads on a real host.

use dine::admission::Budget;
use dine::usage::{
    CpuMeter, Group, Host, Sample, Sandbox, cgroup_limit_mib, group, loadavg, msb_metric, summarize,
};
use dine::vitals::Store;
use dine_proto::{Resources, SandboxState, WorkspaceId};
use dine_proto::{VitalsEvent, VitalsEventKind};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn tree(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("dine-usage-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn put(dir: &Path, file: &str, text: &str) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join(file), text).unwrap();
}

const CPU_STAT: &str =
    "usage_usec 81234567\nuser_usec 60000000\nsystem_usec 21234567\nnr_periods 0\n";

#[test]
fn the_capped_slice_above_dined_is_the_group_it_reports() {
    let root = tree("capped");
    let slice = root.join("user.slice/user-1000.slice/user@1000.service/dine.slice");
    let service = slice.join("dined.service");
    put(&service, "memory.max", "max\n");
    put(&service, "memory.current", "1000\n");
    put(&slice, "memory.max", "34359738368\n");
    put(&slice, "memory.current", "12884901888\n");
    put(&slice, "cpu.stat", CPU_STAT);
    // A looser limit further up does not count.
    put(&root.join("user.slice"), "memory.max", "68719476736\n");
    put(&root.join("user.slice"), "memory.current", "99999999999\n");

    let own = "0::/user.slice/user-1000.slice/user@1000.service/dine.slice/dined.service\n";
    let g = group(&root, own).expect("a group");
    assert_eq!(g.memory_mib, 12 * 1024);
    assert_eq!(g.cap_mib, Some(32 * 1024));
    assert_eq!(g.cpu_usec, Some(81_234_567));
}

#[test]
fn without_a_cap_dineds_own_cgroup_is_the_group() {
    let root = tree("uncapped");
    let service = root.join("system.slice/dined.service");
    put(&service, "memory.max", "max\n");
    put(&service, "memory.current", "2147483648\n");
    put(&service, "cpu.stat", CPU_STAT);
    put(&root.join("system.slice"), "memory.max", "max\n");
    put(&root.join("system.slice"), "memory.current", "9999999999\n");

    let g = group(&root, "0::/system.slice/dined.service\n").expect("a group");
    assert_eq!((g.memory_mib, g.cap_mib), (2048, None));
}

#[test]
fn no_cgroup_v2_entry_means_no_group() {
    let root = tree("none");
    assert!(group(&root, "1:name=systemd:/\n").is_none());
    // The root cgroup has no memory.current of its own.
    assert!(group(&root, "0::/\n").is_none());
}

#[test]
fn cores_in_use_come_from_cpu_time_between_two_samples() {
    let mut m = CpuMeter::default();
    let t0 = Instant::now();
    assert_eq!(
        m.milli("dine", 10_000_000, t0),
        None,
        "one sample has no rate"
    );
    // 3 s of CPU time over 2 s of wall time: 1.5 cores.
    let t1 = t0 + Duration::from_secs(2);
    assert_eq!(m.milli("dine", 13_000_000, t1), Some(1500));
    // Each key keeps its own history.
    assert_eq!(m.milli("other", 1, t1), None);
    // A counter that went back (the sandbox restarted) starts over.
    let t2 = t1 + Duration::from_secs(2);
    assert_eq!(m.milli("dine", 500, t2), None);
    assert_eq!(
        m.milli("dine", 500 + 250_000, t2 + Duration::from_secs(1)),
        Some(250)
    );
}

/// One line of `msb metrics --follow`, as msb 0.7.15 writes it.
const MSB_LINE: &str = r#"{"name":"dine-w-1","state":"running","cpus":4,"timestamp":"2026-11-24T10:00:00+00:00","cpu_percent":137.5,"vcpu_time_ns":912000000000,"memory_bytes":734003200,"memory_available_bytes":3400000000,"memory_host_resident_bytes":1073741824,"memory_limit_bytes":4294967296,"disk_read_bytes":1,"disk_write_bytes":2,"net_rx_bytes":3,"net_tx_bytes":4,"upper_used_bytes":null,"upper_free_bytes":null,"upper_host_allocated_bytes":null,"uptime_secs":3600.5}"#;

#[test]
fn a_msb_metrics_line_gives_the_sandboxs_memory_in_use_and_cores() {
    let (name, s) = msb_metric(MSB_LINE).expect("parses");
    assert_eq!(name, "dine-w-1");
    assert_eq!(
        s,
        Sample {
            memory_mib: Some(700),
            memory_limit_mib: Some(4096),
            memory_available_mib: Some(3242),
            cpu_milli: Some(1375),
            host_mib: Some(1024),
        }
    );
}

/// msb can go on reporting a VM's size from before a live resize; dine
/// applied the resize itself, so its own size is the limit, and what the
/// guest uses is that size less what the guest reports available.
#[test]
fn the_limit_is_the_size_dine_gave_the_sandbox_not_what_msb_last_said() {
    let (_, s) = msb_metric(MSB_LINE).unwrap();
    // Grown live from 4 GB to 8 GB: the guest has 8 GB, 6.8 GB of it free.
    let grown = Sample {
        memory_available_mib: Some(6963),
        ..s
    };
    assert_eq!(
        grown.sized(8192),
        Sample {
            memory_mib: Some(8192 - 6963),
            memory_limit_mib: Some(8192),
            ..grown
        }
    );
    // A guest that reports no free memory keeps msb's own reading.
    let unreported = Sample {
        memory_available_mib: None,
        ..s
    };
    assert_eq!(unreported.sized(8192).memory_mib, Some(700));
    assert_eq!(unreported.sized(8192).memory_limit_mib, Some(8192));
    // Shrunk below what the guest still counts as free (it has not given
    // the memory back yet): msb's own reading, not a negative one.
    assert_eq!(grown.sized(4096).memory_mib, Some(700));
}

#[test]
fn unreported_guest_memory_falls_back_to_what_the_host_holds_for_it() {
    let line = MSB_LINE.replace(r#""memory_bytes":734003200"#, r#""memory_bytes":0"#);
    assert_eq!(msb_metric(&line).unwrap().1.memory_mib, Some(1024));
}

/// Where no cgroup per sandbox can be read (macOS), what msb says the VM
/// holds of the host counts; without it, what its guest uses.
#[test]
fn what_the_host_holds_for_a_vm_is_msbs_resident_reading_else_the_guests_use() {
    let (_, s) = msb_metric(MSB_LINE).unwrap();
    assert_eq!(s.held_mib(4096), Some(1024));
    let unreported = Sample {
        host_mib: None,
        ..s
    };
    assert_eq!(unreported.held_mib(4096), Some(4096 - 3242));
}

#[test]
fn exited_sandboxes_and_other_lines_are_not_samples() {
    let line = MSB_LINE.replace(r#""state":"running""#, r#""state":"exited""#);
    assert!(msb_metric(&line).is_none());
    assert!(msb_metric("No running sandboxes.").is_none());
}

#[test]
fn load_averages_read_from_proc_loadavg() {
    assert_eq!(loadavg("1.52 0.98 0.40 3/812 41234\n"), Some([152, 98, 40]));
    assert_eq!(loadavg(""), None);
}

fn sandbox(id: &str, state: SandboxState, gb: u32, sample: Option<(u32, u32)>) -> Sandbox {
    Sandbox {
        workspace: id.parse::<WorkspaceId>().unwrap(),
        state,
        size: Resources {
            cpus: 4,
            memory_mib: gb * 1024,
            disk_mib: Some(20 * 1024),
        },
        reserved: None,
        sample: sample.map(|(memory_mib, cpu_milli)| Sample {
            memory_mib: Some(memory_mib),
            memory_limit_mib: None,
            memory_available_mib: None,
            cpu_milli: Some(cpu_milli),
            host_mib: None,
        }),
    }
}

fn host() -> Host {
    Host {
        meminfo: Some((64 * 1024, 40 * 1024)),
        group: Some(Group {
            memory_mib: 9 * 1024,
            cap_mib: Some(32 * 1024),
            cpu_usec: Some(1),
        }),
        cpu_milli: Some(2500),
        cores: 16,
        load: [250, 180, 90],
        disk_mib: (500 * 1024, 300 * 1024),
        memory_budget: Budget::new(32 * 1024, None),
        memory_pressure: dine_proto::MemoryPressure::Ok,
        cpu_overcommit: 4.0,
    }
}

#[test]
fn committed_memory_is_what_running_sandboxes_units_may_use_against_what_the_host_backs() {
    let u = summarize(
        &host(),
        vec![
            sandbox("quiet000", SandboxState::Running, 16, Some((900, 50))),
            sandbox("parked00", SandboxState::Stopped, 8, None),
            sandbox("busy0000", SandboxState::Running, 24, Some((6000, 3200))),
        ],
    );
    // Two running sandboxes of 16 and 24 GB, each with its VM's own 512 MB,
    // under a 32 GB cap; 9 GB used.
    assert_eq!(u.memory.committed_mib, 40 * 1024 + 2 * 512);
    assert_eq!(u.memory.used_mib, 9 * 1024);
    assert_eq!(u.memory.cap_mib, Some(32 * 1024));
    // The cap less a tenth kept for the host: never more than can be backed.
    assert_eq!(u.memory.limit_mib, 32 * 1024 - 32 * 1024 / 10);
    assert_eq!(
        (u.memory.host_total_mib, u.memory.host_available_mib),
        (64 * 1024, 40 * 1024)
    );
    assert_eq!((u.cpu.committed, u.cpu.limit, u.cpu.cores), (8, 64, 16));
    assert_eq!(
        (u.cpu.used_milli, u.cpu.load_centi),
        (Some(2500), [250, 180, 90])
    );
    // Every sandbox's disk counts, stopped or not.
    assert_eq!(u.disk.committed_mib, 60 * 1024);
    assert_eq!(
        (u.disk.total_mib, u.disk.free_mib),
        (500 * 1024, 300 * 1024)
    );
    let order: Vec<_> = u
        .sandboxes
        .iter()
        .map(|s| s.workspace.to_string())
        .collect();
    assert_eq!(
        order,
        ["busy0000", "quiet000", "parked00"],
        "the heaviest first"
    );
    assert_eq!(u.sandboxes[0].memory_mib, Some(6000));
    assert_eq!(u.sandboxes[0].size.memory_mib, 24 * 1024);
}

#[test]
fn a_stopped_sandbox_shows_no_use_even_with_a_leftover_sample() {
    let u = summarize(
        &host(),
        vec![sandbox(
            "old00000",
            SandboxState::Stopped,
            4,
            Some((700, 10)),
        )],
    );
    assert_eq!(
        (u.sandboxes[0].memory_mib, u.sandboxes[0].cpu_milli),
        (None, None)
    );
}

#[test]
fn without_a_cgroup_the_machines_in_use_memory_counts() {
    let h = Host {
        group: None,
        ..host()
    };
    let u = summarize(&h, vec![]);
    assert_eq!(u.memory.used_mib, 24 * 1024);
    assert_eq!(u.memory.cap_mib, None);
}

fn reading(at_ms: u64, memory_mib: u32) -> dine_proto::Vitals {
    dine_proto::Vitals {
        at_ms,
        memory_mib: Some(memory_mib),
        memory_limit_mib: Some(4096),
        cpu_milli: Some(250),
        memory_max_mib: None,
        cpu_max_milli: None,
    }
}

const MIN: u64 = 60_000;
/// A minute boundary, in Unix ms.
const T0: u64 = 1_765_000_020_000;

fn sandbox_id(s: &str) -> WorkspaceId {
    s.parse().unwrap()
}

fn kinds(events: &[VitalsEvent]) -> Vec<(VitalsEventKind, Option<u32>)> {
    events
        .iter()
        .map(|e| (e.kind, e.memory_limit_mib))
        .collect()
}

#[test]
fn a_sandboxs_starts_stops_and_resizes_are_kept_across_restarts() {
    let root = tree("vitals-events");
    let id = sandbox_id("aaaa0001");
    let s = Store::new(root.clone());
    // Running, msb not reporting yet: it started at its size.
    s.observe(&id, true, 4096, None, T0).unwrap();
    s.observe(&id, true, 4096, Some(reading(T0 + 3_000, 700)), T0 + 3_000)
        .unwrap();
    // Grown live to 8 GB.
    let grown = dine_proto::Vitals {
        memory_limit_mib: Some(8192),
        ..reading(T0 + 6_000, 900)
    };
    s.observe(&id, true, 8192, Some(grown), T0 + 6_000).unwrap();
    s.oom(&id, T0 + 7_000, "cc1plus").unwrap();
    // dined restarts while it runs: no second start.
    let s = Store::new(root.clone());
    s.observe(&id, true, 8192, Some(grown), T0 + 9_000).unwrap();
    // It stopped while dined was down again.
    let s = Store::new(root.clone());
    s.observe(&id, false, 8192, None, T0 + 60_000).unwrap();
    s.observe(&id, false, 8192, None, T0 + 63_000).unwrap();
    let a = s
        .query(&id, Some(T0 - MIN), None, None, T0 + 63_000)
        .unwrap();
    assert_eq!(
        kinds(&a.events),
        [
            (VitalsEventKind::Start, Some(4096)),
            (VitalsEventKind::Resize, Some(8192)),
            (VitalsEventKind::Oom, None),
            (VitalsEventKind::Stop, None),
        ]
    );
    assert_eq!(a.events[2].process.as_deref(), Some("cc1plus"));
    assert_eq!(a.ooms, [T0 + 7_000], "for older apps");
    // A stopped sandbox has no current reading.
    assert_eq!(s.latest(&id, T0 + 63_000), None);
}

#[test]
fn without_a_range_a_sandbox_answers_its_last_15_minutes_of_readings() {
    let root = tree("vitals-recent");
    let id = sandbox_id("aaaa0001");
    let s = Store::new(root.clone());
    // Twenty minutes of readings, one every 3 s.
    for i in 0..400 {
        let at = T0 + i * 3_000;
        s.observe(&id, true, 4096, Some(reading(at, i as u32)), at)
            .unwrap();
    }
    let now = T0 + 399 * 3_000;
    let a = s.query(&id, None, None, None, now).unwrap();
    assert_eq!(a.step_ms, 0, "readings");
    assert_eq!(a.samples.last().unwrap().at_ms, now);
    assert!(a.samples.first().unwrap().at_ms > now - 15 * MIN);
    assert_eq!(a.samples.len(), 300, "15 minutes at one every 3 s");
    let v = a.samples.last().unwrap();
    assert_eq!(
        (
            v.memory_mib,
            v.memory_limit_mib,
            v.cpu_milli,
            v.memory_max_mib
        ),
        (Some(399), Some(4096), Some(250), None)
    );
    assert_eq!(a.kept_from_ms, Some(T0));
    // Another sandbox has none of them.
    let other = s
        .query(&sandbox_id("bbbb0002"), None, None, None, now)
        .unwrap();
    assert!(other.samples.is_empty() && other.kept_from_ms.is_none());
}

#[test]
fn a_range_comes_back_in_spans_with_average_and_peak() {
    let root = tree("vitals-spans");
    let id = sandbox_id("aaaa0001");
    let s = Store::new(root);
    for i in 0..1200 {
        let at = T0 + i * 3_000;
        let memory = if i == 10 { 3000 } else { 1000 };
        s.observe(&id, true, 4096, Some(reading(at, memory)), at)
            .unwrap();
    }
    let now = T0 + 3_600_000;
    let a = s.query(&id, Some(T0), Some(now - 1), Some(4), now).unwrap();
    assert_eq!(a.step_ms, 900_000);
    assert_eq!(a.samples.len(), 4);
    let first = a.samples[0];
    assert_eq!(
        (
            first.memory_max_mib,
            first.cpu_max_milli,
            first.memory_limit_mib
        ),
        (Some(3000), Some(250), Some(4096))
    );
    assert_eq!(first.memory_mib, Some(1007), "(299 x 1000 + 3000) / 300");
    // Clamped: never more than 5000 points, never fewer than one.
    let many = s
        .query(&id, Some(T0), Some(now), Some(1_000_000), now)
        .unwrap();
    assert!(many.samples.len() <= 5000);
    let one = s.query(&id, Some(T0), Some(now), Some(0), now).unwrap();
    assert_eq!(one.samples.len(), 1);
}

#[test]
fn the_latest_reading_counts_only_while_it_is_fresh() {
    let id = sandbox_id("aaaa0001");
    let s = Store::new(tree("vitals-latest"));
    let at = T0;
    assert_eq!(s.latest(&id, at), None);
    s.observe(&id, true, 4096, Some(reading(at - 3_000, 600)), at - 3_000)
        .unwrap();
    s.observe(&id, true, 4096, Some(reading(at, 700)), at)
        .unwrap();
    let v = s.latest(&id, at + 3_000).unwrap();
    assert_eq!((v.memory_mib, v.cpu_milli), (Some(700), Some(250)));
    // msb stopped reporting it: no current reading after a few seconds.
    assert_eq!(s.latest(&id, at + 11_000), None);
}

#[test]
fn removing_a_sandbox_deletes_its_history() {
    let root = tree("vitals-remove");
    let gone = sandbox_id("aaaa0001");
    let kept = sandbox_id("bbbb0002");
    let s = Store::new(root.clone());
    for id in [&gone, &kept] {
        s.observe(id, true, 4096, Some(reading(T0, 100)), T0)
            .unwrap();
    }
    s.remove(&gone);
    assert!(!root.join("aaaa0001").exists());
    let a = s.query(&gone, Some(0), None, None, T0).unwrap();
    assert!(a.samples.is_empty() && a.events.is_empty());
    assert_eq!(s.latest(&gone, T0), None);
    assert_eq!(
        s.query(&kept, Some(0), None, None, T0)
            .unwrap()
            .samples
            .len(),
        1
    );
}

#[test]
fn a_gvisor_sandboxs_memory_limit_is_its_cgroups_memory_max() {
    let root = tree("gvisor-limit");
    let capped = root.join("dine-aaaa0001");
    put(&capped, "memory.max", "4294967296\n");
    assert_eq!(cgroup_limit_mib(&capped), Some(4096));
    let open = root.join("dine-bbbb0002");
    put(&open, "memory.max", "max\n");
    assert_eq!(cgroup_limit_mib(&open), None, "no limit");
    assert_eq!(cgroup_limit_mib(&root.join("gone")), None);
}

#[test]
fn dine_ls_shows_memory_as_used_of_limit_and_cpu_in_cores() {
    use dine::vitals::{cpu_cell, memory_cell};
    let v = |memory_mib, memory_limit_mib, cpu_milli| dine_proto::Vitals {
        at_ms: 1,
        memory_mib,
        memory_limit_mib,
        cpu_milli,
        memory_max_mib: None,
        cpu_max_milli: None,
    };
    let busy = v(Some(3174), Some(8192), Some(1250));
    assert_eq!(
        (memory_cell(Some(busy)), cpu_cell(Some(busy))),
        ("3.1G/8G".into(), "1.25".into())
    );
    let small = v(Some(700), Some(1536), Some(5));
    assert_eq!(
        (memory_cell(Some(small)), cpu_cell(Some(small))),
        ("700M/1.5G".into(), "0.01".into())
    );
    assert_eq!(memory_cell(Some(v(Some(700), None, None))), "700M");
    assert_eq!(
        (memory_cell(None), cpu_cell(None)),
        ("-".into(), "-".into())
    );
    assert_eq!(cpu_cell(Some(v(None, None, None))), "-");
}

mod files {
    use super::tree;
    use dine::vitals_file::{
        FULL, Full, MINUTES, MINUTES_KEEP_S, Minute, append, compact, fold, range, read,
    };
    use std::path::Path;

    fn full(at_s: u32, memory_mib: u32, cpu_centi: u16) -> Full {
        Full {
            at_s,
            memory_mib: Some(memory_mib),
            cpu_centi: Some(cpu_centi),
        }
    }

    #[test]
    fn readings_and_minutes_read_back_as_written() {
        let dir = tree("vitals-roundtrip");
        let f = dir.join("full.bin");
        let unmeasured = Full {
            at_s: 4,
            memory_mib: None,
            cpu_centi: None,
        };
        append(&f, &[full(1, 700, 138), full(2, u32::MAX - 1, 0)]).unwrap();
        append(&f, &[unmeasured]).unwrap();
        assert_eq!(
            read::<Full>(&f).unwrap(),
            [full(1, 700, 138), full(2, u32::MAX - 1, 0), unmeasured]
        );
        // 8 bytes of header, then 10 per reading.
        assert_eq!(std::fs::metadata(&f).unwrap().len(), 8 + 3 * 10);
        let m = dir.join("minutes.bin");
        let minute = Minute {
            at_s: 60,
            memory_avg_mib: Some(650),
            memory_max_mib: Some(900),
            cpu_avg_centi: Some(25),
            cpu_max_centi: None,
        };
        append(&m, &[minute]).unwrap();
        assert_eq!(read::<Minute>(&m).unwrap(), [minute]);
        assert_eq!(std::fs::metadata(&m).unwrap().len(), 8 + 16);
        assert!(read::<Full>(&dir.join("missing.bin")).unwrap().is_empty());
        // A file of the other kind is not read as this one.
        assert!(read::<Full>(&m).is_err());
    }

    #[test]
    fn a_torn_last_record_is_ignored_then_cut_off_by_the_next_append() {
        let dir = tree("vitals-torn");
        let f = dir.join("full.bin");
        append(&f, &[full(1, 100, 1), full(2, 200, 2)]).unwrap();
        // A crash in the middle of writing the next one.
        let mut bytes = std::fs::read(&f).unwrap();
        bytes.extend_from_slice(&[9, 9, 9, 9]);
        std::fs::write(&f, &bytes).unwrap();
        assert_eq!(
            read::<Full>(&f).unwrap(),
            [full(1, 100, 1), full(2, 200, 2)]
        );
        append(&f, &[full(3, 300, 3)]).unwrap();
        assert_eq!(
            read::<Full>(&f).unwrap(),
            [full(1, 100, 1), full(2, 200, 2), full(3, 300, 3)]
        );
        // A crash while the header was written leaves a file that starts over.
        let g = dir.join("new.bin");
        std::fs::write(&g, *b"dv").unwrap();
        assert!(read::<Full>(&g).unwrap().is_empty());
        append(&g, &[full(5, 500, 5)]).unwrap();
        assert_eq!(read::<Full>(&g).unwrap(), [full(5, 500, 5)]);
    }

    #[test]
    fn a_reading_keeps_whole_seconds_and_hundredths_of_a_core() {
        let v = dine_proto::Vitals {
            at_ms: 1_765_000_000_999,
            memory_mib: Some(700),
            memory_limit_mib: Some(4096),
            cpu_milli: Some(1375),
            memory_max_mib: None,
            cpu_max_milli: None,
        };
        assert_eq!(Full::of(&v), full(1_765_000_000, 700, 138));
        let huge = dine_proto::Vitals {
            cpu_milli: Some(u32::MAX),
            memory_mib: None,
            ..v
        };
        let f = Full::of(&huge);
        assert_eq!((f.memory_mib, f.cpu_centi), (None, Some(u16::MAX - 1)));
    }

    #[test]
    fn readings_fold_into_minutes_with_their_average_and_peak() {
        let base = 1_765_000_040; // 20 s into a minute
        let minute = base - 20;
        let mut r = vec![
            // A partial first minute: 20 s in, three readings.
            full(base, 1000, 10),
            full(base + 3, 4000, 400),
            Full {
                at_s: base + 6,
                memory_mib: None,
                cpu_centi: None,
            },
            // The next minute: one reading, with no CPU measured.
            Full {
                at_s: minute + 61,
                memory_mib: Some(500),
                cpu_centi: None,
            },
        ];
        // A minute with nothing measured at all.
        r.push(Full {
            at_s: minute + 125,
            memory_mib: None,
            cpu_centi: None,
        });
        assert_eq!(
            fold(&r),
            [
                Minute {
                    at_s: minute,
                    memory_avg_mib: Some(2500),
                    memory_max_mib: Some(4000),
                    cpu_avg_centi: Some(205),
                    cpu_max_centi: Some(400),
                },
                Minute {
                    at_s: minute + 60,
                    memory_avg_mib: Some(500),
                    memory_max_mib: Some(500),
                    cpu_avg_centi: None,
                    cpu_max_centi: None,
                },
                Minute {
                    at_s: minute + 120,
                    memory_avg_mib: None,
                    memory_max_mib: None,
                    cpu_avg_centi: None,
                    cpu_max_centi: None,
                },
            ]
        );
    }

    const DAY: u32 = 24 * 3600;
    /// 7 s into a minute.
    const NOW: u32 = 1_765_000_020 + 7;

    /// 26 hours of readings every 30 s up to `NOW`, and minutes from long
    /// before: one 91 days old, one 89.
    fn seed(dir: &Path) -> Vec<Full> {
        let readings: Vec<Full> = (0..26 * 120)
            .rev()
            .map(|i| full(NOW - i * 30, 1000 + i % 7, (i % 5) as u16))
            .collect();
        append(&dir.join(FULL), &readings).unwrap();
        let old = |age: u32| Minute {
            at_s: NOW - 7 - age,
            memory_avg_mib: Some(1),
            memory_max_mib: Some(2),
            cpu_avg_centi: Some(3),
            cpu_max_centi: Some(4),
        };
        append(&dir.join(MINUTES), &[old(91 * DAY), old(89 * DAY)]).unwrap();
        readings
    }

    #[test]
    fn compaction_keeps_a_day_of_readings_and_90_days_of_minutes() {
        let dir = tree("vitals-compact");
        let readings = seed(&dir);
        compact(&dir, NOW).unwrap();
        // The cut: a day ago, to the minute.
        let cut = NOW - DAY - (NOW - DAY) % 60;
        let kept = read::<Full>(&dir.join(FULL)).unwrap();
        let (old, recent): (Vec<Full>, Vec<Full>) = readings.iter().partition(|r| r.at_s < cut);
        assert_eq!(kept, recent, "the last day, every reading");
        let minutes = read::<Minute>(&dir.join(MINUTES)).unwrap();
        assert!(
            minutes.iter().all(|m| m.at_s + MINUTES_KEEP_S > NOW),
            "older than 90 days dropped"
        );
        assert_eq!(minutes[0].at_s, NOW - 7 - 89 * DAY);
        assert_eq!(
            &minutes[1..],
            fold(&old).as_slice(),
            "the rest, by the minute"
        );
        // Run again: nothing changes.
        compact(&dir, NOW).unwrap();
        assert_eq!(read::<Full>(&dir.join(FULL)).unwrap(), recent);
        assert_eq!(read::<Minute>(&dir.join(MINUTES)).unwrap(), minutes);
    }

    #[test]
    fn a_compaction_cut_short_neither_loses_nor_counts_twice() {
        let done = tree("vitals-crash-done");
        seed(&done);
        compact(&done, NOW).unwrap();
        // A crash after the minutes were added but before full.bin was
        // rewritten, with the last minute torn on top.
        let cut = tree("vitals-crash-cut");
        let readings = seed(&cut);
        let edge = NOW - DAY - (NOW - DAY) % 60;
        let old: Vec<Full> = readings.into_iter().filter(|r| r.at_s < edge).collect();
        append(&cut.join(MINUTES), &fold(&old)).unwrap();
        let mut bytes = std::fs::read(cut.join(MINUTES)).unwrap();
        bytes.truncate(bytes.len() - 5);
        std::fs::write(cut.join(MINUTES), bytes).unwrap();
        compact(&cut, NOW).unwrap();
        for f in [FULL, MINUTES] {
            assert_eq!(
                std::fs::read(cut.join(f)).unwrap(),
                std::fs::read(done.join(f)).unwrap(),
                "{f}"
            );
        }
    }

    fn same(r: &Full) -> Minute {
        Minute {
            at_s: r.at_s,
            memory_avg_mib: r.memory_mib,
            memory_max_mib: r.memory_mib,
            cpu_avg_centi: r.cpu_centi,
            cpu_max_centi: r.cpu_centi,
        }
    }

    #[test]
    fn a_short_range_is_every_reading_in_it() {
        let dir = tree("vitals-range-raw");
        let readings: Vec<Full> = (0..100)
            .map(|i| full(NOW - 300 + i * 3, 700 + i, 5))
            .collect();
        append(&dir.join(FULL), &readings).unwrap();
        let s = range(&dir, NOW - 150, NOW, 1000).unwrap();
        assert_eq!(s.step_s, 0);
        let want: Vec<Minute> = readings
            .iter()
            .filter(|r| r.at_s >= NOW - 150 && r.at_s <= NOW)
            .map(same)
            .collect();
        assert_eq!(s.points, want);
        assert_eq!(s.kept_from_s, Some(NOW - 300));
        assert!(
            range(&tree("vitals-range-none"), 0, NOW, 10)
                .unwrap()
                .points
                .is_empty()
        );
    }

    #[test]
    fn a_long_range_comes_in_at_most_max_points_spans_with_their_average_and_peak() {
        let dir = tree("vitals-range-buckets");
        let from = NOW - 3600;
        // An hour every 3 s at 1000 MiB and a tenth of a core, but for one
        // reading of 8000 MiB and 4 cores.
        let readings: Vec<Full> = (0..1200)
            .map(|i| match i {
                400 => full(from + i * 3, 8000, 400),
                _ => full(from + i * 3, 1000, 10),
            })
            .collect();
        append(&dir.join(FULL), &readings).unwrap();
        let s = range(&dir, from, from + 3599, 10).unwrap();
        assert_eq!(s.step_s, 360);
        assert_eq!(s.points.len(), 10);
        assert!(s.points.windows(2).all(|p| p[1].at_s == p[0].at_s + 360));
        // The spike is in the fourth span (1200 to 1560 s): its peak shows,
        // its average barely moves.
        let spike = s.points[3];
        assert_eq!(
            (spike.memory_max_mib, spike.cpu_max_centi),
            (Some(8000), Some(400))
        );
        // (119 × 1000 + 8000) / 120, rounded.
        assert_eq!(spike.memory_avg_mib, Some(1058));
        assert_eq!(s.points[0].memory_max_mib, Some(1000));
        // A span holds whole readings: 1200 readings in 1000 points are
        // spans of 6 s, not 4.
        let fine = range(&dir, from, from + 3599, 1000).unwrap();
        assert_eq!((fine.step_s, fine.points.len()), (6, 600));
        // From the beginning of time: from the first reading kept.
        let all = range(&dir, 0, from + 3599, 10).unwrap();
        assert_eq!((all.step_s, all.points.len()), (360, 10));
        assert_eq!(all.points[0].at_s, from);
        // One point: the whole range.
        let one = range(&dir, from, from + 3599, 1).unwrap();
        assert_eq!(one.points.len(), 1);
        assert_eq!(one.points[0].memory_max_mib, Some(8000));
    }

    #[test]
    fn older_spans_come_from_minutes_and_never_count_a_minute_twice() {
        let dir = tree("vitals-range-minutes");
        let start = NOW - 7 - 3 * DAY; // a minute boundary
        // Three days ago: minutes for two hours.
        let minutes: Vec<Minute> = (0..120)
            .map(|i| Minute {
                at_s: start + i * 60,
                memory_avg_mib: Some(2000),
                memory_max_mib: Some(3000),
                cpu_avg_centi: Some(50),
                cpu_max_centi: Some(90),
            })
            .collect();
        // The last of them is also still in full.bin (a compaction cut
        // short), where its readings say otherwise.
        let overlap = start + 119 * 60;
        append(&dir.join(MINUTES), &minutes).unwrap();
        let readings: Vec<Full> = (0..20).map(|i| full(overlap + i * 3, 100, 1)).collect();
        append(&dir.join(FULL), &readings).unwrap();
        let s = range(&dir, start, start + 2 * 3600 - 1, 1000).unwrap();
        assert_eq!(s.step_s, 60, "minutes are the finest there is");
        assert_eq!(s.points.len(), 120);
        assert_eq!(s.points[0].memory_max_mib, Some(3000));
        assert_eq!(s.points[0].cpu_avg_centi, Some(50));
        let last = s.points[119];
        assert_eq!(
            (last.memory_avg_mib, last.memory_max_mib),
            (Some(100), Some(100)),
            "the readings, not the minute as well"
        );
        assert_eq!(s.kept_from_s, Some(start));
    }
}

#[test]
fn a_range_names_how_far_back_it_starts() {
    use dine::vitals::range_from;
    let now = T0;
    assert_eq!(range_from("1h", now), Ok(now - 3_600_000));
    assert_eq!(range_from("24h", now), Ok(now - 24 * 3_600_000));
    assert_eq!(range_from("7d", now), Ok(now - 7 * 24 * 3_600_000));
    assert_eq!(range_from("30d", now), Ok(now - 30 * 24 * 3_600_000));
    assert_eq!(range_from("all", now), Ok(0));
    assert!(
        range_from("2w", now)
            .unwrap_err()
            .contains("1h, 24h, 7d, 30d or all")
    );
}

#[test]
fn dine_ls_over_a_range_shows_the_peak_memory_and_average_cores() {
    use dine::vitals::summary_cells;
    let span = |avg, max, cpu| dine_proto::Vitals {
        at_ms: T0,
        memory_mib: Some(avg),
        memory_limit_mib: Some(8192),
        cpu_milli: Some(cpu),
        memory_max_mib: Some(max),
        cpu_max_milli: Some(4000),
    };
    assert_eq!(
        summary_cells(&[span(2000, 6200, 250)]),
        ("6.1G".into(), "0.25".into())
    );
    // Two readings (no spans): the higher, and the mean.
    let raw = |m, cpu| dine_proto::Vitals {
        memory_max_mib: None,
        cpu_max_milli: None,
        ..span(m, 0, cpu)
    };
    assert_eq!(
        summary_cells(&[raw(700, 100), raw(900, 300)]),
        ("900M".into(), "0.20".into())
    );
    assert_eq!(summary_cells(&[]), ("-".into(), "-".into()));
}

/// While one sandbox's files are held by a compaction that cannot finish
/// (its disk stuck), the current readings that `list` shows, and the
/// sampler's writes for another sandbox, never wait for them.
#[test]
fn the_current_reading_never_waits_for_a_sandboxs_files() {
    use dine::vitals_file::FULL;
    use std::os::unix::fs::OpenOptionsExt;
    let busy = sandbox_id("aaaa0001");
    let quiet = sandbox_id("bbbb0002");
    let s = std::sync::Arc::new(Store::new(tree("vitals-busy")));
    for id in [&busy, &quiet] {
        s.observe(id, true, 4096, Some(reading(T0, 700)), T0)
            .unwrap();
    }
    // Its readings file gives up no bytes until the test lets it.
    let full = s.dir(&busy).join(FULL);
    std::fs::remove_file(&full).unwrap();
    let made = std::process::Command::new("mkfifo")
        .arg(&full)
        .status()
        .unwrap();
    assert!(made.success());
    let worker = std::thread::spawn({
        let (s, busy) = (s.clone(), busy.clone());
        move || s.compact(&busy, (T0 / 1000) as u32)
    });
    // It opens for writing once the compaction reads it, holding the files.
    let nonblock = rustix::fs::OFlags::NONBLOCK.bits() as i32;
    let held = loop {
        match std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(nonblock)
            .open(&full)
        {
            Ok(f) => break f,
            Err(e) if e.raw_os_error() == Some(rustix::io::Errno::NXIO.raw_os_error()) => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) => panic!("{e}"),
        }
    };
    let (done, finished) = std::sync::mpsc::channel();
    let checks = std::thread::spawn({
        let (s, busy, quiet) = (s.clone(), busy.clone(), quiet.clone());
        move || {
            assert!(s.latest(&busy, T0).is_some());
            assert!(s.latest(&quiet, T0).is_some());
            s.observe(&quiet, true, 4096, Some(reading(T0, 700)), T0)
                .unwrap();
            done.send(()).unwrap();
        }
    });
    // Waiting for the files at all would be waiting forever.
    let answered = finished.recv_timeout(Duration::from_secs(30));
    drop(held);
    worker.join().unwrap().unwrap();
    checks.join().unwrap();
    assert!(answered.is_ok(), "waited for the busy sandbox's files");
}

#[test]
fn a_macs_cpu_use_comes_from_its_cpu_ticks() {
    // host_statistics' ticks: user, system, idle, nice.
    let mut m = CpuMeter::default();
    assert_eq!(
        m.host_ticks([1000, 500, 8500, 0], 8),
        None,
        "the first reading has nothing to compare"
    );
    // 300 user + 100 system + 0 nice busy of 1000 ticks: 40% of 8 cores.
    assert_eq!(m.host_ticks([1300, 600, 9100, 0], 8), Some(3200));
    // An idle stretch.
    assert_eq!(m.host_ticks([1300, 600, 10100, 0], 8), Some(0));
    // No tick passed: nothing to say.
    assert_eq!(m.host_ticks([1300, 600, 10100, 0], 8), None);
    // The 32-bit counters wrap around: 100 user and 100 idle ticks.
    let mut m = CpuMeter::default();
    assert_eq!(m.host_ticks([u32::MAX - 49, 0, 0, 0], 8), None);
    assert_eq!(m.host_ticks([50, 0, 100, 0], 8), Some(4000));
}
