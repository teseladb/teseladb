//! Translated from the functions at the end of parser/gram.y of the reference (see NOTICE): what a rule checks that the
//! grammar cannot say.

use teseladb_rel_core::ids::pg_class::RELPERSISTENCE_PERMANENT;
use teseladb_rel_core::{SqlError, SqlResult, states};
use teseladb_rel_nodes::*;

use super::Parser;
use super::build::*;
use super::prelude::{
    CAS_DEFERRABLE, CAS_ENFORCED, CAS_INITIALLY_DEFERRED, CAS_NO_INHERIT, CAS_NOT_ENFORCED,
    CAS_NOT_VALID, SelectLimit,
};

/// The error of a `*` that is not the last name.
const BAD_STAR: &str = "improper use of \"*\"";

/// What a constraint can keep of its attributes.
#[derive(Default)]
pub struct CasFlags<'a> {
    /// DEFERRABLE.
    pub deferrable: Option<&'a mut bool>,
    /// INITIALLY DEFERRED.
    pub initdeferred: Option<&'a mut bool>,
    /// ENFORCED.
    pub is_enforced: Option<&'a mut bool>,
    /// NOT VALID.
    pub not_valid: Option<&'a mut bool>,
    /// NO INHERIT.
    pub no_inherit: Option<&'a mut bool>,
}

/// What a publication for all has.
#[derive(Default)]
pub struct PublicationAll {
    /// The tables it leaves.
    pub except: Vec<Node>,
    /// Whether it has all the tables.
    pub tables: bool,
    /// Whether it has all the sequences.
    pub sequences: bool,
}

