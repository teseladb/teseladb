//! Translated from access/index/{amvalidate,amapi}.c and from the validators of access/{nbtree,hash,gist,gin,spgist,brin} of
//! the reference (see NOTICE): whether a class of operators has what its access method needs, with a message for each thing
//! that is wrong.

use teseladb_rel_catalog::describe::regtypes::{format_operator, format_procedure};
use teseladb_rel_catalog::forms::{Form, PgAmop, PgAmproc, PgOpclass};
use teseladb_rel_catalog::lsyscache::{
    format_type_be, get_function, get_op_rettype, get_operator, get_opfamily_name,
    get_opfamily_proc,
};
use teseladb_rel_catalog::typcache::is_binary_coercible;
use teseladb_rel_core::error::Severity;
use teseladb_rel_core::ids::pg_type::{
    ANYOID, BOOLOID, CHAROID, FLOAT8OID, INT2OID, INT4OID, INT8OID, INTERNALOID as INTERNAL,
    OIDOID, VOIDOID,
};
use teseladb_rel_core::ids::{pg_am, pg_amop, pg_amproc, pg_opclass};
use teseladb_rel_core::index_support::{self, PLACEHOLDER, SpgConfig};
use teseladb_rel_core::{
    CacheId, Datum, FnCall, FnTable, Oid, Session, SqlError, SqlResult, states,
};

use crate::table::Method;

/// The strategies and the functions from this number on are not in the sets of a group.
const SET: i16 = 64;
/// `BTMaxStrategyNumber`, `HTMaxStrategyNumber`.
const BTREE_STRATEGIES: i16 = 5;
const HASH_STRATEGIES: i16 = 1;
/// The five comparisons of a B-tree, from less than to greater than.
const COMPARISONS: u64 = 0b11_1110;
/// `BTINRANGE_PROC`, `BTORDER_PROC`.
const IN_RANGE: i16 = 3;
const ORDER: i16 = 1;
/// `GIST_DISTANCE_PROC`.
const DISTANCE: i16 = 8;
/// `GIN_CONSISTENT_PROC`, `GIN_TRICONSISTENT_PROC`.
const CONSISTENT: [i16; 2] = [4, 6];
/// `SPGIST_CONFIG_PROC`, `SPGIST_COMPRESS_PROC`, `SPGIST_OPTIONS_PROC`.
const CONFIG: i16 = 1;
const COMPRESS: i16 = 6;
const SPGIST_OPTIONS: i16 = 7;
/// `BRIN_MANDATORY_NPROCS` and the numbers a class of BRIN gives a meaning of its own to.
const BRIN_NEEDED: i16 = 4;
const BRIN_OWN: std::ops::RangeInclusive<i16> = 11..=15;

/// What a function has to take and give.
struct Signature {
    result: Oid,
    /// Whether the types of the arguments are these, or any these are the same bytes as.
    exact: bool,
    /// The fewest arguments.
    least: usize,
    args: Vec<Oid>,
}

fn exactly(result: Oid, args: &[Oid]) -> Option<Signature> {
    Some(Signature { result, exact: true, least: args.len(), args: args.to_vec() })
}

fn about(result: Oid, least: usize, args: &[Oid]) -> Option<Signature> {
    Some(Signature { result, exact: false, least, args: args.to_vec() })
}

/// `OpFamilyOpFuncGroup`: the operators and the functions of a family for two types.
#[derive(Debug, PartialEq, Eq)]
struct Group {
    left: Oid,
    right: Oid,
    operators: u64,
    functions: u64,
}

impl Group {
    fn is_of(&self, left: Oid, right: Oid) -> bool {
        (self.left, self.right) == (left, right)
    }
}

/// The set with a number, which is empty when it is not of a set.
fn bit(number: i16) -> u64 {
    if (1..SET).contains(&number) { 1 << number } else { 0 }
}

