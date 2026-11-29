//! Derives of the traversal of the SQL syntax tree.
//!
//! `#[derive(Visit, VisitMut)]` on a struct or an enum of the syntax tree writes its implementation of the two
//! traversal traits of `teseladb-sqlparse`: the node visits each of its fields in the order they are declared.
//! `#[visit(with = "visit_x")]` on a type or on a field makes the traversal call the visitor's `pre_visit_x` before
//! it and `post_visit_x` after it.
//!
//! The macro reads the definition of the type from the compiler's tokens and writes the implementation as text.
//! It needs nothing but the compiler's own macro library, and that only to take the tokens and to give back the
//! code: what reads a definition and writes its implementation works on a token type of its own, [`Tree`], so that
//! its tests run outside the compiler too.

#![forbid(unsafe_code)]

use proc_macro::{Delimiter, Spacing, TokenStream, TokenTree};

/// What encloses a group of tokens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Enclosure {
    Parenthesis,
    Brace,
    /// Square brackets, or the invisible group a macro leaves around what it was given.
    Other,
}

/// A token of a definition.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Tree {
    Ident(String),
    /// A punctuation character, and whether the next one is joined to it (as the `-` of `->`).
    Punct(char, bool),
    /// A literal, as it is written.
    Literal(String),
    Group(Enclosure, Vec<Tree>),
}

/// The compiler's tokens as the macro's own.
fn lower(stream: TokenStream) -> Vec<Tree> {
    stream
        .into_iter()
        .map(|token| match token {
            TokenTree::Ident(ident) => Tree::Ident(ident.to_string()),
            TokenTree::Punct(punct) => {
                Tree::Punct(punct.as_char(), punct.spacing() == Spacing::Joint)
            }
            TokenTree::Literal(literal) => Tree::Literal(literal.to_string()),
            TokenTree::Group(group) => {
                let enclosure = match group.delimiter() {
                    Delimiter::Parenthesis => Enclosure::Parenthesis,
                    Delimiter::Brace => Enclosure::Brace,
                    Delimiter::Bracket | Delimiter::None => Enclosure::Other,
                };
                Tree::Group(enclosure, lower(group.stream()))
            }
        })
        .collect()
}

/// Which of the two traversals an implementation is for.
#[derive(Clone, Copy)]
struct Traversal {
    /// The trait the node implements.
    node: &'static str,
    /// The trait of the visitor it takes.
    visitor: &'static str,
    /// `mut ` when the traversal may change the node.
    modifier: &'static str,
}

const SHARED: Traversal = Traversal { node: "Visit", visitor: "Visitor", modifier: "" };
const MUTABLE: Traversal = Traversal { node: "VisitMut", visitor: "VisitorMut", modifier: "mut " };
/// The module of the traits, as the crates that use the derive see it.
const TRAITS: &str = "teseladb_sqlparse::ast";

/// Derives the read-only traversal of a node of the syntax tree.
#[proc_macro_derive(Visit, attributes(visit))]
pub fn derive_visit(input: TokenStream) -> TokenStream {
    written(lower(input), SHARED).parse().unwrap_or_default()
}

/// Derives the traversal of a node of the syntax tree that may change it.
#[proc_macro_derive(VisitMut, attributes(visit))]
pub fn derive_visit_mut(input: TokenStream) -> TokenStream {
    written(lower(input), MUTABLE).parse().unwrap_or_default()
}

/// The code the derive gives back for a definition: its implementation, or the error that says what is wrong.
fn written(definition: Vec<Tree>, traversal: Traversal) -> String {
    match Item::read(definition) {
        Ok(item) => item.implementation(traversal),
        Err(message) => format!("compile_error!({message:?});"),
    }
}

/// A field of a struct or of a variant.
#[derive(Debug, PartialEq, Eq)]
struct Field {
    /// Its name; a field of a tuple has none.
    name: Option<String>,
    /// The hook of its `visit(with = ...)` attribute.
    hook: Option<String>,
    /// Whether its type is an `Option` of one type.
    optional: bool,
}

/// The fields of a struct or of a variant.
#[derive(Debug, PartialEq, Eq)]
enum Fields {
    Named(Vec<Field>),
    Unnamed(Vec<Field>),
    Unit,
}

/// What a type holds.
#[derive(Debug, PartialEq, Eq)]
enum Body {
    Struct(Fields),
    Enum(Vec<(String, Fields)>),
}

