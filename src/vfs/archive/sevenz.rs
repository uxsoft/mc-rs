use super::*;
use sevenz_rust2::{Archive, BlockDecoder, EncoderMethod, Error, Password};
use std::collections::BTreeSet;

pub struct SevenZip;
fn error(e: Error) -> anyhow::Error {
    match e {
        Error::PasswordRequired | Error::MaybeBadPassword(_) => {
            PasswordRejected(e.to_string()).into()
        }
        e => e.into(),
    }
}
fn open(
    source: &VfsPath,
    password: &Password,
    ctx: &Context,
) -> Result<(Box<dyn ReadSeek>, Archive)> {
    let mut input = seek_source(source, ctx)?;
    let archive = Archive::read(&mut input, password).map_err(error)?;
    Ok((input, archive))
}
impl Driver for SevenZip {
    fn list(
        &self,
        source: &VfsPath,
        password: Option<&str>,
        ctx: &Context,
        add: &mut dyn FnMut(Member) -> Result<()>,
    ) -> Result<()> {
        let (_, archive) = open(source, &Password::from(password.unwrap_or("")), ctx)?;
        for (index, e) in archive.files.iter().enumerate() {
            let mode = e.windows_attributes >> 16;
            let reparse_point = e.windows_attributes & 0x400 != 0;
            let block = archive.stream_map.file_block_index[index];
            add(Member {
                index,
                name: e.name.clone(),
                metadata: Metadata {
                    kind: if e.is_anti_item || reparse_point {
                        Kind::Unsupported
                    } else {
                        unix_kind(mode, e.is_directory)
                    },
                    size: e.size,
                    modified: if e.has_last_modified_date {
                        e.last_modified_date.into()
                    } else {
                        SystemTime::UNIX_EPOCH
                    },
                    permissions: mode_permissions((mode != 0).then_some(mode)),
                },
                encrypted: block.is_some_and(|b| {
                    archive.blocks[b]
                        .coders
                        .iter()
                        .any(|c| c.encoder_method_id() == EncoderMethod::ID_AES256_SHA256)
                }),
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
        let password = Password::from(password.unwrap_or(""));
        let (mut input, archive) = open(source, &password, ctx)?;
        let mut blocks = BTreeSet::new();
        for index in out.wanted() {
            let block = archive.stream_map.file_block_index.get(index);
            if let Some(block) = block.copied().flatten() {
                blocks.insert(block);
            } else {
                ensure!(
                    archive.files.get(index).is_some_and(|f| f.size == 0),
                    "Missing archive member stream"
                );
                out.begin(index)?;
                out.verified()?;
            }
        }
        for block in blocks {
            let first = archive.stream_map.block_first_file_index[block];
            let mut remaining = out
                .wanted()
                .into_iter()
                .filter(|i| archive.stream_map.file_block_index[*i] == Some(block))
                .count();
            let mut index = first;
            BlockDecoder::new(1, block, &archive, &password, &mut input)
                .for_each_entries(&mut |_, reader| {
                    // Solid blocks must be decoded through members nobody asked for.
                    let wanted = out.begin(index)?;
                    io::copy(reader, out)?;
                    index += 1;
                    if wanted {
                        out.verified()?;
                        remaining -= 1;
                    }
                    Ok(remaining > 0)
                })
                .map_err(error)?;
        }
        Ok(())
    }
}
