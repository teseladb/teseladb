//! What the generated code uses: the visitors, and the text form in which the catalogs keep expressions and queries.
//!
//! A struct is `{NAME :field value …}`, a list `(a b)`, a text `"…"` with `\` before `"` and `\`, and what is missing `<>`.
//! Locations are written as -1: they point into a statement that is not kept.

use std::fmt;
use std::ops::ControlFlow;

use teseladb_rel_core::{Datum, Oid};

use crate::bitmapset::Bitmapset;
use crate::generated::structs::{Node, Query};

/// Whether a visit goes on.
pub type Flow = ControlFlow<()>;

/// Looks at the nodes of a tree.
pub trait Visitor {
    /// A node. To go on below it, call `node.visit_children(self)`.
    fn node(&mut self, node: &Node) -> Flow;
    /// A query inside the tree; `false` leaves out what it holds.
    fn enter_query(&mut self, _query: &Query) -> ControlFlow<(), bool> {
        Flow::Continue(())?;
        ControlFlow::Continue(true)
    }
}

/// Changes the nodes of a tree in their place.
pub trait VisitorMut {
    /// A node, which can be replaced. To go on below it, call `node.visit_children_mut(self)`.
    fn node(&mut self, node: &mut Node) -> Flow;
    /// A query inside the tree; `false` leaves out what it holds.
    fn enter_query(&mut self, _query: &mut Query) -> ControlFlow<(), bool> {
        ControlFlow::Continue(true)
    }
}

/// What holds nodes. A struct in a field of its own type is not given to `Visitor::node`, but the nodes it holds are.
pub trait Visit {
    /// Visits the nodes it holds.
    fn visit(&self, v: &mut dyn Visitor) -> Flow;
    /// Visits them and lets the visitor change them.
    fn visit_mut(&mut self, v: &mut dyn VisitorMut) -> Flow;
}

impl Visit for Node {
    fn visit(&self, v: &mut dyn Visitor) -> Flow {
        v.node(self)
    }

    fn visit_mut(&mut self, v: &mut dyn VisitorMut) -> Flow {
        v.node(self)
    }
}

impl<T: Visit> Visit for Vec<T> {
    fn visit(&self, v: &mut dyn Visitor) -> Flow {
        self.iter().try_for_each(|n| n.visit(v))
    }

    fn visit_mut(&mut self, v: &mut dyn VisitorMut) -> Flow {
        self.iter_mut().try_for_each(|n| n.visit_mut(v))
    }
}

impl<T: Visit> Visit for Option<T> {
    fn visit(&self, v: &mut dyn Visitor) -> Flow {
        self.iter().try_for_each(|n| n.visit(v))
    }

    fn visit_mut(&mut self, v: &mut dyn VisitorMut) -> Flow {
        self.iter_mut().try_for_each(|n| n.visit_mut(v))
    }
}

impl<T: Visit> Visit for Box<T> {
    fn visit(&self, v: &mut dyn Visitor) -> Flow {
        (**self).visit(v)
    }

    fn visit_mut(&mut self, v: &mut dyn VisitorMut) -> Flow {
        (**self).visit_mut(v)
    }
}

/// An enumeration written as its number.
pub trait TextEnum: Sized + Copy {
    /// Its number.
    fn number(self) -> i32;
    /// The value of a number.
    fn from_number(n: i32) -> Option<Self>;
}

/// A text that is not a tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadError(String);

