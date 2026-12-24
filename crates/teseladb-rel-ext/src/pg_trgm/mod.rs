//! `pg_trgm`: how alike two texts are by the groups of three characters they share, and the classes of operators that find
//! them, and what `LIKE` and regular expressions look for, in an index.

mod gin;
mod gist;
mod regexp;
mod similarity;
mod trigram;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_type::TEXTOID;
use teseladb_rel_core::{
    Datum, Extension, FnCall, PgFn, Session, Setting, SettingKind, SqlError, SqlResult, functions,
};

use crate::support::call;
use similarity::Extent;
use trigram::{generate, similarity};

/// The extension.
pub static EXTENSION: Extension = Extension {
    name: "pg_trgm",
    control: include_str!("../../sql/pg_trgm/pg_trgm.control"),
    scripts: &[
        ("1.3", include_str!("../../sql/pg_trgm/pg_trgm--1.3.sql")),
        ("1.0--1.1", include_str!("../../sql/pg_trgm/pg_trgm--1.0--1.1.sql")),
        ("1.1--1.2", include_str!("../../sql/pg_trgm/pg_trgm--1.1--1.2.sql")),
        ("1.2--1.3", include_str!("../../sql/pg_trgm/pg_trgm--1.2--1.3.sql")),
        ("1.3--1.4", include_str!("../../sql/pg_trgm/pg_trgm--1.3--1.4.sql")),
        ("1.4--1.5", include_str!("../../sql/pg_trgm/pg_trgm--1.4--1.5.sql")),
        ("1.5--1.6", include_str!("../../sql/pg_trgm/pg_trgm--1.5--1.6.sql")),
    ],
    library: "pg_trgm",
    functions: FUNCTIONS,
    settings: &[
        threshold(Threshold::Similarity, "Sets the threshold used by the % operator."),
        threshold(Threshold::Word, "Sets the threshold used by the <% operator."),
        threshold(Threshold::StrictWord, "Sets the threshold used by the <<% operator."),
    ],
};

const FUNCTIONS: &[(&str, PgFn)] = &[
    ("set_limit", set_limit),
    ("show_limit", |s, _| Ok(Some((Threshold::Similarity.get(s) as f32).into()))),
    ("show_trgm", show_trgm),
    ("similarity", |s, c| alike(s, c).map(|r| Some(r.into()))),
    ("similarity_dist", |s, c| alike(s, c).map(|r| Some(distance(r)))),
    ("similarity_op", |s, c| {
        let alike = alike(s, c)?;
        Ok(Some((f64::from(alike) >= Threshold::Similarity.get(s)).into()))
    }),
    ("word_similarity", |s, c| word(s, c, (0, 1), Extent::Any).map(|r| Some(r.into()))),
    ("strict_word_similarity", |s, c| word(s, c, (0, 1), Extent::Words).map(|r| Some(r.into()))),
    ("word_similarity_op", |s, c| reaches(s, c, (0, 1), Extent::Any)),
    ("word_similarity_commutator_op", |s, c| reaches(s, c, (1, 0), Extent::Any)),
    ("word_similarity_dist_op", |s, c| word(s, c, (0, 1), Extent::Any).map(|r| Some(distance(r)))),
    ("word_similarity_dist_commutator_op", |s, c| {
        word(s, c, (1, 0), Extent::Any).map(|r| Some(distance(r)))
    }),
    ("strict_word_similarity_op", |s, c| reaches(s, c, (0, 1), Extent::Words)),
    ("strict_word_similarity_commutator_op", |s, c| reaches(s, c, (1, 0), Extent::Words)),
    ("strict_word_similarity_dist_op", |s, c| {
        word(s, c, (0, 1), Extent::Words).map(|r| Some(distance(r)))
    }),
    ("strict_word_similarity_dist_commutator_op", |s, c| {
        word(s, c, (1, 0), Extent::Words).map(|r| Some(distance(r)))
    }),
    ("gin_extract_trgm", |s, c| match c.args.len() {
        3 => gin::extract_value(s, c),
        7 => gin::extract_query(s, c),
        _ => Err(SqlError::internal("unexpected number of arguments to gin_extract_trgm")),
    }),
    ("gin_extract_value_trgm", gin::extract_value),
    ("gin_extract_query_trgm", gin::extract_query),
    ("gin_trgm_consistent", gin::consistent),
    ("gin_trgm_triconsistent", gin::tri_consistent),
    ("gtrgm_in", |_, _| Err(SqlError::unsupported("cannot accept a value of type gtrgm"))),
    ("gtrgm_out", |_, _| Err(SqlError::unsupported("cannot display a value of type gtrgm"))),
    ("gtrgm_compress", gist::compress),
    ("gtrgm_decompress", |_, _| Ok(Some(teseladb_rel_core::index_support::PLACEHOLDER))),
    ("gtrgm_consistent", gist::consistent),
    ("gtrgm_distance", gist::distance),
    ("gtrgm_union", gist::union),
    ("gtrgm_same", gist::same),
    ("gtrgm_penalty", gist::penalty),
    ("gtrgm_picksplit", gist::pick_split),
    ("gtrgm_options", gist::options),
];

