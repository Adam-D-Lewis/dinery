//! Documents agents publish for their owner (`dine artifact publish`):
//! kept on this machine as `<id>.json` (what it is) and `<id>.body` (what
//! the agent wrote), after the sandbox is deleted, until someone deletes
//! them. A document arrives in pieces, written straight to a file in
//! `uploads/` and moved next to the others once all of it is there. The
//! body is untrusted: an HTML one is sanitised each time a read of it
//! starts (`<id>.safe-<version>`), so a stricter policy applies to
//! documents already kept.

use crate::authz::Principal;

/// The fleet's list of people and their roles.
pub type Users = std::collections::BTreeMap<String, dine_proto::profile::Role>;
use crate::fsutil::write_private;
use dine_proto::artifacts::{
    Artifact, CHUNK, File, FileDecl, Format, MAX_FILES, MAX_PER_SANDBOX, MAX_TITLE, MAX_WHOLE,
    QUOTA_PER_SANDBOX, Ref, RunRef, image_media, local_ref, looks_like,
};
use dine_proto::{AgentId, WorkspaceId};
use std::collections::HashMap;
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// An upload that hears nothing for this long is dropped with what it sent.
pub const UPLOAD_IDLE_MS: u64 = 10 * 60 * 1000;
/// Uploads one sandbox may have under way at once.
const UPLOADS_PER_SANDBOX: usize = 4;
/// How much of a document is searched for its title.
const TITLE_WINDOW: usize = 1 << 20;

/// The sandbox that publishes, as its own machine knows it. Nothing here
/// comes from the sandbox but which of its own agents asked.
#[derive(Clone)]
pub struct Publisher {
    pub workspace: WorkspaceId,
    pub agent: Option<AgentId>,
    pub agent_title: String,
    pub owner: Option<String>,
    pub run: Option<RunRef>,
    /// A bare sandbox: what it publishes is untrusted.
    pub untrusted: bool,
}

/// A document sent whole, by an older `dine` in a sandbox.
pub struct Publish {
    pub file: String,
    pub content: String,
    pub title: Option<String>,
}

/// What the sandbox says of a document before sending it in pieces.
pub struct Begin {
    pub file: String,
    pub size: u64,
    pub title: Option<String>,
    /// The images it refers to, sent after it in this order.
    pub files: Vec<FileDecl>,
}

/// A piece of a document as the app reads it (`Store::read`).
#[derive(Debug)]
pub struct Piece {
    pub data: Vec<u8>,
    /// The size of all of it.
    pub size: u64,
    /// Which version of it the pieces are of.
    pub version: String,
    /// The content type of an image (a file, or an image document).
    pub media: Option<String>,
}

/// An upload under way: each part's bytes go straight to a file in
/// `uploads/`, `<upload>.<part>`: part 0 the document, then its files.
struct Upload {
    from: Publisher,
    file: String,
    format: Format,
    title: Option<String>,
    /// Each part's declared size, the document's first.
    sizes: Vec<u64>,
    files: Vec<File>,
    /// The part being sent, and how much of it arrived.
    part: usize,
    written: u64,
    touched_ms: u64,
}

impl Upload {
    fn total(&self) -> u64 {
        self.sizes.iter().sum()
    }

    fn complete(&self) -> bool {
        self.part == self.sizes.len() - 1 && self.written == self.sizes[self.part]
    }
}

/// The largest HTML document. ammonia sanitises a page whole, in memory
/// (several times its size), so a larger one could run dined out of
/// memory; Markdown is rendered by the app, and has no such limit.
pub const MAX_HTML: u64 = 64 << 20;

/// The total and free MiB of the filesystem holding a folder.
pub type Space = fn(&Path) -> Option<(u64, u64)>;

pub struct Store {
    dir: PathBuf,
    quota: u64,
    space: Space,
    /// Uploads under way, by id. Held while a piece is written, and while
    /// one is kept, so two at once cannot both pass the count or quota.
    uploads: Mutex<HashMap<String, Upload>>,
    /// The safe copy this dined made of each HTML document, by id: made
    /// under this build's policy, so reads reuse it. Held while one is made,
    /// so one page is sanitised at a time.
    safe: Mutex<HashMap<String, String>>,
}

impl Store {
    pub fn new(dir: PathBuf) -> Store {
        Store::with_quota(dir, QUOTA_PER_SANDBOX)
    }

