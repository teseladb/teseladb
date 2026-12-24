//! Translated from utils/adt/like_support.c of the reference (see NOTICE): what part of the rows a pattern keeps, and the
//! limits of an index that a pattern gives.

use std::cmp::Ordering;

use teseladb_rel_core::ids::{pg_operator as op, pg_opfamily, pg_type};
use teseladb_rel_core::{Datum, FnCall, Oid, Session, SqlError, SqlResult, functions, states};
use teseladb_rel_nodes::{Const, Node, OpExpr};
use teseladb_rel_types::collation;
use teseladb_rel_types::regexp_fns;

use super::generic::histogram_sample;
use super::scalar::{
    Bound, Comparison, ineq_histogram_selectivity, mcv_selectivity_of, var_eq_const,
};
use super::variable::{Restriction, VariableStats, get_restriction_variable};
use super::{EstimateArgs, clamp_probability, estimate};
use crate::info::Planner;
use crate::util::catalog::{negator, opcode};
use crate::util::expr::expr_type;
use crate::util::make::constant;
use crate::util::opfamily::op_in_family;

/// What a pattern keeps when nothing is known.
const DEFAULT_MATCH_SEL: f64 = 0.005;
/// What each character of a pattern keeps.
const FIXED_CHAR_SEL: f64 = 0.20;
/// What a set of characters keeps.
const CHAR_RANGE_SEL: f64 = 0.25;
/// What any character keeps, which says that there is one.
const ANY_CHAR_SEL: f64 = 0.9;
/// What the repetition of anything gives back.
const FULL_WILDCARD_SEL: f64 = 5.0;
/// What the repetition of a part gives back.
const PARTIAL_WILDCARD_SEL: f64 = 2.0;

/// The kinds of patterns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pattern {
    /// `LIKE`.
    Like,
    /// `ILIKE`.
    LikeNoCase,
    /// `~`.
    Regex,
    /// `~*`.
    RegexNoCase,
    /// `^@`.
    Prefix,
}

/// The kind of pattern of a function, by its support function.
pub fn of_support(support: Oid) -> Option<Pattern> {
    Some(match support {
        functions::F_TEXTLIKE_SUPPORT => Pattern::Like,
        functions::F_TEXTICLIKE_SUPPORT => Pattern::LikeNoCase,
        functions::F_TEXTREGEXEQ_SUPPORT => Pattern::Regex,
        functions::F_TEXTICREGEXEQ_SUPPORT => Pattern::RegexNoCase,
        functions::F_TEXT_STARTS_WITH_SUPPORT => Pattern::Prefix,
        _ => return None,
    })
}

/// `patternsel`: the functions `likesel`, `regexeqsel` and the others of a comparison with a value.
pub fn keeps(
    s: &mut Session,
    call: &mut FnCall<'_>,
    kind: Pattern,
    negate: bool,
) -> SqlResult<Option<Datum>> {
    estimate(s, call, |p, e| {
        let operator = if negate { negator(p.s, e.operator)? } else { e.operator };
        if !operator.is_valid() {
            let message = "patternsel called for operator without a negator";
            return Err(SqlError::internal(message));
        }
        let function = opcode(p.s, operator)?;
        selectivity(p, e, function, kind, negate)
    })
}

/// `patternjoinsel` of the operators that match.
pub fn matches(_: &mut Session, _: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    Ok(Some(Datum::Float8(DEFAULT_MATCH_SEL)))
}

/// `patternjoinsel` of the operators that do not.
pub fn does_not_match(_: &mut Session, _: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    Ok(Some(Datum::Float8(1.0 - DEFAULT_MATCH_SEL)))
}

/// What the support function of a call answers to `SupportRequestSelectivity`.
pub fn function_selectivity(
    p: &mut Planner<'_>,
    e: &EstimateArgs,
    function: Oid,
    kind: Pattern,
    is_join: bool,
) -> SqlResult<f64> {
    if is_join { Ok(DEFAULT_MATCH_SEL) } else { selectivity(p, e, function, kind, false) }
}

/// The operators of a type, and the type of what they compare with it.
#[derive(Clone, Copy, Debug)]
struct Operators {
    equal: Oid,
    less: Oid,
    greater_equal: Oid,
    prefix: Oid,
    value_type: Oid,
    /// Whether their order depends on the collation.
    collates: bool,
}

