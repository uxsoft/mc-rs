use super::*;
use std::fs;
pub struct Local;
impl Local {
    fn meta(m: fs::Metadata) -> Metadata {
        Metadata {
            kind: if m.is_symlink() {
                Kind::Symlink
            } else if m.is_dir() {
                Kind::Directory
            } else if m.is_file() {
                Kind::File
            } else {
                Kind::Special
            },
            size: m.len(),
            modified: m.modified().unwrap_or(SystemTime::UNIX_EPOCH),
            permissions: Some(m.permissions()),
        }
    }
}
struct Staged {
    file: tempfile::NamedTempFile,
    path: PathBuf,
    overwrite: bool,
}
impl Write for Staged {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.file.write(b)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}
impl WriteHandle for Staged {
    fn commit(self: Box<Self>, m: &Metadata) -> Result<()> {
        if let Some(p) = mode_permissions(permission_mode(m)).or_else(|| m.permissions.clone()) {
            self.file.as_file().set_permissions(p)?;
        } else if let Some(p) = default_permissions(self.file.path()) {
            self.file.as_file().set_permissions(p)?;
        }
        self.file.as_file().set_modified(m.modified)?;
        self.file.as_file().sync_all()?;
        if self.overwrite {
            self.file.persist(&self.path)?;
        } else {
            self.file.persist_noclobber(&self.path)?;
        }
        Ok(())
    }
}
impl FileSystem for Local {
    fn id(&self) -> &str {
        "file"
    }
    fn label(&self, p: &Path) -> String {
        p.display().to_string()
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            write: true,
            trash: true,
            symlink: true,
            seek: true,
            ..Default::default()
        }
    }
    fn metadata(&self, p: &Path, follow: bool, _: &Context) -> Result<Metadata> {
        Ok(Self::meta(if follow {
            fs::metadata(p)?
        } else {
            fs::symlink_metadata(p)?
        }))
    }
    fn read_dir(&self, p: &Path, ctx: &Context) -> Result<Vec<DirEntry>> {
        let mut entries = vec![];
        self.visit_dir(p, ctx, &mut |e| {
            entries.push(e);
            Ok(())
        })?;
        Ok(entries)
    }
    fn visit_dir(
        &self,
        p: &Path,
        ctx: &Context,
        emit: &mut dyn FnMut(DirEntry) -> Result<()>,
    ) -> Result<()> {
        for entry in fs::read_dir(p)? {
            ctx.check()?;
            let e = entry?;
            match fs::symlink_metadata(e.path()) {
                Ok(m) => emit(DirEntry {
                    name: e.file_name(),
                    metadata: Self::meta(m),
                })?,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }
    fn open_read(&self, p: &Path, _: &Context) -> Result<Box<dyn Read + Send>> {
        Ok(Box::new(fs::File::open(p)?))
    }
    fn open_seek(&self, p: &Path, _: &Context) -> Result<Box<dyn ReadSeek>> {
        Ok(Box::new(fs::File::open(p)?))
    }
    fn create(&self, p: &Path, overwrite: bool, _: &Context) -> Result<Box<dyn WriteHandle>> {
        Ok(Box::new(Staged {
            file: tempfile::NamedTempFile::new_in(
                p.parent()
                    .ok_or_else(|| anyhow::anyhow!("Missing destination parent"))?,
            )?,
            path: p.to_owned(),
            overwrite,
        }))
    }
    fn mkdir(&self, p: &Path, _: &Context) -> Result<()> {
        Ok(fs::create_dir(p)?)
    }
    fn remove(&self, p: &Path, dir: bool, _: &Context) -> Result<()> {
        if dir {
            fs::remove_dir(p)?;
        } else {
            fs::remove_file(p)?;
        }
        Ok(())
    }
    fn trash(&self, p: &Path, _: &Context) -> Result<()> {
        Ok(trash::delete(p)?)
    }
    fn rename(&self, a: &Path, b: &Path, _: &Context) -> Result<()> {
        rename_noreplace(a, b)
    }
    fn rename_in_place(&self, a: &Path, b: &Path, ctx: &Context) -> Result<()> {
        if self.is_case_alias(a, b) {
            return Ok(fs::rename(a, b)?);
        }
        self.rename(a, b, ctx)
    }
    fn is_case_alias(&self, a: &Path, b: &Path) -> bool {
        let (Some(from), Some(to), Some(parent)) = (a.file_name(), b.file_name(), b.parent())
        else {
            return false;
        };
        // Two hard links may differ only in case too; then the new name really exists.
        from != to
            && a.parent() == Some(parent)
            && from.to_string_lossy().to_lowercase() == to.to_string_lossy().to_lowercase()
            && self.same_file(a, b)
            && fs::read_dir(parent)
                .is_ok_and(|entries| entries.flatten().all(|e| e.file_name() != to))
    }
    fn read_link(&self, p: &Path, _: &Context) -> Result<PathBuf> {
        Ok(fs::read_link(p)?)
    }
    fn symlink(
        &self,
        target: &Path,
        to: &Path,
        directory: bool,
        overwrite: bool,
        _: &Context,
    ) -> Result<()> {
        let temp = tempfile::tempdir_in(to.parent().ok_or_else(|| anyhow::anyhow!("No parent"))?)?;
        let staged = temp.path().join("link");
        #[cfg(unix)]
        {
            let _ = directory;
            std::os::unix::fs::symlink(target, &staged)?;
        }
        #[cfg(windows)]
        {
            if directory {
                std::os::windows::fs::symlink_dir(target, &staged)?;
            } else {
                std::os::windows::fs::symlink_file(target, &staged)?;
            }
        }
        if overwrite {
            fs::rename(staged, to)?;
        } else {
            rename_noreplace(&staged, to)?;
        }
        Ok(())
    }
    fn set_metadata(&self, p: &Path, m: &Metadata, _: &Context) -> Result<()> {
        filetime::set_file_mtime(p, filetime::FileTime::from_system_time(m.modified))?;
        if let Some(perms) = mode_permissions(permission_mode(m)).or_else(|| m.permissions.clone())
        {
            fs::set_permissions(p, perms)?;
        }
        Ok(())
    }
    fn canonical(&self, p: &Path) -> Result<PathBuf> {
        let absolute = if p.is_absolute() {
            p.to_owned()
        } else {
            std::env::current_dir()?.join(p)
        };
        let mut ancestor = absolute.as_path();
        let mut suffix = vec![];
        while !ancestor.exists() {
            anyhow::ensure!(
                ancestor.components().next_back() != Some(std::path::Component::ParentDir),
                "Cannot resolve a parent through a missing directory"
            );
            if let Some(name) = ancestor.file_name() {
                suffix.push(name.to_owned());
            }
            if let Some(parent) = ancestor.parent() {
                ancestor = parent;
            } else {
                break;
            }
        }
        let mut path = fs::canonicalize(ancestor)?;
        for s in suffix.into_iter().rev() {
            path.push(s);
        }
        Ok(path)
    }
    fn lock_path(&self, path: &Path) -> PathBuf {
        self.canonical(path).unwrap_or_else(|_| {
            // An unresolved alias must conflict conservatively, never bypass job locks.
            let absolute = if path.is_absolute() {
                path.to_owned()
            } else {
                std::env::current_dir().unwrap_or_default().join(path)
            };
            absolute
                .ancestors()
                .last()
                .unwrap_or(std::path::Path::new("/"))
                .to_owned()
        })
    }
    fn same_file(&self, a: &Path, b: &Path) -> bool {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if let (Ok(a), Ok(b)) = (fs::symlink_metadata(a), fs::symlink_metadata(b)) {
                return a.dev() == b.dev() && a.ino() == b.ino();
            }
        }
        self.canonical(a)
            .ok()
            .zip(self.canonical(b).ok())
            .is_some_and(|(a, b)| a == b)
    }
    fn local_path(&self, p: &Path) -> Option<PathBuf> {
        Some(p.to_owned())
    }
}
/// What a new file gets next to `sibling`, usually from the user's umask. Staging files are private, and providers such
/// as FTP report no mode to replace that with.
fn default_permissions(sibling: &Path) -> Option<fs::Permissions> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Changing the umask to read it would race with other threads. The answer also
        // depends on the filesystem and the directory's default ACL, so it is not kept.
        let probe = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o666))
            .tempfile_in(sibling.parent()?)
            .ok()?;
        let mode = probe.as_file().metadata().ok()?.permissions().mode();
        Some(fs::Permissions::from_mode(mode & 0o777))
    }
    #[cfg(not(unix))]
    {
        let _ = sibling;
        None
    }
}
fn rename_noreplace(a: &Path, b: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use rustix::io::Errno;
        match rustix::fs::renameat_with(
            rustix::fs::CWD,
            a,
            rustix::fs::CWD,
            b,
            rustix::fs::RenameFlags::NOREPLACE,
        ) {
            // Some filesystems (network, FUSE, FAT) and old kernels lack this operation.
            // NOTSUP and OPNOTSUPP are equal on Linux but not on macOS.
            Err(e)
                if [Errno::INVAL, Errno::NOSYS, Errno::OPNOTSUPP, Errno::NOTSUP].contains(&e) =>
            {
                rename_checked(a, b)?
            }
            result => result?,
        }
    }
    #[cfg(windows)]
    {
        use anyhow::Context as _;
        use std::os::windows::ffi::OsStrExt;
        fn wide(path: &Path) -> Result<Vec<u16>> {
            // Canonicalize only the parent: retain symlink identity and get the
            // Windows extended-length prefix without requiring the target to exist.
            let absolute = std::path::absolute(path)?;
            let path = fs::canonicalize(absolute.parent().context("No parent")?)?
                .join(absolute.file_name().context("No filename")?);
            let mut value: Vec<_> = path.as_os_str().encode_wide().collect();
            anyhow::ensure!(!value.contains(&0), "Path contains a NUL character");
            value.push(0);
            Ok(value)
        }
        let from = wide(a)?;
        let to = wide(b)?;
        // std::fs::rename replaces existing files on Windows. Flags=0 omits
        // MOVEFILE_REPLACE_EXISTING, enforcing no-replace in the OS call itself.
        // SAFETY: both pointers reference live, NUL-terminated UTF-16 strings.
        if unsafe {
            windows_sys::Win32::Storage::FileSystem::MoveFileExW(from.as_ptr(), to.as_ptr(), 0)
        } == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    Ok(())
}
/// Without an atomic no-replace rename, a new hard link still refuses an existing name.
/// Directories, and filesystems without hard links, leave only a check followed by a rename:
/// a file created by another program between the two would be replaced.
#[cfg(unix)]
fn rename_checked(a: &Path, b: &Path) -> Result<()> {
    if !fs::symlink_metadata(a)?.is_dir() {
        match fs::hard_link(a, b) {
            Ok(()) => {
                if let Err(e) = fs::remove_file(a) {
                    let _ = fs::remove_file(b);
                    return Err(e.into());
                }
                return Ok(());
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Err(e.into()),
            Err(_) => {}
        }
    }
    match fs::symlink_metadata(b) {
        Ok(_) => Err(io::Error::from(io::ErrorKind::AlreadyExists).into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(fs::rename(a, b)?),
        Err(e) => Err(e.into()),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    #[test]
    fn rename_without_kernel_support_moves_files_and_directories_but_never_replaces() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name);
        fs::write(path("file"), "data").unwrap();
        fs::write(path("taken"), "keep").unwrap();
        fs::create_dir(path("folder")).unwrap();
        std::os::unix::fs::symlink("missing", path("link")).unwrap();
        for name in ["file", "folder", "link"] {
            assert!(rename_checked(&path(name), &path("taken")).is_err());
            rename_checked(&path(name), &path("moved")).unwrap();
            assert!(fs::symlink_metadata(path(name)).is_err());
            rename_checked(&path("moved"), &path(name)).unwrap();
        }
        assert_eq!(fs::read_to_string(path("taken")).unwrap(), "keep");
        assert_eq!(fs::read_to_string(path("file")).unwrap(), "data");
        assert!(fs::symlink_metadata(path("link")).unwrap().is_symlink());
    }
    #[test]
    fn hard_links_differing_only_in_case_are_not_aliases() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("name"), dir.path().join("NAME"));
        fs::write(&a, "data").unwrap();
        if fs::hard_link(&a, &b).is_ok() {
            assert!(!Local.is_case_alias(&a, &b));
        } else {
            assert!(Local.is_case_alias(&a, &b));
            Local.rename_in_place(&a, &b, &Context::default()).unwrap();
        }
    }
    #[test]
    fn files_from_sources_without_a_mode_follow_the_umask() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("ordinary"), "").unwrap();
        let path = dir.path().join("copied");
        let ctx = Context::default();
        let file = Local.create(&path, false, &ctx).unwrap();
        file.commit(&Metadata {
            kind: Kind::File,
            ..Metadata::directory()
        })
        .unwrap();
        let mode = |p: &Path| permission_mode(&Local.metadata(p, false, &ctx).unwrap());
        assert_eq!(mode(&path), mode(&dir.path().join("ordinary")));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn default_modes_are_not_carried_over_between_directories() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = Context::default();
        let mode = |p: &Path| permission_mode(&Local.metadata(p, false, &ctx).unwrap());
        // A default ACL granting everyone, or only the owner, access to new files.
        for (name, other) in [("open", 7_u16), ("private", 0)] {
            let folder = dir.path().join(name);
            fs::create_dir(&folder).unwrap();
            let mut acl = 2_u32.to_le_bytes().to_vec();
            for (tag, permissions) in [(0x01_u16, 7), (0x04, other), (0x20, other)] {
                acl.extend(tag.to_le_bytes());
                acl.extend(permissions.to_le_bytes());
                acl.extend(u32::MAX.to_le_bytes());
            }
            let flags = rustix::fs::XattrFlags::empty();
            if rustix::fs::setxattr(&folder, "system.posix_acl_default", &acl, flags).is_err() {
                eprintln!("Not checked: this filesystem has no ACLs");
                return;
            }
            let path = folder.join("copied");
            let file = Local.create(&path, false, &ctx).unwrap();
            file.commit(&Metadata {
                kind: Kind::File,
                ..Metadata::directory()
            })
            .unwrap();
            let expected = if other == 7 { 0o666 } else { 0o600 };
            assert_eq!(mode(&path), Some(expected), "{name}");
        }
    }
}