/// What the operators and the classes are asked to do, by the number of the operator in its class.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Strategy {
    /// Texts, words or whole words at least as alike as a variable says.
    Alike(Threshold),
    /// The distance to a text, exact if it is of the whole text.
    Distance { exact: bool },
    /// `LIKE` and `ILIKE`.
    Like,
    /// A regular expression.
    RegExp,
    /// `=`.
    Equal,
}

impl Strategy {
    fn of(number: i16) -> SqlResult<Strategy> {
        Ok(match number {
            1 => Strategy::Alike(Threshold::Similarity),
            2 => Strategy::Distance { exact: true },
            3 | 4 => Strategy::Like,
            5 | 6 => Strategy::RegExp,
            7 => Strategy::Alike(Threshold::Word),
            8 | 10 => Strategy::Distance { exact: false },
            9 => Strategy::Alike(Threshold::StrictWord),
            11 => Strategy::Equal,
            _ => return Err(unrecognized(number)),
        })
    }
}

fn unrecognized(number: i16) -> SqlError {
    SqlError::internal(format!("unrecognized strategy number: {number}"))
}

/// The variables that say from what similarity two texts are alike.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Threshold {
    Similarity,
    Word,
    StrictWord,
}

impl Threshold {
    const fn name(self) -> &'static str {
        match self {
            Threshold::Similarity => "pg_trgm.similarity_threshold",
            Threshold::Word => "pg_trgm.word_similarity_threshold",
            Threshold::StrictWord => "pg_trgm.strict_word_similarity_threshold",
        }
    }

    /// The value it starts with, which is one of `real` made a `double precision`.
    const fn default(self) -> f64 {
        let value: f32 = match self {
            Threshold::Similarity => 0.3,
            Threshold::Word => 0.6,
            Threshold::StrictWord => 0.5,
        };
        value as f64
    }

    fn get(self, s: &Session) -> f64 {
        s.guc.real(self.name(), self.default())
    }
}

const fn threshold(threshold: Threshold, short: &'static str) -> Setting {
    Setting {
        name: threshold.name(),
        short,
        long: Some("Valid range is 0.0 .. 1.0."),
        kind: SettingKind::Real { default: threshold.default(), min: 0.0, max: 1.0 },
        context: "user",
    }
}

fn set_limit(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let limit = call(s, functions::F_FLOAT4OUT, &[c.arg(0)?.clone()])?;
    let name = Datum::text(Threshold::Similarity.name());
    call(s, functions::F_SET_CONFIG, &[name, limit, false.into()])?;
    Ok(Some((Threshold::Similarity.get(s) as f32).into()))
}

fn show_trgm(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let trigrams = generate(s, c.arg_str(0)?)?;
    let shown = trigrams.iter().map(|t| Some(Datum::text(t.to_string()))).collect();
    let layout = s.type_info(TEXTOID)?.layout;
    Array::vector(TEXTOID, shown).to_datum(layout).map(Some)
}

fn alike(s: &mut Session, c: &FnCall<'_>) -> SqlResult<f32> {
    let (a, b) = (generate(s, c.arg_str(0)?)?, generate(s, c.arg_str(1)?)?);
    Ok(similarity(&a, &b, false))
}

/// How alike a pattern is to the part of a text most like it; `args` says which argument each one is.
fn word(s: &mut Session, c: &FnCall<'_>, args: (usize, usize), extent: Extent) -> SqlResult<f32> {
    similarity::of_part(s, c.arg_str(args.0)?, c.arg_str(args.1)?, extent, None)
}

/// Whether a part of the text is as alike to the pattern as the variable says.
fn reaches(
    s: &mut Session,
    c: &FnCall<'_>,
    args: (usize, usize),
    extent: Extent,
) -> SqlResult<Option<Datum>> {
    let limit = extent.threshold().get(s);
    let (pattern, text) = (c.arg_str(args.0)?, c.arg_str(args.1)?);
    let alike = similarity::of_part(s, pattern, text, extent, Some(limit))?;
    Ok(Some((f64::from(alike) >= limit).into()))
}

fn distance(similarity: f32) -> Datum {
    ((1.0 - f64::from(similarity)) as f32).into()
}
