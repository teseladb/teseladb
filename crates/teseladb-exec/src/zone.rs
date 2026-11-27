//! Whether a data block may hold a document a filter accepts, from the block's zone map (004
//! FR-039): the storage passes over the blocks this rules out without reading them.
//!
//! A zone gives, for a top-level field, the lowest and the highest value of the block in
//! the reference server's order across types, arrays left out, or each of its values when they
//! are few: an equality then rules the block out when its value is none of them, inside their
//! interval too. A block is ruled out only by predicates whose
//! documents always hold the field with a value in that order:
//!
//! - `$eq`, `$gt`, `$gte`, `$lt`, `$lte` and `$in` of values on a top-level field, when the value
//!   is not `null`, `undefined`, `MinKey`, `MaxKey`, a regular expression or an array (each of
//!   those also matches documents without the field, or values the bounds do not order);
//! - the conjunctions of a field's predicates and of the filter, when one of them rules it out;
//! - `$or`, when every branch rules it out; `$alwaysFalse`.
//!
//! Under a collation, a string, a symbol and a document or array literal are left out: the zone
//! orders strings by their bytes. Anything else may match.
//!
//! A scan asks about every block of its interval, hundreds of them, so the filter is read once
//! into a [`ZoneFilter`], with each literal already encoded as the zones keep their values: read
//! from the expression at every block, encoding the literals took 3 % of a node's CPU (002 run
//! m1p).

use teseladb_bson::RawValue;
use teseladb_keys::zone::{Bounds, Zones};
use teseladb_keys::{Direction, TypeBits, encode_value};
use teseladb_mql::{CmpOp, Expr, InItem, Pred};

/// Whether a block whose zones are `zones` may hold a document `filter` accepts; `collated`:
/// the filter compares strings under a collation.
pub fn block_may_match(filter: &Expr, collated: bool, zones: &dyn Zones) -> bool {
    ZoneFilter::new(filter, collated).may_match(zones)
}

/// What of a filter the zones of a block can decide, its literals encoded once.
#[derive(Debug)]
pub struct ZoneFilter(Node);

/// A filter's expression, as the zones see it.
#[derive(Debug)]
enum Node {
    /// A conjunction: ruled out when one of its parts is.
    Each(Vec<Node>),
    /// A disjunction with a branch at least: ruled out when every branch is.
    Either(Vec<Node>),
    /// `$alwaysFalse`: always ruled out.
    Never,
    /// A predicate on a top-level field.
    Field(Box<str>, Test),
    /// What the zones do not decide: never ruled out.
    Open,
}

/// A predicate on one field, as the zones see it.
#[derive(Debug)]
enum Test {
    /// A conjunction: ruled out when one of its parts is.
    Each(Vec<Test>),
    /// Equal to this encoded literal.
    Equal(Vec<u8>),
    /// On one side of this encoded literal.
    Compare(CmpOp, Vec<u8>),
    /// Equal to one of these encoded literals, one at least.
    Among(Vec<Vec<u8>>),
    /// What the zones do not decide.
    Open,
}

impl ZoneFilter {
    /// `filter` as the zones see it; `collated`: it compares strings under a collation.
    #[must_use]
    pub fn new(filter: &Expr, collated: bool) -> ZoneFilter {
        ZoneFilter(node(filter, collated))
    }

    /// Whether a block whose zones are `zones` may hold a document the filter accepts.
    #[must_use]
    pub fn may_match(&self, zones: &dyn Zones) -> bool {
        !rules_out(&self.0, zones)
    }
}

fn node(e: &Expr, collated: bool) -> Node {
    match e {
        Expr::And(items) => Node::Each(items.iter().map(|e| node(e, collated)).collect()),
        Expr::Or(items) if items.is_empty() => Node::Open,
        Expr::Or(items) => Node::Either(items.iter().map(|e| node(e, collated)).collect()),
        Expr::False => Node::Never,
        Expr::Field { path, pred } if !path.contains('.') => {
            Node::Field(path.as_str().into(), test(pred, collated))
        }
        Expr::Field { .. }
        | Expr::Nor(_)
        | Expr::Expr(_)
        | Expr::Where(_)
        | Expr::Text(_)
        | Expr::JsonSchema(_)
        | Expr::SampleRate(_)
        | Expr::True => Node::Open,
    }
}

fn test(p: &Pred, collated: bool) -> Test {
    match p {
        Pred::And(preds) => Test::Each(preds.iter().map(|p| test(p, collated)).collect()),
        Pred::Eq(v) => literal(v.get(), collated).map_or(Test::Open, Test::Equal),
        Pred::Cmp(op, v) => {
            literal(v.get(), collated).map_or(Test::Open, |x| Test::Compare(*op, x))
        }
        // A regular expression, or a value the zones do not order, may match any block; so
        // does an empty list, which the filter itself decides.
        Pred::In(items) if !items.is_empty() => items
            .iter()
            .map(|i| match i {
                InItem::Value(v) => literal(v.get(), collated),
                InItem::Regex(_) => None,
            })
            .collect::<Option<Vec<_>>>()
            .map_or(Test::Open, Test::Among),
        _ => Test::Open,
    }
}

fn rules_out(n: &Node, zones: &dyn Zones) -> bool {
    match n {
        Node::Each(parts) => parts.iter().any(|n| rules_out(n, zones)),
        Node::Either(branches) => branches.iter().all(|n| rules_out(n, zones)),
        Node::Never => true,
        Node::Field(path, test) => test_rules_out(test, zones.field(path)),
        Node::Open => false,
    }
}

fn test_rules_out(t: &Test, b: Bounds<'_>) -> bool {
    match t {
        Test::Each(parts) => parts.iter().any(|t| test_rules_out(t, b)),
        Test::Equal(x) => !b.may_hold(x),
        Test::Compare(op, x) => match (b, b.span()) {
            (Bounds::Absent, _) => true,
            (_, Some((min, max))) => match op {
                CmpOp::Gt => max <= x.as_slice(),
                CmpOp::Gte => max < x.as_slice(),
                CmpOp::Lt => min >= x.as_slice(),
                CmpOp::Lte => min > x.as_slice(),
            },
            (_, None) => false,
        },
        Test::Among(values) => values.iter().all(|x| !b.may_hold(x)),
        Test::Open => false,
    }
}

/// The encoding of a literal the zones can compare with, if it is one.
fn literal(v: RawValue<'_>, collated: bool) -> Option<Vec<u8>> {
    let usable = match v {
        RawValue::Null
        | RawValue::Undefined
        | RawValue::MinKey
        | RawValue::MaxKey
        | RawValue::Regex { .. }
        | RawValue::Array(_) => false,
        RawValue::String(_)
        | RawValue::Symbol(_)
        | RawValue::Document(_)
        | RawValue::DbPointer { .. }
        | RawValue::JavaScriptWithScope { .. } => !collated,
        _ => true,
    };
    usable.then(|| {
        let mut out = Vec::new();
        encode_value(&mut out, v, Direction::Ascending, &mut TypeBits::default());
        out
    })
}
