use crate::{
    task,
    util::lock,
    vfs::{Context as VfsContext, Kind, Metadata, VfsPath, copy_stream},
};
use anyhow::{Context, Result, bail};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    ffi::OsStr,
    io::Read,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Operation {
    Copy,
    Move,
    Rename,
    Trash,
    Delete,
    Mkdir,
}
#[derive(Clone, Copy, Debug)]
pub enum Decision {
    Overwrite,
    Skip,
    OverwriteAll,
    SkipAll,
    Cancel,
}
#[derive(Debug, PartialEq, Eq)]
enum TransferDecision {
    Create,
    Overwrite,
    Skip,
}
pub struct Conflict {
    pub path: VfsPath,
    pub reply: mpsc::Sender<Decision>,
}
#[derive(Default)]
pub struct Progress {
    pub bytes: u64,
    pub current_bytes: u64,
    pub current_total: Option<u64>,
    /// Positions in `Job::sources`. Archives deliver content in their own order, so these
    /// need not be the first ones.
    pub completed: BTreeSet<usize>,
    pub files: u64,
    /// Links and special files that the source can list but not provide.
    pub unsupported: u64,
    /// Items a move left behind because they appeared or changed after they were copied.
    pub kept: u64,
    pub current: String,
    pub done: bool,
    pub cancelled: bool,
    pub error: Option<String>,
    pub conflict: Option<Conflict>,
}
impl Progress {
    /// What a successful job did not do, if anything.
    pub fn notes(&self) -> Option<String> {
        let mut notes = vec![];
        if self.unsupported > 0 {
            notes.push(format!(
                "{} link(s) or special file(s) skipped",
                self.unsupported
            ));
        }
        if self.kept > 0 {
            notes.push(format!(
                "{} new or changed item(s) kept at the source",
                self.kept
            ));
        }
        (!notes.is_empty()).then(|| notes.join(" · "))
    }
}
pub struct Job {
    pub operation: Operation,
    pub sources: Vec<VfsPath>,
    pub destination: VfsPath,
    pub started: Instant,
    pub resources: Vec<VfsPath>,
    pub title: String,
    pub progress: Arc<Mutex<Progress>>,
    pub cancel: Arc<AtomicBool>,
    /// The UI has shown the outcome.
    pub reported: bool,
}
impl Job {
    /// Sources a retry still has to process.
    pub fn remaining(&self) -> Vec<VfsPath> {
        let completed = &lock(&self.progress).completed;
        let sources = self.sources.iter().enumerate();
        sources
            .filter(|(i, _)| !completed.contains(i))
            .map(|(_, source)| source.clone())
            .collect()
    }
    /// Let go of sessions and archive passwords once nothing can be retried.
    pub fn release(&mut self) {
        self.sources.clear();
        self.resources.clear();
        self.destination = PathBuf::new().into();
    }
}
/// A file whose content will arrive in one pass with others from the same provider.
struct Batched {
    to: VfsPath,
    metadata: Metadata,
    overwrite: bool,
    /// Another file of the batch may be written to the same place first.
    recheck: bool,
    source: usize,
}
/// What a source from a batch provider still needs before it counts as complete.
#[derive(Default)]
struct Waiting {
    files: usize,
    /// Directories whose times must be set after the batch wrote into them.
    directories: Vec<(VfsPath, Metadata)>,
}
/// What is known about a destination before looking at it.
#[derive(Clone, Copy)]
struct Place {
    /// This job just created the parent directory.
    new_parent: bool,
    /// Another source may end up here too, if the destination treats their names as equal.
    shared: bool,
}
impl Place {
    /// Nothing can be there, so asking the server would only cost time.
    fn vacant(self, to: &VfsPath) -> bool {
        self.new_parent && !self.shared && to.fs.is_remote()
    }
}
/// For each name, whether some filesystem could take it and another one for the same: they
/// may ignore letter case, trailing dots and spaces, or how accented letters are encoded.
fn colliding<'a>(names: impl Iterator<Item = Option<&'a OsStr>>) -> Vec<bool> {
    let names: Vec<_> = names
        .map(|name| {
            let name = name.unwrap_or_default().to_string_lossy();
            let name = name.trim_end_matches(['.', ' ']);
            name.to_uppercase().to_lowercase()
        })
        .collect();
    let combining =
        |c| matches!(c, '\u{300}'..='\u{36f}' | '\u{1100}'..='\u{11ff}' | '\u{3099}' | '\u{309a}');
    let decomposed = names.iter().any(|name| name.contains(combining));
    let mut count = HashMap::new();
    for name in &names {
        *count.entry(name).or_insert(0) += 1;
    }
    names
        .iter()
        .map(|name| count[name] > 1 || (decomposed && !name.is_ascii()))
        .collect()
}
struct Worker {
    progress: Arc<Mutex<Progress>>,
    ctx: VfsContext,
    policy: Option<Decision>,
    /// Everything copied so far, kept only for moves.
    copied: Option<HashMap<PathBuf, Metadata>>,
    batch: HashMap<PathBuf, Batched>,
    /// The source being walked, and batch sources with content still to come.
    source: usize,
    waiting: BTreeMap<usize, Waiting>,
}
fn lookup(path: &VfsPath, ctx: &VfsContext) -> Result<Option<Metadata>> {
    match path.metadata(false, ctx) {
        Ok(meta) => Ok(Some(meta)),
        Err(e)
            if !path.fs.is_remote()
                || e.downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}
impl Worker {
    fn check(&self) -> Result<()> {
        if self.ctx.cancel.load(Ordering::Relaxed) {
            bail!("Cancelled; completed items were kept");
        }
        Ok(())
    }
    fn overwrite(&mut self, path: &VfsPath) -> Result<TransferDecision> {
        self.check()?;
        match lookup(path, &self.ctx)? {
            None => return Ok(TransferDecision::Create),
            Some(m) if m.kind == Kind::Directory => {
                bail!("Cannot overwrite a directory with a file: {path}")
            }
            Some(_) => {}
        }
        let decision = if let Some(d) = self.policy {
            d
        } else {
            let (tx, rx) = mpsc::channel();
            lock(&self.progress).conflict = Some(Conflict {
                path: path.to_owned(),
                reply: tx,
            });
            loop {
                self.check()?;
                match rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(d) => break d,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(_) => bail!("Conflict dialog closed"),
                }
            }
        };
        match decision {
            Decision::OverwriteAll => {
                self.policy = Some(decision);
                Ok(TransferDecision::Overwrite)
            }
            Decision::Overwrite => Ok(TransferDecision::Overwrite),
            Decision::Skip | Decision::SkipAll => {
                if matches!(decision, Decision::SkipAll) {
                    self.policy = Some(decision);
                }
                Ok(TransferDecision::Skip)
            }
            Decision::Cancel => {
                self.ctx.cancel.store(true, Ordering::Relaxed);
                bail!("Cancelled")
            }
        }
    }
    /// Copy one item. Returns false if anything was skipped by choice.
    fn copy(
        &mut self,
        from: &VfsPath,
        meta: &Metadata,
        to: &VfsPath,
        place: Place,
    ) -> Result<bool> {
        self.check()?;
        lock(&self.progress).current = from.display();
        match meta.kind {
            Kind::Directory => return self.copy_directory(from, meta, to, place),
            Kind::Unsupported => {
                lock(&self.progress).unsupported += 1;
                return Ok(true);
            }
            Kind::Special => bail!("Unsupported special file: {from}"),
            Kind::File | Kind::Symlink => {}
        }
        let decision = if place.vacant(to) {
            TransferDecision::Create
        } else {
            self.overwrite(to)?
        };
        let overwrite = match decision {
            TransferDecision::Create => false,
            TransferDecision::Overwrite => true,
            TransferDecision::Skip => return Ok(false),
        };
        if meta.kind == Kind::Symlink {
            let target = from.fs.read_link(&from.path, &self.ctx)?;
            self.check()?;
            to.fs
                .symlink(&target, &to.path, from.is_dir(), overwrite, &self.ctx)?;
        } else if from.fs.capabilities().batch {
            let item = Batched {
                to: to.clone(),
                metadata: meta.clone(),
                overwrite,
                recheck: place.shared || !to.fs.is_remote(),
                source: self.source,
            };
            self.waiting.entry(self.source).or_default().files += 1;
            if let Some(old) = self.batch.insert(from.path.clone(), item)
                && let Some(waiting) = self.waiting.get_mut(&old.source)
            {
                waiting.files -= 1; // Overlapping sources: the later one delivers it.
            }
            return Ok(true);
        } else {
            // The listing may be old by now, for example for a log that is still growing.
            let (mut input, meta) = from.fs.open_listed(&from.path, meta, &self.ctx)?;
            self.transfer(&mut input, from, &meta, to, overwrite)?;
            self.finished(from, &meta);
            return Ok(true);
        }
        self.finished(from, meta);
        Ok(true)
    }
    fn copy_directory(
        &mut self,
        from: &VfsPath,
        meta: &Metadata,
        to: &VfsPath,
        place: Place,
    ) -> Result<bool> {
        let existing = if place.vacant(to) {
            None
        } else {
            lookup(to, &self.ctx)?
        };
        let created = existing.is_none();
        if let Some(existing) = existing {
            if existing.kind != Kind::Directory {
                bail!("Destination is not a plain directory: {to}");
            }
        } else {
            to.fs.mkdir(&to.path, &self.ctx)?;
        }
        let mut complete = true;
        let children = from.read_dir(&self.ctx)?;
        let shared = colliding(children.iter().map(|(child, _)| child.file_name()));
        for ((child, meta), shared) in children.into_iter().zip(shared) {
            let target = to.join(child.file_name().context("Unnamed directory entry")?);
            let place = Place {
                new_parent: created,
                shared: shared || place.shared,
            };
            complete &= self.copy(&child, &meta, &target, place)?;
        }
        if from.fs.capabilities().batch {
            let waiting = self.waiting.entry(self.source).or_default();
            waiting.directories.push((to.clone(), meta.clone()));
        } else {
            to.fs.set_metadata(&to.path, meta, &self.ctx)?;
        }
        if let Some(copied) = &mut self.copied {
            copied.insert(from.path.clone(), meta.clone());
        }
        Ok(complete)
    }
    fn finished(&mut self, from: &VfsPath, meta: &Metadata) {
        lock(&self.progress).files += 1;
        if let Some(copied) = &mut self.copied {
            copied.insert(from.path.clone(), meta.clone());
        }
    }
    fn transfer(
        &self,
        input: &mut dyn Read,
        from: &VfsPath,
        meta: &Metadata,
        to: &VfsPath,
        overwrite: bool,
    ) -> Result<()> {
        {
            let mut p = lock(&self.progress);
            p.current_bytes = 0;
            p.current_total = Some(meta.size);
        }
        let mut output = to.fs.create(&to.path, overwrite, &self.ctx)?;
        let staging = output.staging_location();
        let result = (|| {
            let mut copied = 0;
            copy_stream(input, &mut output, &self.ctx, |n| {
                copied += n;
                let mut p = lock(&self.progress);
                p.bytes += n;
                p.current_bytes += n;
            })?;
            if from.fs.is_remote() || to.fs.is_remote() {
                anyhow::ensure!(
                    copied == meta.size,
                    "Source size changed during transfer: expected {} bytes, received {copied}. Destination was not published",
                    meta.size
                );
            }
            self.check()?;
            output.commit(meta)
        })();
        match staging {
            Some(staging) => result.with_context(|| format!("Transfer failed; staging cleanup was attempted. If the connection failed, inspect {staging} for leftovers")),
            None => result,
        }
    }
    /// Complete a batch source once all its files are done, so that a retry leaves it out.
    fn settle(&mut self, source: usize) -> Result<()> {
        if self.waiting.get(&source).is_some_and(|w| w.files > 0) {
            return Ok(());
        }
        let waiting = self.waiting.remove(&source).unwrap_or_default();
        for (path, meta) in waiting.directories {
            path.fs.set_metadata(&path.path, &meta, &self.ctx)?;
        }
        lock(&self.progress).completed.insert(source);
        Ok(())
    }
    fn batched_done(&mut self, source: usize) -> Result<()> {
        if let Some(waiting) = self.waiting.get_mut(&source) {
            waiting.files -= 1;
        }
        self.settle(source)
    }
    /// Write the files collected by `copy`, in the order the provider delivers them.
    fn copy_batch(&mut self, source: &VfsPath) -> Result<()> {
        if !self.batch.is_empty() {
            let paths = self.batch.keys().cloned().collect();
            let mut input = source.fs.open_many(paths, &self.ctx)?;
            let mut skipped = HashSet::new();
            while let Some(path) = input.next_file()? {
                let Some(mut item) = self.batch.remove(&path) else {
                    if skipped.contains(&path) {
                        continue; // Delivered again, for example after a rejected password.
                    }
                    bail!("Unexpected file from {source}");
                };
                let from = VfsPath::new(source.fs.clone(), path.clone());
                lock(&self.progress).current = from.display();
                if !item.overwrite && item.recheck {
                    match self.overwrite(&item.to)? {
                        TransferDecision::Create => {}
                        TransferDecision::Overwrite => item.overwrite = true,
                        TransferDecision::Skip => {
                            skipped.insert(path);
                            self.batched_done(item.source)?;
                            continue;
                        }
                    }
                }
                let result =
                    self.transfer(&mut input, &from, &item.metadata, &item.to, item.overwrite);
                if result.is_err() && input.restarting() {
                    let mut p = lock(&self.progress);
                    p.bytes -= p.current_bytes;
                    self.batch.insert(path, item);
                    continue;
                }
                result?;
                self.finished(&from, &item.metadata);
                self.batched_done(item.source)?;
            }
            anyhow::ensure!(
                self.batch.is_empty(),
                "{source} ended before all files were read"
            );
        }
        // Only sources whose files were all delivered as part of another one are left.
        while let Some(source) = self.waiting.keys().next().copied() {
            self.waiting.entry(source).or_default().files = 0;
            self.settle(source)?;
        }
        Ok(())
    }
    /// Finish a move by deleting exactly what was copied. Anything that appeared or changed
    /// since stays, together with the directories that contain it.
    fn remove_copied(&self, path: &VfsPath, now: &Metadata) -> Result<bool> {
        self.check()?;
        let copied = self.copied.as_ref().and_then(|c| c.get(&path.path));
        let mut unchanged = copied.is_some_and(|c| {
            c.kind == now.kind
                && (now.kind == Kind::Directory || (c.size, c.modified) == (now.size, now.modified))
        });
        if now.kind == Kind::Directory && unchanged {
            for (child, now) in path.read_dir(&self.ctx)? {
                unchanged &= self.remove_copied(&child, &now)?;
            }
        } else if !unchanged {
            lock(&self.progress).kept += 1;
        }
        if unchanged {
            path.fs
                .remove(&path.path, now.kind == Kind::Directory, &self.ctx)?;
        }
        Ok(unchanged)
    }
}
pub fn validate_destination(from: &VfsPath, to: &VfsPath) -> Result<()> {
    if from.fs.id() != to.fs.id() {
        return Ok(());
    }
    let ctx = VfsContext::default();
    let meta = from.metadata(false, &ctx)?;
    fn canonical(path: &VfsPath, ctx: &VfsContext) -> Result<std::path::PathBuf> {
        if path
            .metadata(false, ctx)
            .is_ok_and(|m| m.kind == Kind::Symlink)
        {
            Ok(path
                .fs
                .canonical(path.path.parent().context("No parent")?)?
                .join(path.file_name().context("No name")?))
        } else {
            path.fs.canonical(&path.path)
        }
    }
    let source = canonical(from, &ctx)?;
    let destination = canonical(to, &ctx)?;
    if source == destination || (meta.kind == Kind::Directory && destination.starts_with(&source)) {
        bail!("Destination is the source or inside it");
    }
    if from.fs.same_file(&from.path, &to.path) {
        bail!("Source and destination are the same file");
    }
    Ok(())
}
pub fn start(op: Operation, sources: Vec<VfsPath>, destination: VfsPath, ctx: VfsContext) -> Job {
    start_inner(op, sources, destination, ctx, false)
}
pub fn retry(job: &Job, ctx: VfsContext) -> Job {
    start_inner(
        job.operation,
        job.remaining(),
        job.destination.clone(),
        ctx,
        true,
    )
}
pub(crate) fn start_inner(
    op: Operation,
    sources: Vec<VfsPath>,
    destination: VfsPath,
    mut ctx: VfsContext,
    reconnect: bool,
) -> Job {
    let progress = Arc::new(Mutex::new(Progress::default()));
    let cancel = Arc::new(AtomicBool::new(false));
    ctx.cancel = cancel.clone();
    let job = Job {
        operation: op,
        sources: sources.clone(),
        destination: destination.clone(),
        started: Instant::now(),
        resources: resources(op, &sources, &destination),
        title: format!("{op:?}"),
        progress: progress.clone(),
        cancel: cancel.clone(),
        reported: false,
    };
    std::thread::spawn(move || {
        let mut worker = Worker {
            progress: progress.clone(),
            ctx,
            policy: None,
            copied: (op == Operation::Move).then(HashMap::new),
            batch: HashMap::new(),
            source: 0,
            waiting: BTreeMap::new(),
        };
        let result: Result<()> = task::guard(|| {
            let reconnect_path = |p: &VfsPath| -> Result<VfsPath> {
                if reconnect && let Some(fs) = p.fs.reconnect(&worker.ctx)? {
                    return Ok(VfsPath::new(fs, p.path.clone()));
                }
                Ok(p.clone())
            };
            let sources = sources
                .iter()
                .map(reconnect_path)
                .collect::<Result<Vec<_>>>()?;
            let destination = reconnect_path(&destination)?;
            if matches!(
                op,
                Operation::Copy | Operation::Move | Operation::Rename | Operation::Mkdir
            ) && !destination.fs.capabilities().write
            {
                bail!("Read-only destination");
            }
            if op == Operation::Mkdir {
                destination.fs.mkdir(&destination.path, &worker.ctx)?;
                return Ok(());
            }
            let shared = colliding(sources.iter().map(|s| s.file_name()));
            for (index, source) in sources.iter().enumerate() {
                worker.source = index;
                if op != Operation::Copy && !source.fs.capabilities().write {
                    bail!("Read-only source");
                }
                worker.check()?;
                lock(&progress).current = source.display().to_string();
                match op {
                    Operation::Rename => {
                        anyhow::ensure!(sources.len() == 1, "Rename requires one item");
                        anyhow::ensure!(
                            source.fs.id() == destination.fs.id()
                                && source.path.parent() == destination.path.parent(),
                            "Rename must stay in the same directory"
                        );
                        anyhow::ensure!(source.path != destination.path, "Name is unchanged");
                        anyhow::ensure!(
                            lookup(&destination, &worker.ctx)?.is_none()
                                || source.fs.is_case_alias(&source.path, &destination.path),
                            "An item named {} already exists",
                            destination
                        );
                        worker.check()?;
                        source
                            .fs
                            .rename_in_place(&source.path, &destination.path, &worker.ctx)?;
                        lock(&progress).files += 1;
                    }
                    Operation::Trash => {
                        source.fs.trash(&source.path, &worker.ctx)?;
                        lock(&progress).files += 1;
                    }
                    Operation::Delete => {
                        remove(source, &worker)?;
                    }
                    Operation::Copy | Operation::Move => {
                        let target = if lookup(&destination, &worker.ctx)?
                            .is_some_and(|m| m.kind == Kind::Directory)
                        {
                            destination.join(source.file_name().context("Cannot operate on root")?)
                        } else {
                            if sources.len() > 1 {
                                bail!("Multiple sources require an existing destination directory");
                            }
                            destination.clone()
                        };
                        validate_destination(source, &target)?;
                        if op == Operation::Move
                            && source.fs.id() == target.fs.id()
                            && lookup(&target, &worker.ctx)?.is_none()
                        {
                            match source.fs.rename(&source.path, &target.path, &worker.ctx) {
                                Ok(()) => {
                                    let mut p = lock(&progress);
                                    p.files += 1;
                                    p.completed.insert(index);
                                    continue;
                                }
                                // A lost reply is not a refusal: do not copy what has moved.
                                Err(e) if lookup(source, &worker.ctx)?.is_none() => return Err(e),
                                Err(_) => {}
                            }
                        }
                        // Cross-device moves and merges copy first; incomplete copies never delete source data.
                        let meta = source.metadata(false, &worker.ctx)?;
                        let place = Place {
                            new_parent: false,
                            shared: shared[index],
                        };
                        let complete = worker.copy(source, &meta, &target, place)?;
                        if source.fs.capabilities().batch {
                            worker.settle(index)?; // Usually only after the common pass below.
                            continue;
                        }
                        if complete && op == Operation::Move {
                            worker.remove_copied(source, &source.metadata(false, &worker.ctx)?)?;
                        }
                    }
                    Operation::Mkdir => unreachable!(),
                }
                lock(&progress).completed.insert(index);
            }
            if op == Operation::Copy
                && let Some(source) = sources.first()
                && source.fs.capabilities().batch
            {
                worker.copy_batch(source)?;
            }
            Ok(())
        });
        let mut p = lock(&progress);
        p.done = true;
        p.cancelled = result.is_err() && cancel.load(Ordering::Relaxed);
        p.conflict = None;
        p.error = result.err().map(|e| format!("{e:#}"));
    });
    job
}
fn remove(path: &VfsPath, worker: &Worker) -> Result<()> {
    worker.check()?;
    let directory = path.metadata(false, &worker.ctx)?.kind == Kind::Directory;
    if directory {
        for (child, _) in path.read_dir(&worker.ctx)? {
            remove(&child, worker)?;
        }
    }
    path.fs.remove(&path.path, directory, &worker.ctx)?;
    lock(&worker.progress).files += 1;
    Ok(())
}
/// Session-aware path locks also retain and lock archive backing resources.
pub fn resources(op: Operation, sources: &[VfsPath], destination: &VfsPath) -> Vec<VfsPath> {
    let mut paths = sources.to_vec();
    if matches!(op, Operation::Copy | Operation::Move)
        && !destination.fs.is_remote()
        && destination.is_dir()
    {
        paths.extend(
            sources
                .iter()
                .filter_map(|p| p.file_name())
                .map(|n| destination.join(n)),
        );
    } else if matches!(
        op,
        Operation::Copy | Operation::Move | Operation::Rename | Operation::Mkdir
    ) {
        paths.push(destination.clone());
    }
    let backing: Vec<_> = paths
        .iter()
        .flat_map(|p| p.fs.backing_resources())
        .collect();
    paths.extend(backing);
    paths
        .into_iter()
        .map(|p| VfsPath::new(p.fs.clone(), p.fs.lock_path(&p.path)))
        .collect()
}
/// Compare lock sets returned by `resources`; inputs must already be canonicalized.
pub fn overlaps(a: &[VfsPath], b: &[VfsPath]) -> bool {
    a.iter()
        .any(|a| b.iter().any(|b| a.starts_with(b) || b.starts_with(a)))
}

