//! Read-only archive mounts: an immutable header index and on-demand content streams.
//!
//! Nothing is unpacked beside the archive. Members that cannot be represented safely
//! never reach the panels: links and special files are listed as `Kind::Unsupported`,
//! unsafe or conflicting names are hidden and only counted.
mod gzip;
mod rar;
mod sevenz;
mod tar;
mod zip;
use crate::{
    util::lock,
    vfs::{self, *},
};
use anyhow::{Result, ensure};
use std::{
    collections::BTreeMap,
    sync::{Mutex, atomic::AtomicU64},
};

const MAX_ENTRIES: usize = 1_000_000;
const MAX_NESTING: usize = 8;
// ZIP containers keep their application-specific names, but share one driver.
const ZIP_EXTENSIONS: &[&str] = &[
    "zip", "jar", "war", "ear", "docx", "docm", "dotx", "dotm", "xlsx", "xlsm", "xltx", "xltm",
    "xlsb", "xlam", "pptx", "pptm", "potx", "potm", "ppsx", "ppsm", "ppam", "sldx", "sldm", "vsdx",
    "vsdm", "vssx", "vssm", "vstx", "vstm", "thmx",
];

/// One entry as the container stores it. `index` identifies it even if names repeat.
struct Member {
    index: usize,
    name: String,
    metadata: Metadata,
    /// Content may need a password, so it is checked completely before any is released.
    encrypted: bool,
}
trait Driver: Send + Sync {
    /// Report every entry in archive order without decoding file contents.
    fn list(
        &self,
        source: &VfsPath,
        password: Option<&str>,
        ctx: &Context,
        add: &mut dyn FnMut(Member) -> Result<()>,
    ) -> Result<()>;
    /// Decode the members `out` wants in one pass, in archive order.
    fn read(
        &self,
        source: &VfsPath,
        password: Option<&str>,
        ctx: &Context,
        out: &mut Output,
    ) -> Result<()>;
}
fn driver(path: &Path) -> Option<&'static dyn Driver> {
    let name = path.file_name()?.to_string_lossy().to_lowercase();
    let (stem, extension) = name.rsplit_once('.')?;
    Some(match extension {
        "7z" => &sevenz::SevenZip,
        "rar" => &rar::Rar,
        "tar" | "tgz" => &tar::Tar,
        "gz" if stem.ends_with(".tar") => &tar::Tar,
        "gz" => &gzip::Gzip,
        e if ZIP_EXTENSIONS.contains(&e) => &zip::Zip,
        _ => return None,
    })
}
pub fn supported(path: &VfsPath) -> bool {
    driver(&path.path).is_some()
}
/// The relative path to list a member under, or an error if extracting it could escape
/// the destination on this platform.
pub fn safe_path(name: &str) -> Result<PathBuf> {
    let drive = name.as_bytes().get(1) == Some(&b':')
        && name.as_bytes()[0].is_ascii_alphabetic()
        && matches!(name.as_bytes().get(2), None | Some(b'/'));
    let path = Path::new(name);
    ensure!(
        !name.contains(['\\', '\0'])
            && !name.starts_with('/')
            && !drive
            && !(cfg!(windows) && name.contains(':'))
            && path
                .components()
                .all(|c| matches!(c, Component::Normal(_) | Component::CurDir)),
        "Unsafe archive path: {name}"
    );
    Ok(path
        .components()
        .filter(|c| matches!(c, Component::Normal(_)))
        .collect())
}
/// Classify Unix mode bits; formats without them report zero.
fn unix_kind(mode: u32, directory: bool) -> Kind {
    match mode & 0o170000 {
        0 | 0o100000 | 0o040000 if directory => Kind::Directory,
        0 | 0o100000 => Kind::File,
        0o040000 => Kind::Directory,
        _ => Kind::Unsupported,
    }
}

