//! The tags of the elements, with their attributes and their namespaces.

use std::rc::Rc;

use super::chars::{is_blank, is_in_name, starts_name};
use super::parser::{Attribute, Blanks, DEEPEST, Open, Parser, Part, Qualified};
use super::refs::words_of;
use super::report::About;
use super::tree::{Id, Kind, ROOT, Space, XML_URI};
use super::xpath::Item;

impl Parser<'_> {
    /// A name that can have a prefix.
    pub fn qualified(&mut self) -> Option<Qualified> {
        let Some(first) = self.input.plain_name() else {
            let name = self.input.name()?;
            self.space_error(&format!("Failed to parse QName '{name}'"));
            return Some((None, name));
        };
        if !self.input.take(":") {
            return Some((None, first));
        }
        let Some(second) = self.input.plain_name() else {
            self.space_error(&format!("Failed to parse QName '{first}:'"));
            let rest = self.input.token().unwrap_or_default();
            return Some((None, format!("{first}:{rest}")));
        };
        if self.input.byte() == b':' {
            self.space_error(&format!("Failed to parse QName '{first}:{second}:'"));
            self.input.skip(1);
            let rest = self.input.name().unwrap_or_default();
            return Some((Some(first), format!("{second}:{rest}")));
        }
        Some((Some(first), second))
    }

    /// Reads a start tag. Gives whether its element is open.
    pub fn start_of_element(&mut self) -> bool {
        if self.open.len() >= DEEPEST {
            let depth = self.open.len();
            self.error(&format!("Excessive depth in document: {depth} use XML_PARSE_HUGE option"));
            self.halt();
            return false;
        }
        let line = self.input.line;
        self.input.skip(1);
        let Some((prefix, name)) = self.qualified() else {
            self.error("StartTag: invalid element name");
            return false;
        };
        let inherited = match self.blanks.last() {
            Some(Blanks::Mixed) | None => Blanks::Unknown,
            Some(blanks) => *blanks,
        };
        self.blanks.push(inherited);
        let spaces = self.spaces.len();
        let node = self.tag(&prefix, &name);
        let is_empty = self.input.take("/>");
        if is_empty || !self.input.take(">") {
            if !is_empty {
                self.error(&format!("Couldn't find end of Start Tag {name} line {line}"));
            }
            self.spaces.truncate(spaces);
            self.blanks.pop();
            return false;
        }
        self.node = node;
        self.open.push(Open { prefix, name, line, spaces });
        self.deepest = self.deepest.max(self.open.len());
        true
    }

    pub fn end_of_element(&mut self) {
        self.input.skip(2);
        let Some(open) = self.open.pop() else { return };
        let whole = match &open.prefix {
            Some(prefix) => format!("{prefix}:{}", open.name),
            None => open.name.clone(),
        };
        let after = self.input.ahead(whole.len());
        let found = if self.input.starts(&whole) && (after == b'>' || is_blank(after)) {
            self.input.skip(whole.len());
            None
        } else if open.prefix.is_none() {
            Some(self.input.name()).filter(|name| name.as_ref() != Some(&open.name))
        } else {
            let found = self.qualified();
            let is_same = found.as_ref().is_some_and(|(p, n)| *p == open.prefix && *n == open.name);
            (!is_same).then(|| found.map(|(_, name)| name))
        };
        self.input.blanks();
        if !self.input.take(">") {
            self.error("expected '>'");
        }
        if let Some(name) = found {
            let name = name.as_deref().unwrap_or("unparsable");
            self.error(&format!(
                "Opening and ending tag mismatch: {} line {} and {name}",
                open.name, open.line
            ));
        }
        self.spaces.truncate(open.spaces);
        self.blanks.pop();
        self.node = self.document.nodes[self.node].parent.unwrap_or(ROOT);
    }

    /// The attributes of a start tag, whose name is already read, and the element.
    pub fn tag(&mut self, prefix: &Option<String>, name: &str) -> Id {
        let before = self.spaces.len();
        let mut attributes: Vec<Attribute> = Vec::new();
        self.input.blanks();
        while !matches!(self.input.byte(), 0 | b'>') && !self.input.starts("/>") {
            if self.input.byte() < b' ' && !is_blank(self.input.byte()) {
                break;
            }
            let Some(attribute) = self.attribute(prefix, name) else {
                self.error("attributes construct error");
                break;
            };
            if self.is_declaration(&attribute) {
                self.declare_space(&attribute, before);
            } else {
                attributes.push(attribute);
            }
            if self.input.byte() == b'>' || self.input.starts("/>") {
                break;
            }
            if !self.input.blanks() {
                self.error("attributes construct error");
                break;
            }
        }
        self.add_defaults(prefix, name, before, &mut attributes);
        self.element(prefix, name, before, attributes)
    }

    pub fn is_declaration(&self, a: &Attribute) -> bool {
        a.prefix.as_deref() == Some("xmlns") || (a.prefix.is_none() && a.name == "xmlns")
    }

    /// The attributes a declaration gives to an element that does not have them. The ones that say namespaces always
    /// count.
    pub fn add_defaults(
        &mut self,
        prefix: &Option<String>,
        name: &str,
        before: usize,
        attributes: &mut Vec<Attribute>,
    ) {
        for default in self.defaults_of(prefix.as_deref(), name) {
            let (prefix, name) = match default.name.split_once(':') {
                Some((prefix, name)) => (Some(prefix.to_owned()), name.to_owned()),
                None => (None, default.name.clone()),
            };
            let value = vec![Part::Text(default.value.clone())];
            let attribute = Attribute { prefix, name, value };
            if self.is_declaration(&attribute) {
                let prefix = attribute.prefix.as_ref().map(|_| attribute.name.as_str());
                let is_there = |s: &Rc<Space>| s.prefix.as_deref() == prefix;
                if !self.spaces[before..].iter().any(is_there) {
                    let space =
                        Space { prefix: prefix.map(Rc::from), uri: default.value.as_str().into() };
                    self.spaces.push(Rc::new(space));
                }
            } else if self.options.defaults
                && !attributes
                    .iter()
                    .any(|a| a.prefix == attribute.prefix && a.name == attribute.name)
            {
                attributes.push(attribute);
            }
        }
    }

    /// The namespace a prefix stands for; the one without an address is none.
    pub fn space(&self, prefix: Option<&str>) -> Option<Rc<Space>> {
        if prefix == Some("xml") {
            return Some(Rc::new(Space { prefix: Some("xml".into()), uri: XML_URI.into() }));
        }
        let found = self.spaces.iter().rposition(|s| s.prefix.as_deref() == prefix)?;
        Some(self.spaces[found].clone()).filter(|s| !(prefix.is_none() && s.uri.is_empty()))
    }

    pub fn element(
        &mut self,
        prefix: &Option<String>,
        name: &str,
        before: usize,
        attributes: Vec<Attribute>,
    ) -> Id {
        // The attributes first, as their errors.
        let mut made: Vec<(Option<Rc<Space>>, Attribute, String)> = Vec::new();
        for attribute in attributes {
            let space = attribute.prefix.as_deref().and_then(|p| self.space(Some(p)));
            if let (None, Some(p)) = (&space, &attribute.prefix) {
                let a = &attribute.name;
                self.space_error(&format!("Namespace prefix {p} for {a} on {name} is not defined"));
            }
            for (other_space, other, _) in &made {
                if other.name != attribute.name {
                    continue;
                }
                if other.prefix == attribute.prefix {
                    let whole = whole_name(&attribute.prefix, &attribute.name);
                    self.error(&format!("Attribute {whole} redefined"));
                    break;
                }
                if let (Some(a), Some(b)) = (&space, other_space)
                    && a.uri == b.uri
                {
                    let message =
                        format!("Namespaced Attribute {} in '{}' redefined", attribute.name, a.uri);
                    self.space_error(&message);
                    break;
                }
            }
            let known = match (&space, &attribute.prefix) {
                (None, Some(p)) => format!("{p}:{}", attribute.name),
                _ => attribute.name.clone(),
            };

            made.push((space, attribute, known));
        }
        let mut space = self.space(prefix.as_deref());
        let mut known = name.to_owned();
        if let (None, Some(prefix)) = (&space, prefix) {
            self.space_error(&format!("Namespace prefix {prefix} on {name} is not defined"));
            known = format!("{prefix}:{name}");
        }
        if let Some(found) = &space
            && found.prefix.as_deref() != Some("xml")
            && self.spaces.iter().rposition(|s| s == found).is_some_and(|at| at < self.outside)
        {
            let message = match prefix {
                Some(prefix) => format!("Namespace prefix {prefix} was not found"),
                None => "Namespace default prefix was not found".to_owned(),
            };
            self.warn(About::Spaces, &message);
            space = None;
        }
        let id = self.document.make(Kind::Element, &known, "");
        self.document.nodes[id].space = space;
        self.document.nodes[id].declared = self.spaces[before..].to_vec();
        for (space, attribute, known) in made {
            let made = self.document.make(Kind::Attribute, &known, "");
            self.document.nodes[made].space = space;
            self.document.nodes[made].parent = Some(id);
            for part in attribute.value {
                let part = match part {
                    Part::Text(text) => self.document.make(Kind::Text, "", &text),
                    Part::Entity(name) => self.document.make(Kind::Entity, &name, ""),
                };
                self.document.append(made, part);
            }
            self.document.nodes[id].attributes.push(made);
        }
        self.document.append(self.node, id);
        if !self.options.replaces {
            self.keep_identifiers(&whole_name(prefix, name), id);
        }
        id
    }

    /// The attributes that identify their element: `xml:id` and those declared as `ID`.
    fn keep_identifiers(&mut self, element: &str, id: Id) {
        for attribute in self.document.nodes[id].attributes.clone() {
            let name = Item::new(attribute).name(&self.document);
            let is_own = name == "xml:id";
            if !is_own && !self.is_identifier(element, &name) {
                continue;
            }
            let value = self.document.string(attribute);
            if is_own && !is_plain_name(value.trim_matches([' ', '\t', '\r', '\n'])) {
                let message = format!("xml:id : attribute value {value} is not an NCName");
                self.space_error(&message);
            }
            let known = self.document.ids.len();
            self.document.ids.entry(value.clone()).or_insert(id);
            if self.document.ids.len() == known {
                let local = self.document.nodes[id].name.clone();
                self.element_error(&local, &format!("ID {value} already defined"));
            }
        }
    }

    /// A namespace that a tag declares.
    pub fn declare_space(&mut self, attribute: &Attribute, before: usize) {
        const RESERVED: &str = "http://www.w3.org/2000/xmlns/";
        let uri = self.text_of(&attribute.value);
        let prefix = attribute.prefix.as_ref().map(|_| attribute.name.as_str());
        let shown = prefix.map_or("xmlns".to_owned(), |p| format!("xmlns:{p}"));
        if let Some(prefix) = prefix {
            let message = match prefix {
                "xml" if uri != XML_URI => Some("xml namespace prefix mapped to wrong URI"),
                "xml" => return,
                _ if uri == XML_URI => Some("xml namespace URI mapped to wrong prefix"),
                "xmlns" => Some("redefinition of the xmlns prefix is forbidden"),
                _ if uri == RESERVED => Some("reuse of the xmlns namespace name is forbidden"),
                _ => None,
            };
            if let Some(message) = message {
                return self.space_error(message);
            }
            if uri.is_empty() {
                return self.space_error(&format!("{shown}: Empty XML namespace is not allowed"));
            }
        }
        let scheme = super::chars::uri_scheme(&uri);
        if scheme.is_none() && !uri.is_empty() {
            self.space_error(&format!("{shown}: '{uri}' is not a valid URI"));
        } else if prefix.is_none() && scheme == Some(false) && !uri.is_empty() {
            self.warn(About::Spaces, &format!("{shown}: URI {uri} is not absolute"));
        }
        if prefix.is_none() && uri == XML_URI {
            return self.space_error("xml namespace URI cannot be the default namespace");
        }
        if prefix.is_none() && uri == RESERVED {
            return self.space_error("reuse of the xmlns namespace name is forbidden");
        }
        if self.spaces[before..].iter().any(|s| s.prefix.as_deref() == prefix) {
            return self.error(&format!("Attribute {shown} redefined"));
        }
        self.spaces.push(Rc::new(Space { prefix: prefix.map(Rc::from), uri: uri.as_str().into() }));
    }

    pub fn text_of(&self, value: &[Part]) -> String {
        let mut text = String::new();
        for part in value {
            match part {
                Part::Text(part) => text.push_str(part),
                Part::Entity(name) => {
                    let dtd = self.document.dtd.as_ref();
                    let value = dtd.and_then(|d| d.entities.get(name)?.value.clone());
                    text.push_str(value.as_deref().unwrap_or(""));
                }
            }
        }
        text
    }

    /// `name="value"`
    pub fn attribute(&mut self, element: &Option<String>, of: &str) -> Option<Attribute> {
        let Some((prefix, name)) = self.qualified() else {
            self.error("error parsing attribute name");
            return None;
        };
        let whole = whole_name(&prefix, &name);
        let is_words = self.is_words(&whole_name(element, of), &whole);
        self.input.blanks();
        if !self.input.take("=") {
            self.error(&format!("Specification mandates value for attribute {name}"));
            return None;
        }
        self.input.blanks();
        let mut value = self.value()?;
        if is_words {
            value = words_of(value);
        }
        if prefix.as_deref() == Some("xml") && name == "space" {
            let text = self.text_of(&value);
            let blanks = match text.as_str() {
                "default" => Some(Blanks::Default),
                "preserve" => Some(Blanks::Preserved),
                _ => None,
            };
            match (blanks, self.blanks.last_mut()) {
                (Some(blanks), Some(last)) => *last = blanks,
                _ => self.warn(
                    About::Form,
                    &format!(
                        "Invalid value \"{text}\" for xml:space : \"default\" or \"preserve\" expected"
                    ),
                ),
            }
        }
        Some(Attribute { prefix, name, value })
    }
}

pub(super) fn whole_name(prefix: &Option<String>, name: &str) -> String {
    match prefix {
        Some(prefix) => format!("{prefix}:{name}"),
        None => name.to_owned(),
    }
}

/// Whether a text is a name without colons.
fn is_plain_name(text: &str) -> bool {
    let mut chars = text.chars();
    chars.next().is_some_and(|c| starts_name(c) && c != ':')
        && chars.all(|c| is_in_name(c) && c != ':')
}
