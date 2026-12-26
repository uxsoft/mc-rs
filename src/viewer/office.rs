//! Read-only text of Office Open XML documents. Macros, links and external parts stay inert.
use super::{
    store::{Ink, Store},
    text::{ACCENT, paragraph},
};
use crate::vfs::Context;
use anyhow::{Context as _, Result, ensure};
use calamine::{DataRef, Reader as _, SheetType, SheetVisible, Xlsx};
use quick_xml::{
    Reader,
    events::{BytesStart, Event},
};
use std::{
    collections::HashMap,
    io::{BufReader, Cursor, Read},
};
use unicode_width::UnicodeWidthStr;

/// Bounds parser memory: counts bytes actually unpacked, never the sizes an archive declares.
const UNPACKED_LIMIT: u64 = 256 * 1024 * 1024;
const LIMIT_MESSAGE: &str = "document unpacks to more than 256 MiB";
/// Rows measured to choose a sheet's column widths.
const MEASURED_ROWS: usize = 200;
/// Longer runs of empty columns are skipped, so a far-away cell stays reachable.
const MAX_GAP: u32 = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Office {
    Word,
    Excel,
    PowerPoint,
}
impl Office {
    pub fn from_extension(extension: &str) -> Option<Self> {
        Some(match extension {
            "docx" | "docm" | "dotx" | "dotm" => Self::Word,
            "xlsx" | "xlsm" | "xltx" | "xltm" => Self::Excel,
            "pptx" | "pptm" | "potx" | "potm" | "ppsx" | "ppsm" => Self::PowerPoint,
            _ => return None,
        })
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Word => "Word",
            Self::Excel => "Excel",
            Self::PowerPoint => "PowerPoint",
        }
    }
    /// Sheets scroll sideways instead of wrapping.
    pub fn wraps(self) -> bool {
        self != Self::Excel
    }
}

pub(super) fn render(kind: Office, bytes: &[u8], width: u16, ctx: &Context) -> Result<Store> {
    render_within(kind, bytes, width, ctx, UNPACKED_LIMIT)
}
pub(super) fn render_within(
    kind: Office,
    bytes: &[u8],
    width: u16,
    ctx: &Context,
    limit: u64,
) -> Result<Store> {
    let mut store = Store::new()?;
    if kind == Office::Excel {
        measure(bytes, ctx, limit)?;
        excel(bytes, &mut store, ctx)?;
    } else {
        let mut package = Package {
            zip: zip::ZipArchive::new(Cursor::new(bytes)).context("Damaged document")?,
            remaining: limit,
            ctx,
        };
        let main = package
            .relationships("")?
            .into_values()
            .find(|r| r.kind == "officeDocument" && !r.external)
            .context("Document has no main part")?
            .target;
        if kind == Office::Word {
            word(&mut package, &main, &mut store, width)?;
        } else {
            powerpoint(&mut package, &main, &mut store, width)?;
        }
    }
    store.finish()?;
    Ok(store)
}

/// Stops at the unpacked limit and on cancellation, inside whichever parser is reading.
struct Bounded<'a, R> {
    inner: R,
    remaining: &'a mut u64,
    ctx: &'a Context,
}
impl<R: Read> Read for Bounded<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        self.ctx.check().map_err(std::io::Error::other)?;
        let n = self.inner.read(buffer)?;
        *self.remaining = self
            .remaining
            .checked_sub(n as u64)
            .ok_or_else(|| std::io::Error::other(LIMIT_MESSAGE))?;
        Ok(n)
    }
}

/// Real documents nest a few dozen levels; every open element costs memory.
const MAX_DEPTH: usize = 1000;
struct Xml<R> {
    reader: Reader<R>,
    depth: usize,
}
impl<R: std::io::BufRead> Xml<R> {
    fn next<'b>(&mut self, buffer: &'b mut Vec<u8>) -> Result<Event<'b>> {
        buffer.clear();
        let event = self.reader.read_event_into(buffer)?;
        match event {
            Event::Start(_) => self.depth += 1,
            Event::End(_) => self.depth = self.depth.saturating_sub(1),
            _ => {}
        }
        ensure!(
            self.depth <= MAX_DEPTH,
            "elements are nested more than {MAX_DEPTH} levels deep"
        );
        Ok(event)
    }
}

