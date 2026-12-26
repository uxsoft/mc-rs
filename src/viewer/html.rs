//! HTML as styled, wrapped text. Scripts, styles and referenced content are never loaded.
use super::{
    store::{Ink, Store},
    text::{ACCENT, CODE, MUTED},
};
use crate::vfs::Context;
use anyhow::{Result, ensure};
use encoding_rs::{Encoding, UTF_8};
use html2text::{Element, Handle, RcDom, render::RichAnnotation};
use html5ever::{
    Attribute, ExpandedName, ParseOpts, QualName,
    interface::{ElementFlags, NodeOrText, QuirksMode, TreeSink},
    tendril::{StrTendril, TendrilSink},
    tree_builder::TreeBuilderOpts,
};
use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
};

/// A byte order mark wins, then a charset declared near the start, then the XML prolog of
/// XHTML, then UTF-8.
fn decode(bytes: &[u8]) -> Cow<'_, str> {
    let head = bytes[..bytes.len().min(1024)].to_ascii_lowercase();
    let prolog = if head.starts_with(b"<?xml") {
        let end = head.windows(2).position(|w| w == b"?>");
        &head[..end.unwrap_or(head.len())]
    } else {
        &[]
    };
    let declared = declared_encoding(&head, b"charset")
        .or_else(|| declared_encoding(prolog, b"encoding"))
        // A declaration readable as ASCII cannot itself be UTF-16.
        .map(Encoding::output_encoding);
    declared.unwrap_or(UTF_8).decode(bytes).0
}
/// The first known encoding assigned to `key`, as in `key=value` or `key = "value"`.
fn declared_encoding(head: &[u8], key: &[u8]) -> Option<&'static Encoding> {
    let at = head.windows(key.len()).enumerate();
    at.filter(|(_, w)| *w == key).find_map(|(at, _)| {
        let value = head[at + key.len()..].trim_ascii_start();
        let value = value.strip_prefix(b"=")?.trim_ascii_start();
        let value = value
            .strip_prefix(b"\"")
            .or(value.strip_prefix(b"'"))
            .unwrap_or(value)
            .trim_ascii_start();
        let end = value
            .iter()
            .position(|b| !(b.is_ascii_alphanumeric() || b"-_:.".contains(b)));
        Encoding::for_label(&value[..end.unwrap_or(value.len())])
    })
}

/// Parsing time grows with the square of the nesting depth, and rendering recurses.
const MAX_DEPTH: usize = 1000;
/// Input parsed between checks for cancellation and excessive depth.
const CHUNK: usize = 4096;

