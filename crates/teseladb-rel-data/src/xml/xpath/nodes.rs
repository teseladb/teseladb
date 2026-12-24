//! The nodes a path goes over.

use std::rc::Rc;

use super::{Axis, Step, Test};
use crate::xml::tree::{Document, Id, Kind, ROOT, Space, XML_URI};

/// A node, or one of the namespaces an element has. They are in the order of the document.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::xml) struct Item {
    pub node: Id,
    /// The place of the namespace among those of the element, from 1; 0 for the node itself.
    space: usize,
}

impl Item {
    pub fn new(node: Id) -> Item {
        Item { node, space: 0 }
    }

    pub fn space(self, document: &Document) -> Option<Rc<Space>> {
        let at = self.space.checked_sub(1)?;
        spaces(document, self.node).into_iter().nth(at)
    }

    pub fn is_space(self) -> bool {
        self.space > 0
    }

    pub fn text(self, document: &Document) -> String {
        match self.space(document) {
            Some(space) => space.uri.to_string(),
            None => document.string(self.node),
        }
    }

    /// Its name, without the prefix.
    pub fn local_name(self, document: &Document) -> String {
        if let Some(space) = self.space(document) {
            return space.prefix.as_deref().unwrap_or("").to_owned();
        }
        let node = &document.nodes[self.node];
        match node.kind {
            Kind::Element | Kind::Attribute | Kind::Pi => node.name.to_string(),
            _ => String::new(),
        }
    }

    pub fn name(self, document: &Document) -> String {
        let name = self.local_name(document);
        if self.is_space() {
            return name;
        }
        match document.nodes[self.node].space.as_ref().and_then(|s| s.prefix.as_ref()) {
            Some(prefix) => format!("{prefix}:{name}"),
            None => name,
        }
    }

    pub fn uri(self, document: &Document) -> String {
        let space = document.nodes[self.node].space.as_ref().filter(|_| !self.is_space());
        space.map_or(String::new(), |s| s.uri.to_string())
    }
}

/// The namespaces an element has: that of `xml`, and then from those farther to those of its own tag.
fn spaces(document: &Document, element: Id) -> Vec<Rc<Space>> {
    let mut found: Vec<Rc<Space>> = Vec::new();
    let mut at = Some(element);
    while let Some(id) = at {
        for space in &document.nodes[id].declared {
            if !found.iter().any(|f| f.prefix == space.prefix) {
                found.push(space.clone());
            }
        }
        at = document.nodes[id].parent;
    }
    found.push(Rc::new(Space { prefix: Some("xml".into()), uri: XML_URI.into() }));
    found.reverse();
    found
}

/// Adds everything inside of a node, in order.
fn add_inside(document: &Document, id: Id, out: &mut Vec<Item>) {
    let mut waiting: Vec<Id> = document.nodes[id].children.iter().rev().copied().collect();
    while let Some(id) = waiting.pop() {
        out.push(Item::new(id));
        waiting.extend(document.nodes[id].children.iter().rev());
    }
}

fn is_attribute(document: &Document, item: Item) -> bool {
    document.nodes[item.node].kind == Kind::Attribute
}

/// The nodes next to one, before and after it.
fn siblings(document: &Document, id: Id) -> (&[Id], &[Id]) {
    let Some(parent) = document.nodes[id].parent else { return (&[], &[]) };
    let all = &document.nodes[parent].children;
    match all.binary_search(&id) {
        Ok(at) => (&all[..at], &all[at + 1..]),
        Err(_) => (&[], &[]),
    }
}

fn add_ancestors(document: &Document, id: Id, out: &mut Vec<Item>) {
    let mut at = document.nodes[id].parent;
    while let Some(id) = at {
        out.push(Item::new(id));
        at = document.nodes[id].parent;
    }
}

