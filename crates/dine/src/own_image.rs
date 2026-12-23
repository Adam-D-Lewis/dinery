//! This machine's own sandbox image: the base with its owner's setup
//! script run in it as root (`dine machine set --setup-script FILE`), for
//! tools every sandbox should have that the base lacks. New sandboxes start
//! from it once it is built; sandboxes made before keep their disks.
//!
//! The script runs in a VM restored from the base, never on the host: with
//! no credential, no host folder and a new sandbox's network rules (the
//! public internet, not the host, the cloud's metadata services or the
//! machine's own addresses). Its image is named after the base and the
//! script, so a new script or an update that changes the base makes a new
//! one, and a build that fails leaves the last one that worked in use.
//! msb machines only: a gVisor machine boots no VM to run it in, and a
//! Sprite runs the base recipe itself.

use crate::sandbox::{As, Backend};
use dine_proto::{SetupFailure, SetupScript};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// What every image of this kind is named with: `dine-own-<hash>:image`,
/// each in a group of its own, as msb removes a group's first snapshot only
/// once it is the last.
pub const PREFIX: &str = "dine-own-";
/// Bump when the way the script runs changes, so every machine builds its
/// image again.
const RECIPE: &str = "1";
const BUILDER: &str = "dine-own-builder";
/// More than any setup script needs; msb passes a file, not an argument.
pub const MAX_BYTES: usize = 256 * 1024;
/// How much of what the script printed is kept and shown.
const OUTPUT_BYTES: usize = 16 * 1024;
/// A script still running after this is stopped and its build fails.
const DEADLINE: Duration = Duration::from_secs(60 * 60);
/// Where the script is in the builder while it runs.
const GUEST_SCRIPT: &str = "/root/dine-setup";
/// The last line the builder prints: the script's exit status.
const EXIT: &str = "dine-setup: exit ";

/// Why a script cannot be set, in plain words.
pub fn check(script: &str) -> Result<(), String> {
    if script.trim().is_empty() {
        return Err("the setup script is empty (use none to remove it)".into());
    }
    if script.len() > MAX_BYTES {
        return Err(format!("the setup script is over {} KiB", MAX_BYTES / 1024));
    }
    if script.contains('\0') {
        return Err("the setup script holds a NUL byte".into());
    }
    Ok(())
}

pub fn sha256(script: &[u8]) -> String {
    data_encoding::HEXLOWER.encode(&Sha256::digest(script))
}

/// The image `script` makes from base snapshot `base`.
pub fn image(base: &str, script: &[u8]) -> String {
    let mut h = Sha256::new();
    for part in [RECIPE.as_bytes(), base.as_bytes(), script] {
        h.update((part.len() as u64).to_be_bytes());
        h.update(part);
    }
    let hex = data_encoding::HEXLOWER.encode(&h.finalize());
    format!("{PREFIX}{}:image", &hex[..16])
}

/// A character that changes how text around it shows without showing
/// itself: bidirectional overrides and isolates, zero-width characters, the
/// soft hyphen and the byte order mark.
fn invisible(c: char) -> bool {
    matches!(c, '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
}

/// What the owner sees of a build's output: control characters (terminal
/// escapes among them) and invisible ones removed, and only its end when it
/// is long.
pub fn clean_output(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .filter(|c| *c == '\n' || *c == '\t' || !(c.is_control() || invisible(*c)))
        .collect();
    if clean.len() <= OUTPUT_BYTES {
        return clean;
    }
    let mut start = clean.len() - OUTPUT_BYTES;
    while !clean.is_char_boundary(start) {
        start += 1;
    }
    format!("...\n{}", &clean[start..])
}

/// What dined keeps of the image: the one built last, and the last build
/// that failed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub built: Option<String>,
    /// The base snapshot `built` was made from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub built_on: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<SetupFailure>,
}

/// The script and the state, as files in dined's data directory, readable
/// by dined's user only.
pub struct Store {
    script: PathBuf,
    build: PathBuf,
    state: PathBuf,
}

impl Store {
    pub fn new(data: &Path) -> Store {
        Store {
            script: data.join("setup-script"),
            build: data.join("setup-script.build"),
            state: data.join("own-image.json"),
        }
    }

    /// A private copy of `script` for one build, so the image named after
    /// those bytes is made from them though the script changes meanwhile.
    pub fn for_build(&self, script: &[u8]) -> std::io::Result<&Path> {
        crate::fsutil::write_private(&self.build, script)?;
        Ok(&self.build)
    }

    /// The script set, if one is.
    pub fn script(&self) -> Option<Vec<u8>> {
        std::fs::read(&self.script).ok()
    }

    /// Sets the script, or removes it with `None`.
    pub fn set_script(&self, script: Option<&str>) -> std::io::Result<()> {
        match script {
            Some(s) => crate::fsutil::write_private(&self.script, s.as_bytes()),
            None => match std::fs::remove_file(&self.script) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            },
        }
    }

    /// The kept state; none when there is none or it cannot be read.
    pub fn state(&self) -> State {
        std::fs::read(&self.state)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, s: &State) -> std::io::Result<()> {
        crate::fsutil::write_private(&self.state, &serde_json::to_vec(s)?)
    }

    /// What the owner is shown: the script set, the image new sandboxes
    /// start from, and how the build of the one wanted went. `building`:
    /// the image being built now.
    pub fn status(&self, base: &str, building: Option<&str>) -> SetupScript {
        let script = self.script();
        let state = self.state();
        let wanted = script.as_deref().map(|s| image(base, s));
        let image = script.as_ref().and(state.built);
        SetupScript {
            sha256: script.as_deref().map(sha256),
            image_base: image.as_ref().and(state.built_on),
            image,
            building: building.is_some() && building == wanted.as_deref(),
            failed: state
                .failed
                .filter(|f| wanted.as_deref() == Some(f.image.as_str())),
            wanted,
        }
    }
}

