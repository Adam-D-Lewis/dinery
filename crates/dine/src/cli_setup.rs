//! `dine machine set --setup-script FILE` and what `dine machine show`
//! says of it: the script dined runs as root in a copy of the base image to
//! make this machine's own image (`dine::own_image`).

use dine::client::Client;
use dine_proto::{Request, Response, SetupScript};
use std::path::Path;
use std::time::Duration;

/// A poll that finds nothing building, and the image neither built nor
/// failed, this many times in a row ends the wait.
const IDLE_POLLS: u32 = 5;

async fn get(socket: &Path) -> anyhow::Result<SetupScript> {
    match Client::connect(socket)
        .await?
        .request(&Request::SetupScriptGet)
        .await?
    {
        Response::SetupScript { status } => Ok(status),
        Response::Error { message } => anyhow::bail!(message),
        other => anyhow::bail!("unexpected reply {other:?}"),
    }
}

/// Sets the script in `file` (`-`: standard input; `none` removes it) and
/// waits for its image, printing how the build went. Fails, with what the
/// script printed, when it does.
pub async fn set(socket: &Path, file: &str) -> anyhow::Result<()> {
    let script = match file.trim() {
        "none" => None,
        "-" => Some(std::io::read_to_string(std::io::stdin())?),
        f => Some(std::fs::read_to_string(f).map_err(|e| anyhow::anyhow!("{f}: {e}"))?),
    };
    let removing = script.is_none();
    let req = Request::SetupScriptSet { script };
    let status = match Client::connect(socket).await?.request(&req).await? {
        Response::SetupScript { status } => status,
        Response::Error { message } => anyhow::bail!(message),
        other => anyhow::bail!("unexpected reply {other:?}"),
    };
    if removing {
        println!("Setup script removed: new sandboxes start from the plain base image.");
        return Ok(());
    }
    let wanted = status.wanted.clone();
    println!(
        "Building this machine's image (the base with your setup script, run as root). \
         New sandboxes start from {} until it is built.",
        image_words(&status)
    );
    let mut idle = 0;
    loop {
        let s = get(socket).await?;
        if s.wanted != wanted {
            println!(
                "The setup script was changed again meanwhile: dine machine show says how that build goes."
            );
            return Ok(());
        }
        if s.current() {
            println!(
                "Built {}: new sandboxes start from it; sandboxes made before keep theirs.",
                s.image.as_deref().unwrap_or_default()
            );
            return Ok(());
        }
        if let Some(f) = &s.failed {
            eprintln!("{}", f.output.trim_end());
            anyhow::bail!(
                "the setup script failed; new sandboxes keep starting from {}",
                image_words(&s)
            );
        }
        idle = if s.building { 0 } else { idle + 1 };
        if idle >= IDLE_POLLS {
            anyhow::bail!("the image was not built; dine machine show says more");
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

fn image_words(s: &SetupScript) -> String {
    match &s.image {
        Some(i) => format!("the last image that worked ({i})"),
        None => "the plain base image".into(),
    }
}

/// What `dine machine show` adds, at the machine itself.
pub async fn show(socket: &Path) -> anyhow::Result<()> {
    let s = get(socket).await?;
    match &s.sha256 {
        None => println!("Setup script: none"),
        Some(h) => println!("Setup script: set (sha256 {})", &h[..16.min(h.len())]),
    }
    println!(
        "New sandboxes start from: {}{}",
        match (&s.image, &s.image_base) {
            (None, _) => "the plain base image".into(),
            // Built before an update changed the base; one on the new base
            // builds, or failed.
            (Some(i), Some(b)) if b != dine::base::BASE => {
                format!("{i}, built on an older base ({b})")
            }
            (Some(i), _) => i.clone(),
        },
        match (s.building, s.current(), &s.wanted) {
            (true, _, Some(w)) => format!(" (building {w})"),
            (false, false, Some(w)) if s.failed.is_none() => format!(" ({w} not built yet)"),
            _ => String::new(),
        }
    );
    if let Some(f) = &s.failed {
        println!(
            "The build of {} failed; what it printed:\n{}",
            f.image,
            f.output.trim_end()
        );
    }
    Ok(())
}
