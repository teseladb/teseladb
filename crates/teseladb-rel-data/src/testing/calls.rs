//! Finds the function of a call or of an operator, and the types it takes.

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::{pg_cast, pg_operator, pg_proc, pg_range, pg_type as t};
use teseladb_rel_core::{CacheId, Datum, FnInfo, Oid, Row};

use super::Test;
use super::eval::{Eval, Given, Typed, unsupported};
use super::parser::{TypeName, type_name};
use crate::support::typcache::binary_coercible;

struct Candidate {
    function: Oid,
    declared: Vec<Oid>,
    result: Oid,
    /// How many arguments the last one gathers, when the call spreads it.
    spread: Option<usize>,
    score: u32,
    /// The values of the last arguments, when the call leaves them out.
    defaults: Vec<Typed>,
}

impl Test {
    /// How well an argument fits a declared type, or `None`.
    fn fits(&mut self, given: Oid, declared: Oid) -> Eval<Option<u32>> {
        if given == declared {
            return Ok(Some(1000));
        }
        let info = self.s().type_info(declared)?;
        let preferred = u32::from(info.row.bool(t::TYPISPREFERRED)?);
        if given == t::UNKNOWNOID {
            let string = info.row.char(t::TYPCATEGORY)? == b'S';
            return Ok(Some(if string { 30 + preferred } else { 10 + preferred }));
        }
        if binary_coercible(self.s(), given, declared)? {
            if matches!(declared, t::ANYELEMENTOID | t::ANYCOMPATIBLEOID | t::ANYOID) {
                return Ok(Some(300));
            }
            return Ok(Some(500 + preferred));
        }
        let keys = [given.into(), declared.into()];
        let cast = self.s().lookup(CacheId::Castsourcetarget, &keys)?;
        Ok(match cast {
            Some(row) if row.char(pg_cast::CASTCONTEXT)? == b'i' => Some(100 + preferred),
            _ => None,
        })
    }

    fn score(&mut self, given: &[Typed], declared: &[Oid]) -> Eval<Option<u32>> {
        let mut total = 1;
        for ((oid, _), declared) in given.iter().zip(declared) {
            match self.fits(*oid, *declared)? {
                Some(n) => total += n,
                None => return Ok(None),
            }
        }
        Ok(self.agree(given, declared)?.then_some(total))
    }

    /// Whether the elements of a polymorphic call are of the type of its range.
    fn agree(&mut self, given: &[Typed], declared: &[Oid]) -> Eval<bool> {
        let (mut subtype, mut elements) = (None, Vec::new());
        for ((oid, _), declared) in given.iter().zip(declared) {
            if *oid == t::UNKNOWNOID {
                continue;
            }
            match *declared {
                t::ANYRANGEOID => {
                    subtype = Some(crate::range::range_info(self.s(), *oid)?.subtype);
                }
                t::ANYMULTIRANGEOID => {
                    subtype = Some(crate::range::multirange_info(self.s(), *oid)?.subtype);
                }
                t::ANYELEMENTOID => elements.push(*oid),
                _ => {}
            }
        }
        Ok(subtype.is_none_or(|subtype| elements.iter().all(|e| *e == subtype)))
    }

    pub(super) fn operator(&mut self, name: &str, args: Vec<Typed>) -> Eval<Given> {
        let filter = [(pg_operator::OPRNAME, name.into())];
        let catalog = self.s().catalog();
        let rows = catalog.scan(self.s(), pg_operator::OPERATOR_RELATION_ID, &filter)?;
        // A literal next to a value is taken as one of its type.
        let mut same = args.clone();
        if let [a, b] = &mut same[..] {
            if a.0 == t::UNKNOWNOID {
                a.0 = b.0;
            } else if b.0 == t::UNKNOWNOID {
                b.0 = a.0;
            }
        }
        for given in [&same, &args] {
            let mut best: Option<(u32, Vec<Oid>, Oid)> = None;
            for row in &rows {
                let sides = [row.oid(pg_operator::OPRLEFT)?, row.oid(pg_operator::OPRRIGHT)?];
                let sides: Vec<Oid> = sides.into_iter().filter(|o| o.is_valid()).collect();
                if sides.len() != args.len() {
                    continue;
                }
                if let Some(score) = self.score(given, &sides)?
                    && best.as_ref().is_none_or(|b| score > b.0)
                {
                    best = Some((score, sides, row.oid(pg_operator::OPRCODE)?));
                }
            }
            if let Some((_, declared, function)) = best {
                let result = self.s().function(function)?.result_type;
                let chosen = Candidate {
                    function,
                    declared,
                    result,
                    spread: None,
                    score: 0,
                    defaults: vec![],
                };
                return self.apply(chosen, args.clone(), false);
            }
        }
        unsupported(format!("operator {name}"))
    }

