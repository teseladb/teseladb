//! Translated from the polymorphic types of parser/parse_coerce.c of the reference (see NOTICE).
//!
//! There are two families: that of `anyelement`, whose arguments are of one type, and that of `anycompatible`, whose
//! arguments are converted to a common one. In each, the arrays, ranges and multiranges agree with the elements.

use crate::lsyscache::{
    format_type_be, get_array_type, get_base_element_type, get_base_type, get_element_type,
    get_multirange_range, get_range_multirange, get_range_subtype, type_is_enum,
};
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};

use super::common::{common_type_from_oids, verify_common_type_from_oids};

/// Whether a type is one of the first family.
pub fn is_family_1(oid: Oid) -> bool {
    matches!(
        oid,
        t::ANYELEMENTOID
            | t::ANYARRAYOID
            | t::ANYNONARRAYOID
            | t::ANYENUMOID
            | t::ANYRANGEOID
            | t::ANYMULTIRANGEOID
    )
}

/// Whether a type is one of the second family.
pub fn is_family_2(oid: Oid) -> bool {
    matches!(
        oid,
        t::ANYCOMPATIBLEOID
            | t::ANYCOMPATIBLEARRAYOID
            | t::ANYCOMPATIBLENONARRAYOID
            | t::ANYCOMPATIBLERANGEOID
            | t::ANYCOMPATIBLEMULTIRANGEOID
    )
}

/// Whether a type stands for that of an argument.
pub fn is_polymorphic(oid: Oid) -> bool {
    is_family_1(oid) || is_family_2(oid)
}

fn mismatch(message: String) -> SqlError {
    SqlError::new(states::DATATYPE_MISMATCH, message)
}

fn versus(s: &mut Session, message: String, one: Oid, other: Oid) -> SqlResult<SqlError> {
    let detail = format!("{} versus {}", format_type_be(s, one)?, format_type_be(s, other)?);
    Ok(mismatch(message).detail(detail))
}

fn is_not(s: &mut Session, declared: &str, what: &str, actual: Oid) -> SqlResult<SqlError> {
    let actual = format_type_be(s, actual)?;
    Ok(mismatch(format!("argument declared {declared} is not {what} but type {actual}")))
}

fn not_consistent(s: &mut Session, one: (&str, Oid), other: (&str, Oid)) -> SqlResult<SqlError> {
    let message =
        format!("argument declared {} is not consistent with argument declared {}", one.0, other.0);
    versus(s, message, one.1, other.1)
}

fn undetermined(what: &str) -> SqlError {
    mismatch(format!("could not determine polymorphic type {what} because input has type unknown"))
}

fn array_of(s: &mut Session, element: Oid) -> SqlResult<Oid> {
    let array = get_array_type(s, element)?;
    if array.is_valid() {
        return Ok(array);
    }
    let element = format_type_be(s, element)?;
    let message = format!("could not find array type for data type {element}");
    Err(SqlError::new(states::UNDEFINED_OBJECT, message))
}

fn is_array_domain(s: &mut Session, oid: Oid) -> SqlResult<bool> {
    get_base_element_type(s, oid).map(Oid::is_valid)
}

/// Keeps a type if there is none yet, and says whether it is the one there is.
fn agree(slot: &mut Oid, actual: Oid) -> bool {
    if !slot.is_valid() {
        *slot = actual;
    }
    *slot == actual
}

/// The arguments of the first family.
#[derive(Default)]
struct Alike {
    element: Oid,
    array: Oid,
    range: Oid,
    multirange: Oid,
    nonarray: bool,
    enumeration: bool,
    wants_multirange: bool,
    arguments: usize,
    unknowns: bool,
}

impl Alike {
    /// The kind of the declared type, with its name in the errors.
    fn slot(&mut self, declared: Oid) -> (&mut Oid, &'static str) {
        match declared {
            t::ANYARRAYOID => (&mut self.array, "anyarray"),
            t::ANYRANGEOID => (&mut self.range, "anyrange"),
            t::ANYMULTIRANGEOID => (&mut self.multirange, "anymultirange"),
            _ => (&mut self.element, "anyelement"),
        }
    }

    fn declare(&mut self, declared: Oid) {
        self.nonarray |= declared == t::ANYNONARRAYOID;
        self.enumeration |= declared == t::ANYENUMOID;
        self.wants_multirange |= declared == t::ANYMULTIRANGEOID;
    }

