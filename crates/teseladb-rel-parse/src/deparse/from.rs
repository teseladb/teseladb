//! Translated from get_from_clause and what it calls in utils/adt/ruleutils.c of the reference (see NOTICE): the tables of
//! a query.

use teseladb_rel_catalog::lsyscache::{format_type, get_typcollation};
use teseladb_rel_core::functions::F_UNNEST_ANYARRAY;
use teseladb_rel_core::ids::pg_type::INTERNALOID;
use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::{
    JoinExpr, JoinType, Node, Query, RTEKind, RangeTblEntry, RangeTblFunction, TableSampleClause,
};

use super::columns::Columns;
use super::expr::oid_of;
use super::json::modifier_of;
use super::objects::CalledFunction;
use super::space::Space;
use super::writer::{INDENT_JOIN, INDENT_STD, Writer, internal, nth, part};

/// `only_marker`: a table without those that inherit from it.
pub(super) fn only(entry: &RangeTblEntry) -> &'static str {
    if entry.inh { "" } else { "ONLY " }
}

fn function(node: &Node) -> SqlResult<&RangeTblFunction> {
    match node {
        Node::RangeTblFunction(function) => Ok(function),
        other => internal(format!("unrecognized node type: {}", other.tag())),
    }
}

impl<'q> Writer<'q, '_> {
    /// `get_from_clause`: the tables after a word, but those that are not of the FROM, as the old row of a rule.
    pub fn sources(&mut self, query: &'q Query, word: &str) -> SqlResult<()> {
        let Some(from) = &query.jointree else { return Ok(()) };
        let mut first = true;
        for node in &from.fromlist {
            if let Node::RangeTblRef(table) = node
                && !self.here()?.entry(table.rtindex)?.in_from_cl
            {
                continue;
            }
            if first {
                self.clause(word, 2);
                self.item(node)?;
                first = false;
                continue;
            }
            self.put(", ");
            let text = self.apart(|w| w.item(node))?;
            self.place(&text, true, false);
        }
        Ok(())
    }

    fn item(&mut self, node: &'q Node) -> SqlResult<()> {
        self.s.check_stack()?;
        let space = self.here()?;
        match node {
            Node::RangeTblRef(table) => self.source_table(&space, table.rtindex),
            Node::JoinExpr(join) => self.join(&space, join),
            other => internal(format!("unrecognized node type: {}", other.tag())),
        }
    }

    fn source_table(&mut self, space: &Space<'q>, table: i32) -> SqlResult<()> {
        let entry = space.entry(table)?;
        let columns = space.columns(table)?;
        // The columns of a function whose type does not say them go with the name of the table.
        let mut described = None;
        self.put(if entry.lateral { "LATERAL " } else { "" });
        match entry.rtekind {
            RTEKind::RteRelation => {
                let name = self.relation_name(entry.relid, true)?;
                self.put(only(entry));
                self.put(&name);
            }
            RTEKind::RteSubquery => {
                let Some(query) = &entry.subquery else {
                    return internal("a subquery is missing");
                };
                self.put("(");
                self.subquery(query, None, true)?;
                self.put(")");
            }
            RTEKind::RteFunction => {
                let first = function(nth(&entry.functions, 0)?)?;
                if entry.functions.len() == 1
                    && (first.funccolnames.is_empty() || !entry.funcordinality)
                {
                    self.as_call(part(&first.funcexpr)?, true)?;
                    described = Some(first).filter(|first| !first.funccolnames.is_empty());
                } else {
                    self.rows_from(entry)?;
                }
                self.put(if entry.funcordinality { " WITH ORDINALITY" } else { "" });
            }
            RTEKind::RteTablefunc => match &entry.tablefunc {
                Some(function) => self.table_function(function, true)?,
                None => return internal("a table function is missing"),
            },
            RTEKind::RteValues => {
                self.put("(");
                self.values(&entry.values_lists)?;
                self.put(")");
            }
            RTEKind::RteCte => self.quoted(entry.ctename.as_deref().unwrap_or_default()),
            other => return internal(format!("unrecognized RTE kind: {}", other as i32)),
        }
        self.table_alias(space, table, false)?;
        match described {
            Some(function) => self.described_columns(function, Some(columns))?,
            None => self.column_aliases(columns),
        }
        match &entry.tablesample {
            Some(sample) if entry.rtekind == RTEKind::RteRelation => self.sample(sample),
            _ => Ok(()),
        }
    }

    /// Several functions, whose rows go side by side.
    fn rows_from(&mut self, entry: &'q RangeTblEntry) -> SqlResult<()> {
        let functions = entry.functions.iter().map(function).collect::<SqlResult<Vec<_>>>()?;
        // `UNNEST(a, b)` is `ROWS FROM(unnest(a), unnest(b))`.
        let unnested = functions.iter().map(|f| match &f.funcexpr {
            Some(Node::FuncExpr(call))
                if call.funcid == F_UNNEST_ANYARRAY && f.funccolnames.is_empty() =>
            {
                Some(&call.args[..])
            }
            _ => None,
        });
        if let Some(args) = unnested.collect::<Option<Vec<_>>>() {
            self.put("UNNEST(");
            for (place, arg) in args.into_iter().flatten().enumerate() {
                self.put(if place > 0 { ", " } else { "" });
                self.expr(arg, true)?;
            }
            self.put(")");
            return Ok(());
        }
        self.put("ROWS FROM(");
        for (place, function) in functions.into_iter().enumerate() {
            self.put(if place > 0 { ", " } else { "" });
            self.as_call(part(&function.funcexpr)?, true)?;
            if !function.funccolnames.is_empty() {
                self.put(" AS ");
                self.described_columns(function, None)?;
            }
        }
        self.put(")");
        Ok(())
    }

    fn join(&mut self, space: &Space<'q>, join: &'q JoinExpr) -> SqlResult<()> {
        let paren = self.at.flags.paren;
        let (left, right) = (part(&join.larg)?, part(&join.rarg)?);
        let around = !paren || join.alias.is_some();
        let on_right = paren
            && match right {
                Node::RangeTblRef(_) => false,
                Node::JoinExpr(inner) => inner.alias.is_none(),
                _ => true,
            };
        self.put(if around { "(" } else { "" });
        self.item(left)?;
        let word = match join.jointype {
            JoinType::JoinInner if join.quals.is_some() => " JOIN ",
            JoinType::JoinInner => " CROSS JOIN ",
            JoinType::JoinLeft => " LEFT JOIN ",
            JoinType::JoinFull => " FULL JOIN ",
            JoinType::JoinRight => " RIGHT JOIN ",
            other => return internal(format!("unrecognized join type: {}", other as i32)),
        };
        self.keyword(word, -INDENT_STD, INDENT_STD, INDENT_JOIN);
        self.put(if on_right { "(" } else { "" });
        self.item(right)?;
        self.put(if on_right { ")" } else { "" });
        let columns = space.columns(join.rtindex)?;
        if !join.using_clause.is_empty() {
            // The names of now, which are those of its two sides.
            for (place, name) in columns.using.iter().enumerate() {
                self.put(if place > 0 { ", " } else { " USING (" });
                self.quoted(name);
            }
            self.put(")");
            if let Some(alias) = &join.join_using_alias {
                self.put(" AS ");
                self.quoted(alias.aliasname.as_deref().unwrap_or_default());
            }
        } else if let Some(condition) = &join.quals {
            self.put(" ON ");
            self.open();
            self.expr(condition, false)?;
            self.close();
        } else if join.jointype != JoinType::JoinInner {
            self.put(" ON TRUE");
        }
        self.put(if around { ")" } else { "" });
        if join.alias.is_some() {
            self.put(" ");
            self.quoted(space.name(join.rtindex).as_deref().unwrap_or_default());
            self.column_aliases(columns);
        }
        Ok(())
    }

    /// `get_rte_alias`: the name of a table in the query, when it is not the one it has.
    pub fn table_alias(&mut self, space: &Space<'q>, table: i32, word: bool) -> SqlResult<()> {
        let entry = space.entry(table)?;
        let name = space.name(table).unwrap_or_else(|| "".into());
        let needed = entry.alias.is_some()
            || space.columns(table)?.print_aliases
            || match entry.rtekind {
                RTEKind::RteRelation => *name != *self.own_relation_name(entry.relid)?,
                RTEKind::RteFunction | RTEKind::RteSubquery | RTEKind::RteValues => true,
                RTEKind::RteCte => Some(&*name) != entry.ctename.as_deref(),
                _ => false,
            };
        if needed {
            self.put(if word { " AS " } else { " " });
            self.quoted(&name);
        }
        Ok(())
    }

    /// `get_column_alias_list`.
    fn column_aliases(&mut self, columns: &Columns) {
        if !columns.print_aliases || columns.new_names.is_empty() {
            return;
        }
        for (place, name) in columns.new_names.iter().enumerate() {
            self.put(if place > 0 { ", " } else { "(" });
            self.quoted(name.as_deref().unwrap_or_default());
        }
        self.put(")");
    }

    /// `get_from_clause_coldeflist`: the columns of a function that gives a `record`.
    fn described_columns(
        &mut self,
        function: &RangeTblFunction,
        columns: Option<&Columns>,
    ) -> SqlResult<()> {
        self.put("(");
        for (place, own) in function.funccolnames.iter().enumerate() {
            let name = match columns {
                Some(columns) => columns.names.get(place).and_then(Option::as_deref),
                None => own.as_string(),
            };
            let name = name.ok_or_else(|| SqlError::internal("a column has no name"))?;
            let oid = oid_of(nth(&function.funccoltypes, place)?)?;
            let modifier = modifier_of(nth(&function.funccoltypmods, place)?)?;
            let collation = oid_of(nth(&function.funccolcollations, place)?)?;
            self.put(if place > 0 { ", " } else { "" });
            self.quoted(name);
            let of = format_type(self.s, oid, Some(modifier), false)?;
            self.put(&format!(" {of}"));
            if collation.is_valid() && collation != get_typcollation(self.s, oid)? {
                self.collate(collation)?;
            }
        }
        self.put(")");
        Ok(())
    }

    /// `get_tablesample_def`.
    fn sample(&mut self, sample: &'q TableSampleClause) -> SqlResult<()> {
        let types = [INTERNALOID];
        let called = CalledFunction { types: &types, ..CalledFunction::of(sample.tsmhandler) };
        let name = self.function_name(called)?;
        self.put(&format!(" TABLESAMPLE {name} ("));
        self.list(&sample.args, false)?;
        self.put(")");
        if let Some(seed) = &sample.repeatable {
            self.put(" REPEATABLE (");
            self.expr(seed, false)?;
            self.put(")");
        }
        Ok(())
    }
}
