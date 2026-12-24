//! Translated from the paths between versions of commands/extension.c of the reference (see NOTICE).

use teseladb_rel_core::{Extension, SqlError, SqlResult, states};

/// A version of an extension.
struct Version {
    name: String,
    /// Those a script goes to from it.
    reachable: Vec<usize>,
    /// Whether there is a script to start with it.
    installable: bool,
}

/// The versions its scripts know, in their order.
pub(crate) struct Versions(Vec<Version>);

impl Versions {
    pub(crate) fn of(extension: &Extension) -> Versions {
        let mut out = Versions(Vec::new());
        for (name, _) in extension.scripts {
            match name.split_once("--") {
                None => {
                    let at = out.place(name);
                    out.0[at].installable = true;
                }
                Some((_, to)) if to.contains("--") => {}
                Some((from, to)) => {
                    let from = out.place(from);
                    let to = out.place(to);
                    out.0[from].reachable.push(to);
                }
            }
        }
        out
    }

    fn place(&mut self, name: &str) -> usize {
        self.0.iter().position(|v| v.name == name).unwrap_or_else(|| {
            let new = Version { name: name.to_owned(), reachable: Vec::new(), installable: false };
            self.0.push(new);
            self.0.len() - 1
        })
    }

    /// The names, with whether each one can be the first.
    pub(crate) fn names(&self) -> impl Iterator<Item = (&str, bool)> {
        self.0.iter().map(|v| (&*v.name, v.installable))
    }

    /// The shortest way between two versions, without the first; `direct` leaves out what could be installed by itself.
    fn path(&self, from: usize, to: usize, direct: bool) -> Option<Vec<usize>> {
        let count = self.0.len();
        let mut known = vec![false; count];
        let mut distance = vec![usize::MAX; count];
        let mut previous = vec![None; count];
        distance[from] = 0;
        while let Some(at) = (0..count).filter(|i| !known[*i]).min_by_key(|i| distance[*i]) {
            if distance[at] == usize::MAX {
                break;
            }
            known[at] = true;
            if at == to {
                break;
            }
            for next in self.0[at].reachable.iter().copied() {
                if direct && self.0[next].installable {
                    continue;
                }
                let new = distance[at] + 1;
                if new < distance[next] {
                    distance[next] = new;
                    previous[next] = Some(at);
                } else if new == distance[next]
                    && previous[next].is_some_and(|p: usize| self.0[at].name < self.0[p].name)
                {
                    // Of two ways as long, the one of the first name.
                    previous[next] = Some(at);
                }
            }
        }
        if !known[to] {
            return None;
        }
        let mut path = Vec::new();
        let mut at = to;
        while at != from {
            path.push(at);
            at = previous[at]?;
        }
        path.reverse();
        Some(path)
    }

    fn written(&self, path: &[usize]) -> Vec<String> {
        path.iter().map(|i| self.0[*i].name.clone()).collect()
    }

    /// The version to start with to get to one, and those that come after it.
    pub(crate) fn install(&self, target: &str) -> Option<(String, Vec<String>)> {
        let to = self.0.iter().position(|v| v.name == target)?;
        if self.0[to].installable {
            return Some((target.to_owned(), Vec::new()));
        }
        let mut best: Option<(usize, Vec<usize>)> = None;
        for (from, _) in self.0.iter().enumerate().filter(|(_, v)| v.installable) {
            let Some(path) = self.path(from, to, true) else { continue };
            let better = best.as_ref().is_none_or(|(start, found)| {
                path.len() < found.len()
                    || path.len() == found.len() && self.0[*start].name < self.0[from].name
            });
            if better {
                best = Some((from, path));
            }
        }
        best.map(|(from, path)| (self.0[from].name.clone(), self.written(&path)))
    }

    /// The versions to go through between two, or `None` without a way.
    pub(crate) fn between(&self, from: &str, to: &str) -> Option<Vec<String>> {
        let place = |name: &str| self.0.iter().position(|v| v.name == name);
        self.path(place(from)?, place(to)?, false).map(|path| self.written(&path))
    }

    /// The same, for a command.
    pub(crate) fn update(&self, name: &str, from: &str, to: &str) -> SqlResult<Vec<String>> {
        self.between(from, to).ok_or_else(|| {
            let text = format!(
                "extension \"{name}\" has no update path from version \"{from}\" to version \"{to}\""
            );
            SqlError::new(states::INVALID_PARAMETER_VALUE, text)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn versions(scripts: &'static [(&'static str, &'static str)]) -> Versions {
        Versions::of(&Extension {
            name: "one",
            control: "",
            scripts,
            library: "one",
            functions: &[],
            settings: &[],
        })
    }

    #[test]
    fn a_version_is_reached_from_the_nearest_script() {
        let v = versions(&[
            ("1.0", ""),
            ("1.0--1.1", ""),
            ("1.1--1.2", ""),
            ("1.1", ""),
            ("1.2--1.3", ""),
        ]);
        assert_eq!(v.install("1.0"), Some(("1.0".into(), vec![])));
        assert_eq!(v.install("1.3"), Some(("1.1".into(), vec!["1.2".into(), "1.3".into()])));
        assert_eq!(v.install("2.0"), None);
        assert_eq!(v.between("1.0", "1.2"), Some(vec!["1.1".into(), "1.2".into()]));
        let error = v.update("one", "1.2", "1.0").unwrap_err();
        assert_eq!(
            error.message,
            "extension \"one\" has no update path from version \"1.2\" to version \"1.0\""
        );
    }

    #[test]
    fn of_two_ways_as_long_the_first_name_wins() {
        let v = versions(&[
            ("1", ""),
            ("1--b", ""),
            ("1--a", ""),
            ("b--2", ""),
            ("a--2", ""),
            ("1--2--3", ""),
        ]);
        assert_eq!(v.between("1", "2"), Some(vec!["a".into(), "2".into()]));
        assert_eq!(v.names().filter(|(_, first)| *first).count(), 1);
    }
}
