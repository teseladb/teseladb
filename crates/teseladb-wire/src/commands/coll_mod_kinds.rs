//! `collMod` of the special collections (015 FR-001, FR-006, FR-009): the definition of a view
//! (`viewOn`, `pipeline`), the buckets of a time series (`timeseries`, which only widen) and the
//! expiry of a time series or a clustered collection (`expireAfterSeconds`), with the checks, the
//! messages and the order of the options of a reference replica set member 9.0.4 (measured on
//! 02-11-2026).

use teseladb_bson::{Document, RawDoc, Value};
use teseladb_meta::archive::ArchiveRule;
use teseladb_meta::catalog::{CatalogCommand, CollectionEntry, Namespace};
use teseladb_meta::collection_types::{CollectionKind, Granularity};

use super::Backend;
use super::kinds::{
    EXPIRE, FIXED_BUCKETING, GRANULARITY, MAX_BUCKET_SPAN, MAX_SPAN, PIPELINE, ROUNDING,
    TIMESERIES, VIEW_ON, bad, bounded, checked_expire, integral, invalid, kind_of,
};
use crate::error::{BAD_VALUE, CommandError, IDL_FAILED_TO_PARSE, IDL_UNKNOWN_FIELD, UNAUTHORIZED};
use crate::types::{wrong_type, wrong_types};

/// The fields of `timeseries` that `collMod` takes.
const TIMESERIES_FIELDS: [&str; 3] = [GRANULARITY, MAX_SPAN, ROUNDING];
/// The numeric types of the spans of `collMod.timeseries`, as its errors name them.
const NUMBER: [&str; 4] = ["long", "int", "decimal", "double"];
/// The value of `expireAfterSeconds` that turns the expiry off.
const OFF: &str = "off";
/// The field of `collMod` that changes one index.
const INDEX: &str = "index";

/// Refuses a `collMod` that changes `timeseries` with anything else (`changes`: the fields of the
/// command after its name).
pub fn check_combined(changes: &Document) -> Result<(), CommandError> {
    if changes.get(TIMESERIES).is_some() && changes.iter().count() > 1 {
        return Err(invalid(
            "Cannot combine timeseries option with other modification options in a single collMod command. Send separate collMod commands for timeseries and other options.",
        ));
    }
    Ok(())
}

/// The options of `c` after a `collMod` of its view definition or of its buckets (`changes`, with
/// `index` given or not), checked; `None` when it changes neither, and a refusal for what the kind
/// of `c` does not take.
pub fn definition<B: Backend + ?Sized>(
    backend: &mut B,
    ns: &Namespace,
    c: &CollectionEntry,
    changes: &Document,
    index_given: bool,
) -> Result<Option<Document>, CommandError> {
    let kind = kind_of(c)?;
    let time_series = matches!(kind, CollectionKind::TimeSeries(_));
    // Its type before what the collection is (measured on the reference router 9.0.4 on
    // 05-11-2026).
    if let Some(v) = changes.get(TIMESERIES).filter(|v| !matches!(v, Value::Document(_))) {
        return Err(wrong_type("collMod.timeseries", v, "object"));
    }
    // With authorization, a view's definition changes whole (measured the same day).
    let one = changes.get(VIEW_ON).is_some() != changes.get(PIPELINE).is_some();
    if one && backend.privileges().is_some() {
        return Err(invalid(
            "Must specify both 'viewOn' and 'pipeline' when modifying a view and auth is enabled",
        ));
    }
    if changes.get(TIMESERIES).is_some() && !time_series {
        return Err(invalid(format!(
            "option only supported on a time-series collection: {TIMESERIES}"
        )));
    }
    let stored = Document::from(RawDoc::from_bytes(&c.options)?);
    if let CollectionKind::View { .. } = kind {
        let other = changes.iter().map(|(k, _)| k).find(|k| ![VIEW_ON, PIPELINE].contains(k));
        if let Some(k) = other.or(index_given.then_some(INDEX)) {
            return Err(invalid(format!("option not supported on a view: {k}")));
        }
        let view = view(&stored, changes)?;
        super::kinds::check_view_definition(backend, ns, &view)?;
        return Ok(Some(view));
    }
    for k in [PIPELINE, VIEW_ON] {
        if changes.get(k).is_some() {
            return Err(invalid(format!("option only supported on a view: {k}")));
        }
    }
    // Checked above: a `timeseries` comes only for a time series.
    let (Some(asked), CollectionKind::TimeSeries(ts)) = (changes.get(TIMESERIES), kind) else {
        return Ok(None);
    };
    let Value::Document(asked) = asked else {
        return Err(wrong_type("collMod.timeseries", asked, "object"));
    };
    let old = Buckets::of(ts.granularity, ts.bucket_max_span_seconds, ts.bucket_rounding_seconds);
    let new = buckets(&old, asked)?;
    if new == old {
        return Ok(Some(stored));
    }
    let mut out = Document::new().with(super::kinds::TIME_FIELD, ts.time_field);
    if let Some(m) = ts.meta_field {
        out.push(super::kinds::META_FIELD, m);
    }
    match new.granularity {
        Some(g) => out.push(GRANULARITY, g.name()),
        None => out.push(ROUNDING, span(new.rounding)),
    }
    out.push(MAX_SPAN, span(new.span));
    out.push(FIXED_BUCKETING, false);
    let mut options = stored;
    options.insert(TIMESERIES, out);
    Ok(Some(options))
}

