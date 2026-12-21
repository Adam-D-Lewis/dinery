//! The agent profile: the owner's git identity and the instruction, skill
//! and memory files every agent finds in its home, on every machine.
//!
//! A profile lists each file by the SHA-256 of its contents. The contents
//! are kept apart and move only where that hash is missing, so a small
//! change moves one file, not the whole profile.
//!
//! dined and dine-guest share these checks. A profile can arrive from
//! another machine, so it is checked again wherever it lands.

use crate::plugins::{MAX_DEPTH, Plugins, plugin_file};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

/// The largest single file.
pub const MAX_FILE: usize = 4 * 1024 * 1024;
/// The most files.
pub const MAX_FILES: usize = 5000;
/// All files together.
pub const MAX_TOTAL: usize = 32 * 1024 * 1024;
/// The most bytes of contents one request or reply carries, so a chunk
/// fits in a frame once base64 encoded.
pub const CHUNK: usize = 512 * 1024;

/// One file of the profile: the SHA-256 of its contents in lowercase hex,
/// and its size. Binary files travel like text but are never edited as
/// text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRef {
    pub sha256: String,
    pub size: u64,
    #[serde(default)]
    pub binary: bool,
}

impl FileRef {
    pub fn of(bytes: &[u8]) -> FileRef {
        FileRef {
            sha256: sha256_hex(bytes),
            size: bytes.len() as u64,
            binary: std::str::from_utf8(bytes).map_or(true, |t| t.contains('\0')),
        }
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    data_encoding::HEXLOWER.encode(&Sha256::digest(bytes))
}

/// Whether `s` reads as a SHA-256 in lowercase hex.
pub fn is_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Files that may sit alone.
pub const FILES: &[&str] = &[
    ".claude/CLAUDE.md",
    ".codex/AGENTS.md",
    ".gemini/GEMINI.md",
    ".config/opencode/AGENTS.md",
];
/// Folders whose contents may be anything below them.
pub const TREES: &[&str] = &[
    ".claude/skills/",
    ".claude/agents/",
    ".claude/commands/",
    ".codex/skills/",
    ".codex/prompts/",
];
/// Skill trees: a skill carries scripts and schemas as deep as a plugin's.
const SKILLS: &[&str] = &[".claude/skills/", ".codex/skills/"];
/// Claude Code's auto memory for one repository lives in
/// `.claude/projects/<key>/memory/`. The key is the repository's path with
/// every other character than letters and digits turned into `-`, so
/// `/workspace/<repo>` gives the same key on every machine.
const PROJECTS: &str = ".claude/projects/";

/// What a signed-in person may do. Owner: everything. Member: start agents,
/// and see and control only their own. Viewer: read only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Owner,
    Member,
    Viewer,
}

/// A person's git name and email, which their agents commit as.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitIdentity {
    pub name: String,
    pub email: String,
}

/// How a person's terminals draw text in the app: a font the app knows by
/// id, its size in CSS pixels, the line height in percent and whether
/// ligatures join. The app turns an id it does not know into its default.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalType {
    pub font: String,
    pub size: u8,
    pub line_height_pct: u16,
    pub ligatures: bool,
}

impl TerminalType {
    /// Sizes 10 to 24 px, line heights 100% to 200%, and a font id of up
    /// to 32 lower-case letters, digits and hyphens.
    fn valid(&self) -> bool {
        (10..=24).contains(&self.size)
            && (100..=200).contains(&self.line_height_pct)
            && (1..=32).contains(&self.font.len())
            && self
                .font
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    }
}

/// What a sandbox's agent commits as, and whether the machine's own git
/// identity may stand in when there is none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub name: Option<String>,
    pub email: Option<String>,
    pub host_fallback: bool,
}

/// The most people a fleet lists.
pub const MAX_USERS: usize = 100;

