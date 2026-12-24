//! What the declarations of a document say.

use std::collections::BTreeMap;

use super::tree::Id;

/// The addresses of something that is out of the document.
#[derive(Clone, Debug, Default)]
pub(super) struct External {
    pub public: Option<String>,
    pub system: Option<String>,
}

impl External {
    pub fn is_some(&self) -> bool {
        self.public.is_some() || self.system.is_some()
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct Entity {
    /// What it stands for, if it is in the document.
    pub value: Option<String>,
    /// The value as it was written.
    pub written: String,
    pub external: External,
    /// The notation of one that is not text.
    pub notation: Option<String>,
    /// How deep its nodes are.
    pub depth: usize,
    /// Its nodes, once it is read.
    pub nodes: Vec<Id>,
    pub is_read: bool,
}

/// How many times a part of a content can be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Times {
    One,
    Maybe,
    Any,
    Some,
}

impl Times {
    pub fn sign(self) -> &'static str {
        match self {
            Times::One => "",
            Times::Maybe => "?",
            Times::Any => "*",
            Times::Some => "+",
        }
    }
}

/// What an element can have inside.
#[derive(Clone, Debug)]
pub(super) enum Model {
    Empty,
    Any,
    /// Text and these elements.
    Mixed(Vec<String>, Times),
    Children(Particle),
}

#[derive(Clone, Debug)]
pub(super) enum Particle {
    Name(String, Times),
    /// All of them in order (`,`) or one of them (`|`).
    Group(u8, Vec<Particle>, Times),
}

/// In a list to choose from that can be repeated it does not matter that one of its parts can be missing. Gives whether
/// there was any.
pub(super) fn without_times(parts: &mut [Particle]) -> bool {
    let last = parts.len().saturating_sub(1);
    let mut any = false;
    for (n, part) in parts.iter_mut().enumerate() {
        let times = match part {
            Particle::Name(_, times) | Particle::Group(_, _, times) => times,
        };
        if matches!(times, Times::Maybe | Times::Any) {
            (*times, any) = (Times::One, true);
        }
        if n == last
            && let Particle::Group(b'|', inner, _) = part
        {
            any |= without_times(inner);
        }
    }
    any
}

impl Particle {
    pub fn repeat(self, after: Times) -> Particle {
        let both = |inside: Times| match (inside, after) {
            (times, Times::One) | (Times::One, times) => times,
            (Times::Some, Times::Some) => Times::Some,
            (Times::Maybe, Times::Maybe) => Times::Maybe,
            _ => Times::Any,
        };
        match self {
            Particle::Name(name, times) => Particle::Name(name, both(times)),
            Particle::Group(b'|', mut parts, times) => {
                let mut times = both(times);
                if matches!(after, Times::Any | Times::Some) && without_times(&mut parts) {
                    times = Times::Any;
                }
                Particle::Group(b'|', parts, times)
            }
            Particle::Group(kind, parts, times) => Particle::Group(kind, parts, both(times)),
        }
    }
}

/// What is said of an attribute that a tag does not have.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Default {
    Required,
    Implied,
    Fixed(String),
    Value(String),
}

#[derive(Clone, Debug)]
pub(super) struct AttributeRule {
    pub element: String,
    pub name: String,
    /// Its type, as it is written.
    pub of: String,
    pub default: Default,
}

/// A default value.
#[derive(Clone, Debug)]
pub(super) struct Given {
    pub name: String,
    pub value: String,
}

/// A declaration, in the order they are in.
#[derive(Clone, Debug)]
pub(super) enum Rule {
    /// A parameter entity (`true`) or a general one.
    Entity(bool, String),
    Element(String),
    Attribute(usize),
    Comment(String),
    Instruction(String, String),
}

#[derive(Clone, Debug, Default)]
pub(super) struct Dtd {
    pub name: String,
    pub external: External,
    pub entities: BTreeMap<String, Entity>,
    pub parameters: BTreeMap<String, Entity>,
    pub elements: BTreeMap<String, Model>,
    pub attributes: Vec<AttributeRule>,
    pub notations: Vec<(String, External)>,
    pub rules: Vec<Rule>,
}

impl Dtd {
    /// The value an attribute has when its tag does not say it.
    pub fn default_of(&self, element: &str, attribute: &str) -> Option<&str> {
        let is_it = |rule: &&AttributeRule| rule.element == element && rule.name == attribute;
        match &self.attributes.iter().find(is_it)?.default {
            Default::Fixed(value) | Default::Value(value) => Some(value),
            Default::Required | Default::Implied => None,
        }
    }
}