/// A view's options after `collMod` changes its `viewOn`, its `pipeline` or both.
fn view(stored: &Document, changes: &Document) -> Result<Document, CommandError> {
    let mut out = stored.clone();
    if let Some(v) = changes.get(VIEW_ON) {
        let Value::String(on) = v else { return Err(wrong_type("collMod.viewOn", v, "string")) };
        if on.is_empty() {
            return Err(bad("'viewOn' cannot be empty"));
        }
        out.insert(VIEW_ON, on.as_str());
    }
    if let Some(v) = changes.get(PIPELINE) {
        let Value::Array(stages) = v else {
            return Err(wrong_type("collMod.pipeline", v, "array"));
        };
        if let Some((i, s)) =
            stages.iter().enumerate().find(|(_, s)| !matches!(s, Value::Document(_)))
        {
            return Err(wrong_type(&format!("collMod.pipeline.{i}"), s, "object"));
        }
        out.insert(PIPELINE, v.clone());
    }
    Ok(out)
}

/// How a time series lays out its buckets: a granularity, or a span and rounding of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Buckets {
    granularity: Option<Granularity>,
    span: i64,
    rounding: i64,
}

impl Buckets {
    fn of(granularity: Option<Granularity>, span: i64, rounding: Option<i64>) -> Buckets {
        let rounding = match (rounding, granularity) {
            (Some(r), _) => r,
            (None, Some(g)) => super::timeseries::rounding_of(g),
            (None, None) => span,
        };
        Buckets { granularity, span, rounding }
    }
}