/// A person's email in the form the list keeps it: trimmed and lower case.
/// Only the shape is checked (something, an at sign, a dotted domain); the
/// sign-in proxy has already proven the address is theirs.
pub fn normalize_email(email: &str) -> Result<String, ProfileError> {
    let e = email.trim().to_lowercase();
    let ok = e.len() <= 254
        && !e.chars().any(|c| c.is_whitespace() || c.is_control())
        && e.split_once('@').is_some_and(|(l, d)| {
            !l.is_empty()
                && d.contains('.')
                && !d.starts_with('.')
                && !d.ends_with('.')
                && !d.contains('@')
        });
    if ok {
        Ok(e)
    } else {
        Err(ProfileError::BadEmail(email.trim().to_owned()))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    #[serde(default)]
    pub git_name: Option<String>,
    #[serde(default)]
    pub git_email: Option<String>,
    /// Files by path relative to the agent's home.
    #[serde(default)]
    pub files: BTreeMap<String, FileRef>,
    /// When it last changed (unix seconds), and on which machine.
    #[serde(default)]
    pub updated: u64,
    #[serde(default)]
    pub by: String,
    /// Whether memory agents write in a sandbox flows back into the profile,
    /// and so to every other agent. Off unless the owner turns it on.
    #[serde(default)]
    pub learn: bool,
    /// Claude Code plugins every agent gets. Their files are in `files`.
    #[serde(default, skip_serializing_if = "Plugins::is_empty")]
    pub plugins: Plugins,
    /// The people who may use the fleet through its sign-in proxy, by email,
    /// and what each may do. It travels with the profile, so every machine
    /// agrees. Empty until the first person signs in, who becomes the owner.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub users: BTreeMap<String, Role>,
    /// Each listed person's own git identity, by email. The fleet-wide
    /// `git_name` and `git_email` are the owner's.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub identities: BTreeMap<String, GitIdentity>,
    /// The GitHub account each listed person chose to take their avatar
    /// from, by email. Without one, dined works the account out itself.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub github: BTreeMap<String, String>,
    /// The picture each listed person's sign-in provider gave when they last
    /// signed in, by email: an address on a provider's image host (see
    /// [`valid_picture_url`]). dined fetches it; the app never does.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pictures: BTreeMap<String, String>,
    /// Each listed person's terminal typography in the app, by email, so it
    /// follows them to every device.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub terminals: BTreeMap<String, TerminalType>,
    /// Who gets which notifications where, and the mail server. Never
    /// written into a sandbox.
    #[serde(default, skip_serializing_if = "crate::notify::Notify::is_empty")]
    pub notify: crate::notify::Notify,
    /// The network new sandboxes get when their starter does not choose,
    /// by email or `notify::OWNER` (the fleet's own, which a person without
    /// one gets too).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub networks: BTreeMap<String, crate::Network>,
    /// A whole Pi `models.json` every new Pi sandbox gets: providers beyond
    /// Pi's own. dined checks it before it sends `SetPi`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pi_models: Option<String>,
    /// Pi's model in a new sandbox, `provider/model`. Unset, Claude.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pi_default_model: Option<String>,
    /// Each listed person's own agent profile, by email: what their
    /// sandboxes get. The fleet owner's (and every owner-role person's) is
    /// the top-level `files`, `plugins` and `learn`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub parts: BTreeMap<String, Part>,
    /// What people share of their own with others.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shares: Vec<Share>,
    /// In the view one person is given (`view_for`) only: what others
    /// share with them. Never stored.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shared_with_me: Vec<Shared>,
}

/// One person's own agent profile.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Part {
    #[serde(default)]
    pub files: BTreeMap<String, FileRef>,
    #[serde(default, skip_serializing_if = "Plugins::is_empty")]
    pub plugins: Plugins,
    #[serde(default)]
    pub learn: bool,
}

/// What of their own a person shares.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ShareItem {
    /// The whole profile but memory: instructions, skills, agents, commands.
    Profile,
    /// One skill, under `.claude/skills/<name>/` and `.codex/skills/<name>/`.
    Skill { name: String },
    /// One file: an instruction file, an agent, a command or prompt, or one
    /// memory file. Several are several shares.
    File { path: String },
}

/// Everyone, in a share's `with`.
pub const EVERYONE: &str = "*";
/// The most shares one profile holds.
pub const MAX_SHARES: usize = 500;

/// One share: `owner` (an email, or `notify::OWNER` for the fleet owner)
/// lets the people in `with` (emails, or [`EVERYONE`]) use `item` in their
/// own sandboxes, and with `edit`, change it too.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Share {
    pub owner: String,
    pub item: ShareItem,
    pub with: Vec<String>,
    #[serde(default)]
    pub edit: bool,
}

/// A share as the person it is shared with sees it: whose, what, and the
/// files it covers now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shared {
    /// The sharer's email (the first owner's, for the fleet owner).
    pub owner: String,
    pub item: ShareItem,
    pub edit: bool,
    pub files: BTreeMap<String, FileRef>,
    /// Where each of `files` is in the recipient's sandboxes: its own path,
    /// another when the recipient has their own of that name (a skill,
    /// agent or command, renamed `<name>-from-<sharer>`), or `None` when
    /// left out for the recipient's own file at that path.
    #[serde(default)]
    pub placed: BTreeMap<String, Option<String>>,
}

impl ShareItem {
    /// Whether `path` belongs to this item.
    pub fn covers(&self, path: &str) -> bool {
        match self {
            ShareItem::Profile => !path.starts_with(PROJECTS) && !plugin_file(path),
            ShareItem::File { path: p } => p == path && !plugin_file(path),
            ShareItem::Skill { name } => SKILLS.iter().any(|t| {
                path.strip_prefix(t)
                    .and_then(|r| r.strip_prefix(name.as_str()))
                    .is_some_and(|r| r.starts_with('/'))
            }),
        }
    }
}