/// `identify_opfamily_groups`: the groups of a family, in the order of their types.
fn groups(operators: &[PgAmop], functions: &[PgAmproc]) -> Vec<Group> {
    let operators = operators.iter().map(|o| ((o.amoplefttype, o.amoprighttype), o.amopstrategy));
    let functions = functions.iter().map(|f| ((f.amproclefttype, f.amprocrighttype), f.amprocnum));
    let mut found = std::collections::BTreeMap::<(Oid, Oid), (u64, u64)>::new();
    for (types, number) in operators {
        found.entry(types).or_default().0 |= bit(number);
    }
    for (types, number) in functions {
        found.entry(types).or_default().1 |= bit(number);
    }
    let group =
        |((left, right), (operators, functions))| Group { left, right, operators, functions };
    found.into_iter().map(group).collect()
}

/// The validation of a class.
struct Check {
    method: Method,
    /// The name of the method in the messages.
    name: &'static str,
    family: String,
    class: PgOpclass,
    valid: bool,
}

impl Check {
    fn say(&mut self, s: &mut Session, message: String) {
        s.notice(SqlError::message(Severity::Info, states::INVALID_OBJECT_DEFINITION, message));
        self.valid = false;
    }

    fn of_family(&mut self, s: &mut Session, what: &str) {
        let message =
            format!("operator family \"{}\" of access method {} {what}", self.family, self.name);
        self.say(s, message);
    }

    fn of_class(&mut self, s: &mut Session, what: &str) {
        let class = &self.class.opcname;
        let message = format!("operator class \"{class}\" of access method {} {what}", self.name);
        self.say(s, message);
    }

    /// The type of the keys of the index.
    fn key_type(&self) -> Oid {
        let PgOpclass { opckeytype, opcintype, .. } = self.class;
        if opckeytype.is_valid() { opckeytype } else { opcintype }
    }

    /// What a support function has to be; `None` when its number is of none.
    fn signature(&self, f: &PgAmproc) -> Option<Signature> {
        let (left, right) = (f.amproclefttype, f.amprocrighttype);
        let (input, key) = (self.class.opcintype, self.key_type());
        let options = || exactly(VOIDOID, &[INTERNAL]);
        match (self.method, f.amprocnum) {
            (Method::Btree, 1) => exactly(INT4OID, &[left, right]),
            (Method::Btree, 2 | 6) => exactly(VOIDOID, &[INTERNAL]),
            (Method::Btree, 3) => exactly(BOOLOID, &[left, left, right, BOOLOID, BOOLOID]),
            (Method::Btree, 4) => exactly(BOOLOID, &[OIDOID]),
            (Method::Hash, 1) => exactly(INT4OID, &[left]),
            (Method::Hash, 2) => exactly(INT8OID, &[left, INT8OID]),
            (Method::Gist, 1 | DISTANCE) => {
                let result = if f.amprocnum == DISTANCE { FLOAT8OID } else { BOOLOID };
                about(result, 5, &[INTERNAL, input, INT2OID, OIDOID, INTERNAL])
            }
            (Method::Gist, 2) => about(key, 2, &[INTERNAL; 2]),
            (Method::Gist, 3 | 4 | 9) => exactly(INTERNAL, &[INTERNAL]),
            (Method::Gist, 5) => exactly(INTERNAL, &[INTERNAL; 3]),
            (Method::Gist, 6) => exactly(INTERNAL, &[INTERNAL; 2]),
            (Method::Gist, 7) => about(INTERNAL, 3, &[key, key, INTERNAL]),
            (Method::Gist, 11) => exactly(VOIDOID, &[INTERNAL]),
            (Method::Gist, 12) => exactly(INT2OID, &[INT4OID]),
            (Method::Gin, 1) => about(INT4OID, 2, &[key, key]),
            (Method::Gin, 2) => about(INTERNAL, 2, &[input, INTERNAL, INTERNAL]),
            (Method::Gin, 3) => {
                let args = [input, INTERNAL, INT2OID, INTERNAL, INTERNAL, INTERNAL, INTERNAL];
                about(INTERNAL, 5, &args)
            }
            (Method::Gin, 4) => {
                let args = [INTERNAL, INT2OID, input, INT4OID];
                about(BOOLOID, 6, &[&args[..], &[INTERNAL; 4]].concat())
            }
            (Method::Gin, 5) => about(INT4OID, 4, &[key, key, INT2OID, INTERNAL]),
            (Method::Gin, 6) => {
                let args = [INTERNAL, INT2OID, input, INT4OID];
                about(CHAROID, 7, &[&args[..], &[INTERNAL; 3]].concat())
            }
            (Method::Spgist, 1..=4) => exactly(VOIDOID, &[INTERNAL; 2]),
            (Method::Spgist, 5) => exactly(BOOLOID, &[INTERNAL; 2]),
            (Method::Brin, 1) => exactly(INTERNAL, &[INTERNAL]),
            (Method::Brin, 2) => exactly(BOOLOID, &[INTERNAL; 4]),
            (Method::Brin, 3) => {
                let args = vec![INTERNAL, INTERNAL, INTERNAL, INT4OID];
                Some(Signature { result: BOOLOID, exact: true, least: 3, args })
            }
            (Method::Brin, 4) => exactly(BOOLOID, &[INTERNAL; 3]),
            (Method::Btree | Method::Brin, 5) => options(),
            (Method::Hash, 3) | (Method::Gist, 10) | (Method::Gin, 7) => options(),
            (Method::Spgist, SPGIST_OPTIONS) => options(),
            _ => None,
        }
    }

