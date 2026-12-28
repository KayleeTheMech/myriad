//! Parsing with a nesting bound: hostile pages cannot make html5ever's work quadratic.

use std::borrow::Cow;
use std::cell::{Cell, Ref};

use html5ever::tendril::{StrTendril, TendrilSink};
use html5ever::tree_builder::{ElementFlags, NodeOrText, QuirksMode, TreeSink};
use html5ever::{Attribute, QualName};
use scraper::{Html, HtmlTreeSink};

/// Bytes handed to the parser at a time, up to the next tag.
pub(super) const PIECE_BYTES: usize = 1024;

/// The document html5ever builds from `html`, and whether an element was nested deeper than
/// `max` (the `html` element at 1). The tree ends before the first such element, and the page
/// after the piece that held it is not parsed: html5ever's work per tag grows with the depth
/// of its stack of open elements, so deeply nested hostile pages take quadratic time. The depth
/// is measured in html5ever's own tree, which follows its stack (an element is appended to the
/// element it is pushed above; foster parenting in tables differs by a few), so the bound
/// holds whatever parsing rule nested the elements.
pub(super) fn parse(html: &str, max: usize) -> (Html, bool) {
    let sink = DepthGuard {
        inner: HtmlTreeSink::new(Html::new_document()),
        max,
        deeper: Cell::new(false),
        last: Cell::new(None),
    };
    let mut parser = html5ever::parse_document(sink, Default::default());
    let mut start = 0;
    while start < html.len() && !parser.tokenizer.sink.sink.deeper.get() {
        let from = (start + PIECE_BYTES).min(html.len());
        // `<` is ASCII, so the piece ends on a character boundary.
        let end = html.as_bytes()[from..]
            .iter()
            .position(|&b| b == b'<')
            .map_or(html.len(), |i| from + i);
        parser.process(StrTendril::from_slice(&html[start..end]));
        start = end;
    }
    let cut = parser.tokenizer.sink.sink.deeper.get();
    (parser.finish(), cut)
}

type Handle = <HtmlTreeSink as TreeSink>::Handle;

/// scraper's tree sink, refusing elements nested deeper than `max` and noting that it did.
struct DepthGuard {
    inner: HtmlTreeSink,
    max: usize,
    deeper: Cell<bool>,
    /// The node whose depth was looked up last, and that depth: most appends go to the same
    /// parent. Forgotten whenever a node with children moves.
    last: Cell<Option<(Handle, usize)>>,
}

impl DepthGuard {
    /// Whether `child` stays out of the tree: an element that would sit deeper than the bound
    /// at `depth`, and anything after it, so the page ends where it first went too deep.
    fn refuses(&self, child: &NodeOrText<Handle>, depth: impl FnOnce() -> usize) -> bool {
        if self.deeper.get() {
            return true;
        }
        let NodeOrText::AppendNode(id) = child else {
            return false;
        };
        let element = (self.inner.0.borrow().tree.get(*id)).is_some_and(|n| n.value().is_element());
        if !element || depth() <= self.max {
            return false;
        }
        self.deeper.set(true);
        true
    }

    /// Elements among `node` and its ancestors, as on html5ever's stack: a template's contents
    /// hang below a fragment node in the tree, but not on the stack.
    fn depth(&self, node: &Handle) -> usize {
        if let Some((last, depth)) = self.last.get()
            && last == *node
        {
            return depth;
        }
        let html = self.inner.0.borrow();
        let depth = html.tree.get(*node).map_or(0, |found| {
            std::iter::once(found)
                .chain(found.ancestors())
                .filter(|n| n.value().is_element())
                .count()
        });
        self.last.set(Some((*node, depth)));
        depth
    }
}

impl TreeSink for DepthGuard {
    type Handle = Handle;
    type Output = Html;
    type ElemName<'a> = Ref<'a, QualName>;

    fn finish(self) -> Html {
        self.inner.finish()
    }

    fn parse_error(&self, msg: Cow<'static, str>) {
        self.inner.parse_error(msg);
    }

    fn get_document(&self) -> Handle {
        self.inner.get_document()
    }

    fn elem_name<'a>(&'a self, target: &'a Handle) -> Ref<'a, QualName> {
        self.inner.elem_name(target)
    }

    fn create_element(&self, name: QualName, attrs: Vec<Attribute>, flags: ElementFlags) -> Handle {
        self.inner.create_element(name, attrs, flags)
    }

    fn create_comment(&self, text: StrTendril) -> Handle {
        self.inner.create_comment(text)
    }

    fn create_pi(&self, target: StrTendril, data: StrTendril) -> Handle {
        self.inner.create_pi(target, data)
    }

    fn append(&self, parent: &Handle, child: NodeOrText<Handle>) {
        if let NodeOrText::AppendNode(id) = &child {
            let moves_nodes = self.last.get().is_some_and(|(last, _)| last == *id)
                || (self.inner.0.borrow().tree.get(*id)).is_some_and(|n| n.has_children());
            if moves_nodes {
                self.last.set(None);
            }
        }
        if !self.refuses(&child, || self.depth(parent) + 1) {
            self.inner.append(parent, child);
        }
    }

    // As scraper's, but through the guarded methods.
    fn append_based_on_parent_node(
        &self,
        element: &Handle,
        prev_element: &Handle,
        child: NodeOrText<Handle>,
    ) {
        let has_parent =
            (self.inner.0.borrow().tree.get(*element)).is_some_and(|n| n.parent().is_some());
        if has_parent {
            self.append_before_sibling(element, child);
        } else {
            self.append(prev_element, child);
        }
    }

    fn append_doctype_to_document(
        &self,
        name: StrTendril,
        public_id: StrTendril,
        system_id: StrTendril,
    ) {
        self.inner
            .append_doctype_to_document(name, public_id, system_id);
    }

    fn get_template_contents(&self, target: &Handle) -> Handle {
        self.inner.get_template_contents(target)
    }

    fn same_node(&self, x: &Handle, y: &Handle) -> bool {
        self.inner.same_node(x, y)
    }

    fn set_quirks_mode(&self, mode: QuirksMode) {
        self.inner.set_quirks_mode(mode);
    }

    fn append_before_sibling(&self, sibling: &Handle, new_node: NodeOrText<Handle>) {
        self.last.set(None);
        let depth = || {
            let parent = (self.inner.0.borrow().tree.get(*sibling))
                .and_then(|n| n.parent())
                .map(|parent| parent.id());
            parent.map_or(1, |parent| self.depth(&parent) + 1)
        };
        if !self.refuses(&new_node, depth) {
            self.inner.append_before_sibling(sibling, new_node);
        } else if let NodeOrText::AppendNode(id) = new_node {
            // The node leaves its old place either way.
            self.inner.remove_from_parent(&id);
        }
    }

    fn add_attrs_if_missing(&self, target: &Handle, attrs: Vec<Attribute>) {
        self.inner.add_attrs_if_missing(target, attrs);
    }

    fn remove_from_parent(&self, target: &Handle) {
        self.last.set(None);
        self.inner.remove_from_parent(target);
    }

    fn reparent_children(&self, node: &Handle, new_parent: &Handle) {
        self.last.set(None);
        self.inner.reparent_children(node, new_parent);
    }
}
