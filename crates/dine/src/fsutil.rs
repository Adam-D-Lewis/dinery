use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

/// Writes a file that only the owner can read, atomically: the temporary
/// file is created 0600, so the contents are never readable by others.
pub fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let tmp = path.with_file_name(format!(".{name}.tmp"));
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    std::fs::rename(tmp, path)
}

/// The contents of private file `path`, which is written with `bytes` if
/// it does not exist yet. Of several callers at once (two sandboxes
/// starting together) the first to write wins and all get its contents.
pub fn create_once(path: &Path, bytes: &[u8]) -> std::io::Result<Vec<u8>> {
    if let Ok(b) = std::fs::read(path) {
        return Ok(b);
    }
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let tmp = path.with_file_name(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let mut f = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)?;
    let written = f.write_all(bytes).and_then(|()| f.sync_all());
    // A link never replaces a file: it fails if another got there first.
    let linked = written.and_then(|()| std::fs::hard_link(&tmp, path));
    let _ = std::fs::remove_file(&tmp);
    match linked {
        Ok(()) => Ok(bytes.to_vec()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => std::fs::read(path),
        Err(e) => Err(e),
    }
}

/// `tar`, to create an archive (`-c`) that holds the files' names and
/// contents and none of a Mac's metadata. macOS's tar (bsdtar) otherwise
/// stores each file's extended attributes (such as
/// `com.apple.provenance`) and adds an AppleDouble
/// `._<name>` entry beside each file that has any, which another computer
/// extracts as a file of its own. On a Mac it is `/usr/bin/tar`, so a GNU
/// tar earlier on PATH, which knows neither option, is not run.
pub fn tar_create() -> std::process::Command {
    #[cfg(target_os = "macos")]
    {
        let mut c = std::process::Command::new("/usr/bin/tar");
        c.env("COPYFILE_DISABLE", "1")
            .args(["--no-mac-metadata", "--no-xattrs"]);
        c
    }
    #[cfg(not(target_os = "macos"))]
    std::process::Command::new("tar")
}
