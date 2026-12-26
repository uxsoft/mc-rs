//! Contract tests use an independent provider with no operating-system paths.
use anyhow::{Result, bail};
use mc::{
    archives,
    jobs::{self, Operation},
    vfs::*,
};
use std::{
    collections::BTreeMap,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
#[derive(Clone, Default)]
struct Memory {
    files: Arc<Mutex<BTreeMap<PathBuf, Vec<u8>>>>,
    reads: Arc<AtomicUsize>,
    id: std::sync::OnceLock<String>,
}
struct Output {
    fs: Memory,
    path: PathBuf,
    bytes: Vec<u8>,
}
impl Write for Output {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.bytes.extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl WriteHandle for Output {
    fn commit(self: Box<Self>, _: &Metadata) -> Result<()> {
        self.fs.files.lock().unwrap().insert(self.path, self.bytes);
        Ok(())
    }
}
impl FileSystem for Memory {
    fn id(&self) -> &str {
        self.id
            .get_or_init(|| format!("memory:{:p}", Arc::as_ptr(&self.files)))
    }
    fn label(&self, p: &Path) -> String {
        format!("memory:///{p}", p = p.display())
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            write: true,
            seek: true,
            ..Default::default()
        }
    }
    fn metadata(&self, p: &Path, _: bool, _: &Context) -> Result<Metadata> {
        if p.as_os_str().is_empty() {
            return Ok(Metadata::directory());
        }
        let f = self.files.lock().unwrap();
        let Some(b) = f.get(p) else {
            bail!("Missing member");
        };
        Ok(Metadata {
            kind: Kind::File,
            size: b.len() as u64,
            modified: std::time::SystemTime::UNIX_EPOCH,
            permissions: None,
        })
    }
    fn read_dir(&self, _: &Path, _: &Context) -> Result<Vec<DirEntry>> {
        Ok(self
            .files
            .lock()
            .unwrap()
            .iter()
            .map(|(p, b)| DirEntry {
                name: p.as_os_str().to_owned(),
                metadata: Metadata {
                    kind: Kind::File,
                    size: b.len() as u64,
                    modified: std::time::SystemTime::UNIX_EPOCH,
                    permissions: None,
                },
            })
            .collect())
    }
    fn open_read(&self, p: &Path, _: &Context) -> Result<Box<dyn Read + Send>> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        Ok(Box::new(io::Cursor::new(
            self.files.lock().unwrap()[p].clone(),
        )))
    }
    fn open_seek(&self, p: &Path, _: &Context) -> Result<Box<dyn ReadSeek>> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        Ok(Box::new(io::Cursor::new(
            self.files.lock().unwrap()[p].clone(),
        )))
    }
    fn create(&self, p: &Path, _: bool, _: &Context) -> Result<Box<dyn WriteHandle>> {
        Ok(Box::new(Output {
            fs: self.clone(),
            path: p.to_owned(),
            bytes: vec![],
        }))
    }
}
fn wait(job: &jobs::Job) {
    let until = Instant::now() + Duration::from_secs(3);
    loop {
        let p = job.progress.lock().unwrap();
        if p.done {
            assert!(p.error.is_none(), "{:?}", p.error);
            return;
        }
        drop(p);
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(5));
    }
}
#[test]
fn panels_and_jobs_work_between_arbitrary_providers() {
    let source = Arc::new(Memory::default());
    source
        .files
        .lock()
        .unwrap()
        .insert("hello".into(), b"vfs data".to_vec());
    let dest = Arc::new(Memory::default());
    let root = VfsPath::new(source.clone(), PathBuf::new());
    let target = VfsPath::new(dest.clone(), PathBuf::new());
    assert_ne!(root, target);
    assert!(!jobs::overlaps(
        std::slice::from_ref(&root),
        std::slice::from_ref(&target)
    ));
    let mut panel = mc::panel::Panel::new(root.clone());
    let until = Instant::now() + Duration::from_secs(3);
    while panel.loading {
        panel.poll();
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(panel.entries[0].name, "hello");
    assert_eq!(
        source.reads.load(Ordering::Relaxed),
        0,
        "listing must not open files"
    );
    wait(&jobs::start(
        Operation::Copy,
        vec![root.join("hello")],
        target,
        Context::default(),
    ));
    assert_eq!(dest.files.lock().unwrap()[Path::new("hello")], b"vfs data");
}
#[test]
fn archive_can_mount_over_a_seekable_nonlocal_provider() {
    let source = Arc::new(Memory::default());
    let mut zip = zip::ZipWriter::new(io::Cursor::new(vec![]));
    zip.start_file("hello", zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(b"virtual archive").unwrap();
    let data = zip.finish().unwrap().into_inner();
    for name in [
        "files.zip",
        "app.JAR",
        "document.DOCX",
        "slides.pptx",
        "workbook.xlsx",
    ] {
        source
            .files
            .lock()
            .unwrap()
            .insert(name.into(), data.clone());
        let path = VfsPath::new(source.clone(), PathBuf::from(name));
        assert!(archives::supported(&path));
        let root = archives::open(path.clone(), &Context::default(), |_| {}).unwrap();
        assert_eq!(root.parent().unwrap(), path.parent().unwrap());
        assert!(root.local_path().is_none());
        let file = root.join("hello");
        let mut reader = file.fs.open_read(&file.path, &Context::default()).unwrap();
        drop(root);
        drop(file);
        let mut bytes = vec![];
        reader.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"virtual archive");
    }
}
#[test]
fn copying_a_folder_out_of_a_compressed_archive_decodes_it_once() {
    let source = Arc::new(Memory::default());
    let encoder = flate2::write::GzEncoder::new(vec![], flate2::Compression::fast());
    let mut tar = tar::Builder::new(encoder);
    for n in 0..50 {
        let data = format!("content {n}").repeat(1000);
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_mtime(1_600_000_000);
        tar.append_data(&mut header, format!("folder/{n}"), data.as_bytes())
            .unwrap();
    }
    let data = tar.into_inner().unwrap().finish().unwrap();
    source
        .files
        .lock()
        .unwrap()
        .insert("many.tar.gz".into(), data);
    let path = VfsPath::new(source.clone(), "many.tar.gz".into());
    let root = archives::open(path, &Context::default(), |_| {}).unwrap();
    let dir = tempfile::tempdir().unwrap();
    source.reads.store(0, Ordering::Relaxed);
    wait(&jobs::start(
        Operation::Copy,
        vec![root.join("folder")],
        dir.path().into(),
        Context::default(),
    ));
    assert_eq!(source.reads.load(Ordering::Relaxed), 1);
    for n in 0..50 {
        let path = dir.path().join(format!("folder/{n}"));
        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            format!("content {n}").repeat(1000)
        );
    }
}
#[test]
fn a_panicking_provider_fails_the_job_and_the_listing_instead_of_hanging() {
    struct Broken;
    impl FileSystem for Broken {
        fn id(&self) -> &str {
            "broken"
        }
        fn label(&self, _: &Path) -> String {
            "broken".into()
        }
        fn metadata(&self, _: &Path, _: bool, _: &Context) -> Result<Metadata> {
            panic!("malformed input")
        }
        fn read_dir(&self, _: &Path, _: &Context) -> Result<Vec<DirEntry>> {
            panic!("malformed listing")
        }
        fn open_read(&self, _: &Path, _: &Context) -> Result<Box<dyn Read + Send>> {
            unreachable!()
        }
    }
    let source = VfsPath::new(Arc::new(Broken), "item".into());
    let dir = tempfile::tempdir().unwrap();
    let job = jobs::start(
        Operation::Copy,
        vec![source.clone()],
        dir.path().into(),
        Context::default(),
    );
    let mut panel = mc::panel::Panel::new(source);
    let until = Instant::now() + Duration::from_secs(5);
    while !job.progress.lock().unwrap().done || panel.is_busy() {
        panel.poll();
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(2));
    }
    let error = job.progress.lock().unwrap().error.clone().unwrap();
    assert!(error.contains("malformed input"), "{error}");
    assert!(panel.error.unwrap().contains("malformed listing"));
}
#[test]
fn dropping_a_bounded_stream_stops_its_producer() {
    let (done, rx) = std::sync::mpsc::channel();
    let reader = stream(Context::default(), move |mut writer, _| {
        while writer.write_all(&[1; 64 * 1024]).is_ok() {}
        let _ = done.send(());
        Ok(())
    });
    drop(reader);
    rx.recv_timeout(Duration::from_secs(2)).unwrap();
}
#[test]
fn cancellation_interrupts_password_wait() {
    let (tx, rx) = std::sync::mpsc::channel();
    let ctx = Context {
        auth: Some(tx),
        ..Default::default()
    };
    let cancel = ctx.cancel.clone();
    let thread = std::thread::spawn(move || ctx.password("test", false));
    let request = rx.recv_timeout(Duration::from_secs(2)).unwrap();
    cancel.store(true, Ordering::Relaxed);
    assert!(thread.join().unwrap().is_err());
    drop(request);
}