const fn oid(id: i32) -> Oid {
    Oid(id as u32)
}

/// The usual operators of a type.
fn operators_of(of: Oid) -> Option<Operators> {
    let (equal, less, greater_equal, value_type) = match of {
        pg_type::TEXTOID => (
            op::TEXT_EQUAL_OPERATOR,
            op::TEXT_LESS_OPERATOR,
            op::TEXT_GREATER_EQUAL_OPERATOR,
            pg_type::TEXTOID,
        ),
        pg_type::NAMEOID => (
            op::NAME_EQUAL_TEXT_OPERATOR,
            op::NAME_LESS_TEXT_OPERATOR,
            op::NAME_GREATER_EQUAL_TEXT_OPERATOR,
            pg_type::TEXTOID,
        ),
        pg_type::BPCHAROID => (
            op::BPCHAR_EQUAL_OPERATOR,
            op::BPCHAR_LESS_OPERATOR,
            op::BPCHAR_GREATER_EQUAL_OPERATOR,
            pg_type::BPCHAROID,
        ),
        pg_type::BYTEAOID => (
            op::BYTEA_EQUAL_OPERATOR,
            op::BYTEA_LESS_OPERATOR,
            op::BYTEA_GREATER_EQUAL_OPERATOR,
            pg_type::BYTEAOID,
        ),
        _ => return None,
    };
    Some(Operators {
        equal: oid(equal),
        less: oid(less),
        greater_equal: oid(greater_equal),
        prefix: Oid::INVALID,
        value_type,
        collates: of != pg_type::BYTEAOID,
    })
}

/// The operators that an index of a family can answer.
fn operators_in(of: Oid, family: Oid) -> Option<Operators> {
    let usual = operators_of(of)?;
    let by_bytes = |less, greater_equal| Operators {
        less: oid(less),
        greater_equal: oid(greater_equal),
        collates: false,
        ..usual
    };
    let of_text =
        || by_bytes(op::TEXT_PATTERN_LESS_OPERATOR, op::TEXT_PATTERN_GREATER_EQUAL_OPERATOR);
    Some(match (of, family) {
        (pg_type::TEXTOID, pg_opfamily::TEXT_PATTERN_BTREE_FAM_OID) => of_text(),
        (pg_type::TEXTOID, pg_opfamily::TEXT_SPGIST_FAM_OID) => {
            Operators { prefix: oid(op::TEXT_PREFIX_OPERATOR), ..of_text() }
        }
        (pg_type::BPCHAROID, pg_opfamily::BPCHAR_PATTERN_BTREE_FAM_OID) => {
            by_bytes(op::BPCHAR_PATTERN_LESS_OPERATOR, op::BPCHAR_PATTERN_GREATER_EQUAL_OPERATOR)
        }
        _ => usual,
    })
}

/// `match_pattern_prefix`: the conditions of an index that the rows a pattern keeps meet. None if it gives no limits.
pub fn index_conditions(
    p: &mut Planner<'_>,
    kind: Pattern,
    (column, pattern): (&Node, &Node),
    collation: Oid,
    (family, index_collation): (Oid, Oid),
) -> SqlResult<Vec<Node>> {
    let Node::Const(pattern) = pattern else { return Ok(Vec::new()) };
    if pattern.constvalue.is_none() {
        return Ok(Vec::new());
    }
    let fixed = fixed_prefix(p.s, pattern, kind, collation)?;
    if fixed.extent == Extent::None {
        return Ok(Vec::new());
    }
    let column_type = expr_type(p.s, column)?;
    let Some(with) = operators_in(column_type, family) else { return Ok(Vec::new()) };
    let condition = |p: &mut Planner<'_>, operator, value: &[u8]| -> SqlResult<Node> {
        let value = prefix_const(p.s, with.value_type, value)?;
        Ok(OpExpr {
            opno: operator,
            opresulttype: pg_type::BOOLOID,
            inputcollid: index_collation,
            args: vec![column.clone(), value.into()],
            location: -1,
            ..OpExpr::default()
        }
        .into())
    };
    let deterministic = !collation.is_valid() || collation::locale(p.s, collation)?.deterministic;
    if fixed.extent == Extent::Whole {
        if !op_in_family(p.s, with.equal, family)?
            || (index_collation != collation && !deterministic)
        {
            return Ok(Vec::new());
        }
        return Ok(vec![condition(p, with.equal, &fixed.prefix)?]);
    }
    if !deterministic {
        return Ok(Vec::new());
    }
    if with.prefix.is_valid() && op_in_family(p.s, with.prefix, family)? {
        return Ok(vec![condition(p, with.prefix, &fixed.prefix)?]);
    }
    if with.collates && !collation::locale(p.s, index_collation)?.is_c() {
        return Ok(Vec::new());
    }
    if !op_in_family(p.s, with.greater_equal, family)? {
        return Ok(Vec::new());
    }
    let mut conditions = vec![condition(p, with.greater_equal, &fixed.prefix)?];
    if op_in_family(p.s, with.less, family)? {
        let less = opcode(p.s, with.less)?;
        let value_type = with.value_type;
        if let Some(above) = greater_string(p.s, &fixed.prefix, value_type, less, index_collation)?
        {
            conditions.push(condition(p, with.less, &above)?);
        }
    }
    Ok(conditions)
}

