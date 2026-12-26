//! SVG, HTML and Office previews: content, isolation, limits and the source view.
use super::{
    tests::{local, request, row, source, wait},
    *,
};
use std::{net::TcpListener, path::Path};

fn zipped(parts: &[(&str, &str)]) -> Vec<u8> {
    let mut zip = ::zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, content) in parts {
        zip.start_file(*name, ::zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(content.as_bytes()).unwrap();
    }
    zip.finish().unwrap().into_inner()
}
fn relationships(entries: &[(&str, &str, &str)]) -> String {
    let entries: String = entries
        .iter()
        .map(|(id, kind, target)| {
            let mode = if target.starts_with("http") { "External" } else { "Internal" };
            format!("<Relationship Id='{id}' Type='http://x/{kind}' Target='{target}' TargetMode='{mode}'/>")
        })
        .collect();
    format!(
        "<Relationships xmlns='http://schemas.openxmlformats.org/package/2006/relationships'>{entries}</Relationships>"
    )
}
fn docx(body: &str) -> Vec<u8> {
    zipped(&[
        (
            "_rels/.rels",
            &relationships(&[("r1", "officeDocument", "word/document.xml")]),
        ),
        (
            "word/_rels/document.xml.rels",
            &relationships(&[
                ("s", "styles", "styles.xml"),
                ("l", "hyperlink", "https://example.com/a"),
            ]),
        ),
        (
            "word/styles.xml",
            "<w:styles xmlns:w='w'><w:style w:styleId='N1'><w:name w:val='heading 1'/></w:style></w:styles>",
        ),
        (
            "word/document.xml",
            &format!(
                "<w:document xmlns:w='w' xmlns:r='r' xmlns:mc='m'><w:body>{body}</w:body></w:document>"
            ),
        ),
    ])
}
fn xlsx(rows: &str) -> Vec<u8> {
    let main = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
    let office = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
    let relations =
        |entries: &[(&str, &str, &str)]| relationships(entries).replace("http://x", office);
    zipped(&[
        (
            "_rels/.rels",
            &relations(&[("r1", "officeDocument", "xl/workbook.xml")]),
        ),
        (
            "xl/workbook.xml",
            &format!(
                "<workbook xmlns='{main}' xmlns:r='{office}'><sheets><sheet name='Budget' sheetId='1' r:id='a'/><sheet name='Secret' sheetId='2' state='hidden' r:id='b'/></sheets></workbook>"
            ),
        ),
        (
            "xl/_rels/workbook.xml.rels",
            &relations(&[
                ("a", "worksheet", "worksheets/sheet1.xml"),
                ("b", "worksheet", "worksheets/sheet2.xml"),
                ("c", "sharedStrings", "sharedStrings.xml"),
                ("d", "styles", "styles.xml"),
            ]),
        ),
        (
            "xl/sharedStrings.xml",
            &format!("<sst xmlns='{main}'><si><t>Rent &amp; food</t></si></sst>"),
        ),
        (
            "xl/styles.xml",
            &format!(
                "<styleSheet xmlns='{main}'><cellXfs><xf numFmtId='0'/><xf numFmtId='14'/></cellXfs></styleSheet>"
            ),
        ),
        (
            "xl/worksheets/sheet1.xml",
            &format!("<worksheet xmlns='{main}'><sheetData>{rows}</sheetData></worksheet>"),
        ),
        (
            "xl/worksheets/sheet2.xml",
            &format!("<worksheet xmlns='{main}'><sheetData/></worksheet>"),
        ),
    ])
}
fn pptx() -> Vec<u8> {
    let shape = |kind: &str, text: &str| {
        format!(
            "<p:sp><p:nvSpPr><p:nvPr><p:ph type='{kind}'/></p:nvPr></p:nvSpPr><p:txBody><a:p><a:r><a:rPr b='1'/><a:t>{text}</a:t></a:r></a:p></p:txBody></p:sp>"
        )
    };
    let table = "<a:tbl><a:tr><a:tc><a:p><a:r><a:t>left</a:t></a:r></a:p></a:tc><a:tc><a:p><a:r><a:t>right</a:t></a:r></a:p></a:tc></a:tr></a:tbl>";
    zipped(&[
        (
            "_rels/.rels",
            &relationships(&[("r1", "officeDocument", "ppt/presentation.xml")]),
        ),
        (
            "ppt/presentation.xml",
            "<p:presentation xmlns:p='p' xmlns:r='r'><p:sldIdLst><p:sldId id='256' r:id='two'/><p:sldId id='257' r:id='one'/></p:sldIdLst></p:presentation>",
        ),
        (
            "ppt/_rels/presentation.xml.rels",
            &relationships(&[
                ("one", "slide", "slides/slide1.xml"),
                ("two", "slide", "/ppt/slides/slide2.xml"),
            ]),
        ),
        (
            "ppt/slides/slide1.xml",
            &format!(
                "<p:sld xmlns:p='p' xmlns:a='a' show='0'>{}{table}</p:sld>",
                shape("title", "Second title")
            ),
        ),
        (
            "ppt/slides/slide2.xml",
            &format!(
                "<p:sld xmlns:p='p' xmlns:a='a'>{}{}</p:sld>",
                shape("title", "First title"),
                shape("sldNum", "NUMBER")
            ),
        ),
        (
            "ppt/slides/_rels/slide2.xml.rels",
            &relationships(&[("n", "notesSlide", "../notesSlides/notes1.xml")]),
        ),
        (
            "ppt/notesSlides/notes1.xml",
            &format!(
                "<p:notes xmlns:p='p' xmlns:a='a'>{}{}</p:notes>",
                shape("hdr", "HEADER"),
                shape("body", "Speak slowly")
            ),
        ),
    ])
}

