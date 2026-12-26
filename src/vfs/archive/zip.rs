use super::*;
use ::zip::{DateTime, ZipArchive, result::ZipError};

pub struct Zip;
pub(super) fn dos_time(time: DateTime) -> SystemTime {
    use chrono::TimeZone;
    chrono::NaiveDate::from_ymd_opt(time.year().into(), time.month().into(), time.day().into())
        .and_then(|d| {
            d.and_hms_opt(
                time.hour().into(),
                time.minute().into(),
                time.second().into(),
            )
        })
        .and_then(|d| chrono::Local.from_local_datetime(&d).earliest())
        .map_or(SystemTime::UNIX_EPOCH, SystemTime::from)
}
fn error(e: ZipError) -> anyhow::Error {
    match e {
        ZipError::InvalidPassword | ZipError::UnsupportedArchive(ZipError::PASSWORD_REQUIRED) => {
            PasswordRejected(e.to_string()).into()
        }
        e => e.into(),
    }
}
impl Driver for Zip {
    fn list(
        &self,
        source: &VfsPath,
        _: Option<&str>,
        ctx: &Context,
        add: &mut dyn FnMut(Member) -> Result<()>,
    ) -> Result<()> {
        let mut archive = ZipArchive::new(seek_source(source, ctx)?)?;
        for index in 0..archive.len() {
            let e = archive.by_index_raw(index)?;
            add(Member {
                index,
                name: e.name().to_owned(),
                metadata: Metadata {
                    kind: unix_kind(e.unix_mode().unwrap_or(0), e.is_dir()),
                    size: e.size(),
                    modified: e.last_modified().map_or(SystemTime::UNIX_EPOCH, dos_time),
                    permissions: mode_permissions(e.unix_mode()),
                },
                encrypted: e.encrypted(),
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
        let mut archive = ZipArchive::new(seek_source(source, ctx)?)?;
        for index in out.wanted() {
            out.begin(index)?;
            let mut file = match password {
                Some(key) => archive.by_index_decrypt(index, key.as_bytes()),
                None => archive.by_index(index),
            }
            .map_err(error)?;
            copy_stream(&mut file, out, ctx, |_| {})?;
            out.verified()?;
        }
        Ok(())
    }
}