#[cfg(test)]
mod decision_tests {
    use super::*;
    #[test]
    fn conflicts_are_typed_and_cancellation_is_separate() {
        let dir = tempfile::tempdir().unwrap();
        let path: VfsPath = dir.path().join("target").into();
        let mut worker = Worker {
            progress: Arc::new(Mutex::new(Progress::default())),
            ctx: VfsContext::default(),
            policy: Some(Decision::Skip),
            copied: None,
            batch: HashMap::new(),
            source: 0,
            waiting: BTreeMap::new(),
        };
        assert_eq!(worker.overwrite(&path).unwrap(), TransferDecision::Create);
        std::fs::write(&path.path, "original").unwrap();
        for (decision, expected) in [
            (Decision::Skip, TransferDecision::Skip),
            (Decision::SkipAll, TransferDecision::Skip),
            (Decision::Overwrite, TransferDecision::Overwrite),
            (Decision::OverwriteAll, TransferDecision::Overwrite),
        ] {
            worker.policy = Some(decision);
            assert_eq!(worker.overwrite(&path).unwrap(), expected);
        }
        worker.policy = Some(Decision::Cancel);
        assert!(worker.overwrite(&path).is_err());
        assert!(worker.ctx.cancel.load(Ordering::Relaxed));
    }
    #[test]
    fn names_that_some_filesystems_treat_as_equal_are_recognized() {
        let check = |names: &[&str]| colliding(names.iter().map(|n| Some(OsStr::new(*n))));
        assert_eq!(check(&["Foo", "foo", "bar"]), [true, true, false]);
        assert_eq!(check(&["a", "a. ", "b"]), [true, true, false]);
        assert_eq!(check(&["Č", "č", "ž", "z"]), [true, true, false, false]);
        assert_eq!(check(&["\u{e9}", "e\u{301}", "e"]), [true, true, false]);
    }
}