/// The hosts a sign-in picture may come from: Google's and GitHub's image
/// hosts. Nothing else, so the address the proxy passes on can only ever
/// make dined fetch a picture from there.
fn picture_host(host: &str) -> bool {
    host == "avatars.githubusercontent.com"
        || host
            .strip_suffix(".googleusercontent.com")
            .is_some_and(|h| {
                !h.is_empty() && h.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
}

/// Whether `url` is a sign-in picture dined may keep and fetch: https, on a
/// [`picture_host`], with no user or port, up to 1024 characters.
pub fn valid_picture_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    url.len() <= 1024
        && picture_host(host)
        && !url.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// A GitHub login in the form GitHub allows: letters, digits and single
/// hyphens inside, up to 39 characters.
pub fn valid_github_login(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 39
        && !s.starts_with('-')
        && !s.ends_with('-')
        && !s.contains("--")
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

impl Profile {
    /// The change that records `url`, the picture the sign-in proxy passed
    /// on for `email`, when the person is listed and it is new and usable.
    pub fn sign_in_picture(&self, email: &str, url: Option<&str>) -> Option<ProfileChange> {
        let url = url.map(str::trim).filter(|u| valid_picture_url(u))?;
        (self.users.contains_key(email)
            && self.pictures.get(email).map(String::as_str) != Some(url))
        .then(|| ProfileChange::SetPicture {
            user: email.to_owned(),
            url: url.to_owned(),
        })
    }

    /// The network a new sandbox started by `started_by` gets unless its
    /// starter chooses: their own default, else the owner's, else the
    /// public internet. Never another person's.
    pub fn network_for(&self, started_by: Option<&str>) -> crate::Network {
        started_by
            .and_then(|who| self.networks.get(who))
            .or_else(|| self.networks.get(crate::notify::OWNER))
            .cloned()
            .unwrap_or_default()
    }

    /// What the agents of a sandbox started by `started_by` commit as. A
    /// person's own identity first; the fleet-wide one only for an owner of
    /// the list, or when no person started it (older agents, devices); never
    /// another person's, and never the machine's own for a member or viewer.
    pub fn identity_for(&self, started_by: Option<&str>) -> Resolved {
        let global = Resolved {
            name: self.git_name.clone(),
            email: self.git_email.clone(),
            host_fallback: true,
        };
        let Some(who) = started_by else {
            return global;
        };
        if let Some(i) = self.identities.get(who) {
            return Resolved {
                name: Some(i.name.clone()),
                email: Some(i.email.clone()),
                host_fallback: false,
            };
        }
        match self.users.get(who) {
            Some(Role::Owner) => global,
            _ => Resolved {
                name: None,
                email: None,
                host_fallback: false,
            },
        }
    }
}

/// What dined sends `dine-guest profile apply`: the profile, and the
/// contents (base64, by SHA-256) of the files the sandbox lacks.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delivery {
    pub profile: Profile,
    #[serde(default)]
    pub contents: BTreeMap<String, String>,
}

/// The most `dine-guest profile apply` reads: every file in base64, and
/// the list.
pub const MAX_DELIVERY: usize = MAX_TOTAL / 3 * 4 + 2 * crate::frame::MAX_FRAME;

/// Which version of the profile a machine holds: what machines exchange
/// every fleet sync, instead of the profile itself.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Head {
    pub updated: u64,
    pub by: String,
}

impl Head {
    pub fn newer_than(&self, other: &Head) -> bool {
        (self.updated, &self.by) > (other.updated, &other.by)
    }
}

/// The most memory files one pass of learning removes from the profile.
pub const MAX_LEARNED_REMOVALS: usize = 8;
/// The most dine-guest prints when it reports what it learned: both
/// versions of the memory files it reports, with room for paths and JSON
/// quoting.
pub const MAX_LEARNED_JSON: usize = 2 * MAX_FILE + 64 * 1024;

/// What dine-guest found in a sandbox's memory files that differs from
/// what the profile last wrote there. It comes from the sandbox, so it is
/// untrusted: [`Profile::learned`] checks every entry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Learned {
    #[serde(default)]
    pub files: BTreeMap<String, Seen>,
}

impl Learned {
    /// Keeps only the memory of projects `keys` names (`project_key`): what
    /// an agent writes for another project would reach that project's agents.
    pub fn only_projects(&mut self, keys: &[String]) {
        self.files.retain(|path, _| {
            path.strip_prefix(PROJECTS)
                .and_then(|rest| rest.split('/').next())
                .is_some_and(|k| keys.iter().any(|want| want == k))
        });
    }
}

/// The folder Claude Code keeps a project's memory under, from the agent's
/// working directory: every character but a letter or digit becomes `-`.
pub fn project_key(cwd: &str) -> String {
    cwd.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    /// What the profile wrote there last, if anything.
    #[serde(default)]
    pub base: Option<String>,
    /// What is there now, if anything.
    #[serde(default)]
    pub now: Option<String>,
}

impl Learned {
    /// Parses what `dine-guest profile collect` printed, refusing anything
    /// larger than it may print.
    pub fn from_guest(out: &[u8]) -> Result<Learned, String> {
        if out.len() > MAX_LEARNED_JSON {
            return Err(format!("more than {MAX_LEARNED_JSON} bytes"));
        }
        serde_json::from_slice(out).map_err(|e| e.to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "change", rename_all = "snake_case")]
pub enum ProfileChange {
    Git {
        name: String,
        email: String,
    },
    /// Adds or replaces these text files.
    PutFiles {
        files: BTreeMap<String, String>,
    },
    /// Adds or replaces files whose contents the machine holds already
    /// (uploaded with `ProfileUpload`).
    PutBlobs {
        files: BTreeMap<String, FileRef>,
    },
    RemoveFile {
        path: String,
    },
    /// Turns learning from sandboxes on or off.
    Learn {
        on: bool,
    },
    /// Lists a person, or changes their role.
    SetUser {
        email: String,
        role: Role,
    },
    /// Takes a person off the list. The last owner cannot be removed.
    RemoveUser {
        email: String,
    },
    /// A listed person's own git identity.
    SetIdentity {
        user: String,
        name: String,
        email: String,
    },
    RemoveIdentity {
        user: String,
    },
    /// The GitHub account a listed person's avatar comes from; `None`
    /// goes back to the one dined works out.
    SetGithub {
        user: String,
        login: Option<String>,
    },
    /// A listed person's terminal typography; `None` goes back to the
    /// app's default.
    SetTerminal {
        user: String,
        terminal: Option<TerminalType>,
    },
    /// The picture a listed person's sign-in provider gave; dined records
    /// it when they sign in.
    SetPicture {
        user: String,
        url: String,
    },
    /// Replaces the plugins and every plugin file with these, whose
    /// contents the machine holds already (uploaded with `ProfileUpload`).
    SetPlugins {
        plugins: Plugins,
        files: BTreeMap<String, FileRef>,
    },
    /// One person's notification settings, by email or `notify::OWNER`.
    SetNotify {
        subject: String,
        prefs: crate::notify::Prefs,
    },
    /// Pi's models and default model for new sandboxes, checked by dined.
    SetPi {
        models: Option<String>,
        default_model: Option<String>,
    },
    /// The mail server, or none.
    SetSmtp {
        smtp: Option<crate::notify::Smtp>,
    },
    /// One person's default network, by email or `notify::OWNER`; `None`
    /// clears it. dined checks the hosts before it sends this.
    SetNetwork {
        subject: String,
        network: Option<crate::Network>,
    },
    /// Shares one of the asker's own items with `with` (emails or
    /// [`EVERYONE`]), replacing an earlier share of it. Read-only unless
    /// `edit`.
    Share {
        item: ShareItem,
        with: Vec<String>,
        #[serde(default)]
        edit: bool,
    },
    /// Stops sharing one of the asker's own items.
    Unshare {
        item: ShareItem,
    },
    /// A file change to an item `owner` shared with the asker to edit.
    InShared {
        owner: String,
        inner: Box<ProfileChange>,
    },
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ProfileError {
    #[error("{0:?} is not a place agents read instructions, skills or memory from")]
    Path(String),
    #[error("{0} is larger than {MAX_FILE} bytes")]
    FileTooLarge(String),
    #[error("{0} does not name its contents by a SHA-256")]
    Hash(String),
    #[error("{0} is not an email address")]
    BadEmail(String),
    #[error("at most {MAX_USERS} people can be listed")]
    TooManyUsers,
    #[error("a git identity needs a name and an email of up to 200 characters, on one line")]
    BadIdentity,
    #[error("{0:?} is not a GitHub username")]
    BadGithubLogin(String),
    #[error(
        "terminal text needs a known font, a size of 10 to 24 px and a line height of 100% to 200%"
    )]
    BadTerminal,
    #[error("{0:?} is not a picture address dine fetches")]
    BadPicture(String),
    #[error("there must be at least one owner")]
    NoOwner,
    #[error("a profile holds at most {MAX_FILES} files")]
    TooManyFiles,
    #[error("the profile's files together exceed {MAX_TOTAL} bytes")]
    TooLarge,
    #[error("{0:?} is not a usable git name")]
    Name(String),
    #[error("{0:?} is not an email address")]
    Email(String),
    #[error("{0}")]
    Plugin(String),
    #[error("{0}")]
    Notify(String),
    #[error("{0}")]
    Share(String),
}

