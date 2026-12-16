//! The base snapshot every workspace starts from. Building it once makes a
//! new sandbox a sub-second restore instead of an image boot plus installs.

use crate::presets::{self, Place};
use crate::sandbox::{Arch, As, Backend};

/// Bump the member name whenever the recipe changes.
pub const BASE: &str = "dine-base:v11";
/// uid and gid of `dine`, the user agents run as in a sandbox.
pub const AGENT_ID: u32 = 1001;
/// What starts the recipe's lines on how long each part took, which dined
/// logs.
const TOOK: &str = "dine-base: ";
const BUILDER: &str = "dine-base-builder";

/// Playwright MCP, which every preset with `browser` uses to drive the
/// sandbox's Chrome. Pinned and vetted with scripts/vet-dep.py, like the
/// baked agents in the preset table.
const MCP_PACKAGE: &str = "@playwright/mcp@0.0.85";
/// Its dependencies as the registry stood then (`presets::Source::Npm`'s
/// `deps_before`).
const MCP_DEPS_BEFORE: &str = "2026-11-10T18:31:27Z";

/// Command-line tools agents expect, from each project's own release
/// assets, checked against their SHA-256. Vetted like the npm packages.
struct Tool {
    url: &'static str,
    sha256: &'static str,
    /// The binary inside the archive; `None` when the download is the binary.
    path: Option<&'static str>,
    bin: &'static str,
    /// More binaries from the same archive: (path inside it, name).
    more: &'static [(&'static str, &'static str)],
}

/// Everything the recipe downloads for one processor: the same versions,
/// each with its own pinned digest.
struct Pins {
    image: &'static str,
    tools: &'static [Tool],
    rustup_init: (&'static str, &'static str),
    go: (&'static str, &'static str),
    aws_cli: (&'static str, &'static str),
    gcloud: (&'static str, &'static str),
    azure_cli: (&'static str, &'static str),
}

fn pins(arch: Arch) -> &'static Pins {
    match arch {
        Arch::X86_64 => &X86_64,
        Arch::Aarch64 => &AARCH64,
    }
}

const X86_64: Pins = Pins {
    image: "node:22-bookworm@sha256:69c6e263db01e9946c7743bbbe9f7b1ba0df384d27ec09e08e5832d6acd3daf3",
    tools: TOOLS_X86_64,
    rustup_init: RUSTUP_INIT_X86_64,
    go: GO_X86_64,
    aws_cli: AWS_CLI_X86_64,
    gcloud: GCLOUD_X86_64,
    azure_cli: AZURE_CLI_X86_64,
};

/// The arm64 builds of the same releases, each digest checked against the
/// one its publisher gives, as for x86_64. The image is the arm64 manifest
/// of the same node:22-bookworm index.
const AARCH64: Pins = Pins {
    image: "node:22-bookworm@sha256:f796bda8a91392fe7b5c974ff42abaa5cc801eb6987dca967f1db8be493e0ee3",
    tools: TOOLS_AARCH64,
    rustup_init: (
        "https://static.rust-lang.org/rustup/archive/1.29.3/aarch64-unknown-linux-gnu/rustup-init",
        "9f608c142e0e38a78957d0661ba1dfaf0b6fb37184cfaa4b9a0aa57af6184282",
    ),
    go: (
        "https://go.dev/dl/go1.27.4.linux-arm64.tar.gz",
        "3392582988a273a87ab5043ee1b2c9c17a2c3c00580bf9326c47a2e0aaaeac92",
    ),
    aws_cli: (
        "https://awscli.amazonaws.com/awscli-exe-linux-aarch64-2.40.4.zip",
        "88961950fb3ef0b7190b40a1bccad0308b69186dbc575cb7c999b8c18959c635",
    ),
    gcloud: (
        "https://packages.cloud.google.com/apt/pool/cloud-sdk/google-cloud-cli_594.0.0-0_arm64_170d514d9c2432eb6b9e7e9f8017b54f.deb",
        "284d21ae5b5f6a3724d265409191a0e132640fd348249d162deb3ca978e075d4",
    ),
    azure_cli: (
        "https://packages.microsoft.com/repos/azure-cli/pool/main/a/azure-cli/azure-cli_2.93.0-1~bookworm_arm64.deb",
        "22dbcbb269479ebcac0a04ae6484a64e5eab7b7288ce69b277b46b90827a850f",
    ),
};