    pub(super) fn function(&mut self, name: &str, args: Vec<Typed>, variadic: bool) -> Eval<Given> {
        if let ("pg_input_is_valid" | "pg_input_error_info", [(_, Some(text)), (_, Some(of))]) =
            (name, args.as_slice())
        {
            let Some(of) = type_name(of.as_str()?) else { return unsupported("a type") };
            return self.input_error(text, &of, name == "pg_input_is_valid");
        }
        let filter = [(pg_proc::PRONAME, name.into())];
        let catalog = self.s().catalog();
        let rows = catalog.scan(self.s(), pg_proc::PROCEDURE_RELATION_ID, &filter)?;
        let mut best: Option<Candidate> = None;
        for row in &rows {
            if let Some(found) = self.candidate(row, &args, variadic)?
                && best.as_ref().is_none_or(|b| found.score > b.score)
            {
                best = Some(found);
            }
        }
        if let Some(best) = best {
            return self.apply(best, args, variadic);
        }
        // `type(value)` is a cast.
        if let ([arg], Ok(oid)) = (args.as_slice(), self.type_oid(name)) {
            return Ok(Given::One((oid, self.cast(arg.clone(), oid, -1)?)));
        }
        unsupported(format!("function {name}"))
    }

    /// Whether a text is one of a type, or what is wrong with it.
    fn input_error(&mut self, text: &Datum, of: &TypeName, only_whether: bool) -> Eval<Given> {
        use crate::support::{Fail, Io, call::IoKind};
        let (oid, type_mod) = self.resolve(of)?;
        let mut io = Io::new(self.s(), oid, IoKind::Input)?;
        let error = match io.read(self.s(), Some(text.as_bytes()?), type_mod) {
            Ok(_) => None,
            Err(Fail::Soft(e)) => Some(e),
            Err(Fail::Hard(e)) => return Err(e.into()),
        };
        if only_whether {
            return Ok(Given::One((t::BOOLOID, Some(error.is_none().into()))));
        }
        let cells = error.map_or([None, None, None, None], |e| {
            let code = String::from_utf8_lossy(&e.code.0).into_owned();
            [Some(e.message), e.fields.detail, e.fields.hint, Some(code)]
        });
        Ok(Given::Rows(vec![cells.into_iter().map(|c| (t::TEXTOID, c.map(Datum::from))).collect()]))
    }

    fn candidate(&mut self, row: &Row, args: &[Typed], variadic: bool) -> Eval<Option<Candidate>> {
        let declared = row.need(pg_proc::PROARGTYPES)?.as_bytes()?;
        let mut declared = teseladb_rel_core::session::oid_vector(declared)?;
        let last = row.oid(pg_proc::PROVARIADIC)?;
        let mut spread = None;
        if last.is_valid() && !variadic && args.len() >= declared.len() {
            let fixed = declared.len() - 1;
            spread = Some(args.len() - fixed);
            declared = [&declared[..fixed], &vec![last; args.len() - fixed]].concat();
        }
        // The seed has the texts of the values.
        let defaults = match row.get(pg_proc::PROARGDEFAULTS) {
            Some(texts) => texts.as_str()?.split(',').count(),
            None => 0,
        };
        let missing = declared.len().saturating_sub(args.len());
        if declared.len() < args.len() || missing > defaults || row.char(pg_proc::PROKIND)? != b'f'
        {
            return Ok(None);
        }
        if missing > 0 {
            return self.with_defaults(row, declared, args);
        }
        let Some(score) = self.score(args, &declared)? else { return Ok(None) };
        // A function that is not spread goes first.
        let score = score * 2 + u32::from(spread.is_none());
        let (function, result) = (row.oid(pg_proc::OID)?, row.oid(pg_proc::PRORETTYPE)?);
        Ok(Some(Candidate { function, declared, result, spread, score, defaults: vec![] }))
    }

