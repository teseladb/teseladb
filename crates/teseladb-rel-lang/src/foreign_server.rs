//! Translated from the validator of foreign/foreign.c of the reference (see NOTICE): the options of a server and of a user of another database of its kind.

use teseladb_names::rel::SERVER_OPTIONS_VALIDATOR;
use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::{pg_foreign_server, pg_type, pg_user_mapping};
use teseladb_rel_core::levenshtein::closest_match;
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::{Datum, FnCall, Oid, PgFn, Session, SqlError, SqlResult, states};

const SERVER: Oid = pg_foreign_server::FOREIGN_SERVER_RELATION_ID;
const USER: Oid = pg_user_mapping::USER_MAPPING_RELATION_ID;

/// Each option of a connection and the catalog it can be in.
const OPTIONS: [(&str, Oid); 15] = [
    ("authtype", SERVER),
    ("service", SERVER),
    ("user", USER),
    ("password", USER),
    ("connect_timeout", SERVER),
    ("dbname", SERVER),
    ("host", SERVER),
    ("hostaddr", SERVER),
    ("port", SERVER),
    ("tty", SERVER),
    ("options", SERVER),
    ("requiressl", SERVER),
    ("sslmode", SERVER),
    ("gsslib", SERVER),
    ("gssdelegation", SERVER),
];

/// The most changes between a name and the one it is taken for.
const MOST_CHANGES: u32 = 4;

/// The function that a wrapper names as its validator.
pub const FUNCTIONS: &[(&str, PgFn)] = &[(SERVER_OPTIONS_VALIDATOR, validate)];

fn validate(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let layout = ElementLayout::builtin(pg_type::TEXTOID)
        .ok_or_else(|| SqlError::internal("a text has no layout"))?;
    let given = Array::from_datum(call.arg(0)?, layout)?;
    let catalog = call.arg_oid(1)?;
    let valid = || OPTIONS.iter().filter(|o| o.1 == catalog).map(|o| o.0);
    for option in given.values.iter().flatten() {
        let text = option.as_str()?;
        let name = text.split_once('=').map_or(text, |(name, _)| name);
        if valid().any(|v| v == name) {
            continue;
        }
        let error = SqlError::new(states::SYNTAX_ERROR, format!("invalid option \"{name}\""));
        if valid().next().is_none() {
            return Err(error.hint("There are no valid options in this context."));
        }
        return Err(match closest_match(name, valid(), MOST_CHANGES)? {
            Some(near) => error.hint(format!("Perhaps you meant the option \"{near}\".")),
            None => error,
        });
    }
    Ok(Some(true.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::double::shell::Shell;
    use teseladb_rel_core::catalog_data::functions::F_DEFAULT_FDW_VALIDATOR;

    fn told(options: &[&str], catalog: Oid) -> Result<(), (String, Option<String>)> {
        let mut shell = Shell::new();
        let layout = ElementLayout::builtin(pg_type::TEXTOID).unwrap();
        let options = options.iter().map(|o| Some(Datum::text(o))).collect();
        let options = Array::vector(pg_type::TEXTOID, options).to_datum(layout).unwrap();
        let args = [Some(options), Some(catalog.into())];
        let given = shell.kit.session.call(F_DEFAULT_FDW_VALIDATOR, Oid::INVALID, &args);
        given.map(|v| assert_eq!(v, Some(true.into()))).map_err(|e| (e.message, e.fields.hint))
    }

    #[test]
    fn the_options_are_those_of_a_connection() {
        let wrong = |name: &str, hint: Option<&str>| {
            Err((format!("invalid option \"{name}\""), hint.map(str::to_owned)))
        };
        let near = |name: &str| format!("Perhaps you meant the option \"{name}\".");
        assert_eq!(told(&["host=a", "dbname=b"], SERVER), Ok(()));
        assert_eq!(told(&[], SERVER), Ok(()));
        assert_eq!(told(&["user=a"], SERVER), wrong("user", None));
        assert_eq!(told(&["port=1", "foo=b"], SERVER), wrong("foo", None));
        assert_eq!(told(&["hots=b"], SERVER), wrong("hots", Some(&near("host"))));
        let long = near("connect_timeout");
        assert_eq!(told(&["conect_timeout=3"], SERVER), wrong("conect_timeout", Some(&long)));
        assert_eq!(told(&["=x"], SERVER), wrong("", None));
        assert_eq!(told(&["user=a", "password=b"], USER), Ok(()));
        assert_eq!(told(&["username=x"], USER), wrong("username", Some(&near("user"))));
        assert_eq!(told(&["passw"], USER), wrong("passw", None));
        let none = "There are no valid options in this context.";
        let wrapper = Oid(2328);
        assert_eq!(told(&["nonexistent=x"], wrapper), wrong("nonexistent", Some(none)));
        let endless = "h".repeat(256);
        assert_eq!(told(&[&endless], SERVER), wrong(&endless, None));
    }
}