type Item = (PathBuf, Option<Vec<u8>>);
/// A server whose names may ignore letter case and whose listings may be out of date.
#[derive(Clone, Default)]
struct Server {
    /// Lookup key to displayed path and content; directories have none.
    items: Arc<Mutex<BTreeMap<PathBuf, Item>>>,
    ignore_case: bool,
    stale_sizes: bool,
}
impl Server {
    fn key(&self, p: &Path) -> PathBuf {
        if self.ignore_case {
            p.to_str().unwrap().to_lowercase().into()
        } else {
            p.to_owned()
        }
    }
    fn put(&self, p: &Path, content: Option<Vec<u8>>, replace: bool) -> Result<()> {
        let mut items = self.items.lock().unwrap();
        let old = items.get(&self.key(p)).map(|(name, _)| name.clone());
        // Like many servers, say only that it failed.
        anyhow::ensure!(old.is_none() || replace, "Failure");
        items.insert(self.key(p), (old.unwrap_or(p.to_owned()), content));
        Ok(())
    }
    fn text(&self, p: &str) -> String {
        let items = self.items.lock().unwrap();
        String::from_utf8(items[&self.key(p.as_ref())].1.clone().unwrap()).unwrap()
    }
}
fn meta_of(content: &Option<Vec<u8>>) -> Metadata {
    match content {
        None => Metadata::directory(),
        Some(b) => Metadata {
            kind: Kind::File,
            size: b.len() as u64,
            ..Metadata::directory()
        },
    }
}
struct Upload(Server, PathBuf, bool, Vec<u8>);
impl Write for Upload {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.3.write(b)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl WriteHandle for Upload {
    fn commit(self: Box<Self>, _: &Metadata) -> Result<()> {
        self.0.put(&self.1, Some(self.3), self.2)
    }
}
impl FileSystem for Server {
    fn id(&self) -> &str {
        if self.ignore_case {
            "insensitive"
        } else {
            "sensitive"
        }
    }
    fn label(&self, p: &Path) -> String {
        p.display().to_string()
    }
    fn is_remote(&self) -> bool {
        true
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            write: true,
            ..Default::default()
        }
    }
    fn metadata(&self, p: &Path, _: bool, _: &Context) -> Result<Metadata> {
        if p.as_os_str().is_empty() {
            return Ok(Metadata::directory());
        }
        match self.items.lock().unwrap().get(&self.key(p)) {
            Some((_, content)) => Ok(meta_of(content)),
            None => Err(io::Error::from(io::ErrorKind::NotFound).into()),
        }
    }
    fn read_dir(&self, p: &Path, _: &Context) -> Result<Vec<DirEntry>> {
        let items = self.items.lock().unwrap();
        let children = items.values().filter(|(path, _)| path.parent() == Some(p));
        Ok(children
            .map(|(path, content)| {
                let mut metadata = meta_of(content);
                if self.stale_sizes {
                    metadata.size /= 2;
                }
                DirEntry {
                    name: path.file_name().unwrap().to_owned(),
                    metadata,
                }
            })
            .collect())
    }
    fn open_read(&self, p: &Path, _: &Context) -> Result<Box<dyn Read + Send>> {
        let content = self.items.lock().unwrap()[&self.key(p)].1.clone();
        Ok(Box::new(io::Cursor::new(content.unwrap())))
    }
    fn create(&self, p: &Path, replace: bool, _: &Context) -> Result<Box<dyn WriteHandle>> {
        Ok(Box::new(Upload(
            self.clone(),
            p.to_owned(),
            replace,
            vec![],
        )))
    }
    fn mkdir(&self, p: &Path, _: &Context) -> Result<()> {
        self.put(p, None, false)
    }
    fn set_metadata(&self, _: &Path, _: &Metadata, _: &Context) -> Result<()> {
        Ok(())
    }
}
/// Run a job to its end, giving every conflict the same answer. Returns their paths.
fn answer(job: &jobs::Job, decision: jobs::Decision) -> (Vec<String>, Option<String>) {
    let until = Instant::now() + Duration::from_secs(10);
    let mut conflicts = vec![];
    loop {
        let mut p = job.progress.lock().unwrap();
        if let Some(c) = p.conflict.take() {
            conflicts.push(c.path.path.display().to_string());
            c.reply.send(decision).unwrap();
        }
        if p.done {
            return (conflicts, p.error.clone());
        }
        drop(p);
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(2));
    }
}
#[test]
fn a_file_that_changed_since_it_was_listed_is_copied_as_it_is_now() {
    let source = Server {
        stale_sizes: true,
        ..Default::default()
    };
    source.put("logs".as_ref(), None, false).unwrap();
    let content = Some(b"still growing".to_vec());
    source.put("logs/app.log".as_ref(), content, false).unwrap();
    let dir = tempfile::tempdir().unwrap();
    wait(&jobs::start(
        Operation::Copy,
        vec![VfsPath::new(Arc::new(source), "logs".into())],
        dir.path().into(),
        Context::default(),
    ));
    let copy = std::fs::read(dir.path().join("logs/app.log")).unwrap();
    assert_eq!(copy, b"still growing");
}
const CASES: [&str; 5] = ["README", "readme", "Foo/a", "foo/A", "foo/b"];
#[test]
fn names_differing_only_in_case_merge_or_ask_on_a_case_insensitive_destination() {
    let folder = Server::default();
    let mut tar = tar::Builder::new(vec![]);
    for dir in ["tree", "tree/Foo", "tree/foo"] {
        folder.put(dir.as_ref(), None, false).unwrap();
    }
    // The archive delivers `foo` first, although `Foo` is the directory that gets created.
    for name in CASES.iter().rev() {
        let path = format!("tree/{name}");
        let data = name.as_bytes().to_vec();
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        tar.append_data(&mut header, &path, data.as_slice())
            .unwrap();
        folder.put(path.as_ref(), Some(data), false).unwrap();
    }
    let archive = Memory::default();
    let data = tar.into_inner().unwrap();
    archive.files.lock().unwrap().insert("a.tar".into(), data);
    let archive = VfsPath::new(Arc::new(archive), "a.tar".into());
    let archive = archives::open(archive, &Context::default(), |_| {}).unwrap();
    let folder = VfsPath::new(Arc::new(folder), PathBuf::new());
    for (root, top_level) in [
        (&archive, false),
        (&archive, true),
        (&folder, false),
        (&folder, true),
    ] {
        for overwrite in [false, true] {
            let destination = Server {
                ignore_case: true,
                ..Default::default()
            };
            let tree = root.join("tree");
            let (sources, prefix) = if top_level {
                let names = ["Foo", "foo", "README", "readme"];
                (names.map(|n| tree.join(n)).to_vec(), "")
            } else {
                (vec![tree], "tree/")
            };
            let job = jobs::start(
                Operation::Copy,
                sources,
                VfsPath::new(Arc::new(destination.clone()), PathBuf::new()),
                Context::default(),
            );
            let decision = if overwrite {
                jobs::Decision::Overwrite
            } else {
                jobs::Decision::Skip
            };
            let (conflicts, error) = answer(&job, decision);
            assert_eq!(error, None);
            assert_eq!(conflicts.len(), 2, "{conflicts:?}");
            // Exactly one of each pair, depending on the order and the answer.
            let text = |p: &str| destination.text(&format!("{prefix}{p}"));
            assert!(["README", "readme"].contains(&&*text("readme")));
            assert!(["Foo/a", "foo/A"].contains(&&*text("foo/a")));
            assert_eq!(text("foo/b"), "foo/b");
        }
    }
}
#[test]
fn a_retry_leaves_out_archive_items_that_were_already_extracted() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.zip");
    let mut zip = zip::ZipWriter::new(io::Cursor::new(vec![]));
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    // The archive order differs from the order of the selection below.
    for (name, data) in [
        ("z/1", "one"),
        ("z/2", "two"),
        ("broken", "payload"),
        ("m", "last"),
    ] {
        zip.start_file(name, options).unwrap();
        zip.write_all(data.as_bytes()).unwrap();
    }
    let good = zip.finish().unwrap().into_inner();
    let mut bad = good.clone();
    let at = bad.windows(7).position(|w| w == b"payload").unwrap();
    bad[at] ^= 1; // Fails the checksum.
    std::fs::write(&path, bad).unwrap();
    let root = archives::open(path.clone().into(), &Context::default(), |_| {}).unwrap();
    let out = dir.path().join("out");
    std::fs::create_dir(&out).unwrap();
    let sources = ["broken", "m", "z"].map(|n| root.join(n)).to_vec();
    let job = jobs::start(
        Operation::Copy,
        sources.clone(),
        out.clone().into(),
        Context::default(),
    );
    let (_, error) = answer(&job, jobs::Decision::Cancel);
    assert!(error.is_some());
    assert_eq!(job.progress.lock().unwrap().completed.len(), 1);
    assert_eq!(job.remaining(), sources[..2]);
    assert_eq!(std::fs::read_to_string(out.join("z/2")).unwrap(), "two");
}
#[test]
fn a_skipped_file_may_be_delivered_again_after_a_rejected_password() {
    let mut zip = zip::ZipWriter::new(io::Cursor::new(vec![]));
    for (name, password) in [("README", "one"), ("readme", "two"), ("rest", "two")] {
        let options = zip::write::SimpleFileOptions::default()
            .with_aes_encryption(zip::AesMode::Aes256, password);
        zip.start_file(name, options).unwrap();
        zip.write_all(name.as_bytes()).unwrap();
    }
    let archive = Memory::default();
    let data = zip.finish().unwrap().into_inner();
    archive.files.lock().unwrap().insert("a.zip".into(), data);
    let (tx, rx) = std::sync::mpsc::channel::<AuthRequest>();
    std::thread::spawn(move || {
        for password in ["one", "two"] {
            let Ok(request) = rx.recv() else { return };
            let _ = request.reply.send(Some(Secret::new(password.into())));
        }
    });
    let ctx = Context {
        auth: Some(tx),
        ..Default::default()
    };
    let archive = VfsPath::new(Arc::new(archive), "a.zip".into());
    let root = archives::open(archive, &ctx, |_| {}).unwrap();
    let destination = Server {
        ignore_case: true,
        ..Default::default()
    };
    let job = jobs::start(
        Operation::Copy,
        ["README", "readme", "rest"].map(|n| root.join(n)).to_vec(),
        VfsPath::new(Arc::new(destination.clone()), PathBuf::new()),
        ctx,
    );
    let (conflicts, error) = answer(&job, jobs::Decision::Skip);
    assert_eq!((conflicts.len(), error), (1, None));
    assert_eq!(destination.text("readme"), "README");
    assert_eq!(destination.text("rest"), "rest");
}
