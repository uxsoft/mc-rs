use super::*;
use rars::{ArchiveFamily, ArchiveReadOptions, ArchiveReader, Error};

pub struct Rar;
fn error(e: Error) -> anyhow::Error {
    // Extraction errors may be wrapped with the entry they belong to.
    let text = e.to_string();
    if matches!(e, Error::NeedPassword | Error::WrongPasswordOrCorruptData)
        || text.contains(&Error::NeedPassword.to_string())
        || text.contains(&Error::WrongPasswordOrCorruptData.to_string())
    {
        PasswordRejected(text).into()
    } else {
        e.into()
    }
}
fn options(password: Option<&str>) -> ArchiveReadOptions<'_> {
    ArchiveReadOptions::with_optional_password(password.map(str::as_bytes))
        .with_rar50_buffered_decode_limit(32 * 1024 * 1024)
}
fn open(source: &VfsPath, password: Option<&str>, ctx: &Context) -> Result<rars::Archive> {
    if let Some(local) = source.local_path() {
        return ArchiveReader::read_path_with_options(local, options(password)).map_err(error);
    }
    // The decoder needs the whole archive in memory if it is not a local file.
    let size = source.metadata(true, ctx)?.size;
    ensure!(
        size <= cache::LIMIT,
        "Remote/nested RAR cache limit is 64 MiB; copy the archive locally to open it"
    );
    let mut bytes = Vec::with_capacity(size as usize);
    let mut input = source.fs.open_read(&source.path, ctx)?.take(size + 1);
    copy_stream(&mut input, &mut bytes, ctx, |_| {})?;
    ensure!(bytes.len() as u64 == size, "RAR source size changed");
    ArchiveReader::read_owned_with_options(bytes, options(password)).map_err(error)
}
/// Which members the extractor skips without asking for a writer.
fn redirections(archive: &rars::Archive) -> Vec<bool> {
    archive.as_rar50().map_or_else(
        || vec![false; archive.members().count()],
        |rar| rar.files().map(|f| f.redirection.is_some()).collect(),
    )
}
impl Driver for Rar {
    fn list(
        &self,
        source: &VfsPath,
        password: Option<&str>,
        ctx: &Context,
        add: &mut dyn FnMut(Member) -> Result<()>,
    ) -> Result<()> {
        let archive = open(source, password, ctx)?;
        for ((index, member), redirection) in
            archive.members().enumerate().zip(redirections(&archive))
        {
            let e = member.meta;
            ensure!(
                !e.is_split_before && !e.is_split_after,
                "Multi-volume RAR is not supported yet"
            );
            let unix = (e.family == ArchiveFamily::Rar50Plus && e.host_os == Some(1))
                || (e.family == ArchiveFamily::Rar15To40 && e.host_os == Some(3));
            let mode = unix.then_some(e.file_attr as u32);
            add(Member {
                index,
                name: String::from_utf8_lossy(&e.name).into_owned(),
                metadata: Metadata {
                    kind: if redirection {
                        Kind::Unsupported
                    } else {
                        unix_kind(mode.unwrap_or(0), e.is_directory)
                    },
                    size: e.unpacked_size,
                    modified: e
                        .file_time
                        .and_then(|t| {
                            ::zip::DateTime::try_from_msdos((t >> 16) as u16, t as u16).ok()
                        })
                        .map_or(SystemTime::UNIX_EPOCH, zip::dos_time),
                    permissions: mode_permissions(mode),
                },
                encrypted: e.is_encrypted,
            })?;
        }
        Ok(())
    }
    fn read(
        &self,
        source: &VfsPath,
        password: Option<&str>,
        ctx: &Context,
        out: &mut Output,
    ) -> Result<()> {
        let archive = open(source, password, ctx)?;
        let mut visited = redirections(&archive)
            .into_iter()
            .enumerate()
            .filter_map(|(index, skipped)| (!skipped).then_some(index));
        // The extractor asks for the next writer only after checking the previous member.
        let mut stopped = false;
        let result = archive.extract_to_with_options(options(password), |_| {
            out.verified()?;
            if out.is_done() {
                stopped = true;
                return Err(io::Error::other("All requested members were read").into());
            }
            let index = visited
                .next()
                .ok_or_else(|| io::Error::other("Unexpected archive member"))?;
            out.begin(index)?;
            Ok(Box::new(out.clone()))
        });
        match result {
            Err(_) if stopped => Ok(()),
            Err(e) => Err(error(e)),
            Ok(()) => Ok(out.verified()?),
        }
    }
}
