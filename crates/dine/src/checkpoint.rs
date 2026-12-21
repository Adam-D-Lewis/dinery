//! Checkpoints: what a sandbox's projects hold, saved so no crash loses it.
//!
//! In the guest, `SAVE` records each project's working tree (committed or
//! not, untracked files included, ignored files not) as a commit on a
//! hidden ref, `refs/dine/checkpoints/<unix ms>`, whose parent is HEAD. It
//! never touches HEAD, the index or the files, and nothing pushes the ref:
//! `git push` sends branches and tags, never `refs/dine/*`.
//!
//! dined copies each new checkpoint out of the sandbox, as a git bundle,
//! into a bare repository per project on the host (`Store`). So a sandbox
//! whose disk is lost can be rebuilt from there, and its files can be
//! downloaded while it is down. The agents' conversations (the harnesses'
//! session files) are copied out with them.
//!
//! Every script takes its paths as arguments and runs as the agent user.

use dine_proto::WorkspaceId;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Where checkpoint refs live in a project's repository.
pub const REFS: &str = "refs/dine/checkpoints";

/// `sh -c SAVE sh <dir> <stamp>`: prints `new <commit>`, `same <commit>`
/// when nothing changed since the last checkpoint, or nothing for a folder
/// that is not a git repository. Keeps the newest 100.
///
/// The project's own config runs none of its commands here: fsmonitor and
/// hooks are off, and every filter driver it names (`filter.<d>.*`) is
/// emptied and made optional, so files are saved as they are. A guest
/// that hangs anyway is cut off by dined's deadline.
pub const SAVE: &str = r#"set -e
cd "$1" 2>/dev/null || exit 0
git rev-parse --git-dir >/dev/null 2>&1 || exit 0
n=0
add() { export "GIT_CONFIG_KEY_$n=$1" "GIT_CONFIG_VALUE_$n=$2"; n=$((n + 1)); }
add core.fsmonitor false
add core.hooksPath /dev/null
add core.untrackedCache false
git config --name-only --get-regexp '^filter\.' 2>/dev/null |
  sed -n 's/^filter\.\(.*\)\.[^.]*$/\1/p' | sort -u >"$(git rev-parse --absolute-git-dir)/dine-filters" || true
while IFS= read -r d; do
  add "filter.$d.clean" ""
  add "filter.$d.smudge" ""
  add "filter.$d.process" ""
  add "filter.$d.required" false
done <"$(git rev-parse --absolute-git-dir)/dine-filters"
rm -f "$(git rev-parse --absolute-git-dir)/dine-filters"
export GIT_CONFIG_COUNT=$n
export GIT_AUTHOR_NAME=dine GIT_AUTHOR_EMAIL=checkpoint@dine.invalid
export GIT_COMMITTER_NAME=dine GIT_COMMITTER_EMAIL=checkpoint@dine.invalid
gd=$(git rev-parse --absolute-git-dir)
idx="$gd/dine-checkpoint-index"
rm -f "$idx"
if [ -f "$gd/index" ]; then cp "$gd/index" "$idx"; fi
GIT_INDEX_FILE="$idx" git add -A
tree=$(GIT_INDEX_FILE="$idx" git write-tree)
rm -f "$idx"
last=$(git for-each-ref --sort=-refname --count=1 --format='%(objectname) %(refname)' refs/dine/checkpoints)
if [ -n "$last" ] && [ "$(git rev-parse "${last%% *}^{tree}")" = "$tree" ]; then
  echo "same $last"
  exit 0
fi
branch=$(git symbolic-ref -q --short HEAD || true)
msg="dine checkpoint $2 on ${branch:-a detached HEAD}"
if head=$(git rev-parse -q --verify HEAD); then
  commit=$(echo "$msg" | git commit-tree "$tree" -p "$head")
else
  commit=$(echo "$msg" | git commit-tree "$tree")
