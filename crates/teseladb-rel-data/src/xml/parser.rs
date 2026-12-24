//! The analysis of a document, or of its content, by XML 1.0 and its namespaces. After an error it goes on, as the reference
//! does, to say also the ones after it.

use std::rc::Rc;

use super::chars::{is_blank, is_char};
use super::report::{About, Reports};
use super::scan::Input;
use super::tree::{Document, Id, Kind, ROOT, Space};

/// How many elements can be one inside of another.
pub(super) const DEEPEST: usize = 256;

/// How many entities can be one inside of another, counted as the reference does.
pub(super) const DEEPEST_ENTITY: usize = 40;

/// How deep the tree can be once the entities are in it.
pub(super) const DEEPEST_TREE: usize = 1024;

/// What is done with some parts of a document.
#[derive(Clone, Copy, Debug)]
pub(super) struct Options {
    /// The mentions of entities are replaced with their values.
    pub replaces: bool,
    /// The elements have the attributes the declarations give by default.
    pub defaults: bool,
    /// The blanks between elements stay.
    pub keeps_blanks: bool,
}

/// Whether the blanks between the elements of another matter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Blanks {
    Unknown,
    /// There was text between them.
    Mixed,
    /// `xml:space` says so.
    Preserved,
    Default,
}

/// An element whose end is still to come.
#[derive(Debug)]
pub(super) struct Open {
    pub prefix: Option<String>,
    pub name: String,
    pub line: u32,
    /// How many namespaces there were before it.
    pub spaces: usize,
}

/// A failure that ends the analysis of an entity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stop {
    Loop,
    Wrong,
}

pub(super) struct Parser<'a> {
    pub reports: &'a mut Reports,
    pub options: Options,
    pub input: Input,
    /// The texts that mention the parameter entity being read.
    pub outer: Vec<Input>,
    pub document: Document,
    /// Where the nodes go.
    pub node: Id,
    pub open: Vec<Open>,
    pub blanks: Vec<Blanks>,
    pub spaces: Vec<Rc<Space>>,
    /// The namespaces before the entity being read, whose elements cannot find them.
    pub outside: usize,
    pub well_formed: bool,
    /// The analysis ended before the text did.
    pub halted: bool,
    pub depth: usize,
    /// The most elements that were one inside of another.
    pub deepest: usize,
    /// How many bytes the values of the entities added.
    pub added: usize,
    pub has_external: bool,
    pub has_parameters: bool,
    /// The declarations are being read, and not the document.
    pub reading_dtd: bool,
    /// The analysis ends with the element that was open first.
    pub is_single: bool,
}

/// A name and its prefix.
pub(super) type Qualified = (Option<String>, String);

/// An attribute of a tag, before its namespace is known.
pub(super) struct Attribute {
    pub prefix: Option<String>,
    pub name: String,
    pub value: Vec<Part>,
}

/// A part of the value of an attribute.
#[derive(Clone, Debug)]
pub(super) enum Part {
    Text(String),
    Entity(String),
}