impl Parser<'_> {
    fn wrong(&self, message: impl Into<String>, location: i32) -> SqlError {
        self.error(states::SYNTAX_ERROR, message, location)
    }

    fn check_names(&self, names: &[Node]) -> SqlResult<()> {
        if names.iter().all(|n| matches!(n, Node::String(_))) {
            return Ok(());
        }
        Err(self.syntax_error("syntax error"))
    }

    /// `check_func_name`.
    pub fn check_func_name(&self, names: Vec<Node>) -> SqlResult<Vec<Node>> {
        self.check_names(&names).map(|()| names)
    }

    /// `check_indirection`.
    pub fn check_indirection(&self, list: Vec<Node>) -> SqlResult<Vec<Node>> {
        let before = &list[..list.len().saturating_sub(1)];
        if before.iter().any(|n| matches!(n, Node::A_Star(_))) {
            return Err(self.syntax_error(BAD_STAR));
        }
        Ok(list)
    }

    /// `makeColumnRef`: the names go to the column, and from the first subscript on what follows is applied to it.
    pub fn column_ref(
        &self,
        name: Option<String>,
        mut names: Vec<Node>,
        location: i32,
    ) -> SqlResult<Option<Node>> {
        let subscript = names.iter().position(|n| matches!(n, Node::A_Indices(_)));
        let rest = names.split_off(subscript.unwrap_or(names.len()));
        let stars =
            &names[..if rest.is_empty() { names.len().saturating_sub(1) } else { names.len() }];
        if stars.iter().any(|n| matches!(n, Node::A_Star(_))) {
            return Err(self.syntax_error(BAD_STAR));
        }
        let column = ColumnRef { fields: lcons(string(name), names), location }.into();
        if rest.is_empty() {
            return Ok(Some(column));
        }
        let indirection = self.check_indirection(rest)?;
        Ok(Some(A_Indirection { arg: Some(column), indirection }.into()))
    }

    /// `makeOrderedSetArgs`.
    pub fn ordered_set_args(
        &self,
        direct: Vec<Node>,
        mut ordered: Vec<Node>,
    ) -> SqlResult<Vec<Node>> {
        let variadic = FunctionParameterMode::FuncParamVariadic;
        if let Some(Node::FunctionParameter(last)) = direct.last()
            && last.mode == variadic
        {
            let first: FunctionParameter = cast(first(&ordered))?;
            if ordered.len() != 1 || first.mode != variadic || last.arg_type != first.arg_type {
                return Err(self.error(
                    states::FEATURE_NOT_SUPPORTED,
                    "an ordered-set aggregate with a VARIADIC direct argument must have one VARIADIC aggregated argument of the same data type",
                    first.location,
                ));
            }
            ordered.clear();
        }
        let count = Node::Integer(direct.len() as i32);
        Ok(vec![Node::List(concat(direct, ordered)), count])
    }

    /// `insertSelectOptions`.
    pub fn insert_select_options(
        &self,
        select: Option<Node>,
        sort: Vec<Node>,
        locking: Vec<Node>,
        limit: Option<Box<SelectLimit>>,
        with: Option<Box<WithClause>>,
    ) -> SqlResult<Option<Node>> {
        let mut n: SelectStmt = cast(select)?;
        if !sort.is_empty() {
            if !n.sort_clause.is_empty() {
                let at = list_location(&sort);
                return Err(self.wrong("multiple ORDER BY clauses not allowed", at));
            }
            n.sort_clause = sort;
        }
        n.locking_clause.extend(locking);
        if let Some(limit) = limit {
            self.limit(&mut n, *limit)?;
        }
        if let Some(with) = with {
            if n.with_clause.is_some() {
                return Err(self.wrong("multiple WITH clauses not allowed", with.location));
            }
            n.with_clause = Some(with);
        }
        Ok(Some(n.into()))
    }

    fn limit(&self, n: &mut SelectStmt, limit: SelectLimit) -> SqlResult<()> {
        if limit.limit_offset.is_some() {
            if n.limit_offset.is_some() {
                return Err(self.wrong("multiple OFFSET clauses not allowed", limit.offset_loc));
            }
            n.limit_offset = limit.limit_offset;
        }
        if limit.limit_count.is_some() {
            if n.limit_count.is_some() {
                return Err(self.wrong("multiple LIMIT clauses not allowed", limit.count_loc));
            }
            n.limit_count = limit.limit_count;
        }
        if limit.limit_option == LimitOption::LimitOptionWithTies {
            if n.sort_clause.is_empty() {
                let message = "WITH TIES cannot be specified without ORDER BY clause";
                return Err(self.wrong(message, limit.option_loc));
            }
            let skips = |n: &Node| matches!(n, Node::LockingClause(l) if l.wait_policy == LockWaitPolicy::LockWaitSkip);
            if n.locking_clause.iter().any(skips) {
                let message = "SKIP LOCKED and WITH TIES options cannot be used together";
                return Err(self.wrong(message, limit.option_loc));
            }
        }
        n.limit_option = limit.limit_option;
        Ok(())
    }

    /// `mergeTableFuncParameters`.
    pub fn merge_table_func_parameters(
        &self,
        args: Vec<Node>,
        columns: Vec<Node>,
    ) -> SqlResult<Vec<Node>> {
        use FunctionParameterMode::{FuncParamDefault, FuncParamIn, FuncParamVariadic};
        for arg in &args {
            if let Node::FunctionParameter(p) = arg
                && !matches!(p.mode, FuncParamDefault | FuncParamIn | FuncParamVariadic)
            {
                let message = "OUT and INOUT arguments aren't allowed in TABLE functions";
                return Err(self.wrong(message, p.location));
            }
        }
        Ok(concat(args, columns))
    }

    fn too_many_names(&self, names: &[Node], location: i32) -> SqlError {
        let names = name_list(names);
        self.wrong(format!("improper qualified name (too many dotted names): {names}"), location)
    }

    /// `makeRangeVarFromAnyName`.
    pub fn range_var_from_any_name(&self, names: Vec<Node>, location: i32) -> SqlResult<RangeVar> {
        let name = |at: usize| str_val(&names.get(at).cloned()).map(Some);
        let (catalogname, schemaname, relname) = match names.len() {
            1 => (None, None, name(0)?),
            2 => (None, name(0)?, name(1)?),
            3 => (name(0)?, name(1)?, name(2)?),
            _ => return Err(self.too_many_names(&names, location)),
        };
        let relpersistence = RELPERSISTENCE_PERMANENT;
        let rest = RangeVar::default();
        Ok(RangeVar { catalogname, schemaname, relname, relpersistence, location, ..rest })
    }

    /// `makeRangeVarFromQualifiedName`.
    pub fn range_var_from_qualified_name(
        &self,
        first: Option<String>,
        names: Vec<Node>,
        location: i32,
    ) -> SqlResult<RangeVar> {
        self.check_names(&names)?;
        let names = lcons(string(first), names);
        if !(2..=3).contains(&names.len()) {
            return Err(self.too_many_names(&names, location));
        }
        Ok(RangeVar { inh: true, ..self.range_var_from_any_name(names, location)? })
    }

    /// `SplitColQualList`: the constraints and the collation of a column.
    pub fn split_col_qual_list(
        &self,
        list: Vec<Node>,
    ) -> SqlResult<(Vec<Node>, Option<Box<CollateClause>>)> {
        let mut constraints = Vec::new();
        let mut collation = None;
        for node in list {
            match node {
                Node::Constraint(_) => constraints.push(node),
                Node::CollateClause(c) if collation.is_some() => {
                    return Err(self.wrong("multiple COLLATE clauses not allowed", c.location));
                }
                Node::CollateClause(c) => collation = Some(c),
                node => {
                    let message = format!("unexpected node type {}", node.tag());
                    return Err(SqlError::internal(message));
                }
            }
        }
        Ok((constraints, collation))
    }

    /// `processCASbits`.
    pub fn cas_bits(
        &self,
        bits: i32,
        location: i32,
        kind: &str,
        flags: CasFlags<'_>,
    ) -> SqlResult<()> {
        let CasFlags { deferrable, initdeferred, mut is_enforced, mut not_valid, no_inherit } =
            flags;
        let set = |flag: Option<&mut bool>, on: bool, value: bool, what: &str| {
            match flag {
                Some(flag) if on => *flag = value,
                None if on => {
                    let message = format!("{kind} constraints cannot be marked {what}");
                    return Err(self.error(states::FEATURE_NOT_SUPPORTED, message, location));
                }
                _ => {}
            }
            Ok(())
        };
        let deferred = bits & CAS_INITIALLY_DEFERRED != 0;
        let mut plain =
            [(deferrable, deferred || bits & CAS_DEFERRABLE != 0), (initdeferred, deferred)];
        for (flag, on) in &mut plain {
            if let Some(flag) = flag {
                **flag = false;
            }
            set(flag.as_deref_mut(), *on, true, "DEFERRABLE")?;
        }
        if let Some(flag) = &mut is_enforced {
            **flag = true;
        }
        if let Some(flag) = &mut not_valid {
            **flag = false;
        }
        set(not_valid.as_deref_mut(), bits & CAS_NOT_VALID != 0, true, "NOT VALID")?;
        set(no_inherit, bits & CAS_NO_INHERIT != 0, true, "NO INHERIT")?;
        let not_enforced = bits & CAS_NOT_ENFORCED != 0;
        set(is_enforced.as_deref_mut(), not_enforced, false, "NOT ENFORCED")?;
        if let Some(flag) = not_valid
            && not_enforced
        {
            // A constraint that is not enforced is not checked either.
            *flag = true;
        }
        set(is_enforced, bits & CAS_ENFORCED != 0, true, "ENFORCED")
    }

    /// `parsePartitionStrategy`.
    pub fn partition_strategy(
        &self,
        name: Option<String>,
        location: i32,
    ) -> SqlResult<PartitionStrategy> {
        for (word, strategy) in [
            ("list", PartitionStrategy::PartitionStrategyList),
            ("range", PartitionStrategy::PartitionStrategyRange),
            ("hash", PartitionStrategy::PartitionStrategyHash),
        ] {
            if is_word(&name, word) {
                return Ok(strategy);
            }
        }
        let message = format!("unrecognized partitioning strategy \"{}\"", text(&name));
        Err(self.error(states::INVALID_PARAMETER_VALUE, message, location))
    }

    /// The bound of a partition by hash: its modulus and its remainder, once each.
    pub fn hash_partition_bound(
        &self,
        list: Vec<Node>,
        location: i32,
    ) -> SqlResult<PartitionBoundSpec> {
        let mut found = [("modulus", None), ("remainder", None)];
        for option in list {
            let option: DefElem = cast(Some(option))?;
            let name = text(&option.defname);
            let Some((_, value)) = found.iter_mut().find(|f| f.0 == name) else {
                let message = format!("unrecognized hash partition bound specification \"{name}\"");
                return Err(self.wrong(message, option.location));
            };
            // The reference takes -1, which the grammar does not let in, for what was not given.
            if value.is_some() {
                let message = format!("{name} for hash partition provided more than once");
                return Err(self.error(states::DUPLICATE_OBJECT, message, option.location));
            }
            let Some(Node::Integer(number)) = option.arg else {
                let message = format!("{name} requires an integer value");
                return Err(SqlError::new(states::SYNTAX_ERROR, message));
            };
            *value = Some(number);
        }
        let need = |(name, value): (&str, Option<i32>)| {
            let message = format!("{name} for hash partition must be specified");
            value.ok_or_else(|| self.wrong(message, location))
        };
        let [modulus, remainder] = found;
        Ok(PartitionBoundSpec {
            strategy: PartitionStrategy::PartitionStrategyHash as u8,
            modulus: need(modulus)?,
            remainder: need(remainder)?,
            location,
            ..PartitionBoundSpec::default()
        })
    }

    /// `preprocess_pub_all_objtype_list`.
    pub fn pub_all_objects(&self, list: Vec<Node>) -> SqlResult<PublicationAll> {
        let mut all = PublicationAll::default();
        for node in list {
            let node: PublicationAllObjSpec = cast(Some(node))?;
            let (seen, what) = match node.pubobjtype {
                PublicationAllObjType::PublicationAllTables => (&mut all.tables, "TABLES"),
                PublicationAllObjType::PublicationAllSequences => (&mut all.sequences, "SEQUENCES"),
            };
            if std::mem::replace(seen, true) {
                return Err(self
                    .wrong("invalid publication object list", node.location)
                    .detail(format!("ALL {what} can be specified only once.")));
            }
            all.except.extend(node.except_tables);
        }
        Ok(all)
    }

    /// `preprocess_pubobj_list`: what does not say what it is, is what the one before it was.
    pub fn pub_objects(&self, list: Vec<Node>) -> SqlResult<Vec<Node>> {
        use PublicationObjSpecType::{
            PublicationobjContinuation, PublicationobjTable, PublicationobjTablesInCurSchema,
            PublicationobjTablesInSchema,
        };
        let mut before = PublicationobjContinuation;
        let mut out = Vec::with_capacity(list.len());
        for node in list {
            let mut n: PublicationObjSpec = cast(Some(node))?;
            if n.pubobjtype == PublicationobjContinuation {
                if out.is_empty() {
                    return Err(self.wrong("invalid publication object list", n.location).detail(
                        "One of TABLE or TABLES IN SCHEMA must be specified before a standalone table or schema name.",
                    ));
                }
                n.pubobjtype = before;
            }
            match n.pubobjtype {
                PublicationobjTable => {
                    if n.name.is_none() && n.pubtable.is_none() {
                        return Err(self.wrong("invalid table name", n.location));
                    }
                    if n.name.is_some() {
                        let relation = range_var(None, n.name.take(), n.location);
                        let relation = Some(Box::new(relation));
                        let rest = PublicationTable::default();
                        n.pubtable = Some(Box::new(PublicationTable { relation, ..rest }));
                    }
                }
                PublicationobjTablesInSchema | PublicationobjTablesInCurSchema => {
                    let table = n.pubtable.as_deref();
                    if table.is_some_and(|t| t.where_clause.is_some()) {
                        return Err(self.wrong("WHERE clause not allowed for schema", n.location));
                    }
                    if table.is_some_and(|t| !t.columns.is_empty()) {
                        let message = "column specification not allowed for schema";
                        return Err(self.wrong(message, n.location));
                    }
                    n.pubobjtype = match (&n.name, table) {
                        (Some(_), _) => PublicationobjTablesInSchema,
                        (None, None) => PublicationobjTablesInCurSchema,
                        _ => return Err(self.wrong("invalid schema name", n.location)),
                    };
                }
                _ => {}
            }
            before = n.pubobjtype;
            out.push(n.into());
        }
        Ok(out)
    }

    /// A column of XMLTABLE with its options, once each.
    pub fn xmltable_column(
        &self,
        colname: Option<String>,
        type_name: Option<Box<TypeName>>,
        options: Vec<Node>,
        location: i32,
    ) -> SqlResult<RangeTableFuncCol> {
        let rest = RangeTableFuncCol::default();
        let mut n = RangeTableFuncCol { colname, type_name, location, ..rest };
        let mut null = false;
        for option in options {
            let option: DefElem = cast(Some(option))?;
            let at = option.location;
            match text(&option.defname) {
                "default" if n.coldefexpr.is_some() => {
                    return Err(self.wrong("only one DEFAULT value is allowed", at));
                }
                "default" => n.coldefexpr = option.arg,
                "path" if n.colexpr.is_some() => {
                    return Err(self.wrong("only one PATH value per column is allowed", at));
                }
                "path" => n.colexpr = option.arg,
                "__pg__is_not_null" if null => {
                    let name = text(&n.colname);
                    let message = format!(
                        "conflicting or redundant NULL / NOT NULL declarations for column \"{name}\""
                    );
                    return Err(self.wrong(message, at));
                }
                "__pg__is_not_null" => {
                    n.is_not_null = matches!(option.arg, Some(Node::Boolean(true)));
                    null = true;
                }
                name => {
                    let message = format!("unrecognized column option \"{name}\"");
                    return Err(self.wrong(message, at));
                }
            }
        }
        Ok(n)
    }

    /// The frame of a window with its start only.
    pub fn frame_start(
        &self,
        bound: Option<Box<WindowDef>>,
        location: i32,
    ) -> SqlResult<Box<WindowDef>> {
        let mut n = need(bound)?;
        let fail = |message| Err(self.error(states::WINDOWING_ERROR, message, location));
        if n.frame_options & FRAMEOPTION_START_UNBOUNDED_FOLLOWING != 0 {
            return fail("frame start cannot be UNBOUNDED FOLLOWING");
        }
        if n.frame_options & FRAMEOPTION_START_OFFSET_FOLLOWING != 0 {
            return fail("frame starting from following row cannot end with current row");
        }
        n.frame_options |= FRAMEOPTION_END_CURRENT_ROW;
        Ok(n)
    }

    /// The frame of a window with its start and its end.
    pub fn frame_between(
        &self,
        start: Option<Box<WindowDef>>,
        end: Option<Box<WindowDef>>,
        start_at: i32,
        end_at: i32,
    ) -> SqlResult<Box<WindowDef>> {
        let (mut n, end) = (need(start)?, need(end)?);
        // The options of an end are those of a start one bit up.
        let options = n.frame_options | end.frame_options << 1 | FRAMEOPTION_BETWEEN;
        let has = |flags: i32| options & flags != 0;
        let fail = |message, at| Err(self.error(states::WINDOWING_ERROR, message, at));
        if has(FRAMEOPTION_START_UNBOUNDED_FOLLOWING) {
            return fail("frame start cannot be UNBOUNDED FOLLOWING", start_at);
        }
        if has(FRAMEOPTION_END_UNBOUNDED_PRECEDING) {
            return fail("frame end cannot be UNBOUNDED PRECEDING", end_at);
        }
        if has(FRAMEOPTION_START_CURRENT_ROW) && has(FRAMEOPTION_END_OFFSET_PRECEDING) {
            return fail("frame starting from current row cannot have preceding rows", end_at);
        }
        if has(FRAMEOPTION_START_OFFSET_FOLLOWING)
            && has(FRAMEOPTION_END_OFFSET_PRECEDING | FRAMEOPTION_END_CURRENT_ROW)
        {
            return fail("frame starting from following row cannot have preceding rows", end_at);
        }
        n.frame_options = options;
        n.end_offset = end.start_offset;
        Ok(n)
    }

    /// The name of a role that cannot be one of the special ones.
    pub fn role_id(&self, role: &RoleSpec, location: i32) -> SqlResult<Option<String>> {
        let word = match role.roletype {
            RoleSpecType::RolespecCstring => return Ok(role.rolename.clone()),
            RoleSpecType::RolespecPublic => {
                let message = "role name \"public\" is reserved";
                return Err(self.error(states::RESERVED_NAME, message, location));
            }
            RoleSpecType::RolespecSessionUser => "SESSION_USER",
            RoleSpecType::RolespecCurrentUser => "CURRENT_USER",
            RoleSpecType::RolespecCurrentRole => "CURRENT_ROLE",
        };
        let message = format!("{word} cannot be used as a role name here");
        Err(self.error(states::RESERVED_NAME, message, location))
    }
}