/// The buckets `asked` of a time series with `old`: a granularity never goes down and the span and
/// rounding never shrink.
fn buckets(old: &Buckets, asked: &Document) -> Result<Buckets, CommandError> {
    if let Some((k, _)) = asked.iter().find(|(k, _)| !TIMESERIES_FIELDS.contains(k)) {
        return Err(CommandError::new(
            IDL_UNKNOWN_FIELD,
            format!("BSON field 'collMod.timeseries.{k}' is an unknown field."),
        ));
    }
    let granularity = match asked.get(GRANULARITY) {
        None | Some(Value::Null) => None,
        Some(Value::String(g)) => Some(Granularity::of(g).ok_or_else(|| {
            bad(format!(
                "Enumeration value '{g}' for field 'collMod.timeseries.granularity' is not a valid value."
            ))
        })?),
        Some(v) => return Err(wrong_type("collMod.timeseries.granularity", v, "string")),
    };
    let number = |f: &str| -> Result<Option<i64>, CommandError> {
        let Some(v) = asked.get(f) else { return Ok(None) };
        let n = integral(v)
            .ok_or_else(|| wrong_types(&format!("collMod.timeseries.{f}"), v, &NUMBER))?;
        bounded(f, n, 1, MAX_BUCKET_SPAN, true)?;
        // Within a year of seconds: the bound above.
        Ok(Some(n as i64))
    };
    let (span, rounding) = (number(MAX_SPAN)?, number(ROUNDING)?);
    let new = match granularity {
        Some(g) => {
            if rounding.is_some() {
                return Err(invalid(
                    "Timeseries 'bucketRoundingSeconds' is not configurable alongside the granularity parameter",
                ));
            }
            if span.is_some_and(|s| s != g.max_span_seconds()) {
                return Err(invalid(
                    "Timeseries 'bucketMaxSpanSeconds' is not configurable to a value other than the default for the provided granularity",
                ));
            }
            if old.granularity.is_some_and(|o| o.max_span_seconds() > g.max_span_seconds()) {
                return Err(invalid(
                    "Invalid transition for timeseries.granularity. Can only transition from 'seconds' to 'minutes' or 'minutes' to 'hours'.",
                ));
            }
            Buckets::of(Some(g), g.max_span_seconds(), None)
        }
        None => match (span, rounding) {
            (None, None) => return Ok(*old),
            (Some(s), Some(r)) if s == r => Buckets::of(None, s, Some(r)),
            (Some(_), Some(_)) => {
                return Err(invalid(
                    "Timeseries 'bucketRoundingSeconds' needs to be equal to 'bucketMaxSpanSeconds'",
                ));
            }
            _ => {
                return Err(invalid(
                    "Timeseries 'bucketMaxSpanSeconds' and 'bucketRoundingSeconds' need to be set alongside each other",
                ));
            }
        },
    };
    if new.span < old.span {
        return Err(invalid(
            "Timeseries 'bucketMaxSpanSeconds' needs to be equal or greater to transition",
        ));
    }
    if new.rounding < old.rounding {
        return Err(invalid(
            "Timeseries 'bucketRoundingSeconds' needs to be equal or greater to transition",
        ));
    }
    Ok(new)
}

/// A bucket span, at most a year in seconds: the bound checked before.
fn span(n: i64) -> i32 {
    n as i32
}

/// The options of `c` after `collMod` sets its `expireAfterSeconds` to `v` at `now_secs`: off with
/// `"off"`, before `timeseries` in a time series and in its place or last in a clustered
/// collection.
pub fn expiry(
    c: &CollectionEntry,
    mut options: Document,
    v: &Value,
    now_secs: i64,
) -> Result<Document, CommandError> {
    let time_series = match kind_of(c)? {
        CollectionKind::TimeSeries(_) => true,
        CollectionKind::Clustered { .. } => false,
        _ => {
            return Err(invalid(
                "'expireAfterSeconds' option is only supported on collections clustered by _id",
            ));
        }
    };
    let seconds = match v {
        Value::String(s) if s == OFF => None,
        Value::String(s) => {
            return Err(invalid(format!(
                "Invalid string value for the 'clusteredIndex::expireAfterSeconds' option. Got: '{s}'. Accepted value is '{OFF}'"
            )));
        }
        v => {
            let n = integral(v)
                .ok_or_else(|| wrong_types("collMod.expireAfterSeconds", v, &["string", "long"]))?;
            checked_expire(Some(n), "", now_secs)?
        }
    };
    let Some(seconds) = seconds else {
        options.remove(EXPIRE);
        return Ok(options);
    };
    if options.get(EXPIRE).is_some() || !time_series {
        options.insert(EXPIRE, seconds);
        return Ok(options);
    }
    let mut out = Document::new().with(EXPIRE, seconds);
    for (k, v) in options.iter() {
        out.push(k, v.clone());
    }
    Ok(out)
}