fi
git update-ref "refs/dine/checkpoints/$2" "$commit"
git for-each-ref --sort=-refname --format='%(refname)' refs/dine/checkpoints | tail -n +101 |
  while read -r r; do git update-ref -d "$r"; done
echo "new $commit"
"#;

/// `sh -c BUNDLE sh <dir> <ref> <basis>`: a git bundle of the checkpoint on
/// stdout, holding only what is new since `basis` (a commit the host
/// already has, or `-`).
pub const BUNDLE: &str = r#"cd "$1" || exit 1
if [ "$3" != - ] && git cat-file -e "$3^{commit}" 2>/dev/null; then
  exec git bundle create -q - "$2" "^$3"
fi
exec git bundle create -q - "$2"
"#;

/// `sh -c RESTORE sh <dir> <commit>`: the files become the checkpoint's,
/// HEAD stays, and the index matches HEAD, so the checkpoint's changes show
/// as uncommitted. Files the checkpoint lacks but git tracked are removed;
/// untracked ones are kept. Save a checkpoint first: this replaces files.
pub const RESTORE: &str = r#"set -e
cd "$1"
git cat-file -e "$2^{commit}"
git read-tree -u --reset "$2"
git reset -q 2>/dev/null || git read-tree --empty
"#;

/// `sh -c CLONE sh <bundle> <dir> <commit> <branch> <origin>`: a project
/// made again from a checkpoint bundle: its branch at the checkpoint's
/// parent, the checkpoint's files on top, and `origin` (or none for `-`).
pub const CLONE: &str = r#"set -e
git init -q "$2"
cd "$2"
git fetch -q "$1" "refs/dine/checkpoints/*:refs/dine/checkpoints/*"
if git rev-parse -q --verify "$3^" >/dev/null; then
  if [ -n "$4" ]; then git checkout -q -B "$4" "$3^"; else git checkout -q --detach "$3^"; fi
fi
git read-tree -u --reset "$3"
git reset -q 2>/dev/null || git read-tree --empty
if [ "$5" != - ]; then git remote add origin "$5"; fi
"#;

/// `sh -c HOME_STATE sh <home>`: the harnesses' session files (the agents'
/// conversations) as a gzipped tar on stdout, or nothing when there are none.
pub const HOME_STATE: &str = r#"cd "$1" || exit 1
set --
for d in .claude/projects .codex/sessions; do
  if [ -e "$d" ]; then set -- "$@" "$d"; fi