    /// Adds an argument whose type is known. The error is the type there was before.
    fn argument(
        &mut self,
        s: &mut Session,
        declared: Oid,
        actual: Oid,
    ) -> SqlResult<Result<(), (Oid, Oid)>> {
        let (slot, name) = self.slot(declared);
        // The domains over an array or a range go as their base type.
        let actual = if name == "anyelement" { actual } else { get_base_type(s, actual)? };
        Ok(if agree(slot, actual) { Ok(()) } else { Err((*slot, actual)) })
    }

    /// Whether the kinds agree with each other.
    fn is_consistent(&mut self, s: &mut Session) -> SqlResult<bool> {
        // An argument `anyarray`, which only the statistics have, is seen to when the types are resolved.
        if self.array.is_valid() && self.array != t::ANYARRAYOID {
            let element = get_element_type(s, self.array)?;
            if !element.is_valid() || !agree(&mut self.element, element) {
                return Ok(false);
            }
        }
        if self.multirange.is_valid() {
            let range = get_multirange_range(s, self.multirange)?;
            if !range.is_valid() || !agree(&mut self.range, range) {
                return Ok(false);
            }
        }
        if self.range.is_valid() {
            let element = get_range_subtype(s, self.range)?;
            if !element.is_valid() || !agree(&mut self.element, element) {
                return Ok(false);
            }
        }
        if self.nonarray && is_array_domain(s, self.element)? {
            return Ok(false);
        }
        Ok(!self.enumeration || type_is_enum(s, self.element)?)
    }

    fn resolve_array(&mut self, s: &mut Session, result: Oid) -> SqlResult<()> {
        if !self.array.is_valid() {
            return Ok(());
        }
        let element = if self.array == t::ANYARRAYOID {
            // It is allowed only if nothing needs the type of its elements.
            if self.arguments != 1 || (result != t::ANYARRAYOID && is_family_1(result)) {
                let message = "cannot determine element type of \"anyarray\" argument";
                return Err(mismatch(message.to_owned()));
            }
            t::ANYELEMENTOID
        } else {
            let element = get_element_type(s, self.array)?;
            if !element.is_valid() {
                return Err(is_not(s, "anyarray", "an array", self.array)?);
            }
            element
        };
        if !agree(&mut self.element, element) {
            let one = ("anyarray", self.array);
            return Err(not_consistent(s, one, ("anyelement", self.element))?);
        }
        Ok(())
    }

    fn resolve_range(&mut self, s: &mut Session) -> SqlResult<()> {
        if self.multirange.is_valid() {
            let range = get_multirange_range(s, self.multirange)?;
            if !range.is_valid() {
                return Err(is_not(s, "anymultirange", "a multirange type", self.multirange)?);
            }
            if !agree(&mut self.range, range) {
                let one = ("anymultirange", self.multirange);
                return Err(not_consistent(s, one, ("anyrange", self.range))?);
            }
        } else if self.wants_multirange && self.range.is_valid() {
            self.multirange = get_range_multirange(s, self.range)?;
        }
        if !self.range.is_valid() {
            return Ok(());
        }
        let element = get_range_subtype(s, self.range)?;
        if !element.is_valid() {
            return Err(is_not(s, "anyrange", "a range type", self.range)?);
        }
        if !agree(&mut self.element, element) {
            let one = ("anyrange", self.range);
            return Err(not_consistent(s, one, ("anyelement", self.element))?);
        }
        Ok(())
    }

    /// Finds the kinds that no argument gave from the others.
    fn resolve(&mut self, s: &mut Session, result: Oid, allow_poly: bool) -> SqlResult<()> {
        self.resolve_array(s, result)?;
        self.resolve_range(s)?;
        if !self.element.is_valid() {
            if !allow_poly {
                let message = "could not determine polymorphic type because input has type unknown";
                return Err(mismatch(message.to_owned()));
            }
            self.element = t::ANYELEMENTOID;
            self.array = t::ANYARRAYOID;
            self.range = t::ANYRANGEOID;
            self.multirange = t::ANYMULTIRANGEOID;
        }
        if self.element == t::ANYELEMENTOID {
            return Ok(());
        }
        if self.nonarray && is_array_domain(s, self.element)? {
            let element = format_type_be(s, self.element)?;
            let message = format!("type matched to anynonarray is an array type: {element}");
            return Err(mismatch(message));
        }
        if self.enumeration && !type_is_enum(s, self.element)? {
            let element = format_type_be(s, self.element)?;
            let message = format!("type matched to anyenum is not an enum type: {element}");
            return Err(mismatch(message));
        }
        Ok(())
    }