    /// The support functions, one by one.
    fn functions(
        &mut self,
        s: &mut Session,
        functions: &[PgAmproc],
        groups: &mut [Group],
    ) -> SqlResult<()> {
        let mut leaf = None;
        for f in functions {
            let (left, right) = (f.amproclefttype, f.amprocrighttype);
            if left != right && !matches!(self.method, Method::Btree | Method::Brin) {
                let name = format_procedure(s, f.amproc)?;
                let what = "with different left and right input types";
                self.of_family(s, &format!("contains support function {name} {what}"));
            }
            // Only those of the class are looked at: the others have the types of theirs.
            if matches!(self.method, Method::Gist | Method::Gin) && left != self.class.opcintype {
                continue;
            }
            if self.method == Method::Brin && BRIN_OWN.contains(&f.amprocnum) {
                continue;
            }
            let good = match (self.method, f.amprocnum) {
                (Method::Spgist, CONFIG) => {
                    leaf = Some((left, right, self.leaf(s, f, groups)?));
                    Some(self.fits(s, f)?.unwrap_or(false))
                }
                (Method::Spgist, COMPRESS) => Some(match leaf {
                    Some((l, r, leaf)) if (l, r) == (left, right) => exactly(leaf, &[left])
                        .map_or(Ok(false), |c| check_function(s, f.amproc, &c))?,
                    _ => false,
                }),
                (Method::Gist, 12) => {
                    let any = left == ANYOID && right == ANYOID;
                    self.fits(s, f)?.map(|good| good && any)
                }
                _ => self.fits(s, f)?,
            };
            let wrong = match good {
                Some(true) => continue,
                Some(false) => "with wrong signature for support number",
                None => "with invalid support number",
            };
            let name = format_procedure(s, f.amproc)?;
            self.of_family(s, &format!("contains function {name} {wrong} {}", f.amprocnum));
        }
        Ok(())
    }

    fn fits(&self, s: &mut Session, f: &PgAmproc) -> SqlResult<Option<bool>> {
        self.signature(f).map(|wanted| check_function(s, f.amproc, &wanted)).transpose()
    }

    /// The type of the leaves of a tree of SP-GiST, which its class declares and its configuration says.
    fn leaf(&mut self, s: &mut Session, f: &PgAmproc, groups: &mut [Group]) -> SqlResult<Oid> {
        let attribute = f.amproclefttype;
        let args = [const { Some(PLACEHOLDER) }; 2];
        let asked = SpgConfig { attribute, ..SpgConfig::default() };
        let config = index_support::call(s, f.amproc, Oid::INVALID, &args, &None, asked)?.1;
        let declared = self.class.opckeytype;
        let mut leaf = if declared.is_valid() { declared } else { attribute };
        if config.leaf.is_valid() && config.leaf != leaf {
            let (has, says) = (format_type_be(s, config.leaf)?, format_type_be(s, leaf)?);
            let message =
                format!("SP-GiST leaf data type {has} does not match declared type {says}");
            self.say(s, message);
            leaf = config.leaf;
        }
        // Without another type for the leaves there is nothing to compress.
        if leaf == attribute {
            let of = groups.iter_mut().find(|g| g.is_of(attribute, f.amprocrighttype));
            if let Some(group) = of {
                group.functions |= bit(COMPRESS);
            }
        }
        Ok(leaf)
    }