const TOOLS_AARCH64: &[Tool] = &[
    Tool {
        url: "https://github.com/cli/cli/releases/download/v2.104.0/gh_2.104.0_linux_arm64.tar.gz",
        sha256: "cb34cefc6f4e77b90731374a2b737516bb8f3033c6ca46aa949e5344f68069e3",
        path: Some("gh_2.104.0_linux_arm64/bin/gh"),
        bin: "gh",
        more: &[],
    },
    Tool {
        url: "https://github.com/BurntSushi/ripgrep/releases/download/15.2.0/ripgrep-15.2.0-aarch64-unknown-linux-musl.tar.gz",
        sha256: "800b1e7206afe799dfb5a6901f23147cfaabe0e52210538100f61e86e1740915",
        path: Some("ripgrep-15.2.0-aarch64-unknown-linux-musl/rg"),
        bin: "rg",
        more: &[],
    },
    Tool {
        url: "https://github.com/jqlang/jq/releases/download/jq-1.8.2/jq-linux-arm64",
        sha256: "8b85c817833814ddca00a144c33705546355afccf0cf39b188f3cdb48b852309",
        path: None,
        bin: "jq",
        more: &[],
    },
    Tool {
        url: "https://github.com/googleworkspace/cli/releases/download/v0.22.5/google-workspace-cli-aarch64-unknown-linux-musl.tar.gz",
        sha256: "e700fe63524932b10ec2130b47ece90aa850e66005fe52ccfc4cf8767bf9919a",
        path: Some("gws"),
        bin: "gws",
        more: &[],
    },
    Tool {
        url: "https://github.com/jdx/mise/releases/download/v2026.11.8/mise-v2026.11.8-linux-arm64.tar.gz",
        sha256: "b36da3c4892380325d44dee3678ba618de191254d8a4aed8011ee66b28a6cbd7",
        path: Some("mise/bin/mise"),
        bin: "mise",
        more: &[],
    },
    Tool {
        url: "https://dl.k8s.io/release/v1.37.2/bin/linux/arm64/kubectl",
        sha256: "fcc16f63186659d9722014b7e02d5fdd2d4e669cb8c0ab66365d7d3b8ba03509",
        path: None,
        bin: "kubectl",
        more: &[],
    },
    Tool {
        url: "https://get.helm.sh/helm-v4.3.2-linux-arm64.tar.gz",
        sha256: "df31cb61680ef728f82c770e5280dd565617bee6b039d37e85c677288be4bbb0",
        path: Some("linux-arm64/helm"),
        bin: "helm",
        more: &[],
    },
    Tool {
        url: "https://github.com/astral-sh/uv/releases/download/0.13.9/uv-aarch64-unknown-linux-gnu.tar.gz",
        sha256: "0797542018e541a9288855df555c8077eed06f7a47d206362030480e8ecc9f3d",
        path: Some("uv-aarch64-unknown-linux-gnu/uv"),
        bin: "uv",
        more: &[("uv-aarch64-unknown-linux-gnu/uvx", "uvx")],
    },
];

