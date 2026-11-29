//! Derives of the traversal of the SQL syntax tree.
//!
//! `#[derive(Visit, VisitMut)]` on a struct or an enum of the syntax tree writes its implementation of the two
//! traversal traits of `teseladb-sqlparse`: the node visits each of its fields in the order they are declared.
//! `#[visit(with = "visit_x")]` on a type or on a field makes the traversal call the visitor's `pre_visit_x` before
//! it and `post_visit_x` after it.
//!
//! The macro reads the definition of the type from the compiler's tokens and writes the implementation as text.
//! It needs nothing but the compiler's own macro library.

#![forbid(unsafe_code)]

use proc_macro::{Delimiter, Spacing, TokenStream, TokenTree};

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
    expand(input, SHARED)
}

/// Derives the traversal of a node of the syntax tree that may change it.
#[proc_macro_derive(VisitMut, attributes(visit))]
pub fn derive_visit_mut(input: TokenStream) -> TokenStream {
    expand(input, MUTABLE)
}

fn expand(input: TokenStream, traversal: Traversal) -> TokenStream {
    let written = match Item::read(input) {
        Ok(item) => item.implementation(traversal),
        Err(message) => format!("compile_error!({message:?});"),
    };
    written.parse().unwrap_or_else(|_| {
        "compile_error!(\"the derive of the traversal wrote code that does not parse\");"
            .parse()
            .unwrap_or_default()
    })
}

/// A field of a struct or of a variant.
struct Field {
    /// Its name; a field of a tuple has none.
    name: Option<String>,
    /// The hook of its `visit(with = ...)` attribute.
    hook: Option<String>,
    /// Whether its type is an `Option` of one type.
    optional: bool,
}

/// The fields of a struct or of a variant.
enum Fields {
    Named(Vec<Field>),
    Unnamed(Vec<Field>),
    Unit,
}

/// What a type holds.
enum Body {
    Struct(Fields),
    Enum(Vec<(String, Fields)>),
}

/// The definition of a type, as far as the traversal needs it.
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
    rest: std::iter::Peekable<proc_macro::token_stream::IntoIter>,
}

impl Tokens {
    fn new(stream: TokenStream) -> Tokens {
        Tokens { rest: stream.into_iter().peekable() }
    }

    fn is_punct(&mut self, wanted: char) -> bool {
        matches!(self.rest.peek(), Some(TokenTree::Punct(p)) if p.as_char() == wanted)
    }

    fn is_ident(&mut self, wanted: &str) -> bool {
        matches!(self.rest.peek(), Some(TokenTree::Ident(i)) if i.to_string() == wanted)
    }

    fn ident(&mut self, what: &str) -> Result<String, String> {
        match self.rest.next() {
            Some(TokenTree::Ident(ident)) => Ok(ident.to_string()),
            other => {
                Err(format!("the derive of the traversal expected {what} and found {other:?}"))
            }
        }
    }

    /// Reads the attributes at this point and gives the hook of the last `visit(with = "...")` among them.
    fn attributes(&mut self) -> Result<Option<String>, String> {
        let mut hook = None;
        while self.is_punct('#') {
            self.rest.next();
            let Some(TokenTree::Group(attribute)) = self.rest.next() else {
                return Err(
                    "the derive of the traversal found a `#` without its attribute".to_string()
                );
            };
            let mut inside = attribute.stream().into_iter();
            if !matches!(inside.next(), Some(TokenTree::Ident(i)) if i.to_string() == "visit") {
                continue;
            }
            let Some(TokenTree::Group(arguments)) = inside.next() else {
                return Err("`visit` takes `with = \"...\"` in parentheses".to_string());
            };
            let parts: Vec<TokenTree> = arguments.stream().into_iter().collect();
            match parts.as_slice() {
                [TokenTree::Ident(key), TokenTree::Punct(equals), TokenTree::Literal(value)]
                    if key.to_string() == "with" && equals.as_char() == '=' =>
                {
                    let text = value.to_string();
                    let name = text.strip_prefix('"').and_then(|t| t.strip_suffix('"'));
                    let name = name.filter(|n| {
                        !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                    });
                    hook = Some(
                        name.ok_or(
                            "the hook of `visit(with = ...)` is the name of a method, in quotes",
                        )?
                        .to_string(),
                    );
                }
                _ => return Err("`visit` takes `with = \"...\"` and nothing else".to_string()),
            }
        }
        Ok(hook)
    }

