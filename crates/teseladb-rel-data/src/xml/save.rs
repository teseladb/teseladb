//! The text of the nodes of a document.

use std::rc::Rc;

use super::rules::{AttributeRule, Default, Dtd, Entity, External, Model, Particle, Rule, Times};
use super::tree::{Document, Id, Kind, ROOT, Space};

/// How a node is written.
#[derive(Clone, Copy, Debug)]
pub(super) struct Style {
    /// Each element in its line, with two spaces for each one around it.
    pub indents: bool,
    /// Only ASCII in the texts; the others by their number.
    pub ascii_texts: bool,
    /// Only ASCII in the attributes.
    pub ascii_attributes: bool,
}

struct Writer<'a> {
    document: &'a Document,
    out: String,
    style: Style,
}

/// Adds a character by its number.
fn number(out: &mut String, c: char) {
    out.push_str(&format!("&#x{:X};", u32::from(c)));
}

fn text(out: &mut String, text: &str, ascii: bool) {
    for c in text.chars() {
        match c {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            '\r' if !ascii => out.push_str("&#13;"),
            '\r' => out.push_str("&#xD;"),
            c if ascii && !c.is_ascii() => number(out, c),
            c => out.push(c),
        }
    }
}

pub(super) fn attribute_text(out: &mut String, text: &str, ascii: bool) {
    for c in text.chars() {
        match c {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '\n' => out.push_str("&#10;"),
            '\r' => out.push_str("&#13;"),
            '\t' => out.push_str("&#9;"),
            c if ascii && !c.is_ascii() => number(out, c),
            c => out.push(c),
        }
    }
}

/// A text with the characters that mean something in a document changed, also the quotes.
pub(super) fn special(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    text(&mut out, value, false);
    out.replace('"', "&quot;")
}

/// The declaration of a document that is written whole.
pub(super) fn declaration(document: &Document) -> String {
    let version = document.version.as_deref().unwrap_or("1.0");
    let encoding = document.encoding.as_deref().unwrap_or("UTF-8");
    let standalone = match document.standalone {
        1 => " standalone=\"yes\"",
        0 => " standalone=\"no\"",
        _ => "",
    };
    format!("<?xml version=\"{version}\" encoding=\"{encoding}\"{standalone}?>\n")
}

/// A text between the quotes that it does not have.
fn quoted(out: &mut String, text: &str) {
    if !text.contains('"') {
        out.push_str(&format!("\"{text}\""));
    } else if !text.contains('\'') {
        out.push_str(&format!("'{text}'"));
    } else {
        out.push_str(&format!("\"{}\"", text.replace('"', "&quot;")));
    }
}