/// Builds html2text's document while measuring how deep the parser really nests elements.
struct Sink {
    dom: RcDom,
    /// Template contents are separate trees; this leads from their roots back to the template.
    templates: RefCell<HashMap<*const (), Handle>>,
    too_deep: Rc<Cell<bool>>,
}
impl Sink {
    /// Walks up from an element's parent, for at most `MAX_DEPTH` steps.
    fn check(&self, parent: &Handle, child: &NodeOrText<Handle>) {
        if self.too_deep.get()
            || !matches!(child, NodeOrText::AppendNode(node) if matches!(node.data, Element { .. }))
        {
            return;
        }
        let mut node = parent.clone();
        for _ in 0..MAX_DEPTH {
            let host = || {
                self.templates
                    .borrow()
                    .get(&Rc::as_ptr(&node).cast())
                    .cloned()
            };
            match node.get_parent().or_else(host) {
                Some(next) => node = next,
                None => return,
            }
        }
        self.too_deep.set(true);
    }
}
impl TreeSink for Sink {
    type Handle = Handle;
    type Output = RcDom;
    type ElemName<'a> = ExpandedName<'a>;
    fn finish(self) -> RcDom {
        self.dom
    }
    /// Discarded: a damaged file could otherwise collect millions of messages.
    fn parse_error(&self, _: Cow<'static, str>) {}
    fn get_document(&self) -> Handle {
        self.dom.get_document()
    }
    fn elem_name<'a>(&'a self, target: &'a Handle) -> ExpandedName<'a> {
        self.dom.elem_name(target)
    }
    fn create_element(&self, name: QualName, attrs: Vec<Attribute>, flags: ElementFlags) -> Handle {
        self.dom.create_element(name, attrs, flags)
    }
    fn create_comment(&self, text: StrTendril) -> Handle {
        self.dom.create_comment(text)
    }
    fn create_pi(&self, target: StrTendril, data: StrTendril) -> Handle {
        self.dom.create_pi(target, data)
    }
    fn append(&self, parent: &Handle, child: NodeOrText<Handle>) {
        self.check(parent, &child);
        self.dom.append(parent, child);
    }
    fn append_before_sibling(&self, sibling: &Handle, child: NodeOrText<Handle>) {
        if let Some(parent) = sibling.get_parent() {
            self.check(&parent, &child);
        }
        self.dom.append_before_sibling(sibling, child);
    }
    fn append_based_on_parent_node(
        &self,
        element: &Handle,
        previous: &Handle,
        child: NodeOrText<Handle>,
    ) {
        if element.get_parent().is_some() {
            self.append_before_sibling(element, child);
        } else {
            self.append(previous, child);
        }
    }
    fn append_doctype_to_document(&self, name: StrTendril, public: StrTendril, system: StrTendril) {
        self.dom.append_doctype_to_document(name, public, system);
    }
    fn get_template_contents(&self, target: &Handle) -> Handle {
        let contents = self.dom.get_template_contents(target);
        self.templates
            .borrow_mut()
            .insert(Rc::as_ptr(&contents).cast(), target.clone());
        contents
    }
    fn same_node(&self, x: &Handle, y: &Handle) -> bool {
        self.dom.same_node(x, y)
    }
    fn set_quirks_mode(&self, mode: QuirksMode) {
        self.dom.set_quirks_mode(mode);
    }
    fn add_attrs_if_missing(&self, target: &Handle, attrs: Vec<Attribute>) {
        self.dom.add_attrs_if_missing(target, attrs);
    }
    fn remove_from_parent(&self, target: &Handle) {
        self.dom.remove_from_parent(target);
    }
    fn reparent_children(&self, node: &Handle, new_parent: &Handle) {
        self.dom.reparent_children(node, new_parent);
    }
    fn is_mathml_annotation_xml_integration_point(&self, target: &Handle) -> bool {
        self.dom.is_mathml_annotation_xml_integration_point(target)
    }
}

fn parse(source: &str, ctx: &Context) -> Result<RcDom> {
    let too_deep = Rc::new(Cell::new(false));
    let sink = Sink {
        dom: RcDom::default(),
        templates: RefCell::default(),
        too_deep: too_deep.clone(),
    };
    let options = ParseOpts {
        tree_builder: TreeBuilderOpts {
            scripting_enabled: false,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut parser = html5ever::parse_document(sink, options);
    let mut rest = source;
    while !rest.is_empty() {
        ctx.check()?;
        let (chunk, after) = rest.split_at(rest.floor_char_boundary(CHUNK));
        parser.process(StrTendril::from_slice(chunk));
        ensure!(
            !too_deep.get(),
            "elements are nested more than {MAX_DEPTH} levels deep"
        );
        rest = after;
    }
    let dom = parser.finish();
    // Repairing misnested tags can move whole subtrees deeper, so measure the result as well.
    let mut nodes = vec![(dom.document.clone(), 0)];
    while let Some((node, depth)) = nodes.pop() {
        ensure!(
            depth <= MAX_DEPTH + 1,
            "elements are nested more than {MAX_DEPTH} levels deep"
        );
        nodes.extend(
            node.children
                .borrow()
                .iter()
                .map(|n| (n.clone(), depth + 1)),
        );
    }
    Ok(dom)
}

pub(super) fn render(bytes: &[u8], width: u16, ctx: &Context) -> Result<Store> {
    let source = decode(bytes);
    let config = html2text::config::rich()
        .link_footnotes(true)
        .allow_width_overflow();
    let dom = parse(&source, ctx)?;
    ctx.check()?;
    let tree = config.dom_to_render_tree(&dom)?;
    let lines = config.render_to_lines(tree, usize::from(width.max(1)))?;
    let mut store = Store::new()?;
    for line in lines {
        ctx.check()?;
        let mut heading = None;
        for part in line.tagged_strings() {
            let heading = *heading.get_or_insert_with(|| is_heading(&part.s));
            let mut ink = if heading { ACCENT } else { Ink::default() };
            for tag in &part.tag {
                match tag {
                    RichAnnotation::Link(_) => {
                        ink.rgb = ACCENT.rgb;
                        ink.flags |= 4;
                    }
                    RichAnnotation::Image(_) => ink.rgb = MUTED,
                    RichAnnotation::Strong => ink.flags |= 1,
                    RichAnnotation::Emphasis => ink.flags |= 2,
                    RichAnnotation::Strikeout => ink.flags |= 8,
                    RichAnnotation::Code | RichAnnotation::Preformat(_) => ink.rgb = CODE,
                    _ => {}
                }
            }
            store.write(&part.s, ink, None)?;
        }
        store.newline()?;
    }
    store.finish()?;
    Ok(store)
}
/// The renderer marks headings only with a Markdown-style prefix.
fn is_heading(text: &str) -> bool {
    let rest = text.trim_start_matches('#');
    (1..=6).contains(&(text.len() - rest.len())) && rest.starts_with(' ')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn too_deep(source: &str) -> bool {
        match parse(source, &Context::default()) {
            Ok(_) => false,
            Err(error) => {
                assert!(error.to_string().contains("nested more than"), "{error}");
                true
            }
        }
    }
    #[test]
    fn flat_documents_are_not_mistaken_for_nested_ones() {
        let many = |s: &str| s.repeat(5000);
        for flat in [
            many("<div>x</div>"),
            many("<p>x<br><img src=a>"),
            many("<b title='<i>'>x</B>"),
            many("<!-- <div> -->"),
            format!("<script>{}</script>", many("'<div>'")),
            format!("<iframe>{}</iframe>", many("<div>")),
            format!("<svg>{}</svg>", many("<path d='M0'/>")),
            many("a < b, <3, </>"),
            // Closing a cell or item also closes what was left open inside it.
            format!("<table>{}</table>", many("<tr><td><b>value</td></tr>")),
            format!("<ul>{}</ul>", many("<li><span>x</li>")),
        ] {
            assert!(!too_deep(&flat), "{}", &flat[..40]);
        }
    }
    #[test]
    fn real_nesting_is_refused_however_it_is_written() {
        let many = |s: &str| s.repeat(100_000);
        for (prefix, repeated) in [
            ("", "<div>"),
            ("", "<div></other>"),
            ("", "<div/>"),
            ("", "<ul><li>"),
            ("", "<table><tr><td>"),
            ("", "<optgroup>"),
            ("", "<template>"),
            ("", "<template><div>"),
            ("<svg>", "<g>"),
            ("<style>a</style>", "<b>"),
            ("<!-->", "<div>"),
            ("<!--->", "<div>"),
            ("<iframe><!--</iframe>", "<div>"),
            ("<noframes><!--</noframes>", "<div>"),
            ("<svg><div>", "<div/>"),
        ] {
            let started = std::time::Instant::now();
            assert!(
                too_deep(&(prefix.to_owned() + &many(repeated))),
                "{prefix}{repeated}"
            );
            assert!(
                started.elapsed().as_secs() < 10,
                "{prefix}{repeated}: not stopped early"
            );
        }
    }
    #[test]
    fn depth_limit_is_exact_and_parsing_can_be_cancelled() {
        // The document, html and body elements account for the difference.
        for (depth, refused) in [(MAX_DEPTH - 2, false), (MAX_DEPTH + 1, true)] {
            assert_eq!(too_deep(&"<div>".repeat(depth)), refused, "{depth}");
        }
        let ctx = Context::default();
        ctx.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(parse("<p>x", &ctx).is_err());
    }
}