/// Whether `path`, relative to the agent's home, may hold a profile file.
pub fn allowed_path(path: &str) -> bool {
    let parts: Vec<&str> = path.split('/').collect();
    let plugin = plugin_file(path);
    let clean = path.len() <= 255
        && parts.len()
            <= if plugin || SKILLS.iter().any(|t| path.starts_with(t)) {
                MAX_DEPTH
            } else {
                8
            }
        && parts.iter().all(|p| {
            !p.is_empty()
                && *p != "."
                && *p != ".."
                && !p.chars().any(|c| c == '\\' || c.is_control())
        });
    clean
        && (FILES.contains(&path)
            || TREES
                .iter()
                .any(|t| path.strip_prefix(t).is_some_and(|rest| !rest.is_empty()))
            || project_memory(path)
            || plugin)
}

/// `.claude/projects/<key>/memory/<name>.md`, one level deep. Nothing else
/// of the project folder: its session transcripts stay in the sandbox.
pub fn project_memory(path: &str) -> bool {
    let Some(rest) = path.strip_prefix(PROJECTS) else {
        return false;
    };
    let mut parts = rest.split('/');
    let (Some(key), Some("memory"), Some(name), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    let word = |s: &str, dot: bool| {
        s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || (dot && b == b'.'))
    };
    let stem = name.strip_suffix(".md").unwrap_or_default();
    !key.is_empty()
        && word(key, false)
        && !stem.is_empty()
        && !stem.starts_with('.')
        && word(stem, true)
}

/// Whether what an agent writes at `path` may flow back into the profile
/// when learning is on: Claude Code's per-project memory only. Instruction
/// files (`~/.claude/CLAUDE.md`, every agent of the person reads it as
/// orders, the orchestrator too), skills, agents, commands and prompts
/// never do.
pub fn learnable_path(path: &str) -> bool {
    allowed_path(path) && project_memory(path)
}

/// Where shared file `path` goes in a sandbox whose own files are `own`
/// and where `taken` paths are used already: its own path when free; a
/// skill whose name the recipient uses, as `<name>-from-<handle>`, as is an
/// agent, command or prompt file; `None` for an instruction or memory file
/// the recipient has their own of.
fn place(
    path: &str,
    handle: &str,
    own: &BTreeMap<String, FileRef>,
    taken: &BTreeSet<String>,
) -> Option<String> {
    let handle = if handle.trim_matches('-').is_empty() {
        "shared"
    } else {
        handle
    };
    for t in SKILLS {
        if let Some(rest) = path.strip_prefix(t)
            && let Some((name, inner)) = rest.split_once('/')
        {
            let root = format!("{t}{name}/");
            // The whole skill moves when the recipient has one of that name.
            if !own.keys().any(|k| k.starts_with(&root)) && !taken.contains(path) {
                return Some(path.to_owned());
            }
            let renamed = format!("{t}{name}-from-{handle}/{inner}");
            return (!taken.contains(&renamed)).then_some(renamed);
        }
    }
    if !taken.contains(path) {
        return Some(path.to_owned());
    }
    if TREES.iter().any(|t| path.starts_with(t)) {
        let (dir, file) = path.rsplit_once('/')?;
        let renamed = match file.rsplit_once('.') {
            Some((stem, ext)) => format!("{dir}/{stem}-from-{handle}.{ext}"),
            None => format!("{dir}/{file}-from-{handle}"),
        };
        return (!taken.contains(&renamed)).then_some(renamed);
    }
    None
}