/// The definition of a type, as far as the traversal needs it.
#[derive(Debug, PartialEq, Eq)]
struct Item {
    name: String,
    /// The hook of the type's own `visit(with = ...)` attribute.
    hook: Option<String>,
    /// Its lifetimes, each with its quote.
    lifetimes: Vec<String>,
    /// Its type parameters.
    types: Vec<String>,
    body: Body,
}

/// The tokens of a definition, read one after another.
struct Tokens {
    rest: std::iter::Peekable<std::vec::IntoIter<Tree>>,
}

impl Tokens {
    fn new(trees: Vec<Tree>) -> Tokens {
        Tokens { rest: trees.into_iter().peekable() }
    }

    fn is_punct(&mut self, wanted: char) -> bool {
        matches!(self.rest.peek(), Some(Tree::Punct(punct, _)) if *punct == wanted)
    }

    fn is_ident(&mut self, wanted: &str) -> bool {
        matches!(self.rest.peek(), Some(Tree::Ident(ident)) if ident == wanted)
    }

    fn ident(&mut self, what: &str) -> Result<String, String> {
        match self.rest.next() {
            Some(Tree::Ident(ident)) => Ok(ident),
            _ => Err(format!("the derive of the traversal expected {what}")),
        }
    }

    /// Reads the attributes at this point and gives the hook of the last `visit(with = "...")` among them.
    fn attributes(&mut self) -> Result<Option<String>, String> {
        let mut hook = None;
        while self.is_punct('#') {
            self.rest.next();
            let Some(Tree::Group(_, attribute)) = self.rest.next() else {
                return Err(
                    "the derive of the traversal found a `#` without its attribute".to_string()
                );
            };
            let mut inside = attribute.into_iter();
            if !matches!(inside.next(), Some(Tree::Ident(name)) if name == "visit") {
                continue;
            }
            hook = Some(hook_of(inside.next())?);
        }
        Ok(hook)
    }

    /// Skips `pub`, with what it has in parentheses.
    fn visibility(&mut self) {
        if self.is_ident("pub") {
            self.rest.next();
            if matches!(self.rest.peek(), Some(Tree::Group(Enclosure::Parenthesis, _))) {
                self.rest.next();
            }
        }
    }

    /// Reads `<'a, T>` when the type has it: its lifetimes and its type parameters, which carry no bounds.
    fn generics(&mut self) -> Result<(Vec<String>, Vec<String>), String> {
        let (mut lifetimes, mut types) = (Vec::new(), Vec::new());
        if !self.is_punct('<') {
            return Ok((lifetimes, types));
        }
        self.rest.next();
        while !self.is_punct('>') {
            if self.is_punct('\'') {
                self.rest.next();
                lifetimes.push(format!("'{}", self.ident("the name of a lifetime")?));
            } else {
                let name = self.ident("a type parameter")?;
                if name == "const" {
                    return Err(
                        "the derive of the traversal does not take constant parameters".to_string()
                    );
                }
                types.push(name);
            }
            if self.is_punct(',') {
                self.rest.next();
            } else if !self.is_punct('>') {
                return Err(
                    "the derive of the traversal takes parameters without bounds or defaults"
                        .to_string(),
                );
            }
        }
        self.rest.next();
        Ok((lifetimes, types))
    }
}

/// The hook named by the arguments of a `visit` attribute, which are `(with = "name")`.
fn hook_of(arguments: Option<Tree>) -> Result<String, String> {
    let Some(Tree::Group(_, arguments)) = arguments else {
        return Err("`visit` takes `with = \"...\"` in parentheses".to_string());
    };
    let [Tree::Ident(key), Tree::Punct('=', _), Tree::Literal(text)] = arguments.as_slice() else {
        return Err("`visit` takes `with = \"...\"` and nothing else".to_string());
    };
    let name = text.strip_prefix('"').and_then(|rest| rest.strip_suffix('"')).unwrap_or_default();
    let is_a_name = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if key != "with" || !is_a_name {
        return Err(
            "`visit` takes `with = \"...\"`, the name of a method of the visitor in quotes"
                .to_string(),
        );
    }
    Ok(name.to_string())
}

