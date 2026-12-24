use crate::testing::{kit, script};

/// Checks a script against what the reference said to it.
macro_rules! scripts {
    ($($(#[$doc:meta])* $test:ident: $file:literal;)*) => {
        $($(#[$doc])* #[test]
        fn $test() {
            script::check(&mut kit(), include_str!(concat!("../testing/data/", $file, ".out")));
        })*
    };
}

scripts! {
    /// The columns, their defaults, their types, the constraints and the keys.
    columns_and_constraints_change_as_in_the_reference: "alter";
    /// The foreign keys, with the triggers of each action: only those of `NO ACTION` can wait.
    foreign_keys_and_their_triggers_are_those_of_the_reference: "foreign";
}
