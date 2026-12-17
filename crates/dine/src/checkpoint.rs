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
pub const SAVE: &str = r#"set -e
cd "$1" 2>/dev/null || exit 0
git rev-parse --git-dir >/dev/null 2>&1 || exit 0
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

    fn dir(&self, ws: &WorkspaceId) -> PathBuf {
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
        let spec = format!("{REFS}/*:{REFS}/*");
        let file = bundle.display().to_string();
        // Defence in depth: the bundle is well formed and the host already
        // has whatever it is thin against. The fetch below checks every
        // object it carries (transfer.fsckObjects).
        git(&repo, &["bundle", "verify", &file])?;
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

    /// The files of each project's newest checkpoint, as `<project>/...` in
    /// one gzipped tar at `out`. Projects without a checkpoint are left out.
    pub fn archive(&self, ws: &WorkspaceId, projects: &[String], out: &Path) -> anyhow::Result<()> {
        let tmp = out.with_extension("dir");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp)?;
        for p in projects {
            let Some(c) = self.latest(ws, p) else {
                continue;
            };
            let dest = tmp.join(p);
            std::fs::create_dir_all(&dest)?;
            let mut archive = git_on(&self.repo(ws, p))
                .args(["archive", "--format=tar", &c.commit])
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()?;
            let stdout = archive.stdout.take().expect("piped");
            let untar = Command::new("tar")
                .arg("-x")
                .arg("-C")
                .arg(&dest)
                .stdin(stdout)
                .status()?;
            anyhow::ensure!(
                archive.wait()?.success() && untar.success(),
                "archiving {p}"
            );
        }
        let partial = out.with_extension("partial");
        let ok = crate::fsutil::tar_create()
            .arg("-czf")
            .arg(&partial)
            .arg("-C")
            .arg(&tmp)
            .arg(".")
            .status()?
            .success();
        let _ = std::fs::remove_dir_all(&tmp);
        anyhow::ensure!(ok, "packing the files");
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