/// Splits the tokens between braces or parentheses at the commas outside angle brackets.
fn split_at_commas(trees: Vec<Tree>) -> Vec<Vec<Tree>> {
    let (mut parts, mut part, mut depth, mut after_dash) = (Vec::new(), Vec::new(), 0usize, false);
    for token in trees {
        let mut dash = false;
        if let Tree::Punct(punct, joint) = &token {
            match punct {
                '<' => depth += 1,
                // The `>` of `->` closes nothing.
                '>' if !after_dash => depth = depth.saturating_sub(1),
                ',' if depth == 0 => {
                    parts.push(std::mem::take(&mut part));
                    after_dash = false;
                    continue;
                }
                '-' => dash = *joint,
                _ => {}
            }
        }
        after_dash = dash;
        part.push(token);
    }
    if !part.is_empty() {
        parts.push(part);
    }
    parts
}

/// Whether the tokens of a type are `Option<T>`, however the path to `Option` is written.
fn is_option(tokens: &[Tree]) -> bool {
    let Some(open) = tokens.iter().position(|token| matches!(token, Tree::Punct('<', _))) else {
        return false;
    };
    let named_option =
        open > 0 && matches!(&tokens[open - 1], Tree::Ident(name) if name == "Option");
    let arguments = tokens[open + 1..tokens.len().saturating_sub(1)].to_vec();
    named_option && split_at_commas(arguments).len() == 1
}

fn field(tokens: Vec<Tree>, named: bool) -> Result<Field, String> {
    let mut tokens = Tokens::new(tokens);
    let hook = tokens.attributes()?;
    tokens.visibility();
    let name = if named {
        let name = tokens.ident("the name of a field")?;
        if !tokens.is_punct(':') {
            return Err(format!("the field `{name}` has no type"));
        }
        tokens.rest.next();
        Some(name)
    } else {
        None
    };
    let kind: Vec<Tree> = tokens.rest.collect();
    Ok(Field { name, hook, optional: is_option(&kind) })
}

fn fields(trees: Vec<Tree>, named: bool) -> Result<Vec<Field>, String> {
    split_at_commas(trees).into_iter().map(|tokens| field(tokens, named)).collect()
}

fn variant(tokens: Vec<Tree>) -> Result<(String, Fields), String> {
    let mut tokens = Tokens::new(tokens);
    tokens.attributes()?;
    let name = tokens.ident("the name of a variant")?;
    let held = match tokens.rest.next() {
        Some(Tree::Group(Enclosure::Brace, inside)) => Fields::Named(fields(inside, true)?),
        Some(Tree::Group(Enclosure::Parenthesis, inside)) => {
            Fields::Unnamed(fields(inside, false)?)
        }
        // A variant alone, or with its number after `=`.
        _ => Fields::Unit,
    };
    Ok((name, held))
}

impl Item {
    fn read(definition: Vec<Tree>) -> Result<Item, String> {
        let mut tokens = Tokens::new(definition);
        let hook = tokens.attributes()?;
        tokens.visibility();
        let kind = tokens.ident("`struct` or `enum`")?;
        let name = tokens.ident("the name of the type")?;
        let (lifetimes, types) = tokens.generics()?;
        if tokens.is_ident("where") {
            return Err("the derive of the traversal does not take a `where` clause".to_string());
        }
        let body = match (kind.as_str(), tokens.rest.next()) {
            ("struct", Some(Tree::Group(Enclosure::Brace, inside))) => {
                Body::Struct(Fields::Named(fields(inside, true)?))
            }
            ("struct", Some(Tree::Group(Enclosure::Parenthesis, inside))) => {
                Body::Struct(Fields::Unnamed(fields(inside, false)?))
            }
            ("struct", Some(Tree::Punct(';', _))) => Body::Struct(Fields::Unit),
            ("enum", Some(Tree::Group(Enclosure::Brace, inside))) => Body::Enum(
                split_at_commas(inside).into_iter().map(variant).collect::<Result<_, _>>()?,
            ),
            _ => return Err("the traversal is derived for a struct or an enum".to_string()),
        };
        Ok(Item { name, hook, lifetimes, types, body })
    }

    fn implementation(&self, traversal: Traversal) -> String {
        let Traversal { node, visitor, modifier } = traversal;
        let bounded: Vec<String> =
            self.types.iter().map(|t| format!("{t}: {TRAITS}::{node}")).collect();
        let declared = [self.lifetimes.clone(), bounded].concat().join(", ");
        let used = [self.lifetimes.clone(), self.types.clone()].concat().join(", ");
        let (declared, used) = if used.is_empty() {
            (String::new(), String::new())
        } else {
            (format!("<{declared}>"), format!("<{used}>"))
        };
        let children = match &self.body {
            Body::Struct(held) => of_struct(held, traversal),
            Body::Enum(variants) => {
                let arms: Vec<String> =
                    variants.iter().map(|(name, held)| of_variant(name, held, traversal)).collect();
                format!("match self {{ {} }}", arms.join(" "))
            }
        };
        let (before, after) = hooks(self.hook.as_deref(), "self");
        format!(
            "#[automatically_derived] impl{declared} {TRAITS}::{node} for {name}{used} {{ \
               fn visit<V: {TRAITS}::{visitor}>(&{modifier}self, visitor: &mut V) -> ::core::ops::ControlFlow<V::Break> {{ \
                 {before} {children} {after} ::core::ops::ControlFlow::Continue(()) \
               }} \
             }}",
            name = self.name
        )
    }
}