/// Whose a sandbox, run, schedule, workflow, document or call is, to tell
/// people apart: the email it was recorded with, whatever that person's
/// role, or `notify::OWNER` for one recorded with no person (started from
/// the machine or a device, or before people existed) or as `OWNER`.
/// Unlike `person_key`, two owner-role people never share one.
pub fn owner_key(who: Option<&str>) -> String {
    match who {
        None | Some(crate::notify::OWNER) => crate::notify::OWNER.into(),
        Some(e) => normalize_email(e).unwrap_or_else(|_| e.to_owned()),
    }
}

/// Whether the person `viewer` owns what is recorded as `owner`
/// (`owner_key`): only a listed person, only their own, and for one with
/// the owner role also what belongs to no one person. The one rule for
/// "is it theirs" everywhere; a person not on `users` owns nothing.
pub fn owns(users: &BTreeMap<String, Role>, viewer: &str, owner: Option<&str>) -> bool {
    let Ok(viewer) = normalize_email(viewer) else {
        return false;
    };
    let Some(role) = users.get(&viewer) else {
        return false;
    };
    match owner_key(owner) {
        k if k == crate::notify::OWNER => *role == Role::Owner,
        k => k == viewer,
    }
}

/// The key a person's own agent profile is kept under, given the fleet's
/// list of people: `notify::OWNER` for the fleet owner (`None`: no one
/// signed in) and every owner-role person, who share it, else their email.
/// Not for whose a sandbox or run is: that is `owns`.
pub fn person_key(users: &BTreeMap<String, Role>, who: Option<&str>) -> String {
    match who.map(|w| normalize_email(w).unwrap_or_else(|_| w.to_owned())) {
        None => crate::notify::OWNER.into(),
        Some(e) if users.is_empty() || users.get(&e) == Some(&Role::Owner) => {
            crate::notify::OWNER.into()
        }
        Some(e) => e,
    }
}

impl Profile {
    /// Checks everything a profile from anywhere must satisfy.
    pub fn validate(&self) -> Result<(), ProfileError> {
        if let Some(n) = &self.git_name
            && (n.trim().is_empty() || n.len() > 128 || n.chars().any(char::is_control))
        {
            return Err(ProfileError::Name(n.clone()));
        }
        if let Some(e) = &self.git_email {
            let ok = e.len() <= 254
                && !e.chars().any(|c| c.is_whitespace() || c.is_control())
                && e.split_once('@')
                    .is_some_and(|(a, b)| !a.is_empty() && !b.is_empty() && !b.contains('@'));
            if !ok {
                return Err(ProfileError::Email(e.clone()));
            }
        }
        if let Some(l) = self.github.values().find(|l| !valid_github_login(l)) {
            return Err(ProfileError::BadGithubLogin(l.clone()));
        }
        if self.terminals.values().any(|t| !t.valid()) {
            return Err(ProfileError::BadTerminal);
        }
        if let Some(u) = self.pictures.values().find(|u| !valid_picture_url(u)) {
            return Err(ProfileError::BadPicture(u.clone()));
        }
        if self.users.len() > MAX_USERS
            || self.identities.len() > MAX_USERS
            || self.github.len() > MAX_USERS
            || self.pictures.len() > MAX_USERS
            || self.terminals.len() > MAX_USERS
            || self.networks.len() > MAX_USERS + 1
        {
            return Err(ProfileError::TooManyUsers);
        }
        self.notify.validate().map_err(ProfileError::Notify)?;
        if self.parts.len() > MAX_USERS || self.shares.len() > MAX_SHARES {
            return Err(ProfileError::TooManyUsers);
        }
        for (email, part) in &self.parts {
            normalize_email(email)?;
            Self::of_part(part.clone()).validate()?;
        }
        if self.files.len() > MAX_FILES {
            return Err(ProfileError::TooManyFiles);
        }
        let mut total = 0u64;
        for (path, f) in &self.files {
            if !allowed_path(path) {
                return Err(ProfileError::Path(path.clone()));
            }
            if !is_sha256(&f.sha256) {
                return Err(ProfileError::Hash(path.clone()));
            }
            if f.size > MAX_FILE as u64 {
                return Err(ProfileError::FileTooLarge(path.clone()));
            }
            total += f.size;
        }
        if total > MAX_TOTAL as u64 {
            return Err(ProfileError::TooLarge);
        }
        self.plugins
            .validate(self.files.keys())
            .map_err(ProfileError::Plugin)
    }

    /// This profile with `change` applied as the fleet owner, stamped
    /// `now` (or just after the version it edits) on machine `by`.
    pub fn apply(
        &self,
        change: ProfileChange,
        now: u64,
        by: &str,
    ) -> Result<Profile, ProfileError> {
        self.apply_as(crate::notify::OWNER, change, now, by)
    }

    /// The key a person's own things are kept under: `notify::OWNER` for
    /// the fleet owner (`None`: no one signed in) and every owner-role
    /// person, else their email.
    pub fn person_key(&self, who: Option<&str>) -> String {
        person_key(&self.users, who)
    }

    /// The own profile of the person kept under `key`.
    pub fn part(&self, key: &str) -> Part {
        match key == crate::notify::OWNER {
            true => Part {
                files: self.files.clone(),
                plugins: self.plugins.clone(),
                learn: self.learn,
            },
            false => self.parts.get(key).cloned().unwrap_or_default(),
        }
    }

    fn set_part(&mut self, key: &str, part: Part) {
        match key == crate::notify::OWNER {
            true => {
                self.files = part.files;
                self.plugins = part.plugins;
                self.learn = part.learn;
            }
            false if part == Part::default() => {
                self.parts.remove(key);
            }
            false => {
                self.parts.insert(key.to_owned(), part);
            }
        }
    }