impl ReadError {
    pub(crate) fn new(text: impl Into<String>) -> ReadError {
        ReadError(text.into())
    }
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ReadError {}

/// What has a text form.
pub trait Text: Sized {
    /// Writes it.
    fn write(&self, out: &mut Writer);
    /// Reads it.
    fn read(input: &mut Reader<'_>) -> Result<Self, ReadError>;
}

/// The text of a tree.
pub fn to_text(value: &impl Text) -> String {
    let mut out = Writer::default();
    value.write(&mut out);
    out.text
}

/// The text of a tree with the places of its nodes in the statement, which are for a person who looks for an error.
pub fn to_text_with_locations(value: &impl Text) -> String {
    let mut out = Writer { locations: true, ..Writer::default() };
    value.write(&mut out);
    out.text
}

/// The tree of a text.
pub fn from_text<T: Text>(text: &str) -> Result<T, ReadError> {
    let mut input = Reader { text, depth: 0 };
    let value = T::read(&mut input)?;
    match input.peek() {
        None => Ok(value),
        Some(c) => Err(ReadError::new(format!("unexpected {c:?} after a tree"))),
    }
}

/// Where a tree is written.
#[derive(Debug, Default)]
pub struct Writer {
    text: String,
    /// Whether the places are written; if not, they are -1.
    locations: bool,
}

impl Writer {
    fn token(&mut self, text: &str) {
        if !self.text.is_empty() && !self.text.ends_with(['(', ' ']) {
            self.text.push(' ');
        }
        self.text.push_str(text);
    }

    fn quoted(&mut self, mark: &str, text: &str) {
        self.token(mark);
        self.text.push('"');
        for c in text.chars() {
            if matches!(c, '"' | '\\') {
                self.text.push('\\');
            }
            self.text.push(c);
        }
        self.text.push('"');
    }

    pub(crate) fn open(&mut self, name: &str) {
        self.token("{");
        self.text.push_str(name);
    }

    pub(crate) fn field(&mut self, name: &str, value: &impl Text) {
        self.text.push_str(" :");
        self.text.push_str(name);
        value.write(self);
    }

    pub(crate) fn location(&mut self, name: &str, value: i32) {
        self.field(name, &if self.locations { value } else { -1 });
    }

    pub(crate) fn close(&mut self) {
        self.text.push('}');
    }
}

/// How deep a tree can be read.
const MAX_DEPTH: usize = 2000;

/// Where a tree is read from.
#[derive(Debug)]
pub struct Reader<'a> {
    text: &'a str,
    depth: usize,
}

impl<'a> Reader<'a> {
    fn peek(&mut self) -> Option<char> {
        self.text = self.text.trim_start();
        self.text.chars().next()
    }

    fn eat(&mut self, text: &str) -> bool {
        self.peek();
        let rest = self.text.strip_prefix(text);
        self.text = rest.unwrap_or(self.text);
        rest.is_some()
    }

    fn need(&mut self, text: &str) -> Result<(), ReadError> {
        if self.eat(text) {
            return Ok(());
        }
        Err(ReadError::new(format!(
            "{text:?} was expected before {:?}",
            self.text.chars().take(20).collect::<String>()
        )))
    }

    /// The characters up to a space or a mark.
    fn token(&mut self) -> &'a str {
        self.peek();
        let end = self.text.find([' ', '(', ')', '{', '}']).unwrap_or(self.text.len());
        let (token, rest) = self.text.split_at(end);
        self.text = rest;
        token
    }

    fn number<T: std::str::FromStr>(&mut self) -> Result<T, ReadError> {
        let token = self.token();
        token.parse().map_err(|_| ReadError::new(format!("{token:?} is not a number of its field")))
    }

    fn quoted(&mut self) -> Result<String, ReadError> {
        self.need("\"")?;
        let mut out = String::new();
        let mut chars = self.text.char_indices();
        while let Some((i, c)) = chars.next() {
            match c {
                '"' => {
                    self.text = &self.text[i + 1..];
                    return Ok(out);
                }
                '\\' => out.extend(chars.next().map(|(_, c)| c)),
                c => out.push(c),
            }
        }
        Err(ReadError::new("a text without its end"))
    }

    pub(crate) fn open(&mut self, name: &str) -> Result<(), ReadError> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(ReadError::new("the tree is too deep"));
        }
        self.need("{")?;
        match self.token() {
            token if token == name => Ok(()),
            token => Err(ReadError::new(format!("{name} was expected, not {token:?}"))),
        }
    }

    pub(crate) fn field<T: Text>(&mut self, name: &str) -> Result<T, ReadError> {
        self.need(":")?;
        match self.token() {
            token if token == name => T::read(self),
            token => Err(ReadError::new(format!("the field {name} was expected, not {token:?}"))),
        }
    }

    pub(crate) fn close(&mut self) -> Result<(), ReadError> {
        self.depth -= 1;
        self.need("}")
    }

    fn list<T>(
        &mut self,
        mut item: impl FnMut(&mut Self) -> Result<T, ReadError>,
    ) -> Result<Vec<T>, ReadError> {
        self.need("(")?;
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(ReadError::new("the tree is too deep"));
        }
        let mut out = Vec::new();
        while !self.eat(")") {
            out.push(item(self)?);
        }
        self.depth -= 1;
        Ok(out)
    }
}