/// `patternsel_common`.
fn selectivity(
    p: &mut Planner<'_>,
    e: &EstimateArgs,
    function: Oid,
    kind: Pattern,
    negate: bool,
) -> SqlResult<f64> {
    let default = if negate { 1.0 - DEFAULT_MATCH_SEL } else { DEFAULT_MATCH_SEL };
    let found = get_restriction_variable(p, e.root, &e.args, e.var_relid)?;
    let Some(Restriction { vardata, other: Node::Const(pattern), varonleft: true }) = found else {
        return Ok(default);
    };
    let Some(value) = &pattern.constvalue else { return Ok(0.0) };
    // The patterns are texts even when the column is not.
    if pattern.consttype != pg_type::TEXTOID && pattern.consttype != pg_type::BYTEAOID {
        return Ok(default);
    }
    let Some(operators) = operators_of(vardata.vartype) else { return Ok(default) };
    let nulls = vardata.null_fraction()?;
    let fixed = fixed_prefix(p.s, &pattern, kind, e.collation)?;
    let with = Comparison { operator: operators.equal, collation: e.collation, varonleft: true };
    let result = if fixed.extent == Extent::Whole {
        var_eq_const(p, &vardata, with, Some(&Datum::from(fixed.prefix)), false)?
    } else {
        let sample = histogram_sample(p, &vardata, function, with, value)?;
        let mut guess = 0.0;
        if sample.needs_more() {
            let begins = match fixed.extent {
                Extent::Start => {
                    prefix_selectivity(p, &vardata, operators, e.collation, &fixed.prefix)?
                }
                _ => 1.0,
            };
            guess = begins * fixed.rest;
        }
        let (common, all_common) = mcv_selectivity_of(p, &vardata, function, with, value)?;
        sample.or_else(guess) * (1.0 - nulls - all_common) + common
    };
    Ok(clamp_probability(if negate { 1.0 - result - nulls } else { result }))
}

/// `prefix_selectivity`: the part of the rows of the histogram that start with a text.
fn prefix_selectivity(
    p: &mut Planner<'_>,
    vardata: &VariableStats,
    with: Operators,
    collation: Oid,
    prefix: &[u8],
) -> SqlResult<f64> {
    let from = Bound { operator: with.greater_equal, greater: true, or_equal: true, collation };
    let function = opcode(p.s, with.greater_equal)?;
    let value = Datum::from(prefix.to_vec());
    let of = (&value, with.value_type);
    let Some(mut selec) = ineq_histogram_selectivity(p, vardata, from, function, of)? else {
        return Ok(DEFAULT_MATCH_SEL);
    };
    let less = opcode(p.s, with.less)?;
    if let Some(above) = greater_string(p.s, prefix, with.value_type, less, collation)? {
        let to = Bound { operator: with.less, greater: false, or_equal: false, collation };
        let above = Datum::from(above);
        let of = (&above, with.value_type);
        let top = ineq_histogram_selectivity(p, vardata, to, less, of)?.unwrap_or(1.0);
        // The rows outside each limit are different ones.
        selec += top - 1.0;
    }
    // A histogram with wide bins can say less than the prefix alone keeps.
    let equal = Comparison { operator: with.equal, collation, varonleft: true };
    Ok(selec.max(var_eq_const(p, vardata, equal, Some(&value), false)?))
}