    /// The type a declared one stands for.
    fn stands_for(&mut self, s: &mut Session, declared: Oid) -> SqlResult<Oid> {
        match declared {
            t::ANYARRAYOID => {
                if !self.array.is_valid() {
                    self.array = array_of(s, self.element)?;
                }
                Ok(self.array)
            }
            t::ANYRANGEOID | t::ANYMULTIRANGEOID => {
                let (slot, name) = self.slot(declared);
                if slot.is_valid() { Ok(*slot) } else { Err(undetermined(name)) }
            }
            _ => Ok(self.element),
        }
    }
}

/// The arguments of the second family.
#[derive(Default)]
struct Compatible {
    common: Oid,
    array: Oid,
    range: Oid,
    range_element: Oid,
    multirange: Oid,
    multirange_range: Oid,
    actuals: Vec<Oid>,
    present: bool,
    nonarray: bool,
    wants_array: bool,
    wants_range: bool,
    wants_multirange: bool,
}

/// What is wrong with an argument.
enum Refused {
    NotAlike(&'static str, Oid, Oid),
    IsNot(&'static str, &'static str, Oid),
}

impl Refused {
    fn error(self, s: &mut Session) -> SqlResult<SqlError> {
        match self {
            Refused::NotAlike(name, one, other) => {
                let message = format!("arguments declared \"{name}\" are not all alike");
                versus(s, message, one, other)
            }
            Refused::IsNot(declared, what, actual) => is_not(s, declared, what, actual),
        }
    }
}

impl Compatible {
    fn declare(&mut self, declared: Oid) {
        self.nonarray |= declared == t::ANYCOMPATIBLENONARRAYOID;
        self.wants_array |= declared == t::ANYCOMPATIBLEARRAYOID;
        self.wants_range |= declared == t::ANYCOMPATIBLERANGEOID;
        self.wants_multirange |= declared == t::ANYCOMPATIBLEMULTIRANGEOID;
    }

    /// Adds an argument whose type is known.
    fn argument(
        &mut self,
        s: &mut Session,
        declared: Oid,
        actual: Oid,
    ) -> SqlResult<Result<(), Refused>> {
        if matches!(declared, t::ANYCOMPATIBLEOID | t::ANYCOMPATIBLENONARRAYOID) {
            self.actuals.push(actual);
            return Ok(Ok(()));
        }
        let actual = get_base_type(s, actual)?;
        let (slot, name) = match declared {
            t::ANYCOMPATIBLEARRAYOID => {
                let element = get_element_type(s, actual)?;
                if !element.is_valid() {
                    return Ok(Err(Refused::IsNot("anycompatiblearray", "an array", actual)));
                }
                self.actuals.push(element);
                return Ok(Ok(()));
            }
            t::ANYCOMPATIBLERANGEOID => (&mut self.range, "anycompatiblerange"),
            _ => (&mut self.multirange, "anycompatiblemultirange"),
        };
        if slot.is_valid() {
            let same = *slot == actual;
            return Ok(if same { Ok(()) } else { Err(Refused::NotAlike(name, *slot, actual)) });
        }
        *slot = actual;
        if declared == t::ANYCOMPATIBLERANGEOID {
            self.range_element = get_range_subtype(s, actual)?;
            if !self.range_element.is_valid() {
                return Ok(Err(Refused::IsNot(name, "a range type", actual)));
            }
            self.actuals.push(self.range_element);
            return Ok(Ok(()));
        }
        self.multirange_range = get_multirange_range(s, actual)?;
        Ok(match self.multirange_range.is_valid() {
            true => Ok(()),
            false => Err(Refused::IsNot(name, "a multirange type", actual)),
        })
    }

    /// Takes the range from the multirange when there was none. `false` if it has no elements.
    fn range_of_multirange(&mut self, s: &mut Session) -> SqlResult<bool> {
        self.range = self.multirange_range;
        self.range_element = get_range_subtype(s, self.range)?;
        if self.range_element.is_valid() {
            self.actuals.push(self.range_element);
        }
        Ok(self.range_element.is_valid())
    }

    /// Whether the kinds agree with each other and there is a common type.
    fn is_consistent(&mut self, s: &mut Session) -> SqlResult<bool> {
        if self.multirange.is_valid() {
            let agree = match self.range.is_valid() {
                true => self.multirange_range == self.range,
                false => self.range_of_multirange(s)?,
            };
            if !agree {
                return Ok(false);
            }
        }
        if self.actuals.is_empty() {
            return Ok(true);
        }
        let Some(common) = common_type_from_oids(s, &self.actuals, true)? else {
            return Ok(false);
        };
        if !verify_common_type_from_oids(s, common, &self.actuals)?
            || (self.nonarray && is_array_domain(s, common)?)
        {
            return Ok(false);
        }
        Ok(!self.range_element.is_valid() || self.range_element == common)
    }

