//! Translated from hnsw.c, hnswutils.c, ivfflat.c and ivfutils.c of the extension `vector` (see NOTICE): what its access
//! methods are, with their options and their variables. The entries and the scans are of the store.

use teseladb_rel_core::extension::{Setting, SettingCheck, SettingKind};
use teseladb_rel_core::index_method::{
    DistanceMethod, DistanceType, ExtensionMethod, IntOption, Links, MethodAnswer, TypeAnswer,
};
use teseladb_rel_core::index_support::{PLACEHOLDER, context};
use teseladb_rel_core::{Datum, FnCall, Session, SqlError, SqlResult, states};
use teseladb_rel_types::bit::View;
use teseladb_rel_types::support::Arg;

use super::dense::{Dense, Half};
use super::sparse::{self, Sparse};
use super::{Return, rows};

/// `HNSW_MAX_DIM` and `IVFFLAT_MAX_DIM`.
const MOST: i32 = 2_000;
/// `HNSW_MAX_NNZ`.
const MOST_NUMBERS: usize = 1_000;
/// `IVFFLAT_MAX_LISTS`.
const MOST_LISTS: i32 = 32_768;

/// `HNSW_DEFAULT_M`.
const M_DEFAULT: i32 = 16;
/// `IVFFLAT_DEFAULT_LISTS`.
const LISTS_DEFAULT: i32 = 100;

/// Those of an index that does not say them.
const LINKS: Links = Links { most: M_DEFAULT as usize, candidates: 64 };

const PROBES: &str = "ivfflat.probes";
const PROBES_DEFAULT: i32 = -1;
const EF_SEARCH: &str = "hnsw.ef_search";
const EF_SEARCH_DEFAULT: i32 = 40;
const HNSW_ITERATIVE_SCAN: &str = "hnsw.iterative_scan";
const OFF: &str = "off";
const STRICT: &str = "strict_order";
const RELAXED: &str = "relaxed_order";

const VECTOR: DistanceType = DistanceType {
    name: "vector",
    most: MOST,
    dimensions: |v| Ok(Dense::<f32>::from_datum(v)?.dimensions()),
    normalized: Some(|v| Dense::<f32>::from_datum(v)?.normalized()),
    check: None,
    rows: rows::of_vectors,
};

const HALFVEC: DistanceType = DistanceType {
    name: "halfvec",
    most: MOST * 2,
    dimensions: |v| Ok(Dense::<Half>::from_datum(v)?.dimensions()),
    normalized: Some(|v| Dense::<Half>::from_datum(v)?.normalized()),
    check: None,
    rows: rows::of_halves,
};

const BIT: DistanceType = DistanceType {
    name: "bit",
    most: MOST * 32,
    dimensions: |v| Ok(View::read(v)?.length),
    normalized: None,
    check: None,
    rows: rows::of_bits,
};

const SPARSEVEC: DistanceType = DistanceType {
    name: "sparsevec",
    most: sparse::KIND.most,
    dimensions: |v| Ok(Sparse::from_datum(v)?.dimensions),
    normalized: Some(|v| Ok(Sparse::from_datum(v)?.normalized()?.to_datum())),
    check: Some(check_numbers),
    rows: rows::of_sparse,
};

fn check_numbers(value: &Datum) -> SqlResult<()> {
    if Sparse::from_datum(value)?.elements().count() <= MOST_NUMBERS {
        return Ok(());
    }
    let text =
        format!("sparsevec cannot have more than {MOST_NUMBERS} non-zero elements for hnsw index");
    Err(SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, text))
}

const HNSW: DistanceMethod = DistanceMethod {
    name: "hnsw",
    options: &[
        IntOption { name: "m", default: M_DEFAULT, range: (2, 100) },
        IntOption { name: "ef_construction", default: 64, range: (4, 1_000) },
    ],
    check: |options| match options {
        [m, candidates] if candidates / 2 < *m => {
            let text = "ef_construction must be greater than or equal to 2 * m";
            Err(SqlError::new(states::INVALID_PARAMETER_VALUE, text))
        }
        _ => Ok(()),
    },
    type_function: 3,
    default_type: VECTOR,
    turning_function: None,
    groups: None,
    limit: |s| {
        let goes_on = s.guc.get(HNSW_ITERATIVE_SCAN).is_none_or(|v| !v.eq_ignore_ascii_case(OFF));
        let candidates = s.guc.int(EF_SEARCH, EF_SEARCH_DEFAULT.into());
        (!goes_on).then(|| usize::try_from(candidates).unwrap_or(usize::MAX))
    },
    candidates: |s| s.guc.int(EF_SEARCH, EF_SEARCH_DEFAULT.into()).max(1) as usize,
    is_strict: |s| s.guc.get(HNSW_ITERATIVE_SCAN).is_none_or(|v| v.eq_ignore_ascii_case(STRICT)),
    links: |options| match options {
        [most, candidates] => Links { most: *most as usize, candidates: *candidates as usize },
        _ => LINKS,
    },
    first: |s, options, tuples| {
        let m = f64::from(options.first().copied().unwrap_or(M_DEFAULT));
        first_of_graph(m, s.guc.int(EF_SEARCH, EF_SEARCH_DEFAULT.into()) as f64, tuples)
    },
    in_order: 0.0,
};