/// The calls to the hook before and after a visit, or nothing when there is no hook.
fn hooks(hook: Option<&str>, shown: &str) -> (String, String) {
    match hook {
        Some(name) => {
            (format!("visitor.pre_{name}({shown})?;"), format!("visitor.post_{name}({shown})?;"))
        }
        None => (String::new(), String::new()),
    }
}

/// The visit of one value, between the calls to its hook.
fn visit(shown: &str, hook: Option<&str>, traversal: Traversal) -> String {
    let (before, after) = hooks(hook, shown);
    format!("{before} {TRAITS}::{}::visit({shown}, visitor)?; {after}", traversal.node)
}

fn of_struct(held: &Fields, traversal: Traversal) -> String {
    let modifier = traversal.modifier;
    let each = |place: String, field: &Field| {
        if field.optional && field.hook.is_some() {
            // The hook is shown the value, not the option that holds it.
            format!(
                "if let Some(value) = &{modifier}self.{place} {{ {} }}",
                visit("value", field.hook.as_deref(), traversal)
            )
        } else {
            visit(&format!("&{modifier}self.{place}"), field.hook.as_deref(), traversal)
        }
    };
    match held {
        Fields::Named(fields) => {
            fields.iter().map(|f| each(f.name.clone().unwrap_or_default(), f)).collect()
        }
        Fields::Unnamed(fields) => {
            fields.iter().enumerate().map(|(i, f)| each(i.to_string(), f)).collect()
        }
        Fields::Unit => String::new(),
    }
}