    /// `part` alone, as a profile its checks and changes run on.
    fn of_part(part: Part) -> Profile {
        Profile {
            files: part.files,
            plugins: part.plugins,
            learn: part.learn,
            ..Profile::default()
        }
    }

    /// Whether `change` edits a person's own files or settings.
    fn personal(change: &ProfileChange) -> bool {
        matches!(
            change,
            ProfileChange::PutFiles { .. }
                | ProfileChange::PutBlobs { .. }
                | ProfileChange::RemoveFile { .. }
                | ProfileChange::Learn { .. }
                | ProfileChange::SetPlugins { .. }
        )
    }

    /// The paths a file change touches.
    fn touched(change: &ProfileChange) -> Option<Vec<String>> {
        Some(match change {
            ProfileChange::PutFiles { files } => files.keys().cloned().collect(),
            ProfileChange::PutBlobs { files } => files.keys().cloned().collect(),
            ProfileChange::RemoveFile { path } => vec![path.clone()],
            _ => return None,
        })
    }

    /// Whether the share reaches the person kept under `key`.
    fn reaches(s: &Share, key: &str) -> bool {
        s.owner != key && s.with.iter().any(|w| w == EVERYONE || w == key)
    }

    /// This profile with `change` made by the person kept under `key`
    /// (`person_key`): a change to their own files goes to their own part.
    pub fn apply_as(
        &self,
        key: &str,
        change: ProfileChange,
        now: u64,
        by: &str,
    ) -> Result<Profile, ProfileError> {
        let share_err = |m: &str| ProfileError::Share(m.to_owned());
        let mut p = match change {
            c if Self::personal(&c) && key != crate::notify::OWNER => {
                let part = Self::of_part(self.part(key)).apply_here(c)?;
                let mut p = self.clone();
                p.set_part(
                    key,
                    Part {
                        files: part.files,
                        plugins: part.plugins,
                        learn: part.learn,
                    },
                );
                p
            }
            ProfileChange::Share { item, with, edit } => {
                if !self.part(key).files.keys().any(|f| item.covers(f)) {
                    return Err(share_err("there is nothing of yours to share there"));
                }
                if let ShareItem::Skill { name } = &item
                    && (name.is_empty() || name.contains('/') || name.starts_with('.'))
                {
                    return Err(share_err("not a skill name"));
                }
                if let ShareItem::File { path } = &item
                    && (!allowed_path(path) || plugin_file(path))
                {
                    return Err(share_err("not a file of the profile that can be shared"));
                }
                let mut people = Vec::new();
                for w in with {
                    let w = match w.trim() {
                        EVERYONE => EVERYONE.to_owned(),
                        e => normalize_email(e)?,
                    };
                    if !people.contains(&w) {
                        people.push(w);
                    }
                }
                if people.is_empty() {
                    return Err(share_err("share it with someone, or with everyone"));
                }
                let mut p = self.clone();
                p.shares.retain(|s| !(s.owner == key && s.item == item));
                p.shares.push(Share {
                    owner: key.to_owned(),
                    item,
                    with: people,
                    edit,
                });
                p
            }
            ProfileChange::Unshare { item } => {
                let mut p = self.clone();
                p.shares.retain(|s| !(s.owner == key && s.item == item));
                p
            }
            ProfileChange::InShared { owner, inner } => {
                let owner = self.person_key(Some(&owner));
                let paths = Self::touched(&inner)
                    .ok_or_else(|| share_err("only files of a shared item can be changed"))?;
                let editable = |path: &String| {
                    self.shares.iter().any(|s| {
                        s.owner == owner && s.edit && Self::reaches(s, key) && s.item.covers(path)
                    })
                };
                if owner == key || paths.is_empty() || !paths.iter().all(editable) {
                    return Err(share_err("that is not shared with you to edit"));
                }
                let part = Self::of_part(self.part(&owner)).apply_here(*inner)?;
                let mut p = self.clone();
                p.set_part(
                    &owner,
                    Part {
                        files: part.files,
                        plugins: part.plugins,
                        learn: part.learn,
                    },
                );
                p
            }
            c => self.apply_here(c)?,
        };
        p.validate()?;
        p.updated = now.max(self.updated + 1);
        p.by = by.to_owned();
        Ok(p)
    }

    /// What others share with the person kept under `key`, as they see it,
    /// with where each file goes in their sandboxes: never over a file of
    /// their own, nor over another shared one.
    pub fn shared_with(&self, key: &str) -> Vec<Shared> {
        let first_owner = self
            .users
            .iter()
            .find(|(_, r)| **r == Role::Owner)
            .map(|(e, _)| e.clone());
        let own = self.part(key).files;
        let mut taken: BTreeSet<String> = own.keys().cloned().collect();
        let mut out = Vec::new();
        for s in self.shares.iter().filter(|s| Self::reaches(s, key)) {
            let owner = match s.owner == crate::notify::OWNER {
                true => first_owner.clone().unwrap_or_else(|| s.owner.clone()),
                false => s.owner.clone(),
            };
            let handle: String = owner
                .split('@')
                .next()
                .unwrap_or("")
                .chars()
                .map(|c| match c.is_ascii_alphanumeric() {
                    true => c.to_ascii_lowercase(),
                    false => '-',
                })
                .collect();
            let files: BTreeMap<String, FileRef> = self
                .part(&s.owner)
                .files
                .into_iter()
                .filter(|(path, _)| s.item.covers(path))
                .collect();
            let mut placed = BTreeMap::new();
            for path in files.keys() {
                let at = place(path, &handle, &own, &taken);
                if let Some(a) = &at {
                    taken.insert(a.clone());
                }
                placed.insert(path.clone(), at);
            }
            out.push(Shared {
                owner,
                item: s.item.clone(),
                edit: s.edit,
                files,
                placed,
            });
        }
        out
    }