/// How much of a pattern its prefix is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Extent {
    /// There is none.
    None,
    /// What it starts with.
    Start,
    /// All of it: the pattern matches one text only.
    Whole,
}

/// What a pattern starts with.
#[derive(Clone, Debug, PartialEq)]
struct Fixed {
    extent: Extent,
    prefix: Vec<u8>,
    /// The part of the rows with the prefix that the rest keeps.
    rest: f64,
}

/// A prefix as a constant: `string_to_const`.
fn prefix_const(s: &mut Session, of: Oid, value: &[u8]) -> SqlResult<Const> {
    let collation = s.type_info(of)?.collation;
    constant(s, of, -1, collation, Some(Datum::from(value.to_vec())))
}

/// `pattern_fixed_prefix`.
fn fixed_prefix(
    s: &mut Session,
    pattern: &Const,
    kind: Pattern,
    collation: Oid,
) -> SqlResult<Fixed> {
    let Some(value) = &pattern.constvalue else {
        return Err(SqlError::internal("a null pattern has no prefix"));
    };
    let is_bytes = pattern.consttype == pg_type::BYTEAOID;
    match kind {
        Pattern::Like => Ok(like_prefix(value.as_bytes()?)),
        Pattern::LikeNoCase => {
            if is_bytes {
                return Err(without_bytes("case insensitive matching"));
            }
            let locale = collation::needed(s, collation, "ILIKE")?;
            Ok(like_prefix_no_case(value.as_str()?, |c| locale.is_cased(c.into())))
        }
        Pattern::Regex | Pattern::RegexNoCase => {
            if is_bytes {
                return Err(without_bytes("regular-expression matching"));
            }
            let text = value.as_str()?;
            let found = regexp_fns::fixed_prefix(s, text, kind == Pattern::RegexNoCase, collation)?;
            let rest = |length| regex_selectivity(s, text.as_bytes(), length);
            Ok(match found {
                None => Fixed { extent: Extent::None, prefix: Vec::new(), rest: rest(0)? },
                Some((prefix, true)) => {
                    Fixed { extent: Extent::Whole, prefix: prefix.into_bytes(), rest: 1.0 }
                }
                Some((prefix, false)) => {
                    let rest = rest(prefix.len())?;
                    Fixed { extent: Extent::Start, prefix: prefix.into_bytes(), rest }
                }
            })
        }
        Pattern::Prefix => {
            Ok(Fixed { extent: Extent::Start, prefix: value.as_bytes()?.to_vec(), rest: 1.0 })
        }
    }
}

fn without_bytes(what: &str) -> SqlError {
    let message = format!("{what} not supported on type bytea");
    SqlError::new(states::FEATURE_NOT_SUPPORTED, message)
}

fn like_fixed(prefix: Vec<u8>, rest: &[u8]) -> Fixed {
    let extent = match (rest.is_empty(), prefix.is_empty()) {
        (true, _) => Extent::Whole,
        (false, false) => Extent::Start,
        (false, true) => Extent::None,
    };
    Fixed { extent, prefix, rest: like_selectivity(rest) }
}

/// `like_fixed_prefix`.
fn like_prefix(pattern: &[u8]) -> Fixed {
    let mut prefix = Vec::with_capacity(pattern.len());
    let mut at = 0;
    while let Some(&c) = pattern.get(at) {
        let literal = match c {
            b'%' | b'_' => break,
            b'\\' => {
                at += 1;
                pattern.get(at)
            }
            _ => Some(&c),
        };
        let Some(&literal) = literal else { break };
        prefix.push(literal);
        at += 1;
    }
    like_fixed(prefix, &pattern[at..])
}