    /// A store whose sandboxes may each keep `quota` bytes. What an upload
    /// cut off by a restart left is removed: nothing can finish it now.
    pub fn with_quota(dir: PathBuf, quota: u64) -> Store {
        let _ = std::fs::remove_dir_all(dir.join("uploads"));
        Store {
            dir,
            quota,
            space: crate::disk::space,
            uploads: Mutex::default(),
            safe: Mutex::default(),
        }
    }

    /// The store with `space` telling how full the disk is.
    pub fn with_space(mut self, space: Space) -> Store {
        self.space = space;
        self
    }

    /// A document sent whole: kept as if it came in one piece.
    pub fn publish(&self, from: &Publisher, p: Publish, now_ms: u64) -> Result<Artifact, String> {
        let begin = Begin {
            file: p.file,
            size: p.content.len() as u64,
            title: p.title,
            files: vec![],
        };
        let up = self.begin(from, begin, now_ms)?;
        self.put(&from.workspace, &up, 0, 0, p.content.as_bytes(), now_ms)?;
        self.finish(&from.workspace, &up, now_ms)
    }

    /// Starts an upload of `b.size` bytes, when the sandbox has room for
    /// them, and names it.
    pub fn begin(&self, from: &Publisher, b: Begin, now_ms: u64) -> Result<String, String> {
        let format = format_of(&b.file)?;
        if b.size == 0 {
            return Err("the document is empty".into());
        }
        let files = files_of(format, &b.files)?;
        if format == Format::Html && b.size > MAX_HTML {
            return Err(format!(
                "an HTML document is at most {} (it is sanitised whole, in memory); publish a larger one as Markdown",
                mib(MAX_HTML)
            ));
        }
        self.sweep(now_ms);
        let mut uploads = self.uploads.lock().unwrap();
        let ours: Vec<&Upload> = uploads
            .values()
            .filter(|u| u.from.workspace == from.workspace)
            .collect();
        if ours.len() >= UPLOADS_PER_SANDBOX {
            return Err(format!(
                "this sandbox already sends {UPLOADS_PER_SANDBOX} documents; wait for them to finish"
            ));
        }
        let kept: Vec<Artifact> = self
            .all()
            .into_iter()
            .filter(|a| a.workspace == from.workspace)
            .collect();
        if kept.len() + ours.len() >= MAX_PER_SANDBOX {
            return Err(format!(
                "this sandbox already keeps {MAX_PER_SANDBOX} documents; ask your user to delete some in the app"
            ));
        }
        let used = kept.iter().map(|a| self.taken(a)).sum::<u64>()
            + ours.iter().map(|u| u.total()).sum::<u64>();
        let sizes: Vec<u64> = std::iter::once(b.size)
            .chain(b.files.iter().map(|f| f.size))
            .collect();
        let size = sizes.iter().fold(0u64, |a, b| a.saturating_add(*b));
        if used.saturating_add(size) > self.quota {
            return Err(format!(
                "this sandbox's documents may take {} on this machine and {} are taken; this one is {}. Ask your user to delete some in the app",
                mib(self.quota),
                mib(used),
                mib(size)
            ));
        }
        // The machine's own floor, whichever sandbox asks: what every
        // upload under way will still write counts as gone.
        if let Some((total, free)) = (self.space)(&self.dir) {
            let coming: u64 = uploads.values().map(|u| u.total()).sum();
            let floor = crate::disk::floor_mib(total) << 20;
            if (free << 20).saturating_sub(coming).saturating_sub(size) < floor {
                return Err(format!(
                    "this machine's disk is too full to keep {} more; ask your user to free some space",
                    mib(size)
                ));
            }
        }
        let id = random_id()?;
        std::fs::create_dir_all(self.dir.join("uploads")).map_err(keeping)?;
        let made = (0..sizes.len()).try_for_each(|part| new_private(&self.part_path(&id, part)));
        let u = Upload {
            from: from.clone(),
            file: b.file,
            format,
            title: b.title,
            sizes,
            files,
            part: 0,
            written: 0,
            touched_ms: now_ms,
        };
        if let Err(e) = made {
            self.remove_parts(&id, &u);
            return Err(keeping(e));
        }
        uploads.insert(id.clone(), u);
        Ok(id)
    }

