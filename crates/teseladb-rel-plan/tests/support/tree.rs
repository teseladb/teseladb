//! The text of a tree taken apart, without what has its default, so that two plans are compared field by field.

use std::fmt::Write;

/// The fields that say nothing of a plan, or that nobody has the same.
const IGNORED: [&str; 11] = [
    "location",
    "list_start",
    "list_end",
    "parallel_safe",
    "queryId",
    "planId",
    "planOrigin",
    "stmt_location",
    "stmt_len",
    "jitFlags",
    // The hash of the identifier of a function: ours is the identifier.
    "hashValue",
];
/// How near two costs have to be.
const NEAR: f64 = 1e-9;

/// A part of a tree.
#[derive(Clone, Debug, PartialEq)]
pub enum Tree {
    Struct(String, Vec<(String, Tree)>),
    List(Vec<Tree>),
    Atom(String),
}

struct Reader<'a> {
    text: &'a str,
}

impl<'a> Reader<'a> {
    fn token(&mut self) -> &'a str {
        self.text = self.text.trim_start();
        let mut escaped = false;
        let mut quoted = false;
        let mut end = self.text.len();
        for (i, c) in self.text.char_indices() {
            if quoted {
                if c == '"' && !escaped {
                    end = i + 1;
                    break;
                }
                escaped = c == '\\' && !escaped;
                continue;
            }
            match c {
                '"' if i == 0 || self.text[..i].ends_with(':') => quoted = true,
                '(' | ')' | '{' | '}' if i == 0 => {
                    end = 1;
                    break;
                }
                '(' | ')' | '{' | '}' | ' ' => {
                    end = i;
                    break;
                }
                _ => {}
            }
        }
        let (token, rest) = self.text.split_at(end);
        self.text = rest;
        token
    }

    fn ends(&mut self, mark: char) -> bool {
        self.text = self.text.trim_start();
        let rest = self.text.strip_prefix(mark);
        self.text = rest.unwrap_or(self.text);
        rest.is_some()
    }

    fn tree(&mut self) -> Tree {
        match self.token() {
            "{" => {
                let name = self.token().to_owned();
                let mut fields = Vec::new();
                while !self.ends('}') {
                    let field = self.token().trim_start_matches(':').to_owned();
                    let value = self.tree();
                    if !value.is_default() && !IGNORED.contains(&&*field) {
                        fields.push((field, value));
                    }
                }
                Tree::Struct(name, fields)
            }
            "(" => {
                let mut items = Vec::new();
                while !self.ends(')') {
                    items.push(self.tree());
                }
                Tree::List(items)
            }
            atom => Tree::Atom(atom.to_owned()),
        }
    }
}

impl Tree {
    pub fn read(text: &str) -> Tree {
        Reader { text }.tree()
    }

    fn is_default(&self) -> bool {
        match self {
            Tree::Atom(atom) => matches!(&**atom, "0" | "false" | "<>"),
            Tree::List(items) => items.is_empty() || items[..] == [Tree::Atom("b".into())],
            Tree::Struct(_, fields) => fields.is_empty() && self.is_embedded(),
        }
    }

    /// The structs that are inside others and not by a pointer.
    fn is_embedded(&self) -> bool {
        let embedded = ["PLAN", "SCAN", "JOIN", "SORT", "JSONTABLEPLAN", "PARTITIONPRUNESTEP"];
        matches!(self, Tree::Struct(name, _) if embedded.contains(&&**name))
    }

    fn field(&self, name: &str) -> Option<&Tree> {
        match self {
            Tree::Struct(_, fields) => fields.iter().find(|(f, _)| f == name).map(|(_, v)| v),
            _ => None,
        }
    }

    fn text(&self) -> String {
        match self {
            Tree::Atom(atom) => atom.clone(),
            Tree::List(items) => {
                format!("({})", items.iter().map(Tree::text).collect::<Vec<_>>().join(" "))
            }
            Tree::Struct(name, fields) => {
                let fields = fields.iter().map(|(f, v)| format!(" :{f} {}", v.text()));
                format!("{{{name}{}}}", fields.collect::<String>())
            }
        }
    }
}