/// The option of `collMod` with the archive rule (025 FR-060).
pub const ARCHIVE: &str = "archive";
const ARCHIVE_FIELD: &str = "field";
const ARCHIVE_AFTER: &str = "afterSeconds";
const ARCHIVE_RELEASE: &str = "release";
const ARCHIVE_PURGE: &str = "purge";
const ARCHIVE_FIELDS: [&str; 4] = [ARCHIVE_FIELD, ARCHIVE_AFTER, ARCHIVE_RELEASE, ARCHIVE_PURGE];
/// What `listCollections` and `collStats` show of a manifest.
const ARCHIVE_FILES: &str = "files";
const ARCHIVE_ROWS: &str = "rows";
const ARCHIVE_BYTES: &str = "bytes";
/// The refusal while some node has no `--archive-url`.
const ARCHIVE_NOT_READY: &str = "the archive needs --archive-url on every node of the cluster";
/// The refusal of another field while the manifest has entries.
pub const ARCHIVE_OTHER_FIELD: &str =
    "the archive rule cannot take another field while its manifest has entries";
/// The refusal of a TTL or unique index on a collection whose rule releases.
const ARCHIVE_RELEASED_INDEX: &str =
    "a TTL or unique index is not supported on a collection whose archive rule releases";

/// The catalog record of `collMod`'s `archive` option `asked` on collection `c` (025 FR-060,
/// contract `archive.md`): a rule, `null` to take it away, or `{purge: true}` to take it away and
/// delete the objects of a manifest with no released entry. `others`: whether the command changes
/// anything else, which is refused (the record is one write of its own).
pub fn archive_rule<B: Backend + ?Sized>(
    backend: &mut B,
    c: &CollectionEntry,
    asked: &Value,
    others: bool,
) -> Result<CatalogCommand, CommandError> {
    let asked = match asked {
        Value::Null => None,
        Value::Document(d) => Some(d),
        v => return Err(wrong_type("collMod.archive", v, "object")),
    };
    if let Some((k, _)) = asked.and_then(|d| d.iter().find(|(k, _)| !ARCHIVE_FIELDS.contains(k))) {
        return Err(CommandError::new(
            IDL_UNKNOWN_FIELD,
            format!("BSON field 'collMod.archive.{k}' is an unknown field."),
        ));
    }
    if others {
        return Err(invalid(
            "Cannot combine the archive option with other modification options in a single collMod command",
        ));
    }
    let kind = kind_of(c)?;
    match kind {
        CollectionKind::View { .. } => {
            return Err(invalid(format!("option not supported on a view: {ARCHIVE}")));
        }
        CollectionKind::Capped { .. } => {
            return Err(invalid("the archive rule is not supported on a capped collection"));
        }
        _ => {}
    }
    let setting = asked.is_some_and(|d| d.iter().any(|(k, _)| k != ARCHIVE_PURGE));
    archive_allowed(backend, setting)?;
    let state = backend.archive_state(c.id);
    let Some(asked) = asked.filter(|d| d.iter().any(|(k, _)| k != ARCHIVE_PURGE)) else {
        let purge = asked
            .and_then(|d| d.get(ARCHIVE_PURGE))
            .is_some_and(|v| crate::types::truthy(v) == Some(true));
        if purge && state.as_ref().is_some_and(|s| s.has_released()) {
            return Err(invalid(
                "released archive entries cannot be taken back: drop the collection to delete them",
            ));
        }
        return Ok(CatalogCommand::SetArchiveRule { collection: c.id, rule: None, purge });
    };
    if asked.get(ARCHIVE_PURGE).is_some() {
        return Err(invalid(
            "purge only applies when the archive rule is taken away: {purge: true} alone",
        ));
    }
    let rule = parse_rule(asked, &kind)?;
    if state.as_ref().is_some_and(|s| !s.entries.is_empty() && s.field != rule.field) {
        return Err(invalid(ARCHIVE_OTHER_FIELD));
    }
    if rule.release {
        check_release(backend, c)?;
    }
    Ok(CatalogCommand::SetArchiveRule { collection: c.id, rule: Some(rule), purge: false })
}