/// Destination of one decoding pass, shared with decoders that need owned writers.
/// Bytes written while no wanted member is active are discarded.
#[derive(Clone)]
struct Output {
    target: Target,
    ctx: Context,
    state: Arc<Mutex<OutputState>>,
}
#[derive(Clone)]
enum Target {
    /// Decode and verify only.
    Check,
    Stream(StreamWriter),
    Batch(BatchWriter),
}
struct OutputState {
    wanted: BTreeMap<usize, PathBuf>,
    active: Option<usize>,
}
impl Output {
    fn new(target: Target, wanted: BTreeMap<usize, PathBuf>, ctx: &Context) -> Self {
        Self {
            target,
            ctx: ctx.clone(),
            state: Arc::new(Mutex::new(OutputState {
                wanted,
                active: None,
            })),
        }
    }
    fn wanted(&self) -> Vec<usize> {
        lock(&self.state).wanted.keys().copied().collect()
    }
    fn is_done(&self) -> bool {
        lock(&self.state).wanted.is_empty()
    }
    /// Direct the following bytes to this member if it is wanted.
    fn begin(&mut self, index: usize) -> io::Result<bool> {
        let mut state = lock(&self.state);
        let Some(path) = state.wanted.get(&index).cloned() else {
            return Ok(false);
        };
        state.active = Some(index);
        drop(state);
        if let Target::Batch(batch) = &self.target {
            batch.start(path)?;
        }
        Ok(true)
    }
    /// The active member decoded completely and passed the container's checks.
    fn verified(&mut self) -> io::Result<()> {
        let mut state = lock(&self.state);
        let Some(index) = state.active.take() else {
            return Ok(());
        };
        if let Target::Batch(batch) = &self.target {
            batch.end()?;
        }
        state.wanted.remove(&index);
        Ok(())
    }
}
impl Write for Output {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.ctx.check().map_err(io::Error::other)?;
        if lock(&self.state).active.is_none() {
            return Ok(b.len());
        }
        match &mut self.target {
            Target::Check => Ok(b.len()),
            Target::Stream(pipe) => pipe.write(b),
            Target::Batch(batch) => batch.write(b),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Clone)]
struct Entry {
    metadata: Metadata,
    /// None for directories implied by their children.
    member: Option<usize>,
    encrypted: bool,
}
impl Entry {
    fn directory() -> Self {
        Self {
            metadata: Metadata::directory(),
            member: None,
            encrypted: false,
        }
    }
}
#[derive(Default)]
struct Index {
    entries: BTreeMap<PathBuf, Entry>,
    children: BTreeMap<PathBuf, Vec<PathBuf>>,
    hidden: usize,
}
impl Index {
    fn new() -> Self {
        Self {
            entries: BTreeMap::from([(PathBuf::new(), Entry::directory())]),
            ..Default::default()
        }
    }
    /// Later entries replace earlier ones, as extracting in order would. An entry that
    /// would need one path to be both a file and a directory is hidden.
    fn add(&mut self, member: Member) {
        let directory = member.metadata.kind == Kind::Directory;
        let Ok(path) = safe_path(&member.name) else {
            self.hidden += 1;
            return;
        };
        if path.as_os_str().is_empty() {
            self.hidden += usize::from(!directory);
            return;
        }
        let is_directory = |e: &Entry| e.metadata.kind == Kind::Directory;
        if self
            .entries
            .get(&path)
            .is_some_and(|old| is_directory(old) != directory)
            || path
                .ancestors()
                .skip(1)
                .any(|p| self.entries.get(p).is_some_and(|e| !is_directory(e)))
        {
            self.hidden += 1;
            return;
        }
        for parent in path.ancestors().skip(1) {
            if self.entries.contains_key(parent) {
                break;
            }
            self.entries.insert(parent.to_owned(), Entry::directory());
        }
        self.entries.insert(
            path,
            Entry {
                metadata: member.metadata,
                member: Some(member.index),
                encrypted: member.encrypted,
            },
        );
    }
    fn finish(mut self) -> Self {
        for path in self.entries.keys() {
            if let Some(parent) = path.parent() {
                self.children
                    .entry(parent.to_owned())
                    .or_default()
                    .push(path.clone());
            }
        }
        self
    }
}
struct Archive {
    id: String,
    source: VfsPath,
    stamp: Metadata,
    driver: &'static dyn Driver,
    index: Index,
    password: Arc<Mutex<Option<Secret>>>,
}
static SESSION: AtomicU64 = AtomicU64::new(1);