fn of_variant(name: &str, held: &Fields, traversal: Traversal) -> String {
    let visits = |names: &[String], fields: &[Field]| -> String {
        names.iter().zip(fields).map(|(n, f)| visit(n, f.hook.as_deref(), traversal)).collect()
    };
    match held {
        Fields::Named(fields) => {
            let names: Vec<String> =
                fields.iter().map(|f| f.name.clone().unwrap_or_default()).collect();
            format!("Self::{name} {{ {} }} => {{ {} }}", names.join(", "), visits(&names, fields))
        }
        Fields::Unnamed(fields) => {
            let names: Vec<String> = (0..fields.len()).map(|i| format!("_{i}")).collect();
            format!("Self::{name}({}) => {{ {} }}", names.join(", "), visits(&names, fields))
        }
        Fields::Unit => format!("Self::{name} => {{}}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tokens of a text, as the compiler would give them: enough of a lexer for the definitions of the tests.
    fn trees(text: &str) -> Vec<Tree> {
        fn read(
            chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
            closing: Option<char>,
        ) -> Vec<Tree> {
            let mut out = Vec::new();
            while let Some(c) = chars.next() {
                if Some(c) == closing {
                    break;
                }
                let tree = match c {
                    _ if c.is_whitespace() => continue,
                    '(' => Tree::Group(Enclosure::Parenthesis, read(chars, Some(')'))),
                    '{' => Tree::Group(Enclosure::Brace, read(chars, Some('}'))),
                    '[' => Tree::Group(Enclosure::Other, read(chars, Some(']'))),
                    '"' => {
                        let inside: String = chars.by_ref().take_while(|c| *c != '"').collect();
                        Tree::Literal(format!("\"{inside}\""))
                    }
                    _ if c.is_alphanumeric() || c == '_' => {
                        let mut word = String::from(c);
                        while let Some(next) = chars.next_if(|n| n.is_alphanumeric() || *n == '_') {
                            word.push(next);
                        }
                        if c.is_ascii_digit() { Tree::Literal(word) } else { Tree::Ident(word) }
                    }
                    _ => Tree::Punct(
                        c,
                        chars.peek().is_some_and(|n| "->=:'".contains(*n) && !n.is_whitespace()),
                    ),
                };
                out.push(tree);
            }
            out
        }
        read(&mut text.chars().peekable(), None)
    }

    fn read(text: &str) -> Result<Item, String> {
        Item::read(trees(text))
    }

    /// The code written for a definition, with one space where it has several.
    fn code(text: &str, traversal: Traversal) -> String {
        written(trees(text), traversal).split_whitespace().collect::<Vec<_>>().join(" ")
    }

    fn named(name: &str, hook: Option<&str>, optional: bool) -> Field {
        Field { name: Some(name.to_string()), hook: hook.map(str::to_string), optional }
    }

    fn unnamed(hook: Option<&str>, optional: bool) -> Field {
        Field { name: None, hook: hook.map(str::to_string), optional }
    }

    #[test]
    fn a_struct_is_read_with_its_fields_their_hooks_and_which_are_options() {
        let item = read(
            "#[derive(Debug)] #[doc = \"a table\"] pub(crate) struct Table { \
               #[visit(with = \"visit_relation\")] pub name: ObjectName, \
               #[visit(with = \"visit_relation\")] like: Option<ObjectName>, \
               pub map: HashMap<String, Vec<u8>>, each: Option<Box<dyn Fn(u8) -> Option<u8>>>, \
               pub(super) path: core::option::Option<Vec<T>>, pair: Option<A, B> }",
        );
        let expected = Item {
            name: "Table".to_string(),
            hook: None,
            lifetimes: vec![],
            types: vec![],
            body: Body::Struct(Fields::Named(vec![
                named("name", Some("visit_relation"), false),
                named("like", Some("visit_relation"), true),
                named("map", None, false),
                named("each", None, true),
                named("path", None, true),
                named("pair", None, false),
            ])),
        };
        assert_eq!(item, Ok(expected));
    }

    #[test]
    fn a_tuple_struct_a_unit_struct_and_an_enum_are_read() {
        let tuple =
            read("struct Pair<'a, T>(#[visit(with = \"visit_expr\")] pub &'a T, Option<T>);");
        assert_eq!(
            tuple,
            Ok(Item {
                name: "Pair".to_string(),
                hook: None,
                lifetimes: vec!["'a".to_string()],
                types: vec!["T".to_string()],
                body: Body::Struct(Fields::Unnamed(vec![
                    unnamed(Some("visit_expr"), false),
                    unnamed(None, true)
                ])),
            })
        );
        assert_eq!(
            read("pub struct Nothing;").map(|item| item.body),
            Ok(Body::Struct(Fields::Unit))
        );
        let choice = read(
            "#[visit(with = \"visit_query\")] pub enum Choice { Nothing, Number = 3, \
               #[doc = \"one\"] One(Expr), Fields { #[visit(with = \"visit_expr\")] left: Expr, right: Option<Expr> }, }",
        );
        assert_eq!(
            choice,
            Ok(Item {
                name: "Choice".to_string(),
                hook: Some("visit_query".to_string()),
                lifetimes: vec![],
                types: vec![],
                body: Body::Enum(vec![
                    ("Nothing".to_string(), Fields::Unit),
                    ("Number".to_string(), Fields::Unit),
                    ("One".to_string(), Fields::Unnamed(vec![unnamed(None, false)])),
                    (
                        "Fields".to_string(),
                        Fields::Named(vec![
                            named("left", Some("visit_expr"), false),
                            named("right", None, true)
                        ])
                    ),
                ]),
            })
        );
    }

    #[test]
    fn a_struct_visits_its_fields_between_the_hooks_of_those_that_have_one() {
        let definition = "#[visit(with = \"visit_statement\")] struct S { \
            #[visit(with = \"visit_relation\")] name: ObjectName, plain: u8, \
            #[visit(with = \"visit_relation\")] like: Option<ObjectName> }";
        assert_eq!(
            code(definition, SHARED),
            "#[automatically_derived] impl teseladb_sqlparse::ast::Visit for S { \
             fn visit<V: teseladb_sqlparse::ast::Visitor>(&self, visitor: &mut V) -> ::core::ops::ControlFlow<V::Break> { \
             visitor.pre_visit_statement(self)?; \
             visitor.pre_visit_relation(&self.name)?; teseladb_sqlparse::ast::Visit::visit(&self.name, visitor)?; \
             visitor.post_visit_relation(&self.name)?; \
             teseladb_sqlparse::ast::Visit::visit(&self.plain, visitor)?; \
             if let Some(value) = &self.like { visitor.pre_visit_relation(value)?; \
             teseladb_sqlparse::ast::Visit::visit(value, visitor)?; visitor.post_visit_relation(value)?; } \
             visitor.post_visit_statement(self)?; ::core::ops::ControlFlow::Continue(()) } }"
        );
        let mutable = code(definition, MUTABLE);
        assert!(mutable.starts_with("#[automatically_derived] impl teseladb_sqlparse::ast::VisitMut for S { fn visit<V: teseladb_sqlparse::ast::VisitorMut>(&mut self,"));
        assert!(
            mutable.contains("teseladb_sqlparse::ast::VisitMut::visit(&mut self.plain, visitor)?;")
        );
        assert!(mutable.contains("if let Some(value) = &mut self.like {"));
    }

    #[test]
    fn an_enum_matches_each_variant_and_a_generic_type_bounds_its_parameters() {
        assert_eq!(
            code(
                "enum E<'a, T> { A, B(T, #[visit(with = \"visit_expr\")] &'a Expr), C { x: T } }",
                SHARED
            ),
            "#[automatically_derived] impl<'a, T: teseladb_sqlparse::ast::Visit> teseladb_sqlparse::ast::Visit for E<'a, T> { \
             fn visit<V: teseladb_sqlparse::ast::Visitor>(&self, visitor: &mut V) -> ::core::ops::ControlFlow<V::Break> { \
             match self { Self::A => {} \
             Self::B(_0, _1) => { teseladb_sqlparse::ast::Visit::visit(_0, visitor)?; \
             visitor.pre_visit_expr(_1)?; teseladb_sqlparse::ast::Visit::visit(_1, visitor)?; visitor.post_visit_expr(_1)?; } \
             Self::C { x } => { teseladb_sqlparse::ast::Visit::visit(x, visitor)?; } } \
             ::core::ops::ControlFlow::Continue(()) } }"
        );
        assert_eq!(
            code("struct T2(u8, u16);", MUTABLE),
            "#[automatically_derived] impl teseladb_sqlparse::ast::VisitMut for T2 { \
             fn visit<V: teseladb_sqlparse::ast::VisitorMut>(&mut self, visitor: &mut V) -> ::core::ops::ControlFlow<V::Break> { \
             teseladb_sqlparse::ast::VisitMut::visit(&mut self.0, visitor)?; \
             teseladb_sqlparse::ast::VisitMut::visit(&mut self.1, visitor)?; ::core::ops::ControlFlow::Continue(()) } }"
        );
        assert!(code("struct U;", SHARED).contains("visitor: &mut V) -> ::core::ops::ControlFlow<V::Break> { ::core::ops::ControlFlow::Continue(()) }"));
    }

    #[test]
    fn what_the_derive_does_not_take_is_an_error_that_says_so() {
        for (definition, said) in [
            ("union U { a: u8 }", "a struct or an enum"),
            ("struct S<const N: usize>;", "constant parameters"),
            ("struct S<T: Clone>(T);", "without bounds or defaults"),
            ("struct S<T> where T: Clone { t: T }", "`where` clause"),
            ("struct S<'>(u8);", "the name of a lifetime"),
            ("struct S<3>(u8);", "a type parameter"),
            ("struct { a: u8 }", "the name of the type"),
            ("3 struct S;", "`struct` or `enum`"),
            ("# struct S;", "a `#` without its attribute"),
            ("#[visit] struct S;", "in parentheses"),
            ("#[visit(with)] struct S;", "and nothing else"),
            ("#[visit(by = \"visit_expr\")] struct S;", "the name of a method"),
            ("#[visit(with = \"\")] struct S;", "the name of a method"),
            ("#[visit(with = \"a b\")] struct S;", "the name of a method"),
            ("#[visit(with = 3)] struct S;", "the name of a method"),
            ("struct S { a }", "the field `a` has no type"),
            ("struct S { 3: u8 }", "the name of a field"),
            ("struct S { #[visit(with)] a: u8 }", "and nothing else"),
            ("struct S(#[visit] u8);", "in parentheses"),
            ("enum E { 3 }", "the name of a variant"),
            ("enum E { A { 3: u8 } }", "the name of a field"),
            ("enum E { A(#[visit] u8) }", "in parentheses"),
            ("enum E { #[visit] A }", "in parentheses"),
        ] {
            let error = read(definition).expect_err(definition);
            assert!(error.contains(said), "{definition}: {error}");
            let reported = code(definition, SHARED);
            assert!(
                reported.starts_with("compile_error!(\"") && reported.ends_with("\");"),
                "{reported}"
            );
        }
    }
}