    fn resolve_range(&mut self, s: &mut Session) -> SqlResult<()> {
        if self.multirange.is_valid() {
            if self.range.is_valid() {
                if self.multirange_range != self.range {
                    let one = ("anycompatiblemultirange", self.multirange);
                    let other = ("anycompatiblerange", self.range);
                    return Err(not_consistent(s, one, other)?);
                }
            } else {
                if !self.range_of_multirange(s)? {
                    let (name, what) = ("anycompatiblemultirange", "a multirange type");
                    return Err(is_not(s, name, what, self.multirange)?);
                }
                self.wants_range = true;
            }
        } else if self.wants_multirange && self.range.is_valid() {
            self.multirange = get_range_multirange(s, self.range)?;
        }
        Ok(())
    }

    /// A range is of the common type, or there is an error.
    fn check_range(&self, s: &mut Session, name: &str, range: Oid) -> SqlResult<()> {
        if !range.is_valid() {
            return Err(undetermined(name));
        }
        if self.range_element == self.common {
            return Ok(());
        }
        let (range, common) = (format_type_be(s, range)?, format_type_be(s, self.common)?);
        Err(mismatch(format!("{name} type {range} does not match anycompatible type {common}")))
    }

    fn resolve_common(&mut self, s: &mut Session) -> SqlResult<()> {
        self.common = common_type_from_oids(s, &self.actuals, false)?.unwrap_or_default();
        if !verify_common_type_from_oids(s, self.common, &self.actuals)? {
            let message = "arguments of anycompatible family cannot be cast to a common type";
            return Err(mismatch(message.to_owned()));
        }
        if self.wants_array {
            self.array = array_of(s, self.common)?;
        }
        if self.wants_range {
            self.check_range(s, "anycompatiblerange", self.range)?;
        }
        if self.wants_multirange {
            self.check_range(s, "anycompatiblemultirange", self.multirange)?;
        }
        if self.nonarray && is_array_domain(s, self.common)? {
            let common = format_type_be(s, self.common)?;
            let message =
                format!("type matched to anycompatiblenonarray is an array type: {common}");
            return Err(mismatch(message));
        }
        Ok(())
    }

    /// Finds the common type and the kinds that no argument gave.
    fn resolve(&mut self, s: &mut Session, allow_poly: bool) -> SqlResult<()> {
        self.resolve_range(s)?;
        if !self.actuals.is_empty() {
            return self.resolve_common(s);
        }
        if allow_poly {
            self.common = t::ANYCOMPATIBLEOID;
            self.array = t::ANYCOMPATIBLEARRAYOID;
            self.range = t::ANYCOMPATIBLERANGEOID;
            self.multirange = t::ANYCOMPATIBLEMULTIRANGEOID;
            return Ok(());
        }
        // Constants without a type are texts, which does not say of which range.
        self.common = t::TEXTOID;
        self.array = t::TEXTARRAYOID;
        if self.wants_range {
            return Err(undetermined("anycompatiblerange"));
        }
        if self.wants_multirange {
            return Err(undetermined("anycompatiblemultirange"));
        }
        Ok(())
    }

    fn stands_for(&self, declared: Oid) -> Oid {
        match declared {
            t::ANYCOMPATIBLEARRAYOID => self.array,
            t::ANYCOMPATIBLERANGEOID => self.range,
            t::ANYCOMPATIBLEMULTIRANGEOID => self.multirange,
            _ => self.common,
        }
    }