const IVFFLAT: DistanceMethod = DistanceMethod {
    name: "ivfflat",
    options: &[IntOption { name: "lists", default: LISTS_DEFAULT, range: (1, MOST_LISTS) }],
    check: |_| Ok(()),
    type_function: 5,
    default_type: VECTOR,
    turning_function: Some(4),
    groups: Some("lists"),
    limit: |_| None,
    // It has no groups to look at: it looks for as many rows as its links are chosen among.
    candidates: |_| LINKS.candidates,
    is_strict: |_| false,
    links: |_| LINKS,
    first: |s, options, _| {
        let lists = f64::from(options.first().copied().unwrap_or(LISTS_DEFAULT));
        match s.guc.int(PROBES, PROBES_DEFAULT.into()) {
            probes if probes < 0 => (lists.sqrt().round() / lists).min(1.0),
            probes => (probes as f64 / lists).min(1.0),
        }
    },
    in_order: 0.5,
};

/// The part of a graph a scan goes through before its first row, of `hnswcostestimate`: some rows in each layer, and in the
/// lowest one the candidates' neighbours not seen before.
fn first_of_graph(m: f64, candidates: f64, tuples: f64) -> f64 {
    const SCALING: f64 = 0.55;
    if tuples <= 0.0 {
        return 1.0;
    }
    let layers = (tuples.ln() / m.ln()).trunc();
    let selectivity = SCALING * tuples.ln() / (m.ln() * (1.0 + candidates.ln()));
    ((layers * m + 2.0 * m * candidates * selectivity) / tuples).min(1.0)
}

/// Leaves in the call what a method is.
fn method(call: &FnCall<'_>, method: DistanceMethod) -> Return {
    context::<MethodAnswer>(call)?.set().0 = Some(ExtensionMethod::Distance(method));
    Ok(Some(PLACEHOLDER))
}

/// Leaves in the call what a type is.
fn kind(call: &FnCall<'_>, kind: DistanceType) -> Return {
    context::<TypeAnswer>(call)?.set().0 = Some(kind);
    Ok(Some(PLACEHOLDER))
}

pub(super) fn hnsw(_: &mut Session, call: &mut FnCall<'_>) -> Return {
    method(call, HNSW)
}

pub(super) fn ivfflat(_: &mut Session, call: &mut FnCall<'_>) -> Return {
    method(call, IVFFLAT)
}

pub(super) fn halfvec(_: &mut Session, call: &mut FnCall<'_>) -> Return {
    kind(call, HALFVEC)
}

pub(super) fn bit(_: &mut Session, call: &mut FnCall<'_>) -> Return {
    kind(call, BIT)
}

pub(super) fn sparsevec(_: &mut Session, call: &mut FnCall<'_>) -> Return {
    kind(call, SPARSEVEC)
}

const fn user(name: &'static str, short: &'static str, kind: SettingKind) -> Setting {
    Setting { name, short, long: None, kind, context: "user" }
}

/// The variables of the methods.
pub(super) const SETTINGS: &[Setting] = &[
    user(
        EF_SEARCH,
        "Sets the size of the dynamic candidate list for search",
        SettingKind::Int { default: EF_SEARCH_DEFAULT, min: 1, max: 1_000 },
    ),
    user(
        HNSW_ITERATIVE_SCAN,
        "Sets the mode for iterative scans",
        SettingKind::Enum { default: STRICT, values: &[OFF, RELAXED, STRICT] },
    ),
    user(
        "hnsw.max_scan_tuples",
        "Sets the max number of tuples to visit for iterative scans",
        SettingKind::Int { default: 20_000, min: 1, max: i32::MAX },
    ),
    user(
        "hnsw.scan_mem_multiplier",
        "Sets the multiple of work_mem to use for iterative scans",
        SettingKind::Real { default: 1.0, min: 1.0, max: 1_000.0 },
    ),
    Setting {
        long: Some("-1 means use sqrt(lists)."),
        ..user(
            PROBES,
            "Sets the number of probes",
            SettingKind::Int { default: PROBES_DEFAULT, min: -1, max: MOST_LISTS },
        )
    },
    user(
        "ivfflat.iterative_scan",
        "Sets the mode for iterative scans",
        SettingKind::Enum { default: OFF, values: &[OFF, RELAXED] },
    ),
    user(
        "ivfflat.max_probes",
        "Sets the max number of probes for iterative scans",
        SettingKind::Int { default: MOST_LISTS, min: 1, max: MOST_LISTS },
    ),
];

/// The checks of those whose values are not all that they could be.
pub const CHECKS: [(&str, SettingCheck); 1] = [(PROBES, check_probes)];

/// `IvfflatCheckProbes`.
fn check_probes(value: &str) -> Result<(), String> {
    if value.trim().parse() == Ok(0) { Err(String::new()) } else { Ok(()) }
}