/// What the cluster and the tenant must allow before an archive rule changes, whatever the
/// collection: the tenant's `archiveEnabled` (FR-079), `--archive-url` on every node (FR-060)
/// and, when a rule is set (`setting`), an archive key the nodes can share.
fn archive_allowed<B: Backend + ?Sized>(
    backend: &mut B,
    setting: bool,
) -> Result<(), CommandError> {
    let tenant = backend.tenant();
    if tenant != teseladb_meta::tenants::DEFAULT_TENANT
        && !backend.tenant_state(tenant).is_some_and(|s| s.limits.archive_enabled)
    {
        return Err(CommandError::new(UNAUTHORIZED, "the archive is not enabled for this tenant"));
    }
    if !backend.archive_ready() {
        return Err(invalid(ARCHIVE_NOT_READY));
    }
    if setting && let Some(why) = backend.archive_keys_unshared() {
        return Err(invalid(why));
    }
    Ok(())
}

/// The rule of `create`'s `archive` option `given`, as `listCollections` shows it, so that the
/// reference restore tool, which gives `create` every option a dump listed, restores it (025
/// FR-068): the manifest's `files`, `rows` and `bytes` are what the dumped cluster held and are
/// left out; without a rule (a manifest kept after its rule was taken away) there is nothing to
/// set. Checked before the collection is created, so a cluster that cannot take the rule
/// creates nothing; `purge` has no meaning on a new collection and is an unknown field here.
///
/// # Errors
///
/// What `collMod` gives for the same rule where the cluster or the tenant cannot take it, and
/// `IDL_UNKNOWN_FIELD` or a type error for a document that is not a listed rule.
pub fn create_archive<B: Backend + ?Sized>(
    backend: &mut B,
    given: Value,
) -> Result<Option<Value>, CommandError> {
    let listed = match given {
        Value::Null => return Ok(None),
        Value::Document(d) => d,
        v => return Err(wrong_type("create.archive", &v, "object")),
    };
    let mut rule = Document::new();
    for (k, v) in listed.iter() {
        match k {
            ARCHIVE_FILES | ARCHIVE_ROWS | ARCHIVE_BYTES => {}
            ARCHIVE_FIELD | ARCHIVE_AFTER | ARCHIVE_RELEASE => rule.push(k, v.clone()),
            _ => {
                return Err(CommandError::new(
                    IDL_UNKNOWN_FIELD,
                    format!("BSON field 'create.archive.{k}' is an unknown field."),
                ));
            }
        }
    }
    if rule.is_empty() {
        return Ok(None);
    }
    archive_allowed(backend, true)?;
    Ok(Some(Value::Document(rule)))
}

/// Checks `create`'s archive `rule` (as [`create_archive`] gave it) against the kind of the
/// collection about to be created, as `collMod` checks it once the collection exists (025 lane
/// R47): a view, a capped collection or a rule `collMod` refuses creates nothing, instead of a
/// collection left without the rule the command failed to set.
///
/// # Errors
///
/// What `collMod` gives for the same rule on a collection of that kind.
pub fn check_create_rule(kind: &CollectionKind, rule: &Value) -> Result<(), CommandError> {
    match kind {
        CollectionKind::View { .. } => {
            return Err(invalid(format!("option not supported on a view: {ARCHIVE}")));
        }
        CollectionKind::Capped { .. } => {
            return Err(invalid("the archive rule is not supported on a capped collection"));
        }
        _ => {}
    }
    let Value::Document(d) = rule else {
        return Err(wrong_type("create.archive", rule, "object"));
    };
    parse_rule(d, kind).map(|_| ())
}