impl<'a> Parser<'a> {
    pub fn new(text: &str, options: Options, reports: &'a mut Reports) -> Parser<'a> {
        Parser {
            reports,
            options,
            input: Input::new(text),
            outer: Vec::new(),
            document: Document::new(),
            node: ROOT,
            open: Vec::new(),
            blanks: vec![Blanks::Unknown],
            spaces: Vec::new(),
            outside: 0,
            well_formed: true,
            halted: false,
            depth: 0,
            deepest: 0,
            added: 0,
            has_external: false,
            has_parameters: false,
            reading_dtd: false,
            is_single: false,
        }
    }

    pub fn error(&mut self, message: &str) {
        if self.halted {
            return;
        }
        self.reports.error(About::Form, message, Some(self.input.place()));
        self.well_formed = false;
    }

    /// An error of the namespaces, which does not make the document ill formed.
    pub fn space_error(&mut self, message: &str) {
        self.reports.error(About::Spaces, message, Some(self.input.place()));
    }

    /// An error of an element that breaks a rule of its declarations.
    pub fn element_error(&mut self, element: &str, message: &str) {
        self.reports.error_in(element, message, self.input.place());
    }

    pub fn warn(&mut self, about: About, message: &str) {
        self.reports.warn(about, message, self.input.place());
    }

    pub fn halt(&mut self) {
        self.halted = true;
        let rest = self.input.rest().len();
        self.input.skip(rest);
    }

    /// The whole document.
    pub fn document(mut self) -> Document {
        if self.input.is_at_end() {
            self.error("Document is empty");
            return self.document;
        }
        if self.input.starts("<?xml") && is_blank(self.input.ahead(5)) {
            self.declaration();
            if self.halted {
                return self.document;
            }
        }
        self.aside();
        if self.input.starts("<!DOCTYPE") {
            self.doctype();
            self.aside();
        }
        if self.halted {
            return self.document;
        }
        if self.input.byte() != b'<' {
            self.error("Start tag expected, '<' not found");
            return self.document;
        }
        if self.start_of_element() {
            self.is_single = true;
            self.content_from(0);
            self.end_of_text(0);
        }
        self.aside();
        if !self.input.is_at_end() {
            self.error("Extra content at the end of the document");
        }
        self.document
    }

    /// The content of an element that has no tag, which can be many nodes or none.
    pub fn content(mut self) -> Document {
        self.chunk();
        self.document
    }

    pub fn chunk(&mut self) {
        let opened = self.open.len();
        self.content_from(opened);
        self.end_of_text(opened);
        if self.input.starts("</") {
            if self.well_formed {
                self.error("chunk is not well balanced");
            }
            self.well_formed = false;
        } else if !self.input.is_at_end() {
            self.error("extra content at the end of well balanced chunk");
        }
    }

    fn end_of_text(&mut self, opened: usize) {
        if !self.halted && self.input.is_at_end() && self.open.len() > opened {
            let last = &self.open[self.open.len() - 1];
            let message = format!("Premature end of data in tag {} line {}", last.name, last.line);
            self.error(&message);
        }
    }

    /// The comments and the instructions around the element of a document.
    fn aside(&mut self) {
        loop {
            self.input.blanks();
            if self.input.starts("<?") {
                self.instruction();
            } else if self.input.starts("<!--") {
                self.comment();
            } else {
                return;
            }
        }
    }

    /// Reads until the end of the element that was open when it started.
    fn content_from(&mut self, opened: usize) {
        while !self.halted && !self.input.is_at_end() {
            if self.input.starts("<?") {
                self.instruction();
            } else if self.input.starts("<![CDATA[") {
                self.cdata();
            } else if self.input.starts("<!--") {
                self.comment();
            } else if self.input.starts("</") {
                if self.open.len() <= opened {
                    return;
                }
                self.end_of_element();
                if self.is_single && self.open.is_empty() {
                    return;
                }
            } else if self.input.byte() == b'<' {
                self.start_of_element();
            } else if self.input.byte() == b'&' {
                self.reference();
            } else {
                self.text();
            }
        }
    }

    pub fn add(&mut self, kind: Kind, name: &str, text: &str) -> Id {
        let id = self.document.make(kind, name, text);
        let place =
            if kind == Kind::Text { self.document.nodes[self.node].children.last() } else { None };
        let last = place.copied();
        self.document.append(self.node, id);
        // A text that went to the end of another is there.
        match last {
            Some(last) if self.document.nodes[id].parent.is_none() => last,
            _ => id,
        }
    }

    /// `<?name text?>`
    pub fn instruction(&mut self) {
        self.input.skip(2);
        let Some(name) = self.input.name() else {
            return self.error("xmlParsePI : no target name");
        };
        if name == "xml" {
            self.error("XML declaration allowed only at the start of the document");
        } else if name.eq_ignore_ascii_case("xml") {
            self.error("Invalid PI name");
        } else {
            let starts = name.get(..3).is_some_and(|start| start.eq_ignore_ascii_case("xml"));
            if starts && name != "xml-stylesheet" && name != "xml-model" {
                self.warn(About::Form, "xmlParsePITarget: invalid name prefix 'xml'");
            }
            if name.contains(':') {
                self.space_error(&format!("colons are forbidden from PI names '{name}'"));
            }
        }
        if self.input.take("?>") {
            self.aside_node(Kind::Pi, &name, "");
            return;
        }
        if !self.input.blanks() {
            self.error(&format!("ParsePI: PI {name} space expected"));
        }
        let mut text = String::new();
        while self.is_at_char() && !self.input.starts("?>") {
            text.extend(self.input.next());
        }
        if self.input.take("?>") {
            self.aside_node(Kind::Pi, &name, &text);
        } else {
            self.error(&format!("ParsePI: PI {name} never end ..."));
        }
    }

    pub fn is_at_char(&self) -> bool {
        self.input.char().is_some_and(|c| is_char(c.into()))
    }

    /// A comment or an instruction, which can also be among the declarations.
    fn aside_node(&mut self, kind: Kind, name: &str, text: &str) {
        if self.is_in_declarations() {
            self.declare_aside(kind, name, text);
        } else {
            self.add(kind, name, text);
        }
    }

    pub fn comment(&mut self) {
        self.input.skip(4);
        let mut text = String::new();
        let mut is_plain = true;
        while self.is_at_char() {
            if self.input.starts("-->") {
                self.input.skip(3);
                return self.aside_node(Kind::Comment, "", &text);
            }
            if self.input.starts("--") {
                let start: String = text.chars().take(50).collect();
                let shown = if is_plain && !text.is_empty() {
                    format!(": <!--{start}")
                } else {
                    String::new()
                };
                self.error(&format!("Double hyphen within comment{shown}"));
                self.input.skip(1);
                text.push('-');
                continue;
            }
            let c = self.input.next();
            is_plain &= c.is_some_and(|c| c.is_ascii());
            text.extend(c);
        }
        match self.input.char() {
            Some(c) => {
                self.error(&format!("xmlParseComment: invalid xmlChar value {}", u32::from(c)));
            }
            None => self.error("Comment not terminated"),
        }
    }

    fn cdata(&mut self) {
        self.input.skip("<![CDATA[".len());
        let mut text = String::new();
        let mut count = 0;
        while self.is_at_char() {
            if self.input.starts("]]>") {
                self.input.skip(3);
                if !text.is_empty() {
                    self.add(Kind::CData, "", &text);
                }
                return;
            }
            text.extend(self.input.next());
            count += 1;
        }
        if count < 2 {
            return self.error("Unregistered error message");
        }
        // The last two were waiting for what came after them.
        let shown: String = text.chars().take(count - 2).take(50).collect();
        self.error(&format!("CData section not finished\n{shown}"));
    }

    fn text(&mut self) {
        let mut text = String::new();
        while let Some(c) = self.input.char() {
            if c == '<' || c == '&' {
                break;
            }
            if self.input.starts("]]>") {
                self.error("Sequence ']]>' not allowed in content");
            }
            if !is_char(c.into()) {
                self.add_text(&text);
                text.clear();
                self.error(&format!("PCDATA invalid Char value {}", u32::from(c)));
                self.input.next();
                continue;
            }
            text.extend(self.input.next());
        }
        self.add_text(&text);
    }

    fn add_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let is_blank = text.bytes().all(is_blank);
        if !self.options.keeps_blanks && text.starts_with([' ', '\t', '\n', '\r']) {
            if is_blank && self.blanks_do_not_matter() {
                return;
            }
            if let Some(blanks @ Blanks::Unknown) = self.blanks.last_mut() {
                *blanks = Blanks::Mixed;
            }
        }
        self.add(Kind::Text, "", text);
    }

    /// Whether the blanks just read are only there to make the document easy to see.
    fn blanks_do_not_matter(&self) -> bool {
        if matches!(self.blanks.last(), Some(Blanks::Preserved | Blanks::Mixed)) {
            return false;
        }
        let node = &self.document.nodes[self.node];
        if let Some(is_mixed) = self.is_mixed(node.space.as_ref(), &node.name) {
            return !is_mixed;
        }
        if self.input.byte() != b'<' || (node.children.is_empty() && self.input.ahead(1) == b'/') {
            return false;
        }
        let is_text = |id: &Id| matches!(self.document.nodes[*id].kind, Kind::Text);
        !node.children.last().is_some_and(is_text) && !node.children.first().is_some_and(is_text)
    }
}
