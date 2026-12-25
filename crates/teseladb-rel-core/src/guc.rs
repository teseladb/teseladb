//! The configuration variables a session reads. Their definitions, their units and the statements that change them are of
//! 036; here is the store the rest of the crates read from.

use std::rc::Rc;

use crate::{HashMap, SqlError, SqlResult};

/// The current values, by name in lower case.
#[derive(Clone, Debug, Default)]
pub struct GucStore {
    values: HashMap<Rc<str>, Rc<str>>,
    /// The values of those that nobody changed.
    boot: Rc<HashMap<Rc<str>, Rc<str>>>,
    version: u64,
}

impl GucStore {
    /// The value, if the variable has one: the one it was given or, without it, the one it starts with.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.values.get(name).or_else(|| self.boot.get(name)).map(|v| &**v)
    }

    /// The value of a variable that always has one.
    ///
    /// # Errors
    ///
    /// The variable is not there.
    pub fn text(&self, name: &str) -> SqlResult<&str> {
        let gone = || SqlError::internal(format!("the variable \"{name}\" has no value"));
        self.get(name).ok_or_else(gone)
    }

    /// Gives the values that the variables have before anybody changes them, in their base units.
    pub fn set_boot(&mut self, boot: Rc<HashMap<Rc<str>, Rc<str>>>) {
        self.boot = boot;
        self.version += 1;
    }

    /// Whether a boolean variable is on; `default` when it has no value.
    pub fn on(&self, name: &str, default: bool) -> bool {
        self.get(name).map_or(default, |v| matches!(v, "on" | "true" | "yes" | "1"))
    }

    /// An integer variable in its base unit.
    pub fn int(&self, name: &str, default: i64) -> i64 {
        self.get(name).and_then(|v| v.parse().ok()).unwrap_or(default)
    }

    /// A real variable.
    pub fn real(&self, name: &str, default: f64) -> f64 {
        self.get(name).and_then(|v| v.parse().ok()).unwrap_or(default)
    }

    /// All the variables that were given a value, in no order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.values.iter().map(|(name, value)| (&**name, &**value))
    }

    /// Changes a value already checked, in its base unit.
    pub fn set(&mut self, name: &str, value: &str) {
        self.values.insert(Rc::from(name), Rc::from(value));
        self.version += 1;
    }

    /// Forgets the value that was given.
    pub fn clear(&mut self, name: &str) {
        self.values.remove(name);
        self.version += 1;
    }

    /// Grows with every change, so that what was worked out from a value knows when to do it again.
    pub fn version(&self) -> u64 {
        self.version
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_read_as_their_kind() {
        let mut g = GucStore::default();
        g.set("work_mem", "4096");
        g.set("enable_sort", "off");
        assert_eq!((g.int("work_mem", 0), g.int("other", 7)), (4096, 7));
        assert!(!g.on("enable_sort", true));
        let version = g.version();
        g.clear("work_mem");
        assert!(g.version() > version && g.get("work_mem").is_none());
    }

    #[test]
    fn a_variable_that_nobody_changed_has_the_value_it_starts_with() {
        let mut g = GucStore::default();
        let boot = [("work_mem", "4096"), ("xmloption", "content")];
        let boot = boot.map(|(name, value)| (Rc::from(name), Rc::from(value)));
        g.set_boot(Rc::new(boot.into_iter().collect()));
        assert_eq!((g.int("work_mem", 0), g.get("xmloption")), (4096, Some("content")));
        g.set("work_mem", "64");
        assert_eq!((g.int("work_mem", 0), g.iter().count()), (64, 1));
        g.clear("work_mem");
        assert_eq!(g.int("work_mem", 0), 4096);
    }
}