/// The rule `asked` names, with the `timeField` of a time series as its field.
fn parse_rule(asked: &Document, kind: &CollectionKind) -> Result<ArchiveRule, CommandError> {
    let missing = |f: &str| {
        CommandError::new(
            IDL_FAILED_TO_PARSE,
            format!("BSON field 'collMod.archive.{f}' is missing but a required field"),
        )
    };
    let named = match asked.get(ARCHIVE_FIELD) {
        None => None,
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        Some(Value::String(_)) => return Err(bad("'collMod.archive.field' cannot be empty")),
        Some(v) => return Err(wrong_type("collMod.archive.field", v, "string")),
    };
    let field = match (kind, named) {
        (CollectionKind::TimeSeries(ts), Some(f)) if f != ts.time_field => {
            return Err(invalid(format!(
                "the archive rule of a time-series collection reads its timeField '{}'",
                ts.time_field
            )));
        }
        (CollectionKind::TimeSeries(ts), _) => ts.time_field.clone(),
        (_, Some(f)) => f,
        (_, None) => return Err(missing(ARCHIVE_FIELD)),
    };
    let after = asked.get(ARCHIVE_AFTER).ok_or_else(|| missing(ARCHIVE_AFTER))?;
    let n = integral(after)
        .ok_or_else(|| wrong_types("collMod.archive.afterSeconds", after, &NUMBER))?;
    if n < 0 {
        return Err(bad(format!(
            "BSON field 'collMod.archive.afterSeconds' value must be >= 0, actual value '{n}'"
        )));
    }
    let release = match asked.get(ARCHIVE_RELEASE) {
        None => false,
        Some(Value::Boolean(b)) => *b,
        Some(v) => return Err(wrong_type("collMod.archive.release", v, "bool")),
    };
    let after_seconds = u64::try_from(n).unwrap_or(u64::MAX);
    Ok(ArchiveRule { field, after_seconds, release })
}

/// What `release` asks of collection `c`: the latest feature compatibility version, no TTL index
/// and no unique index besides `_id` (its uniqueness would cover only what stays local).
fn check_release<B: Backend + ?Sized>(
    backend: &mut B,
    c: &CollectionEntry,
) -> Result<(), CommandError> {
    let version = super::fcv::version_of(&backend.cluster_parameters()?);
    if version != super::fcv::VERSIONS[0] {
        return Err(invalid(
            "an archive rule with release needs the latest featureCompatibilityVersion",
        ));
    }
    let options = Document::from(RawDoc::from_bytes(&c.options)?);
    let specs = backend
        .indexes(c.id)?
        .into_iter()
        .map(|i| RawDoc::from_bytes(&i.spec).map(Document::from))
        .collect::<Result<Vec<_>, _>>()?;
    if options.get(EXPIRE).is_some() || specs.iter().any(|s| s.get(EXPIRE).is_some()) {
        return Err(invalid(
            "an archive rule with release is not supported on a collection with a TTL index",
        ));
    }
    if specs.iter().any(|s| s.get("unique").and_then(crate::types::truthy) == Some(true)) {
        return Err(invalid(
            "an archive rule with release needs a collection without unique indexes besides _id",
        ));
    }
    Ok(())
}

/// Refuses index specifications `specs` on collection `c` whose archive rule releases: a TTL
/// index would delete what is archived, and a unique one would cover only what stays local.
pub fn check_released_indexes<B: Backend + ?Sized>(
    backend: &mut B,
    c: &CollectionEntry,
    specs: &[Document],
) -> Result<(), CommandError> {
    let releases = backend.archive_state(c.id).and_then(|s| s.rule).is_some_and(|r| r.release);
    let refused = |s: &Document| {
        s.get(EXPIRE).is_some() || s.get("unique").and_then(crate::types::truthy) == Some(true)
    };
    match releases && specs.iter().any(refused) {
        true => Err(invalid(ARCHIVE_RELEASED_INDEX)),
        false => Ok(()),
    }
}

