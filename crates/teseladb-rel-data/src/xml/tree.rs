//! A document in memory: its nodes are in a list, and each has the places of those inside of it.

use std::collections::BTreeMap;
use std::rc::Rc;

use super::rules::Dtd;

/// The place of a node in its document.
pub(super) type Id = usize;

/// The document itself.
pub(super) const ROOT: Id = 0;

/// The namespace of the prefix `xml`, which nobody has to declare.
pub(super) const XML_URI: &str = "http://www.w3.org/XML/1998/namespace";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Document,
    Element,
    Attribute,
    Text,
    CData,
    Comment,
    /// A processing instruction.
    Pi,
    /// A mention of an entity that was not replaced with its value.
    Entity,
    /// Where the `DOCTYPE` is.
    Dtd,
}

/// A namespace and the prefix that stands for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Space {
    pub prefix: Option<Rc<str>>,
    pub uri: Rc<str>,
}

#[derive(Debug)]
pub(super) struct Node {
    pub kind: Kind,
    pub parent: Option<Id>,
    /// The nodes inside; the value of an attribute is also made of them.
    pub children: Vec<Id>,
    pub attributes: Vec<Id>,
    /// The namespaces its tag declares.
    pub declared: Vec<Rc<Space>>,
    pub space: Option<Rc<Space>>,
    /// The name without the prefix.
    pub name: Rc<str>,
    /// The text of a node that has one.
    pub text: String,
}

#[derive(Debug)]
pub(super) struct Document {
    pub nodes: Vec<Node>,
    pub dtd: Option<Rc<Dtd>>,
    pub version: Option<String>,
    pub encoding: Option<String>,
    /// The elements that can be found by their identifiers.
    pub ids: BTreeMap<String, Id>,
    /// 1 and 0 for `yes` and `no`, and -1 when it does not say it.
    pub standalone: i32,
}

impl Document {
    pub fn new() -> Document {
        let mut document = Document {
            nodes: Vec::new(),
            dtd: None,
            version: None,
            encoding: None,
            ids: BTreeMap::new(),
            standalone: -1,
        };
        document.make(Kind::Document, "", "");
        document
    }

    /// A node that is nowhere yet.
    pub fn make(&mut self, kind: Kind, name: &str, text: &str) -> Id {
        self.nodes.push(Node {
            kind,
            parent: None,
            children: Vec::new(),
            attributes: Vec::new(),
            declared: Vec::new(),
            space: None,
            name: name.into(),
            text: text.to_owned(),
        });
        self.nodes.len() - 1
    }

    /// Puts a node after the last one inside of another. Two texts become one.
    pub fn append(&mut self, parent: Id, child: Id) {
        if self.nodes[child].kind == Kind::Text
            && let Some(&last) = self.nodes[parent].children.last()
            && self.nodes[last].kind == Kind::Text
        {
            let text = std::mem::take(&mut self.nodes[child].text);
            self.nodes[last].text.push_str(&text);
            return;
        }
        self.nodes[child].parent = Some(parent);
        self.nodes[parent].children.push(child);
    }

    /// Copies a node and what is inside of it to the end of another.
    pub fn copy_into(&mut self, parent: Id, of: Id) {
        let (kind, name, text) = {
            let node = &self.nodes[of];
            (node.kind, node.name.clone(), node.text.clone())
        };
        let copy = self.make(kind, &name, &text);
        self.nodes[copy].space = self.nodes[of].space.clone();
        self.nodes[copy].declared = self.nodes[of].declared.clone();
        for attribute in self.nodes[of].attributes.clone() {
            let node = &self.nodes[attribute];
            let (name, space) = (node.name.clone(), node.space.clone());
            let made = self.make(Kind::Attribute, &name, "");
            self.nodes[made].space = space;
            self.nodes[made].parent = Some(copy);
            for part in self.nodes[attribute].children.clone() {
                self.copy_into(made, part);
            }
            self.nodes[copy].attributes.push(made);
        }
        for child in self.nodes[of].children.clone() {
            self.copy_into(copy, child);
        }
        self.append(parent, copy);
    }

    /// The text of a node: that of all the ones inside.
    pub fn string(&self, id: Id) -> String {
        let mut text = String::new();
        self.add_string(id, &mut text, 0);
        text
    }

    fn add_string(&self, id: Id, out: &mut String, depth: usize) {
        /// An entity can have others inside, and those that name each other never get here.
        const DEEPEST: usize = 1024;
        let node = &self.nodes[id];
        match node.kind {
            Kind::Text | Kind::CData | Kind::Comment | Kind::Pi => out.push_str(&node.text),
            Kind::Entity if depth < DEEPEST => {
                let dtd = self.dtd.as_ref();
                if let Some(entity) = dtd.and_then(|d| d.entities.get(&*node.name)) {
                    for child in &entity.nodes {
                        self.add_string(*child, out, depth + 1);
                    }
                }
            }
            Kind::Entity | Kind::Dtd => {}
            Kind::Document | Kind::Element | Kind::Attribute => {
                for child in &node.children {
                    if !(node.kind != Kind::Attribute && self.is_aside(*child)) {
                        self.add_string(*child, out, depth + 1);
                    }
                }
            }
        }
    }

    /// Whether a node is not part of the text of the element it is in.
    fn is_aside(&self, id: Id) -> bool {
        matches!(self.nodes[id].kind, Kind::Comment | Kind::Pi)
    }
}