    /// The profile as the person kept under `key` is shown it: their own
    /// files and settings, their own shares, what is shared with them, and
    /// of the people only the list and their own details.
    pub fn view_for(&self, key: &str) -> Profile {
        let mut v = self.clone();
        let own = self.part(key);
        v.files = own.files;
        v.plugins = own.plugins;
        v.learn = own.learn;
        v.parts.clear();
        v.shares.retain(|s| s.owner == key);
        v.shared_with_me = self.shared_with(key);
        if key != crate::notify::OWNER {
            v.git_name = None;
            v.git_email = None;
            v.identities.retain(|e, _| e == key);
            v.github.retain(|e, _| e == key);
            v.pictures.retain(|e, _| e == key);
            v.terminals.retain(|e, _| e == key);
            v.networks.retain(|e, _| e == key);
            v.notify.people.retain(|e, _| e == key);
            v.notify.smtp = None;
        }
        v
    }

    /// Whether the person kept under `key` may read the contents `sha256`:
    /// one of their own files, or of an item shared with them.
    pub fn may_read(&self, key: &str, sha256: &str) -> bool {
        self.part(key).files.values().any(|f| f.sha256 == sha256)
            || self
                .shared_with(key)
                .iter()
                .any(|s| s.files.values().any(|f| f.sha256 == sha256))
    }

    /// What a sandbox of the person kept under `key` gets: their own
    /// files and plugins, then what is shared with them where they have
    /// no file of their own.
    pub fn for_sandbox_of(&self, key: &str) -> Profile {
        let mut p = self.clone();
        let own = self.part(key);
        p.files = own.files;
        p.plugins = own.plugins;
        p.learn = own.learn;
        for s in self.shared_with(key) {
            for (path, f) in s.files {
                if let Some(Some(at)) = s.placed.get(&path) {
                    p.files.insert(at.clone(), f);
                }
            }
        }
        p.parts.clear();
        p.shares.clear();
        p.shared_with_me.clear();
        p
    }

    /// The changes that take what one sandbox of the person kept under
    /// `key` learned into their own profile (`learned`).
    pub fn learned_as(
        &self,
        key: &str,
        l: &Learned,
        read: impl Fn(&FileRef) -> Option<String>,
    ) -> Vec<ProfileChange> {
        Self::of_part(self.part(key)).learned(l, read)
    }

    /// `change` applied to this profile itself (no person's part).
    fn apply_here(&self, change: ProfileChange) -> Result<Profile, ProfileError> {
        let mut p = self.clone();
        match change {
            ProfileChange::Git { name, email } => {
                p.git_name = Some(name);
                p.git_email = Some(email);
            }
            ProfileChange::PutFiles { files } => p.files.extend(
                files
                    .into_iter()
                    .map(|(path, body)| (path, FileRef::of(body.as_bytes()))),
            ),
            ProfileChange::PutBlobs { files } => p.files.extend(files),
            ProfileChange::RemoveFile { path } => {
                p.files.remove(&path);
            }
            ProfileChange::Learn { on } => p.learn = on,
            ProfileChange::SetUser { email, role } => {
                p.users.insert(normalize_email(&email)?, role);
            }
            ProfileChange::RemoveUser { email } => {
                let email = normalize_email(&email)?;
                p.users.remove(&email);
                p.identities.remove(&email);
                p.github.remove(&email);
                p.pictures.remove(&email);
                p.terminals.remove(&email);
                p.notify.people.remove(&email);
                p.networks.remove(&email);
                p.parts.remove(&email);
                p.shares.retain(|s| s.owner != email);
                for s in &mut p.shares {
                    s.with.retain(|w| *w != email);
                }
                p.shares.retain(|s| !s.with.is_empty());
            }
            ProfileChange::SetIdentity { user, name, email } => {
                let user = normalize_email(&user)?;
                let ok = |t: &str| {
                    !t.trim().is_empty() && t.len() <= 200 && !t.chars().any(char::is_control)
                };
                if !ok(&name) || !ok(&email) {
                    return Err(ProfileError::BadIdentity);
                }
                p.identities.insert(
                    user,
                    GitIdentity {
                        name: name.trim().to_owned(),
                        email: email.trim().to_owned(),
                    },
                );
            }
            ProfileChange::RemoveIdentity { user } => {
                p.identities.remove(&normalize_email(&user)?);
            }
            ProfileChange::SetGithub { user, login } => {
                let user = normalize_email(&user)?;
                match login.as_deref().map(str::trim) {
                    None => {
                        p.github.remove(&user);
                    }
                    Some(l) if valid_github_login(l) => {
                        p.github.insert(user, l.to_owned());
                    }
                    Some(l) => return Err(ProfileError::BadGithubLogin(l.to_owned())),
                }
            }
            ProfileChange::SetTerminal { user, terminal } => {
                let user = normalize_email(&user)?;
                match terminal {
                    None => {
                        p.terminals.remove(&user);
                    }
                    Some(t) if t.valid() => {
                        p.terminals.insert(user, t);
                    }
                    Some(_) => return Err(ProfileError::BadTerminal),
                }
            }
            ProfileChange::SetPicture { user, url } => {
                p.pictures.insert(normalize_email(&user)?, url);
            }
            ProfileChange::SetPlugins { plugins, files } => {
                p.files
                    .retain(|path, _| !path.starts_with(".claude/plugins/"));
                p.files.extend(files);
                p.plugins = plugins;
            }
            ProfileChange::SetNotify { subject, prefs } => {
                let subject = match subject.as_str() {
                    crate::notify::OWNER => subject,
                    _ => normalize_email(&subject)?,
                };
                p.notify.people.insert(subject, prefs);
            }
            ProfileChange::SetSmtp { smtp } => p.notify.smtp = smtp,
            ProfileChange::SetPi {
                models,
                default_model,
            } => {
                p.pi_models = models;
                p.pi_default_model = default_model;
            }
            ProfileChange::SetNetwork { subject, network } => {
                let subject = match subject.as_str() {
                    crate::notify::OWNER => subject,
                    _ => normalize_email(&subject)?,
                };
                match network {
                    Some(n) => p.networks.insert(subject, n),
                    None => p.networks.remove(&subject),
                };
            }
            ProfileChange::Share { .. }
            | ProfileChange::Unshare { .. }
            | ProfileChange::InShared { .. } => {
                return Err(ProfileError::Share("not a change to one profile".into()));
            }
        }
        p.validate()?;
        if (!self.users.is_empty() || !p.users.is_empty())
            && !p.users.values().any(|r| *r == Role::Owner)
        {
            return Err(ProfileError::NoOwner);
        }
        Ok(p)
    }

