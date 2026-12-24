//! The class of operators for GiST of the arrays of paths, whose keys are signatures with a bit for each label.

use teseladb_rel_core::index_support::{GistConsistent, context};
use teseladb_rel_core::{Datum, FnCall, Session, SqlResult};

use super::gist::{may_have, may_match, may_meet, sign};
use super::{Test, elements, pattern, patterns, text_query};
use crate::signature::{Class, Signature};
use crate::support::{IntOption, database_locale};

pub(super) const CLASS: Class = Class {
    length: IntOption { name: "siglen", default: 28, min: 1, max: 2024 },
    balance: 0.00001,
};

pub(super) fn compress(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let locale = database_locale(s)?;
    CLASS.compress(c, |array, length| {
        let mut bits = vec![0; length];
        for path in elements(array)? {
            sign(&locale, &mut bits, path.as_str()?);
        }
        Ok(bits)
    })
}

pub(super) fn consistent(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<GistConsistent>(c)?;
    let mut data = support.set();
    data.recheck = true;
    let query = c.arg(1)?;
    let signature = Signature::read(&data.key)?;
    let locale = database_locale(s)?;
    let possible = match Test::of(c.arg_i16(2)?)? {
        // Both numbers are of `<@` in this class: some path of the array is under the query.
        Test::Ancestor | Test::Descendant => may_have(&locale, &signature, query.as_str()?),
        Test::Pattern => may_match(&locale, &signature, &*pattern(s, query)?),
        Test::AnyPattern => patterns(s, query)?.iter().any(|p| may_match(&locale, &signature, p)),
        Test::Text => may_meet(&locale, &signature, &*text_query(s, query)?)?,
    };
    Ok(Some(possible.into()))
}