    /// Adds the next piece, of part `part`, of upload `up` of sandbox
    /// `ws`. Parts come in order, each whole before the next; a piece out of
    /// order or past its part's declared size ends the upload.
    pub fn put(
        &self,
        ws: &WorkspaceId,
        up: &str,
        part: u32,
        offset: u64,
        data: &[u8],
        now_ms: u64,
    ) -> Result<(), String> {
        self.sweep(now_ms);
        let mut uploads = self.uploads.lock().unwrap();
        let u = uploads
            .get_mut(up)
            .filter(|u| &u.from.workspace == ws)
            .ok_or_else(no_upload)?;
        let part = part as usize;
        // The next part starts once the one before it is whole.
        if part == u.part + 1 && part < u.sizes.len() && u.written == u.sizes[u.part] {
            u.part += 1;
            u.written = 0;
        }
        let size = u.sizes[u.part];
        let fits = data.len() <= CHUNK && u.written + data.len() as u64 <= size;
        if part != u.part || offset != u.written || !fits {
            let why = if !fits {
                format!("part {part} ran past the {size} bytes it declared")
            } else {
                format!(
                    "a piece came at {part}:{offset}, not at {}:{}",
                    u.part, u.written
                )
            };
            self.drop_upload(&mut uploads, up);
            return Err(format!("{why}; publish it again"));
        }
        let path = self.part_path(up, u.part);
        let wrote = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .and_then(|mut f| f.write_all(data));
        if let Err(e) = wrote {
            self.drop_upload(&mut uploads, up);
            return Err(keeping(e));
        }
        u.written += data.len() as u64;
        u.touched_ms = now_ms;
        Ok(())
    }

    /// Keeps upload `up` of sandbox `ws` once all of it arrived. Finished
    /// or refused, the upload is over.
    pub fn finish(&self, ws: &WorkspaceId, up: &str, now_ms: u64) -> Result<Artifact, String> {
        let mut uploads = self.uploads.lock().unwrap();
        if !uploads.get(up).is_some_and(|u| &u.from.workspace == ws) {
            return Err(no_upload());
        }
        let u = uploads.remove(up).expect("checked above");
        let kept = self.keep(up, &u, now_ms);
        self.remove_parts(up, &u);
        kept
    }

    fn keep(&self, up: &str, u: &Upload, now_ms: u64) -> Result<Artifact, String> {
        if !u.complete() {
            return Err(format!(
                "only part of the document's {} bytes arrived; publish it again",
                u.total()
            ));
        }
        let body = self.part_path(up, 0);
        let media = match u.format {
            Format::Image => Some(check_image(&body, &u.file)?),
            Format::Pdf => Some(check_pdf(&body, &u.file)?),
            Format::Markdown | Format::Html => None,
        };
        let head = match u.format {
            Format::Image | Format::Pdf => String::new(),
            Format::Markdown | Format::Html => check_text(&body)?,
        };
        for (i, f) in u.files.iter().enumerate() {
            check_image(&self.part_path(up, i + 1), &f.path)?;
        }
        let title = u
            .title
            .as_deref()
            .map(clean_title)
            .filter(|t| !t.is_empty())
            .or_else(|| title_in(u.format, &head))
            .unwrap_or_else(|| clean_title(&stem(&u.file)));
        let from = u.from.clone();
        let a = Artifact {
            id: random_id()?,
            title,
            format: u.format,
            size: u.sizes[0],
            created_ms: now_ms,
            workspace: from.workspace,
            agent: from.agent,
            agent_title: from.agent_title,
            owner: from.owner,
            run: from.run,
            untrusted: from.untrusted,
            media: media.map(str::to_owned),
            files: u.files.clone(),
        };
        let meta = serde_json::to_vec(&a).expect("serialises");
        // What it is goes last: until then, nothing of it is listed.
        std::fs::rename(&body, self.path(&a.id, "body"))
            .and_then(|()| {
                (0..u.files.len()).try_for_each(|i| {
                    std::fs::rename(self.part_path(up, i + 1), self.file_path(&a.id, i))
                })
            })
            .and_then(|()| write_private(&self.path(&a.id, "json"), &meta))
            .map_err(keeping)?;
        Ok(a)
    }

    fn part_path(&self, up: &str, part: usize) -> PathBuf {
        self.dir.join("uploads").join(format!("{up}.{part}"))
    }

    /// Where file `i` of document `id` is kept: by its place in the list,
    /// so no name the sandbox chose ever reaches the disk.
    fn file_path(&self, id: &str, i: usize) -> PathBuf {
        self.path(id, &format!("f{i}"))
    }

