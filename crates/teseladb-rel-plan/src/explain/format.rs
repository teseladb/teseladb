//! Writes the report in each of its formats. Translated from commands/explain_format.c of the reference (see NOTICE).

use teseladb_names::rel::EXPLAIN_NAMESPACE;
use teseladb_rel_data::json::write::escape;

/// How the report is written.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Format {
    /// Lines for people.
    #[default]
    Text,
    /// A document of XML.
    Xml,
    /// A document of JSON.
    Json,
    /// A document of YAML.
    Yaml,
}

/// How a tag of XML is written.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tag {
    Open,
    Close,
    Empty,
}

/// The report while it is written.
#[derive(Clone, Debug, Default)]
pub struct Output {
    pub format: Format,
    pub text: String,
    /// How deep it is, in units of two spaces.
    pub indent: usize,
    /// Whether each of the open groups has something already. A group of YAML with a label starts as if it had.
    groups: Vec<bool>,
}

/// What `save_group` took out, to go on with it later.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Saved(bool);

impl Output {
    pub fn new(format: Format) -> Output {
        Output { format, ..Output::default() }
    }

    pub fn is_text(&self) -> bool {
        self.format == Format::Text
    }

    pub fn push(&mut self, text: &str) {
        self.text.push_str(text);
    }

    fn spaces(&mut self, units: usize) {
        self.text.extend(std::iter::repeat_n("  ", units));
    }

    fn quoted(&mut self, text: &str) {
        let mut out = Vec::new();
        escape(text.as_bytes(), &mut out);
        self.text.push_str(&String::from_utf8_lossy(&out));
    }

    /// Text inside a document of XML.
    fn escaped(&mut self, text: &str) {
        for c in text.chars() {
            match c {
                '&' => self.push("&amp;"),
                '<' => self.push("&lt;"),
                '>' => self.push("&gt;"),
                '\r' => self.push("&#x0d;"),
                c => self.text.push(c),
            }
        }
    }

    /// A list of texts: `ExplainPropertyList`.
    pub fn list<T: AsRef<str>>(&mut self, label: &str, items: &[T]) {
        match self.format {
            Format::Text => {
                self.indent_text();
                self.push(label);
                self.push(": ");
                for (i, item) in items.iter().enumerate() {
                    self.push(if i == 0 { "" } else { ", " });
                    self.push(item.as_ref());
                }
                self.push("\n");
            }
            Format::Xml => {
                self.tag(label, Tag::Open, true);
                for item in items {
                    self.spaces(self.indent + 1);
                    self.push("<Item>");
                    self.escaped(item.as_ref());
                    self.push("</Item>\n");
                }
                self.tag(label, Tag::Close, true);
            }
            Format::Json => {
                self.json_label(Some(label));
                self.items(items);
            }
            Format::Yaml => {
                self.yaml_line();
                self.push(label);
                self.push(": ");
                for item in items {
                    self.push("\n");
                    self.spaces(self.indent + 1);
                    self.push("- ");
                    self.quoted(item.as_ref());
                }
            }
        }
    }

    /// The same inside a group whose items have no label: `ExplainPropertyListNested`.
    pub fn nested_list<T: AsRef<str>>(&mut self, label: &str, items: &[T]) {
        match self.format {
            Format::Text | Format::Xml => self.list(label, items),
            Format::Json => {
                self.json_label(None);
                self.items(items);
            }
            Format::Yaml => {
                self.yaml_line();
                self.push("- ");
                self.items(items);
            }
        }
    }

    fn items<T: AsRef<str>>(&mut self, items: &[T]) {
        self.push("[");
        for (i, item) in items.iter().enumerate() {
            self.push(if i == 0 { "" } else { ", " });
            self.quoted(item.as_ref());
        }
        self.push("]");
    }

    fn property(&mut self, label: &str, unit: Option<&str>, value: &str, numeric: bool) {
        match self.format {
            Format::Text => {
                self.indent_text();
                self.push(label);
                self.push(": ");
                self.push(value);
                if let Some(unit) = unit {
                    self.push(" ");
                    self.push(unit);
                }
                self.push("\n");
            }
            Format::Xml => {
                self.spaces(self.indent);
                self.tag(label, Tag::Open, false);
                self.escaped(value);
                self.tag(label, Tag::Close, false);
                self.push("\n");
            }
            Format::Json => {
                self.json_label(Some(label));
                self.value(value, numeric);
            }
            Format::Yaml => {
                self.yaml_line();
                self.push(label);
                self.push(": ");
                self.value(value, numeric);
            }
        }
    }

    fn value(&mut self, value: &str, numeric: bool) {
        if numeric { self.push(value) } else { self.quoted(value) }
    }

    /// `ExplainPropertyText`.
    pub fn string(&mut self, label: &str, value: &str) {
        self.property(label, None, value, false);
    }

    /// `ExplainPropertyInteger` and `ExplainPropertyUInteger`. The unit is only for the lines.
    pub fn number(&mut self, label: &str, unit: Option<&str>, value: impl ToString) {
        self.property(label, unit, &value.to_string(), true);
    }

    /// `ExplainPropertyFloat`.
    pub fn float(&mut self, label: &str, unit: Option<&str>, value: f64, digits: usize) {
        self.property(label, unit, &format!("{value:.digits$}"), true);
    }