macro_rules! numbers {
    ($($type:ty),*) => {
        $(impl Text for $type {
            fn write(&self, out: &mut Writer) {
                out.token(&self.to_string());
            }

            fn read(input: &mut Reader<'_>) -> Result<Self, ReadError> {
                input.number()
            }
        })*
    };
}
numbers!(bool, u8, i8, i16, u16, i32, u32, i64, u64, usize, f64);

impl Text for Oid {
    fn write(&self, out: &mut Writer) {
        self.0.write(out);
    }

    fn read(input: &mut Reader<'_>) -> Result<Self, ReadError> {
        input.number().map(Oid)
    }
}

impl Text for String {
    fn write(&self, out: &mut Writer) {
        out.quoted("", self);
    }

    fn read(input: &mut Reader<'_>) -> Result<Self, ReadError> {
        input.quoted()
    }
}

impl Text for Bitmapset {
    fn write(&self, out: &mut Writer) {
        out.token("(b");
        self.iter().for_each(|m| m.write(out));
        out.text.push(')');
    }

    fn read(input: &mut Reader<'_>) -> Result<Self, ReadError> {
        let mut first = true;
        let members = input.list(|r| {
            if std::mem::take(&mut first) {
                r.need("b")?;
                return Ok(None);
            }
            // A set is of columns and of tables: no member is larger than the numbers they have.
            r.number::<u32>().map(|m| Some(m as usize))
        })?;
        Ok(members.into_iter().flatten().collect())
    }
}

impl<T: Text> Text for Option<T> {
    fn write(&self, out: &mut Writer) {
        match self {
            Some(value) => value.write(out),
            None => out.token("<>"),
        }
    }

    fn read(input: &mut Reader<'_>) -> Result<Self, ReadError> {
        if input.eat("<>") { Ok(None) } else { T::read(input).map(Some) }
    }
}

impl<T: Text> Text for Box<T> {
    fn write(&self, out: &mut Writer) {
        (**self).write(out);
    }

    fn read(input: &mut Reader<'_>) -> Result<Self, ReadError> {
        T::read(input).map(Box::new)
    }
}

impl<T: Text> Text for Vec<T> {
    fn write(&self, out: &mut Writer) {
        out.token("(");
        self.iter().for_each(|v| v.write(out));
        out.text.push(')');
    }

    fn read(input: &mut Reader<'_>) -> Result<Self, ReadError> {
        input.list(T::read)
    }
}

impl Text for Datum {
    fn write(&self, out: &mut Writer) {
        out.token(&match self {
            Datum::Bool(v) => format!("bool:{v}"),
            Datum::Char(v) => format!("char:{v}"),
            Datum::Int2(v) => format!("int2:{v}"),
            Datum::Int4(v) => format!("int4:{v}"),
            Datum::Int8(v) => format!("int8:{v}"),
            Datum::Oid(v) => format!("oid:{v}"),
            Datum::Float4(v) => format!("float4:{}", v.to_bits()),
            Datum::Float8(v) => format!("float8:{}", v.to_bits()),
            Datum::Bytes(v) => {
                v.iter().fold("bytes:".to_owned(), |text, b| text + &format!("{b:02x}"))
            }
        });
    }