/// Removes a builder VM a build left (dined stopped during it), so none
/// runs on with the internet and its memory.
pub async fn clear_builder(backend: &Backend) {
    if matches!(backend.state(BUILDER).await, Ok(s) if s != crate::sandbox::VmState::Missing)
        && let Err(e) = backend.remove(BUILDER).await
    {
        tracing::warn!("removing the image builder an earlier build left: {e:#}");
    }
}

/// Builds `image` from the base: restores it into a builder VM, runs the
/// script at `script` there as root, and keeps the VM's disk as the image
/// (one of the same name left from before is replaced). On failure, why,
/// with the end of what the script printed; the builder is gone either way.
pub async fn build(backend: &Backend, script: &Path, image: &str) -> Result<(), String> {
    let (group, member) = image
        .split_once(':')
        .ok_or_else(|| format!("{image} is not a snapshot name"))?;
    let built = async {
        crate::base::ensure(backend, |_| {}).await?;
        let _ = backend.remove(BUILDER).await;
        // A new sandbox's network rules, with no credential and no folder.
        let policy = dine_proto::Policy {
            memory_mib: 2048,
            ..dine_proto::Policy::default()
        };
        backend
            .restore(crate::base::BASE, BUILDER, &policy, Vec::new(), &[], None)
            .await?;
        backend.copy_in(script, BUILDER, GUEST_SCRIPT).await?;
        // A script with no #! line runs in sh, as a shell runs one.
        let run = format!(
            "chmod 700 {GUEST_SCRIPT} && cd / && {GUEST_SCRIPT} </dev/null >{GUEST_SCRIPT}.log 2>&1; s=$?; \
             tail -c {OUTPUT_BYTES} {GUEST_SCRIPT}.log; shred -u {GUEST_SCRIPT} {GUEST_SCRIPT}.log 2>/dev/null; \
             rm -f {GUEST_SCRIPT} {GUEST_SCRIPT}.log; echo; echo \"{EXIT}$s\""
        );
        backend
            .exec_limited(BUILDER, As::Root, &["sh", "-c", &run], Some(DEADLINE))
            .await
    }
    .await;
    let out = match built {
        Ok(out) => out,
        Err(e) => {
            let _ = backend.remove(BUILDER).await;
            return Err(clean_output(&format!("{e:#}")));
        }
    };
    let (printed, status) = out.trim_end().rsplit_once(EXIT).unwrap_or((&out, "?"));
    if status.trim() != "0" {
        let _ = backend.remove(BUILDER).await;
        return Err(clean_output(&format!(
            "{}\nthe setup script exited with status {}",
            printed.trim_end(),
            status.trim()
        )));
    }
    // A snapshot of this name a lost state left: msb makes none over it.
    if backend.snapshot_exists(image).await.unwrap_or(false)
        && let Err(e) = backend.remove_snapshot(image).await
    {
        let _ = backend.remove(BUILDER).await;
        return Err(clean_output(&format!(
            "replacing the image {image} left from before: {e:#}"
        )));
    }
    let sealed = crate::base::seal(backend, BUILDER, group, member).await;
    if sealed.is_err() {
        let _ = backend.remove(BUILDER).await;
    }
    sealed.map_err(|e| clean_output(&format!("keeping the image: {e:#}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_script_or_a_new_base_makes_a_new_image() {
        let a = image("dine-base:v11", b"apt-get install -y sqlite3\n");
        assert!(a.starts_with("dine-own-") && a.ends_with(":image"), "{a}");
        assert_eq!(a, image("dine-base:v11", b"apt-get install -y sqlite3\n"));
        assert_ne!(a, image("dine-base:v12", b"apt-get install -y sqlite3\n"));
        assert_ne!(
            a,
            image("dine-base:v11", b"apt-get install -y sqlite3 jq\n")
        );
        // Where one part ends and the next begins counts.
        assert_ne!(image("ab", b"c"), image("a", b"bc"));
    }

    #[test]
    fn output_shown_holds_no_terminal_escapes_and_only_its_end() {
        let out = clean_output("ok\x1b]0;title\x07\n\x1b[31mred\x1b[0m\tdone\r\n");
        assert_eq!(out, "ok]0;title\n[31mred[0m\tdone\n");
        // Text that would show reversed, or hide a word, shows as it is.
        let out = clean_output("rm -rf \u{202e}fdp.exe\u{200b} \u{2066}x\u{2069}\u{feff}");
        assert_eq!(out, "rm -rf fdp.exe x");
        let long = format!("{}é{}", "a".repeat(OUTPUT_BYTES), "b".repeat(10));
        let shown = clean_output(&long);
        assert!(shown.starts_with("...\n") && shown.ends_with("bbbbbbbbbb"));
        assert!(shown.len() <= OUTPUT_BYTES + 4, "{}", shown.len());
    }

    #[test]
    fn an_empty_huge_or_binary_script_is_refused() {
        assert!(check("apt-get install -y sqlite3\n").is_ok());
        assert!(check(" \n").is_err());
        assert!(check(&"x".repeat(MAX_BYTES + 1)).is_err());
        assert!(check("echo a\0b").is_err());
    }
}
