//! Translated from src/pl/plpgsql/src/pl_funcs.c of the reference (see NOTICE): the names a function sees at each place
//! of its text.

use std::rc::Rc;

/// What a name is of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Named {
    /// A block, by its label.
    Block,
    /// A loop, by its label.
    Loop,
    /// Another thing that holds names.
    Scope,
    /// A scalar variable, by its number.
    Var(usize),
    /// A record variable, by its number.
    Rec(usize),
}

impl Named {
    fn is_label(self) -> bool {
        matches!(self, Named::Block | Named::Loop | Named::Scope)
    }
}

#[derive(Debug)]
struct Item {
    named: Named,
    name: Rc<str>,
    previous: Names,
}

/// The names in sight, the last one first. A copy keeps those of the place where it was made.
#[derive(Clone, Debug, Default)]
pub struct Names(Option<Rc<Item>>);

/// Frees the names one by one: a function can have so many that freeing each one inside the next would not fit in the
/// stack.
impl Drop for Names {
    fn drop(&mut self) {
        let mut next = self.0.take();
        while let Some(mut item) = next.and_then(Rc::into_inner) {
            next = item.previous.0.take();
        }
    }
}

impl Names {
    /// Starts a scope with a label, which is empty when it has none.
    pub fn push(&mut self, label: Option<&str>, kind: Named) {
        self.add(kind, label.unwrap_or(""));
    }

    /// Adds a name.
    pub fn add(&mut self, named: Named, name: &str) {
        let previous = std::mem::take(self);
        self.0 = Some(Rc::new(Item { named, name: Rc::from(name), previous }));
    }

    /// Ends the innermost scope.
    pub fn pop(&mut self) {
        while let Some(item) = self.0.take() {
            *self = item.previous.clone();
            if item.named.is_label() {
                break;
            }
        }
    }

    fn items(&self) -> impl Iterator<Item = &Item> {
        std::iter::successors(self.0.as_deref(), |i| i.previous.0.as_deref())
    }

    /// What a name of one to three parts is, and how many of them name it. With `here`, only in the innermost scope.
    pub fn find(&self, here: bool, names: &[&str]) -> Option<(Named, usize)> {
        let mut scope = self;
        loop {
            let label = scope.items().find(|i| i.named.is_label())?;
            let inside = |name: &str, more: bool| {
                scope
                    .items()
                    .take_while(|i| !i.named.is_label())
                    .find(|i| &*i.name == name && !(more && matches!(i.named, Named::Var(_))))
                    .map(|i| i.named)
            };
            if let Some(named) = inside(names[0], names.len() > 1) {
                return Some((named, 1));
            }
            if names.len() > 1
                && *label.name == *names[0]
                && let Some(named) = inside(names[1], names.len() > 2)
            {
                return Some((named, 2));
            }
            if here {
                return None;
            }
            scope = &label.previous;
        }
    }

    /// The nearest block or loop with a label.
    pub fn label(&self, name: &str) -> Option<Named> {
        self.items().find(|i| i.named.is_label() && &*i.name == name).map(|i| i.named)
    }

    /// Whether the place is inside a loop.
    pub fn in_loop(&self) -> bool {
        self.items().any(|i| i.named == Named::Loop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_the_nearest_one_and_a_label_reaches_the_hidden_ones() {
        let mut names = Names::default();
        names.push(Some("outer"), Named::Block);
        names.add(Named::Var(1), "x");
        names.add(Named::Rec(2), "r");
        names.push(None, Named::Loop);
        names.add(Named::Var(3), "x");
        assert_eq!(names.find(false, &["x"]), Some((Named::Var(3), 1)));
        assert_eq!(names.find(false, &["outer", "x"]), Some((Named::Var(1), 2)));
        // A scalar has no fields, and a record has them.
        assert_eq!(names.find(false, &["x", "y"]), None);
        assert_eq!(names.find(false, &["r", "f"]), Some((Named::Rec(2), 1)));
        assert_eq!(names.find(false, &["outer", "r", "f"]), Some((Named::Rec(2), 2)));
        assert_eq!(names.find(true, &["r"]), None);
        assert!(names.in_loop());
        assert_eq!(names.label("outer"), Some(Named::Block));
        names.pop();
        assert_eq!(names.find(false, &["x"]), Some((Named::Var(1), 1)));
        assert!(!names.in_loop());
        names.pop();
        assert_eq!(names.find(false, &["x"]), None);
    }
}
