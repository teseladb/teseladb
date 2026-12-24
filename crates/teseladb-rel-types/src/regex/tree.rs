//! Translated from regex/regcomp.c of the reference (see NOTICE): the tree of the parts of an expression, which says where
//! its groups match.

use super::compact::Compact;
use super::nfa::{Id, NIL};
use super::{Code, Re};

/// What a part is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Op {
    /// What its automaton takes.
    Automaton,
    /// The text of a group again.
    BackReference,
    /// One of its children.
    Or,
    /// Its two children, one after the other.
    Concatenation,
    /// Its child a number of times.
    Repetition,
    /// A group with its child.
    Group,
}

/// It prefers more.
pub const LONGER: u8 = 0o1;
/// It prefers less.
pub const SHORTER: u8 = 0o2;
/// Both preferences are below.
pub const MIXED: u8 = 0o4;
/// It is a group, or has one below.
pub const GROUP: u8 = 0o10;
/// It is a reference to a group, or has one below.
pub const BACK: u8 = 0o20;
/// A reference to the group is somewhere.
pub const REFERRED: u8 = 0o40;

/// What a part gives to the one above.
pub fn up(flags: u8) -> u8 {
    (flags & (MIXED | GROUP | BACK)) | ((flags << 2) & (flags << 1) & MIXED)
}

/// Whether the automaton alone does not say where it matches.
pub fn is_messy(flags: u8) -> bool {
    flags & (MIXED | GROUP | BACK) != 0
}

/// Which it prefers.
pub fn preference(flags: u8) -> u8 {
    flags & (LONGER | SHORTER)
}

/// What a part has from two others, of which the first one decides what it prefers.
pub fn combine(first: u8, second: u8) -> u8 {
    let prefers = match preference(first) {
        0 => preference(second),
        prefers => prefers,
    };
    up(first | second) | prefers
}

/// A part of an expression. `begin` and `end` are its states in the automaton of the whole one.
#[derive(Debug)]
pub struct Node {
    pub op: Op,
    pub flags: u8,
    /// The number of its group, or 0.
    pub group: usize,
    /// The number of the group that it refers to.
    pub back: usize,
    pub min: i32,
    pub max: i32,
    pub child: Id,
    pub sibling: Id,
    pub begin: Id,
    pub end: Id,
    automaton: Option<Box<Compact>>,
}

impl Node {
    pub fn new(op: Op, flags: u8, begin: Id, end: Id) -> Node {
        Node {
            op,
            flags,
            group: 0,
            back: 0,
            min: 1,
            max: 1,
            child: NIL,
            sibling: NIL,
            begin,
            end,
            automaton: None,
        }
    }

    pub fn set_automaton(&mut self, automaton: Compact) {
        self.automaton = Some(Box::new(automaton));
    }

    pub fn automaton(&self) -> Re<&Compact> {
        self.automaton.as_deref().ok_or(Code::Assert.into())
    }
}

/// The children of a part.
pub fn children(nodes: &[Node], t: Id) -> impl Iterator<Item = Id> {
    let some = |t: Id| (t != NIL).then_some(t);
    std::iter::successors(some(nodes[t as usize].child), move |t| some(nodes[*t as usize].sibling))
}

/// Forgets the groups that nothing refers to.
pub fn remove_groups(nodes: &mut [Node], t: Id) {
    let node = &mut nodes[t as usize];
    if node.flags & REFERRED == 0 {
        node.group = 0;
        node.flags &= !GROUP;
    }
    let below: Vec<Id> = children(nodes, t).collect();
    for child in below {
        remove_groups(nodes, child);
        nodes[t as usize].flags |= nodes[child as usize].flags & GROUP;
    }
    let node = &mut nodes[t as usize];
    if node.flags & (GROUP | BACK) == 0 {
        node.child = NIL;
        node.op = Op::Automaton;
        node.flags &= !MIXED;
    }
}
