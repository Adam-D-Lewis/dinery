//! The gVisor backend's pure parts: the container spec it hands runsc, the
//! addresses it gives sandboxes, and the name servers they use.

use dine::gvisor::{first_free, guest_net, nameservers, spec};
use dine_proto::{Policy, PolicyChange};
use std::net::Ipv4Addr;
use std::path::Path;

#[test]
fn the_spec_limits_cpu_and_memory_and_joins_the_sandbox_network() {
    let p = dine::policy::apply(
        &Policy::default(),
        &PolicyChange::Resources {
            cpus: Some(3),
            memory_mib: Some(768),
        },
    )
    .unwrap();
    let s = spec(
        "dine-abcd1234",
        &p,
        Path::new("/run/netns/dine-abcd1234"),
        Path::new("/store/sandboxes/dine-abcd1234/resolv.conf"),
    );
    let r = &s["linux"]["resources"];
    assert_eq!(r["memory"]["limit"], 768 * 1024 * 1024);
    assert_eq!(r["cpu"]["quota"], 300_000);
    assert_eq!(r["cpu"]["period"], 100_000);
    let net: Vec<_> = s["linux"]["namespaces"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["type"] == "network")
        .collect();
    assert_eq!(net.len(), 1);
    assert_eq!(net[0]["path"], "/run/netns/dine-abcd1234");
    assert_eq!(s["root"]["readonly"], false);
    assert_eq!(s["hostname"], "dine-abcd1234");
    let resolv = s["mounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["destination"] == "/etc/resolv.conf")
        .unwrap();
    assert!(resolv["options"].as_array().unwrap().contains(&"ro".into()));
}

#[test]
fn every_sandbox_gets_its_own_link_and_the_lowest_free_one_is_reused() {
    let (h0, g0) = guest_net(0);
    let (h1, g1) = guest_net(1);
    assert_eq!(
        (h0, g0),
        (Ipv4Addr::new(198, 18, 0, 1), Ipv4Addr::new(198, 18, 0, 2))
    );
    assert_eq!(
        (h1, g1),
        (Ipv4Addr::new(198, 18, 0, 5), Ipv4Addr::new(198, 18, 0, 6))
    );
    let (h, _) = guest_net(16383);
    assert_eq!(
        h,
        Ipv4Addr::new(198, 18, 255, 253),
        "the last link stays in 198.18/16"
    );
    assert_eq!(first_free(&[]), Some(0));
    assert_eq!(first_free(&[0, 1, 3]), Some(2));
    let all: Vec<u16> = (0..16384).collect();
    assert_eq!(first_free(&all), None);
}

/// A stand-in runsc that answers `state` with `status`, or fails.
fn fake_runsc(dir: &Path, status: Option<&str>) -> std::path::PathBuf {
    let p = dir.join("runsc");
    let body = match status {
        Some(s) => format!("echo '{{\"id\":\"x\",\"status\":\"{s}\"}}'"),
        None => "echo 'container does not exist' >&2; exit 1".into(),
    };
    std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&p, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    p
}

#[tokio::test]
async fn a_sandbox_with_a_disk_is_stopped_unless_runsc_says_it_runs() {
    use dine::gvisor::Gvisor;
    use dine::sandbox::VmState;
    let tmp = std::env::temp_dir().join(format!("dine-gvisor-state-{}", std::process::id()));
    let store = tmp.join("store");
    std::fs::create_dir_all(&tmp).unwrap();
    let gone = Gvisor::new(fake_runsc(&tmp, Some("running")), &store);
    assert_eq!(gone.state("dine-abcd1234").await.unwrap(), VmState::Missing);
    std::fs::create_dir_all(store.join("sandboxes/dine-abcd1234/upper")).unwrap();
    // After a host reboot runsc knows nothing, but the disk is still there.
    let rebooted = Gvisor::new(fake_runsc(&tmp, None), &store);
    assert_eq!(
        rebooted.state("dine-abcd1234").await.unwrap(),
        VmState::Stopped
    );
    let crashed = Gvisor::new(fake_runsc(&tmp, Some("stopped")), &store);
    assert_eq!(
        crashed.state("dine-abcd1234").await.unwrap(),
        VmState::Stopped
    );
    let up = Gvisor::new(fake_runsc(&tmp, Some("running")), &store);
    assert_eq!(up.state("dine-abcd1234").await.unwrap(), VmState::Running);
    let _ = std::fs::remove_dir_all(&tmp);
}

/// runsc that does not answer (a loaded host, as dined restarts and
/// checks every sandbox at once) says nothing of the sandbox: its state is
/// unknown, never stopped, or dined would boot a running sandbox again and
/// end every program in it.
#[tokio::test]
async fn a_sandbox_runsc_does_not_answer_for_is_not_taken_as_stopped() {
    use dine::gvisor::Gvisor;
    let tmp = std::env::temp_dir().join(format!("dine-gvisor-slow-{}", std::process::id()));
    let store = tmp.join("store");
    std::fs::create_dir_all(store.join("sandboxes/dine-abcd1234/upper")).unwrap();
    let p = tmp.join("runsc");
    std::fs::write(&p, "#!/bin/sh\nexec sleep 60\n").unwrap();
    std::fs::set_permissions(&p, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let slow = Gvisor::new(&p, &store);
    let state = slow.state("dine-abcd1234").await;
    assert!(state.is_err(), "{state:?}");
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn sandboxes_use_the_hosts_public_name_servers_or_public_ones() {
    let systemd = "nameserver 192.0.2.53\nnameserver 2001:db8::53\nnameserver 192.0.2.54\n";
    assert_eq!(
        nameservers(systemd),
        vec![Ipv4Addr::new(192, 0, 2, 53), Ipv4Addr::new(192, 0, 2, 54)]
    );
    // A local or private resolver is out of the sandbox's reach.
    let stub = "# managed\nnameserver 127.0.0.53\nnameserver 10.0.0.2\noptions edns0\n";
    assert_eq!(
        nameservers(stub),
        vec![Ipv4Addr::new(1, 1, 1, 1), Ipv4Addr::new(8, 8, 8, 8)]
    );
}

// ISO-9: a gVisor sandbox's writable layer lives in an ext4 image of its
// disk size, made sparse, so the space is taken only as it is written and
// never past the size.
#[test]
fn a_sandbox_disk_is_an_ext4_image_of_its_size() {
    let dir = std::env::temp_dir().join(format!(
        "dine-gvisor-disk-{}-{}",
        std::process::id(),
        crate::common::unique()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let img = dir.join("disk.img");
    dine::gvisor::make_disk_image(&img, 64).unwrap();
    let meta = std::fs::metadata(&img).unwrap();
    assert_eq!(meta.len(), 64 << 20, "its size is the disk's");
    use std::os::unix::fs::MetadataExt;
    assert!(
        meta.blocks() * 512 < 32 << 20,
        "sparse: {} blocks",
        meta.blocks()
    );
    let bytes = std::fs::read(&img).unwrap();
    assert_eq!(&bytes[1080..1082], &[0x53, 0xef], "an ext2/3/4 superblock");
    let _ = std::fs::remove_dir_all(&dir);
}
