//! Some extensions to install, which the reference can install too.

use teseladb_rel_core::Extension;

macro_rules! extensions {
    ($($name:literal: $($version:literal),*;)*) => {
        /// All of them.
        pub(crate) static EXTENSIONS: &[Extension] = &[$(Extension {
            name: $name,
            control: include_str!(concat!("data/extension/", $name, ".control")),
            scripts: &[$((
                $version,
                include_str!(concat!("data/extension/", $name, "--", $version, ".sql")),
            )),*],
            library: $name,
            functions: &[],
            settings: &[],
        }),*];
    };
}

extensions! {
    "broken": "1", "2", "3", "4";
    "loop_a": "1";
    "loop_b": "1";
    "one": "1.0", "1.0--1.1", "1.1--1.2";
    "three": "1";
    "two": "1";
    "unversioned": "1";
}
