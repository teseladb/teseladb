//! The mentions of characters and of entities, in the text and in the values of the attributes.

use std::rc::Rc;

use super::chars::is_char;
use super::parser::{Blanks, DEEPEST_ENTITY, DEEPEST_TREE, Parser, Part, Stop};
use super::scan::Input;
use super::tree::{Id, Kind};

impl Parser<'_> {
    /// The number of `&#…;`, with the errors of one that is not a character.
    pub fn character(&mut self) -> Option<char> {
        let is_hex = self.input.starts("&#x");
        self.input.skip(if is_hex { 3 } else { 2 });
        let (radix, name) = if is_hex { (16, "hexadecimal") } else { (10, "decimal") };
        let mut value = 0_u32;
        while self.input.byte() != b';' {
            match (self.input.byte() as char).to_digit(radix) {
                Some(digit) => {
                    value = value.saturating_mul(radix).saturating_add(digit).min(0x11_0000)
                }
                None => {
                    self.error(&format!("CharRef: invalid {name} value"));
                    value = 0;
                    break;
                }
            }
            self.input.skip(1);
        }
        self.input.take(";");
        if value >= 0x11_0000 {
            self.error("xmlParseCharRef: character reference out of bounds");
        } else if !is_char(value) {
            self.error(&format!("xmlParseCharRef: invalid xmlChar value {value}"));
        } else {
            return char::from_u32(value);
        }
        None
    }

    /// The name of `&name;`, unless it is one of the five that every document has, whose character is given.
    pub fn entity_name(&mut self) -> Option<Result<char, String>> {
        self.input.skip(1);
        let Some(name) = self.input.name() else {
            self.error("xmlParseEntityRef: no name");
            return None;
        };
        if !self.input.take(";") {
            self.error("EntityRef: expecting ';'");
            return None;
        }
        Some(known_entity(&name).ok_or(name))
    }

    /// Whether the entity can be missing, as its declaration can be out of the document.
    pub fn can_be_outside(&self) -> bool {
        self.document.standalone != 1 && (self.has_external || self.has_parameters)
    }

    /// A mention of an entity between the tags.
    pub fn reference(&mut self) {
        if self.input.ahead(1) == b'#' {
            if let Some(c) = self.character() {
                self.add_reference_text(c);
            }
            return;
        }
        let name = match self.entity_name() {
            None => return,
            Some(Ok(c)) => return self.add_reference_text(c),
            Some(Err(name)) => name,
        };
        let entity = self.document.dtd.as_ref().and_then(|d| d.entities.get(&name).cloned());
        let Some(entity) = entity else {
            if self.can_be_outside() {
                self.add(Kind::Entity, &name, "");
            } else {
                self.error(&format!("Entity '{name}' not defined"));
            }
            return;
        };
        if entity.notation.is_some() {
            return self.error(&format!("Entity reference to unparsed entity {name}"));
        }
        if !self.well_formed {
            return;
        }
        if entity.external.system.as_deref() == Some("") && self.options.replaces {
            return self.error(&format!("Entity '{name}' failed to parse"));
        }
        if let Some(text) = &entity.value {
            if !entity.is_read {
                match self.read_entity(text) {
                    Ok((nodes, depth)) => self.keep_nodes(&name, nodes, depth),
                    Err(Stop::Loop) => {
                        self.error("Detected an entity reference loop");
                        return self.halt();
                    }
                    Err(Stop::Wrong) => {
                        return self.error(&format!("Entity '{name}' failed to parse"));
                    }
                }
            }
            if !self.can_add(text.len()) {
                return;
            }
        }
        if !self.options.replaces {
            self.add(Kind::Entity, &name, "");
            return;
        }
        let dtd = self.document.dtd.clone();
        let depth =
            dtd.iter().filter_map(|d| d.entities.get(&name)).map(|e| e.depth).sum::<usize>();
        self.deepest = self.deepest.max(self.open.len() + depth);
        if self.deepest > DEEPEST_TREE {
            self.error(&format!(
                "Excessive depth in document: {} use XML_PARSE_HUGE option",
                self.deepest
            ));
            return self.halt();
        }
        let nodes = dtd.iter().filter_map(|d| d.entities.get(&name)).flat_map(|e| e.nodes.clone());
        for node in nodes.collect::<Vec<_>>() {
            self.document.copy_into(self.node, node);
        }
    }

    pub fn add_reference_text(&mut self, c: char) {
        self.add(Kind::Text, "", c.encode_utf8(&mut [0; 4]));
    }

    pub fn keep_nodes(&mut self, name: &str, nodes: Vec<Id>, depth: usize) {
        if let Some(dtd) = &mut self.document.dtd
            && let Some(entity) = Rc::make_mut(dtd).entities.get_mut(name)
        {
            (entity.nodes, entity.depth, entity.is_read) = (nodes, depth, true);
        }
    }

    /// Whether the values of the entities are still in proportion to the document.
    pub fn can_add(&mut self, bytes: usize) -> bool {
        /// Up to this size the proportion does not matter.
        const SMALL: usize = 1_000_000;
        const TIMES: usize = 10;
        self.added += bytes;
        if self.added > SMALL && self.added > TIMES * self.input.at {
            self.error("Detected an entity reference loop");
            self.halt();
            return false;
        }
        true
    }

    /// The nodes of the value of an entity.
    pub fn read_entity(&mut self, text: &str) -> Result<(Vec<Id>, usize), Stop> {
        self.depth += 1;
        if self.depth > DEEPEST_ENTITY {
            self.depth -= 1;
            return Err(Stop::Loop);
        }
        self.depth += 1;
        let holder = self.document.make(Kind::Element, "", "");
        let input = std::mem::replace(&mut self.input, Input::new(text));
        let node = std::mem::replace(&mut self.node, holder);
        let outside = std::mem::replace(&mut self.outside, self.spaces.len());
        let blanks = std::mem::replace(&mut self.blanks, vec![Blanks::Unknown]);
        let opened = self.open.len();
        let around = std::mem::replace(&mut self.deepest, opened);
        self.chunk();
        // The ones it left open are not of the document.
        self.open.truncate(opened);
        let depth = self.deepest - self.open.len();
        self.deepest = self.deepest.max(around);
        (self.input, self.node, self.outside, self.blanks) = (input, node, outside, blanks);
        self.depth -= 2;
        if self.halted {
            self.halted = false;
            return Err(Stop::Loop);
        }
        if !self.well_formed {
            return Err(Stop::Wrong);
        }
        Ok((std::mem::take(&mut self.document.nodes[holder].children), depth))
    }

    /// The value of an attribute, with its blanks as spaces.
    pub fn value(&mut self) -> Option<Vec<Part>> {
        let quote = self.input.byte();
        if quote != b'"' && quote != b'\'' {
            self.error("AttValue: \" or ' expected");
            return None;
        }
        self.input.skip(1);
        let mut parts = Vec::new();
        let mut text = String::new();
        while self.is_at_char() && self.input.byte() != quote && self.input.byte() != b'<' {
            if self.input.starts("&#") {
                text.extend(self.character());
            } else if self.input.byte() == b'&' {
                self.reference_in_value(&mut parts, &mut text);
            } else {
                let c = self.input.next();
                text.extend(c.map(|c| if matches!(c, '\t' | '\n') { ' ' } else { c }));
            }
        }
        if self.input.byte() == b'<' {
            self.error("Unescaped '<' not allowed in attributes values");
        } else if self.input.is_at_end() {
            self.error("AttValue: ' expected");
        } else if self.input.byte() != quote {
            self.error("invalid character in attribute value");
        } else {
            self.input.skip(1);
        }
        parts.push(Part::Text(text));
        Some(parts)
    }

    pub fn reference_in_value(&mut self, parts: &mut Vec<Part>, text: &mut String) {
        let name = match self.entity_name() {
            None => return,
            Some(Ok(c)) => return text.push(c),
            Some(Err(name)) => name,
        };
        let mut value = String::new();
        if self.expand(&name, &mut value) && !self.halted {
            if self.options.replaces {
                text.push_str(&value);
            } else {
                // Who asks for the text of the attribute finds that of the entity in its nodes.
                let node = self.document.make(Kind::Text, "", &value);
                if let Some(dtd) = &mut self.document.dtd
                    && let Some(entity) = Rc::make_mut(dtd).entities.get_mut(&name)
                    && entity.nodes.is_empty()
                {
                    entity.nodes.push(node);
                }
                parts.extend([Part::Text(std::mem::take(text)), Part::Entity(name)]);
            }
        }
    }

    /// Adds the text of an entity inside of an attribute, where it cannot have tags.
    pub fn expand(&mut self, name: &str, out: &mut String) -> bool {
        let entity = self.document.dtd.as_ref().and_then(|d| d.entities.get(name).cloned());
        let Some(entity) = entity else {
            if !self.can_be_outside() {
                self.error(&format!("Entity '{name}' not defined"));
            }
            return false;
        };
        let value = match &entity.value {
            _ if entity.notation.is_some() => {
                self.error(&format!("Entity reference to unparsed entity {name}"));
                return false;
            }
            None => {
                self.error(&format!("Attribute references external entity '{name}'"));
                return false;
            }
            Some(value) => value,
        };
        if value.contains('<') {
            self.error(&format!("'<' in entity '{name}' is not allowed in attributes values"));
            return false;
        }
        self.depth += 1;
        if self.depth > DEEPEST_ENTITY {
            self.error("Detected an entity reference loop");
            self.halt();
        } else if self.can_add(value.len()) {
            self.expand_text(value, out);
        }
        self.depth -= 1;
        true
    }

    pub fn expand_text(&mut self, value: &str, out: &mut String) {
        let mut rest = value;
        while let Some(at) = rest.find('&') {
            out.extend(rest[..at].chars().map(as_space));
            rest = &rest[at + 1..];
            if rest.starts_with('#') {
                let (c, after) = self.character_in(rest, "xmlParseStringCharRef");
                out.extend(c);
                rest = after;
                continue;
            }
            let mut input = Input::new(rest);
            let Some(name) = input.name() else {
                self.error("xmlParseStringEntityRef: no name");
                continue;
            };
            rest = &rest[name.len()..];
            let Some(after) = rest.strip_prefix(';') else {
                self.error("EntityRef: expecting ';'");
                continue;
            };
            rest = after;
            match known_entity(&name) {
                Some(c) => out.push(c),
                None => {
                    self.expand(&name, out);
                }
            }
            if self.halted {
                return;
            }
        }
        out.extend(rest.chars().map(as_space));
    }

    /// The character of the `#…;` a text starts with, and the text after it.
    pub fn character_in<'t>(&mut self, text: &'t str, who: &str) -> (Option<char>, &'t str) {
        let (radix, digits, kind) = match text.strip_prefix("#x") {
            Some(digits) => (16, digits, "hexadecimal"),
            None => (10, &text[1..], "decimal"),
        };
        let end = digits.find(|c: char| !c.is_digit(radix)).unwrap_or(digits.len());
        let (digits, after) = digits.split_at(end);
        let Some(after) = after.strip_prefix(';') else {
            self.error(&format!("CharRef: invalid {kind} value"));
            self.error(&format!("{who}: invalid xmlChar value 0"));
            return (None, after);
        };
        let value = digits.chars().filter_map(|c| c.to_digit(radix)).fold(0_u32, |value, digit| {
            value.saturating_mul(radix).saturating_add(digit).min(0x11_0000)
        });
        if value >= 0x11_0000 {
            self.error(&format!("{who}: character reference out of bounds"));
        } else if !is_char(value) {
            self.error(&format!("{who}: invalid xmlChar value {value}"));
        } else {
            return (char::from_u32(value), after);
        }
        (None, after)
    }
}

/// The entities every document has.
pub(super) fn known_entity(name: &str) -> Option<char> {
    Some(match name {
        "lt" => '<',
        "gt" => '>',
        "amp" => '&',
        "quot" => '"',
        "apos" => '\'',
        _ => return None,
    })
}

fn as_space(c: char) -> char {
    if matches!(c, '\t' | '\n' | '\r') { ' ' } else { c }
}

/// The value of an attribute that is a list of words: one space between them and none at the ends.
pub(super) fn words_of(value: Vec<Part>) -> Vec<Part> {
    let last = value.len().saturating_sub(1);
    let mut after_space = true;
    let mut words = Vec::with_capacity(value.len());
    for (n, part) in value.into_iter().enumerate() {
        let Part::Text(text) = part else {
            after_space = false;
            words.push(part);
            continue;
        };
        let mut kept = String::with_capacity(text.len());
        for c in text.chars() {
            if c != ' ' || !after_space {
                kept.push(c);
            }
            after_space = c == ' ';
        }
        if n == last && kept.ends_with(' ') {
            kept.pop();
        }
        words.push(Part::Text(kept));
    }
    words
}