    fn result(&self, declared: Oid) -> SqlResult<Oid> {
        let found = self.stands_for(declared);
        if found.is_valid() {
            return Ok(found);
        }
        let name = match declared {
            t::ANYCOMPATIBLEARRAYOID => "anycompatiblearray",
            t::ANYCOMPATIBLERANGEOID => "anycompatiblerange",
            t::ANYCOMPATIBLEMULTIRANGEOID => "anycompatiblemultirange",
            _ => "anycompatible",
        };
        Err(mismatch(format!("could not identify {name} type")))
    }
}

/// Whether the types of some arguments can be those of a polymorphic function.
pub fn check_generic_type_consistency(
    s: &mut Session,
    actual: &[Oid],
    declared: &[Oid],
) -> SqlResult<bool> {
    let (mut alike, mut compatible) = (Alike::default(), Compatible::default());
    for (declared, actual) in declared.iter().zip(actual) {
        alike.declare(*declared);
        compatible.declare(*declared);
        if *actual == t::UNKNOWNOID {
            continue;
        }
        let fits = if is_family_1(*declared) {
            alike.argument(s, *declared, *actual)?.is_ok()
        } else if is_family_2(*declared) {
            compatible.argument(s, *declared, *actual)?.is_ok()
        } else {
            true
        };
        if !fits {
            return Ok(false);
        }
    }
    Ok(alike.is_consistent(s)? && compatible.is_consistent(s)?)
}

/// Checks that a polymorphic function can be called with some arguments, and gives the type of its result.
///
/// The declared types that the call decides are changed: those of the arguments without a type and all of the second
/// family, so that the arguments are converted to them. With `allow_poly` the types of the arguments can be polymorphic
/// and so can the result, which is how the functions of an aggregate are checked. A function without polymorphic arguments
/// keeps its result as it is, also if it is polymorphic.
pub fn enforce_generic_type_consistency(
    s: &mut Session,
    actual: &[Oid],
    declared: &mut [Oid],
    result: Oid,
    allow_poly: bool,
) -> SqlResult<Oid> {
    let (mut alike, mut compatible) = (Alike::default(), Compatible::default());
    alike.declare(result);
    compatible.declare(result);
    for (declared, actual) in declared.iter().zip(actual) {
        let (declared, actual) = (*declared, *actual);
        let (first, second) = (is_family_1(declared), is_family_2(declared));
        if !first && !second {
            continue;
        }
        alike.declare(declared);
        compatible.declare(declared);
        alike.arguments += usize::from(first);
        compatible.present |= second;
        if actual == t::UNKNOWNOID {
            alike.unknowns |= first;
            continue;
        }
        if allow_poly && declared == actual {
            continue;
        }
        let refused = if first {
            let name = alike.slot(declared).1;
            let argument = alike.argument(s, declared, actual)?;
            argument.map_err(|(one, other)| Refused::NotAlike(name, one, other))
        } else {
            compatible.argument(s, declared, actual)?
        };
        if let Err(refused) = refused {
            return Err(refused.error(s)?);
        }
    }
    if alike.arguments == 0 && !compatible.present {
        return Ok(result);
    }
    if alike.arguments > 0 {
        alike.resolve(s, result, allow_poly)?;
    }
    if compatible.present {
        compatible.resolve(s, allow_poly)?;
        for declared in declared.iter_mut().filter(|d| is_family_2(**d)) {
            *declared = compatible.stands_for(*declared);
        }
    }
    if alike.unknowns {
        for (declared, actual) in declared.iter_mut().zip(actual) {
            if *actual == t::UNKNOWNOID && is_family_1(*declared) {
                *declared = alike.stands_for(s, *declared)?;
            }
        }
    }
    if is_family_1(result) {
        return alike.stands_for(s, result);
    }
    if is_family_2(result) { compatible.result(result) } else { Ok(result) }
}

/// Why the result of a function cannot be found from its declared arguments; `None` when it can.
pub fn check_valid_polymorphic_signature(
    s: &mut Session,
    result: Oid,
    declared: &[Oid],
) -> SqlResult<Option<String>> {
    let has = |accepted: fn(Oid) -> bool| declared.iter().any(|d| accepted(*d));
    let (valid, inputs) = match result {
        t::ANYRANGEOID | t::ANYMULTIRANGEOID => (
            has(|d| matches!(d, t::ANYRANGEOID | t::ANYMULTIRANGEOID)),
            "anyrange or anymultirange",
        ),
        t::ANYCOMPATIBLERANGEOID | t::ANYCOMPATIBLEMULTIRANGEOID => (
            has(|d| matches!(d, t::ANYCOMPATIBLERANGEOID | t::ANYCOMPATIBLEMULTIRANGEOID)),
            "anycompatiblerange or anycompatiblemultirange",
        ),
        _ if is_family_1(result) => (
            has(is_family_1),
            "anyelement, anyarray, anynonarray, anyenum, anyrange, or anymultirange",
        ),
        _ if is_family_2(result) => (
            has(is_family_2),
            "anycompatible, anycompatiblearray, anycompatiblenonarray, anycompatiblerange, or \
             anycompatiblemultirange",
        ),
        _ => return Ok(None),
    };
    if valid {
        return Ok(None);
    }
    let result = format_type_be(s, result)?;
    Ok(Some(format!("A result of type {result} requires at least one input of type {inputs}.")))
}

/// Why a function cannot give an `internal`: it would let any statement make one.
pub fn check_valid_internal_signature(result: Oid, declared: &[Oid]) -> Option<&'static str> {
    (result == t::INTERNALOID && !declared.contains(&t::INTERNALOID))
        .then_some("A result of type internal requires at least one input of type internal.")
}