fn opened(name: &str, bytes: &[u8]) -> Source {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    std::fs::write(&path, bytes).unwrap();
    let shared = source();
    load(
        local(&path),
        &Context::default(),
        &shared,
        &AtomicU64::new(0),
    )
    .unwrap();
    shared.into_inner().unwrap()
}
fn shown(state: &Source, r: Request, cache: &mut RenderCache) -> Reply {
    render(r, state, cache, &Picker::halfblocks(), &Context::default()).unwrap()
}
fn wide() -> Request {
    Request {
        width: 200,
        height: 200,
        ..request()
    }
}
fn text(reply: &Reply) -> String {
    reply.lines.iter().map(|l| row(l) + "\n").collect()
}
fn preview(name: &str, bytes: &[u8]) -> String {
    let reply = shown(&opened(name, bytes), wide(), &mut RenderCache::default());
    assert_eq!(reply.note, None, "{name}");
    text(&reply)
}
/// Fails the test if anything connects.
fn listener() -> (TcpListener, String) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    (listener, url)
}
fn assert_untouched(listener: &TcpListener) {
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}
fn color_at(tree: &resvg::usvg::Tree, x: u32, y: u32) -> [u8; 4] {
    svg::render(tree, 1.0)
        .unwrap()
        .into_rgba8()
        .get_pixel(x, y)
        .0
}