done
[ $# -gt 0 ] || exit 0
exec tar -czf - "$@"
"#;

/// `sh -c HOME_RESTORE sh <home>`: unpacks `HOME_STATE` from stdin.
pub const HOME_RESTORE: &str = r#"mkdir -p "$1" && exec tar -xzf - -C "$1""#;

/// What `SAVE` printed.
#[derive(Debug, PartialEq, Eq)]
pub enum Saved {
    New(String),
    /// Nothing changed since the newest checkpoint: its commit and ref.
    Same {
        commit: String,
        reference: String,
    },
    NotARepository,
}

pub fn parse_save(out: &str) -> Saved {
    let line = out.lines().last().unwrap_or("").trim();
    match line.split_once(' ') {
        Some(("new", c)) if is_hex(c) => Saved::New(c.to_owned()),
        Some(("same", rest)) => match rest.split_once(' ') {
            Some((c, r)) if is_hex(c) && r.starts_with(REFS) => Saved::Same {
                commit: c.to_owned(),
                reference: r.to_owned(),
            },
            _ => Saved::NotARepository,
        },
        _ => Saved::NotARepository,
    }
}

fn is_hex(s: &str) -> bool {
    (40..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// One checkpoint the host holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkpoint {
    pub project: String,
    /// The ref's last part: when it was taken, in Unix milliseconds.
    pub id: String,
    pub commit: String,
    pub at_ms: u64,
    /// The branch the project was on, if any.
    pub branch: Option<String>,
}

/// The host's copy of every sandbox's checkpoints: a bare repository per
/// project, and the latest session files, under `root/<workspace>/`.
#[derive(Clone)]
pub struct Store {
    root: PathBuf,
}

impl Store {
    pub fn new(root: PathBuf) -> Store {
        Store { root }
    }

    /// Where sandbox `ws`'s checkpoints are kept.
    pub fn dir(&self, ws: &WorkspaceId) -> PathBuf {
        self.root.join(ws.to_string())
    }

    fn repo(&self, ws: &WorkspaceId, project: &str) -> PathBuf {
        self.dir(ws).join(format!("{project}.git"))
    }

    /// The latest session files of a sandbox's agents.
    pub fn home(&self, ws: &WorkspaceId) -> PathBuf {
        self.dir(ws).join("home.tar.gz")
    }

    /// Where a download of a sandbox's files is built.
    pub fn download(&self, ws: &WorkspaceId) -> PathBuf {
        self.dir(ws).join("files.tar.gz")
    }

    /// Where a pack of a sandbox's work is built (`WorkPack`).
    pub fn pack(&self, ws: &WorkspaceId) -> PathBuf {
        self.dir(ws).join("resume.sh")
    }

    /// A scratch file for one transfer.
    pub fn scratch(&self, ws: &WorkspaceId, name: &str) -> anyhow::Result<PathBuf> {
        let dir = self.dir(ws);
        std::fs::create_dir_all(&dir)?;
        Ok(dir.join(format!(".{name}.tmp")))
    }

    /// Takes in a bundle from the guest. The guest produced this file, so it
    /// is untrusted: it must be a real git bundle, and its objects are
    /// checked (the guest made them).
    pub fn take(&self, ws: &WorkspaceId, project: &str, bundle: &Path) -> anyhow::Result<()> {
        self.take_within(ws, project, bundle, STORE_QUOTA)
    }

    /// `take`, keeping everything the host holds for sandbox `ws` within
    /// `quota` bytes and the disk above its floor: older checkpoints are
    /// dropped and pruned to make room, and a bundle that still does not
    /// fit is refused. The bundle must carry exactly one checkpoint.
    pub fn take_within(
        &self,
        ws: &WorkspaceId,
        project: &str,
        bundle: &Path,
        quota: u64,
    ) -> anyhow::Result<()> {
        // `git fetch <path>` reads a file whose contents are a gitfile
        // pointer (`gitdir: <path>`) as another repository, not a bundle, and
        // would fetch refs out of it. A sandbox could point one at another
        // workspace's store and steal its checkpoints. Require a real bundle,
        // identified by its signature line, and reject anything else (a
        // gitfile pointer, or any loose text) before fetching.
        anyhow::ensure!(
            is_git_bundle(bundle)?,
            "dined refused a checkpoint from the sandbox that is not a git bundle: {}",
            bundle.display()
        );
        let repo = self.repo(ws, project);
        if !repo.join("HEAD").exists() {
            std::fs::create_dir_all(&repo)?;
            git(&repo, &["init", "-q", "--bare"])?;
        }
        let file = bundle.display().to_string();
        // Defence in depth: the bundle is well formed and the host already
        // has whatever it is thin against. The fetch below checks every
        // object it carries (transfer.fsckObjects).
        git(&repo, &["bundle", "verify", &file])?;
        // Exactly the one checkpoint taken: never the guest's other refs.
        let heads = git(&repo, &["bundle", "list-heads", &file])?;
        let refs: Vec<&str> = heads
            .lines()
            .filter_map(|l| l.split_whitespace().nth(1))
            .collect();
        let [one] = refs[..] else {
            anyhow::bail!(
                "a checkpoint bundle must carry one checkpoint, and this one has {} refs",
                refs.len()
            );
        };
        // Named by the time dined took it (13 digits of Unix ms), never
        // later than now: a guest cannot make its own checkpoint the
        // latest for good.
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
        anyhow::ensure!(
            one.strip_prefix(REFS)
                .and_then(|r| r.strip_prefix('/'))
                .filter(|s| s.len() == 13 && s.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|s| s.parse::<u64>().ok())
                .is_some_and(|t| t <= now_ms + 60_000),
            "a checkpoint bundle must carry one checkpoint, not {one}"
        );
        let spec = format!("{one}:{one}");
        // Room for it: within the sandbox's quota, the disk above its floor.
        let incoming = std::fs::metadata(bundle)?.len();
        if self.used(ws) + incoming > quota {
            self.reclaim(ws)?;
        }
        let used = self.used(ws);
        anyhow::ensure!(
            used + incoming <= quota,
            "this sandbox's checkpoints use {used} bytes of their quota of {quota}, and the new one ({incoming} bytes) does not fit"
        );
        if let Some((total_mib, free_mib)) = crate::disk::space(&self.dir(ws)) {
            let floor = crate::disk::floor_mib(total_mib);
            anyhow::ensure!(
                free_mib.saturating_sub(incoming.div_ceil(1 << 20)) >= floor,
                "the disk has {free_mib} MiB free and keeps {floor} MiB free: no checkpoint is taken until there is room"
            );
        }
        git(
            &repo,
            &[
                "-c",
                "transfer.fsckObjects=true",
                "fetch",
                "-q",
                &file,
                &spec,
            ],
        )?;
        // The guest keeps 100; so does the host.
        let old = git(
            &repo,
            &[
                "for-each-ref",
                "--sort=-refname",
                "--format=%(refname)",
                REFS,
            ],
        )?;
        for r in old.lines().skip(100) {
            git(&repo, &["update-ref", "-d", r])?;
        }
        // Unpacked, it may not fit after all: then it goes again.
        if self.used(ws) > quota {
            self.reclaim(ws)?;
            if self.used(ws) > quota {
                git(&repo, &["update-ref", "-d", one])?;
                prune(&repo)?;
                anyhow::bail!("this sandbox's checkpoints are over their quota of {quota} bytes");
            }
        }
        Ok(())
    }

    /// Bytes the host holds for sandbox `ws`.
    fn used(&self, ws: &WorkspaceId) -> u64 {
        crate::disk::used_bytes(&self.dir(ws), crate::disk::Budget::default()).unwrap_or(0)
    }

    /// Makes room: each project keeps only its newest few checkpoints, and
    /// what nothing points to any more is deleted.
    fn reclaim(&self, ws: &WorkspaceId) -> anyhow::Result<()> {
        let Ok(entries) = std::fs::read_dir(self.dir(ws)) else {
            return Ok(());
        };
        for e in entries.flatten() {
            let repo = e.path();
            if !repo.extension().is_some_and(|x| x == "git") || !repo.join("HEAD").exists() {
                continue;
            }
            let refs = git(
                &repo,
                &[
                    "for-each-ref",
                    "--sort=-refname",
                    "--format=%(refname)",
                    REFS,
                ],
            )?;
            for r in refs.lines().skip(KEEP_ON_RECLAIM) {
                git(&repo, &["update-ref", "-d", r])?;
            }
            prune(&repo)?;
        }
        Ok(())
    }

    /// The newest checkpoint of a project, if the host has one.
    pub fn latest(&self, ws: &WorkspaceId, project: &str) -> Option<Checkpoint> {
        self.of(ws, project).into_iter().next()
    }

    /// A project's checkpoints, newest first.
    pub fn of(&self, ws: &WorkspaceId, project: &str) -> Vec<Checkpoint> {
        let repo = self.repo(ws, project);
        if !repo.exists() {
            return Vec::new();
        }
        let format = "--format=%(refname:lstrip=3)%09%(objectname)%09%(subject)";
        let Ok(out) = git(&repo, &["for-each-ref", "--sort=-refname", format, REFS]) else {
            return Vec::new();
        };
        out.lines()
            .filter_map(|l| {
                let mut f = l.splitn(3, '\t');
                let (id, commit, subject) = (f.next()?, f.next()?, f.next().unwrap_or(""));
                let at_ms = id.parse().ok()?;
                let branch = subject
                    .rsplit_once(" on ")
                    .map(|(_, b)| b)
                    .filter(|b| *b != "a detached HEAD")
                    .map(str::to_owned);
                Some(Checkpoint {
                    project: project.to_owned(),
                    id: id.to_owned(),
                    commit: commit.to_owned(),
                    at_ms,
                    branch,
                })
            })
            .collect()
    }

    /// A full bundle of one checkpoint, to make its project again elsewhere.
    pub fn bundle(
        &self,
        ws: &WorkspaceId,
        project: &str,
        id: &str,
        out: &Path,
    ) -> anyhow::Result<()> {
        let r = format!("{REFS}/{id}");
        let file = out.display().to_string();
        git(
            &self.repo(ws, project),
            &["bundle", "create", "-q", &file, &r],
        )
        .map(drop)
    }

    /// The latest checkpoint of each of `projects` as one `.tar.gz` at
    /// `out`, each under its own folder, at most [`MAX_ARCHIVE`] bytes
    /// before compression.
    pub fn archive(&self, ws: &WorkspaceId, projects: &[String], out: &Path) -> anyhow::Result<()> {
        self.archive_within(ws, projects, out, MAX_ARCHIVE)
    }

    /// `archive`, stopping (and handing out nothing) past `max` bytes of
    /// tar before compression. Nothing an agent wrote is unpacked on the
    /// host: each project's tar from git goes straight into the one
    /// compressed file. Git reads no attributes of the guest's here
    /// (`export-subst`, `export-ignore`): the host repository's
    /// `info/attributes` turns them off for every path.
    pub fn archive_within(
        &self,
        ws: &WorkspaceId,
        projects: &[String],
        out: &Path,
        max: u64,
    ) -> anyhow::Result<()> {
        use std::io::Write;
        let partial = out.with_extension("partial");
        let file = std::fs::File::create(&partial)?;
        let mut gzip = Command::new("gzip")
            .args(["-c", "-n"])
            .stdin(Stdio::piped())
            .stdout(file)
            .spawn()?;
        let mut sink = gzip.stdin.take().expect("piped");
        let mut budget = Budget { left: max, max };
        let mut written = || -> anyhow::Result<()> {
            for p in projects {
                let Some(c) = self.latest(ws, p) else {
                    continue;
                };
                let repo = self.repo(ws, p);
                std::fs::create_dir_all(repo.join("info"))?;
                std::fs::write(
                    repo.join("info/attributes"),
                    "* -export-subst -export-ignore\n",
                )?;
                let mut archive = git_on(&repo)
                    .args(["archive", "--format=tar"])
                    .arg(format!("--prefix=./{p}/"))
                    .arg(&c.commit)
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .spawn()?;
                let mut tar = archive.stdout.take().expect("piped");
                let copied = tar_entries(&mut tar, &mut sink, &mut budget);
                if copied.is_err() {
                    let _ = archive.kill();
                }
                let status = archive.wait()?;
                copied?;
                anyhow::ensure!(status.success(), "archiving {p}");
            }
            // The end of the archive: two empty blocks.
            sink.write_all(&[0u8; 1024])?;
            Ok(())
        };
        let r = written();
        drop(sink);
        let zipped = gzip.wait()?.success();
        if let Err(e) = r.and_then(|()| {
            anyhow::ensure!(zipped, "packing the files");
            Ok(())
        }) {
            let _ = std::fs::remove_file(&partial);
            return Err(e);
        }
        std::fs::rename(&partial, out)?;
        Ok(())
    }

    /// Forgets a sandbox that was removed.
    pub fn remove(&self, ws: &WorkspaceId) {
        let _ = std::fs::remove_dir_all(self.dir(ws));
    }
}

/// The first line of a git bundle: `# v2 git bundle\n` or `# v3 git
/// bundle\n`. Nothing else begins this way, so a file that does not is not a
/// bundle.
const BUNDLE_SIGNATURES: [&[u8]; 2] = [b"# v2 git bundle\n", b"# v3 git bundle\n"];

/// Whether `file` begins with a git bundle signature. Reads only the first
/// bytes, so an empty or short file (and any loose text or gitfile pointer)
/// is rejected.
fn is_git_bundle(file: &Path) -> std::io::Result<bool> {
    use std::io::Read;
    let mut f = std::fs::File::open(file)?;
    let mut head = [0u8; 16];
    let mut n = 0;
    while n < head.len() {
        match f.read(&mut head[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(BUNDLE_SIGNATURES.contains(&&head[..n]))
}

/// git on the bare repository `repo`. It is named, not found from the
/// current folder: git refuses a bare one it finds by itself for a person
/// whose config has `safe.bareRepository=explicit`.
fn git_on(repo: &Path) -> Command {
    let mut c = Command::new("git");
    c.arg("--git-dir").arg(repo);
    c
}

/// Runs git on `repo` (never in a work tree the guest controls) and returns stdout.
fn git(repo: &Path, args: &[&str]) -> anyhow::Result<String> {
    let out = git_on(repo)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .output()?;
    anyhow::ensure!(
        out.status.success(),
        "git {} failed: {}",
        args.first().copied().unwrap_or(""),
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The most a files download holds before compression.
pub const MAX_ARCHIVE: u64 = 8 << 30;

/// What is left of a download's size.
struct Budget {
    left: u64,
    max: u64,
}

impl Budget {
    fn take(&mut self, n: u64) -> anyhow::Result<()> {
        self.left = self
            .left
            .checked_sub(n)
            .ok_or_else(|| anyhow::anyhow!("the files come to more than {} bytes", self.max))?;
        Ok(())
    }
}

/// Copies a tar's entries (each header and its data, but not its end
/// marker) from `tar` to `out`, taking every byte from `budget`, so that
/// several tars become one.
fn tar_entries(
    tar: &mut impl std::io::Read,
    out: &mut impl std::io::Write,
    budget: &mut Budget,
) -> anyhow::Result<()> {
    let mut block = [0u8; 512];
    // The size a pax header gave the next entry (git's for files past
    // 8 GiB, whose tar header then says 0).
    let mut pax_size: Option<u64> = None;
    loop {
        if tar.read_exact(&mut block).is_err() {
            anyhow::bail!("the archive ended early");
        }
        if block.iter().all(|b| *b == 0) {
            // The end: only zero padding may follow, read to its end so git
            // exits.
            let mut rest = Vec::new();
            std::io::Read::read_to_end(&mut std::io::Read::take(tar, 1 << 20), &mut rest)?;
            anyhow::ensure!(
                rest.len() < 1 << 20 && rest.iter().all(|b| *b == 0),
                "the archive goes on after its end"
            );
            return Ok(());
        }
        let size = match pax_size.take() {
            Some(s) => s,
            None => tar_size(&block)?,
        };
        let mut left = size.div_ceil(512) * 512;
        budget.take(512 + left)?;
        out.write_all(&block)?;
        let kind = block[156];
        let mut record = Vec::new();
        let mut buf = vec![0u8; 64 * 1024];
        while left > 0 {
            let n = (left as usize).min(buf.len());
            tar.read_exact(&mut buf[..n])?;
            out.write_all(&buf[..n])?;
            if matches!(kind, b'x' | b'g') && record.len() < 64 * 1024 {
                record.extend_from_slice(&buf[..n]);
            }
            left -= n as u64;
        }
        if matches!(kind, b'x' | b'g') {
            let record = &record[..(size as usize).min(record.len())];
            if let Some(s) = pax_record_size(record)? {
                // A global one would size every entry after it: never git's.
                anyhow::ensure!(kind == b'x', "a global pax header with a size");
                pax_size = Some(s);
            }
        }
    }
}

/// The `size` a pax header's records give, if any.
fn pax_record_size(records: &[u8]) -> anyhow::Result<Option<u64>> {
    let text = String::from_utf8_lossy(records);
    let mut size = None;
    for line in text.split_terminator('\n') {
        // "<length> <key>=<value>"
        let Some((_, kv)) = line.split_once(' ') else {
            continue;
        };
        if let Some(v) = kv.strip_prefix("size=") {
            size = Some(
                v.parse::<u64>()
                    .map_err(|_| anyhow::anyhow!("an archive entry with an unreadable size"))?,
            );
        }
    }
    Ok(size)
}

/// The size field of a tar header: octal, as git writes it.
fn tar_size(header: &[u8; 512]) -> anyhow::Result<u64> {
    let field = &header[124..136];
    // Base 256 (GNU's for big sizes): git writes pax headers instead.
    anyhow::ensure!(
        field[0] & 0x80 == 0,
        "an archive entry with a size git never writes"
    );
    let digits: String = field
        .iter()
        .take_while(|b| **b != 0 && **b != b' ')
        .map(|b| *b as char)
        .collect();
    u64::from_str_radix(digits.trim_start(), 8)
        .map_err(|_| anyhow::anyhow!("an archive entry with an unreadable size"))
}

/// The most the host keeps of one sandbox's checkpoints.
pub const STORE_QUOTA: u64 = 8 << 30;

/// How many of a project's checkpoints are kept when room is made.
const KEEP_ON_RECLAIM: usize = 10;

/// Deletes what no ref of `repo` points to.
fn prune(repo: &Path) -> anyhow::Result<()> {
    git(repo, &["reflog", "expire", "--expire=now", "--all"])?;
    git(repo, &["-c", "gc.auto=0", "gc", "-q", "--prune=now"]).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(name: &str, kind: u8, size: u64) -> [u8; 512] {
        let mut h = [0u8; 512];
        h[..name.len()].copy_from_slice(name.as_bytes());
        h[124..135].copy_from_slice(format!("{size:011o}").as_bytes());
        h[156] = kind;
        h
    }

    fn pad(data: &[u8]) -> Vec<u8> {
        let mut v = data.to_vec();
        v.resize(data.len().div_ceil(512) * 512, 0);
        v
    }

    // Found by the independent review of ISO-F3: git gives a file over
    // 8 GiB its size in a pax header and 0 in the tar header. Read as 0,
    // the file's zeros looked like the end, the budget was skipped and git
    // was left blocked on its pipe. The pax size is the entry's size.
    #[test]
    fn a_pax_size_is_the_entrys_size_and_counts_against_the_budget() {
        let data = vec![0u8; 4096];
        let record = "16 size=4096\n";
        let mut tar = Vec::new();
        tar.extend(header("pax", b'x', record.len() as u64));
        tar.extend(pad(record.as_bytes()));
        tar.extend(header("big", b'0', 0));
        tar.extend(pad(&data));
        tar.extend([0u8; 1024]);
        let mut out = Vec::new();
        let mut budget = Budget {
            left: 1 << 20,
            max: 1 << 20,
        };
        tar_entries(&mut &tar[..], &mut out, &mut budget).unwrap();
        assert_eq!(
            out.len(),
            tar.len() - 1024,
            "every entry, the file's data included"
        );
        let mut small = Budget {
            left: 2048,
            max: 2048,
        };
        assert!(tar_entries(&mut &tar[..], &mut Vec::new(), &mut small).is_err());
        // Anything after the end but padding is refused, not drained.
        let mut more = tar.clone();
        more.extend(header("late", b'0', 0));
        assert!(tar_entries(&mut &more[..], &mut Vec::new(), &mut budget).is_err());
    }
}