impl Writer<'_> {
    fn indent(&mut self, level: usize) {
        for _ in 0..level {
            self.out.push_str("  ");
        }
    }

    fn name(&mut self, id: Id) {
        let node = &self.document.nodes[id];
        if let Some(prefix) = node.space.as_ref().and_then(|s| s.prefix.as_ref()) {
            self.out.push_str(prefix);
            self.out.push(':');
        }
        self.out.push_str(&node.name);
    }

    fn space(&mut self, space: &Space) {
        self.out.push_str(" xmlns");
        if let Some(prefix) = &space.prefix {
            self.out.push(':');
            self.out.push_str(prefix);
        }
        self.out.push('=');
        quoted(&mut self.out, &space.uri);
    }

    /// Writes a node; the ones inside are `level` deep.
    fn node(&mut self, id: Id, level: usize, indents: bool, more: &[Rc<Space>]) {
        let document = self.document;
        let node = &document.nodes[id];
        match node.kind {
            Kind::Document => {
                for child in &node.children {
                    self.node(*child, 0, indents, &[]);
                    self.out.push('\n');
                }
            }
            Kind::Element => self.element(id, level, indents, more),
            Kind::Text => text(&mut self.out, &node.text, self.style.ascii_texts),
            Kind::CData => self.out.push_str(&format!("<![CDATA[{}]]>", node.text)),
            Kind::Comment => self.out.push_str(&format!("<!--{}-->", node.text)),
            Kind::Pi if node.text.is_empty() => self.out.push_str(&format!("<?{}?>", node.name)),
            Kind::Pi => self.out.push_str(&format!("<?{} {}?>", node.name, node.text)),
            Kind::Entity => self.out.push_str(&format!("&{};", node.name)),
            Kind::Attribute => self.attribute(id),
            Kind::Dtd => {
                if let Some(dtd) = &document.dtd {
                    declarations(&mut self.out, dtd, self.style.ascii_attributes);
                }
            }
        }
    }

    fn attribute(&mut self, id: Id) {
        self.out.push(' ');
        self.name(id);
        self.out.push_str("=\"");
        for part in &self.document.nodes[id].children {
            let part = &self.document.nodes[*part];
            match part.kind {
                Kind::Entity => self.out.push_str(&format!("&{};", part.name)),
                _ => attribute_text(&mut self.out, &part.text, self.style.ascii_attributes),
            }
        }
        self.out.push('"');
    }

    fn element(&mut self, id: Id, level: usize, indents: bool, more: &[Rc<Space>]) {
        let document = self.document;
        let node = &document.nodes[id];
        self.out.push('<');
        self.name(id);
        for space in node.declared.iter().chain(more) {
            self.space(space);
        }
        for attribute in &node.attributes {
            self.attribute(*attribute);
        }
        if node.children.is_empty() {
            self.out.push_str("/>");
            return;
        }
        self.out.push('>');
        let is_text =
            |id: &Id| matches!(document.nodes[*id].kind, Kind::Text | Kind::CData | Kind::Entity);
        let indents = indents && !node.children.iter().any(is_text);
        if indents {
            self.out.push('\n');
        }
        for child in &node.children {
            if indents {
                self.indent(level + 1);
            }
            self.node(*child, level + 1, indents, &[]);
            if indents {
                self.out.push('\n');
            }
        }
        if indents {
            self.indent(level);
        }
        self.out.push_str("</");
        self.name(id);
        self.out.push('>');
    }
}

/// The text of a node, on its own: its element has also the namespaces that were declared around it.
pub(super) fn node(document: &Document, id: Id) -> String {
    let is_whole = id == ROOT;
    let style = Style { indents: false, ascii_texts: false, ascii_attributes: !is_whole };
    let mut more = Vec::new();
    if document.nodes[id].kind == Kind::Element {
        missing_spaces(document, id, id, &mut more);
    }
    let out = if is_whole { declaration(document) } else { String::new() };
    let mut writer = Writer { document, out, style };
    writer.node(id, 0, false, &more);
    writer.out
}

/// The text of a node in the place it is in.
pub(super) fn styled(document: &Document, id: Id, style: Style) -> String {
    let mut writer = Writer { document, out: String::new(), style };
    writer.node(id, 0, style.indents, &[]);
    writer.out
}

/// The namespaces used from an element that are declared out of `root`.
fn missing_spaces(document: &Document, root: Id, id: Id, more: &mut Vec<Rc<Space>>) {
    let node = &document.nodes[id];
    let used = std::iter::once(&id).chain(&node.attributes);
    for space in used.filter_map(|id| document.nodes[*id].space.as_ref()) {
        if space.prefix.as_deref() == Some("xml") || more.iter().any(|s| s.prefix == space.prefix) {
            continue;
        }
        let mut at = Some(id);
        let is_inside = loop {
            let Some(element) = at else { break false };
            if document.nodes[element].declared.iter().any(|s| s.prefix == space.prefix) {
                break true;
            }
            at = document.nodes[element].parent.filter(|_| element != root);
        };
        if !is_inside {
            more.push(space.clone());
        }
    }
    for child in &node.children {
        if document.nodes[*child].kind == Kind::Element {
            missing_spaces(document, root, *child, more);
        }
    }
}

fn addresses(out: &mut String, external: &External) {
    match (&external.public, &external.system) {
        (Some(public), system) => {
            out.push_str(" PUBLIC ");
            quoted(out, public);
            if let Some(system) = system {
                out.push(' ');
                quoted(out, system);
            }
        }
        (None, Some(system)) => {
            out.push_str(" SYSTEM ");
            quoted(out, system);
        }
        (None, None) => {}
    }
}