struct Relationship {
    kind: String,
    target: String,
    external: bool,
}
struct Package<'a> {
    zip: zip::ZipArchive<Cursor<&'a [u8]>>,
    remaining: u64,
    ctx: &'a Context,
}
impl Package<'_> {
    fn part(&mut self, name: &str) -> Result<Option<Xml<impl std::io::BufRead + '_>>> {
        let index = self.zip.index_for_name(name).or_else(|| {
            let names = self.zip.file_names();
            let found = names.into_iter().find(|n| n.eq_ignore_ascii_case(name));
            found.and_then(|n| self.zip.index_for_name(n))
        });
        let Some(index) = index else {
            return Ok(None);
        };
        let mut reader = Reader::from_reader(BufReader::new(Bounded {
            inner: self.zip.by_index(index)?,
            remaining: &mut self.remaining,
            ctx: self.ctx,
        }));
        reader.config_mut().expand_empty_elements = true;
        Ok(Some(Xml { reader, depth: 0 }))
    }
    /// Relationships of a part, or of the whole package for an empty name.
    fn relationships(&mut self, part: &str) -> Result<HashMap<String, Relationship>> {
        let (folder, file) = part.rsplit_once('/').unwrap_or(("", part));
        let name = join(folder, &format!("_rels/{file}.rels"));
        let mut result = HashMap::new();
        if let Some(mut xml) = self.part(&name)? {
            let mut buffer = Vec::new();
            loop {
                match xml.next(&mut buffer)? {
                    Event::Start(e) if e.local_name().as_ref() == "Relationship" => {
                        let get = |name| attribute(&e, name).unwrap_or_default();
                        let external = get("TargetMode") == "External";
                        let target = get("Target");
                        result.insert(
                            get("Id"),
                            Relationship {
                                kind: get("Type").rsplit('/').next().unwrap_or("").into(),
                                target: if external {
                                    target
                                } else {
                                    join(folder, &target)
                                },
                                external,
                            },
                        );
                    }
                    Event::Eof => break,
                    _ => {}
                }
            }
        }
        Ok(result)
    }
}
/// Resolve a part name inside the package; `..` cannot leave it.
fn join(folder: &str, target: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    let folder = if target.starts_with('/') { "" } else { folder };
    for part in folder.split('/').chain(target.split('/')) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    parts.join("/")
}
/// Attribute by local name: prefixes vary between producers and strict documents.
fn attribute(e: &BytesStart<'_>, name: &str) -> Option<String> {
    e.attributes()
        .with_checks(false)
        .flatten()
        .find(|a| a.key.local_name().as_ref() == name)
        .and_then(|a| {
            Some(
                a.normalized_value(quick_xml::XmlVersion::Implicit1_0)
                    .ok()?
                    .into_owned(),
            )
        })
}
/// The prefixed `r:id`, which some elements carry next to a plain `id`.
fn relationship_id(e: &BytesStart<'_>) -> Option<String> {
    e.attributes()
        .with_checks(false)
        .flatten()
        .find(|a| a.key.as_ref().ends_with(":id"))
        .and_then(|a| {
            Some(
                a.normalized_value(quick_xml::XmlVersion::Implicit1_0)
                    .ok()?
                    .into_owned(),
            )
        })
}
/// On/off properties are on when present, unless their value says otherwise.
fn enabled(e: &BytesStart<'_>) -> bool {
    !attribute(e, "val").is_some_and(|v| matches!(v.as_str(), "0" | "false" | "off" | "none"))
}