    fn read(input: &mut Reader<'_>) -> Result<Self, ReadError> {
        fn number<T: std::str::FromStr>(text: &str) -> Result<T, ReadError> {
            text.parse()
                .map_err(|_| ReadError::new(format!("{text:?} is not the value of a constant")))
        }
        let token = input.token();
        let (kind, text) = token
            .split_once(':')
            .ok_or_else(|| ReadError::new(format!("{token:?} is not a constant")))?;
        Ok(match kind {
            "bool" => Datum::Bool(number(text)?),
            "char" => Datum::Char(number(text)?),
            "int2" => Datum::Int2(number(text)?),
            "int4" => Datum::Int4(number(text)?),
            "int8" => Datum::Int8(number(text)?),
            "oid" => Datum::Oid(Oid(number(text)?)),
            "float4" => Datum::Float4(f32::from_bits(number(text)?)),
            "float8" => Datum::Float8(f64::from_bits(number(text)?)),
            "bytes" if text.len().is_multiple_of(2) && text.is_ascii() => {
                let byte = |i| {
                    u8::from_str_radix(&text[i..i + 2], 16)
                        .map_err(|_| ReadError::new("wrong bytes in a constant"))
                };
                Datum::from((0..text.len()).step_by(2).map(byte).collect::<Result<Vec<u8>, _>>()?)
            }
            _ => return Err(ReadError::new(format!("{kind:?} is not a kind of constant"))),
        })
    }
}

/// Reads a struct in a frame of its own: the reader of any node would have the frames of all of them at each level.
#[inline(never)]
pub(crate) fn read_boxed<T: Text>(input: &mut Reader<'_>) -> Result<Box<T>, ReadError> {
    T::read(input).map(Box::new)
}

impl Text for Node {
    fn write(&self, out: &mut Writer) {
        match self {
            Node::Null => out.token("<>"),
            Node::IntItem(n) => out.token(&format!("i:{n}")),
            Node::OidItem(n) => out.token(&format!("o:{n}")),
            Node::XidItem(n) => out.token(&format!("x:{n}")),
            Node::Integer(n) => out.token(&n.to_string()),
            Node::Float(n) => out.token(&format!("f:{n}")),
            Node::Boolean(b) => out.token(&b.to_string()),
            Node::String(s) => out.quoted("", s),
            Node::BitString(s) => out.quoted("b", s),
            Node::List(list) => list.write(out),
            node => node.write_struct(out),
        }
    }

