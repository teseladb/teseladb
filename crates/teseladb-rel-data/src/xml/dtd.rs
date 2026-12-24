//! The declarations of a document: those inside of its `DOCTYPE`, as the ones outside are never read.

use std::rc::Rc;

use super::chars::{is_char, is_in_name, starts_name, uri_scheme};
use super::parser::{Parser, Part};
use super::report::About;
use super::rules::{
    AttributeRule, Default, Dtd, Entity, External, Given, Model, Particle, Rule, Times,
};
use super::scan::Input;
use super::tags::whole_name;
use super::tree::{Kind, Space};

/// How many groups can be one inside of another.
const DEEPEST_GROUP: usize = 128;

/// How many parameter entities can be one inside of another.
const DEEPEST_ENTITY: usize = 40;

impl Parser<'_> {
    fn dtd(&mut self) -> &mut Dtd {
        Rc::make_mut(self.document.dtd.get_or_insert_default())
    }

    pub fn is_in_declarations(&self) -> bool {
        self.reading_dtd
    }

    pub fn declare_aside(&mut self, kind: Kind, name: &str, text: &str) {
        let rule = match kind {
            Kind::Comment => Rule::Comment(text.to_owned()),
            _ => Rule::Instruction(name.to_owned(), text.to_owned()),
        };
        self.dtd().rules.push(rule);
    }

    /// Whether the value of an attribute is a list of words, so that its blanks do not count.
    pub fn is_words(&self, element: &str, attribute: &str) -> bool {
        let rule = self.rule_of(element, attribute);
        rule.is_some_and(|rule| rule.of != "CDATA")
    }

    pub fn is_identifier(&self, element: &str, attribute: &str) -> bool {
        self.rule_of(element, attribute).is_some_and(|rule| rule.of == "ID")
    }

    fn rule_of(&self, element: &str, attribute: &str) -> Option<&AttributeRule> {
        let rules = &self.document.dtd.as_ref()?.attributes;
        rules.iter().find(|rule| rule.element == element && rule.name == attribute)
    }

    /// The attributes an element has when its tag does not say them.
    pub fn defaults_of(&self, prefix: Option<&str>, name: &str) -> Vec<Given> {
        let Some(dtd) = &self.document.dtd else { return Vec::new() };
        let element = whole_name(&prefix.map(str::to_owned), name);
        let rules = dtd.attributes.iter().filter(|rule| rule.element == element);
        let given = rules.filter_map(|rule| match &rule.default {
            Default::Fixed(value) | Default::Value(value) => {
                Some(Given { name: rule.name.clone(), value: value.clone() })
            }
            Default::Required | Default::Implied => None,
        });
        given.collect()
    }

    /// Whether an element can have text, if it is declared.
    pub fn is_mixed(&self, space: Option<&Rc<Space>>, name: &str) -> Option<bool> {
        let elements = &self.document.dtd.as_ref()?.elements;
        let prefix = space.and_then(|s| s.prefix.as_deref()).map(str::to_owned);
        let found = elements.get(&whole_name(&prefix, name))?;
        Some(!matches!(found, Model::Children(_)))
    }

    /// `<!DOCTYPE … >`
    pub fn doctype(&mut self) {
        self.input.skip("<!DOCTYPE".len());
        self.input.blanks();
        let name = self.input.name().unwrap_or_else(|| {
            self.error("xmlParseDocTypeDecl : no DOCTYPE name !");
            String::new()
        });
        self.input.blanks();
        let external = self.external(true);
        self.has_external = external.is_some();
        self.input.blanks();
        let dtd = self.dtd();
        (dtd.name, dtd.external) = (name, external);
        let node = self.document.make(Kind::Dtd, "", "");
        self.document.append(self.node, node);
        if self.input.byte() != b'[' {
            if self.input.byte() != b'>' {
                self.error("DOCTYPE improperly terminated");
            }
            self.input.skip(1);
            return self.load();
        }
        self.input.skip(1);
        self.reading_dtd = true;
        self.declarations();
        self.reading_dtd = false;
        if self.halted {
            return;
        }
        if self.input.take("]") {
            self.input.blanks();
        }
        if !self.input.take(">") {
            self.error("DOCTYPE improperly terminated");
        }
        self.load();
    }

    /// The declarations that are out of the document are never read, but their address has to be right.
    fn load(&mut self) {
        let system = self.document.dtd.as_ref().and_then(|d| d.external.system.as_deref());
        if self.options.defaults
            && self.well_formed
            && system.is_some_and(|uri| uri.is_empty() || uri_scheme(uri).is_none())
        {
            self.error("xmlSAX2ResolveEntity");
        }
    }

    fn declarations(&mut self) {
        while !self.halted && !(self.outer.is_empty() && self.input.byte() == b']') {
            let before = (self.outer.len(), self.input.at);
            self.skip_blanks();
            self.declaration_of_markup();
            self.parameter();
            if before != (self.outer.len(), self.input.at) || self.halted {
                continue;
            }
            self.error(
                "internal error: xmlParseInternalSubset: error detected in Markup declaration",
            );
            match self.outer.pop() {
                Some(outer) => self.input = outer,
                None => return,
            }
        }
    }

    /// Goes over the blanks, and also out of the parameter entities that end.
    fn skip_blanks(&mut self) -> bool {
        let mut any = false;
        loop {
            any |= self.input.blanks();
            if !self.input.is_at_end() {
                return any;
            }
            let Some(outer) = self.outer.pop() else { return any };
            self.input = outer;
            any = true;
        }
    }

    fn declaration_of_markup(&mut self) {
        if self.input.starts("<!ELEMENT") {
            self.element_rule();
        } else if self.input.starts("<!ENTITY") {
            self.entity_rule();
        } else if self.input.starts("<!ATTLIST") {
            self.attribute_rules();
        } else if self.input.starts("<!NOTATION") {
            self.notation_rule();
        } else if self.input.starts("<!--") {
            self.comment();
        } else if self.input.starts("<?") {
            self.instruction();
        }
    }

    /// `%name;`, which puts the value of a parameter entity here.
    fn parameter(&mut self) {
        if !self.input.take("%") {
            return;
        }
        let Some(name) = self.input.name() else {
            return self.error("PEReference: no name");
        };
        if !self.input.take(";") {
            return self.error("PEReference: expecting ';'");
        }
        let entity = self.document.dtd.as_ref().and_then(|d| d.parameters.get(&name).cloned());
        match entity {
            None if self.can_be_outside() => {
                self.warn(About::Form, &format!("PEReference: %{name}; not found"));
            }
            None => self.error(&format!("PEReference: %{name}; not found")),
            Some(Entity { value: Some(value), .. }) => {
                if self.outer.len() >= DEEPEST_ENTITY {
                    self.error("Detected an entity reference loop");
                    self.halt();
                } else if self.can_add(value.len()) {
                    self.outer.push(std::mem::replace(&mut self.input, Input::new(&value)));
                }
            }
            Some(_) => {}
        }
        self.has_parameters = true;
    }

    /// The end of a declaration, which has to be in the same text as its start.
    fn end_of_rule(&mut self, started: usize, what: &str) {
        if started != self.outer.len() {
            self.error(&format!("{what} declaration doesn't start and stop in the same entity"));
        }
        self.input.skip(1);
    }

    fn element_rule(&mut self) {
        let started = self.outer.len();
        self.input.skip("<!ELEMENT".len());
        if !self.skip_blanks() {
            return self.error("Space required after 'ELEMENT'");
        }
        let Some(name) = self.input.name() else {
            return self.error("xmlParseElementDecl: no name for Element");
        };
        if !self.skip_blanks() {
            self.error("Space required after the element name");
        }
        let model = if self.input.take("EMPTY") {
            Some(Model::Empty)
        } else if self.input.take("ANY") {
            Some(Model::Any)
        } else if self.input.take("(") {
            self.skip_blanks();
            if self.input.take("#PCDATA") {
                self.mixed()
            } else {
                self.group(1).map(Model::Children)
            }
        } else {
            return self.error(if self.input.byte() == b'%' && self.outer.is_empty() {
                "PEReference: forbidden within markup decl in internal subset"
            } else {
                "xmlParseElementDecl: 'EMPTY', 'ANY' or '(' expected"
            });
        };
        self.skip_blanks();
        if self.input.byte() != b'>' {
            return self.error("expected '>'");
        }
        self.end_of_rule(started, "Element");
        let Some(model) = model else { return };
        let dtd = self.dtd();
        if !dtd.elements.contains_key(&name) {
            dtd.elements.insert(name.clone(), model);
            dtd.rules.push(Rule::Element(name));
        }
    }

    fn mixed(&mut self) -> Option<Model> {
        self.skip_blanks();
        if self.input.take(")") {
            let times = if self.input.take("*") { Times::Any } else { Times::One };
            return Some(Model::Mixed(Vec::new(), times));
        }
        let mut names = Vec::new();
        while self.input.take("|") {
            self.skip_blanks();
            let Some(name) = self.input.name() else {
                self.error("xmlParseElementMixedContentDecl : Name expected");
                return None;
            };
            names.push(name);
            self.skip_blanks();
        }
        if !self.input.take(")*") {
            self.error("MixedContentDecl : '|' or ')*' expected");
            return None;
        }
        Some(Model::Mixed(names, Times::Any))
    }

    fn times(&mut self) -> Times {
        let times = match self.input.byte() {
            b'?' => Times::Maybe,
            b'*' => Times::Any,
            b'+' => Times::Some,
            _ => return Times::One,
        };
        self.input.skip(1);
        times
    }

    /// The parts between parentheses, after the first one.
    fn group(&mut self, depth: usize) -> Option<Particle> {
        if depth > DEEPEST_GROUP {
            self.error(&format!(
                "xmlParseElementChildrenContentDecl : depth {depth} too deep, use XML_PARSE_HUGE"
            ));
            return None;
        }
        let mut parts = Vec::new();
        let mut kind = None;
        loop {
            self.skip_blanks();
            let part = if self.input.take("(") {
                self.group(depth + 1)?
            } else if let Some(name) = self.input.name() {
                Particle::Name(name, self.times())
            } else {
                self.error("ContentDecl : Name or '(' expected");
                return None;
            };
            parts.push(part);
            self.skip_blanks();
            let sign = self.input.byte();
            match sign {
                b')' => break,
                b',' | b'|' if kind.is_none_or(|k| k == sign) => kind = Some(sign),
                b',' | b'|' => {
                    let wanted = char::from(kind.unwrap_or(sign));
                    self.error(&format!(
                        "xmlParseElementChildrenContentDecl : '{wanted}' expected"
                    ));
                    return None;
                }
                _ => {
                    self.error("ContentDecl : ',' '|' or ')' expected");
                    return None;
                }
            }
            self.input.skip(1);
        }
        self.input.skip(1);
        let times = self.times();
        let one = if parts.len() == 1 { parts.pop() } else { None };
        let whole = one.unwrap_or_else(|| Particle::Group(kind.unwrap_or(b','), parts, Times::One));
        Some(whole.repeat(times))
    }

    fn entity_rule(&mut self) {
        let started = self.outer.len();
        self.input.skip("<!ENTITY".len());
        if !self.skip_blanks() {
            self.error("Space required after '<!ENTITY'");
        }
        let is_parameter = self.input.take("%");
        if is_parameter && !self.skip_blanks() {
            self.error("Space required after '%%'");
        }
        let Some(name) = self.input.name() else {
            return self.error("xmlParseEntityDecl: no name");
        };
        if name.contains(':') {
            self.space_error(&format!("colons are forbidden from entities names '{name}'"));
        }
        if !self.skip_blanks() {
            self.error("Space required after the entity name");
        }
        let entity = self.entity(is_parameter);
        if self.halted {
            return;
        }
        self.skip_blanks();
        if self.input.byte() != b'>' {
            self.error(&format!("xmlParseEntityDecl: entity {name} not terminated"));
            return self.halt();
        }
        self.end_of_rule(started, "Entity");
        let Some(entity) = entity else { return };
        let dtd = self.dtd();
        let list = if is_parameter { &mut dtd.parameters } else { &mut dtd.entities };
        if !list.contains_key(&name) {
            list.insert(name.clone(), entity);
            dtd.rules.push(Rule::Entity(is_parameter, name));
        }
    }

    fn entity(&mut self, is_parameter: bool) -> Option<Entity> {
        if matches!(self.input.byte(), b'"' | b'\'') {
            let (value, written) = self.entity_value()?;
            return Some(Entity { value: Some(value), written, ..Entity::default() });
        }
        let external = self.external(true);
        if !external.is_some() {
            self.error("Entity value required");
        }
        let mut is_right = external.system.is_some();
        if let Some(uri) = &external.system {
            if uri_scheme(uri).is_none() {
                self.error(&format!("Invalid URI: {uri}"));
                is_right = false;
            } else if uri.contains('#') {
                self.error("Fragment not allowed");
                is_right = false;
            }
        }
        let mut notation = None;
        if !is_parameter {
            if self.input.byte() != b'>' && !self.skip_blanks() {
                self.error("Space required before 'NDATA'");
            }
            if self.input.take("NDATA") {
                if !self.skip_blanks() {
                    self.error("Space required after 'NDATA'");
                }
                notation = Some(self.input.name().unwrap_or_default());
            }
        }
        is_right.then(|| Entity { external, notation, ..Entity::default() })
    }

    /// The value of an entity, and as it was written.
    fn entity_value(&mut self) -> Option<(String, String)> {
        let quote = char::from(self.input.byte());
        self.input.skip(1);
        let mut written = String::new();
        while let Some(c) = self.input.char().filter(|c| is_char((*c).into()) && *c != quote) {
            written.extend(self.input.next().filter(|_| c != quote));
        }
        if self.input.char() != Some(quote) {
            self.error("EntityValue: \" or ' expected");
            return None;
        }
        self.input.skip(1);
        self.check_mentions(&written)?;
        let mut value = String::new();
        let mut rest = written.as_str();
        while let Some(at) = rest.find("&#") {
            value.push_str(&rest[..at]);
            let (c, after) = self.character_in(&rest[at + 1..], "xmlParseStringCharRef");
            value.extend(c);
            rest = after;
        }
        value.push_str(rest);
        Some((value, written))
    }

    /// The mentions of entities in the value of another have to be whole, and the parameter ones cannot be there.
    fn check_mentions(&mut self, value: &str) -> Option<()> {
        let mut rest = value;
        while let Some(at) = rest.find(['%', '&']) {
            let sign = char::from(rest.as_bytes()[at]);
            rest = &rest[at + 1..];
            if sign == '&' && rest.starts_with('#') {
                continue;
            }
            let mut input = Input::new(rest);
            let name = input.name();
            if name.is_none() || input.byte() != b';' {
                self.error(&format!(
                    "EntityValue: '{sign}' forbidden except for entities references"
                ));
                return None;
            }
            if sign == '%' && self.outer.is_empty() {
                self.error("PEReferences forbidden in internal subset");
                return None;
            }
            rest = &rest[input.at + 1..];
        }
        Some(())
    }

    /// The addresses after `SYSTEM` or `PUBLIC`. A notation can have only the public one.
    fn external(&mut self, needs_system: bool) -> External {
        let mut external = External::default();
        if self.input.take("SYSTEM") {
            if !self.input.blanks() {
                self.error("Space required after 'SYSTEM'");
            }
        } else if self.input.take("PUBLIC") {
            if !self.input.blanks() {
                self.error("Space required after 'PUBLIC'");
            }
            external.public = self.literal(is_public);
            if external.public.is_none() {
                self.error("PUBLIC, the Public Identifier is missing");
            }
            let has_blanks = self.input.blanks();
            if needs_system && !has_blanks {
                self.error("Space required after the Public Identifier");
            }
            if !needs_system && !(has_blanks && matches!(self.input.byte(), b'"' | b'\'')) {
                return external;
            }
        } else {
            return external;
        }
        external.system = self.literal(|c| is_char(c.into()));
        if external.system.is_none() {
            self.error("SYSTEM or PUBLIC, the URI is missing");
        }
        external
    }

    fn literal(&mut self, test: impl Fn(char) -> bool) -> Option<String> {
        let quote = char::from(self.input.byte());
        if quote != '"' && quote != '\'' {
            self.error("SystemLiteral \" or ' expected");
            return None;
        }
        self.input.skip(1);
        let text = self.input.take_while(|c| c != quote && test(c));
        if self.input.char() == Some(quote) {
            self.input.skip(1);
        } else {
            self.error("Unfinished System or Public ID \" or ' expected");
        }
        Some(text)
    }

    fn notation_rule(&mut self) {
        let started = self.outer.len();
        self.input.skip("<!NOTATION".len());
        if !self.input.blanks() {
            return self.error("Space required after '<!NOTATION'");
        }
        let Some(name) = self.input.name() else {
            return self.error("NOTATION: Name expected here");
        };
        if name.contains(':') {
            self.space_error(&format!("colons are forbidden from notation names '{name}'"));
        }
        if !self.input.blanks() {
            return self.error("Space required after the NOTATION name'");
        }
        let external = self.external(false);
        self.input.blanks();
        if self.input.byte() != b'>' {
            return self.error("'>' required to close NOTATION declaration");
        }
        self.end_of_rule(started, "Notation");
        let dtd = self.dtd();
        if external.is_some() && !dtd.notations.iter().any(|(known, _)| *known == name) {
            dtd.notations.push((name, external));
        }
    }

    fn attribute_rules(&mut self) {
        let started = self.outer.len();
        self.input.skip("<!ATTLIST".len());
        if !self.skip_blanks() {
            self.error("Space required after '<!ATTLIST'");
        }
        let Some(element) = self.input.name() else {
            return self.error("ATTLIST: no name for Element");
        };
        self.skip_blanks();
        while self.input.byte() != b'>' && !self.input.is_at_end() && !self.halted {
            if self.attribute_rule(&element).is_none() {
                break;
            }
        }
        if self.input.byte() == b'>' {
            self.end_of_rule(started, "Attribute list");
        }
    }

    fn attribute_rule(&mut self, element: &str) -> Option<()> {
        let Some(name) = self.input.name() else {
            self.error("ATTLIST: no name for Attribute");
            return None;
        };
        if !self.skip_blanks() {
            self.error("Space required after the attribute name");
            return None;
        }
        let of = self.attribute_type()?;
        if !self.skip_blanks() {
            self.error("Space required after the attribute type");
            return None;
        }
        let mut default = self.default_value(of != "CDATA");
        if self.input.byte() != b'>' && !self.skip_blanks() {
            self.error("Space required after the attribute default value");
            return None;
        }
        if let Default::Fixed(value) | Default::Value(value) = &default
            && !is_right_default(&of, value)
        {
            self.space_error(&format!("Attribute {element} of {name}: invalid default value"));
            default = Default::Implied;
        }
        if self.rule_of(element, &name).is_none() {
            if of == "ID" {
                let rules = self.document.dtd.iter().flat_map(|d| &d.attributes);
                if rules.filter(|r| r.element == element && r.of == "ID").count() > 0 {
                    let message =
                        format!("Element {element} has too may ID attributes defined : {name}");
                    self.space_error(&message);
                }
            }
            let dtd = self.dtd();
            dtd.rules.push(Rule::Attribute(dtd.attributes.len()));
            dtd.attributes.push(AttributeRule { element: element.to_owned(), name, of, default });
        }
        Some(())
    }

    fn attribute_type(&mut self) -> Option<String> {
        const WORDS: [&str; 8] =
            ["CDATA", "IDREFS", "IDREF", "ID", "ENTITY", "ENTITIES", "NMTOKENS", "NMTOKEN"];
        if let Some(word) = WORDS.iter().find(|word| self.input.take(word)) {
            return Some((*word).to_owned());
        }
        let is_notation = self.input.take("NOTATION");
        if is_notation && !self.input.blanks() {
            self.error("Space required after 'NOTATION'");
            return None;
        }
        let [start, name, end] = if is_notation {
            [
                "NOTATION: Name expected here",
                "Name expected in NOTATION declaration",
                "'>' required to close NOTATION declaration",
            ]
        } else {
            [
                "'(' required to start ATTLIST enumeration",
                "NmToken expected in ATTLIST enumeration",
                "')' required to finish ATTLIST enumeration",
            ]
        };
        if self.input.byte() != b'(' {
            self.error(start);
            return None;
        }
        let mut words = Vec::new();
        loop {
            self.input.skip(1);
            self.input.blanks();
            let word = if is_notation { self.input.name() } else { self.input.token() };
            let Some(word) = word else {
                self.error(name);
                return None;
            };
            words.push(word);
            self.input.blanks();
            if self.input.byte() != b'|' {
                break;
            }
        }
        if !self.input.take(")") {
            self.error(end);
            if is_notation {
                return None;
            }
        }
        let words = words.join(" | ");
        Some(if is_notation { format!("NOTATION ({words})") } else { format!("({words})") })
    }

    fn default_value(&mut self, is_words: bool) -> Default {
        if self.input.take("#REQUIRED") {
            return Default::Required;
        }
        if self.input.take("#IMPLIED") {
            return Default::Implied;
        }
        let is_fixed = self.input.take("#FIXED");
        if is_fixed && !self.skip_blanks() {
            self.error("Space required after '#FIXED'");
        }
        // Here the entities are always replaced.
        let replaces = std::mem::replace(&mut self.options.replaces, true);
        let value = self.value();
        self.options.replaces = replaces;
        let Some(value) = value else {
            self.error("Attribute default value declaration error");
            return Default::Implied;
        };
        let text: String =
            value.iter().map(|p| if let Part::Text(p) = p { p.as_str() } else { "" }).collect();
        let text = if is_words { words_of(&text) } else { text };
        if is_fixed { Default::Fixed(text) } else { Default::Value(text) }
    }
}

fn words_of(text: &str) -> String {
    text.split(' ').filter(|word| !word.is_empty()).collect::<Vec<_>>().join(" ")
}

fn is_public(c: char) -> bool {
    c.is_ascii_alphanumeric() || " \r\n-'()+,./:=?;!*#@$_%".contains(c)
}

fn is_right_default(of: &str, value: &str) -> bool {
    let is_name = |word: &str| word.starts_with(starts_name) && word.chars().all(is_in_name);
    let is_token = |word: &str| !word.is_empty() && word.chars().all(is_in_name);
    match of {
        "CDATA" => true,
        "ID" | "IDREF" | "ENTITY" => is_name(value),
        "IDREFS" | "ENTITIES" => value.split(' ').all(is_name),
        "NMTOKENS" => value.split(' ').all(is_token),
        _ => is_token(value),
    }
}