#[derive(Clone, Copy, Default)]
struct ParagraphStyle {
    heading: bool,
    list: bool,
}
#[derive(Default)]
struct Paragraph {
    style: ParagraphStyle,
    level: usize,
    runs: Vec<(String, Ink)>,
}
impl Paragraph {
    fn push(&mut self, text: &str, ink: Ink) {
        match self.runs.last_mut() {
            Some((last, same)) if *same == ink => last.push_str(text),
            _ => self.runs.push((text.into(), ink)),
        }
    }
    /// Wrap whole words even where the document splits one across differently styled runs.
    fn write(&self, store: &mut Store, width: u16) -> Result<()> {
        paragraph(store)?;
        store.write(&"  ".repeat(self.level.min(8)), Ink::default(), None)?;
        if self.style.list {
            store.write("• ", ACCENT, None)?;
        }
        let text: String = self.runs.iter().map(|(text, _)| text.as_str()).collect();
        let mut runs = self.runs.iter();
        let mut run: (&str, Ink) = ("", Ink::default());
        for word in text.split_inclusive(char::is_whitespace) {
            let size = word.trim_end().width() as u64;
            if store.column() > 0 && store.column() + size > u64::from(width.max(1)) {
                store.newline()?;
            }
            let mut left = word.len();
            while left > 0 {
                if run.0.is_empty() {
                    let Some((text, ink)) = runs.next() else {
                        break;
                    };
                    run = (text, if self.style.heading { ACCENT } else { *ink });
                    continue;
                }
                let (part, rest) = run.0.split_at(left.min(run.0.len()));
                store.write(part, run.1, Some(width))?;
                left -= part.len();
                run.0 = rest;
            }
        }
        store.newline()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Flow {
    Document,
    Slide,
    Notes,
}
/// Paragraphs and tables of a Word body, a slide or its notes: all three share element names.
fn flow<R: std::io::BufRead>(
    xml: &mut Xml<R>,
    flow: Flow,
    styles: &HashMap<String, ParagraphStyle>,
    links: &HashMap<String, Relationship>,
    store: &mut Store,
    width: u16,
) -> Result<()> {
    let mut buffer = Vec::new();
    let mut skipped = 0usize;
    // A text box nests paragraphs and runs inside a run.
    let mut paragraphs: Vec<Paragraph> = Vec::new();
    let mut inks: Vec<Ink> = Vec::new();
    let mut targets: Vec<Option<String>> = Vec::new();
    let mut in_paragraph_properties = false;
    let mut in_run_properties = false;
    let mut in_text = false;
    let mut tables = 0usize;
    let mut row = Paragraph::default();
    let mut cells = 0;
    let mut title = false;
    // Notes pages repeat the slide image, number and date; only the body is wanted.
    let mut muted = flow == Flow::Notes;
    loop {
        match xml.next(&mut buffer)? {
            Event::Eof => break,
            Event::Start(e) => {
                let name = e.local_name();
                if skipped > 0 {
                    skipped += 1;
                    continue;
                }
                match name.as_ref() {
                    // Compatibility copies, tracked deletions, former formatting, field codes.
                    "Fallback" | "del" | "moveFrom" | "delText" | "instrText" | "rPrChange"
                    | "pPrChange" => skipped = 1,
                    "sp" => {
                        title = false;
                        muted = flow == Flow::Notes;
                    }
                    "ph" => {
                        let kind = attribute(&e, "type").unwrap_or_default();
                        title = matches!(kind.as_str(), "title" | "ctrTitle");
                        muted = match flow {
                            Flow::Notes => kind != "body",
                            _ => matches!(kind.as_str(), "sldNum" | "dt" | "ftr"),
                        };
                    }
                    "tbl" => {
                        tables += 1;
                        if tables == 1 {
                            paragraph(store)?;
                        }
                    }
                    "tr" if tables == 1 => {
                        row = Paragraph::default();
                        cells = 0;
                    }
                    "tc" if tables == 1 => {
                        if cells > 0 {
                            row.push(" │ ", ACCENT);
                        }
                        cells += 1;
                    }
                    "p" => {
                        let mut p = Paragraph::default();
                        p.style.heading = title;
                        paragraphs.push(p);
                    }
                    "pPr" => {
                        in_paragraph_properties = true;
                        if flow != Flow::Document
                            && let Some(p) = paragraphs.last_mut()
                        {
                            p.level = attribute(&e, "lvl")
                                .and_then(|v| v.parse().ok())
                                .unwrap_or(0);
                        }
                    }
                    "pStyle" => {
                        if let (Some(p), Some(id)) = (paragraphs.last_mut(), attribute(&e, "val")) {
                            p.style = styles.get(&id).copied().unwrap_or_default();
                        }
                    }
                    "numId" if in_paragraph_properties => {
                        if let Some(p) = paragraphs.last_mut() {
                            p.style.list = enabled(&e);
                        }
                    }
                    "ilvl" if in_paragraph_properties => {
                        if let Some(p) = paragraphs.last_mut() {
                            p.level = attribute(&e, "val")
                                .and_then(|v| v.parse().ok())
                                .unwrap_or(0);
                        }
                    }
                    "buChar" | "buAutoNum" if in_paragraph_properties => {
                        if let Some(p) = paragraphs.last_mut() {
                            p.style.list = true;
                        }
                    }
                    "hyperlink" => targets.push(
                        relationship_id(&e)
                            .and_then(|id| links.get(&id))
                            .filter(|r| r.external)
                            .map(|r| r.target.clone()),
                    ),
                    "r" | "fld" => inks.push(if targets.is_empty() {
                        Ink::default()
                    } else {
                        Ink { flags: 4, ..ACCENT }
                    }),
                    "rPr" if !in_paragraph_properties => {
                        in_run_properties = true;
                        if flow != Flow::Document
                            && let Some(ink) = inks.last_mut()
                        {
                            for (name, bit) in [("b", 1), ("i", 2), ("u", 4), ("strike", 8)] {
                                if attribute(&e, name).is_some_and(|v| {
                                    !matches!(v.as_str(), "0" | "false" | "none" | "noStrike")
                                }) {
                                    ink.flags |= bit;
                                }
                            }
                        }
                    }
                    name @ ("b" | "i" | "u" | "strike") if in_run_properties => {
                        let bit = match name {
                            "b" => 1,
                            "i" => 2,
                            "u" => 4,
                            _ => 8,
                        };
                        if let Some(ink) = inks.last_mut()
                            && enabled(&e)
                        {
                            ink.flags |= bit;
                        }
                    }
                    "t" => in_text = true,
                    name @ ("tab" | "br" | "cr" | "noBreakHyphen" | "blip")
                        if !in_paragraph_properties =>
                    {
                        let text = match name {
                            "tab" => "    ",
                            "noBreakHyphen" => "-",
                            "blip" => "[Image]",
                            // A line break would tear a table row apart.
                            _ if tables > 0 => " ",
                            _ => "\n",
                        };
                        if !muted && let Some(p) = paragraphs.last_mut() {
                            p.push(text, inks.last().copied().unwrap_or_default());
                        }
                    }
                    _ => {}
                }
            }
            Event::End(e) => {
                if skipped > 0 {
                    skipped -= 1;
                    continue;
                }
                match e.local_name().as_ref() {
                    "p" => {
                        let Some(p) = paragraphs.pop() else {
                            continue;
                        };
                        if muted {
                            continue;
                        }
                        if tables > 0 {
                            let empty = p.runs.iter().all(|(text, _)| text.trim().is_empty());
                            let separated =
                                row.runs.last().is_none_or(|(text, _)| text.ends_with(' '));
                            if !empty && !separated {
                                row.push(" ", Ink::default());
                            }
                            for (text, ink) in p.runs {
                                row.push(&text, ink);
                            }
                        } else {
                            p.write(store, width)?;
                        }
                    }
                    "tr" if tables == 1 => std::mem::take(&mut row).write(store, width)?,
                    "tbl" => tables = tables.saturating_sub(1),
                    "sp" => {
                        title = false;
                        muted = flow == Flow::Notes;
                    }
                    "pPr" => in_paragraph_properties = false,
                    "rPr" => in_run_properties = false,
                    "r" | "fld" => {
                        inks.pop();
                    }
                    "hyperlink" => {
                        if let Some(Some(target)) = targets.pop()
                            && let Some(p) = paragraphs.last_mut()
                        {
                            p.push(&format!(" ({target})"), Ink::default());
                        }
                    }
                    "t" => in_text = false,
                    _ => {}
                }
            }
            event if in_text && skipped == 0 && !muted => {
                let Some(p) = paragraphs.last_mut() else {
                    continue;
                };
                let ink = inks.last().copied().unwrap_or_default();
                match event {
                    Event::Text(text) => p.push(&text.xml10_content(), ink),
                    Event::CData(text) => p.push(&text.xml10_content(), ink),
                    Event::GeneralRef(entity) => {
                        if let Some(c) = entity.resolve_char_ref()? {
                            p.push(c.encode_utf8(&mut [0; 4]), ink);
                        } else if let Some(text) =
                            quick_xml::escape::resolve_predefined_entity(&entity.xml10_content())
                        {
                            p.push(text, ink);
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// What a style says itself; anything left open comes from the style it is based on.
#[derive(Default)]
struct NamedStyle {
    heading: Option<bool>,
    list: Option<bool>,
    based_on: Option<String>,
}
/// Bounds inheritance, which a damaged document can make circular.
const MAX_PARENTS: usize = 64;
/// Headings and lists are usually declared by named styles rather than on each paragraph.
fn word_styles(package: &mut Package<'_>, name: &str) -> Result<HashMap<String, ParagraphStyle>> {
    let mut styles: HashMap<String, NamedStyle> = HashMap::new();
    let Some(mut xml) = package.part(name)? else {
        return Ok(HashMap::new());
    };
    let mut buffer = Vec::new();
    let mut current: Option<(String, NamedStyle)> = None;
    loop {
        match xml.next(&mut buffer)? {
            Event::Start(e) => match (e.local_name().as_ref(), &mut current) {
                ("style", _) => {
                    current = attribute(&e, "styleId").map(|id| (id, NamedStyle::default()));
                }
                ("name", Some((_, style))) => {
                    let name = attribute(&e, "val").unwrap_or_default().to_lowercase();
                    if name == "title" || name.starts_with("heading ") {
                        style.heading = Some(true);
                    }
                }
                ("basedOn", Some((_, style))) => style.based_on = attribute(&e, "val"),
                ("outlineLvl", Some((_, style))) => {
                    // Level 9 means body text.
                    let heading = attribute(&e, "val").is_some_and(|v| v != "9");
                    style.heading = Some(heading || style.heading == Some(true));
                }
                ("numId", Some((_, style))) => style.list = Some(enabled(&e)),
                _ => {}
            },
            Event::End(e) if e.local_name().as_ref() == "style" => styles.extend(current.take()),
            Event::Eof => break,
            _ => {}
        }
    }
    let resolve = |style: &NamedStyle| {
        let (mut heading, mut list) = (style.heading, style.list);
        let mut parent = style.based_on.as_ref();
        for _ in 0..MAX_PARENTS {
            let Some(style) = parent.and_then(|id| styles.get(id)) else {
                break;
            };
            heading = heading.or(style.heading);
            list = list.or(style.list);
            parent = style.based_on.as_ref();
        }
        ParagraphStyle {
            heading: heading.unwrap_or_default(),
            list: list.unwrap_or_default(),
        }
    };
    Ok(styles
        .iter()
        .map(|(id, style)| (id.clone(), resolve(style)))
        .collect())
}
fn word(package: &mut Package<'_>, main: &str, store: &mut Store, width: u16) -> Result<()> {
    let links = package.relationships(main)?;
    let styles = match links.values().find(|r| r.kind == "styles" && !r.external) {
        Some(part) => word_styles(package, &part.target)?,
        None => HashMap::new(),
    };
    let mut xml = package.part(main)?.context("Document body is missing")?;
    flow(&mut xml, Flow::Document, &styles, &links, store, width)
}

fn powerpoint(package: &mut Package<'_>, main: &str, store: &mut Store, width: u16) -> Result<()> {
    let parts = package.relationships(main)?;
    let mut slides = Vec::new();
    {
        let mut xml = package.part(main)?.context("Presentation is missing")?;
        let mut buffer = Vec::new();
        loop {
            match xml.next(&mut buffer)? {
                Event::Start(e) if e.local_name().as_ref() == "sldId" => {
                    slides.extend(relationship_id(&e));
                }
                Event::Eof => break,
                _ => {}
            }
        }
    }
    let none = HashMap::new();
    for (index, id) in slides.iter().enumerate() {
        let Some(slide) = parts.get(id).filter(|r| !r.external) else {
            continue;
        };
        let links = package.relationships(&slide.target)?;
        if index > 0 {
            store.newline()?;
        }
        store.write(&format!("── Slide {} ", index + 1), ACCENT, None)?;
        if hidden_slide(package, &slide.target)? {
            store.write("(hidden) ", Ink::default(), None)?;
        }
        store.write("──\n", ACCENT, None)?;
        if let Some(mut xml) = package.part(&slide.target)? {
            flow(&mut xml, Flow::Slide, &none, &links, store, width)?;
        }
        let notes = links
            .values()
            .find(|r| r.kind == "notesSlide" && !r.external);
        if let Some(notes) = notes
            && let Some(mut xml) = package.part(&notes.target)?
        {
            store.write("Notes:\n", ACCENT, None)?;
            flow(&mut xml, Flow::Notes, &none, &HashMap::new(), store, width)?;
        }
    }
    Ok(())
}
fn hidden_slide(package: &mut Package<'_>, name: &str) -> Result<bool> {
    let Some(mut xml) = package.part(name)? else {
        return Ok(false);
    };
    let mut buffer = Vec::new();
    loop {
        match xml.next(&mut buffer)? {
            Event::Start(e) => {
                return Ok(attribute(&e, "show").is_some_and(|v| v == "0" || v == "false"));
            }
            Event::Eof => return Ok(false),
            _ => {}
        }
    }
}

/// The spreadsheet library loads shared strings whole, so check the entire package first.
fn measure(bytes: &[u8], ctx: &Context, limit: u64) -> Result<()> {
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).context("Damaged document")?;
    let mut remaining = limit;
    for index in 0..zip.len() {
        let mut part = Bounded {
            inner: zip.by_index(index)?,
            remaining: &mut remaining,
            ctx,
        };
        std::io::copy(&mut part, &mut std::io::sink())?;
    }
    Ok(())
}
type Row = (u32, Vec<(u32, String)>);
fn excel(bytes: &[u8], store: &mut Store, ctx: &Context) -> Result<()> {
    let mut book = Xlsx::new(Cursor::new(bytes)).context("Cannot read workbook")?;
    let sheets = book.sheets_metadata().to_vec();
    ensure!(!sheets.is_empty(), "Workbook has no sheets");
    for (index, sheet) in sheets.iter().enumerate() {
        if sheet.typ != SheetType::WorkSheet {
            continue;
        }
        if index > 0 {
            store.newline()?;
        }
        store.write(&format!("── {} ", sheet.name), ACCENT, None)?;
        if sheet.visible != SheetVisible::Visible {
            store.write("(hidden) ", Ink::default(), None)?;
        }
        store.write("──\n", ACCENT, None)?;
        let mut cells = book.worksheet_cells_reader(&sheet.name)?;
        let mut widths = HashMap::new();
        let mut first: Option<Vec<Row>> = Some(Vec::new());
        let mut row: Row = (0, Vec::new());
        loop {
            ctx.check()?;
            let cell = cells.next_cell()?;
            let ends = cell.as_ref().is_none_or(|c| c.get_position().0 != row.0);
            if ends && !row.1.is_empty() {
                let done = std::mem::take(&mut row);
                match &mut first {
                    Some(rows) => rows.push(done),
                    None => write_row(store, &done, &widths)?,
                }
            }
            if first
                .as_ref()
                .is_some_and(|r| cell.is_none() || r.len() == MEASURED_ROWS)
            {
                let rows = first.take().unwrap();
                for (column, text) in rows.iter().flat_map(|(_, cells)| cells) {
                    let width = widths.entry(*column).or_insert(4);
                    *width = text.width().clamp(*width, 32);
                }
                for row in &rows {
                    write_row(store, row, &widths)?;
                }
            }
            let Some(cell) = cell else { break };
            let (number, column) = cell.get_position();
            row.0 = number;
            let text = display(cell.get_value());
            if !text.is_empty() {
                row.1.push((column, text));
            }
        }
    }
    Ok(())
}
fn write_row(store: &mut Store, (row, cells): &Row, widths: &HashMap<u32, usize>) -> Result<()> {
    let width = |column: u32| widths.get(&column).copied().unwrap_or(4);
    store.write(&format!("{:>6}", row + 1), super::text::muted(), None)?;
    let mut next = 0;
    let mut pad = 0;
    for (column, text) in cells {
        if column.saturating_sub(next) > MAX_GAP {
            store.write(&" ".repeat(pad), Ink::default(), None)?;
            store.write(&format!(" … {}: ", letters(*column)), ACCENT, None)?;
        } else {
            for empty in next..*column {
                store.write(&" ".repeat(pad), Ink::default(), None)?;
                store.write(" │ ", ACCENT, None)?;
                pad = width(empty);
            }
            store.write(&" ".repeat(pad), Ink::default(), None)?;
            store.write(" │ ", ACCENT, None)?;
        }
        store.write(text, Ink::default(), None)?;
        pad = width(*column).saturating_sub(text.width());
        next = column.saturating_add(1);
    }
    store.newline()
}
fn letters(mut column: u32) -> String {
    let mut name = Vec::new();
    loop {
        name.insert(0, b'A' + (column % 26) as u8);
        if column < 26 {
            return String::from_utf8_lossy(&name).into_owned();
        }
        column = column / 26 - 1;
    }
}
fn display(value: &DataRef<'_>) -> String {
    let text = match value {
        DataRef::Empty => String::new(),
        DataRef::Int(v) => v.to_string(),
        DataRef::Float(v) => v.to_string(),
        DataRef::String(v) | DataRef::DateTimeIso(v) | DataRef::DurationIso(v) => v.clone(),
        DataRef::SharedString(v) => (*v).into(),
        DataRef::Bool(v) => if *v { "TRUE" } else { "FALSE" }.into(),
        DataRef::Error(v) => v.to_string(),
        DataRef::DateTime(v) if v.is_duration() => {
            let seconds = (v.as_f64() * 86_400.0).round() as i64;
            let sign = if seconds < 0 { "-" } else { "" };
            let s = seconds.unsigned_abs();
            format!("{sign}{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
        }
        DataRef::DateTime(v) => match v.as_datetime() {
            Some(date) if v.as_f64() < 1.0 => date.format("%H:%M:%S").to_string(),
            Some(date) if v.as_f64().fract() == 0.0 => date.format("%Y-%m-%d").to_string(),
            Some(date) => date.format("%Y-%m-%d %H:%M:%S").to_string(),
            None => v.to_string(),
        },
    };
    // One row per spreadsheet row, whatever a cell contains.
    text.replace(['\r', '\n', '\t'], " ")
}