    /// Skips `pub`, with what it has in parentheses.
    fn visibility(&mut self) {
        if self.is_ident("pub") {
            self.rest.next();
            if matches!(self.rest.peek(), Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Parenthesis)
            {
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
        loop {
            if self.is_punct('>') {
                self.rest.next();
                return Ok((lifetimes, types));
            }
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
    }
}

/// Splits the tokens between braces or parentheses at the commas outside angle brackets.
fn split_at_commas(stream: TokenStream) -> Vec<Vec<TokenTree>> {
    let (mut parts, mut part, mut depth, mut after_dash) = (Vec::new(), Vec::new(), 0usize, false);
    for token in stream {
        let mut dash = false;
        if let TokenTree::Punct(punct) = &token {
            match punct.as_char() {
                '<' => depth += 1,
                // The `>` of `->` closes nothing.
                '>' if !after_dash => depth = depth.saturating_sub(1),
                ',' if depth == 0 => {
                    parts.push(std::mem::take(&mut part));
                    after_dash = false;
                    continue;
                }
                '-' => dash = punct.spacing() == Spacing::Joint,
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
fn is_option(tokens: &[TokenTree]) -> bool {
    let Some(open) =
        tokens.iter().position(|t| matches!(t, TokenTree::Punct(p) if p.as_char() == '<'))
    else {
        return false;
    };
    let named_option =
        open > 0 && matches!(&tokens[open - 1], TokenTree::Ident(i) if i.to_string() == "Option");
    let arguments: TokenStream =
        tokens[open + 1..tokens.len().saturating_sub(1)].iter().cloned().collect();
    named_option && split_at_commas(arguments).len() == 1
}

fn field(tokens: Vec<TokenTree>, named: bool) -> Result<Field, String> {
    let mut tokens = Tokens::new(tokens.into_iter().collect());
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
    let kind: Vec<TokenTree> = tokens.rest.collect();
    Ok(Field { name, hook, optional: is_option(&kind) })
}

fn fields(stream: TokenStream, named: bool) -> Result<Vec<Field>, String> {
    split_at_commas(stream).into_iter().map(|tokens| field(tokens, named)).collect()
}

fn variant(tokens: Vec<TokenTree>) -> Result<(String, Fields), String> {
    let mut tokens = Tokens::new(tokens.into_iter().collect());
    tokens.attributes()?;
    let name = tokens.ident("the name of a variant")?;
    let held = match tokens.rest.next() {
        Some(TokenTree::Group(group)) if group.delimiter() == Delimiter::Brace => {
            Fields::Named(fields(group.stream(), true)?)
        }
        Some(TokenTree::Group(group)) if group.delimiter() == Delimiter::Parenthesis => {
            Fields::Unnamed(fields(group.stream(), false)?)
        }
        // A variant alone, or with its number after `=`.
        _ => Fields::Unit,
    };
    Ok((name, held))
}

impl Item {
    fn read(input: TokenStream) -> Result<Item, String> {
        let mut tokens = Tokens::new(input);
        let hook = tokens.attributes()?;
        tokens.visibility();
        let kind = tokens.ident("`struct` or `enum`")?;
        let name = tokens.ident("the name of the type")?;
        let (lifetimes, types) = tokens.generics()?;
        if tokens.is_ident("where") {
            return Err("the derive of the traversal does not take a `where` clause".to_string());
        }
        let body = match (kind.as_str(), tokens.rest.next()) {
            ("struct", Some(TokenTree::Group(group))) if group.delimiter() == Delimiter::Brace => {
                Body::Struct(Fields::Named(fields(group.stream(), true)?))
            }
            ("struct", Some(TokenTree::Group(group)))
                if group.delimiter() == Delimiter::Parenthesis =>
            {
                Body::Struct(Fields::Unnamed(fields(group.stream(), false)?))
            }
            ("struct", Some(TokenTree::Punct(end))) if end.as_char() == ';' => {
                Body::Struct(Fields::Unit)
            }
            ("enum", Some(TokenTree::Group(group))) if group.delimiter() == Delimiter::Brace => {
                Body::Enum(
                    split_at_commas(group.stream())
                        .into_iter()
                        .map(variant)
                        .collect::<Result<_, _>>()?,
                )
            }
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
            "impl{declared} {TRAITS}::{node} for {name}{used} {{ \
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