    fn remove_parts(&self, up: &str, u: &Upload) {
        for part in 0..u.sizes.len() {
            let _ = std::fs::remove_file(self.part_path(up, part));
        }
    }

    /// Drops every upload that heard nothing for `UPLOAD_IDLE_MS`.
    pub fn sweep(&self, now_ms: u64) {
        let mut uploads = self.uploads.lock().unwrap();
        let idle: Vec<String> = uploads
            .iter()
            .filter(|(_, u)| now_ms.saturating_sub(u.touched_ms) > UPLOAD_IDLE_MS)
            .map(|(id, _)| id.clone())
            .collect();
        for id in idle {
            self.drop_upload(&mut uploads, &id);
        }
    }

    fn drop_upload(&self, uploads: &mut HashMap<String, Upload>, up: &str) {
        if let Some(u) = uploads.remove(up) {
            self.remove_parts(up, &u);
        }
    }

    /// Every document `p` may see (`users`: the fleet's list of people),
    /// newest first.
    pub fn list(&self, p: &Principal, users: &Users) -> Vec<Artifact> {
        let mut all: Vec<Artifact> = self
            .all()
            .into_iter()
            .filter(|a| p.sees_owner(users, a.owner.as_deref()))
            .collect();
        all.sort_by(|a, b| b.created_ms.cmp(&a.created_ms).then(b.id.cmp(&a.id)));
        all
    }

    /// A document and its body whole, as safe to show (see the module),
    /// when it is at most `MAX_WHOLE` bytes: what older apps ask.
    pub fn get(
        &self,
        p: &Principal,
        users: &Users,
        id: &str,
    ) -> Result<(Artifact, String), String> {
        let a = self.seen(p, users, id)?;
        match a.format {
            Format::Image => return Err("this document is an image, which this version of the app cannot show; reload the page".into()),
            Format::Pdf => return Err("this document is a PDF, which this version of the app cannot show; reload the page".into()),
            Format::Markdown | Format::Html => {}
        }
        if a.size > MAX_WHOLE as u64 {
            return Err(
                "this document is too large for this version of the app; reload the page".into(),
            );
        }
        let body = std::fs::read_to_string(self.path(id, "body")).map_err(|_| missing())?;
        let body = match a.format {
            // Rendered by the app with raw HTML off (web/src/markdown.ts).
            Format::Markdown => body,
            Format::Html => sanitize_html(&body, &a.files),
            Format::Image | Format::Pdf => unreachable!("refused above"),
        };
        Ok((a, body))
    }

    /// Up to `CHUNK` bytes from `offset` of document `id` as it is shown
    /// (see `get`), or of its file `path` as it was sent. `version`, after
    /// the first piece, must be the one the first named.
    pub fn read(
        &self,
        p: &Principal,
        users: &Users,
        id: &str,
        path: Option<&str>,
        offset: u64,
        version: Option<&str>,
    ) -> Result<Piece, String> {
        let a = self.seen(p, users, id)?;
        let (path, version, media) = match (path, a.format) {
            (Some(path), _) => {
                let i = a
                    .files
                    .iter()
                    .position(|f| f.path == path)
                    .ok_or_else(missing)?;
                let media = Some(a.files[i].media.clone());
                (self.file_path(id, i), "file".to_owned(), media)
            }
            // A PDF is sent as it was published: the app only saves it.
            (None, Format::Image | Format::Pdf) => {
                (self.path(id, "body"), "body".to_owned(), a.media.clone())
            }
            (None, Format::Markdown) => (self.path(id, "body"), "body".to_owned(), None),
            (None, Format::Html) => {
                let (path, version) = self.sanitised(&a, offset, version)?;
                (path, version, None)
            }
        };
        if version.is_empty() {
            return Err(missing());
        }
        let mut f = std::fs::File::open(&path).map_err(|_| missing())?;
        let size = f.metadata().map_err(|_| missing())?.len();
        f.seek(std::io::SeekFrom::Start(offset.min(size)))
            .map_err(|_| missing())?;
        let mut data = Vec::with_capacity(CHUNK.min(size.saturating_sub(offset) as usize));
        f.take(CHUNK as u64)
            .read_to_end(&mut data)
            .map_err(|_| missing())?;
        Ok(Piece {
            data,
            size,
            version,
            media,
        })
    }

