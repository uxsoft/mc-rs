//! A single compressed file, shown as a one-entry archive.
use super::*;
use flate2::read::MultiGzDecoder;

pub struct Gzip;
impl Driver for Gzip {
    fn list(
        &self,
        source: &VfsPath,
        _: Option<&str>,
        ctx: &Context,
        add: &mut dyn FnMut(Member) -> Result<()>,
    ) -> Result<()> {
        // ISIZE wraps at 4 GiB; obtain the true size without retaining decoded data.
        let mut input = MultiGzDecoder::new(source.fs.open_read(&source.path, ctx)?);
        let mut size = 0;
        copy_stream(&mut input, &mut io::sink(), ctx, |n| size += n)?;
        let name = source.path.file_stem().unwrap_or_default();
        add(Member {
            index: 0,
            name: name.to_string_lossy().into_owned(),
            metadata: Metadata {
                kind: Kind::File,
                size,
                modified: match input.header().map_or(0, |h| h.mtime()) {
                    0 => source.metadata(true, ctx)?.modified,
                    t => SystemTime::UNIX_EPOCH + Duration::from_secs(t.into()),
                },
                permissions: None,
            },
            encrypted: false,
        })
    }
    fn read(
        &self,
        source: &VfsPath,
        _: Option<&str>,
        ctx: &Context,
        out: &mut Output,
    ) -> Result<()> {
        if out.begin(0)? {
            let mut input = MultiGzDecoder::new(source.fs.open_read(&source.path, ctx)?);
            copy_stream(&mut input, out, ctx, |_| {})?;
            out.verified()?;
        }
        Ok(())
    }
}