    /// A function called without its last arguments.
    fn with_defaults(
        &mut self,
        row: &Row,
        declared: Vec<Oid>,
        args: &[Typed],
    ) -> Eval<Option<Candidate>> {
        let Some(score) = self.score(args, &declared[..args.len()])? else { return Ok(None) };
        let text = row.need(pg_proc::PROARGDEFAULTS)?.as_str()?;
        let inner = text.strip_prefix('{').and_then(|t| t.strip_suffix('}'));
        let texts: Vec<&str> =
            inner.unwrap_or(text).split(',').map(|t| t.trim_matches('"')).collect();
        let from = texts.len() + args.len() - declared.len();
        let mut defaults = Vec::new();
        for (text, oid) in texts[from..].iter().zip(&declared[args.len()..]) {
            defaults.push((*oid, Some(self.read(*oid, text)?)));
        }
        let (function, result) = (row.oid(pg_proc::OID)?, row.oid(pg_proc::PRORETTYPE)?);
        Ok(Some(Candidate { function, declared, result, spread: None, score, defaults }))
    }

    /// The types of a call with the polymorphic ones resolved, and that of its result.
    fn actual(&mut self, chosen: &Candidate, args: &[Typed]) -> Eval<(Vec<Oid>, Oid)> {
        let mut elements = Vec::new();
        let mut ranges = [Oid::INVALID; 2];
        for ((given, _), declared) in args.iter().zip(&chosen.declared) {
            if *given == t::UNKNOWNOID {
                continue;
            }
            match *declared {
                t::ANYARRAYOID | t::ANYCOMPATIBLEARRAYOID => {
                    let base = crate::support::typcache::base_type(self.s(), *given)?;
                    elements.push(self.s().type_info(base)?.element);
                }
                t::ANYRANGEOID | t::ANYCOMPATIBLERANGEOID => ranges[0] = *given,
                t::ANYMULTIRANGEOID | t::ANYCOMPATIBLEMULTIRANGEOID => ranges[1] = *given,
                t::ANYELEMENTOID
                | t::ANYNONARRAYOID
                | t::ANYENUMOID
                | t::ANYCOMPATIBLEOID
                | t::ANYCOMPATIBLENONARRAYOID => elements.push(*given),
                _ => {}
            }
        }
        for (oid, cache) in [(ranges[0], CacheId::Rangetype), (ranges[1], CacheId::Rangemultirange)]
        {
            if oid.is_valid() {
                let row = self.s().need(cache, &[oid.into()])?;
                ranges = [row.oid(pg_range::RNGTYPID)?, row.oid(pg_range::RNGMULTITYPID)?];
                elements = vec![row.oid(pg_range::RNGSUBTYPE)?];
            }
        }
        let element = self.common(&elements)?;
        let array = self.s().type_info(element)?.array;
        let actual = |declared: Oid| match declared {
            t::ANYARRAYOID | t::ANYCOMPATIBLEARRAYOID => array,
            t::ANYRANGEOID | t::ANYCOMPATIBLERANGEOID => ranges[0],
            t::ANYMULTIRANGEOID | t::ANYCOMPATIBLEMULTIRANGEOID => ranges[1],
            t::ANYELEMENTOID
            | t::ANYNONARRAYOID
            | t::ANYENUMOID
            | t::ANYCOMPATIBLEOID
            | t::ANYCOMPATIBLENONARRAYOID => element,
            other => other,
        };
        Ok((chosen.declared.iter().map(|d| actual(*d)).collect(), actual(chosen.result)))
    }

    fn apply(
        &mut self,
        mut chosen: Candidate,
        mut args: Vec<Typed>,
        variadic: bool,
    ) -> Eval<Given> {
        args.append(&mut chosen.defaults);
        let (mut types, result) = self.actual(&chosen, &args)?;
        let mut values = Vec::new();
        for (arg, oid) in args.into_iter().zip(&mut types) {
            if *oid == t::ANYOID {
                *oid = if arg.0 == t::UNKNOWNOID { t::TEXTOID } else { arg.0 };
            }
            if !oid.is_valid() {
                return unsupported("a polymorphic type without a value");
            }
            values.push(self.cast(arg, *oid, -1)?);
        }
        if let Some(count) = chosen.spread
            && chosen.declared.last() != Some(&t::ANYOID)
        {
            let from = values.len() - count;
            let element = types[from];
            let array = Array::vector(element, values.split_off(from));
            values.push(Some(crate::array::put_together(self.s(), &array)?));
            let array_type = self.s().type_info(element)?.array;
            types = [&types[..from], &[array_type]].concat();
        }
        let info = self.s().function(chosen.function)?;
        if info.function.is_none() {
            return unsupported(format!("function {}", info.source));
        }
        let info = FnInfo { arg_types: types, result_type: result, variadic, ..(*info).clone() };
        self.collect(&info, &values)
    }
}