/// The `DOCTYPE`. In `copied` one the instructions are lost.
fn declarations(out: &mut String, dtd: &Dtd, copied: bool) {
    out.push_str(&format!("<!DOCTYPE {}", dtd.name));
    addresses(out, &dtd.external);
    let is_empty = dtd.entities.is_empty()
        && dtd.parameters.is_empty()
        && dtd.elements.is_empty()
        && dtd.attributes.is_empty()
        && dtd.notations.is_empty();
    if is_empty {
        out.push('>');
        return;
    }
    out.push_str(" [\n");
    for (name, external) in &dtd.notations {
        out.push_str(&format!("<!NOTATION {name}"));
        addresses(out, external);
        out.push_str(" >\n");
    }
    for rule in &dtd.rules {
        match rule {
            Rule::Entity(is_parameter, name) => {
                let list = if *is_parameter { &dtd.parameters } else { &dtd.entities };
                if let Some(entity) = list.get(name) {
                    entity_rule(out, *is_parameter, name, entity);
                }
            }
            Rule::Element(name) => {
                if let Some(model) = dtd.elements.get(name) {
                    element_rule(out, name, model);
                }
            }
            Rule::Attribute(at) => attribute_rule(out, &dtd.attributes[*at]),
            Rule::Comment(text) => out.push_str(&format!("<!--{text}-->")),
            Rule::Instruction(..) if copied => {}
            Rule::Instruction(name, text) if text.is_empty() => {
                out.push_str(&format!("<?{name}?>"))
            }
            Rule::Instruction(name, text) => out.push_str(&format!("<?{name} {text}?>")),
        }
    }
    out.push_str("]>");
}

fn entity_rule(out: &mut String, is_parameter: bool, name: &str, entity: &Entity) {
    out.push_str(if is_parameter { "<!ENTITY % " } else { "<!ENTITY " });
    out.push_str(name);
    if entity.value.is_some() {
        out.push(' ');
        quoted(out, &entity.written);
    } else {
        addresses(out, &entity.external);
        if let Some(notation) = &entity.notation {
            out.push_str(&format!(" NDATA {notation}"));
        }
    }
    out.push_str(">\n");
}

fn element_rule(out: &mut String, name: &str, model: &Model) {
    out.push_str(&format!("<!ELEMENT {name} "));
    match model {
        Model::Empty => out.push_str("EMPTY"),
        Model::Any => out.push_str("ANY"),
        Model::Mixed(names, times) => {
            out.push_str("(#PCDATA");
            for name in names {
                out.push_str(&format!(" | {name}"));
            }
            out.push_str(&format!("){}", times.sign()));
        }
        Model::Children(Particle::Name(name, times)) => {
            out.push_str(&format!("({name}){}", times.sign()));
        }
        Model::Children(Particle::Group(kind, parts, times)) => {
            out.push('(');
            particles(out, *kind, parts);
            out.push_str(&format!("){}", times.sign()));
        }
    }
    out.push_str(">\n");
}

fn particles(out: &mut String, kind: u8, parts: &[Particle]) {
    for (n, part) in parts.iter().enumerate() {
        if n > 0 {
            out.push_str(if kind == b',' { " , " } else { " | " });
        }
        match part {
            Particle::Name(name, times) => out.push_str(&format!("{name}{}", times.sign())),
            // A group of the same kind that is there once does not need the parentheses.
            Particle::Group(inner, parts, Times::One) if *inner == kind => {
                particles(out, kind, parts)
            }
            Particle::Group(inner, parts, times) => {
                out.push('(');
                particles(out, *inner, parts);
                out.push_str(&format!("){}", times.sign()));
            }
        }
    }
}

fn attribute_rule(out: &mut String, rule: &AttributeRule) {
    out.push_str(&format!("<!ATTLIST {} {} {}", rule.element, rule.name, rule.of));
    match &rule.default {
        Default::Required => out.push_str(" #REQUIRED"),
        Default::Implied => out.push_str(" #IMPLIED"),
        Default::Fixed(value) => {
            out.push_str(" #FIXED ");
            quoted(out, value);
        }
        Default::Value(value) => {
            out.push(' ');
            quoted(out, value);
        }
    }
    out.push_str(">\n");
}