/// `like_fixed_prefix_ci`: a character with another case is not fixed.
fn like_prefix_no_case(pattern: &str, is_cased: impl Fn(char) -> bool) -> Fixed {
    let mut prefix = String::new();
    let mut rest = pattern;
    loop {
        let mut characters = rest.chars();
        let literal = match characters.next() {
            None | Some('%' | '_') => break,
            Some('\\') => {
                // What comes after the bar is no longer escaped in what remains.
                rest = characters.as_str();
                characters.next()
            }
            other => other,
        };
        let Some(literal) = literal.filter(|c| !is_cased(*c)) else { break };
        prefix.push(literal);
        rest = characters.as_str();
    }
    like_fixed(prefix.into_bytes(), rest.as_bytes())
}

/// `like_selectivity`: what a pattern of `LIKE` keeps, without its prefix.
fn like_selectivity(pattern: &[u8]) -> f64 {
    // What comes first says nothing if it is a wildcard.
    let start = pattern.iter().position(|c| !matches!(c, b'%' | b'_')).unwrap_or(pattern.len());
    let mut selec: f64 = 1.0;
    let mut rest = pattern[start..].iter();
    while let Some(c) = rest.next() {
        selec *= match c {
            b'%' => FULL_WILDCARD_SEL,
            b'_' => ANY_CHAR_SEL,
            b'\\' if rest.next().is_none() => break,
            _ => FIXED_CHAR_SEL,
        };
    }
    selec.min(1.0)
}

/// `regex_selectivity`: what a regular expression keeps, without a prefix of some bytes.
fn regex_selectivity(s: &Session, pattern: &[u8], prefix: usize) -> SqlResult<f64> {
    let mut selec = match pattern {
        [before @ .., b'$'] if before.last() != Some(&b'\\') => regex_part(s, before)?,
        // It can end anywhere.
        _ => regex_part(s, pattern)? * FULL_WILDCARD_SEL,
    };
    if prefix > 0 {
        let begins = FIXED_CHAR_SEL.powi(i32::try_from(prefix).unwrap_or(i32::MAX));
        if begins > 0.0 {
            selec /= begins;
        }
    }
    Ok(clamp_probability(selec))
}

/// `regex_selectivity_sub`.
fn regex_part(s: &Session, pattern: &[u8]) -> SqlResult<f64> {
    s.check_stack()?;
    let mut selec: f64 = 1.0;
    let (mut depth, mut opened) = (0, 0);
    let mut at = 0;
    while let Some(c) = pattern.get(at) {
        let keeps = match c {
            b'(' => {
                if depth == 0 {
                    opened = at;
                }
                depth += 1;
                1.0
            }
            b')' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    selec *= regex_part(s, &pattern[opened + 1..at])?;
                }
                1.0
            }
            b'|' if depth == 0 => {
                selec += regex_part(s, &pattern[at + 1..])?;
                break;
            }
            b'[' => {
                at += 1;
                let negated = pattern.get(at) == Some(&b'^');
                at += usize::from(negated);
                // One that comes first is a character of the set.
                at += usize::from(pattern.get(at) == Some(&b']'));
                at = position(pattern, at, b']');
                if negated { 1.0 - CHAR_RANGE_SEL } else { CHAR_RANGE_SEL }
            }
            b'.' => ANY_CHAR_SEL,
            b'*' | b'?' | b'+' => PARTIAL_WILDCARD_SEL,
            b'{' => {
                at = position(pattern, at, b'}');
                PARTIAL_WILDCARD_SEL
            }
            b'\\' => {
                at += 1;
                if at >= pattern.len() {
                    break;
                }
                FIXED_CHAR_SEL
            }
            _ => FIXED_CHAR_SEL,
        };
        // What is between parentheses counts when they close.
        if depth == 0 {
            selec *= keeps;
        }
        at += 1;
    }
    Ok(selec.min(1.0))
}

/// Where a byte is from a place, or the end.
fn position(pattern: &[u8], from: usize, byte: u8) -> usize {
    let rest = pattern.get(from..).unwrap_or_default();
    from + rest.iter().position(|c| *c == byte).unwrap_or(rest.len())
}