/// What `listCollections` and `collStats` show of collection `id`'s archive: its rule, if set,
/// and the files, rows and bytes of its manifest; none without archive.
pub fn archive_doc<B: Backend + ?Sized>(backend: &mut B, id: u32) -> Option<Document> {
    let s = backend.archive_state(id)?;
    let mut d = Document::new();
    if let Some(r) = &s.rule {
        d.push(ARCHIVE_FIELD, r.field.as_str());
        d.push(ARCHIVE_AFTER, i64::try_from(r.after_seconds).unwrap_or(i64::MAX));
        d.push(ARCHIVE_RELEASE, r.release);
    }
    let count = |n: u64| i64::try_from(n).unwrap_or(i64::MAX);
    Some(
        d.with(ARCHIVE_FILES, count(s.files()))
            .with(ARCHIVE_ROWS, count(s.rows()))
            .with(ARCHIVE_BYTES, count(s.bytes())),
    )
}

/// The field of `collMod` that resizes a capped collection.
pub const CAPPED_SIZE: &str = "cappedSize";
/// The field of `collMod` that changes a capped collection's most documents.
pub const CAPPED_MAX: &str = "cappedMax";
/// The types of `cappedSize` and `cappedMax`, in the reference server's order.
const CAPPED_LIMIT_TYPES: [&str; 4] = ["double", "decimal", "int", "long"];
/// The largest `cappedSize`: 1 PiB.
const MAX_CAPPED_SIZE: i128 = 1 << 50;
/// The bound `cappedMax` stays under.
const CAPPED_MAX_BOUND: i128 = 1 << 31;
/// What a `cappedMax` of zero or less is kept as: no most.
const NO_CAPPED_MAX: i64 = i32::MAX as i64;

/// The new limits a `collMod` gives a capped collection (015 FR-003).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CappedLimits {
    size: Option<i64>,
    max: Option<i64>,
}

/// Takes `cappedSize` and `cappedMax` out of `changes`, checked as the reference router 9.0.4
/// checks them before it looks at the collection (measured on 05-11-2026): numbers, a size from 1
/// to 1 PiB (a `double` truncated, a `decimal` rounded half to even) and a most under 2^31, where
/// zero or less means none.
pub fn capped_limits(changes: &mut Document) -> Result<Option<CappedLimits>, CommandError> {
    let mut limits = CappedLimits::default();
    for field in [CAPPED_SIZE, CAPPED_MAX] {
        let Some(v) = changes.remove(field) else { continue };
        let numeric = matches!(
            v,
            Value::Int32(_) | Value::Int64(_) | Value::Double(_) | Value::Decimal128(_)
        );
        let n = super::kinds::integral(&v)
            .filter(|_| numeric)
            .ok_or_else(|| wrong_types(&format!("collMod.{field}"), &v, &CAPPED_LIMIT_TYPES))?;
        let refused = |rule: &str| {
            CommandError::new(
                BAD_VALUE,
                format!("BSON field '{field}' value must be {rule}, actual value '{n}'"),
            )
        };
        if field == CAPPED_SIZE {
            if n < 1 {
                return Err(refused(">= 1"));
            }
            if n > MAX_CAPPED_SIZE {
                return Err(refused(&format!("<= {MAX_CAPPED_SIZE}")));
            }
            limits.size = Some(n as i64);
        } else {
            if n >= CAPPED_MAX_BOUND {
                return Err(refused(&format!("< {CAPPED_MAX_BOUND}")));
            }
            limits.max = Some(if n <= 0 { NO_CAPPED_MAX } else { n as i64 });
        }
    }
    Ok((limits != CappedLimits::default()).then_some(limits))
}

/// Options `options` of collection `c` with the new limits of a `collMod`: the collection must be
/// capped (72 «Collection must be capped.», measured).
pub fn resize(
    c: &CollectionEntry,
    options: &mut Document,
    limits: CappedLimits,
) -> Result<(), CommandError> {
    if !matches!(kind_of(c)?, CollectionKind::Capped { .. }) {
        return Err(invalid("Collection must be capped."));
    }
    if let Some(size) = limits.size {
        options.insert(super::kinds::CAPPED_SIZE_OPTION, size);
    }
    if let Some(max) = limits.max {
        options.insert(super::kinds::CAPPED_MAX_OPTION, max);
    }
    Ok(())
}