    /// The sanitised copy of HTML document `id` and its version: made anew
    /// when a read starts (`offset` 0, no `version`), so the policy that
    /// applies is always this build's; after that, the one `version` names.
    fn sanitised(
        &self,
        a: &Artifact,
        offset: u64,
        version: Option<&str>,
    ) -> Result<(PathBuf, String), String> {
        let id = a.id.as_str();
        if let Some(v) = version {
            let path = self.path(id, &format!("safe-{v}"));
            if !is_hex(v) || !path.is_file() {
                return Err("the document changed while it was read; open it again".into());
            }
            return Ok((path, v.to_owned()));
        }
        if offset != 0 {
            return Err("a read starts at the beginning".into());
        }
        let mut made = self.safe.lock().unwrap();
        if let Some(v) = made.get(id) {
            let path = self.path(id, &format!("safe-{v}"));
            if path.is_file() {
                return Ok((path, v.clone()));
            }
        }
        let body = std::fs::read_to_string(self.path(id, "body")).map_err(|_| missing())?;
        let safe = sanitize_html(&body, &a.files);
        drop(body);
        let v = dine_proto::profile::sha256_hex(safe.as_bytes())[..16].to_owned();
        let path = self.path(id, &format!("safe-{v}"));
        if !path.is_file() {
            self.write_unique(&path, safe.as_bytes()).map_err(keeping)?;
        }
        made.insert(id.to_owned(), v.clone());
        drop(made);
        // Copies of other versions: a read under way of one fails and starts again.
        for old in self.safe_copies(id) {
            if old != path {
                let _ = std::fs::remove_file(old);
            }
        }
        Ok((path, v))
    }

    fn safe_copies(&self, id: &str) -> Vec<PathBuf> {
        let prefix = format!("{id}.safe-");
        std::fs::read_dir(&self.dir)
            .map(|d| {
                d.flatten()
                    .filter(|e| {
                        e.file_name()
                            .to_str()
                            .is_some_and(|n| n.starts_with(&prefix))
                    })
                    .map(|e| e.path())
                    .collect()
            })
            .unwrap_or_default()
    }

    fn seen(&self, p: &Principal, users: &Users, id: &str) -> Result<Artifact, String> {
        self.meta(id)
            .filter(|a| p.sees_owner(users, a.owner.as_deref()))
            .ok_or_else(missing)
    }

    /// Deletes a document for good. A viewer never gets here (`authz`).
    pub fn delete(&self, p: &Principal, users: &Users, id: &str) -> Result<(), String> {
        let a = self.seen(p, users, id)?;
        // What it is goes first: a body left behind is never listed.
        std::fs::remove_file(self.path(id, "json")).map_err(|e| format!("deleting it: {e}"))?;
        let _ = std::fs::remove_file(self.path(id, "body"));
        for i in 0..a.files.len() {
            let _ = std::fs::remove_file(self.file_path(id, i));
        }
        for copy in self.safe_copies(id) {
            let _ = std::fs::remove_file(copy);
        }
        Ok(())
    }

    fn all(&self) -> Vec<Artifact> {
        let Ok(dir) = std::fs::read_dir(&self.dir) else {
            return vec![];
        };
        dir.flatten()
            .filter_map(|e| {
                let name = e.file_name().into_string().ok()?;
                self.meta(name.strip_suffix(".json")?)
            })
            .collect()
    }

    fn meta(&self, id: &str) -> Option<Artifact> {
        if !valid_id(id) {
            return None;
        }
        let bytes = std::fs::read(self.path(id, "json")).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    fn path(&self, id: &str, ext: &str) -> PathBuf {
        self.dir.join(format!("{id}.{ext}"))
    }
}

impl Store {
    /// The room a kept document takes: it, its files and its safe copies.
    fn taken(&self, a: &Artifact) -> u64 {
        let copies: u64 = self
            .safe_copies(&a.id)
            .iter()
            .filter_map(|p| p.metadata().ok())
            .map(|m| m.len())
            .sum();
        a.size + a.files.iter().map(|f| f.size).sum::<u64>() + copies
    }