const TOOLS_X86_64: &[Tool] = &[
    Tool {
        url: "https://github.com/cli/cli/releases/download/v2.104.0/gh_2.104.0_linux_amd64.tar.gz",
        sha256: "98cb101ad87dbbd3f6b2f2bfcbd43197ccd07643140121d8a9cfaa91eadbc24e",
        path: Some("gh_2.104.0_linux_amd64/bin/gh"),
        bin: "gh",
        more: &[],
    },
    Tool {
        url: "https://github.com/BurntSushi/ripgrep/releases/download/15.2.0/ripgrep-15.2.0-x86_64-unknown-linux-musl.tar.gz",
        sha256: "33e15bcf1624b25cdd2a55813a47a2f95dbe126268203e76aa6a585d1e7b149c",
        path: Some("ripgrep-15.2.0-x86_64-unknown-linux-musl/rg"),
        bin: "rg",
        more: &[],
    },
    Tool {
        url: "https://github.com/jqlang/jq/releases/download/jq-1.8.2/jq-linux-amd64",
        sha256: "b1c22172dd303f3be49e935aa56aa48a8b7a46e0bc838b4997d3bb451495870f",
        path: None,
        bin: "jq",
        more: &[],
    },
    // The Google Workspace CLI, which custom agents read Gmail with. It takes
    // a ready access token from GOOGLE_WORKSPACE_CLI_TOKEN, where a sandbox
    // holds only a placeholder (`dine cred import-gws`).
    Tool {
        url: "https://github.com/googleworkspace/cli/releases/download/v0.22.5/google-workspace-cli-x86_64-unknown-linux-musl.tar.gz",
        sha256: "4db473dde4b1ab872e4ff35d769b0d4af1f1a6441a605e79d5cf8ada9c87e920",
        path: Some("gws"),
        bin: "gws",
        more: &[],
    },
    Tool {
        url: "https://github.com/jdx/mise/releases/download/v2026.11.8/mise-v2026.11.8-linux-x64.tar.gz",
        sha256: "d2d5a46f507bba772686e2c8f2316b3a4439dac49a37a30db5c0e7bb077c5431",
        path: Some("mise/bin/mise"),
        bin: "mise",
        more: &[],
    },
    // Kubernetes clients: kubectl 1.37.2 (2026-10-28, dl.k8s.io's .sha256)
    // and helm 4.3.2 (2026-11-13, get.helm.sh's .sha256sum). A sandbox
    // granted a cluster gets a kubeconfig that reaches it through dined,
    // holding no credential.
    Tool {
        url: "https://dl.k8s.io/release/v1.37.2/bin/linux/amd64/kubectl",
        sha256: "c04487523e7aa7d1493f7808174c899db93d7a9cf57531420cd76b9bd415f8f4",
        path: None,
        bin: "kubectl",
        more: &[],
    },
    Tool {
        url: "https://get.helm.sh/helm-v4.3.2-linux-amd64.tar.gz",
        sha256: "d1c0278d46beab79582d7e50f5b3dc206944ba8e577cde618513fd07daa53983",
        path: Some("linux-amd64/helm"),
        bin: "helm",
        more: &[],
    },
    // uv and uvx 0.13.9 (2026-11-17, the release's .sha256).
    Tool {
        url: "https://github.com/astral-sh/uv/releases/download/0.13.9/uv-x86_64-unknown-linux-gnu.tar.gz",
        sha256: "a7fbaff2b9a271d85c1bdb540941090fd1ce011797b4abeb48e4dcd39c2471d5",
        path: Some("uv-x86_64-unknown-linux-gnu/uv"),
        bin: "uv",
        more: &[("uv-x86_64-unknown-linux-gnu/uvx", "uvx")],
    },
];

/// Rust: rustup-init (it must keep that file name: rustup picks what to do
/// from it), pinned and checked, installs one stable toolchain
/// (minimal profile plus rustfmt and clippy) where the agent user can write,
/// so a repository's rust-toolchain.toml installs its own on first use
/// (rustup checks every component against the release manifest).
const RUSTUP_INIT_X86_64: (&str, &str) = (
    "https://static.rust-lang.org/rustup/archive/1.29.3/x86_64-unknown-linux-gnu/rustup-init",
    "b1c8cb14e30889e7e2999e6b69e62d9e9b9ffc0f4df8180564d306d9680e6c55",
);
const RUST: &str = "1.100.0";
const RUST_HOME: &str = "/opt/rust";

/// Go: the go.dev release, checked against the SHA-256 go.dev publishes.
/// Go's own GOTOOLCHAIN=auto fetches a newer toolchain a go.mod requires,
/// checked against the Go checksum database.
const GO_X86_64: (&str, &str) = (
    "https://go.dev/dl/go1.27.4.linux-amd64.tar.gz",
    "7226736c2339719cda28fbf3a54d71aa63bcefe376e98cef00034268dab24840",
);

/// AWS CLI v2, the zip from awscli.amazonaws.com. AWS publishes no
/// checksum, only a PGP signature (`<url>.sig`), checked with gpgv against
/// AWS's key below; the zip's SHA-256 is also pinned, so the same bytes
/// install every time. Released 2026-11-16.
const AWS_CLI_X86_64: (&str, &str) = (
    "https://awscli.amazonaws.com/awscli-exe-linux-x86_64-2.40.4.zip",
    "81f573c2a0ace70cfb97aa4d014c17cbd605cb04cbad09adbc7aaf9c0979ae8e",
);
/// Google Cloud CLI 594.0.0 (gcloud, gsutil, bq; released 2026-11-17), the
/// .deb from Google's apt pool. Google publishes no checksum for its
/// versioned tarballs; this SHA-256 is the one the repository's signed
/// index lists (InRelease signed by 35BA A0B3 3E9E B396 F59C A838 C0BA
/// 5CE6 DC63 15A3, the key at packages.cloud.google.com/apt/doc/apt-key.gpg).
/// It runs on the image's python3, so its bundled Python is dropped.
const GCLOUD_X86_64: (&str, &str) = (
    "https://packages.cloud.google.com/apt/pool/cloud-sdk/google-cloud-cli_594.0.0-0_amd64_1a928c44ff6dc814c6cceed74e1bfa0e.deb",
    "e1ed2f6350556afdf9f1024cb0a4469a87e080bcff971c668f84d63f98196e1a",
);
const GCLOUD_HOME: &str = "/opt/google-cloud-sdk";