    /// The operators, one by one.
    fn operators(
        &mut self,
        s: &mut Session,
        operators: &[PgAmop],
        hashable: &[Oid],
    ) -> SqlResult<()> {
        let most = match self.method {
            Method::Btree => BTREE_STRATEGIES,
            Method::Hash => HASH_STRATEGIES,
            Method::Gist => i16::MAX,
            _ => SET - 1,
        };
        for o in operators {
            if !(1..=most).contains(&o.amopstrategy) {
                let name = format_operator(s, o.amopopr)?;
                let what = format!("with invalid strategy number {}", o.amopstrategy);
                self.of_family(s, &format!("contains operator {name} {what}"));
            }
            let result = self.order_by(s, o)?;
            let operator = get_operator(s, o.amopopr)?.ok_or_else(|| {
                SqlError::internal(format!("cache lookup failed for operator {}", o.amopopr))
            })?;
            let good = operator.oprresult == result
                && operator.oprkind == b'b'
                && operator.oprleft == o.amoplefttype
                && operator.oprright == o.amoprighttype;
            if !good {
                let name = format_operator(s, o.amopopr)?;
                self.of_family(s, &format!("contains operator {name} with wrong signature"));
            }
            let can = |of: Oid| hashable.contains(&of);
            if self.method == Method::Hash && !(can(o.amoplefttype) && can(o.amoprighttype)) {
                let name = format_operator(s, o.amopopr)?;
                self.of_family(s, &format!("lacks support function for operator {name}"));
            }
        }
        Ok(())
    }

    /// Whether an operator that gives an order can, and the type it has to give.
    fn order_by(&mut self, s: &mut Session, o: &PgAmop) -> SqlResult<Oid> {
        let searches = o.amoppurpose == pg_amop::AMOP_SEARCH;
        if !matches!(self.method, Method::Gist | Method::Spgist) {
            if !searches || o.amopsortfamily.is_valid() {
                let name = format_operator(s, o.amopopr)?;
                let what = "contains invalid ORDER BY specification for operator";
                self.of_family(s, &format!("{what} {name}"));
            }
            return Ok(BOOLOID);
        }
        if searches {
            return Ok(BOOLOID);
        }
        if self.method == Method::Gist {
            let of = o.amoplefttype;
            let distance = get_opfamily_proc(s, self.class.opcfamily, of, of, DISTANCE)?;
            if !distance.is_valid() {
                let name = format_operator(s, o.amopopr)?;
                let what = "contains unsupported ORDER BY specification for operator";
                self.of_family(s, &format!("{what} {name}"));
            }
        }
        let result = get_op_rettype(s, o.amopopr)?;
        if !can_sort(s, o.amopsortfamily, result)? {
            let name = format_operator(s, o.amopopr)?;
            let what = match self.method {
                Method::Gist => "contains incorrect ORDER BY opfamily specification for operator",
                _ => "contains invalid ORDER BY specification for operator",
            };
            self.of_family(s, &format!("{what} {name}"));
        }
        Ok(result)
    }

    /// `missing` for the types of a group.
    fn lacks(&mut self, s: &mut Session, group: &Group, missing: &str) -> SqlResult<()> {
        let (left, right) = (format_type_be(s, group.left)?, format_type_be(s, group.right)?);
        self.of_family(s, &format!("is missing {missing} for types {left} and {right}"));
        Ok(())
    }

    fn of_btree(&mut self, s: &mut Session, groups: &[Group]) -> SqlResult<()> {
        let mut types = std::collections::BTreeSet::new();
        // Those that are only for the frames of windows do not count.
        let useful = groups
            .iter()
            .filter(|g| g.operators != 0 || g.functions != bit(IN_RANGE))
            .inspect(|g| {
                types.extend([g.left, g.right]);
            });
        let useful: Vec<_> = useful.collect();
        for group in &useful {
            if group.operators != COMPARISONS {
                self.lacks(s, group, "operator(s)")?;
            }
            if group.functions & bit(ORDER) == 0 {
                self.lacks(s, group, "support function")?;
            }
        }
        let input = self.class.opcintype;
        if !useful.iter().any(|g| g.is_of(input, input)) {
            self.of_class(s, "is missing operator(s)");
        }
        if useful.len() != types.len() * types.len() {
            self.of_family(s, "is missing cross-type operator(s)");
        }
        Ok(())
    }