    /// `ExplainPropertyBool`.
    pub fn boolean(&mut self, label: &str, value: bool) {
        self.property(label, None, if value { "true" } else { "false" }, true);
    }

    /// Opens a group of things that go together, with labels of their own (`labeled`) or not: `ExplainOpenGroup`.
    pub fn open(&mut self, kind: &str, label: Option<&str>, labeled: bool) {
        match self.format {
            Format::Text => return,
            Format::Xml => self.tag(kind, Tag::Open, true),
            Format::Json => {
                self.json_label(label);
                self.push(if labeled { "{" } else { "[" });
                self.groups.push(false);
            }
            Format::Yaml => {
                self.yaml_line();
                match label {
                    Some(label) => {
                        self.push(label);
                        self.push(": ");
                    }
                    None => self.push("- "),
                }
                self.groups.push(label.is_some());
            }
        }
        self.indent += 1;
    }

    /// Closes it: `ExplainCloseGroup`.
    pub fn close(&mut self, kind: &str, labeled: bool) {
        if self.is_text() {
            return;
        }
        self.indent -= 1;
        match self.format {
            Format::Text => {}
            Format::Xml => self.tag(kind, Tag::Close, true),
            Format::Json => {
                self.push("\n");
                self.spaces(self.indent);
                self.push(if labeled { "}" } else { "]" });
                self.groups.pop();
            }
            Format::Yaml => {
                self.groups.pop();
            }
        }
    }

    /// Starts a group whose content is written now and whose start is written later: `ExplainOpenSetAsideGroup`.
    pub fn open_aside(&mut self, label: Option<&str>, depth: usize) {
        match self.format {
            Format::Text => return,
            Format::Xml => {}
            Format::Json => self.groups.push(false),
            Format::Yaml => self.groups.push(label.is_some()),
        }
        self.indent += depth;
    }

    /// Goes back to what was being written before: `ExplainSaveGroup`.
    pub fn save(&mut self, depth: usize) -> Saved {
        match self.format {
            Format::Text => return Saved::default(),
            Format::Xml => {
                self.indent -= depth;
                return Saved::default();
            }
            Format::Json | Format::Yaml => self.indent -= depth,
        }
        Saved(self.groups.pop().unwrap_or_default())
    }

    /// Goes on with a group: `ExplainRestoreGroup`.
    pub fn restore(&mut self, depth: usize, saved: Saved) {
        match self.format {
            Format::Text => return,
            Format::Xml => {}
            Format::Json | Format::Yaml => self.groups.push(saved.0),
        }
        self.indent += depth;
    }

    /// A group with nothing: `ExplainDummyGroup`.
    pub fn dummy(&mut self, kind: &str) {
        match self.format {
            Format::Text => {}
            Format::Xml => self.tag(kind, Tag::Empty, true),
            Format::Json => {
                self.json_label(None);
                self.quoted(kind);
            }
            Format::Yaml => {
                self.yaml_line();
                self.push("- ");
                self.quoted(kind);
            }
        }
    }

    /// `ExplainBeginOutput`.
    pub fn begin(&mut self) {
        match self.format {
            Format::Text => {}
            Format::Xml => {
                self.text.push_str(&format!("<explain xmlns=\"{EXPLAIN_NAMESPACE}\">\n"));
                self.indent += 1;
            }
            Format::Json => {
                self.push("[");
                self.groups.push(false);
                self.indent += 1;
            }
            Format::Yaml => self.groups.push(false),
        }
    }

    /// `ExplainEndOutput`.
    pub fn end(&mut self) {
        match self.format {
            Format::Text => {}
            Format::Xml => {
                self.indent -= 1;
                self.push("</explain>");
            }
            Format::Json => {
                self.indent -= 1;
                self.push("\n]");
                self.groups.pop();
            }
            Format::Yaml => {
                self.groups.pop();
            }
        }
    }

    /// Between two plans: `ExplainSeparatePlans`.
    pub fn separate(&mut self) {
        if self.is_text() {
            self.push("\n");
        }
    }

    fn tag(&mut self, name: &str, tag: Tag, alone: bool) {
        if alone {
            self.spaces(self.indent);
        }
        self.push(if tag == Tag::Close { "</" } else { "<" });
        let valid = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
        self.text.extend(name.chars().map(|c| if valid(c) { c } else { '-' }));
        self.push(if tag == Tag::Empty { " />" } else { ">" });
        if alone {
            self.push("\n");
        }
    }

    /// The spaces of a line, if it is starting: `ExplainIndentText`.
    pub fn indent_text(&mut self) {
        if self.text.is_empty() || self.text.ends_with('\n') {
            self.spaces(self.indent);
        }
    }

    fn json_label(&mut self, label: Option<&str>) {
        if let Some(some) = self.groups.last_mut()
            && std::mem::replace(some, true)
        {
            self.push(",");
        }
        self.push("\n");
        self.spaces(self.indent);
        if let Some(label) = label {
            self.quoted(label);
            self.push(": ");
        }
    }

    fn yaml_line(&mut self) {
        if let Some(some) = self.groups.last_mut()
            && std::mem::replace(some, true)
        {
            self.push("\n");
            self.spaces(self.indent);
        }
    }
}
