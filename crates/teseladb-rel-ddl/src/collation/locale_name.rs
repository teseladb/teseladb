//! Translated from `icu_language_tag`, `icu_validate_locale`, `check_locale` and `pg_get_encoding_from_locale` of the
//! reference (see NOTICE): the names of the locales, as the commands that make collations and databases check them.

use teseladb_rel_core::error::Severity;
use teseladb_rel_core::{Session, SqlError, SqlResult, SqlState, states};
use teseladb_rel_types::collation::validate_icu;
use teseladb_rel_types::encoding::names as encodings;

use super::tag::{has_place, knows, language, language_tag};

const CODE: SqlState = states::INVALID_PARAMETER_VALUE;

/// What `icu_validation_level` asks for a wrong name: nothing, a message or an error.
fn validation_level(s: &Session) -> Option<Severity> {
    match s.guc.get("icu_validation_level").unwrap_or("warning") {
        "disabled" => None,
        "error" => Some(Severity::Error),
        "warning" => Some(Severity::Warning),
        "notice" => Some(Severity::Notice),
        "log" => Some(Severity::Log),
        "debug5" => Some(Severity::Debug(5)),
        "debug4" => Some(Severity::Debug(4)),
        "debug3" => Some(Severity::Debug(3)),
        "debug1" => Some(Severity::Debug(1)),
        _ => Some(Severity::Debug(2)),
    }
}

fn say(s: &mut Session, level: Severity, error: SqlError) -> SqlResult<()> {
    if level == Severity::Error {
        return Err(error);
    }
    s.notice(SqlError { severity: level, ..error });
    Ok(())
}

/// The standard form of the name of a locale of the Unicode provider, which is told when it is another.
pub(crate) fn standard(s: &mut Session, name: String) -> SqlResult<String> {
    match (language_tag(&name), validation_level(s)) {
        (Ok(tag), _) if tag != name => {
            let text = format!("using standard form \"{tag}\" for ICU locale \"{name}\"");
            s.notice(SqlError::notice(text));
            Ok(tag)
        }
        (Err(bad), Some(level)) => {
            let text =
                format!("could not convert locale name \"{name}\" to language tag: {}", bad.name());
            say(s, level, SqlError::new(CODE, text))?;
            Ok(name)
        }
        _ => Ok(name),
    }
}

/// Checks a locale of the Unicode provider, as far as it is asked.
pub(crate) fn validate(s: &mut Session, name: &str) -> SqlResult<()> {
    let Some(level) = validation_level(s) else { return Ok(()) };
    let of = language(name);
    if !knows(&of) {
        let text = format!("ICU locale \"{name}\" has unknown language \"{of}\"");
        let hint = "To disable ICU locale validation, set the parameter \"icu_validation_level\" to \"disabled\".";
        say(s, level, SqlError::new(CODE, text).hint(hint))?;
    }
    validate_icu(name)?;
    if name.split('-').any(|part| part == "kh") {
        let text = format!("could not open collator for locale \"{name}\": U_UNSUPPORTED_ERROR");
        return Err(SqlError::new(CODE, text));
    }
    Ok(())
}

/// The place and the encoding of the name of a locale of the system: `es_ES.UTF-8@euro` has both.
fn parts(name: &str) -> (&str, Option<&str>) {
    let name = name.split('@').next().unwrap_or_default();
    name.split_once('.').map_or((name, None), |(place, encoding)| (place, Some(encoding)))
}

/// Whether the system would have a locale. The Unicode library orders the texts of all of them (DP-011), so they are the same
/// in every node: a language with one of its regions, in an encoding that there is or without saying it.
pub(crate) fn has_locale(name: &str) -> bool {
    if matches!(name, "" | "C" | "POSIX") {
        return true;
    }
    let (place, encoding) = parts(name);
    if encoding.is_some_and(|encoding| encodings::by_name(encoding).is_none()) {
        return false;
    }
    match place.split_once('_') {
        Some((language, region)) => has_place(language, region),
        None => place == "C" && encoding.is_some(),
    }
}

/// The encoding that the name of a locale of the system says, if there is such a locale.
pub(crate) fn encoding_of(name: &str) -> Option<i32> {
    if !has_locale(name) {
        return None;
    }
    encodings::by_name(parts(name).1?)
}
