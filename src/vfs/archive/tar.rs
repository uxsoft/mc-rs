//! Plain and gzip-compressed tar.
use super::*;
use ::tar::{Archive, Entry, EntryType};
use flate2::read::MultiGzDecoder;
use io::{BufRead, BufReader, SeekFrom};

pub struct Tar;
enum Input {
    Plain(BufReader<Box<dyn ReadSeek>>),
    Gzip(Box<MultiGzDecoder<BufReader<Box<dyn ReadSeek>>>>),
}
impl Read for Input {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Plain(r) => r.read(b),
            Self::Gzip(r) => r.read(b),
        }
    }
}
/// Used only for `Plain`, to skip contents while listing.
impl Seek for Input {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        match (self, to) {
            (Self::Plain(r), SeekFrom::Current(n)) => {
                r.seek_relative(n)?; // Keeps the buffer, unlike `seek`.
                r.stream_position()
            }
            (Self::Plain(r), to) => r.seek(to),
            (Self::Gzip(_), _) => Err(io::ErrorKind::Unsupported.into()),
        }
    }
}
/// Visit entries in order until `visit` returns false.
fn each(
    source: &VfsPath,
    ctx: &Context,
    mut visit: impl FnMut(usize, &mut Entry<'_, Input>) -> Result<bool>,
) -> Result<()> {
    let mut input = BufReader::new(seek_source(source, ctx)?);
    let gzip = input.fill_buf()?.starts_with(&[0x1f, 0x8b]);
    let mut archive = Archive::new(if gzip {
        Input::Gzip(Box::new(MultiGzDecoder::new(input)))
    } else {
        Input::Plain(input)
    });
    let entries = if gzip {
        archive.entries()?
    } else {
        archive.entries_with_seek()?
    };
    for (index, entry) in entries.enumerate() {
        ctx.check()?;
        if !visit(index, &mut entry?)? {
            break;
        }
    }
    Ok(())
}
impl Driver for Tar {
    fn list(
        &self,
        source: &VfsPath,
        _: Option<&str>,
        ctx: &Context,
        add: &mut dyn FnMut(Member) -> Result<()>,
    ) -> Result<()> {
        each(source, ctx, |index, entry| {
            let kind = match entry.header().entry_type() {
                // Archive-wide attributes, for example the commit id `git archive` stores.
                EntryType::XGlobalHeader => return Ok(true),
                // The original (V7) format has no directory type, only a trailing slash.
                EntryType::Regular if entry.path_bytes().ends_with(b"/") => Kind::Directory,
                EntryType::Regular | EntryType::Continuous | EntryType::GNUSparse => Kind::File,
                EntryType::Directory => Kind::Directory,
                _ => Kind::Unsupported,
            };
            let mut member = Member {
                index,
                name: String::from_utf8_lossy(&entry.path_bytes()).into_owned(),
                metadata: Metadata {
                    kind,
                    size: entry.size(),
                    // Times before 1970 decode to values far out of range.
                    modified: SystemTime::UNIX_EPOCH
                        .checked_add(Duration::from_secs(entry.header().mtime().unwrap_or(0)))
                        .unwrap_or(SystemTime::UNIX_EPOCH),
                    permissions: mode_permissions(entry.header().mode().ok()),
                },
                encrypted: false,
            };
            for extension in entry.pax_extensions()?.into_iter().flatten().flatten() {
                match (extension.key_bytes(), extension.value()) {
                    (b"mtime", Ok(value)) => {
                        if let Ok(time) = value.parse::<f64>()
                            && let Ok(time) = Duration::try_from_secs_f64(time)
                            && let Some(time) = SystemTime::UNIX_EPOCH.checked_add(time)
                        {
                            member.metadata.modified = time;
                        }
                    }
                    (b"GNU.sparse.name", Ok(value)) => member.name = value.to_owned(),
                    // PAX sparse files store a map in place of their holes.
                    (b"GNU.sparse.major" | b"GNU.sparse.map", _) => {
                        member.metadata.kind = Kind::Unsupported;
                    }
                    _ => {}
                }
            }
            add(member)?;
            Ok(true)
        })
    }
    fn read(
        &self,
        source: &VfsPath,
        _: Option<&str>,
        ctx: &Context,
        out: &mut Output,
    ) -> Result<()> {
        each(source, ctx, |index, entry| {
            if out.begin(index)? {
                let size = entry.size();
                let mut copied = 0;
                copy_stream(entry, out, ctx, |n| copied += n)?;
                ensure!(copied == size, "Archive is truncated");
                out.verified()?;
            }
            Ok(!out.is_done())
        })
    }
}