/// Azure CLI 2.93.0 (released 2026-11-15), the .deb from Microsoft's
/// bookworm repository, installed with apt so Debian supplies its
/// libraries. Its SHA-256 is the one the repository's signed index lists
/// (InRelease signed by BC52 8686 B50D 79E3 39D3 721C EB3E 94AD BE12 29CF,
/// the key learn.microsoft.com/linux/packages names for Debian 12). It has
/// no install scripts. Its compiled Python stays: without it every az call
/// is seconds slower.
const AZURE_CLI_X86_64: (&str, &str) = (
    "https://packages.microsoft.com/repos/azure-cli/pool/main/a/azure-cli/azure-cli_2.93.0-1~bookworm_amd64.deb",
    "2ec5ed9e36f998752ea02c9a85a0e0c1cb215a8effb8c5da75d4d8dd00b7c57b",
);

/// The AWS CLI Team's key, as the AWS CLI install guide prints it
/// (fingerprint FB5D B77F D5C1 18B8 0511 ADA8 A631 0ACC 4672 475C). It
/// expires 2027-07-01: take the renewed key from that guide.
const AWS_CLI_KEY: &str = "-----BEGIN PGP PUBLIC KEY BLOCK-----

mQINBF2Cr7UBEADJZHcgusOJl7ENSyumXh85z0TRV0xJorM2B/JL0kHOyigQluUG
ZMLhENaG0bYatdrKP+3H91lvK050pXwnO/R7fB/FSTouki4ciIx5OuLlnJZIxSzx
PqGl0mkxImLNbGWoi6Lto0LYxqHN2iQtzlwTVmq9733zd3XfcXrZ3+LblHAgEt5G
TfNxEKJ8soPLyWmwDH6HWCnjZ/aIQRBTIQ05uVeEoYxSh6wOai7ss/KveoSNBbYz
gbdzoqI2Y8cgH2nbfgp3DSasaLZEdCSsIsK1u05CinE7k2qZ7KgKAUIcT/cR/grk
C6VwsnDU0OUCideXcQ8WeHutqvgZH1JgKDbznoIzeQHJD238GEu+eKhRHcz8/jeG
94zkcgJOz3KbZGYMiTh277Fvj9zzvZsbMBCedV1BTg3TqgvdX4bdkhf5cH+7NtWO
lrFj6UwAsGukBTAOxC0l/dnSmZhJ7Z1KmEWilro/gOrjtOxqRQutlIqG22TaqoPG
fYVN+en3Zwbt97kcgZDwqbuykNt64oZWc4XKCa3mprEGC3IbJTBFqglXmZ7l9ywG
EEUJYOlb2XrSuPWml39beWdKM8kzr1OjnlOm6+lpTRCBfo0wa9F8YZRhHPAkwKkX
XDeOGpWRj4ohOx0d2GWkyV5xyN14p2tQOCdOODmz80yUTgRpPVQUtOEhXQARAQAB
tCFBV1MgQ0xJIFRlYW0gPGF3cy1jbGlAYW1hem9uLmNvbT6JAlQEEwEIAD4CGwMF
CwkIBwIGFQoJCAsCBBYCAwECHgECF4AWIQT7Xbd/1cEYuAURraimMQrMRnJHXAUC
akV0ygUJDqP4lQAKCRCmMQrMRnJHXFHjD/9eyZLYcKuQOlLvtqSDtUBiEZf6ZZjM
i3ygYH8rJNtuToUH+HvSpe819urJCquXhDrlK6N+aqW0hCLtNABJG/vsafIgvIYJ
hSGgpgtNnQyMV1jViRWqPjbouw8OkYKBThUfT1i2Y+wn58ifs6ODBCmTexWtXspA
Si+Gt49xDOW0APmbOPnI+a4HJW6tVEo6MWS0WjzpiBayR3d1A4pt4YrPfSdDgpLo
h2SLQqlRqvvVZJaWBjhkErNFpfsBA06sDcPEOb0G8LBUbR4WOcdvhe5LubJbZuxC
AG9kNPCVeQP1ixwjgjXKysaxeQ6rv0VzIQgRp6tLVLWhy6AKDNvLjFSsmXZ1Wl08
Y/RlOHXlzLuQMRE6sR1wOdRxc9TsrNWTGiBK65cvSWOy03JeBkQQ8pesqltiyxI9
U21kkgiXtTSKNGfKK8pO27D81YANhRqPK7iTp6kuFiY2WtOg90KTMNlIT+Ff85Y2
b1rHj6Z0SrCkJujhWk3IBPic/wJgz01LEc/OAdUPlby90RJZcIBhSlWhT7mXnXIO
c0HWlNQrns2s3CTyYwZSiSlYe9ApeLwhjDo8NhbFuCAy61l6O5UsR4AfZxx/rGKv
2wFb1/RN/P4gNe6vmxZAPjR0AQcwD3tc2McimOLr/22kmPz8IH3I0X7WoSFr0Biz
E91G7bb0hOb/cA==
=knv7
-----END PGP PUBLIC KEY BLOCK-----
";