fn short(tree: Option<&Tree>) -> String {
    tree.map_or("nothing".into(), |t| t.text().chars().take(400).collect())
}

fn same_atom(a: &str, b: &str) -> bool {
    match (a.parse::<f64>(), b.parse::<f64>()) {
        (Ok(a), Ok(b)) => (a - b).abs() <= NEAR * a.abs().max(b.abs()),
        _ => a == b,
    }
}

/// The names of the columns are only of the node at the top: those below have them or not by how the reference shares its lists.
fn is_name(field: &str, at: &str) -> bool {
    matches!(field, "resname" | "resorigtbl" | "resorigcol" | "resjunk")
        && ["lefttree", "righttree", "plans[", "subplan"].iter().any(|below| at.contains(below))
}

/// Where a plan is not the one that was wanted.
pub fn differences(wanted: &Tree, made: &Tree) -> Vec<String> {
    let mut found = Vec::new();
    compare(wanted, made, "", &mut found);
    found
}

fn compare(wanted: &Tree, made: &Tree, at: &str, found: &mut Vec<String>) {
    match (wanted, made) {
        (Tree::Atom(a), Tree::Atom(b)) if same_atom(a, b) => {}
        (a, b) if a.is_default() && b.is_default() => {}
        (Tree::List(a), Tree::List(b)) if a.len() == b.len() => {
            for (i, (a, b)) in a.iter().zip(b).enumerate() {
                compare(a, b, &format!("{at}[{i}]"), found);
            }
        }
        (Tree::Struct(a, fields), Tree::Struct(b, others)) if a == b => {
            for (name, value) in fields.iter().filter(|(f, _)| !is_name(f, at)) {
                match made.field(name) {
                    Some(other) => compare(value, other, &format!("{at}.{name}"), found),
                    None => found.push(format!("{at}.{name}: {} is missing", short(Some(value)))),
                }
            }
            let is_empty = |v: &Tree| v.is_embedded() && v.is_default();
            let more = |f: &str| wanted.field(f).is_none() && !is_name(f, at);
            for (name, value) in others.iter().filter(|(f, v)| more(f) && !is_empty(v)) {
                found.push(format!("{at}.{name}: there is {}", short(Some(value))));
            }
        }
        _ => found.push(format!("{at}: {} is\n    {}", short(Some(wanted)), short(Some(made)))),
    }
}

/// The nodes of a plan, one by line.
pub fn outline(stmt: &Tree) -> String {
    let mut text = String::new();
    if let Some(top) = stmt.field("planTree") {
        nodes(top, 0, &mut text);
    }
    if let Some(Tree::List(plans)) = stmt.field("subplans") {
        for (i, plan) in plans.iter().enumerate() {
            let _ = writeln!(text, "SubPlan {}", i + 1);
            nodes(plan, 1, &mut text);
        }
    }
    text
}

fn plan_of(node: &Tree) -> Option<&Tree> {
    if matches!(node, Tree::Struct(name, _) if name == "PLAN") {
        return Some(node);
    }
    ["plan", "scan", "join", "sort", "nest"].iter().find_map(|f| node.field(f)).and_then(plan_of)
}

fn nodes(node: &Tree, depth: usize, text: &mut String) {
    let (Tree::Struct(name, _), Some(plan)) = (node, plan_of(node)) else { return };
    let show = |field: &str| plan.field(field).map_or("0".into(), Tree::text);
    let _ = writeln!(
        text,
        "{}{name} (cost={}..{} rows={} width={}){}",
        "  ".repeat(depth),
        show("startup_cost"),
        show("total_cost"),
        show("plan_rows"),
        show("plan_width"),
        plan.field("disabled_nodes").map_or(String::new(), |n| format!(" disabled {}", n.text())),
    );
    for child in ["lefttree", "righttree"] {
        if let Some(child) = plan.field(child) {
            nodes(child, depth + 1, text);
        }
    }
    for lists in ["appendplans", "mergeplans", "bitmapplans", "custom_plans"] {
        if let Some(Tree::List(plans)) = node.field(lists) {
            plans.iter().for_each(|p| nodes(p, depth + 1, text));
        }
    }
    if let Some(below) = node.field("subplan") {
        nodes(below, depth + 1, text);
    }
}