/// `make_greater_string`: a text that goes after every text that starts with another one, if one is found.
fn greater_string(
    s: &mut Session,
    prefix: &[u8],
    of: Oid,
    less: Oid,
    collation: Oid,
) -> SqlResult<Option<Vec<u8>>> {
    let is_bytes = of == pg_type::BYTEAOID;
    let mut compared = prefix.to_vec();
    if !is_bytes && !prefix.is_empty() {
        let locale = collation::locale(s, collation)?;
        if !locale.is_c() {
            // The new text has to go after the prefix with something else too: with what goes last of these.
            let last = ["z", "y", "9"].into_iter().fold("Z", |best, other| {
                let order = locale.compare(best.as_bytes(), other.as_bytes());
                if order == Ordering::Less { other } else { best }
            });
            compared.extend_from_slice(last.as_bytes());
        }
    }
    let compared = Some(Datum::from(compared));
    let mut work = prefix.to_vec();
    while !work.is_empty() {
        let start = if is_bytes {
            work.len() - 1
        } else {
            work.iter().rposition(|b| b & 0xc0 != 0x80).unwrap_or(0)
        };
        loop {
            let last = &mut work[start..];
            if !(if is_bytes { increment_byte(last) } else { increment_character(last) }) {
                break;
            }
            let greater = Some(Datum::from(work.clone()));
            let found = s.call(less, collation, &[compared.clone(), greater])?;
            if found.map_or(Ok(false), |f| f.as_bool())? {
                return Ok(Some(work));
            }
        }
        work.truncate(start);
    }
    Ok(None)
}

/// `byte_increment`.
fn increment_byte(last: &mut [u8]) -> bool {
    match last {
        [byte] if *byte < u8::MAX => {
            *byte += 1;
            true
        }
        _ => false,
    }
}

/// `pg_utf8_increment`: the next character of as many bytes, if it is found changing one of them. The ones left at their
/// highest value skip some characters, which does not matter here.
fn increment_character(last: &mut [u8]) -> bool {
    const HIGHEST: u8 = 0xbf;
    let Some(first) = last.first().copied() else { return false };
    for at in (1..last.len()).rev() {
        let limit = match (at, first) {
            (1, 0xed) => 0x9f,
            (1, 0xf4) => 0x8f,
            _ => HIGHEST,
        };
        if last[at] < limit {
            last[at] += 1;
            return true;
        }
    }
    if matches!(first, 0x7f | 0xdf | 0xef | 0xf4) {
        return false;
    }
    last[0] += 1;
    // Of the highest first byte, the second has a lower limit.
    if last[0] == 0xf4 && last.len() > 1 {
        last[1] = last[1].min(0x8f);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn like(pattern: &str) -> (Extent, String) {
        let fixed = like_prefix(pattern.as_bytes());
        (fixed.extent, String::from_utf8(fixed.prefix).expect("a text"))
    }

    #[test]
    fn a_pattern_starts_with_what_is_before_its_wildcards() {
        assert_eq!(like("abc%d"), (Extent::Start, "abc".into()));
        assert_eq!(like("abc"), (Extent::Whole, "abc".into()));
        assert_eq!(like("_abc"), (Extent::None, String::new()));
        assert_eq!(like(r"a\%b\"), (Extent::Whole, "a%b".into()));
        assert_eq!(like(""), (Extent::Whole, String::new()));
    }

    #[test]
    fn a_character_with_two_cases_is_not_fixed() {
        let found = like_prefix_no_case(r"12\_a%", char::is_alphabetic);
        assert_eq!((found.extent, found.prefix), (Extent::Start, b"12_".to_vec()));
        assert_eq!(found.rest, FIXED_CHAR_SEL * FULL_WILDCARD_SEL);
        assert_eq!(like_prefix_no_case("12", char::is_alphabetic).extent, Extent::Whole);
        assert_eq!(like_prefix_no_case("a", char::is_alphabetic).extent, Extent::None);
    }

    #[test]
    fn the_next_character_has_as_many_bytes() {
        let next = |c: &str| {
            let mut bytes = c.as_bytes().to_vec();
            increment_character(&mut bytes).then(|| String::from_utf8(bytes).expect("a character"))
        };
        assert_eq!(next("a").as_deref(), Some("b"));
        assert_eq!(next("\u{7f}"), None);
        assert_eq!(next("\u{bf}").as_deref(), Some("\u{ff}"));
        assert_eq!(next("\u{7ff}"), None);
        assert_eq!(next("\u{d7ff}").as_deref(), Some("\u{e7ff}"));
        assert_eq!(next("\u{fffff}").as_deref(), Some("\u{10ffff}"));
        assert_eq!(next("\u{10ffff}"), None);
    }
}
