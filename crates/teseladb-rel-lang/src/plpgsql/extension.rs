//! Translated from src/pl/plpgsql/src/pl_handler.c of the reference (see NOTICE): the language as an extension, with the
//! functions the catalogs call and the variables it declares.

use teseladb_rel_catalog::namespace::split_identifiers;
use teseladb_rel_core::extension::SettingCheck;
use teseladb_rel_core::{Extension, Setting, SettingKind, SqlError};

use super::handler::Plpgsql;
use crate::dispatch::{InlineCodeBlock, validate};
use crate::language::Language;

/// The extension.
pub static EXTENSION: Extension = Extension {
    name: "plpgsql",
    control: include_str!("../../sql/plpgsql.control"),
    scripts: &[("1.0", include_str!("../../sql/plpgsql--1.0.sql"))],
    library: "plpgsql",
    functions: &[
        ("plpgsql_call_handler", |s, call| Plpgsql.call(s, call)),
        ("plpgsql_inline_handler", |s, call| {
            let block =
                call.state.context.clone().and_then(|c| c.downcast::<InlineCodeBlock>().ok());
            let block = block.ok_or_else(|| SqlError::internal("there is no block to run"))?;
            Plpgsql.inline(s, &block.text).map(|()| None)
        }),
        ("plpgsql_validator", |s, call| validate(s, call, &Plpgsql)),
    ],
    settings: &[
        Setting {
            name: "plpgsql.variable_conflict",
            short: "Sets handling of conflicts between PL/pgSQL variable names and table column names.",
            long: None,
            kind: SettingKind::Enum {
                default: "error",
                values: &["error", "use_variable", "use_column"],
            },
            context: "superuser",
        },
        Setting {
            name: "plpgsql.print_strict_params",
            short: "Print information about parameters in the DETAIL part of the error messages generated on INTO ... STRICT failures.",
            long: None,
            kind: SettingKind::Bool(false),
            context: "user",
        },
        Setting {
            name: "plpgsql.check_asserts",
            short: "Perform checks given in ASSERT statements.",
            long: None,
            kind: SettingKind::Bool(true),
            context: "user",
        },
        Setting {
            name: "plpgsql.extra_warnings",
            short: "List of programming constructs that should produce a warning.",
            long: None,
            kind: SettingKind::Text("none"),
            context: "user",
        },
        Setting {
            name: "plpgsql.extra_errors",
            short: "List of programming constructs that should produce an error.",
            long: None,
            kind: SettingKind::Text("none"),
            context: "user",
        },
    ],
};

/// The checks of its variables.
pub const CHECKS: [(&str, SettingCheck); 2] =
    [("plpgsql.extra_warnings", check_extra), ("plpgsql.extra_errors", check_extra)];

/// Whether a value is a list of constructs the language knows.
fn check_extra(value: &str) -> Result<(), String> {
    let is_alone = |word: &str| ["all", "none"].iter().any(|w| word.eq_ignore_ascii_case(w));
    if is_alone(value) {
        return Ok(());
    }
    let known = ["shadowed_variables", "too_many_rows", "strict_multi_assignment"];
    for word in split_identifiers(value, ',').ok_or("List syntax is invalid.")? {
        if is_alone(&word) {
            return Err(format!("Key word \"{word}\" cannot be combined with other key words."));
        }
        if !known.iter().any(|w| word.eq_ignore_ascii_case(w)) {
            return Err(format!("Unrecognized key word: \"{word}\"."));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_of_constructs_is_checked() {
        for good in ["all", "NONE", "", "too_many_rows", "Too_Many_Rows, shadowed_variables"] {
            assert_eq!(check_extra(good), Ok(()), "{good}");
        }
        let wrong = [
            ("a b", "List syntax is invalid."),
            ("all,none", "Key word \"all\" cannot be combined with other key words."),
            ("too_many_rows,x", "Unrecognized key word: \"x\"."),
        ];
        for (value, detail) in wrong {
            assert_eq!(check_extra(value), Err(detail.to_owned()));
        }
    }
}