#[test]
fn documents_are_detected_by_content_and_name() {
    let detect = |name: &str, bytes: &[u8]| detect(Path::new(name), bytes);
    let zip = b"PK\x03\x04rest\0";
    for (names, kind) in [
        ("docx docm dotx dotm DOCX", Office::Word),
        ("xlsx xlsm xltx xltm", Office::Excel),
        ("pptx pptm potx potm ppsx ppsm", Office::PowerPoint),
    ] {
        for extension in names.split(' ') {
            assert_eq!(detect(&format!("a.{extension}"), zip), Format::Office(kind));
        }
    }
    assert_eq!(detect("a.zip", zip), Format::Binary);
    assert_eq!(
        detect("a.docx", b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1\0"),
        Format::Binary
    );
    assert_eq!(detect("a.docx", b"plain text"), Format::Text);
    for name in ["a.html", "a.HTM", "a.xhtml"] {
        assert_eq!(detect(name, b"hello"), Format::Html);
    }
    assert_eq!(
        detect("page", b"\xef\xbb\xbf\n<!-- x --><!DOCTYPE HTML><p>"),
        Format::Html
    );
    assert_eq!(detect("page", b"<HTML lang=en>"), Format::Html);
    assert_eq!(detect("a.SVG", b"<svg/>"), Format::Svg);
    assert_eq!(
        detect("a", b"<?xml version='1.0'?>\n<!-- x -->\n<svg/>"),
        Format::Svg
    );
    for xml in [
        &b"<?xml version='1.0'?><note/>"[..],
        b"<!-- open",
        b"<?xml",
        "<své".as_bytes(),
    ] {
        assert!(!matches!(detect("a", xml), Format::Svg | Format::Html));
    }
    // A name with another extension keeps its own language.
    assert!(matches!(detect("a.php", b"<html>"), Format::Code(_)));
}

#[test]
fn svg_draws_on_white_and_never_loads_external_references() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("red.png");
    image::RgbImage::from_pixel(8, 8, image::Rgb([255, 0, 0]))
        .save(&file)
        .unwrap();
    let (listener, url) = listener();
    let png = base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        std::fs::read(&file).unwrap(),
    );
    let path = file.display();
    let tree = svg::parse(
        format!(
            "<svg xmlns='http://www.w3.org/2000/svg' xmlns:x='http://www.w3.org/1999/xlink' width='50' height='10'>
            <style>@import url({url}/style.css);</style>
            <rect width='10' height='10' fill='#0000ff'/>
            <image x='10' width='10' height='10' href='{path}'/>
            <image x='20' width='10' height='10' x:href='file://{path}'/>
            <image x='30' width='10' height='10' href='{url}/a.png'/>
            <image x='40' width='10' height='10' href='data:image/png;base64,{png}'/></svg>"
        )
        .as_bytes(),
    )
    .unwrap();
    assert_eq!(color_at(&tree, 5, 5), [0, 0, 255, 255]);
    for x in [15, 25, 35] {
        assert_eq!(color_at(&tree, x, 5), [255; 4], "external image at {x}");
    }
    assert_eq!(color_at(&tree, 45, 5), [255, 0, 0, 255]);
    assert_untouched(&listener);
    assert!(svg::parse(b"<svg").is_err());
    // A huge drawing still fits the screen, but cannot be rasterized past the pixel limit.
    let huge =
        svg::parse(b"<svg xmlns='http://www.w3.org/2000/svg' width='90000' height='90000'/>")
            .unwrap();
    assert!(svg::render(&huge, 1.0).is_err());
    assert!(svg::render(&huge, 0.01).is_ok());
}

#[test]
fn svg_text_uses_installed_fonts() {
    let tree = svg::parse(b"<svg xmlns='http://www.w3.org/2000/svg' width='60' height='30'><text x='2' y='22' font-size='20'>MMM</text></svg>").unwrap();
    let drawn = svg::render(&tree, 1.0).unwrap().into_rgba8();
    // Minimal CI images may have no fonts at all; then only the absence of a crash matters.
    let mut fonts = resvg::usvg::fontdb::Database::new();
    fonts.load_system_fonts();
    assert!(fonts.is_empty() || drawn.pixels().any(|p| p.0[0] < 100));
}

#[test]
fn svg_view_zooms_and_switches_to_source_and_back() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.svg");
    std::fs::write(&path, "<svg xmlns='http://www.w3.org/2000/svg' width='10' height='10'>\n<rect width='10' height='10' fill='red'/>\n</svg>\n").unwrap();
    let mut viewer = Viewer::open(local(&path), Context::default(), Picker::halfblocks());
    viewer.resize(40, 12);
    wait(&mut viewer, Viewer::has_image);
    let rows = viewer.current.total;
    viewer.key(KeyEvent::from(KeyCode::Char('+')));
    wait(&mut viewer, |v| v.current.total > rows);
    viewer.key(KeyEvent::from(KeyCode::Char('s')));
    wait(&mut viewer, |v| v.current.total == 3 && !v.has_image());
    assert!(row(&viewer.current.lines[1]).contains("<rect"));
    assert!(viewer.redraw, "the image must be cleared from the terminal");
    let before = *viewer.desired.lock().unwrap();
    viewer.key(KeyEvent::from(KeyCode::Char('+')));
    assert_eq!(
        *viewer.desired.lock().unwrap(),
        before,
        "source has no zoom"
    );
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(110, 12)).unwrap();
    let mut screen = |viewer: &mut Viewer| {
        terminal.draw(|frame| viewer.draw(frame)).unwrap();
        terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect::<String>()
    };
    let source = screen(&mut viewer);
    assert!(source.contains("SVG source") && source.contains("s Rendered"));
    viewer.key(KeyEvent::from(KeyCode::Char('s')));
    wait(&mut viewer, |v| v.has_image() && v.graphics);
    assert_eq!(viewer.desired.lock().unwrap().zoom, 0);
    let rendered = screen(&mut viewer);
    assert!(rendered.contains("s Source") && !rendered.contains("PDF page"));
}