/// mise installs a project's toolchain from the versions the repository
/// pins (mise.toml, .tool-versions, go.mod, .nvmrc, .python-version), each
/// download checked by mise. Agents' login shells find the installed tools
/// through its shims.
const MISE_CONFIG: &str = "[settings]
idiomatic_version_file_enable_tools = [\"go\", \"node\", \"python\"]
trusted_config_paths = [\"/workspace\"]
pin = true
paranoid = [\"plugins\"]
disable_update_warning = true
";
/// mise's shims come first, so a version the repository pins wins over the
/// base's Rust and Go. GOPATH and GOCACHE stay Go's defaults, under $HOME.
const MISE_PROFILE: &str = "export RUSTUP_HOME=/opt/rust/rustup CARGO_HOME=/opt/rust/cargo
export PATH=\"$HOME/.local/share/mise/shims:/opt/rust/cargo/bin:/usr/local/go/bin:$HOME/go/bin:$PATH\"
export GH_NO_UPDATE_NOTIFIER=1 MISE_YES=1 AGY_CLI_DISABLE_AUTO_UPDATE=true
export AWS_PAGER=
export CLOUDSDK_PYTHON=/usr/bin/python3 CLOUDSDK_CORE_CUSTOM_CA_CERTS_FILE=/etc/ssl/certs/ca-certificates.crt
export REQUESTS_CA_BUNDLE=/etc/ssl/certs/ca-certificates.crt AZURE_CORE_COLLECT_TELEMETRY=no
";

/// The base's root disk in MiB, which the builder is made with. Restores
/// keep a snapshot's size, so every msb sandbox starts at this. msb's
/// default 4 GiB no longer holds the base with the cloud CLIs.
pub const DISK_MIB: u32 = 8192;

/// Where the sandbox's Chrome listens for the DevTools protocol, inside the guest only.
pub const CHROME_PORT: u16 = 9222;

/// The packages `npm install -g` puts in the base: the baked npm agents,
/// then MCP, each with whether its install scripts may run and the time its
/// dependencies are resolved at.
fn packages(arch: Arch) -> Vec<(String, bool, &'static str)> {
    let mut out: Vec<(String, bool, &'static str)> = presets::baked(arch)
        .filter_map(|p| {
            let pkg = p.install.package();
            match pkg.source {
                presets::Source::Npm {
                    name,
                    scripts,
                    deps_before,
                    ..
                } => Some((format!("{name}@{}", pkg.version), scripts, deps_before)),
                _ => None,
            }
        })
        .collect();
    out.push((MCP_PACKAGE.into(), true, MCP_DEPS_BEFORE));
    out
}

/// The npm installs of the base, one per package: each resolves its
/// dependencies as the registry stood at its own `deps_before`, so a
/// dependency range never takes a release published after the pin.
fn npm_installs(arch: Arch) -> String {
    packages(arch)
        .into_iter()
        .map(|(pkg, scripts, before)| {
            let quiet = if scripts { "" } else { " --ignore-scripts" };
            format!("quiet npm install -g --no-audit --no-fund --before={before}{quiet} {pkg}\n")
        })
        .collect()
}

/// The baked agents that are release archives, each installed by the same
/// script a sandbox would run, so its marker is in the base and a sandbox
/// made from it installs nothing.
fn archives(arch: Arch) -> String {
    presets::baked(arch)
        .filter(|p| p.install.in_sandbox())
        .filter_map(|p| presets::install_script(p, arch))
        .map(|s| format!("(\n{s}\n)\n"))
        .collect()
}

/// One build at a time: both share BUILDER, which a second build would
/// remove from under the first (a deploy's `dine setup` while a schedule
/// starts a sandbox). The second waits, then finds the base built.
static BUILDING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub async fn ensure(backend: &Backend, progress: impl Fn(&str)) -> anyhow::Result<()> {
    let _one = BUILDING.lock().await;
    let arch = Arch::here();
    let msb = match backend {
        Backend::Msb(m) => m,
        // Each Sprite runs the recipe itself when it is made (`for_sprite`).
        Backend::Sprite(_) => return Ok(()),
        Backend::Gvisor(g) => {
            return g
                .ensure_base(pins(arch).image, &script(arch), BUILDER, progress)
                .await;
        }
    };
    if msb.snapshot_exists(BASE).await? {
        return Ok(());
    }
    progress("building the base image (first run only)");
    let _ = msb.remove(BUILDER).await;
    msb.create(BUILDER, pins(arch).image, "1G", 2, DISK_MIB)
        .await?;
    let built = msb
        .exec(BUILDER, As::Root, &["sh", "-c", &script(arch)])
        .await;
    let out = match built {
        Ok(out) => out,
        Err(e) => {
            let _ = msb.remove(BUILDER).await;
            return Err(e);
        }
    };
    for part in out.lines().filter_map(|l| l.strip_prefix(TOOK)) {
        tracing::info!("base image: {part}");
    }
    let (group, member) = BASE.split_once(':').expect("BASE is group:member");
    seal(backend, BUILDER, group, member).await
}

/// Keeps builder VM `builder`'s disk as snapshot `group:member`, then
/// removes the VM: stopped cleanly first, and on Linux without the blocks
/// of what was downloaded and deleted, which msb's snapshot would copy and
/// sync, and every machine would keep (the base: 5.85 GB, 4.78 GB
/// without). On macOS msb clones the disk (APFS) instead of copying it.
pub(crate) async fn seal(
    backend: &Backend,
    builder: &str,
    group: &str,
    member: &str,
) -> anyhow::Result<()> {
    let start = std::time::Instant::now();
    backend.stop(builder).await?;
    tracing::info!("{group} image: stop {} s", start.elapsed().as_secs());
    #[cfg(target_os = "linux")]
    {
        let start = std::time::Instant::now();
        let dir = backend.sandbox_dir(builder);
        match tokio::task::spawn_blocking(move || crate::trim::free_blocks(&dir)).await? {
            Ok(n) => tracing::info!(
                "{group} image: trim {} s ({:.1} GiB of free blocks)",
                start.elapsed().as_secs(),
                n as f64 / f64::from(1u32 << 30)
            ),
            Err(e) => tracing::warn!("{group} image: its free blocks stay on disk: {e:#}"),
        }
    }
    let start = std::time::Instant::now();
    backend.snapshot(builder, group, member).await?;
    tracing::info!("{group} image: snapshot {} s", start.elapsed().as_secs());
    backend.remove(builder).await
}

/// The image a Sprite starts from and the recipe it then runs as root:
/// the same as every machine's base. Sprites are x86_64.
pub fn for_sprite() -> (&'static str, String) {
    (pins(Arch::X86_64).image, script(Arch::X86_64))
}

/// What turns the pinned image into the base, run as root on both backends.
/// dpkg skips its per-file fsyncs while it runs (the builder is stopped
/// cleanly before its snapshot); the base keeps dpkg's default.
fn script(arch: Arch) -> String {
    format!(
        "set -e
quiet() {{ \"$@\" >/tmp/build.log 2>&1 || {{ tail -40 /tmp/build.log >&2; exit 1; }}; }}
t0=$(date +%s)
took() {{ echo \"{TOOK}$1 $(( $(date +%s) - t0 )) s\"; t0=$(date +%s); }}
useradd -m -u {AGENT_ID} -s /bin/bash dine
echo force-unsafe-io > /etc/dpkg/dpkg.cfg.d/dine-base-build
quiet apt-get update
took apt-lists
quiet env DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends chromium fonts-liberation fonts-noto-color-emoji python3-pip
took apt
{npm}took npm
{archives}took archives
{tools}took tools
{toolchains}took toolchains
{clouds}took az
mkdir -p /workspace /run/dine
{files}chown -R dine:dine /workspace /run/dine /home/dine
apt-get clean
rm -rf /var/lib/apt/lists/* /etc/dpkg/dpkg.cfg.d/dine-base-build
npm cache clean --force >/dev/null 2>&1
took files",
        npm = npm_installs(arch),
        archives = archives(arch),
        files = baked_files(arch),
        tools = tools(pins(arch).tools),
        toolchains = toolchains(pins(arch)),
        clouds = cloud_clis(pins(arch)),
    )
}

fn tools(tools: &[Tool]) -> String {
    let mut out = String::from("t=$(mktemp -d)\n");
    for t in tools {
        let Tool {
            url,
            sha256,
            path,
            bin,
            more,
        } = t;
        out += &fetch(url, sha256);
        out += &match path {
            Some(p) => {
                let mut x = format!(
                    "mkdir \"$t/x\"; tar -xzf \"$t/dl\" -C \"$t/x\"; \
                     install -m 755 \"$t/x/{p}\" /usr/local/bin/{bin}; "
                );
                for (p, bin) in *more {
                    x += &format!("install -m 755 \"$t/x/{p}\" /usr/local/bin/{bin}; ");
                }
                x + "rm -rf \"$t/x\"\n"
            }
            None => format!("install -m 755 \"$t/dl\" /usr/local/bin/{bin}\n"),
        };
    }
    out += &format!(
        "rm -rf \"$t\"\nmkdir -p /etc/mise\n\
         cat > /etc/mise/config.toml <<'DINE_EOF'\n{MISE_CONFIG}DINE_EOF\n\
         cat > /etc/profile.d/dine-tools.sh <<'DINE_EOF'\n{MISE_PROFILE}DINE_EOF\n"
    );
    out
}

/// Downloads `url` to "$t/dl" and stops the build unless it has `sha256`.
fn fetch(url: &str, sha256: &str) -> String {
    format!(
        "curl -fsSL --retry 3 -o \"$t/dl\" '{url}'\n\
         echo '{sha256}  '\"$t/dl\" | sha256sum -c --quiet\n"
    )
}

/// Rust and Go, after `tools()` has set up the profile they extend.
fn toolchains(pins: &Pins) -> String {
    let (rustup_url, rustup_sha) = pins.rustup_init;
    let (go_url, go_sha) = pins.go;
    format!(
        "t=$(mktemp -d)\n{rustup}install -m 755 \"$t/dl\" \"$t/rustup-init\"\n\
         quiet env RUSTUP_HOME={RUST_HOME}/rustup CARGO_HOME={RUST_HOME}/cargo \
         \"$t/rustup-init\" -y --no-modify-path --profile minimal --default-toolchain {RUST} -c rustfmt -c clippy\n\
         RUSTUP_HOME={RUST_HOME}/rustup {RUST_HOME}/cargo/bin/rustup set auto-self-update disable\n\
         chown -R dine:dine {RUST_HOME}\n\
         {go}tar -xzf \"$t/dl\" -C /usr/local\nrm -rf \"$t\"\n",
        rustup = fetch(rustup_url, rustup_sha),
        go = fetch(go_url, go_sha),
    )
}

/// The clouds' CLIs. They hold no credential: a sandbox granted an account
/// gets only placeholders (docs/cloud.md). AWS_PAGER is empty, as
/// the base has no `less`. gcloud, gsutil, bq and az use the system CA
/// bundle (which holds the sandbox's TLS proxy CA); their own does not. Running
/// gcloud once as root leaves its compiled Python where agents cannot
/// write it, so their gcloud starts fast.
fn cloud_clis(pins: &Pins) -> String {
    let (aws_url, aws_sha) = pins.aws_cli;
    let (gcloud_url, gcloud_sha) = pins.gcloud;
    let (az_url, az_sha) = pins.azure_cli;
    format!(
        "t=$(mktemp -d)\n{aws}curl -fsSL --retry 3 -o \"$t/dl.sig\" '{aws_url}.sig'\n\
         cat > \"$t/aws.asc\" <<'DINE_EOF'\n{AWS_CLI_KEY}DINE_EOF\n\
         GNUPGHOME=\"$t\" gpg --dearmor < \"$t/aws.asc\" > \"$t/aws.gpg\"\n\
         quiet gpgv --keyring \"$t/aws.gpg\" \"$t/dl.sig\" \"$t/dl\"\n\
         unzip -q \"$t/dl\" -d \"$t/x\"\nrm \"$t/dl\"\n\
         quiet \"$t/x/aws/install\" -i /usr/local/aws-cli -b /usr/local/bin\n\
         rm -rf \"$t\"\ntook aws\n\
         t=$(mktemp -d)\n{gcloud}\
         dpkg-deb --fsys-tarfile \"$t/dl\" | tar -x -C \"$t\" ./usr/lib/google-cloud-sdk\nrm \"$t/dl\"\n\
         mv \"$t/usr/lib/google-cloud-sdk\" {GCLOUD_HOME}\n\
         rm -rf {GCLOUD_HOME}/platform/bundledpythonunix {GCLOUD_HOME}/.install/.backup\n\
         find {GCLOUD_HOME}/platform/gsutil/third_party -type d \\( -name docs -o -name doc -o -name tests -o -name test \\) -prune -exec rm -rf {{}} +\n\
         printf '\\n[component_manager]\\ndisable_update_check = True\\n' >> {GCLOUD_HOME}/properties\n\
         for b in gcloud gsutil bq docker-credential-gcloud; do ln -s {GCLOUD_HOME}/bin/$b /usr/local/bin/$b; done\n\
         quiet env HOME=\"$t\" CLOUDSDK_PYTHON=/usr/bin/python3 gcloud --version\n\
         rm -rf \"$t\"\ntook gcloud\n\
         t=$(mktemp -d)\nchmod 755 \"$t\"\n{az}mv \"$t/dl\" \"$t/azure-cli.deb\"\n\
         quiet env DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \"$t/azure-cli.deb\"\n\
         rm -rf \"$t\"\n",
        aws = fetch(aws_url, aws_sha),
        gcloud = fetch(gcloud_url, gcloud_sha),
        az = fetch(az_url, az_sha),
    )
}

/// The baked agents' config files, written in the base so the first boot
/// already has them.
fn baked_files(arch: Arch) -> String {
    let mut out = String::new();
    for f in presets::baked(arch).flat_map(|p| p.files) {
        // A file made from a machine's settings is written at boot instead:
        // one in the base would be kept over the machine's.
        // dine's sandbox instructions too: a bare sandbox, made from the
        // same base, must not have them.
        if matches!(f.contents, presets::Contents::ForMachine(_))
            || f.path == presets::SANDBOX_INSTRUCTIONS
        {
            continue;
        }
        let Some(contents) = f.contents.render(&Default::default()) else {
            continue;
        };
        let path = match f.place {
            Place::Home => format!("/home/dine/{}", f.path),
            Place::Etc => f.path.to_owned(),
        };
        let dir = path.rsplit_once('/').map_or("/", |(d, _)| d);
        out += &format!("mkdir -p {dir}\ncat > {path} <<'DINE_EOF'\n{contents}DINE_EOF\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_base_installs_each_baked_archive_as_a_sandbox_would() {
        let s = script(Arch::X86_64);
        let archives: Vec<_> = presets::baked(Arch::X86_64)
            .filter(|p| matches!(p.install.package().source, presets::Source::Tarball { .. }))
            .collect();
        assert!(archives.iter().any(|p| p.id == "antigravity"));
        for p in archives {
            // The same script, marker last, so a sandbox finds it installed.
            let installs = presets::install_script(p, Arch::X86_64).unwrap();
            assert!(s.contains(&installs), "{}", p.id);
        }
    }

    /// Every npm package of the base resolves its dependencies as the
    /// registry stood at its own pinned time: no install floats to a
    /// dependency release published after the pin was reviewed.
    #[test]
    fn every_npm_install_of_the_base_is_frozen_at_its_pin() {
        let s = script(Arch::X86_64);
        let installs: Vec<&str> = s.lines().filter(|l| l.contains("npm install")).collect();
        let packages = packages(Arch::X86_64);
        assert_eq!(installs.len(), packages.len(), "one install per package");
        assert!(packages.iter().any(|(p, _, _)| p == MCP_PACKAGE));
        for (pkg, _, before) in packages {
            let line = installs
                .iter()
                .find(|l| l.ends_with(&format!(" {pkg}")))
                .unwrap_or_else(|| panic!("{pkg} is not installed alone"));
            assert!(line.contains(&format!("--before={before}")), "{line}");
        }
    }

    /// Bare sandboxes share the base, so dine's sandbox instructions are
    /// written at boot into full sandboxes only, never baked in.
    #[test]
    fn the_base_holds_no_sandbox_instructions() {
        let s = script(Arch::X86_64);
        assert!(s.contains("/etc/claude-code/managed-settings.json"));
        assert!(
            !s.contains(presets::SANDBOX_INSTRUCTIONS),
            "baked into the base"
        );
    }

    /// Every URL the recipe passes to curl, in order.
    fn downloads(s: &str) -> Vec<&str> {
        s.split("curl ")
            .skip(1)
            .filter_map(|c| c.split('\'').nth(1))
            .collect()
    }

    #[test]
    fn an_arm64_base_downloads_only_arm64_builds_each_checked_against_its_digest() {
        let s = script(Arch::Aarch64);
        let urls = downloads(&s);
        assert!(urls.len() >= 10, "{urls:?}");
        for url in urls {
            for x86 in ["amd64", "x86_64", "x64"] {
                assert!(!url.contains(x86), "{url} is an x86 build");
            }
            // The AWS CLI's signature is checked with gpgv instead.
            if url.ends_with(".sig") {
                continue;
            }
            let after = &s[s.find(url).unwrap()..];
            let check = after.lines().nth(1).unwrap_or_default();
            assert!(
                check.contains("sha256sum -c") || check.contains("sha512sum -c"),
                "{url} is not checked: {check}"
            );
        }
    }
}