    fn of_hash(&mut self, s: &mut Session, groups: &[Group], hashable: usize) -> SqlResult<()> {
        for group in groups {
            if group.operators != bit(HASH_STRATEGIES) {
                self.lacks(s, group, "operator(s)")?;
            }
        }
        let input = self.class.opcintype;
        if !groups.iter().any(|g| g.is_of(input, input)) {
            self.of_class(s, "is missing operator(s)");
        }
        if groups.len() != hashable * hashable {
            self.of_family(s, "is missing cross-type operator(s)");
        }
        Ok(())
    }

    fn of_spgist(&mut self, s: &mut Session, groups: &[Group]) -> SqlResult<()> {
        for group in groups {
            if group.operators == 0 {
                self.lacks(s, group, "operator(s)")?;
            }
            if group.left != group.right {
                continue;
            }
            for number in (1..SPGIST_OPTIONS).filter(|n| group.functions & bit(*n) == 0) {
                let of = format_type_be(s, group.left)?;
                self.of_family(s, &format!("is missing support function {number} for type {of}"));
            }
        }
        let input = self.class.opcintype;
        if !groups.iter().any(|g| g.is_of(input, input)) {
            self.of_class(s, "is missing operator(s)");
        }
        Ok(())
    }

    fn of_brin(&mut self, s: &mut Session, groups: &[Group], all: (u64, u64)) -> SqlResult<()> {
        for group in groups {
            // The operators of two types use the functions of one.
            if group.functions == 0 && group.left != group.right {
                continue;
            }
            if group.operators != all.0 {
                self.lacks(s, group, "operator(s)")?;
            }
            if group.functions != all.1 {
                self.lacks(s, group, "support function(s)")?;
            }
        }
        let input = self.class.opcintype;
        let own = groups.iter().find(|g| g.is_of(input, input));
        if own.is_none_or(|g| g.operators != all.0) {
            self.of_class(s, "is missing operator(s)");
        }
        self.needs(s, own, 1..=BRIN_NEEDED);
        Ok(())
    }

    /// The functions a class cannot do without.
    fn needs(&mut self, s: &mut Session, own: Option<&Group>, all: impl IntoIterator<Item = i16>) {
        for number in all {
            if own.is_none_or(|g| g.functions & bit(number) == 0) {
                self.of_class(s, &format!("is missing support function {number}"));
            }
        }
    }

    /// What the family lacks.
    fn missing(
        &mut self,
        s: &mut Session,
        groups: &[Group],
        operators: &[PgAmop],
        functions: &[PgAmproc],
        hashable: &[Oid],
    ) -> SqlResult<()> {
        let input = self.class.opcintype;
        let own = groups.iter().find(|g| g.is_of(input, input));
        match self.method {
            Method::Btree => self.of_btree(s, groups)?,
            Method::Hash => self.of_hash(s, groups, hashable.len())?,
            Method::Gist => self.needs(s, own, [1, 2, 5, 6, 7]),
            Method::Gin => {
                self.needs(s, own, [2, 3]);
                let [one, other] = CONSISTENT;
                if own.is_none_or(|g| g.functions & (bit(one) | bit(other)) == 0) {
                    self.of_class(s, &format!("is missing support function {one} or {other}"));
                }
            }
            Method::Spgist => self.of_spgist(s, groups)?,
            // `validate` answers for them.
            Method::Distance | Method::Search => {}
            Method::Brin => {
                let same = operators.iter().filter(|o| o.amoplefttype == o.amoprighttype);
                let strategies = same.fold(0, |set, o| set | bit(o.amopstrategy));
                // Those with a number of none are left out.
                let known =
                    |f: &&PgAmproc| BRIN_OWN.contains(&f.amprocnum) || self.signature(f).is_some();
                let numbers = functions.iter().filter(known);
                let numbers = numbers.fold(0, |set, f| set | bit(f.amprocnum));
                self.of_brin(s, groups, (strategies, numbers))?;
            }
        }
        Ok(())
    }
}