#[test]
fn html_is_readable_text_without_scripts_or_requests() {
    let (listener, url) = listener();
    let page = format!(
        "<!doctype html><html><head><title>T</title><style>p {{ color: red }}</style>
        <link rel=stylesheet href='{url}/a.css'><script src='{url}/a.js'>SCRIPT()</script></head>
        <body><h1>Big heading</h1><p>Some <b>bold</b> and <a href='https://example.com/x'>a link</a>.</p>
        <ul><li>first<li>second</ul><table><tr><th>K<th>V<tr><td>one<td>two</table>
        <img src='{url}/a.png' alt='A cat'><iframe src='{url}/f'></iframe><p>esc\x1b[31m</p></body></html>"
    );
    let state = opened("a.html", page.as_bytes());
    let mut cache = RenderCache::default();
    let reply = shown(&state, wide(), &mut cache);
    let shown_text = text(&reply);
    for expected in [
        "Big heading",
        "bold",
        "a link",
        "https://example.com/x",
        "first",
        "one",
        "two",
        "A cat",
    ] {
        assert!(shown_text.contains(expected), "{expected}: {shown_text}");
    }
    for unwanted in ["SCRIPT", "color", "\x1b", "a.png"] {
        assert!(!shown_text.contains(unwanted), "{unwanted}: {shown_text}");
    }
    let heading = reply
        .lines
        .iter()
        .find(|l| row(l).contains("Big heading"))
        .unwrap();
    assert!(
        heading
            .spans
            .iter()
            .any(|s| s.style.fg == Some(Color::Rgb(96, 210, 190)))
    );
    let narrow = shown(
        &state,
        Request {
            width: 24,
            height: 200,
            ..request()
        },
        &mut cache,
    );
    assert!(narrow.total > reply.total);
    let code = shown(
        &state,
        Request {
            source: true,
            ..wide()
        },
        &mut cache,
    );
    assert!(text(&code).contains("SCRIPT()"));
    assert_untouched(&listener);
}

#[test]
fn html_uses_its_declared_encoding() {
    for (bytes, expected) in [
        (
            &b"<meta charset=windows-1250><p>\x9elu\x9d"[..],
            "\u{17e}lu\u{165}",
        ),
        (
            b"<meta http-equiv=x content=\"text/html; charset='iso-8859-1'\"><p>\xe9t\xe9",
            "été",
        ),
        ("\u{feff}<meta charset=latin1><p>žluť".as_bytes(), "žluť"),
        ("<p>žluť".as_bytes(), "žluť"),
        (b"<meta charset = \"windows-1250\"><p>\x9elu\x9d", "žluť"),
        ("<meta charset=utf-16><p>žluť".as_bytes(), "žluť"),
        ("<meta charset=bogus><p>žluť".as_bytes(), "žluť"),
    ] {
        let page = preview("a.html", bytes);
        assert!(page.contains(expected), "{page}");
    }
}

#[test]
fn word_text_keeps_structure_and_drops_deleted_and_duplicate_content() {
    let body = "<w:p><w:pPr><w:pStyle w:val='N1'/></w:pPr><w:r><w:t>Report</w:t></w:r></w:p>
        <w:p><w:r><w:rPr><w:b/><w:i w:val='0'/></w:rPr><w:t>Bo</w:t></w:r><w:r><w:t>ld &amp; &#x17E;</w:t></w:r>
        <w:del><w:r><w:delText>GONE</w:delText><w:t>GONE</w:t></w:r></w:del><w:r><w:instrText>PAGE</w:instrText></w:r></w:p>
        <w:p><w:pPr><w:numPr><w:ilvl w:val='1'/><w:numId w:val='4'/></w:numPr></w:pPr><w:hyperlink r:id='l'><w:r><w:t>item</w:t></w:r></w:hyperlink></w:p>
        <mc:AlternateContent><mc:Choice><w:p><w:r><w:t>Boxed</w:t></w:r></w:p></mc:Choice><mc:Fallback><w:p><w:r><w:t>Boxed</w:t></w:r></w:p></mc:Fallback></mc:AlternateContent>
        <w:tbl><w:tr><w:tc><w:p><w:r><w:t>a</w:t></w:r></w:p><w:p><w:r><w:t>b</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>c</w:t></w:r></w:p></w:tc></w:tr></w:tbl>";
    let bytes = docx(body);
    let reply = shown(
        &opened("a.docx", &bytes),
        wide(),
        &mut RenderCache::default(),
    );
    assert_eq!(
        text(&reply),
        "Report\nBold & \u{17e}\n  • item (https://example.com/a)\nBoxed\na b │ c\n"
    );
    assert_eq!(
        reply.lines[0].spans[0].style.fg,
        Some(Color::Rgb(96, 210, 190))
    );
    let bold = &reply.lines[1].spans[0];
    assert_eq!(bold.content, "Bo");
    assert_eq!(bold.style.add_modifier, ratatui::style::Modifier::BOLD);
    // A word split across runs wraps as one word.
    let body =
        "<w:p><w:r><w:t>aaaa bb</w:t></w:r><w:r><w:rPr><w:b/></w:rPr><w:t>bb cc</w:t></w:r></w:p>";
    let narrow = Request { width: 8, ..wide() };
    let reply = shown(
        &opened("a.docx", &docx(body)),
        narrow,
        &mut RenderCache::default(),
    );
    assert_eq!(text(&reply), "aaaa \nbbbb cc\n");
}

#[test]
fn sheets_show_values_dates_gaps_and_the_last_possible_cell() {
    let rows = "<row r='1'><c r='A1' t='s'><v>0</v></c><c r='C1'><v>12.5</v></c></row>
        <row r='2'><c r='A2' s='1'><v>44197</v></c><c r='B2' t='b'><v>1</v></c></row>
        <row r='1048576'><c r='XFD1048576' t='inlineStr'><is><t>far</t></is></c></row>";
    let started = Instant::now();
    let shown_text = preview("a.xlsx", &xlsx(rows));
    assert!(started.elapsed() < Duration::from_secs(5));
    let lines: Vec<_> = shown_text.lines().collect();
    assert_eq!(lines[0], "── Budget ──");
    assert_eq!(lines[1], "     1 │ Rent & food │      │ 12.5");
    assert_eq!(lines[2], "     2 │ 2021-01-01  │ TRUE");
    assert_eq!(lines[3], "1048576 … XFD: far");
    assert!(shown_text.contains("── Secret (hidden) ──"));
}

#[test]
fn slides_follow_presentation_order_with_notes() {
    assert_eq!(
        preview("a.pptx", &pptx()),
        "── Slide 1 ──\nFirst title\nNotes:\nSpeak slowly\n\n── Slide 2 (hidden) ──\nSecond title\nleft │ right\n"
    );
}

#[test]
fn broken_and_oversized_office_files_show_bytes_with_a_reason() {
    let mut cache = RenderCache::default();
    for bytes in [&b"PK\x03\x04broken"[..], &zipped(&[("other", "x")])] {
        for name in ["a.docx", "a.xlsx", "a.pptx"] {
            let reply = shown(&opened(name, bytes), wide(), &mut RenderCache::default());
            assert!(reply.plain && reply.note.unwrap().starts_with("Cannot render "));
            assert!(row(&reply.lines[0]).contains("50 4b 03 04"));
        }
    }
    let encrypted = opened("a.docx", b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1\0\0");
    assert!(
        encrypted
            .note
            .as_ref()
            .unwrap()
            .contains("Password-protected")
    );
    assert!(row(&shown(&encrypted, wide(), &mut cache).lines[0]).contains("d0 cf 11 e0"));
    // Compressed sizes are small and the declared sizes claim one byte: only real bytes count.
    let bulk = "<w:p><w:r><w:t>".to_owned() + &"x".repeat(300_000) + "</w:t></w:r></w:p>";
    for (kind, bytes) in [
        (Office::Word, docx(&bulk)),
        (
            Office::Excel,
            xlsx(&format!("<!--{}-->", "x".repeat(300_000))),
        ),
    ] {
        assert!(bytes.len() < 10_000);
        let mut lying = bytes.clone();
        let at = lying
            .windows(4)
            .enumerate()
            .filter(|(_, w)| *w == b"PK\x01\x02")
            .map(|(n, _)| n);
        for n in at.collect::<Vec<_>>() {
            if u32::from_le_bytes(lying[n + 24..n + 28].try_into().unwrap()) > 300_000 {
                lying[n + 24..n + 28].copy_from_slice(&1u32.to_le_bytes());
            }
        }
        assert_ne!(lying, bytes);
        for bytes in [bytes, lying] {
            let error = office::render_within(kind, &bytes, 80, &Context::default(), 200_000);
            assert!(error.is_err());
        }
    }
    let ctx = Context::default();
    ctx.cancel.store(true, Ordering::Relaxed);
    assert!(office::render(Office::Word, &docx(""), 80, &ctx).is_err());
}

#[test]
fn input_limits_count_real_bytes_and_keep_larger_files_complete() {
    // The same loader with a small limit; the real limits only change how long this takes.
    let limit = 200_000;
    for (format, code, start, end) in [
        (Format::Html, "HTML", "<p>start</p>\n", "\n<p>end</p>"),
        (
            Format::Svg,
            "XML",
            "<svg xmlns='http://www.w3.org/2000/svg'>\n",
            "\n</svg>",
        ),
    ] {
        assert!(format.source_limit().is_some());
        for (size, advertised) in [
            (limit, limit),
            (limit, 0),
            (limit + 1, limit + 1),
            (limit + 1, 0),
            (limit + 1, limit),
        ] {
            let mut bytes = start.as_bytes().to_vec();
            bytes.resize(size as usize - end.len(), b' ');
            for at in (100 + start.len()..bytes.len()).step_by(4000) {
                bytes[at] = b'\n';
            }
            bytes.extend_from_slice(end.as_bytes());
            let lines = bytes.split(|b| *b == b'\n').count() as u64;
            let shared = source();
            load_markup(
                bytes.as_slice(),
                format.clone(),
                Format::Code(code.into()),
                limit,
                advertised,
                &Context::default(),
                &shared,
                &AtomicU64::new(0),
            )
            .unwrap();
            let state = shared.into_inner().unwrap();
            let over = size > limit;
            assert_eq!(state.snapshot.is_none(), over, "{size} {advertised}");
            assert_eq!(state.note.is_some(), over);
            assert_eq!(state.bytes, size);
            let last = Request {
                top: u64::MAX,
                source: !over,
                ..request()
            };
            let reply = shown(&state, last, &mut RenderCache::default());
            assert_eq!(reply.total, lines);
            assert!(row(reply.lines.last().unwrap()).contains(end.trim()));
        }
    }
}

#[test]
fn deeply_nested_documents_never_crash() {
    let nested = |open: &str, close: &str| open.repeat(100_000) + "x" + &close.repeat(100_000);
    let svg = format!(
        "<svg xmlns='http://www.w3.org/2000/svg' width='9' height='9'>{}</svg>",
        nested("<g>", "</g>")
    );
    let word = docx(&nested("<w:p><w:r>", "</w:r></w:p>"));
    for (name, bytes) in [
        ("a.svg", svg.into_bytes()),
        ("div.html", nested("<div>", "</div>").into_bytes()),
        ("b.html", nested("<b>", "</b>").into_bytes()),
        ("list.html", nested("<ul><li>", "</li></ul>").into_bytes()),
        (
            "table.html",
            nested("<table><tr><td>", "</td></tr></table>").into_bytes(),
        ),
        ("a.docx", word),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        let started = Instant::now();
        // The real worker: its stack size is part of what is tested.
        let mut viewer = Viewer::open(local(&path), Context::default(), Picker::halfblocks());
        viewer.resize(80, 20);
        wait(&mut viewer, |v| v.has_image() || v.current.total > 0);
        assert!(
            viewer.current.error.is_none(),
            "{name}: {:?}",
            viewer.current.error
        );
        eprintln!("{name}: {:?} {:?}", started.elapsed(), viewer.current.note);
    }
}

#[test]
fn unrenderable_markup_falls_back_to_source() {
    let state = opened("a.svg", b"<svg>\n<broken\n");
    let mut cache = RenderCache::default();
    let reply = shown(&state, request(), &mut cache);
    assert!(reply.plain && reply.image.is_none());
    assert!(reply.note.unwrap().starts_with("Cannot render SVG"));
    assert_eq!(
        row(&reply.lines[1]).trim_start_matches([' ', '2']),
        "<broken"
    );
    assert!(cache.failed.is_some());
}

#[test]
fn closing_documents_releases_their_temporary_files() {
    for (name, bytes) in [
        ("a.html", b"<p>hello".repeat(50_000)),
        (
            "a.docx",
            docx(&"<w:p><w:r><w:t>hello</w:t></w:r></w:p>".repeat(50_000)),
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        for delay in [0, 20, 200] {
            let viewer = Viewer::open(local(&path), Context::default(), Picker::halfblocks());
            std::thread::sleep(Duration::from_millis(delay));
            let weak = Arc::downgrade(&viewer.source);
            drop(viewer);
            let deadline = Instant::now() + Duration::from_secs(20);
            while weak.upgrade().is_some() {
                assert!(Instant::now() < deadline, "{name}: worker kept its files");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
}

#[test]
fn xhtml_uses_the_encoding_of_its_xml_prolog() {
    for (bytes, expected) in [
        (
            &b"<?xml version=\"1.0\" encoding=\"iso-8859-2\"?><html><p>\xbelu\xbb</p></html>"[..],
            "žluť",
        ),
        (
            b"<?xml version='1.0' encoding = 'ISO-8859-2' ?><p>\xbelu\xbb",
            "žluť",
        ),
        (
            b"<?xml version='1.0'?><p title='encoding=iso-8859-2'>\xc5\xbe",
            "ž",
        ),
        (
            "\u{feff}<?xml version='1.0' encoding='iso-8859-2'?><p>ž".as_bytes(),
            "ž",
        ),
    ] {
        let page = preview("page.xhtml", bytes);
        assert!(page.contains(expected), "{page}");
    }
}

#[test]
fn deeply_nested_office_xml_is_refused_before_it_uses_much_memory() {
    let open = |tag: &str| docx(&tag.repeat(200_000));
    for bytes in [
        open("<w:p>"),
        open("<w:r>"),
        open("<w:hyperlink>"),
        open("<w:del>"),
        open("<x>"),
        zipped(&[("_rels/.rels", &"<x>".repeat(200_000))]),
    ] {
        let error = office::render(Office::Word, &bytes, 80, &Context::default());
        let error = error.err().unwrap().to_string();
        assert!(error.contains("nested more than"), "{error}");
    }
}

#[test]
fn word_styles_inherit_headings_and_lists() {
    let style = |id: &str, inner: &str| format!("<w:style w:styleId='{id}'>{inner}</w:style>");
    let based = |on: &str| format!("<w:basedOn w:val='{on}'/>");
    let styles = [
        style("Heading1", "<w:name w:val='heading 1'/>"),
        style("Chapter", &based("Heading1")),
        style("Sub", &based("Chapter")),
        style(
            "Body",
            &(based("Heading1") + "<w:pPr><w:outlineLvl w:val='9'/></w:pPr>"),
        ),
        style(
            "Bullets",
            "<w:pPr><w:numPr><w:numId w:val='3'/></w:numPr></w:pPr>",
        ),
        style("Item", &based("Bullets")),
        style(
            "NoItem",
            &(based("Bullets") + "<w:pPr><w:numPr><w:numId w:val='0'/></w:numPr></w:pPr>"),
        ),
        style("LoopA", &based("LoopB")),
        style("LoopB", &based("LoopA")),
        style("Orphan", &based("Missing")),
    ]
    .concat();
    let ids = [
        "Chapter", "Sub", "Body", "Item", "NoItem", "LoopA", "Orphan",
    ];
    let body: String = ids
        .iter()
        .map(|id| {
            format!("<w:p><w:pPr><w:pStyle w:val='{id}'/></w:pPr><w:r><w:t>{id}</w:t></w:r></w:p>")
        })
        .collect();
    let bytes = zipped(&[
        (
            "_rels/.rels",
            &relationships(&[("r", "officeDocument", "word/document.xml")]),
        ),
        (
            "word/_rels/document.xml.rels",
            &relationships(&[("s", "styles", "styles.xml")]),
        ),
        (
            "word/styles.xml",
            &format!("<w:styles xmlns:w='w'>{styles}</w:styles>"),
        ),
        (
            "word/document.xml",
            &format!("<w:document xmlns:w='w'>{body}</w:document>"),
        ),
    ]);
    let reply = shown(
        &opened("a.docx", &bytes),
        wide(),
        &mut RenderCache::default(),
    );
    assert_eq!(
        text(&reply),
        "Chapter\nSub\nBody\n• Item\nNoItem\nLoopA\nOrphan\n"
    );
    let accent = Some(Color::Rgb(96, 210, 190));
    for (line, id) in reply.lines.iter().zip(ids) {
        let heading = line.spans.last().unwrap().style.fg == accent;
        assert_eq!(heading, matches!(id, "Chapter" | "Sub"), "{id}");
    }
}

#[test]
fn long_lines_do_not_hide_why_a_file_opened_as_source() {
    let long = "<p>".to_owned() + &"x".repeat(LINE_LIMIT * 2) + "\n" + &"y".repeat(LINE_LIMIT * 2);
    let limit = long.len() as u64;
    for limit in [limit - 1, limit] {
        let shared = source();
        load_markup(
            long.as_bytes(),
            Format::Html,
            Format::Code("HTML".into()),
            limit,
            0,
            &Context::default(),
            &shared,
            &AtomicU64::new(0),
        )
        .unwrap();
        let state = shared.into_inner().unwrap();
        let plain = "Very long lines use plain styling";
        if limit < long.len() as u64 {
            let note = state.note.unwrap();
            assert!(note.starts_with("Source view: HTML larger than"), "{note}");
            assert_eq!(note.matches(plain).count(), 1, "{note}");
        } else {
            // The rendered view has no plain styling to explain.
            assert_eq!(state.note, None);
            assert_eq!(state.source_note.as_deref(), Some(plain));
        }
    }
}

#[test]
fn source_grows_on_screen_and_says_it_is_loading() {
    let dir = tempfile::tempdir().unwrap();
    // Both are slow to highlight; the first cannot be rendered, so it falls back by itself.
    let lines = "<g fill=\"red\" stroke='blue' class=\"a b c\"></g>\n".repeat(8_000);
    let start = "<svg xmlns='http://www.w3.org/2000/svg' width='9' height='9'>\n";
    for (name, bytes, toggle) in [
        ("broken.svg", format!("{start}<broken\n{lines}"), false),
        ("fine.svg", format!("{start}{lines}</svg>\n"), true),
    ] {
        let total = bytes.lines().count() as u64;
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        let mut viewer = Viewer::open(local(&path), Context::default(), Picker::halfblocks());
        viewer.resize(100, 12);
        if toggle {
            wait(&mut viewer, |v| v.source.lock().unwrap().format.is_some());
            viewer.key(KeyEvent::from(KeyCode::Char('s')));
        }
        wait(&mut viewer, |v| {
            v.current.total > 0 && !v.current.lines.is_empty()
        });
        let first = viewer.current.total;
        assert!(first < total, "{name}: indexed before it could be observed");
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 12)).unwrap();
        let mut header = |viewer: &mut Viewer| {
            terminal.draw(|frame| viewer.draw(frame)).unwrap();
            let cells = &terminal.backend().buffer().content[..100];
            cells.iter().map(|c| c.symbol()).collect::<String>()
        };
        let shown = header(&mut viewer);
        assert!(shown.contains("Loading"), "{name}: {shown}");
        // More rows arrive without a key press, while indexing is still running.
        wait(&mut viewer, |v| v.current.total > first);
        assert!(
            viewer.current.total < total,
            "{name}: only refreshed at the end"
        );
        wait(&mut viewer, |v| v.current.total == total);
        wait(&mut viewer, |v| v.source.lock().unwrap().done);
        assert!(!header(&mut viewer).contains("Loading"), "{name}");
    }
}
