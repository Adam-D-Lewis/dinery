//! The owner's setup script (`dine machine set --setup-script FILE`): run
//! as root in a copy of the base to make the machine's own image, which new
//! sandboxes start from once built. Against the stand-in `msb`, which runs
//! the script in the builder VM's directory (tests/fake-msb.sh).

use crate::common;
use common::fake::{PROMPT, WIDGET, World};
use common::{SHELL, TempDir};
use dine_proto::AgentId;
use std::time::{Duration, Instant};

/// Installs a tool `nb` into the image and says so.
const GOOD: &str = "#!/bin/sh\nset -e\nmkdir -p \"$ROOT/usr/local/bin\"\necho nb > \"$ROOT/usr/local/bin/nb\"\necho installed nb\n";
/// Fails as apt does on a package that is not there.
const BAD: &str = "echo 'E: Unable to locate package nosuch'\nexit 100\n";

struct Said {
    ok: bool,
    text: String,
}

fn dine(w: &World, args: &[&str]) -> Said {
    let out = w.d.run(args, "");
    Said {
        ok: out.status.success(),
        text: format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    }
}

/// `dine machine set --setup-script` with `script`.
fn set(w: &World, script: &str) -> Said {
    let dir = TempDir::new("dine-setup-script");
    let f = dir.join("setup.sh");
    std::fs::write(&f, script).unwrap();
    dine(
        w,
        &["machine", "set", "--setup-script", f.to_str().unwrap()],
    )
}

/// The snapshot sandbox `id`'s VM was restored from.
fn made_from(w: &World, id: &AgentId) -> String {
    let f = w.guest(id).parent().unwrap().join("from");
    std::fs::read_to_string(f).unwrap().trim().to_owned()
}

fn has_tool(w: &World, id: &AgentId) -> bool {
    w.guest(id).join("usr/local/bin/nb").exists()
}

fn images(w: &World) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(w.msb.join("snapshots"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("dine-own-"))
        .collect();
    v.sort();
    v
}

async fn new(w: &World, extra: &[&str]) -> AgentId {
    let mut args = vec![
        WIDGET,
        PROMPT,
        "--agent",
        "claude",
        "--cred",
        "anthropic",
        "--memory",
        "1G",
    ];
    args.extend_from_slice(extra);
    let id = w.d.new_agent(&args);
    w.wait_running(&id).await;
    id
}

