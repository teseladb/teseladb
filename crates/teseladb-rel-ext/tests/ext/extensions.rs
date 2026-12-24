//! What every extension brings: its functions are those its scripts ask for, and its versions go up to the default one.

use teseladb_rel_core::Extension;
use teseladb_rel_ext::EXTENSIONS;

/// The names of the functions of the library in the scripts: `AS 'MODULE_PATHNAME'[, 'name']`, or the function's own.
fn asked(extension: &Extension) -> Vec<String> {
    let mut names = Vec::new();
    for (_, script) in extension.scripts {
        for statement in script.split(';') {
            let Some((before, after)) = statement.split_once("'MODULE_PATHNAME'") else { continue };
            let after = after.trim_start();
            let name = if let Some(name) = after.strip_prefix(',') {
                name.trim_start().trim_start_matches('\'').split('\'').next()
            } else {
                let (_, function) = before.split_once("FUNCTION").expect("a function");
                function.trim_start().split(['(', ' ']).next()
            };
            names.push(name.expect("a name").to_owned());
        }
    }
    names.sort();
    names.dedup();
    names
}

#[test]
fn the_functions_are_those_of_the_scripts() {
    for extension in EXTENSIONS {
        for name in asked(extension) {
            assert!(
                extension.functions.iter().any(|(n, _)| *n == name),
                "{}: {name} is not there",
                extension.name
            );
        }
    }
}

#[test]
fn there_is_a_way_to_the_default_version() {
    for extension in EXTENSIONS {
        let wanted = extension
            .control
            .lines()
            .find_map(|l| l.strip_prefix("default_version = '"))
            .map(|v| v.trim_end_matches('\''))
            .expect("a default version");
        let mut reached: Vec<&str> =
            extension.scripts.iter().map(|(v, _)| *v).filter(|v| !v.contains("--")).collect();
        for _ in extension.scripts {
            for (from, to) in extension.scripts.iter().filter_map(|(v, _)| v.split_once("--")) {
                if reached.contains(&from) && !reached.contains(&to) {
                    reached.push(to);
                }
            }
        }
        assert!(reached.contains(&wanted), "{}: {reached:?}", extension.name);
    }
}