/// The nodes of an axis, from the nearest one.
fn along(document: &Document, axis: Axis, item: Item) -> Vec<Item> {
    let mut out = Vec::new();
    let id = item.node;
    let is_aside = item.is_space() || is_attribute(document, item);
    match axis {
        Axis::Own => out.push(item),
        Axis::Parent if item.is_space() => out.push(Item::new(id)),
        Axis::Parent => out.extend(document.nodes[id].parent.map(Item::new)),
        Axis::Ancestor | Axis::AncestorOrSelf => {
            if axis == Axis::AncestorOrSelf {
                out.push(item);
            }
            if item.is_space() {
                out.push(Item::new(id));
            }
            add_ancestors(document, id, &mut out);
        }
        Axis::Child if !is_aside => {
            out.extend(document.nodes[id].children.iter().map(|child| Item::new(*child)));
        }
        Axis::Descendant if !is_aside => add_inside(document, id, &mut out),
        Axis::DescendantOrSelf => {
            out.push(item);
            if !is_aside {
                add_inside(document, id, &mut out);
            }
        }
        Axis::Attribute if !is_aside => {
            out.extend(document.nodes[id].attributes.iter().map(|a| Item::new(*a)));
        }
        Axis::Namespace if !is_aside && document.nodes[id].kind == Kind::Element => {
            let count = spaces(document, id).len();
            out.extend((1..=count).map(|space| Item { node: id, space }));
        }
        Axis::FollowingSibling if !is_aside => {
            out.extend(siblings(document, id).1.iter().map(|id| Item::new(*id)));
        }
        Axis::PrecedingSibling if !is_aside => {
            out.extend(siblings(document, id).0.iter().rev().map(|id| Item::new(*id)));
        }
        Axis::Following if !item.is_space() => {
            let mut at = if is_aside { document.nodes[id].parent } else { Some(id) };
            while let Some(id) = at {
                for next in siblings(document, id).1 {
                    out.push(Item::new(*next));
                    add_inside(document, *next, &mut out);
                }
                at = document.nodes[id].parent;
            }
        }
        Axis::Preceding if !item.is_space() => {
            let mut at = if is_aside { document.nodes[id].parent } else { Some(id) };
            while let Some(id) = at {
                for before in siblings(document, id).0.iter().rev() {
                    let first = out.len();
                    out.push(Item::new(*before));
                    add_inside(document, *before, &mut out);
                    out[first..].reverse();
                }
                at = document.nodes[id].parent;
            }
        }
        _ => {}
    }
    out
}

/// The nodes of a step from another, before its filters. `uri` is the namespace of the prefix of its test.
pub(super) fn of_step(
    document: &Document,
    step: &Step,
    uri: Option<&str>,
    from: Item,
) -> Vec<Item> {
    let mut found = along(document, step.axis, from);
    found.retain(|item| passes(document, step, uri, *item));
    found
}

fn passes(document: &Document, step: &Step, uri: Option<&str>, item: Item) -> bool {
    if item.is_space() {
        return match &step.test {
            Test::Node => true,
            Test::All(prefix) => step.axis == Axis::Namespace && prefix.is_none(),
            Test::Name(_, name) => {
                item.space(document).is_some_and(|s| s.prefix.as_deref() == Some(name))
            }
            _ => false,
        };
    }
    let node = &document.nodes[item.node];
    let has_space = || node.space.as_ref().map(|s| &*s.uri) == uri;
    let is_named = matches!(node.kind, Kind::Element | Kind::Attribute);
    match &step.test {
        Test::Node => !matches!(node.kind, Kind::Entity | Kind::Dtd),
        Test::Text => matches!(node.kind, Kind::Text | Kind::CData),
        Test::Comment => node.kind == Kind::Comment,
        Test::Instruction(None) => node.kind == Kind::Pi,
        Test::Instruction(Some(name)) => node.kind == Kind::Pi && *node.name == **name,
        Test::All(prefix) => {
            let is_kind =
                if step.axis == Axis::Attribute { Kind::Attribute } else { Kind::Element };
            node.kind == is_kind && (prefix.is_none() || has_space())
        }
        Test::Name(_, name) => is_named && *node.name == **name && has_space(),
    }
}

/// The language of a node: the `xml:lang` that is nearest around it.
pub(super) fn language(document: &Document, item: Item) -> Option<String> {
    let mut at = (!item.is_space()).then_some(item.node);
    while let Some(id) = at {
        let node = &document.nodes[id];
        let is_lang = |a: &&Id| {
            let a = &document.nodes[**a];
            *a.name == *"lang" && a.space.as_ref().is_some_and(|s| *s.uri == *XML_URI)
        };
        if let Some(found) = node.attributes.iter().find(is_lang) {
            return Some(document.string(*found));
        }
        if node.kind == Kind::Element
            && let Some(dtd) = &document.dtd
            && let Some(value) = dtd.default_of(&Item::new(id).name(document), "xml:lang")
        {
            return Some(value.to_owned());
        }
        at = node.parent;
    }
    None
}

/// The document itself.
pub(super) fn root() -> Item {
    Item::new(ROOT)
}