    /// This profile without anything about people: the list, their git
    /// identities, GitHub accounts, pictures, terminal typography and
    /// notification settings.
    /// What a sandbox is given.
    pub fn without_people(&self) -> Profile {
        Profile {
            users: BTreeMap::new(),
            identities: BTreeMap::new(),
            github: BTreeMap::new(),
            pictures: BTreeMap::new(),
            terminals: BTreeMap::new(),
            notify: Default::default(),
            ..self.clone()
        }
    }

    /// The newer of two versions wins; equal times go to the larger machine
    /// id, so every machine settles on the same one.
    pub fn newer_than(&self, other: &Profile) -> bool {
        self.head().newer_than(&other.head())
    }

    /// The contents a sandbox lacks, given the hash of each file it holds
    /// now (what `dine-guest profile have` prints).
    pub fn missing(&self, have: &BTreeMap<String, String>) -> BTreeSet<String> {
        self.files
            .iter()
            .filter(|(path, f)| have.get(*path) != Some(&f.sha256))
            .map(|(_, f)| f.sha256.clone())
            .collect()
    }

    pub fn head(&self) -> Head {
        Head {
            updated: self.updated,
            by: self.by.clone(),
        }
    }

    /// The changes that take what one sandbox learned into this profile:
    /// nothing unless learning is on, and only memory files.
    ///
    /// - A file the sandbox changed, while the profile still holds what the
    ///   sandbox was given, is taken as it is.
    /// - If the profile changed meanwhile (another sandbox, or the owner),
    ///   the profile's version stays and the lines this sandbox added are
    ///   appended, so neither side's notes are lost.
    /// - A project memory file the sandbox deleted is removed only while the
    ///   profile still holds the version it was given, at most
    ///   [`MAX_LEARNED_REMOVALS`] a pass, and never all of them at once.
    /// - Files that fail the profile's checks or no longer fit are skipped.
    ///
    /// `read` gives the text of one of this profile's files, for merging.
    pub fn learned(
        &self,
        l: &Learned,
        read: impl Fn(&FileRef) -> Option<String>,
    ) -> Vec<ProfileChange> {
        if !self.learn {
            return Vec::new();
        }
        let mut next = self.clone();
        let mut put = BTreeMap::new();
        let mut removals = Vec::new();
        for (path, seen) in &l.files {
            if !learnable_path(path) {
                continue;
            }
            let theirs = self.files.get(path);
            // Whether the profile's file holds this text.
            let holds = |f: &FileRef, text: Option<&String>| {
                text.is_some_and(|t| FileRef::of(t.as_bytes()) == *f)
            };
            match &seen.now {
                Some(now) => {
                    let body = match theirs {
                        Some(t) if holds(t, Some(now)) => continue,
                        Some(t) if !holds(t, seen.base.as_ref()) => {
                            let Some(t) = read(t) else { continue };
                            merge_lines(seen.base.as_deref().unwrap_or(""), &t, now)
                        }
                        _ => now.clone(),
                    };
                    let f = FileRef::of(body.as_bytes());
                    if theirs == Some(&f) {
                        continue;
                    }
                    let before = next.files.insert(path.clone(), f);
                    if next.validate().is_ok() {
                        put.insert(path.clone(), body);
                    } else {
                        match before {
                            Some(b) => next.files.insert(path.clone(), b),
                            None => next.files.remove(path),
                        };
                    }
                }
                None => {
                    if project_memory(path) && theirs.is_some_and(|t| holds(t, seen.base.as_ref()))
                    {
                        removals.push(path.clone());
                    }
                }
            }
        }
        let memory = self.files.keys().filter(|p| project_memory(p)).count();
        if removals.len() >= memory {
            removals.clear();
        }
        removals.truncate(MAX_LEARNED_REMOVALS);
        let mut changes = Vec::new();
        if !put.is_empty() {
            changes.push(ProfileChange::PutFiles { files: put });
        }
        changes.extend(
            removals
                .into_iter()
                .map(|path| ProfileChange::RemoveFile { path }),
        );
        changes
    }
}

/// `theirs`, plus the lines `mine` added to `base` that `theirs` lacks.
fn merge_lines(base: &str, theirs: &str, mine: &str) -> String {
    let old: std::collections::HashSet<&str> = base.lines().chain(theirs.lines()).collect();
    let mut out = theirs.to_owned();
    for line in mine.lines().filter(|l| !old.contains(l)) {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}