    /// Writes private file `path` through a temporary file of its own in
    /// `uploads/`, so several writers at once never write into the same
    /// file, and one a crash cuts off is removed when dined starts.
    fn write_unique(&self, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
        let dir = self.dir.join("uploads");
        std::fs::create_dir_all(&dir)?;
        let tmp = dir.join(format!(
            "safe-{}",
            random_id().map_err(std::io::Error::other)?
        ));
        new_private(&tmp)?;
        let wrote = std::fs::OpenOptions::new()
            .write(true)
            .open(&tmp)
            .and_then(|mut f| f.write_all(bytes))
            .and_then(|()| std::fs::rename(&tmp, path));
        if wrote.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        wrote
    }

    /// The addresses of HTML document `a`'s links that the sanitiser
    /// removes (`removed_links`): said when it is published.
    pub fn removed_links(&self, a: &Artifact) -> Vec<String> {
        if a.format != Format::Html {
            return vec![];
        }
        std::fs::read_to_string(self.path(&a.id, "body"))
            .map(|html| removed_links(&html))
            .unwrap_or_default()
    }

    /// Up to `CHUNK` bytes from `offset` of an image: one of document
    /// `id`'s files, or (no `path`) an image document itself. A Markdown or
    /// HTML document is answered like a missing one, before its body is
    /// touched: what the image address of the LAN-open port reads.
    pub fn read_image(
        &self,
        p: &Principal,
        users: &Users,
        id: &str,
        path: Option<&str>,
        offset: u64,
    ) -> Result<Piece, String> {
        let a = self.seen(p, users, id)?;
        if path.is_none() && a.format != Format::Image {
            return Err(missing());
        }
        self.read(p, users, id, path, offset, None)
    }
}

/// The files a document says it brings: images, each named once by a clean
/// path inside its folder (`local_ref`). An image brings none.
fn files_of(format: Format, decl: &[FileDecl]) -> Result<Vec<File>, String> {
    if matches!(format, Format::Image | Format::Pdf) && !decl.is_empty() {
        return Err("an image or a PDF is published on its own, with no files".into());
    }
    if decl.len() > MAX_FILES {
        return Err(format!("a document brings at most {MAX_FILES} images"));
    }
    let mut seen = std::collections::HashSet::new();
    decl.iter()
        .map(|f| {
            let clean = matches!(local_ref(&f.path), Ref::File(p) if p == f.path);
            if !clean {
                return Err(format!(
                    "{:?} is not a file in the document's folder",
                    f.path
                ));
            }
            let media = image_media(&f.path).ok_or_else(|| {
                format!(
                    "{} is not an image (.png, .jpg, .gif, .webp or .svg)",
                    f.path
                )
            })?;
            if !seen.insert(f.path.as_str()) {
                return Err(format!("{} is named twice", f.path));
            }
            Ok(File {
                path: f.path.clone(),
                size: f.size,
                media: media.to_owned(),
            })
        })
        .collect()
}

/// The type of image `name`, kept at `path`, when its first bytes say it
/// is one.
fn check_image(path: &Path, name: &str) -> Result<&'static str, String> {
    let media = image_media(name).ok_or_else(|| format!("{name} is not an image"))?;
    let mut head = Vec::with_capacity(4096);
    std::fs::File::open(path)
        .and_then(|f| f.take(4096).read_to_end(&mut head))
        .map_err(keeping)?;
    match looks_like(media, &head) {
        true => Ok(media),
        false => Err(format!("{name} is not the {media} its name says it is")),
    }
}

/// `application/pdf` when the file `name`, kept at `path`, starts as a PDF does.
fn check_pdf(path: &Path, name: &str) -> Result<&'static str, String> {
    const MEDIA: &str = "application/pdf";
    let mut head = Vec::with_capacity(8);
    std::fs::File::open(path)
        .and_then(|f| f.take(8).read_to_end(&mut head))
        .map_err(keeping)?;
    match looks_like(MEDIA, &head) {
        true => Ok(MEDIA),
        false => Err(format!("{name} is not the PDF its name says it is")),
    }
}

fn random_id() -> Result<String, String> {
    let mut id = [0u8; 8];
    getrandom::fill(&mut id).map_err(|e| format!("no randomness: {e}"))?;
    Ok(id.iter().map(|b| format!("{b:02x}")).collect())
}

fn keeping(e: std::io::Error) -> String {
    format!("keeping it: {e}")
}

fn no_upload() -> String {
    "no such upload: it finished, failed or waited too long; publish it again".into()
}

fn mib(bytes: u64) -> String {
    format!("{:.1} MiB", bytes as f64 / (1 << 20) as f64)
}

