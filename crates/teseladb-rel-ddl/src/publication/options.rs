//! The options of `CREATE PUBLICATION` and `ALTER PUBLICATION … SET`.

use teseladb_rel_catalog::namespace::split_identifiers;
use teseladb_rel_catalog::publication::{Actions, GENERATED_NONE, GENERATED_STORED};
use teseladb_rel_core::error::Severity;
use teseladb_rel_core::{Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{DefElem, Node};

use crate::define;

const PUBLISH: &str = "publish";
pub(super) const VIA_ROOT: &str = "publish_via_partition_root";
const GENERATED: &str = "publish_generated_columns";

/// Those that were written.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Options {
    /// `publish`.
    pub actions: Option<Actions>,
    /// `publish_via_partition_root`.
    pub via_root: Option<bool>,
    /// `publish_generated_columns`, as the letter of the catalog.
    pub generated: Option<u8>,
}

fn syntax(text: String) -> SqlError {
    SqlError::new(states::SYNTAX_ERROR, text)
}

fn actions(s: &mut Session, option: &DefElem) -> SqlResult<Actions> {
    let list = define::string(s, option)?;
    let list = split_identifiers(&list, ',')
        .ok_or_else(|| syntax(format!("invalid list syntax in parameter \"{PUBLISH}\"")))?;
    let mut actions = Actions::default();
    for action in list {
        match action.as_str() {
            "insert" => actions.insert = true,
            "update" => actions.update = true,
            "delete" => actions.delete = true,
            "truncate" => actions.truncate = true,
            other => {
                let text =
                    format!("unrecognized value for publication option \"{PUBLISH}\": \"{other}\"");
                return Err(syntax(text));
            }
        }
    }
    Ok(actions)
}

fn generated(s: &mut Session, option: &DefElem) -> SqlResult<u8> {
    let value = if option.arg.is_some() { define::string(s, option)? } else { String::new() };
    match value.to_ascii_lowercase().as_str() {
        "none" => Ok(GENERATED_NONE),
        "stored" => Ok(GENERATED_STORED),
        _ => {
            let text = format!(
                "invalid value for publication parameter \"{}\": \"{value}\"",
                define::name(option)
            );
            Err(syntax(text).detail("Valid values are \"none\" and \"stored\"."))
        }
    }
}

/// Reads them: `parse_publication_options`.
pub(super) fn read(s: &mut Session, list: &[Node], text: &str) -> SqlResult<Options> {
    let mut read = Options::default();
    for option in define::options(list)? {
        let repeated = |given: bool| {
            if given { Err(define::conflicting(option, text)) } else { Ok(()) }
        };
        match define::name(option) {
            PUBLISH => {
                repeated(read.actions.is_some())?;
                read.actions = Some(actions(s, option)?);
            }
            VIA_ROOT => {
                repeated(read.via_root.is_some())?;
                read.via_root = Some(define::boolean(s, option)?);
            }
            GENERATED => {
                repeated(read.generated.is_some())?;
                read.generated = Some(generated(s, option)?);
            }
            other => {
                return Err(syntax(format!("unrecognized publication parameter: \"{other}\"")));
            }
        }
    }
    Ok(read)
}

impl Options {
    /// Says that they are not for the sequences, if there is any.
    pub(super) fn not_for_sequences(&self, s: &mut Session) {
        if self.actions.is_none() && self.via_root.is_none() && self.generated.is_none() {
            return;
        }
        s.notice(SqlError::message(
            Severity::Notice,
            states::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "publication parameters are not applicable to sequence synchronization and will be \
             ignored for sequences",
        ));
    }
}