/// `check_amproc_signature`.
fn check_function(s: &mut Session, function: Oid, wanted: &Signature) -> SqlResult<bool> {
    let function = get_function(s, function)?;
    let args = function.proargtypes.0;
    let count = wanted.least..=wanted.args.len();
    let mut good =
        function.prorettype == wanted.result && !function.proretset && count.contains(&args.len());
    for (wanted_type, has) in wanted.args.iter().zip(&args) {
        good &= if wanted.exact {
            wanted_type == has
        } else {
            is_binary_coercible(s, *wanted_type, *has)?
        };
    }
    Ok(good)
}

/// `opfamily_can_sort_type`: whether a family of B-tree has a class for a type.
fn can_sort(s: &mut Session, family: Oid, of: Oid) -> SqlResult<bool> {
    let filter = [
        (pg_opclass::OPCMETHOD, pg_am::BTREE_AM_OID.into()),
        (pg_opclass::OPCFAMILY, family.into()),
        (pg_opclass::OPCINTYPE, of.into()),
    ];
    Ok(!s.catalog().scan(s, pg_opclass::OPERATOR_CLASS_RELATION_ID, &filter)?.is_empty())
}

/// The rows of a catalog for a family.
fn of_family<T: Form>(s: &mut Session, column: i16, family: Oid) -> SqlResult<Vec<T>> {
    let rows = s.catalog().scan(s, T::CATALOG, &[(column, family.into())])?;
    rows.iter().map(|row| T::of(row)).collect()
}

/// `amvalidate`: whether a class of operators is right.
pub fn validate(s: &mut Session, class: Oid) -> SqlResult<bool> {
    let row = s.lookup(CacheId::Claoid, &[class.into()])?.ok_or_else(|| {
        SqlError::internal(format!("cache lookup failed for operator class {class}"))
    })?;
    let class = PgOpclass::of(&row)?;
    let (family, method) = (class.opcfamily, Method::of(s, class.opcmethod)?);
    let name = match method {
        Method::Btree => "btree",
        Method::Hash => "hash",
        Method::Gist => "gist",
        Method::Gin => "gin",
        Method::Spgist => "spgist",
        Method::Brin => "brin",
        // Those of the extensions take any class.
        Method::Distance | Method::Search => return Ok(true),
    };
    let missing =
        || SqlError::internal(format!("cache lookup failed for operator family {family}"));
    let family_name = get_opfamily_name(s, family)?.ok_or_else(missing)?;
    let mut check = Check { method, name, family: family_name, class, valid: true };

    let mut operators: Vec<PgAmop> = of_family(s, pg_amop::AMOPFAMILY, family)?;
    operators.sort_by_key(|o| (o.amoplefttype, o.amoprighttype, o.amopstrategy));
    let mut functions: Vec<PgAmproc> = of_family(s, pg_amproc::AMPROCFAMILY, family)?;
    functions.sort_by_key(|f| (f.amproclefttype, f.amprocrighttype, f.amprocnum));
    let mut groups = groups(&operators, &functions);
    check.functions(s, &functions, &mut groups)?;
    let mut hashable = Vec::new();
    if method == Method::Hash {
        for f in &functions {
            let of = f.amproclefttype;
            if f.amprocnum <= 2 && !hashable.contains(&of) && check.fits(s, f)? == Some(true) {
                hashable.push(of);
            }
        }
    }
    check.operators(s, &operators, &hashable)?;
    check.missing(s, &groups, &operators, &functions, &hashable)?;
    Ok(check.valid)
}

fn amvalidate(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let class = c.arg(0)?.as_oid()?;
    Ok(Some(validate(s, class)?.into()))
}

#[cfg(test)]
#[path = "validate_tests.rs"]
mod tests;

/// Registers the function.
pub fn register(table: &mut FnTable) {
    table.add(&[("amvalidate", amvalidate)]);
}