/// Decoders report password problems in their own ways; drivers with typed errors
/// mark them with this one.
#[derive(Debug)]
struct PasswordRejected(String);
impl fmt::Display for PasswordRejected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}
impl std::error::Error for PasswordRejected {}
/// Run `attempt` until it succeeds or fails for a reason other than the password.
fn with_password<T>(
    source: &VfsPath,
    ctx: &Context,
    password: &mut Option<Secret>,
    mut attempt: impl FnMut(Option<&str>) -> Result<T>,
) -> Result<T> {
    loop {
        match attempt(password.as_deref().map(|s| s.as_str())) {
            Err(e) if e.downcast_ref::<PasswordRejected>().is_some() => {
                *password = Some(ctx.password(&source.display(), password.is_some())?);
            }
            result => return result,
        }
    }
}
/// Allow cancellation during a parser's header reads as well as between entries.
struct CheckedReader {
    inner: Box<dyn ReadSeek>,
    ctx: Context,
}
impl Read for CheckedReader {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.ctx.check().map_err(io::Error::other)?;
        self.inner.read(b)
    }
}
impl Seek for CheckedReader {
    fn seek(&mut self, p: io::SeekFrom) -> io::Result<u64> {
        self.ctx.check().map_err(io::Error::other)?;
        self.inner.seek(p)
    }
}
fn seek_source(source: &VfsPath, ctx: &Context) -> Result<Box<dyn ReadSeek>> {
    Ok(Box::new(CheckedReader {
        inner: source.fs.open_seek(&source.path, ctx)?,
        ctx: ctx.clone(),
    }))
}
pub fn open(source: VfsPath, ctx: &Context, progress: impl Fn(u64)) -> Result<VfsPath> {
    ensure!(
        source.fs.backing_resources().len() < MAX_NESTING,
        "Nested archives are limited to {MAX_NESTING} levels"
    );
    let driver =
        driver(&source.path).ok_or_else(|| anyhow::anyhow!("Not a supported archive: {source}"))?;
    let stamp = source.metadata(true, ctx)?;
    let mut password = None;
    let index = with_password(&source, ctx, &mut password, |key| {
        let mut index = Index::new();
        let mut count = 0;
        driver.list(&source, key, ctx, &mut |member| {
            ctx.check()?;
            count += 1;
            ensure!(
                count <= MAX_ENTRIES,
                "Archive has too many entries (limit {MAX_ENTRIES})"
            );
            index.add(member);
            progress(count as u64);
            Ok(())
        })?;
        Ok(index)
    })?;
    Ok(VfsPath::new(
        Arc::new(Archive {
            id: format!("archive:{}", SESSION.fetch_add(1, Ordering::Relaxed)),
            source,
            stamp,
            driver,
            index: index.finish(),
            password: Arc::new(Mutex::new(password)),
        }),
        PathBuf::new(),
    ))
}
impl Archive {
    fn entry(&self, p: &Path) -> Result<&Entry> {
        self.index
            .entries
            .get(p)
            .ok_or_else(|| anyhow::anyhow!("Archive entry not found"))
    }
    fn file(&self, p: &Path) -> Result<(usize, bool)> {
        let entry = self.entry(p)?;
        match (entry.metadata.kind, entry.member) {
            (Kind::File, Some(member)) => Ok((member, entry.encrypted)),
            (Kind::Unsupported, _) => {
                bail!("Links and special files inside archives are not supported")
            }
            _ => bail!("Only regular archive files can be read"),
        }
    }
    fn check_unchanged(&self, ctx: &Context) -> Result<()> {
        let stamp = self.source.metadata(true, ctx)?;
        ensure!(
            stamp.size == self.stamp.size && stamp.modified == self.stamp.modified,
            "Archive changed; leave and reopen it"
        );
        Ok(())
    }
}
fn ensure_found(out: &Output) -> Result<()> {
    ensure!(out.is_done(), "Archive member disappeared");
    Ok(())
}
impl FileSystem for Archive {
    fn id(&self) -> &str {
        &self.id
    }
    fn label(&self, p: &Path) -> String {
        format!("{}!/{}", self.source.display(), p.display())
    }
    fn normalize_path(&self, path: &Path) -> PathBuf {
        vfs::normalize(path)
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            seek: true,
            batch: true,
            ..Default::default()
        }
    }
    fn notice(&self) -> Option<String> {
        let n = self.index.hidden;
        (n > 0).then(|| format!("{n} archive entries with unsafe or conflicting names are hidden"))
    }
    fn metadata(&self, p: &Path, _: bool, ctx: &Context) -> Result<Metadata> {
        ctx.check()?;
        Ok(self.entry(p)?.metadata.clone())
    }
    fn read_dir(&self, p: &Path, ctx: &Context) -> Result<Vec<DirEntry>> {
        ensure!(
            self.metadata(p, false, ctx)?.kind == Kind::Directory,
            "Not a directory"
        );
        self.index
            .children
            .get(p)
            .into_iter()
            .flatten()
            .map(|path| {
                ctx.check()?;
                Ok(DirEntry {
                    name: path.file_name().unwrap().to_owned(),
                    metadata: self.index.entries[path].metadata.clone(),
                })
            })
            .collect()
    }
    fn open_seek(&self, p: &Path, ctx: &Context) -> Result<Box<dyn ReadSeek>> {
        let size = self.metadata(p, false, ctx)?.size;
        Ok(Box::new(cache::SeekCache::new(
            self.open_read(p, ctx)?,
            size,
            ctx.clone(),
        )?))
    }
    fn open_read(&self, p: &Path, ctx: &Context) -> Result<Box<dyn Read + Send>> {
        let (member, encrypted) = self.file(p)?;
        self.check_unchanged(ctx)?;
        let wanted = BTreeMap::from([(member, p.to_owned())]);
        let source = self.source.clone();
        let driver = self.driver;
        let password = self.password.clone();
        Ok(stream(ctx.clone(), move |pipe, ctx| {
            let mut key = lock(&password).clone();
            if encrypted {
                // A wrong password may only show up at the end. A complete check first keeps
                // garbage away from readers, which cannot take bytes back.
                with_password(&source, ctx, &mut key, |key| {
                    let mut out = Output::new(Target::Check, wanted.clone(), ctx);
                    driver.read(&source, key, ctx, &mut out)?;
                    ensure_found(&out)
                })?;
                *lock(&password) = key.clone();
            }
            let mut out = Output::new(Target::Stream(pipe), wanted, ctx);
            let key = key.as_deref().map(|s| s.as_str());
            driver.read(&source, key, ctx, &mut out)?;
            ensure_found(&out)
        }))
    }
    fn open_many(&self, paths: Vec<PathBuf>, ctx: &Context) -> Result<BatchReader> {
        self.check_unchanged(ctx)?;
        let mut encrypted = false;
        let mut wanted = BTreeMap::new();
        for path in paths {
            let (member, protected) = self.file(&path)?;
            encrypted |= protected;
            wanted.insert(member, path);
        }
        let source = self.source.clone();
        let driver = self.driver;
        let password = self.password.clone();
        Ok(BatchReader::spawn(ctx.clone(), move |batch, ctx| {
            let mut key = lock(&password).clone();
            // Members are marked complete only once verified. After a rejected password the
            // next attempt restarts with the member that failed; the reader discards it.
            let mut out = Output::new(Target::Batch(batch), wanted, ctx);
            with_password(&source, ctx, &mut key, |key| {
                lock(&out.state).active = None;
                driver.read(&source, key, ctx, &mut out)?;
                ensure_found(&out)
            })?;
            if encrypted {
                *lock(&password) = key;
            }
            Ok(())
        }))
    }
    fn mount_parent(&self) -> Option<VfsPath> {
        self.source.parent()
    }
    fn backing_resources(&self) -> Vec<VfsPath> {
        let mut paths = vec![self.source.clone()];
        paths.extend(self.source.fs.backing_resources());
        paths
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    /// Counts passes and rejects every password but the last, midway through a member.
    static PASSES: AtomicUsize = AtomicUsize::new(0);
    struct Counting;
    impl Driver for Counting {
        fn list(
            &self,
            _: &VfsPath,
            _: Option<&str>,
            _: &Context,
            add: &mut dyn FnMut(Member) -> Result<()>,
        ) -> Result<()> {
            for index in 0..4 {
                add(Member {
                    index,
                    name: format!("folder/{index}"),
                    metadata: Metadata {
                        kind: Kind::File,
                        ..Metadata::directory()
                    },
                    encrypted: true,
                })?;
            }
            Ok(())
        }
        fn read(
            &self,
            _: &VfsPath,
            password: Option<&str>,
            _: &Context,
            out: &mut Output,
        ) -> Result<()> {
            PASSES.fetch_add(1, Ordering::Relaxed);
            for index in 0..4 {
                if out.begin(index)? {
                    write!(out, "content ")?;
                    if index == 2 && password != Some("right") {
                        return Err(PasswordRejected("rejected".into()).into());
                    }
                    write!(out, "{index}")?;
                    out.verified()?;
                }
            }
            Ok(())
        }
    }
    #[test]
    fn many_files_use_one_pass_and_a_rejected_password_restarts_only_unfinished_ones() {
        let dir = tempfile::tempdir().unwrap();
        let source: VfsPath = dir.path().into();
        let ctx = Context::default();
        let mut index = Index::new();
        Counting
            .list(&source, None, &ctx, &mut |m| {
                index.add(m);
                Ok(())
            })
            .unwrap();
        let archive = Archive {
            id: "test".into(),
            stamp: source.metadata(true, &ctx).unwrap(),
            source,
            driver: &Counting,
            index: index.finish(),
            password: Arc::new(Mutex::new(Some(Secret::new("right".into())))),
        };
        let paths = || {
            (0..4)
                .map(|n| PathBuf::from(format!("folder/{n}")))
                .collect()
        };
        let collect = |ctx: &Context| {
            let mut batch = archive.open_many(paths(), ctx).unwrap();
            let (mut files, mut restarts) = (vec![], 0);
            while let Some(path) = batch.next_file().unwrap() {
                let mut text = String::new();
                match batch.read_to_string(&mut text) {
                    Ok(_) => files.push((path, text)),
                    Err(_) if batch.restarting() => restarts += 1,
                    Err(e) => panic!("{e}"),
                }
            }
            (files, restarts)
        };
        let expected: Vec<_> = (0..4)
            .map(|n| (PathBuf::from(format!("folder/{n}")), format!("content {n}")))
            .collect();
        assert_eq!(collect(&ctx), (expected.clone(), 0));
        assert_eq!(PASSES.swap(0, Ordering::Relaxed), 1);

        *lock(&archive.password) = None;
        let (auth, requests) = mpsc::channel::<AuthRequest>();
        let replies = std::thread::spawn(move || {
            for password in ["wrong", "right"] {
                let request = requests.recv().unwrap();
                let _ = request.reply.send(Some(Secret::new(password.into())));
            }
        });
        let ctx = Context {
            auth: Some(auth),
            ..Default::default()
        };
        assert_eq!(collect(&ctx), (expected, 2));
        assert_eq!(PASSES.load(Ordering::Relaxed), 3);
        replies.join().unwrap();
        assert_eq!(lock(&archive.password).as_ref().unwrap().as_str(), "right");
    }
    #[test]
    fn conflicting_and_unsafe_names_are_hidden_and_duplicates_use_the_last_entry() {
        let mut index = Index::new();
        for (n, (name, kind)) in [
            ("a", Kind::File),
            ("a/b", Kind::File),
            ("../up", Kind::File),
            ("/abs", Kind::File),
            ("dir/", Kind::Directory),
            ("dir/x", Kind::File),
            ("./dir/x", Kind::File),
            ("dir", Kind::File),
            ("./", Kind::Directory),
            ("link", Kind::Unsupported),
            ("link/escape", Kind::File),
        ]
        .into_iter()
        .enumerate()
        {
            index.add(Member {
                index: n,
                name: name.into(),
                metadata: Metadata {
                    kind,
                    ..Metadata::directory()
                },
                encrypted: false,
            });
        }
        assert_eq!(index.hidden, 5);
        // Compare paths, not strings: Windows joins with a backslash.
        let names: Vec<_> = index.entries.keys().map(|p| p.as_path()).collect();
        assert_eq!(names, ["", "a", "dir", "dir/x", "link"].map(Path::new));
        assert_eq!(index.entries[Path::new("dir/x")].member, Some(6));
    }
}