fn is_hex(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// An empty file only the owner can read.
fn new_private(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .map(drop)
}

/// Checks the file is UTF-8 text with something in it, reading it a piece
/// at a time, and returns its start for the title.
fn check_text(path: &Path) -> Result<String, String> {
    let mut f = std::fs::File::open(path).map_err(keeping)?;
    let mut head = String::new();
    let mut buf = vec![0u8; CHUNK];
    let mut carry = 0;
    let mut blank = true;
    loop {
        let n = f.read(&mut buf[carry..]).map_err(keeping)?;
        let end = carry + n;
        if n == 0 {
            if carry != 0 {
                return Err("the document is not UTF-8 text".into());
            }
            break;
        }
        let valid = match std::str::from_utf8(&buf[..end]) {
            Ok(s) => s.len(),
            // A character cut by the piece's end goes on into the next.
            Err(e) if e.error_len().is_none() => e.valid_up_to(),
            Err(_) => return Err("the document is not UTF-8 text".into()),
        };
        let text = std::str::from_utf8(&buf[..valid]).expect("checked");
        blank &= text.trim().is_empty();
        if head.len() < TITLE_WINDOW {
            head.push_str(text);
        }
        buf.copy_within(valid..end, 0);
        carry = end - valid;
    }
    if blank {
        return Err("the document is empty".into());
    }
    Ok(head)
}

fn format_of(file: &str) -> Result<Format, String> {
    let ext = std::path::Path::new(file)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("md" | "markdown" | "txt") => Ok(Format::Markdown),
        Some("html" | "htm") => Ok(Format::Html),
        Some("pdf") => Ok(Format::Pdf),
        _ if image_media(file).is_some() => Ok(Format::Image),
        _ => Err(format!(
            "{file} is not Markdown (.md), HTML (.html), a PDF (.pdf) or an image (.png, .jpg, .gif, .webp, .svg); publish one of those"
        )),
    }
}

fn stem(file: &str) -> String {
    std::path::Path::new(file)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Document")
        .to_owned()
}

/// One line of plain text, at most `MAX_TITLE` characters.
fn clean_title(t: &str) -> String {
    let plain: String = t
        .chars()
        .filter(|c| !c.is_control() || c.is_whitespace())
        .collect();
    plain
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_TITLE)
        .collect()
}

/// The document's own title: Markdown's first heading, HTML's `<title>`
/// or first `<h1>`.
fn title_in(format: Format, content: &str) -> Option<String> {
    let t = match format {
        Format::Image | Format::Pdf => return None,
        Format::Markdown => content.lines().find_map(|l| {
            let h = l.trim_start_matches('#');
            (h.len() < l.len() && l.len() - h.len() <= 6 && h.starts_with(' '))
                .then(|| h.trim_end_matches('#').to_owned())
        })?,
        Format::Html => {
            let lower = content.to_ascii_lowercase();
            let inner = |tag: &str| {
                let open = lower.find(&format!("<{tag}"))?;
                let start = open + lower[open..].find('>')? + 1;
                let end = start + lower[start..].find(&format!("</{tag}"))?;
                Some(text_of(&content[start..end]))
            };
            inner("title")
                .filter(|t| !t.trim().is_empty())
                .or_else(|| inner("h1"))?
        }
    };
    Some(clean_title(&t)).filter(|t| !t.is_empty())
}

/// An HTML fragment's text: tags dropped, the common entities decoded. A
/// title is only ever shown as text.
fn text_of(html: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            c if !in_tag => out.push(c),
            _ => {}
        }
    }
    [
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&#39;", "'"),
        ("&nbsp;", " "),
        ("&amp;", "&"),
    ]
    .iter()
    .fold(out, |s, (e, c)| s.replace(e, c))
}

/// Where an HTML document's own image `path` points once sanitised: an
/// address that never loads, which the app replaces with the file's own
/// (`web/src/artifact-files.ts`).
pub const FILE_MARK: &str = "https://dine-file.invalid/";

