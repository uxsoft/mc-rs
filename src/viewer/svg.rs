//! Sandboxed SVG parsing and rasterization.
//!
//! Adapted from `crates/preview-core/src/image_svg.rs` in BiteFoundry/preview v0.3.3
//! (https://github.com/BiteFoundry/preview), Copyright (c) 2026 BiteFoundry, MIT license.
//! See THIRD_PARTY_NOTICES.md.
use anyhow::{Context as _, Result};
use image::{DynamicImage, ImageReader, RgbaImage};
use resvg::{
    tiny_skia::{Color, Pixmap, Transform},
    usvg::{
        FontdbResolver, ImageHrefResolver, ImageKind, Options, Resolvers, Tree,
        fontdb::{Database, Family, Query},
    },
};
use std::{
    io::Cursor,
    sync::{Arc, OnceLock},
};

/// Embedded `data:` images only. Rasters must fit the pixel limit before anything decodes them.
fn resolve_data(
    mime: &str,
    data: Arc<Vec<u8>>,
    options: &Options,
    resolvers: &Resolvers,
) -> Option<ImageKind> {
    if data.starts_with(&[0x1f, 0x8b]) {
        return None;
    }
    let kind =
        (ImageHrefResolver::default_data_resolver())(mime, data.clone(), options, resolvers)?;
    let (width, height) = if let ImageKind::SVG(tree) = &kind {
        let size = tree.size();
        (size.width().ceil() as u32, size.height().ceil() as u32)
    } else {
        ImageReader::new(Cursor::new(data.as_slice()))
            .with_guessed_format()
            .ok()?
            .into_dimensions()
            .ok()?
    };
    super::check_pixels(width, height).ok()?;
    Some(kind)
}

/// The library's generic families name Windows fonts. Where those are missing, text would
/// silently disappear, so point each generic family at a font that is installed.
fn fonts() -> Database {
    let mut db = Database::new();
    db.load_system_fonts();
    let pick = |db: &Database, generic: Family<'_>, preferred: &[&str]| {
        let installed = |family| {
            db.query(&Query {
                families: &[family],
                ..Query::default()
            })
            .is_some()
        };
        if installed(generic) {
            return None;
        }
        preferred
            .iter()
            .find(|name| installed(Family::Name(name)))
            .map(|name| name.to_string())
            .or_else(|| Some(db.faces().next()?.families.first()?.0.clone()))
    };
    let serif = ["Liberation Serif", "DejaVu Serif", "Noto Serif"];
    let sans = ["Liberation Sans", "DejaVu Sans", "Noto Sans"];
    let mono = ["Liberation Mono", "DejaVu Sans Mono", "Noto Sans Mono"];
    if let Some(name) = pick(&db, Family::Serif, &serif) {
        db.set_serif_family(name);
    }
    if let Some(name) = pick(&db, Family::SansSerif, &sans) {
        db.set_sans_serif_family(name);
    }
    if let Some(name) = pick(&db, Family::Monospace, &mono) {
        db.set_monospace_family(name);
    }
    if let Some(name) = pick(&db, Family::Cursive, &sans) {
        db.set_cursive_family(name);
    }
    if let Some(name) = pick(&db, Family::Fantasy, &sans) {
        db.set_fantasy_family(name);
    }
    db
}

/// External references never resolve, whether they name a file or a URL.
pub(super) fn parse(bytes: &[u8]) -> Result<Tree> {
    static FONTS: OnceLock<FontdbResolver> = OnceLock::new();
    let options = Options {
        resources_dir: None,
        ..Options::default()
    };
    let resolvers = Resolvers {
        image_href: ImageHrefResolver {
            resolve_data: Box::new(resolve_data),
            resolve_string: Box::new(|_, _, _| None),
        },
        font: FONTS.get_or_init(|| FontdbResolver::new(fonts)),
    };
    Tree::from_data_nested(bytes, &options, &resolvers).context("Invalid SVG")
}

/// Draw on white: most drawings assume a light page, and the viewer's background is dark.
pub(super) fn render(tree: &Tree, scale: f32) -> Result<DynamicImage> {
    let size = tree.size();
    let width = (size.width() * scale).ceil().max(1.0) as u32;
    let height = (size.height() * scale).ceil().max(1.0) as u32;
    super::check_pixels(width, height)?;
    let mut pixmap = Pixmap::new(width, height).context("Cannot allocate SVG canvas")?;
    pixmap.fill(Color::WHITE);
    resvg::render(
        tree,
        Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    // Every pixel is opaque, so premultiplied and straight colors are equal.
    let pixels = RgbaImage::from_raw(width, height, pixmap.take()).context("Invalid SVG bitmap")?;
    Ok(DynamicImage::ImageRgba8(pixels))
}
