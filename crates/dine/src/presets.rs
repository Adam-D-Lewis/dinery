//! Every agent dine can start by name, one row each: what it runs, how it
//! resumes, where it comes from, how it signs in, how dine learns its
//! status, and the config it finds in its home. harness.rs and base.rs read
//! from here. Each fact comes from the vendor's own docs, package or
//! source at the pinned version; one that could not be verified is left
//! unset (no prompt flag, no header) rather than guessed.

use crate::sandbox::Arch;
use dine_proto::{AnswerSource, MachineSettings, PresetInfo, PresetInstall, StatusMethod};

pub struct Preset {
    pub id: &'static str,
    pub name: &'static str,
    pub vendor: &'static str,
    /// The command line without the prompt. `{session}` becomes the
    /// agent's session id.
    pub launch: &'static [&'static str],
    pub prompt: Prompt,
    pub resume: Resume,
    pub install: Install,
    /// The `CREDENTIALS` preset it signs in with.
    pub credential: Option<&'static str>,
    pub status: StatusMethod,
    /// How dine knows it took a message dine typed in.
    pub proof: Proof,
    /// What shows it takes typed input.
    pub input: Input,
    /// How a message is pasted into it.
    pub paste: Paste,
    /// Where its final answer is read from. `None`: it keeps no record dine
    /// reads, so a scheduled run keeps the end of its terminal instead.
    pub answer: Option<AnswerSource>,
    /// Config written before it starts: MCP for the sandbox's Chrome,
    /// hooks, no auto-update, no telemetry.
    pub files: &'static [File],
    /// Its MCP config drives the sandbox's Chrome.
    pub browser: bool,
    /// Why it cannot be started yet. `None` when it can.
    pub not_ready: Option<&'static str>,
}

impl Preset {
    /// Whether a message typed in as `text` is read only on the proof that
    /// the agent submitted it, its hook having reported a prompt before
    /// (`hook_seen`) where it may be missing (`Hook::OnceSeen`).
    pub fn proves(&self, text: &str, hook_seen: bool) -> bool {
        match self.proof {
            Proof::Prompt { seen, hook, .. } => seen(text) && (hook != Hook::OnceSeen || hook_seen),
            Proof::Turn => false,
        }
    }

    /// Whether what is typed in while it works is proven taken too. One
    /// that is not is typed into only while it is idle.
    pub fn types_mid_turn(&self) -> bool {
        !matches!(self.proof, Proof::Prompt { queued: false, .. })
    }

    /// The name its proof is reported under (`dine_proto::Submitted::by`):
    /// its id, given to its hook, or its file of prompts.
    pub fn reporter(&self) -> String {
        match self.prompt_log() {
            Some(kind) => format!("log:{kind}"),
            None => self.id.to_owned(),
        }
    }

    /// Whether its file of prompts skips a prompt the same as the one
    /// before (Amp's history does).
    pub fn log_skips_repeats(&self) -> bool {
        self.prompt_log() == Some("amp-history")
    }

    /// The kind of file it records each prompt it takes in, read by its
    /// session as its proof (`TermFrame::PromptLog`).
    pub fn prompt_log(&self) -> Option<&'static str> {
        match self.proof {
            Proof::Prompt {
                hook: Hook::Log(kind),
                ..
            } => Some(kind),
            _ => None,
        }
    }

    pub fn ready(&self) -> bool {
        self.not_ready_on(Arch::here()).is_none()
    }

    /// Why it cannot be started on a machine with `arch`. `None` when it can.
    pub fn not_ready_on(&self, arch: Arch) -> Option<&'static str> {
        self.not_ready.or_else(|| {
            (!self.install.package().runs_on(arch)).then_some(
                "dine has no checked build of it for this machine's processor (arm64), so it is not available here.",
            )
        })
    }
}

/// How the first prompt is passed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prompt {
    /// `-- <prompt>`, so a prompt that starts with `-` stays a prompt.
    DashDash,
    /// `<flag> <prompt>`.
    Flag(&'static str),
    /// The last argument.
    Last,
    /// No verified way to start it with a prompt: it starts without one.
    Unsupported,
}

/// How dine knows an agent took a message it typed in.
#[derive(Debug, Clone, Copy)]
pub enum Proof {
    /// Its prompt-submit hook hands dine-guest the prompt it took, which
    /// the session tells dined (`dine_proto::Took`): a message is read
    /// only once the agent submitted its text after it was typed in, and
    /// typed in again until then (`messages::next`). `seen` says whether
    /// the hook sees a text at all: a command to the program itself never
    /// reaches it, so such a message has the `Turn` sign, typed in once.
    /// `queued`: a prompt typed in while it works is proven too, so it may
    /// be typed into then. `hook`: where the proof comes from.
    Prompt {
        seen: fn(&str) -> bool,
        queued: bool,
        hook: Hook,
    },
    /// No hook of it gets the prompt: a turn starting after the typing, or
    /// one under way ending, is the strongest sign there is
    /// (`messages::mark_read`), and a message is typed in once.
    Turn,
}

/// The proofs a program started with this build's files has. A program
/// started with an earlier build's (an upgrade never starts it again) has
/// none of their hooks loaded: its messages keep the turn rule until it
/// next starts.
pub const PROOF_CONFIG: u32 = 1;

/// Where an agent's proof of a submitted prompt comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hook {
    /// A hook in config dine writes on every boot: always there.
    Always,
    /// A hook in config dine writes only when it is missing, which a
    /// sandbox made before it lacks: relied on once it has reported a
    /// prompt (`model::Agent::prompt_hook_seen`).
    OnceSeen,
    /// No hook: the file of this kind it records each prompt in
    /// (`dine_guest::prompt_log`).
    Log(&'static str),
}

/// How a message is pasted into an agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Paste {
    /// In one paste.
    Whole,
    /// In pastes of at most this many lines and characters, then one
    /// Enter: a longer paste it folds into a placeholder its hook names.
    Chunks { lines: usize, chars: usize },
}

impl Paste {
    /// `text` as the pastes it goes in as.
    pub fn split(self, text: &str) -> Vec<String> {
        let Paste::Chunks { lines, chars } = self else {
            return vec![text.to_owned()];
        };
        let mut out = vec![String::new()];
        for c in text.chars() {
            let cur = out.last_mut().expect("one");
            let full = cur.chars().count() >= chars
                || (cur.ends_with('\n') && cur.matches('\n').count() >= lines);
            if full {
                out.push(String::new());
            }
            out.last_mut().expect("one").push(c);
        }
        out
    }
}

/// What shows an agent takes typed input.
#[derive(Debug, Clone, Copy)]
pub enum Input {
    /// Its status: idle, or waiting for its person.
    Status,
    /// Its status, and its screen, by this reading of it: its empty input
    /// box before a message is typed in, and the message in that box before
    /// Enter. A program resuming a conversation can show a dialog instead,
    /// which would drop the paste and take Enter as its answer.
    Box {
        read: fn(&str) -> Option<InputBox>,
        /// The keys that clear what the box holds, each pressed in turn;
        /// none known: text there that a typing of dine's left waits too.
        clear: &'static [&'static [u8]],
    },
}

/// An input box on an agent's screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputBox {
    Empty,
    /// Text: all it shows, a line each.
    Holds(String),
}

/// Whether an agent's prompt hook sees `text` typed in. Checked live on
/// each pinned version: a slash command (`/compact`, `/help`) runs without
/// it everywhere, and a shell command (`!ls`) in Claude Code, Codex, Pi,
/// Kimi, Copilot and Gemini CLI; the others take a pasted `!ls` as a
/// prompt, but a typed `!` is a shell there too, so neither is relied on.
pub fn hook_sees(text: &str) -> bool {
    !matches!(text.trim_start().chars().next(), Some('/' | '!'))
}

/// aider records every prompt it takes, its own commands too.
fn sees_all(_: &str) -> bool {
    true
}

/// Cursor CLI's input box, as 2026.11.22-e9042b2 draws it: the last line
/// starting with "→", its text after it (a paste of several lines folded
/// as "[Pasted text #1 +45 lines]"), "Plan, search, build anything" or
/// "Add a follow-up" when empty. `None`: no box shows (it still starts).
pub fn cursor_box(screen: &str) -> Option<InputBox> {
    let lines: Vec<&str> = screen.lines().collect();
    let from = lines.len().saturating_sub(15);
    let at = from
        + lines[from..]
            .iter()
            .rposition(|l| l.trim_start().starts_with('→'))?;
    let first = lines[at].trim_start()['→'.len_utf8()..].trim();
    // What it wraps onto the lines below, up to the first empty one.
    let more = lines[at + 1..]
        .iter()
        .map(|l| l.trim())
        .take_while(|l| !l.is_empty());
    Some(match first {
        "" | "Plan, search, build anything" | "Add a follow-up" => InputBox::Empty,
        _ => InputBox::Holds(
            std::iter::once(first)
                .chain(more)
                .collect::<Vec<_>>()
                .join("\n"),
        ),
    })
}