/// An agent's HTML as safe to put inside the app's own page: text,
/// structure, tables, links and images only. Nothing that runs script,
/// loads another document, sends a form, or fetches anything but an image
/// over https, one inline, or one of `files` (pointed at `FILE_MARK`); no
/// element whose content could re-parse into something else (inline SVG,
/// MathML, templates); no ids or classes that could reach the app's own;
/// and styles limited to how text is set. An SVG is only ever an image,
/// which runs no script.
pub fn sanitize_html(html: &str, files: &[File]) -> String {
    let files: Vec<String> = files.iter().map(|f| f.path.clone()).collect();
    let mut b = policy();
    b.url_schemes(["http", "https", "mailto", "data"].into())
        // A relative address reaches the filter below, which keeps only an
        // image's that names one of `files`; any other is dropped after it.
        .url_relative(ammonia::UrlRelative::Custom(Box::new(drop_relative)))
        .attribute_filter(move |element, attribute, value| {
            let v = value.trim_start().to_ascii_lowercase();
            if v.starts_with(FILE_MARK) {
                return None;
            }
            let keep = match (element, attribute) {
                ("a", "href") => link_kept(value),
                ("img", "src") => {
                    if let Ref::File(path) = local_ref(value)
                        && files.contains(&path)
                    {
                        return Some(format!("{FILE_MARK}{}", path_in_url(&path)).into());
                    }
                    v.starts_with("https:") || v.starts_with("data:image/")
                }
                _ => true,
            };
            keep.then(|| value.into())
        });
    b.clean(html).to_string()
}

fn drop_relative(_: &str) -> Option<std::borrow::Cow<'_, str>> {
    None
}

/// What `sanitize_html` keeps of every document: the tags, the attributes
/// and the styles, before the addresses are filtered.
fn policy<'a>() -> ammonia::Builder<'a> {
    let mut b = ammonia::Builder::default();
    b.rm_tags(["area", "map"])
        .add_tags(["tfoot"])
        .add_clean_content_tags([
            "title", "noscript", "template", "iframe", "object", "svg", "math", "textarea",
            "select", "head",
        ])
        .link_rel(Some("noopener noreferrer"))
        .set_tag_attribute_value("a", "target", "_blank")
        .add_generic_attributes(["style"])
        .filter_style_properties(
            [
                "text-align",
                "font-weight",
                "font-style",
                "text-decoration",
                "vertical-align",
                "white-space",
            ]
            .into(),
        );
    b
}

/// Whether a link to `href` keeps its address: only a web or mail address
/// does, never one that runs script, holds a document (`data:`) or names
/// a file beside the document.
fn link_kept(href: &str) -> bool {
    let v = href.trim_start().to_ascii_lowercase();
    !v.starts_with(FILE_MARK)
        && ["https:", "http:", "mailto:"]
            .iter()
            .any(|s| v.starts_with(s))
}

/// The longest address `removed_links` names whole.
const SHOWN_ADDRESS: usize = 60;

/// The addresses of `html`'s links that `sanitize_html` removes, each once,
/// in the document's order, cut short past `SHOWN_ADDRESS` characters: the
/// link's text then shows as plain text. The same tags are read as there,
/// but every address reaches the filter, whatever its scheme.
pub fn removed_links(html: &str) -> Vec<String> {
    let lower = html.to_ascii_lowercase();
    let schemes: std::collections::HashSet<&str> = lower
        .split(|c: char| !(c.is_ascii_alphanumeric() || "+.-:".contains(c)))
        .filter_map(|w| w.split_once(':').map(|(s, _)| s))
        .filter(|s| s.starts_with(|c: char| c.is_ascii_alphabetic()))
        .collect();
    let found = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let noted = found.clone();
    let mut b = policy();
    b.url_schemes(schemes)
        .url_relative(ammonia::UrlRelative::PassThrough)
        .attribute_filter(move |element, attribute, value| {
            if (element, attribute) == ("a", "href") && !link_kept(value) {
                let mut shown: String = value.trim().chars().take(SHOWN_ADDRESS).collect();
                if value.trim().chars().count() > SHOWN_ADDRESS {
                    shown.push_str("...");
                }
                let mut found = noted.lock().unwrap();
                if !found.contains(&shown) {
                    found.push(shown);
                }
            }
            Some(value.into())
        });
    let _ = b.clean(html);
    std::mem::take(&mut *found.lock().unwrap())
}

/// A file's path as the path of an address: every byte but letters,
/// digits, `-._~` and `/` percent-encoded.
pub fn path_in_url(path: &str) -> String {
    path.bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn missing() -> String {
    "no such document".into()
}

/// Ids are this machine's own: 16 lowercase hex characters, never a path.
fn valid_id(id: &str) -> bool {
    id.len() == 16 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