    fn read(input: &mut Reader<'_>) -> Result<Self, ReadError> {
        match input.peek() {
            Some('{') => {
                let start = input.text;
                input.need("{")?;
                let tag = input.token();
                input.text = start;
                return Node::read_struct(input, tag);
            }
            Some('(') => return Vec::read(input).map(Node::List),
            Some('"') => return input.quoted().map(Node::String),
            Some('b') if input.text.starts_with("b\"") => {
                input.need("b")?;
                return input.quoted().map(Node::BitString);
            }
            _ => {}
        }
        let token = input.token();
        let bad = || ReadError::new(format!("{token:?} is not a node"));
        Ok(match (token, token.split_once(':')) {
            ("<>", _) => Node::Null,
            ("true", _) => Node::Boolean(true),
            ("false", _) => Node::Boolean(false),
            (_, Some(("i", n))) => Node::IntItem(n.parse().map_err(|_| bad())?),
            (_, Some(("o", n))) => Node::OidItem(Oid(n.parse().map_err(|_| bad())?)),
            (_, Some(("x", n))) => Node::XidItem(n.parse().map_err(|_| bad())?),
            (_, Some(("f", n))) => Node::Float(n.to_owned()),
            _ => Node::Integer(token.parse().map_err(|_| bad())?),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::generated::structs::{NestLoop, OpExpr, PlannedStmt, SeqScan, SubLink, Var};
    use crate::value::Const;

    fn tree() -> Node {
        let var = Var { varno: 1, varattno: 2, location: 7, ..Var::default() };
        let one = Const {
            consttype: Oid(701),
            constvalue: Some(Datum::Float8(-0.0)),
            ..Const::default()
        };
        let text = Const { constvalue: Some(Datum::text("a \"b\" \\ (ñ)")), ..Const::default() };
        let args = vec![
            var.into(),
            one.into(),
            text.into(),
            Node::Null,
            Node::string("x \" \\ y"),
            Node::Float("1e400".into()),
        ];
        let query = Query {
            target_list: vec![Node::Integer(-3), Node::List(vec![Node::OidItem(Oid(9))])],
            ..Query::default()
        };
        let link = SubLink { subselect: Some(query.into()), ..SubLink::default() };
        OpExpr { opno: Oid(96), args: [args, vec![link.into()]].concat(), ..OpExpr::default() }
            .into()
    }

    #[test]
    fn a_tree_comes_back_from_its_text() {
        let text = to_text(&tree());
        assert!(text.starts_with("{OPEXPR :opno 96 "), "{text}");
        let back: Node = from_text(&text).unwrap();
        assert_eq!(back, tree());
        assert_eq!(to_text(&back), text);
    }

    #[test]
    fn the_children_of_a_plan_keep_their_kind() {
        let mut scan = SeqScan::default();
        scan.scan.plan.plan_rows = 7.0;
        let mut join = NestLoop::default();
        join.join.plan.lefttree = Some(scan.into());
        let stmt = PlannedStmt { plan_tree: Some(join.into()), ..PlannedStmt::default() };
        let back: PlannedStmt = from_text(&to_text(&stmt)).unwrap();
        assert_eq!(back, stmt);
        let mut top = back.plan_tree.unwrap();
        top.plan_mut().unwrap().plan_width = 4;
        let left = top.plan().and_then(|p| p.lefttree.as_ref()).unwrap();
        assert!(matches!(left, Node::SeqScan(_)), "{left:?}");
        assert_eq!(left.plan().unwrap().plan_rows.to_bits(), 7.0f64.to_bits());
        assert!(Node::Null.plan().is_none());
    }

    #[test]
    fn a_wrong_text_is_an_error() {
        let text = to_text(&tree());
        for end in (0..text.len()).filter(|i| text.is_char_boundary(*i)) {
            assert!(from_text::<Node>(&text[..end]).is_err(), "{end}");
        }
        assert!(from_text::<Node>("{NOTHING}").is_err());
        assert!(from_text::<Node>(&"(".repeat(100_000)).is_err());
    }

    #[test]
    fn a_string_of_bits_can_have_any_text_before_its_type_reads_it() {
        for bits in ["b01", "x1F", "b 0) \"\\"] {
            let node = Node::BitString(bits.to_owned());
            assert_eq!(to_text(&from_text::<Node>(&to_text(&node)).unwrap()), to_text(&node));
            assert!(matches!(from_text(&to_text(&node)).unwrap(), Node::BitString(b) if b == bits));
        }
    }

    #[test]
    fn a_tree_as_deep_as_allowed_is_read_in_the_stack_of_a_thread() {
        let level =
            |tree, _| Node::from(crate::BoolExpr { args: vec![tree], ..Default::default() });
        let text = to_text(&(0..MAX_DEPTH / 2).fold(Node::Null, level));
        assert_eq!(to_text(&from_text::<Node>(&text).unwrap()), text);
        assert!(from_text::<Node>(&to_text(&(0..=MAX_DEPTH / 2).fold(Node::Null, level))).is_err());
    }

    #[test]
    fn a_visitor_reaches_every_node_and_can_change_it() {
        struct Count(usize, bool);
        impl Visitor for Count {
            fn node(&mut self, node: &Node) -> Flow {
                self.0 += 1;
                node.visit_children(self)
            }

            fn enter_query(&mut self, _: &Query) -> ControlFlow<(), bool> {
                ControlFlow::Continue(self.1)
            }
        }
        struct Raise;
        impl VisitorMut for Raise {
            fn node(&mut self, node: &mut Node) -> Flow {
                if let Node::Var(var) = node {
                    var.varlevelsup += 1;
                }
                node.visit_children_mut(self)
            }
        }
        let count = |tree: &Node, queries| {
            let mut v = Count(0, queries);
            assert!(tree.visit(&mut v).is_continue());
            v.0
        };
        let mut tree = tree();
        assert_eq!((count(&tree, false), count(&tree, true)), (9, 12));
        assert!(tree.visit_mut(&mut Raise).is_continue());
        assert!(to_text(&tree).contains(":varlevelsup 1"));
    }
}