/// Claude Code's input box, as 2.1.324 draws it at the bottom of its screen:
/// a rule, a line that starts with "❯" (alone when empty, "❯" and a no-break
/// space before what is typed, a paste of several lines as one line
/// "[Pasted text #1 +44 lines]"), any further typed lines, then a rule.
/// Its dialogs (a permission prompt, "Resume this conversation?") put "❯"
/// before a numbered option, never between two rules. With prompts queued
/// mid-turn an empty box shows the hint "Press up to edit queued
/// messages". `None`: no box shows.
pub fn claude_box(screen: &str) -> Option<InputBox> {
    let lines: Vec<&str> = screen.lines().collect();
    let rule = |l: &str| {
        let t = l.trim();
        t.chars().count() >= 20 && t.chars().all(|c| c == '─')
    };
    let bottom = lines.iter().rposition(|l| rule(l))?;
    let top = lines[..bottom].iter().rposition(|l| l.starts_with('❯'))?;
    if top == 0 || !rule(lines[top - 1]) || lines[top + 1..bottom].iter().any(|l| rule(l)) {
        return None;
    }
    let first = lines[top]['❯'.len_utf8()..].trim();
    let more: Vec<&str> = lines[top + 1..bottom].iter().map(|l| l.trim()).collect();
    let hint = first == "Press up to edit queued messages";
    Some(
        match (first.is_empty() || hint) && more.iter().all(|l| l.is_empty()) {
            true => InputBox::Empty,
            false => InputBox::Holds(
                std::iter::once(first)
                    .chain(more)
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
        },
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resume {
    /// This command line, with `{session}` filled in.
    Argv(&'static [&'static str]),
    /// `sh -c <script> dine <session> [prompt]`.
    Script(&'static str),
    /// It cannot continue a session: a restart starts it again, without the prompt.
    None,
}

pub enum Install {
    /// In the base image.
    Baked {
        package: Package,
        /// The checks it failed, as a sentence. `None` when all were clean.
        warning: Option<&'static str>,
    },
    /// Installed inside the sandbox, as root there, when an agent of it starts.
    OnDemand {
        package: Package,
        /// The checks it failed, as a sentence. `None` when all were clean.
        warning: Option<&'static str>,
    },
}

impl Install {
    pub fn package(&self) -> &Package {
        match self {
            Install::Baked { package, .. } | Install::OnDemand { package, .. } => package,
        }
    }

    pub fn warning(&self) -> Option<&'static str> {
        match self {
            Install::Baked { warning, .. } | Install::OnDemand { warning, .. } => *warning,
        }
    }

    /// Installed inside a sandbox, with `install_script`, when its marker
    /// is missing there. A baked archive's marker is in the base image, so
    /// only a sandbox made from an older base installs it. A baked npm
    /// package is never installed in a sandbox.
    pub fn in_sandbox(&self) -> bool {
        match self {
            Install::OnDemand { .. } => true,
            Install::Baked { package, .. } => matches!(package.source, Source::Tarball { .. }),
        }
    }
}

/// One exact version of an agent and where it comes from.
pub struct Package {
    pub version: &'static str,
    /// The program it puts on PATH.
    pub bin: &'static str,
    pub source: Source,
}

impl Package {
    /// dine pins a build of it for `arch`.
    pub fn runs_on(&self, arch: Arch) -> bool {
        match &self.source {
            Source::Tarball { .. } => self.source.asset(arch).is_some(),
            Source::Npm { .. } | Source::Uv { .. } => true,
        }
    }
}

pub enum Source {
    Npm {
        name: &'static str,
        /// It needs its install scripts. False installs it with `--ignore-scripts`.
        scripts: bool,
        /// False installs it with `--omit=optional`.
        optional: bool,
        /// Its dependencies are resolved as the registry stood at this time
        /// (`npm install --before`), so a dependency range never takes a
        /// release published after the pin was reviewed: set it to the time
        /// of that review, after the version and its platform packages were
        /// published.
        deps_before: &'static str,
    },
    /// A release archive per processor, checked against its digest and
    /// unpacked under /opt. `None` for arm64 when there is no build dine
    /// can check for it: the preset is then not available on such a machine.
    Tarball {
        x86_64: Asset,
        aarch64: Option<Asset>,
    },
    /// A Python tool, installed by uv with its own Python.
    Uv {
        name: &'static str,
        python: &'static str,
        /// As `Npm`'s: dependencies newer than this are never taken
        /// (`uv tool install --exclude-newer`).
        deps_before: &'static str,
    },
}

/// One build of a release archive: `path` inside it is linked to
/// `/usr/local/bin/<bin>`.
#[derive(Debug, Clone, Copy)]
pub struct Asset {
    pub url: &'static str,
    pub digest: Digest,
    pub path: &'static str,
}

impl Source {
    /// The archive for `arch`; `None` when this is not an archive or has
    /// no build for it.
    pub fn asset(&self, arch: Arch) -> Option<&Asset> {
        match (self, arch) {
            (Source::Tarball { x86_64, .. }, Arch::X86_64) => Some(x86_64),
            (Source::Tarball { aarch64, .. }, Arch::Aarch64) => aarch64.as_ref(),
            _ => None,
        }
    }
}

/// A download's pinned hash, hex: the one its publisher gives.
#[derive(Debug, Clone, Copy)]
pub enum Digest {
    Sha256(&'static str),
    Sha512(&'static str),
}

impl Digest {
    /// A shell line that fails unless `file` (shell-quoted) has this digest.
    pub fn check(&self, file: &str) -> String {
        let (hex, tool) = match self {
            Digest::Sha256(h) => (h, "sha256sum"),
            Digest::Sha512(h) => (h, "sha512sum"),
        };
        format!("echo '{hex}  '{file} | {tool} -c --quiet")
    }
}

pub struct File {
    pub place: Place,
    /// Relative to the agent's home for `Home`, absolute for `Etc`.
    pub path: &'static str,
    pub contents: Contents,
    /// Written on every boot. Otherwise only when missing, so the agent's
    /// own changes survive.
    pub replace: bool,
}

/// A config file's text: fixed, or made from the settings of the machine
/// the sandbox is on, which may leave the file out.
#[derive(Debug, Clone, Copy)]
pub enum Contents {
    Text(&'static str),
    ForMachine(fn(&MachineSettings) -> Option<String>),
    /// Made from what the sandbox holds and where its projects are.
    ForSandbox(fn(&Sandbox) -> String),
}

/// What a config file made for one sandbox depends on.
#[derive(Debug, Clone, Default)]
pub struct Sandbox {
    /// The variables of the credentials it holds.
    pub envs: Vec<String>,
    /// `/workspace` and each project's folder.
    pub workspaces: Vec<String>,
}

impl Contents {
    pub fn render(&self, m: &MachineSettings) -> Option<std::borrow::Cow<'static, str>> {
        self.render_for(m, &Sandbox::default())
    }

    /// As written into sandbox `s`.
    pub fn render_for(
        &self,
        m: &MachineSettings,
        s: &Sandbox,
    ) -> Option<std::borrow::Cow<'static, str>> {
        match self {
            Contents::Text(t) => Some((*t).into()),
            Contents::ForMachine(f) => f(m).map(Into::into),
            Contents::ForSandbox(f) => Some(f(s).into()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// In the agent's home, owned by the agent.
    Home,
    /// Under /etc, owned by root, so the agent cannot change it.
    Etc,
}

/// A vault credential preset: the variable a sandbox sees, holding a
/// placeholder, and the hosts the real value may go to.
pub struct CredentialPreset {
    pub name: &'static str,
    pub env: &'static str,
    pub hosts: &'static [&'static str],
    /// The headers the real value may go in, never empty: a value swapped
    /// into any header could be quoted back by the host.
    pub headers: &'static [&'static str],
    /// Run as the agent on boot when the sandbox holds it, to sign the CLI
    /// in with the placeholder.
    pub login: Option<&'static str>,
}

/// Credentials that also go into a sandbox as their rest after a public
/// prefix, as `REST_OF_<VAR>`, for an agent that recognizes the kind of
/// token by its prefix: the agent is handed the prefix followed by the
/// placeholder for the rest. `(variable, prefix)`.
pub const SPLIT_SECRETS: &[(&str, &str)] = &[("CLAUDE_CODE_OAUTH_TOKEN", "sk-ant-oat01-")];

/// The hosts of the "Common dev hosts" network (`dine new --net dev`):
/// package registries, GitHub and model APIs. The app reads the same file.
pub fn dev_hosts() -> Vec<String> {
    #[derive(serde::Deserialize)]
    struct NetPresets {
        dev: Vec<String>,
    }
    let p: NetPresets = serde_json::from_str(include_str!("../../../web/src/net-presets.json"))
        .expect("net-presets.json is valid");
    p.dev
}

/// How the dummy refresh token dine writes into agy's token file begins
/// (`AGY_TOKEN_FILE`): dine's API guard answers agy's refresh with it.
pub const AGY_DUMMY_REFRESH: &str = "dine-holds-the-refresh-token-";

/// Writes agy's token file (docs/agents.md, Google Antigravity) from the
/// placeholder in `$ANTIGRAVITY_OAUTH_TOKEN`, mode 0600. Only the
/// placeholder and a random dummy go in: no account data reaches the shell.
/// A token file dine did not write (a sign-in made by hand) is kept.
const AGY_TOKEN_FILE: &str = r#"set -e
case "$ANTIGRAVITY_OAUTH_TOKEN" in *[!A-Za-z0-9._~+/=\$-]*|'') echo "unexpected placeholder" >&2; exit 1 ;; esac
d="$HOME/.gemini/antigravity-cli"
# A sign-in made by hand in the sandbox is the owner's: left alone.
if [ -s "$d/antigravity-oauth-token" ] && ! grep -q '"refresh_token":"dine-holds-the-refresh-token-' "$d/antigravity-oauth-token"; then exit 0; fi
mkdir -p "$d"
umask 077
dummy=$(od -An -N16 -tx1 /dev/urandom | tr -d ' 
')
printf '{"token":{"access_token":"%s","token_type":"Bearer","refresh_token":"dine-holds-the-refresh-token-%s","expiry":"2099-01-01T00:00:00Z"},"auth_method":"consumer"}' "$ANTIGRAVITY_OAUTH_TOKEN" "$dummy" > "$d/antigravity-oauth-token.tmp"
chmod 600 "$d/antigravity-oauth-token.tmp"
mv "$d/antigravity-oauth-token.tmp" "$d/antigravity-oauth-token""#;

pub const CREDENTIALS: &[CredentialPreset] = &[
    CredentialPreset {
        name: "github",
        env: "GH_TOKEN",
        hosts: &["github.com", "api.github.com"],
        headers: &["Authorization"],
        login: None,
    },
    CredentialPreset {
        name: "anthropic",
        env: "ANTHROPIC_API_KEY",
        hosts: &["api.anthropic.com"],
        headers: &["x-api-key"],
        login: None,
    },
    // A `claude setup-token` token.
    CredentialPreset {
        name: "claude",
        env: "CLAUDE_CODE_OAUTH_TOKEN",
        hosts: &["api.anthropic.com"],
        headers: &["Authorization"],
        login: None,
    },
    CredentialPreset {
        name: "openai",
        env: "OPENAI_API_KEY",
        hosts: &["api.openai.com"],
        headers: &["Authorization"],
        login: Some("printenv OPENAI_API_KEY | codex login --with-api-key >/dev/null"),
    },
    // A ChatGPT connection (`dine connect chatgpt`, OpenAI's Sign in with
    // ChatGPT token sharing): dined holds the refresh token and renews the
    // access token, which goes only to api.openai.com. Codex reads the
    // placeholder as its model provider's key (`CODEX_SCRIPT`): no sign-in
    // file.
    CredentialPreset {
        name: "chatgpt",
        env: "CODEX_CHATGPT_OAUTH_TOKEN",
        hosts: &["api.openai.com"],
        headers: &["Authorization"],
        login: None,
    },
    // A Gemini API key; Gemini CLI 0.68.0 sends it as x-goog-api-key.
    CredentialPreset {
        name: "gemini",
        env: "GEMINI_API_KEY",
        hosts: &["generativelanguage.googleapis.com"],
        headers: &["x-goog-api-key"],
        login: None,
    },
    // A Google Antigravity connection (`connect`, provider `antigravity`):
    // the machine keeps the refresh token and swaps the access token in
    // only toward agy's Cloud Code servers. agy reads no variable, so its
    // token file is written from the placeholder: a far expiry, so agy
    // never refreshes, and a dummy refresh token unique to this boot.
    CredentialPreset {
        name: "antigravity",
        env: "ANTIGRAVITY_OAUTH_TOKEN",
        hosts: &[
            "cloudcode-pa.googleapis.com",
            "daily-cloudcode-pa.googleapis.com",
            "www.googleapis.com",
            // Where agy refreshes; the guard answers it (`api_guard::TOKEN_HOST`).
            "oauth2.googleapis.com",
        ],
        headers: &["Authorization"],
        login: Some(AGY_TOKEN_FILE),
    },
    // An ampcode.com access token (sgamp_...). Its header (Authorization) is
    // not verified.
    CredentialPreset {
        name: "amp",
        env: "AMP_API_KEY",
        hosts: &["ampcode.com"],
        headers: &["Authorization"],
        login: None,
    },
    // A fine-grained PAT with Copilot Requests. Its header, and whether it
    // is exchanged for a shorter-lived token, are not verified.
    CredentialPreset {
        name: "copilot",
        env: "COPILOT_GITHUB_TOKEN",
        hosts: &[
            "api.github.com",
            "api.individual.githubcopilot.com",
            "api.business.githubcopilot.com",
            "api.enterprise.githubcopilot.com",
        ],
        headers: &["Authorization"],
        login: None,
    },
    // A Cursor API key, sent as Authorization to api2.cursor.sh, which
    // returns the session token the CLI then uses from inside the sandbox.
    CredentialPreset {
        name: "cursor",
        env: "CURSOR_API_KEY",
        hosts: &["api2.cursor.sh"],
        headers: &["Authorization"],
        login: None,
    },
    // Services agents call for people, sent as `Authorization: Bearer`
    // (Grafana's metrics and logs endpoints take Basic auth, also in
    // Authorization). Grafana Cloud stacks live under grafana.net.
    CredentialPreset {
        name: "grafana",
        env: "GRAFANA_CLOUD_API_KEY",
        hosts: &["grafana.com", "*.grafana.net"],
        headers: &["Authorization"],
        login: None,
    },
    CredentialPreset {
        name: "huggingface",
        env: "HF_TOKEN",
        hosts: &["huggingface.co", "*.huggingface.co"],
        headers: &["Authorization"],
        login: None,
    },
    // Fireworks' OpenAI-compatible and Anthropic-compatible APIs both take
    // `Authorization: Bearer` (checked against api.fireworks.ai/inference).
    CredentialPreset {
        name: "fireworks",
        env: "FIREWORKS_API_KEY",
        hosts: &["api.fireworks.ai"],
        headers: &["Authorization"],
        login: None,
    },
    CredentialPreset {
        name: "openrouter",
        env: "OPENROUTER_API_KEY",
        hosts: &["openrouter.ai"],
        headers: &["Authorization"],
        login: None,
    },
    // A Cloudflare API token, for wrangler and the API. Settings >
    // Connectors (`dine connect cloudflare`) also lists what it reaches.
    CredentialPreset {
        name: "cloudflare",
        env: "CLOUDFLARE_API_TOKEN",
        hosts: &["api.cloudflare.com"],
        headers: &["Authorization"],
        login: None,
    },
];

/// What the checks on Google Antigravity's pinned build found. It is
/// Google's own build, from Google's storage, matching the SHA-512 Google's
/// updater gives; this is what is left.
const AGY_WARNING: &str = "Google publishes no source, build provenance or advisory data to check it against, and a new build comes out almost every day.";

/// uv, which installs Python agents with their own Python. Release 0.13.8
/// from astral-sh/uv, checked with the release's SHA-256.
const UV: Source = Source::Tarball {
    x86_64: Asset {
        url: "https://github.com/astral-sh/uv/releases/download/0.13.8/uv-x86_64-unknown-linux-gnu.tar.gz",
        digest: Digest::Sha256("5acfd9177cfecf0bf87578f059728215ccc884388988f55f7a65041b57387d91"),
        path: "uv-x86_64-unknown-linux-gnu/uv",
    },
    aarch64: Some(Asset {
        url: "https://github.com/astral-sh/uv/releases/download/0.13.8/uv-aarch64-unknown-linux-gnu.tar.gz",
        digest: Digest::Sha256("74f2f5c6024d397481db228db8fc25eed420db192243f88438c118e7e013e585"),
        path: "uv-aarch64-unknown-linux-gnu/uv",
    }),
};

/// Resumes the Claude session if it was ever saved; a first start that
/// never got going (say it stopped at a dialog) starts again with its prompt.
const RESUME_CLAUDE: &str = r#"export DISABLE_AUTOUPDATER=1
id=$1; shift
if ls "$HOME"/.claude/projects/*/"$id.jsonl" >/dev/null 2>&1; then
  exec claude --permission-mode auto --resume "$id"
fi
if [ $# -gt 0 ]; then exec claude --permission-mode auto --session-id "$id" -- "$@"; fi
exec claude --permission-mode auto --session-id "$id""#;

/// Claude Code hooks report status to the session through dine-guest, and
/// UserPromptSubmit the prompt it took (`Proof::Prompt`); an older
/// dine-guest without `claude-prompt` still reports working.
/// Managed settings live in /etc, so the agent user cannot remove them.
/// The image pins Claude Code, so it never updates itself.
/// The bypass-permissions warning is already accepted: the sandbox is
/// the boundary, and an agent started from a phone must not stop at it.
/// For the same reason `/` is a working directory, and `Read(//**)` and
/// `Edit(//**)` allow every absolute path, so Claude Code reads and edits
/// files anywhere in the sandbox (home, /tmp, /etc, other projects) without
/// asking. An allow rule holds for a symlink only when the link and its
/// target both match, which `//**` always does, so a read of /etc/os-release
/// (a link to /usr/lib/os-release) is allowed by rule. Edit rules cover Write and NotebookEdit,
/// Read rules Grep and Glob, and both cover shell redirects. Auto mode's
/// classifier still reviews shell commands and writes to protected paths
/// such as `.git` and `.claude`.
/// `effortLevel` is the default effort (Claude Code takes low, medium, high
/// or xhigh there); an agent started with its own effort gets
/// `CLAUDE_CODE_EFFORT_LEVEL`, which outranks it (`harness::Tune`).
/// dined rewrites this file on every boot, so a change reaches existing
/// sandboxes without a new base image.
const CLAUDE_MANAGED_SETTINGS: &str = r#"{
  "model": "claude-opus-5-5",
  "effortLevel": "high",
  "skipDangerousModePermissionPrompt": true,
  "permissions": {"additionalDirectories": ["/"], "allow": ["Read(//**)", "Edit(//**)"]},
  "env": {"DISABLE_AUTOUPDATER": "1", "DISABLE_TELEMETRY": "1", "DISABLE_ERROR_REPORTING": "1"},
  "hooks": {
    "UserPromptSubmit": [{"hooks": [{"type": "command", "command": "dine-guest hook claude-prompt || dine-guest hook working"}]}],
    "PreToolUse": [{"hooks": [{"type": "command", "command": "dine-guest hook working"}]}],
    "Notification": [{"hooks": [{"type": "command", "command": "dine-guest hook claude-notification"}]}],
    "Stop": [{"hooks": [{"type": "command", "command": "dine-guest hook idle"}]}]
  }
}
"#;

/// dine's own instructions for Claude Code in a sandbox. Claude Code reads
/// this managed file before the person's `~/.claude/CLAUDE.md` (from the
/// profile, when they gave one), so theirs comes after it. Under /etc, so
/// the agent cannot remove it; rewritten on every boot.
pub const SANDBOX_INSTRUCTIONS: &str = "/etc/claude-code/CLAUDE.md";

/// Starts at the prompt, with Playwright MCP driving the sandbox's own Chrome.
const CLAUDE_HOME_CONFIG: &str = r#"{"hasCompletedOnboarding":true,"theme":"dark","mcpServers":{"playwright":{"type":"stdio","command":"playwright-mcp","args":["--cdp-endpoint","http://127.0.0.1:9222"]}}}
"#;

const CODEX_CONFIG: &str = r#"[mcp_servers.playwright]
command = "playwright-mcp"
args = ["--cdp-endpoint", "http://127.0.0.1:9222"]
"#;

/// Codex hands each finished turn's last message to its `notify` program
/// (the JSON as the last argument), which keeps it for a scheduled run's
/// answer. Given on the command line, so it reaches existing sandboxes,
/// whose config.toml dine does not replace.
const CODEX_NOTIFY: &str = r#"notify=["/usr/local/bin/dine-guest","hook","codex-notify"]"#;

/// Starts Codex, on the ChatGPT plan when a ChatGPT connection is granted:
/// OpenAI's documented provider for Sign in with ChatGPT token sharing
/// (<https://developers.openai.com/siwc/token-sharing-open-source/codex-app-server>),
/// the Responses API at api.openai.com/v1 with the connection's placeholder
/// as its bearer token, no Codex sign-in, over HTTP (its WebSocket transport
/// is not part of the preview). Given on the command line, so it reaches
/// existing sandboxes and follows the grant both ways.
const CODEX_SCRIPT: &str = r#"if [ -n "$CODEX_CHATGPT_OAUTH_TOKEN" ]; then
  set -- -c 'model_provider="dine_chatgpt"' \
    -c 'model_providers.dine_chatgpt.name="ChatGPT plan"' \
    -c 'model_providers.dine_chatgpt.base_url="https://api.openai.com/v1"' \
    -c 'model_providers.dine_chatgpt.env_key="CODEX_CHATGPT_OAUTH_TOKEN"' \
    -c 'model_providers.dine_chatgpt.wire_api="responses"' \
    -c 'model_providers.dine_chatgpt.requires_openai_auth=false' \
    -c 'model_providers.dine_chatgpt.supports_websockets=false' "$@"
fi
exec codex "$@""#;

/// Codex's managed config, in /etc, which Codex 0.169.0 reads as managed
/// and dined rewrites on every boot. Each part keeps a dialog away that
/// took the first message typed in (checked live): its UserPromptSubmit
/// hook, which tells the prompt it took (`Proof`), needs no review there
/// ("Hooks need review"); no update check ("Update available", whose
/// Enter runs an install); the sandbox's folders trusted ("Trust this
/// folder?"). dine's `-c` override on the command line keeps Codex out of
/// its shared background daemon, so the hook runs in the agent's own
/// session.
fn codex_managed(s: &Sandbox) -> String {
    let mut out = String::from("check_for_update_on_startup = false\n\n");
    out += "[[hooks.UserPromptSubmit]]\n";
    out += "hooks = [{ type = \"command\", command = \"/usr/local/bin/dine-guest hook prompt codex /prompt\" }]\n";
    for w in &s.workspaces {
        let key = w.replace('\\', "\\\\").replace('"', "\\\"");
        out += &format!("\n[projects.\"{key}\"]\ntrust_level = \"trusted\"\n");
    }
    out
}

/// opencode's plugin: its `chat.message` hook tells the prompt it took,
/// the text parts it was typed as (`Proof`).
const OPENCODE_PLUGIN: &str = r#"// dine: tells dine which prompt opencode took, through dine-guest.
// Written by dine on every boot; changes to it do not last.
import { spawnSync } from "node:child_process"

export const Dine = async () => ({
  "chat.message": async (input, output) => {
    const prompt = output.parts
      .filter((p) => p.type === "text" && !p.synthetic)
      .map((p) => p.text)
      .join("\n")
    try {
      spawnSync("/usr/local/bin/dine-guest", ["hook", "prompt", "opencode", "/prompt"], {
        input: JSON.stringify({ prompt }),
        stdio: ["pipe", "ignore", "ignore"],
        timeout: 5000,
      })
    } catch {}
  },
})
"#;

/// With any plugin, opencode installs `@opencode-ai/plugin` in its config
/// folder before it starts, from the npm registry, and shows nothing until
/// then. Marked installed, it starts at once.
const OPENCODE_PACKAGE: &str = r#"{"dependencies":{"@opencode-ai/plugin":"1.19.5"}}
"#;
const OPENCODE_LOCK: &str = r#"{"name":"opencode","lockfileVersion":3,"requires":true,"packages":{"":{"dependencies":{"@opencode-ai/plugin":"1.19.5"}}}}
"#;

/// Amp's welcome tour on a fresh home takes keys typed into it.
const AMP_SESSION: &str = r#"{"neoWelcomeDismissed": true}
"#;

/// The `mcpServers` shape most agents share, for the sandbox's Chrome.
const MCP_SERVERS: &str = r#"{"mcpServers":{"playwright":{"command":"playwright-mcp","args":["--cdp-endpoint","http://127.0.0.1:9222"]}}}
"#;

/// Pi trusts project files without asking and sends no install telemetry.
/// Pi finds its models from the provider keys in its environment. Pi talks
/// to Anthropic as Claude Code does (its identity, tool names and betas),
/// which a Claude subscription token needs, only for a key containing
/// `sk-ant-oat`, and the placeholder in `CLAUDE_CODE_OAUTH_TOKEN` is not
/// one: as a plain bearer token every request was refused with a 429. So a
/// sandbox holding the `claude` credential gets Pi the token's public
/// prefix followed by the placeholder for the rest (see [`SPLIT_SECRETS`]),
/// which becomes the real token on the way to api.anthropic.com. An
/// Anthropic API key, when there is one, wins.
const PI_SCRIPT: &str = r#"export PI_SKIP_VERSION_CHECK=1 PI_TELEMETRY=0 PI_PROGRAM_STATUS=0
if [ -z "$ANTHROPIC_API_KEY" ] && [ -n "$REST_OF_CLAUDE_CODE_OAUTH_TOKEN" ]; then
  export ANTHROPIC_OAUTH_TOKEN="sk-ant-oat01-$REST_OF_CLAUDE_CODE_OAUTH_TOKEN"
fi
exec pi "$@""#;

/// Started with dine's session id, so its session file can be found by it.
const PI_LAUNCH: &[&str] = &["sh", "-c", PI_SCRIPT, "pi", "--session-id", "{session}"];

/// Pi's files. `models.json` is the machine's own (`MachineSettings`),
/// written only when it has one; Pi picks the Anthropic betas itself, as a
/// configured `anthropic-beta` header would replace all of them.
const PI_FILES: &[File] = &[
    File {
        place: Place::Home,
        path: ".pi/agent/settings.json",
        contents: Contents::ForMachine(pi_settings),
        replace: false,
    },
    File {
        place: Place::Home,
        path: ".pi/agent/models.json",
        contents: Contents::ForMachine(pi_models),
        replace: false,
    },
    File {
        place: Place::Home,
        path: ".pi/agent/mcp.json",
        contents: Contents::Text(MCP_SERVERS),
        replace: false,
    },
    // Its status hooks, as an extension Pi loads from its home.
    File {
        place: Place::Home,
        path: ".pi/agent/extensions/dine-status.ts",
        contents: Contents::Text(include_str!("pi-status.ts")),
        replace: true,
    },
];

fn pi_models(m: &MachineSettings) -> Option<String> {
    m.pi_models.as_ref().map(|t| format!("{}\n", t.trim_end()))
}

/// Pi's model when the machine names none: Claude, which the `claude`
/// subscription or an Anthropic API key reaches from any machine.
pub const PI_FALLBACK_MODEL: &str = "anthropic/claude-opus-5-5";

/// Pi trusts project files, sends no install telemetry, and starts on the
/// machine's default model.
fn pi_settings(m: &MachineSettings) -> Option<String> {
    let model = m.pi_default_model.as_deref().unwrap_or(PI_FALLBACK_MODEL);
    let (provider, model) = model.split_once('/')?;
    let s = serde_json::json!({
        "defaultProjectTrust": "always",
        "enableInstallTelemetry": false,
        "defaultProvider": provider,
        "defaultModel": model,
    });
    Some(format!("{s}\n"))
}

/// Gemini CLI: no auto-update or usage statistics, Playwright MCP trusted,
/// and hooks that report status. Hooks run with a cleaned environment and
/// must print JSON, hence the full path and the `{}`.
const GEMINI_SETTINGS: &str = r#"{
  "general": {"enableAutoUpdate": false, "enableAutoUpdateNotification": false},
  "security": {"auth": {"selectedType": "gemini-api-key"}},
  "privacy": {"usageStatisticsEnabled": false},
  "mcpServers": {"playwright": {"command": "playwright-mcp", "args": ["--cdp-endpoint", "http://127.0.0.1:9222"], "trust": true}},
  "hooks": {
    "BeforeAgent": [{"hooks": [{"type": "command", "command": "/usr/local/bin/dine-guest hook working >/dev/null 2>&1; echo '{}'"}, {"type": "command", "command": "/usr/local/bin/dine-guest hook gemini-prompt >/dev/null 2>&1; echo '{}'"}]}],
    "AfterAgent": [{"hooks": [{"type": "command", "command": "/usr/local/bin/dine-guest hook idle >/dev/null 2>&1; echo '{}'"}]}],
    "Notification": [{"hooks": [{"type": "command", "command": "/usr/local/bin/dine-guest hook needs_input >/dev/null 2>&1; echo '{}'"}]}]
  }
}
"#;

const OPENCODE_CONFIG: &str = r#"{"$schema":"https://opencode.ai/config.json","autoupdate":false,"permission":"allow","mcp":{"playwright":{"type":"local","command":["playwright-mcp","--cdp-endpoint","http://127.0.0.1:9222"],"enabled":true}}}
"#;

/// agy's settings: the Gemini API key backend only when the sandbox holds
/// a Gemini key (with it set and no key, agy refuses to start; without it,
/// agy uses its Google sign-in), and its folders trusted, so it asks
/// nothing: agy trusts exact folders, not their subfolders.
fn antigravity_settings(s: &Sandbox) -> String {
    let mut v = serde_json::json!({
        "permissions": {"allow": ["mcp(playwright/*)"]},
        "trustedWorkspaces": s.workspaces,
    });
    if s.envs.iter().any(|e| e == "GEMINI_API_KEY") {
        v["modelProvider"] = "gemini".into();
    }
    format!("{v}\n")
}

/// agy's onboarding (colour scheme, terms and data use) recorded as done,
/// so it opens straight into its prompt. The data-use choice is the
/// account's own, kept by Google; this file does not answer it.
const ANTIGRAVITY_ONBOARDING: &str = r#"{"consumerOnboardingComplete":true,"enterpriseOnboardingComplete":false,"onboardingComplete":true}
"#;

/// Antigravity has no prompt-submit hook: a model call means working.
const ANTIGRAVITY_HOOKS: &str = r#"{"dine": {
  "PreInvocation": [{"type": "command", "command": "/usr/local/bin/dine-guest hook working", "timeout": 10}, {"type": "command", "command": "/usr/local/bin/dine-guest hook prompt antigravity /lastUserInput /invocationNum=0", "timeout": 10}],
  "Stop": [{"type": "command", "command": "/usr/local/bin/dine-guest hook idle", "timeout": 10}]
}}
"#;

const CURSOR_HOOKS: &str = r#"{"version": 1, "hooks": {
  "beforeSubmitPrompt": [{"command": "/usr/local/bin/dine-guest hook working"}, {"command": "/usr/local/bin/dine-guest hook prompt cursor /prompt"}],
  "stop": [{"command": "/usr/local/bin/dine-guest hook idle"}]
}}
"#;

const AMP_SETTINGS: &str = r#"{"amp.updates.mode":"disabled","amp.mcpServers":{"playwright":{"command":"playwright-mcp","args":["--cdp-endpoint","http://127.0.0.1:9222"]}}}
"#;

const COPILOT_MCP: &str = r#"{"mcpServers":{"playwright":{"command":"playwright-mcp","args":["--cdp-endpoint","http://127.0.0.1:9222"],"tools":["*"]}}}
"#;

/// Copilot's `notification` hook fires both on completion and on
/// permission prompts, so it cannot tell idle from needs input: unused.
const COPILOT_HOOKS: &str = r#"{"version": 1, "hooks": {
  "userPromptSubmitted": [{"type": "command", "bash": "/usr/local/bin/dine-guest hook working"}, {"type": "command", "bash": "/usr/local/bin/dine-guest hook prompt copilot /prompt"}],
  "agentStop": [{"type": "command", "bash": "/usr/local/bin/dine-guest hook idle"}]
}}
"#;

const QWEN_SETTINGS: &str = r#"{
  "general": {"enableAutoUpdate": false},
  "privacy": {"usageStatisticsEnabled": false},
  "telemetry": {"enabled": false},
  "mcpServers": {"playwright": {"command": "playwright-mcp", "args": ["--cdp-endpoint", "http://127.0.0.1:9222"], "trust": true}},
  "hooks": {
    "UserPromptSubmit": [{"hooks": [{"type": "command", "command": "/usr/local/bin/dine-guest hook working"}, {"type": "command", "command": "/usr/local/bin/dine-guest hook prompt qwen /submitted_prompt"}]}],
    "Stop": [{"hooks": [{"type": "command", "command": "/usr/local/bin/dine-guest hook idle"}]}],
    "Notification": [{"matcher": "permission_prompt", "hooks": [{"type": "command", "command": "/usr/local/bin/dine-guest hook needs_input"}]}]
  }
}
"#;

const KIMI_CONFIG: &str = r#"[[hooks]]
event = "UserPromptSubmit"
command = "/usr/local/bin/dine-guest hook working"

[[hooks]]
event = "UserPromptSubmit"
command = "/usr/local/bin/dine-guest hook prompt kimi /prompt"

[[hooks]]
event = "Stop"
command = "/usr/local/bin/dine-guest hook idle"

[[hooks]]
event = "PermissionRequest"
command = "/usr/local/bin/dine-guest hook needs_input"
"#;

/// Flags verified against Claude Code 2.1.324 and Codex 0.169.0, and for
/// the others against the docs and packages at the pinned versions. The
/// agent runs inside a microVM, which is the permission boundary, so each
/// agent's own approvals and sandbox are turned off.
pub const PRESETS: &[Preset] = &[
    Preset {
        id: "claude",
        name: "Claude Code",
        vendor: "Anthropic",
        launch: &[
            "claude",
            "--permission-mode",
            "auto",
            "--session-id",
            "{session}",
        ],
        prompt: Prompt::DashDash,
        resume: Resume::Script(RESUME_CLAUDE),
        install: Install::Baked {
            package: Package {
                version: "2.1.324",
                bin: "claude",
                source: Source::Npm {
                    name: "@anthropic-ai/claude-code",
                    scripts: true,
                    optional: true,
                    deps_before: "2026-11-14T18:42:36Z",
                },
            },
            warning: None,
        },
        credential: Some("claude"),
        status: StatusMethod::Hooks,
        proof: Proof::Prompt {
            seen: hook_sees,
            queued: true,
            hook: Hook::Always,
        },
        input: Input::Box {
            read: claude_box,
            clear: &[b"\x1b", b"\x1b"],
        },
        paste: Paste::Whole,
        answer: Some(AnswerSource::Claude),
        files: &[
            File {
                place: Place::Etc,
                path: "/etc/claude-code/managed-settings.json",
                contents: Contents::Text(CLAUDE_MANAGED_SETTINGS),
                replace: true,
            },
            File {
                place: Place::Etc,
                path: SANDBOX_INSTRUCTIONS,
                contents: Contents::Text(include_str!("sandbox-instructions.md")),
                replace: true,
            },
            File {
                place: Place::Home,
                path: ".claude.json",
                contents: Contents::Text(CLAUDE_HOME_CONFIG),
                replace: false,
            },
        ],
        browser: true,
        not_ready: None,
    },
    Preset {
        id: "codex",
        name: "Codex",
        vendor: "OpenAI",
        launch: &[
            "sh",
            "-c",
            CODEX_SCRIPT,
            "codex",
            "--dangerously-bypass-approvals-and-sandbox",
            "-c",
            CODEX_NOTIFY,
        ],
        prompt: Prompt::DashDash,
        resume: Resume::Argv(&[
            "sh",
            "-c",
            CODEX_SCRIPT,
            "codex",
            "resume",
            "--last",
            "--dangerously-bypass-approvals-and-sandbox",
            "-c",
            CODEX_NOTIFY,
        ]),
        install: Install::Baked {
            package: Package {
                version: "0.169.0",
                bin: "codex",
                source: Source::Npm {
                    name: "@openai/codex",
                    scripts: true,
                    optional: true,
                    deps_before: "2026-11-14T08:43:21Z",
                },
            },
            warning: None,
        },
        credential: Some("openai"),
        status: StatusMethod::Activity,
        proof: Proof::Prompt {
            seen: hook_sees,
            queued: true,
            hook: Hook::Always,
        },
        input: Input::Status,
        paste: Paste::Whole,
        answer: Some(AnswerSource::Codex),
        files: &[
            File {
                place: Place::Home,
                path: ".codex/config.toml",
                contents: Contents::Text(CODEX_CONFIG),
                replace: false,
            },
            File {
                place: Place::Etc,
                path: "/etc/codex/config.toml",
                contents: Contents::ForSandbox(codex_managed),
                replace: true,
            },
        ],
        browser: true,
        not_ready: None,
    },
    // Pi asks no approvals. It reports status through dine's extension.
    Preset {
        id: "pi",
        name: "Pi",
        vendor: "Earendil",
        launch: PI_LAUNCH,
        prompt: Prompt::Last,
        resume: Resume::Argv(&["sh", "-c", PI_SCRIPT, "pi", "--continue"]),
        // In the base, so a sandbox that may reach only a few hosts (a
        // custom agent's) runs it without reaching npm.
        install: Install::Baked {
            package: Package {
                version: "1.5.2",
                bin: "pi",
                source: Source::Npm {
                    name: "@earendil-works/pi-coding-agent",
                    scripts: false,
                    optional: true,
                    deps_before: "2026-11-11T12:24:55Z",
                },
            },
            warning: None,
        },
        credential: Some("anthropic"),
        status: StatusMethod::Hooks,
        proof: Proof::Prompt {
            seen: hook_sees,
            queued: true,
            hook: Hook::Always,
        },
        input: Input::Status,
        paste: Paste::Whole,
        answer: Some(AnswerSource::Pi),
        files: PI_FILES,
        browser: true,
        not_ready: None,
    },
    Preset {
        id: "gemini",
        name: "Gemini CLI",
        vendor: "Google",
        launch: &["gemini", "--approval-mode=yolo", "--skip-trust"],
        prompt: Prompt::Flag("--prompt-interactive"),
        resume: Resume::Argv(&[
            "gemini",
            "--approval-mode=yolo",
            "--skip-trust",
            "--resume",
            "latest",
        ]),
        install: Install::OnDemand {
            package: Package {
                version: "0.68.0",
                bin: "gemini",
                source: Source::Npm {
                    name: "@google/gemini-cli",
                    scripts: false,
                    optional: true,
                    deps_before: "2026-11-11T21:22:49Z",
                },
            },
            warning: None,
        },
        credential: Some("gemini"),
        status: StatusMethod::Hooks,
        proof: Proof::Prompt {
            seen: hook_sees,
            queued: false,
            hook: Hook::OnceSeen,
        },
        input: Input::Status,
        paste: Paste::Whole,
        answer: None,
        files: &[File {
            place: Place::Home,
            path: ".gemini/settings.json",
            contents: Contents::Text(GEMINI_SETTINGS),
            replace: false,
        }],
        browser: true,
        not_ready: None,
    },
    Preset {
        id: "opencode",
        name: "opencode",
        vendor: "Anomaly",
        launch: &["opencode", "--auto"],
        prompt: Prompt::Flag("--prompt"),
        resume: Resume::Argv(&["opencode", "--auto", "--continue"]),
        install: Install::OnDemand {
            package: Package {
                version: "1.19.5",
                bin: "opencode",
                source: Source::Tarball {
                    x86_64: Asset {
                        url: "https://github.com/anomalyco/opencode/releases/download/v1.19.5/opencode-linux-x64.tar.gz",
                        digest: Digest::Sha256(
                            "588310a336fa3b9df36b3f0225b26f679d453efaad0cf3d66c3651ef3ec1647a",
                        ),
                        path: "opencode",
                    },
                    aarch64: Some(Asset {
                        url: "https://github.com/anomalyco/opencode/releases/download/v1.19.5/opencode-linux-arm64.tar.gz",
                        digest: Digest::Sha256(
                            "fae5be262d693b7c5e562856cc473e59e741772936db0c0600ac0d5ed5bd088b",
                        ),
                        path: "opencode",
                    }),
                },
            },
            warning: None,
        },
        credential: Some("anthropic"),
        status: StatusMethod::Activity,
        proof: Proof::Prompt {
            seen: hook_sees,
            queued: true,
            hook: Hook::Always,
        },
        input: Input::Status,
        paste: Paste::Whole,
        answer: None,
        files: &[
            File {
                place: Place::Home,
                path: ".config/opencode/opencode.json",
                contents: Contents::Text(OPENCODE_CONFIG),
                replace: false,
            },
            File {
                place: Place::Home,
                path: ".config/opencode/plugin/dine.js",
                contents: Contents::Text(OPENCODE_PLUGIN),
                replace: true,
            },
            File {
                place: Place::Home,
                path: ".config/opencode/package.json",
                contents: Contents::Text(OPENCODE_PACKAGE),
                replace: false,
            },
            File {
                place: Place::Home,
                path: ".config/opencode/package-lock.json",
                contents: Contents::Text(OPENCODE_LOCK),
                replace: false,
            },
            File {
                place: Place::Home,
                path: ".config/opencode/node_modules/.dine",
                contents: Contents::Text(""),
                replace: false,
            },
        ],
        browser: true,
        not_ready: None,
    },
    Preset {
        id: "aider",
        name: "aider",
        vendor: "Aider AI",
        launch: &[
            "aider",
            "--yes-always",
            "--no-check-update",
            "--analytics-disable",
            "--no-show-release-notes",
        ],
        prompt: Prompt::Unsupported,
        resume: Resume::Argv(&[
            "aider",
            "--yes-always",
            "--no-check-update",
            "--analytics-disable",
            "--no-show-release-notes",
            "--restore-chat-history",
        ]),
        install: Install::OnDemand {
            package: Package {
                version: "0.86.2",
                bin: "aider",
                source: Source::Uv {
                    name: "aider-chat",
                    python: "3.12",
                    deps_before: "2026-02-13T00:42:52Z",
                },
            },
            warning: Some(
                "aider-chat 0.86.2 has two advisories with no fix, 17 of the dependency versions it pins have advisories, it has a single owner and no release in 9 months.",
            ),
        },
        credential: Some("anthropic"),
        status: StatusMethod::Activity,
        proof: Proof::Prompt {
            seen: sees_all,
            queued: true,
            hook: Hook::Log("aider-chat"),
        },
        input: Input::Status,
        paste: Paste::Whole,
        answer: None,
        files: &[],
        browser: false,
        not_ready: None,
    },
    Preset {
        id: "antigravity",
        name: "Google Antigravity",
        vendor: "Google",
        launch: &[
            "env",
            "AGY_CLI_DISABLE_AUTO_UPDATE=true",
            "agy",
            "--dangerously-skip-permissions",
        ],
        prompt: Prompt::Flag("--prompt-interactive"),
        resume: Resume::Argv(&[
            "env",
            "AGY_CLI_DISABLE_AUTO_UPDATE=true",
            "agy",
            "--dangerously-skip-permissions",
            "--continue",
        ]),
        // Google's own build, as Google's updater lists it: pick and check
        // a new one with scripts/agy-pin.py. x86_64 only: dine takes agy's
        // OAuth client from this build (antigravity.rs), and the arm64
        // build's would need its own check.
        install: Install::Baked {
            package: Package {
                version: "1.5.21",
                bin: "agy",
                source: Source::Tarball {
                    x86_64: Asset {
                        url: "https://storage.googleapis.com/antigravity-public/antigravity-cli/1.5.21-6662629461196800/linux-x64/cli_linux_x64.tar.gz",
                        digest: Digest::Sha512(
                            "bc704c0539f15dcf6f9b0661a68a2a5c18d63ef5e87061b677200e0c2f44cb93ab8920fd3db609cd54b061559620734955112fdc64900ddaa7c48ad621dc06ae",
                        ),
                        path: "antigravity",
                    },
                    aarch64: None,
                },
            },
            warning: Some(AGY_WARNING),
        },
        credential: Some("gemini"),
        status: StatusMethod::Hooks,
        proof: Proof::Prompt {
            seen: hook_sees,
            queued: false,
            hook: Hook::OnceSeen,
        },
        input: Input::Status,
        paste: Paste::Whole,
        answer: None,
        files: &[
            File {
                place: Place::Home,
                path: ".gemini/antigravity-cli/settings.json",
                contents: Contents::ForSandbox(antigravity_settings),
                replace: true,
            },
            File {
                place: Place::Home,
                path: ".gemini/antigravity-cli/cache/onboarding.json",
                contents: Contents::Text(ANTIGRAVITY_ONBOARDING),
                replace: false,
            },
            File {
                place: Place::Home,
                path: ".gemini/config/hooks.json",
                contents: Contents::Text(ANTIGRAVITY_HOOKS),
                replace: false,
            },
            File {
                place: Place::Home,
                path: ".gemini/config/mcp_config.json",
                contents: Contents::Text(MCP_SERVERS),
                replace: false,
            },
        ],
        browser: true,
        not_ready: None,
    },
    Preset {
        id: "cursor",
        name: "Cursor CLI",
        vendor: "Cursor",
        launch: &[
            "cursor-agent",
            "--force",
            "--trust",
            "--sandbox",
            "disabled",
            "--approve-mcps",
        ],
        prompt: Prompt::Last,
        resume: Resume::Argv(&[
            "cursor-agent",
            "--force",
            "--trust",
            "--sandbox",
            "disabled",
            "--approve-mcps",
            "--continue",
        ]),
        install: Install::OnDemand {
            package: Package {
                version: "2026.11.22-e9042b2",
                bin: "cursor-agent",
                source: Source::Tarball {
                    x86_64: Asset {
                        url: "https://downloads.cursor.com/lab/2026.11.22-e9042b2/linux/x64/agent-cli-package.tar.gz",
                        digest: Digest::Sha256(
                            "7663b1c5d1b56e095ef8e23bef38d66df6cfd665c4873470214e0e411f0f97b3",
                        ),
                        path: "dist-package/cursor-agent",
                    },
                    aarch64: Some(Asset {
                        url: "https://downloads.cursor.com/lab/2026.11.22-e9042b2/linux/arm64/agent-cli-package.tar.gz",
                        digest: Digest::Sha256(
                            "7b7dd0020fb9a2a9e1e7e3f39e2f9f512d1dd9577174ecda8aa82ac31dbc9565",
                        ),
                        path: "dist-package/cursor-agent",
                    }),
                },
            },
            warning: Some(
                "No build at least 7 days old could be found, so this pins one published on 2026-11-22; it has no advisory, maintainer, publish history or source to check, its bundled dependencies are not audited, and its session token lives inside the sandbox.",
            ),
        },
        credential: Some("cursor"),
        status: StatusMethod::Hooks,
        proof: Proof::Prompt {
            seen: hook_sees,
            queued: true,
            hook: Hook::OnceSeen,
        },
        // A turn that failed puts its prompt back in the box, where a
        // paste would join it: typed only into an empty box.
        input: Input::Box {
            read: cursor_box,
            clear: &[],
        },
        paste: Paste::Whole,
        answer: None,
        files: &[
            File {
                place: Place::Home,
                path: ".cursor/mcp.json",
                contents: Contents::Text(MCP_SERVERS),
                replace: false,
            },
            File {
                place: Place::Home,
                path: ".cursor/hooks.json",
                contents: Contents::Text(CURSOR_HOOKS),
                replace: false,
            },
        ],
        browser: true,
        not_ready: None,
    },
    // Amp asks no approvals. A first prompt only goes in through a pipe,
    // which would take its terminal away, so it starts without one.
    Preset {
        id: "amp",
        name: "Amp",
        vendor: "Amp",
        launch: &["amp"],
        prompt: Prompt::Unsupported,
        // `threads continue --last` exits at once when this folder has no
        // thread of Amp's yet: then a new one.
        resume: Resume::Argv(&["sh", "-c", "amp threads continue --last || exec amp"]),
        install: Install::OnDemand {
            package: Package {
                version: "0.0.1794772833-g217332",
                bin: "amp",
                source: Source::Npm {
                    name: "@ampcode/cli",
                    scripts: true,
                    optional: true,
                    deps_before: "2026-11-16T20:23:25Z",
                },
            },
            warning: Some(
                "Its source is not public, so the package cannot be checked against it; its install script links the prebuilt binary.",
            ),
        },
        credential: Some("amp"),
        status: StatusMethod::Activity,
        proof: Proof::Prompt {
            seen: hook_sees,
            queued: true,
            hook: Hook::Log("amp-history"),
        },
        input: Input::Status,
        paste: Paste::Whole,
        answer: None,
        files: &[
            File {
                place: Place::Home,
                path: ".config/amp/settings.json",
                contents: Contents::Text(AMP_SETTINGS),
                replace: false,
            },
            File {
                place: Place::Home,
                path: ".local/share/amp/session.json",
                contents: Contents::Text(AMP_SESSION),
                replace: false,
            },
        ],
        browser: true,
        not_ready: None,
    },
    Preset {
        id: "copilot",
        name: "GitHub Copilot CLI",
        vendor: "GitHub",
        // Its folder-trust question comes on every start, --yolo or not,
        // and takes the first message (its Enter answers it): allowed.
        launch: &[
            "env",
            "COPILOT_ALLOW_ALL=true",
            "copilot",
            "--yolo",
            "--no-auto-update",
            "--disable-client-telemetry",
        ],
        prompt: Prompt::Flag("-i"),
        resume: Resume::Argv(&[
            "env",
            "COPILOT_ALLOW_ALL=true",
            "copilot",
            "--yolo",
            "--no-auto-update",
            "--disable-client-telemetry",
            "--continue",
        ]),
        install: Install::OnDemand {
            package: Package {
                version: "1.0.112",
                bin: "copilot",
                source: Source::Npm {
                    name: "@github/copilot",
                    scripts: false,
                    optional: true,
                    deps_before: "2026-11-14T23:59:41Z",
                },
            },
            warning: Some(
                "Its npm maintainer list changed in the last 90 days, and its dependency detect-libc is a version range, so that part is not pinned.",
            ),
        },
        credential: Some("copilot"),
        status: StatusMethod::Hooks,
        proof: Proof::Prompt {
            seen: hook_sees,
            queued: false,
            hook: Hook::Always,
        },
        input: Input::Status,
        paste: Paste::Whole,
        answer: None,
        files: &[
            File {
                place: Place::Home,
                path: ".copilot/mcp-config.json",
                contents: Contents::Text(COPILOT_MCP),
                replace: false,
            },
            File {
                place: Place::Home,
                path: ".copilot/hooks/dine.json",
                contents: Contents::Text(COPILOT_HOOKS),
                replace: true,
            },
        ],
        browser: true,
        not_ready: None,
    },
    // Without its optional packages, so the vulnerable sharp is left out.
    Preset {
        id: "qwen",
        name: "Qwen Code",
        vendor: "Qwen",
        launch: &["qwen", "--yolo"],
        prompt: Prompt::Flag("--prompt-interactive"),
        resume: Resume::Argv(&["qwen", "--yolo", "--continue"]),
        install: Install::OnDemand {
            package: Package {
                version: "0.27.4",
                bin: "qwen",
                source: Source::Npm {
                    name: "@qwen-code/qwen-code",
                    scripts: false,
                    optional: false,
                    deps_before: "2026-11-16T07:28:22Z",
                },
            },
            warning: Some(
                "Its optional dependency sharp 0.35.4 has a high-severity advisory (GHSA-wq5f-xc86-pv6w), so it is installed without optional packages, and two npm maintainers were added in the last 90 days.",
            ),
        },
        credential: None,
        status: StatusMethod::Hooks,
        proof: Proof::Prompt {
            seen: hook_sees,
            queued: false,
            hook: Hook::OnceSeen,
        },
        input: Input::Status,
        paste: Paste::Chunks {
            lines: 9,
            chars: 900,
        },
        answer: None,
        files: &[File {
            place: Place::Home,
            path: ".qwen/settings.json",
            contents: Contents::Text(QWEN_SETTINGS),
            replace: false,
        }],
        browser: true,
        not_ready: None,
    },
    // Kimi takes no first prompt in its terminal. Its API key needs a
    // model name next to it, which no credential preset can carry.
    Preset {
        id: "kimi",
        name: "Kimi Code",
        vendor: "Moonshot AI",
        launch: &[
            "env",
            "KIMI_CODE_NO_AUTO_UPDATE=1",
            "KIMI_DISABLE_TELEMETRY=1",
            "KIMI_CODE_TRUST_WORKSPACE=1",
            "kimi",
            "--auto",
        ],
        prompt: Prompt::Unsupported,
        resume: Resume::Argv(&[
            "env",
            "KIMI_CODE_NO_AUTO_UPDATE=1",
            "KIMI_DISABLE_TELEMETRY=1",
            "KIMI_CODE_TRUST_WORKSPACE=1",
            "kimi",
            "--continue",
            "--auto",
        ]),
        install: Install::OnDemand {
            package: Package {
                version: "2.6.2",
                bin: "kimi",
                source: Source::Npm {
                    name: "@moonshot-ai/kimi-code",
                    scripts: false,
                    optional: true,
                    deps_before: "2026-11-14T17:28:03Z",
                },
            },
            warning: Some(
                "Its install script writes outside its package (it is skipped), two npm maintainers were removed in the last 90 days, and its dependencies are version ranges, so they are not pinned.",
            ),
        },
        credential: None,
        status: StatusMethod::Hooks,
        proof: Proof::Prompt {
            seen: hook_sees,
            queued: true,
            hook: Hook::OnceSeen,
        },
        input: Input::Status,
        paste: Paste::Whole,
        answer: None,
        files: &[
            File {
                place: Place::Home,
                path: ".kimi-code/config.toml",
                contents: Contents::Text(KIMI_CONFIG),
                replace: false,
            },
            File {
                place: Place::Home,
                path: ".kimi-code/mcp.json",
                contents: Contents::Text(MCP_SERVERS),
                replace: false,
            },
        ],
        browser: true,
        not_ready: None,
    },
];

/// A config file as a bare sandbox (`dine_proto::bare`) gets it: without
/// any MCP server. A file only for MCP servers is left out (`None`); in
/// one that also holds other settings, the MCP tables (TOML) or keys
/// (JSON) go and the rest stays.
/// dine's sandbox instructions are left out too: a bare agent starts with
/// only its program's own defaults.
pub fn bare_contents(path: &str, text: &str) -> Option<String> {
    if path == SANDBOX_INSTRUCTIONS {
        return None;
    }
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    if name.contains("mcp") {
        return None;
    }
    if !text.contains("mcp") {
        return Some(text.to_owned());
    }
    if name.ends_with(".toml") {
        let mut out = String::new();
        let mut skipping = false;
        for line in text.lines() {
            let t = line.trim_start();
            if t.starts_with('[') {
                skipping = t.trim_start_matches('[').starts_with("mcp_servers");
            }
            if !skipping {
                out.push_str(line);
                out.push('\n');
            }
        }
        return Some(out);
    }
    match serde_json::from_str::<serde_json::Value>(text) {
        Ok(serde_json::Value::Object(mut o)) => {
            let before = o.len();
            o.retain(|k, v| !(k.to_ascii_lowercase().contains("mcp") && v.is_object()));
            match o.len() == before {
                true => Some(text.to_owned()),
                false => serde_json::to_string(&o).ok(),
            }
        }
        // Not a JSON object: nothing known to strip, so nothing is written.
        _ => None,
    }
}

pub fn find(id: &str) -> Option<&'static Preset> {
    PRESETS.iter().find(|p| p.id == id)
}

pub fn credential(name: &str) -> Option<&'static CredentialPreset> {
    CREDENTIALS.iter().find(|c| c.name == name)
}

/// The variables agents sign in with (`CLAUDE_CODE_OAUTH_TOKEN` for Claude
/// Code), one per preset that has a sign-in.
pub fn sign_in_envs() -> impl Iterator<Item = &'static str> {
    PRESETS
        .iter()
        .flat_map(sign_ins)
        .filter_map(credential)
        .map(|c| c.env)
}

/// Other credentials a preset signs in with, besides its own, preferred
/// first: Google Antigravity with its Google connection before a Gemini
/// key; Pi with a Claude subscription after an Anthropic key.
const OTHER_SIGN_INS: &[(&str, &str, bool)] = &[
    ("antigravity", "antigravity", true),
    // Codex on a ChatGPT plan before an OpenAI API key.
    ("codex", "chatgpt", true),
    ("pi", "claude", false),
];

/// The credential kinds preset `p` signs in with, preferred first.
pub fn sign_ins(p: &Preset) -> Vec<&'static str> {
    let mut out: Vec<&'static str> = OTHER_SIGN_INS
        .iter()
        .filter(|(id, _, first)| *id == p.id && *first)
        .map(|(_, c, _)| *c)
        .collect();
    out.extend(p.credential);
    out.extend(
        OTHER_SIGN_INS
            .iter()
            .filter(|(id, _, first)| *id == p.id && !*first)
            .map(|(_, c, _)| *c),
    );
    out
}

/// The presets in the base image of a machine with `arch`.
pub fn baked(arch: Arch) -> impl Iterator<Item = &'static Preset> {
    PRESETS.iter().filter(move |p| {
        matches!(p.install, Install::Baked { .. }) && p.install.package().runs_on(arch)
    })
}

/// Where on-demand presets go inside a sandbox, with a marker per version.
pub const PRESET_DIR: &str = "/opt/dine-presets";

/// The file that says this version is installed.
pub fn marker(p: &Preset) -> String {
    format!(
        "{PRESET_DIR}/{}-{}.installed",
        p.id,
        p.install.package().version
    )
}

/// The shell script, run as root inside the sandbox and never on the host,
/// that installs exactly this version and then writes its marker. `None`
/// when it has no build for a sandbox on `arch`.
pub fn install_script(p: &Preset, arch: Arch) -> Option<String> {
    let pkg = p.install.package();
    let step = match &pkg.source {
        Source::Npm {
            name,
            scripts,
            optional,
            deps_before,
        } => {
            let mut cmd = format!("npm install -g --no-audit --no-fund --before={deps_before}");
            if !scripts {
                cmd += " --ignore-scripts";
            }
            if !optional {
                cmd += " --omit=optional";
            }
            format!("{cmd} {name}@{}", pkg.version)
        }
        Source::Tarball { .. } => tarball(
            &format!("{}-{}", p.id, pkg.version),
            pkg.source.asset(arch)?,
            pkg.bin,
        ),
        Source::Uv {
            name,
            python,
            deps_before,
        } => {
            let uv = UV.asset(arch).expect("uv has a build for every processor");
            format!(
                "command -v uv >/dev/null || {{ {}; }}\n\
                 UV_TOOL_DIR={PRESET_DIR}/uv-tools UV_TOOL_BIN_DIR=/usr/local/bin \
                 UV_PYTHON_INSTALL_DIR={PRESET_DIR}/python \
                 uv tool install --quiet --exclude-newer {deps_before} --python {python} {name}=={}",
                tarball("uv-0.13.8", uv, "uv"),
                pkg.version
            )
        }
    };
    Some(format!(
        "set -e\nmkdir -p {PRESET_DIR}\n{step}\ntouch {}",
        marker(p)
    ))
}

fn tarball(dir: &str, a: &Asset, bin: &str) -> String {
    let Asset { url, digest, path } = a;
    format!(
        "d={PRESET_DIR}/{dir}; rm -rf \"$d.part\"; mkdir -p \"$d.part\"\n\
         curl -fsSL --retry 3 -o \"$d.part/pkg.tgz\" '{url}'\n\
         {}\n\
         tar -xzf \"$d.part/pkg.tgz\" -C \"$d.part\"; rm \"$d.part/pkg.tgz\"\n\
         rm -rf \"$d\"; mv \"$d.part\" \"$d\"; chmod -R a+rX \"$d\"\n\
         ln -sf \"$d/{path}\" /usr/local/bin/{bin}",
        digest.check("\"$d.part/pkg.tgz\"")
    )
}

/// What the app's agent picker shows: every preset, then any command.
pub fn infos() -> Vec<PresetInfo> {
    let mut out: Vec<PresetInfo> = PRESETS
        .iter()
        .map(|p| PresetInfo {
            id: p.id.into(),
            name: p.name.into(),
            vendor: p.vendor.into(),
            install: match p.install {
                Install::Baked { .. } => PresetInstall::Baked,
                Install::OnDemand { .. } => PresetInstall::OnDemand,
            },
            warning: p.install.warning().map(Into::into),
            credential: p.credential.map(Into::into),
            sign_ins: sign_ins(p).into_iter().map(Into::into).collect(),
            status: p.status,
            browser: p.browser,
            resume: p.resume != Resume::None,
            prompt: p.prompt != Prompt::Unsupported,
            ready: p.ready(),
            not_ready: p.not_ready_on(Arch::here()).map(Into::into),
        })
        .collect();
    out.push(PresetInfo {
        id: "command".into(),
        name: "Any command".into(),
        vendor: String::new(),
        install: PresetInstall::Baked,
        warning: None,
        credential: None,
        sign_ins: vec![],
        status: StatusMethod::Activity,
        browser: false,
        resume: false,
        prompt: true,
        ready: true,
        not_ready: None,
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The ends of Claude Code 2.1.324's screens, as its session's screen
    /// gave them (`dine-guest session screen`), in a sandbox.
    const RULE: &str =
        "────────────────────────────────────────────────────────────────────────────────";

    fn screen(lines: &[&str]) -> String {
        lines.join("\n")
    }

    #[test]
    fn claude_codes_prompt_hook_never_sees_its_own_commands() {
        assert!(hook_sees("fix the build\nthen push"));
        assert!(hook_sees("#remember this"));
        for command in ["/compact", "  /cost", "!echo hi"] {
            assert!(!hook_sees(command), "{command}");
        }
    }

    #[test]
    fn claude_codes_input_box_is_read_from_its_screen() {
        let idle = screen(&[
            "● Done.",
            "                                                              ● high · /effort",
            RULE,
            "❯",
            RULE,
            "  ⏵⏵ auto mode on (shift+tab to cycle) · ← for agents",
        ]);
        assert_eq!(claude_box(&idle), Some(InputBox::Empty));
        let typed = idle.replace("❯\n", "❯\u{a0}one line text\n");
        assert_eq!(
            claude_box(&typed),
            Some(InputBox::Holds("one line text".into()))
        );
        let pasted = idle.replace("❯\n", "❯\u{a0}[Pasted text #1 +44 lines]\n");
        assert_eq!(
            claude_box(&pasted),
            Some(InputBox::Holds("[Pasted text #1 +44 lines]".into()))
        );
        // Mid-turn with a prompt queued, an empty box shows a hint.
        let queued = idle.replace("❯\n", "❯\u{a0}Press up to edit queued messages\n");
        assert_eq!(claude_box(&queued), Some(InputBox::Empty));
        let lines = screen(&[
            RULE,
            "❯\u{a0}multi",
            "  line",
            "  text",
            RULE,
            "  ⏵⏵ auto mode on (shift+tab to cycle)",
        ]);
        assert_eq!(
            claude_box(&lines),
            Some(InputBox::Holds("multi\nline\ntext".into()))
        );
        // Starting: nothing drawn yet; a dialog in place of the box.
        assert_eq!(claude_box(""), None);
        let dialog = screen(&[
            "● Done.",
            RULE,
            " Resume this conversation?",
            " This conversation has been inactive for 1 day and is 180k tokens long.",
            " ❯ 1. Resume",
            "   2. Start a new conversation",
        ]);
        assert_eq!(claude_box(&dialog), None);
        let permission = screen(&[
            RULE,
            " Bash command",
            "   sleep 600",
            " Do you want to proceed?",
            "❯ 1. Yes",
            "  2. No",
            RULE,
        ]);
        assert_eq!(claude_box(&permission), None);
    }
}

#[cfg(test)]
mod proof_tests {
    use super::*;

    fn preset(id: &str) -> &'static Preset {
        find(id).unwrap()
    }

    /// Each agent dine ships has a proof of a submitted prompt, checked
    /// live on its pinned version; one whose hook lives in a file dine
    /// writes only when missing uses it only once that hook has reported,
    /// so a sandbox made before it never waits for a proof that cannot come.
    #[test]
    fn a_message_needs_its_proof_only_where_the_agents_hook_can_give_it() {
        for id in [
            "claude", "codex", "opencode", "pi", "aider", "copilot", "amp",
        ] {
            assert!(preset(id).proves("fix the build", false), "{id}");
        }
        for id in ["gemini", "qwen", "kimi", "antigravity", "cursor"] {
            assert!(
                !preset(id).proves("fix the build", false),
                "{id}: no hook seen yet"
            );
            assert!(preset(id).proves("fix the build", true), "{id}");
        }
        // A command to the program itself reaches no hook (aider records it).
        let hooked = [
            "claude",
            "codex",
            "opencode",
            "pi",
            "gemini",
            "qwen",
            "kimi",
            "antigravity",
            "cursor",
            "copilot",
            "amp",
        ];
        for id in hooked {
            assert!(!preset(id).proves("/compact", true), "{id}");
            assert!(!preset(id).proves("!ls", true), "{id}");
        }
        assert!(preset("aider").proves("/help", false));
    }

    /// Gemini CLI, Antigravity and Copilot join prompts typed while they
    /// work into one, and Qwen Code takes them into the running turn
    /// without its hook: none is typed into while it works.
    #[test]
    fn agents_that_lose_the_proof_of_a_queued_prompt_are_typed_into_only_idle() {
        for id in ["gemini", "antigravity", "qwen", "copilot"] {
            assert!(!preset(id).types_mid_turn(), "{id}");
        }
        for id in [
            "claude", "codex", "opencode", "pi", "kimi", "aider", "cursor", "amp",
        ] {
            assert!(preset(id).types_mid_turn(), "{id}");
        }
    }

    /// Qwen Code folds one paste of more than 10 lines or 1000 characters
    /// into "[Pasted Content N chars]", which its hook then names; the same
    /// text in pastes of at most 9 lines and 900 characters is kept.
    #[test]
    fn a_long_message_goes_to_qwen_in_pastes_it_does_not_fold() {
        let text: String = (0..45)
            .map(|i| format!("line {i} of the message\n"))
            .collect();
        let parts = preset("qwen").paste.split(&text);
        assert!(parts.len() > 1);
        assert_eq!(parts.concat(), text);
        for p in &parts {
            assert!(p.lines().count() <= 9 && p.chars().count() <= 900, "{p:?}");
        }
        let wide = "x".repeat(2000);
        assert!(
            preset("qwen")
                .paste
                .split(&wide)
                .iter()
                .all(|p| p.chars().count() <= 900)
        );
        assert_eq!(preset("claude").paste.split(&text), vec![text.clone()]);
    }
}

#[cfg(test)]
mod codex_tests {
    use super::*;

    /// Each of the sandbox's folders is trusted by its own table, its path
    /// quoted as TOML wants, so Codex asks nothing on a start.
    #[test]
    fn codex_trusts_each_folder_of_the_sandbox() {
        let s = Sandbox {
            envs: vec![],
            workspaces: vec!["/workspace".into(), "/workspace/my \"odd\" repo".into()],
        };
        let c = codex_managed(&s);
        assert!(
            c.starts_with("check_for_update_on_startup = false\n"),
            "{c}"
        );
        assert!(
            c.contains("[projects.\"/workspace\"]\ntrust_level = \"trusted\""),
            "{c}"
        );
        assert!(
            c.contains(r#"[projects."/workspace/my \"odd\" repo"]"#),
            "{c}"
        );
        assert!(c.contains("hook prompt codex /prompt"), "{c}");
    }
}

#[cfg(test)]
mod cursor_tests {
    use super::*;

    /// Cursor CLI's screens as its session gave them (2026.11.22-e9042b2).
    #[test]
    fn cursors_input_box_is_read_from_its_screen() {
        let tail = "\n\n\n  GPT-5                                                         Run Everything\n  /workspace/widget · master";
        let ready = format!("  Cursor Agent\n\n\n  → Plan, search, build anything{tail}");
        assert_eq!(cursor_box(&ready), Some(InputBox::Empty));
        let follow = format!("  ⬢ Working\n\n  → Add a follow-up{tail}");
        assert_eq!(cursor_box(&follow), Some(InputBox::Empty));
        // A failed turn puts its prompt back: a paste would join it.
        let back = format!("\n\n  → please say hi in one line{tail}\n\n  Error: Server error");
        assert_eq!(
            cursor_box(&back),
            Some(InputBox::Holds("please say hi in one line".into()))
        );
        let pasted = format!("  → [Pasted text #1 +45 lines]{tail}");
        assert!(matches!(cursor_box(&pasted), Some(InputBox::Holds(_))));
        assert_eq!(cursor_box("  Loading..."), None);
    }
}