async fn until(what: &str, w: &World, mut ok: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !ok() {
        assert!(Instant::now() < deadline, "never {what}\n{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn new_sandboxes_start_from_the_image_the_script_built_and_others_keep_theirs() {
    let w = World::start();
    w.add_credential();
    let before = new(&w, &[]).await;

    let said = set(&w, GOOD);
    assert!(
        said.ok && said.text.contains("Built dine-own-"),
        "{}",
        said.text
    );
    let image = images(&w);
    assert_eq!(image.len(), 1, "{image:?}");

    let after = new(&w, &[]).await;
    assert_eq!(made_from(&w, &after), image[0]);
    assert!(
        has_tool(&w, &after),
        "the new sandbox has the script's tool"
    );
    // Made before: its own disk, untouched.
    assert_eq!(made_from(&w, &before), dine::base::BASE);
    assert!(!has_tool(&w, &before));
    // A bare sandbox gets nothing of its owner's: the plain base.
    let bare =
        w.d.new_agent(&["--agent", SHELL, "--bare", "--memory", "1G"]);
    w.wait_running(&bare).await;
    assert_eq!(made_from(&w, &bare), dine::base::BASE);
    assert!(!has_tool(&w, &bare));

    let shown = dine(&w, &["machine", "show"]);
    assert!(shown.text.contains("Setup script: set"), "{}", shown.text);
    assert!(
        shown
            .text
            .contains(&format!("New sandboxes start from: {}", image[0])),
        "{}",
        shown.text
    );
    // The builder was made with a new sandbox's network rules, no folder
    // and no credential, and is gone.
    let calls = std::fs::read_to_string(w.msb.join("calls")).unwrap();
    let boot = calls
        .lines()
        .find(|l| l.starts_with("restore") && l.contains("--name dine-own-builder"))
        .unwrap();
    assert!(
        boot.contains("--net-default deny") && boot.contains("deny@host") && !boot.contains(" -v "),
        "{boot}"
    );
    assert!(
        !calls
            .lines()
            .any(|l| l.starts_with("modify dine-own-builder")),
        "the builder was given secrets"
    );
    assert!(!w.msb.join("vms/dine-own-builder").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_script_shows_its_output_and_new_sandboxes_keep_the_last_image_that_worked() {
    let w = World::start();
    w.add_credential();
    assert!(set(&w, GOOD).ok);
    let good = images(&w);

    let said = set(&w, BAD);
    assert!(!said.ok, "{}", said.text);
    assert!(
        said.text.contains("E: Unable to locate package nosuch")
            && said.text.contains("exited with status 100")
            && said.text.contains(&good[0]),
        "{}",
        said.text
    );
    let id = new(&w, &[]).await;
    assert_eq!(made_from(&w, &id), good[0]);
    assert!(has_tool(&w, &id));
    let shown = dine(&w, &["machine", "show"]);
    assert!(
        shown.text.contains("failed") && shown.text.contains("Unable to locate package nosuch"),
        "{}",
        shown.text
    );
    assert_eq!(images(&w), good, "the image that worked is kept");

    // Fixed: built, and the failure is forgotten.
    let fixed = format!("{GOOD}echo fixed\n");
    assert!(set(&w, &fixed).ok);
    let shown = dine(&w, &["machine", "show"]);
    assert!(!shown.text.contains("failed"), "{}", shown.text);
    assert_eq!(
        images(&w).len(),
        1,
        "the image no sandbox starts from is deleted"
    );
    assert_ne!(images(&w), good);
}

#[tokio::test(flavor = "multi_thread")]
async fn removing_the_script_puts_new_sandboxes_back_on_the_base_and_deletes_its_image() {
    let w = World::start();
    w.add_credential();
    assert!(set(&w, GOOD).ok);
    assert_eq!(images(&w).len(), 1);
    let said = dine(&w, &["machine", "set", "--setup-script", "none"]);
    assert!(said.ok, "{}", said.text);
    until("deleted", &w, || images(&w).is_empty()).await;
    let id = new(&w, &[]).await;
    assert_eq!(made_from(&w, &id), dine::base::BASE);
    assert!(!has_tool(&w, &id));
    let shown = dine(&w, &["machine", "show"]);
    assert!(shown.text.contains("Setup script: none"), "{}", shown.text);
}

/// An update that changes the base wants an image this machine has not
/// built: dined builds it when it starts. Stood in for by deleting the image.
#[tokio::test(flavor = "multi_thread")]
async fn dined_builds_the_image_when_it_starts_without_it() {
    let mut w = World::start();
    assert!(set(&w, GOOD).ok);
    let image = images(&w);
    std::fs::remove_dir_all(w.msb.join("snapshots").join(&image[0])).unwrap();
    w.d.restart();
    until("built again", &w, || images(&w) == image).await;
    let shown = dine(&w, &["machine", "show"]);
    assert!(
        shown
            .text
            .contains(&format!("New sandboxes start from: {}", image[0])),
        "{}",
        shown.text
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_empty_script_is_refused_and_another_machines_script_is_not_set_from_here() {
    let w = World::start();
    let said = set(&w, "\n");
    assert!(!said.ok && said.text.contains("empty"), "{}", said.text);
    let said = dine(
        &w,
        &[
            "--on",
            "elsewhere",
            "machine",
            "set",
            "--setup-script",
            "none",
        ],
    );
    assert!(
        !said.ok && said.text.contains("not for this machine's own setup"),
        "{}",
        said.text
    );
}

/// dined lost which image it built (its record gone) while the image is
/// still there: the next build replaces it, as msb makes no snapshot over
/// one of the same name.
#[tokio::test(flavor = "multi_thread")]
async fn a_lost_record_builds_over_the_image_left_from_before() {
    let mut w = World::start();
    assert!(set(&w, GOOD).ok);
    let image = images(&w);
    std::fs::remove_file(w.d.home.join("data/own-image.json")).unwrap();
    w.d.restart();
    until("built again", &w, || {
        dine(&w, &["machine", "show"])
            .text
            .contains(&format!("New sandboxes start from: {}", image[0]))
    })
    .await;
    assert_eq!(images(&w), image);
}
