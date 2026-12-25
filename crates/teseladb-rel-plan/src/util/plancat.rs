//! Translated from optimizer/util/plancat.c of the reference (see NOTICE): what the catalogs say of a table and of its
//! indexes.

use std::rc::Rc;

use teseladb_rel_catalog::access_method::builtin_method;
use teseladb_rel_catalog::lsyscache::{
    get_opfamily_member_for_cmptype, get_ordering_op_properties,
};
use teseladb_rel_catalog::relcache::{index_predicate, statistics_objects};
use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_attribute::ATTRIBUTE_GENERATED_VIRTUAL;
use teseladb_rel_core::ids::pg_type::{INT2OID, TEXTOID};
use teseladb_rel_core::ids::{
    CacheId, pg_am, pg_attribute, pg_class, pg_index, pg_opclass, pg_statistic,
    pg_statistic_ext as ext, pg_statistic_ext_data as made,
};
use teseladb_rel_core::index_method::extension_method;
use teseladb_rel_core::index_support::{PLACEHOLDER, SpgConfig, call};
use teseladb_rel_core::relation::{ElementLayout, IndexInfo, Relation};
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{Datum, Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::partition::{need_partition_key, partition_desc, partition_qual};
use teseladb_rel_nodes::{Bitmapset, CompareType, Node, TargetEntry, Var, from_text};
use teseladb_rel_parse::rewrite::generation_expression;

use super::catalog::unproved_not_nulls;
use super::const_fold::eval_const_expressions;
use super::expr::expr_type;
use super::make::{ands_explicit, ands_implicit};
use super::manip::{change_var_nodes, replace_rte_variables};
use super::typcache::opfamily_proc;
use super::width::{estimate_rel_size, relation_data_width};
use crate::foreign;
use crate::info::rel::{
    AmRoutine, FIRST_LOW_INVALID_ATTRIBUTE, IndexOptInfo, PartBounds, PartInfo, PartKeys,
    RelOptInfo, StatisticExtInfo, has_storage,
};
use crate::info::target::entry;
use crate::info::{Planner, RootId};
use crate::prep::qual::canonicalize_qual;

/// `INDOPTION_DESC`.
const DESCENDING: i16 = 1;
/// `INDOPTION_NULLS_FIRST`.
const NULLS_FIRST: i16 = 2;
/// The support functions of a GiST index that compress a value and give it back.
const GIST_COMPRESS: i16 = 3;
const GIST_FETCH: i16 = 9;
/// The function that says how a class of SP-GiST keeps its values.
const SPGIST_CONFIG: i16 = 1;
/// The entries of a page that points to others: the keys of a B-tree seldom have more than some twenty bytes.
const FANOUT: f64 = 285.0;
/// The bytes of a page for its entries when it is filled to 90 %.
const LEAF: f64 = 8148.0 * 0.9;
/// The bytes of the header of an entry and of its place in the page.
const ENTRY_HEADER: i32 = 12;

/// `get_relation_notnullatts`: the columns that take no null, looked at once by query.
fn not_null_columns(p: &mut Planner<'_>, rel: &Relation) -> SqlResult<Bitmapset> {
    if let Some(known) = p.st.glob.notnullatts.get(&rel.oid) {
        return Ok(known.clone());
    }
    let mut columns = Bitmapset::new();
    // One whose condition was not checked against the rows does not count.
    let unproved = unproved_not_nulls(p.s, rel.oid)?;
    for (i, column) in rel.desc.attributes.iter().enumerate() {
        if column.not_null && !column.dropped && !unproved.contains(&(i as i16 + 1)) {
            columns.insert(i + 1);
        }
    }
    p.st.glob.notnullatts.insert(rel.oid, columns.clone());
    Ok(columns)
}

/// Looks at the columns that take no null before the expressions of the query are worked out
/// (`preprocess_relation_rtes`).
pub fn note_not_null_columns(p: &mut Planner<'_>, relation: Oid) -> SqlResult<()> {
    find_not_null_columns(p, relation).map(drop)
}

/// `find_relation_notnullatts`: the columns of a table that take no null.
pub fn find_not_null_columns(p: &mut Planner<'_>, relation: Oid) -> SqlResult<Bitmapset> {
    let rel = p.s.relation(relation)?;
    not_null_columns(p, &rel)
}

/// `get_relation_info`: fills what is known of a table of the query. `inhparent` says that its rows are those of its children.
pub fn get_relation_info(
    p: &mut Planner<'_>,
    root: RootId,
    relation: Oid,
    inhparent: bool,
    rel: &mut RelOptInfo,
) -> SqlResult<()> {
    let table = p.s.relation(relation)?;
    let partitioned = table.kind == pg_class::RELKIND_PARTITIONED_TABLE;
    rel.min_attr = FIRST_LOW_INVALID_ATTRIBUTE + 1;
    rel.max_attr = table.desc.len() as i16;
    rel.reltablespace = table.row.oid(pg_class::RELTABLESPACE)?;
    let count = (rel.max_attr - rel.min_attr + 1) as usize;
    rel.attr_needed = vec![Bitmapset::new(); count];
    rel.attr_widths = vec![0; count];
    if !inhparent || partitioned {
        rel.notnullattnums = not_null_columns(p, &table)?;
    }
    // The tables keep their rows by their place.
    rel.has_tid_range =
        matches!(table.kind, pg_class::RELKIND_RELATION | pg_class::RELKIND_MATVIEW);
    if !inhparent {
        let widths = Some((&mut rel.attr_widths[..], rel.min_attr));
        (rel.pages, rel.tuples, rel.allvisfrac) = estimate_rel_size(p.s, &table, widths)?;
        if p.st.glob.network.is_there() {
            rel.ranges = p.s.store().about(p.s, &table)?.leaders.len() as f64;
        }
    }
    rel.rel_parallel_workers = option_number(&table, "parallel_workers")?.unwrap_or(-1);
    // The indexes of a table that others inherit are not of its children.
    if !inhparent || partitioned {
        // Nobody can drop one while the plan that may read it is in use.
        let mode = p.st[root].rte(rel.relid)?.rellockmode;
        for index in &table.indexes {
            if mode != NO_LOCK {
                p.s.txn().lock_table(p.s, *index, mode, WaitPolicy::Block)?;
            }
            if let Some(info) = index_info(p, root, *index, &table, rel)? {
                rel.indexlist.insert(0, Rc::new(info));
            }
        }
    }
    rel.statlist = statistics(p, root, &table, rel.relid)?;
    if inhparent && partitioned {
        let part = partitions(p.s, relation, rel.relid)?;
        rel.nparts = Some(part.desc.oids.len());
        rel.part_bounds = Some(PartBounds::Table(part.desc.clone()));
        rel.part_keys = Some(Rc::new(PartKeys {
            key: part.key.clone(),
            exprs: part.exprs.iter().map(|expr| vec![expr.clone()]).collect(),
            nullable: vec![Vec::new(); part.exprs.len()],
        }));
        rel.part = Some(Rc::new(part));
    }
    if table.kind == pg_class::RELKIND_FOREIGN_TABLE {
        foreign::fill(p.s, relation, rel)?;
    }
    Ok(())
}

/// `get_relation_statistics`: the statistics of several columns and of expressions that were made.
fn statistics(
    p: &mut Planner<'_>,
    root: RootId,
    table: &Relation,
    relid: i32,
) -> SqlResult<Vec<Rc<StatisticExtInfo>>> {
    const KINDS: [(i16, u8); 4] = [
        (made::STXDNDISTINCT, ext::STATS_EXT_NDISTINCT),
        (made::STXDDEPENDENCIES, ext::STATS_EXT_DEPENDENCIES),
        (made::STXDMCV, ext::STATS_EXT_MCV),
        (made::STXDEXPR, ext::STATS_EXT_EXPRESSIONS),
    ];
    let mut found = Vec::new();
    for stat_oid in statistics_objects(p.s, table.oid)? {
        let row = p.s.need(CacheId::Statextoid, &[stat_oid.into()])?;
        let layout = ElementLayout::builtin(INT2OID)
            .ok_or_else(|| SqlError::internal("a number has no layout"))?;
        let mut keys = Bitmapset::new();
        for key in Array::from_datum(row.need(ext::STXKEYS)?, layout)?.values.iter().flatten() {
            keys.insert(key.as_i16()? as usize);
        }
        let mut exprs = Vec::new();
        for mut expr in expressions(p, root, &row, ext::STXEXPRS, relid)? {
            expand_generated(p.s, table, relid, &mut expr)?;
            exprs.push(eval_const_expressions(p.s, Some(&mut p.st.view(root)), None, expr)?);
        }
        for inherit in [true, false] {
            let keys_of = [stat_oid.into(), inherit.into()];
            let Some(data) = p.s.lookup(CacheId::Statextdatastxoid, &keys_of)? else { continue };
            for (column, kind) in KINDS {
                if data.get(column).is_some() {
                    let (keys, exprs) = (keys.clone(), exprs.clone());
                    found.push(Rc::new(StatisticExtInfo { stat_oid, inherit, kind, keys, exprs }));
                }
            }
        }
    }
    Ok(found)
}

/// `expand_generated_columns_in_expr`: the columns whose value is not kept, as their expressions.
fn expand_generated(
    s: &mut Session,
    table: &Relation,
    relid: i32,
    expr: &mut Node,
) -> SqlResult<()> {
    let is_virtual = |attno: i16| {
        table.desc.attribute(attno).is_some_and(|c| c.generated == ATTRIBUTE_GENERATED_VIRTUAL)
    };
    let mut replace = |v: &Var| -> SqlResult<Node> {
        if !is_virtual(v.varattno) {
            return Ok(v.clone().into());
        }
        let mut of = generation_expression(s, table, v.varattno)?;
        change_var_nodes(&mut of, 1, relid, 0)?;
        Ok(of)
    };
    replace_rte_variables(expr, relid, 0, &mut replace, Some(&mut false))
}

/// `set_relation_partition_info`.
fn partitions(s: &mut Session, relation: Oid, varno: i32) -> SqlResult<PartInfo> {
    let key = need_partition_key(s, relation)?;
    let desc = partition_desc(s, relation, true)?;
    let mut exprs: Vec<Node> = key.columns.iter().map(|column| column.node()).collect();
    let mut qual = Vec::new();
    for node in partition_qual(s, relation)?.iter() {
        qual.push(eval_const_expressions(s, None, None, node.clone())?);
    }
    for node in exprs.iter_mut().chain(&mut qual) {
        change_var_nodes(node, 1, varno, 0)?;
    }
    Ok(PartInfo { key, desc, exprs, qual })
}

fn index_info(
    p: &mut Planner<'_>,
    root: RootId,
    oid: Oid,
    table: &Relation,
    rel: &RelOptInfo,
) -> SqlResult<Option<IndexOptInfo>> {
    let index = p.s.relation(oid)?;
    let Some(info) = index.index.clone() else {
        return Err(SqlError::internal(format!("\"{}\" is not an index", index.name)));
    };
    if !info.row.bool(pg_index::INDISVALID)? {
        return Ok(None);
    }
    // One made after the snapshot lacks rows for it (`indcheckxmin`). A later statement can use it, so the plan is not kept.
    if !p.s.store().index_serves(p.s, &index)? {
        p.st.glob.transient_plan = true;
        return Ok(None);
    }
    let partitioned = index.kind == pg_class::RELKIND_PARTITIONED_INDEX;
    let mut extension = None;
    let builtin = if partitioned { None } else { builtin_method(p.s, info.method)? };
    let method = builtin.unwrap_or(info.method);
    let am = match (partitioned, AmRoutine::of(method)) {
        // It has no entries: it only says what is unique.
        (true, _) => AmRoutine::default(),
        (false, Some(am)) => am,
        (false, None) => {
            let row = p.s.need(CacheId::Amoid, &[info.method.into()])?;
            let of = extension_method(p.s, row.oid(pg_am::AMHANDLER)?)?;
            AmRoutine::of_extension(extension.insert(of))
        }
    };
    let (mut opfamily, mut opcintype) = (Vec::new(), Vec::new());
    for class in &info.classes {
        let row = p.s.need(CacheId::Claoid, &[(*class).into()])?;
        opfamily.push(row.oid(pg_opclass::OPCFAMILY)?);
        opcintype.push(row.oid(pg_opclass::OPCINTYPE)?);
    }
    let ordered = am.can_order;
    let flag = |bit: i16| info.options.iter().map(|o| ordered && o & bit != 0).collect();
    let indexprs = expressions(p, root, &info.row, pg_index::INDEXPRS, rel.relid)?;
    let mut indpred = expressions(p, root, &info.row, pg_index::INDPRED, rel.relid)?;
    if !indpred.is_empty() {
        let all = ands_explicit(indpred);
        indpred = ands_implicit(Some(eval_const_expressions(
            p.s,
            Some(&mut p.st.view(root)),
            None,
            all,
        )?));
    }
    let sortopfamily = match ordered {
        true => sort_families(p.s, info.method, &opfamily, &opcintype)?,
        false => Vec::new(),
    };
    let mut found = IndexOptInfo {
        indexoid: oid,
        reltablespace: index.row.oid(pg_class::RELTABLESPACE)?,
        pages: 0.0,
        tuples: 0.0,
        tree_height: -1,
        ncolumns: info.columns.len(),
        nkeycolumns: info.key_columns,
        indexkeys: info.columns.clone(),
        indexcollations: info.collations.clone(),
        sortopfamily,
        opfamily,
        opcintype,
        reverse_sort: flag(DESCENDING),
        nulls_first: flag(NULLS_FIRST),
        opclassoptions: vec![None; info.key_columns],
        canreturn: Vec::new(),
        relam: info.method,
        method,
        indexprs,
        indpred,
        indextlist: Vec::new(),
        indrestrictinfo: Vec::new(),
        pred_ok: false,
        unique: info.unique,
        primary: index.index.as_ref().is_some_and(|i| i.primary),
        nullsnotdistinct: info.row.bool(pg_index::INDNULLSNOTDISTINCT)?,
        immediate: info.row.bool(pg_index::INDIMMEDIATE)?,
        disabled: false,
        hypothetical: false,
        am,
        extension,
        options: options(&index)?,
    };
    found.indextlist = index_tlist(&found, table, rel.relid)?;
    for column in 0..found.ncolumns {
        let can = !partitioned && can_return(p.s, &found, column)?;
        found.canreturn.push(can);
    }
    if has_storage(index.kind) {
        size_index(p.s, (table, &index), &mut found, rel.tuples)?;
    }
    Ok(Some(found))
}

/// The families that say how an index orders: its own for a B-tree and, for a method that a client made, those that order by its
/// `<` operators. Without one for each column the index gives no order.
fn sort_families(
    s: &mut Session,
    method: Oid,
    families: &[Oid],
    types: &[Oid],
) -> SqlResult<Vec<Oid>> {
    if method == pg_am::BTREE_AM_OID {
        return Ok(families.to_vec());
    }
    let mut found = Vec::with_capacity(families.len());
    for (family, of) in families.iter().zip(types) {
        let less = CompareType::CompareLt;
        let operator = get_opfamily_member_for_cmptype(s, *family, *of, *of, less)?;
        let orders =
            if operator.is_valid() { get_ordering_op_properties(s, operator)? } else { None };
        match orders {
            Some((family, taken, compare)) if taken == *of && compare == less => found.push(family),
            _ => return Ok(Vec::new()),
        }
    }
    Ok(found)
}

/// The options a table or an index was made with.
fn options(rel: &Relation) -> SqlResult<Vec<(String, String)>> {
    rel.row.get(pg_class::RELOPTIONS).map_or(Ok(Vec::new()), read_options)
}

/// An option that is a whole number, if the relation has it.
pub(super) fn option_number(rel: &Relation, name: &str) -> SqlResult<Option<i32>> {
    Ok(options(rel)?.iter().find(|(given, _)| given == name).and_then(|(_, v)| v.parse().ok()))
}

/// The names and the values of an array of options.
pub fn read_options(given: &Datum) -> SqlResult<Vec<(String, String)>> {
    let layout =
        ElementLayout::builtin(TEXTOID).ok_or_else(|| SqlError::internal("text has no layout"))?;
    let mut found = Vec::new();
    for option in Array::from_datum(given, layout)?.values.iter().flatten() {
        let (name, value) = option.as_str()?.split_once('=').unwrap_or((option.as_str()?, ""));
        found.push((name.to_owned(), value.to_owned()));
    }
    Ok(found)
}

/// `index_can_return`: whether a column can be given back from the index.
fn can_return(s: &mut Session, index: &IndexOptInfo, column: usize) -> SqlResult<bool> {
    let class = (index.opfamily.get(column), index.opcintype.get(column));
    Ok(match index.method {
        pg_am::BTREE_AM_OID => true,
        pg_am::SPGIST_AM_OID => match class {
            (Some(family), Some(of)) => {
                let config = opfamily_proc(s, *family, *of, *of, SPGIST_CONFIG)?;
                let expr = index.indextlist.first().and_then(entry).and_then(|e| e.expr.as_ref());
                let attribute = expr.map_or(Ok(*of), |expr| expr_type(s, expr))?;
                let args = [Some(PLACEHOLDER), Some(PLACEHOLDER)];
                let answer = SpgConfig { attribute, ..SpgConfig::default() };
                let collation = index.indexcollations[column];
                call(s, config, collation, &args, &None, answer)?.1.can_return_data
            }
            _ => true,
        },
        pg_am::GIST_AM_OID => match class {
            (Some(family), Some(of)) => {
                !opfamily_proc(s, *family, *of, *of, GIST_COMPRESS)?.is_valid()
                    || opfamily_proc(s, *family, *of, *of, GIST_FETCH)?.is_valid()
            }
            // One that is only included is kept as it is.
            _ => true,
        },
        _ => false,
    })
}

/// The condition of an index with its constants worked out: `RelationGetIndexPredicate`. One that is always met is none.
pub fn worked_index_predicate(s: &mut Session, index: &IndexInfo) -> SqlResult<Vec<Node>> {
    let kept = index_predicate(index)?;
    if kept.is_empty() {
        return Ok(kept);
    }
    let whole = eval_const_expressions(s, None, None, ands_explicit(kept))?;
    Ok(ands_implicit(Some(canonicalize_qual(s, whole, false)?)))
}

/// The expressions a column of `pg_index` holds, of the table with a number in the query.
pub(super) fn expressions(
    p: &mut Planner<'_>,
    root: RootId,
    row: &teseladb_rel_core::Row,
    column: i16,
    relid: i32,
) -> SqlResult<Vec<Node>> {
    let Some(text) = row.get(column) else { return Ok(Vec::new()) };
    let read = from_text::<Node>(text.as_str()?);
    let mut node = read.map_err(|e| SqlError::internal(format!("{e:?}")))?;
    if relid != 1 {
        change_var_nodes(&mut node, 1, relid, 0)?;
    }
    let Node::List(all) = node else {
        // A condition is kept as a clause (`RelationGetIndexPredicate`).
        let whole = eval_const_expressions(p.s, Some(&mut p.st.view(root)), None, node)?;
        return Ok(ands_implicit(Some(canonicalize_qual(p.s, whole, false)?)));
    };
    let mut worked = Vec::with_capacity(all.len());
    for one in all {
        worked.push(eval_const_expressions(p.s, Some(&mut p.st.view(root)), None, one)?);
    }
    Ok(worked)
}

/// `build_index_tlist`: the columns of an index as the ones of its table.
fn index_tlist(index: &IndexOptInfo, table: &Relation, relid: i32) -> SqlResult<Vec<Node>> {
    let mut expressions = index.indexprs.iter();
    let mut list = Vec::with_capacity(index.ncolumns);
    for (i, key) in index.indexkeys.iter().enumerate() {
        let expr = match key {
            0 => expressions
                .next()
                .cloned()
                .ok_or_else(|| SqlError::internal("wrong number of index expressions"))?,
            key => {
                let column = table
                    .desc
                    .attribute(*key)
                    .ok_or_else(|| SqlError::internal(format!("invalid attribute number {key}")))?;
                Var {
                    varno: relid,
                    varattno: *key,
                    vartype: column.type_oid,
                    vartypmod: column.type_mod,
                    varcollid: column.collation,
                    varnosyn: relid as u32,
                    varattnosyn: *key,
                    location: -1,
                    ..Var::default()
                }
                .into()
            }
        };
        list.push(
            TargetEntry { expr: Some(expr), resno: i as i16 + 1, ..Default::default() }.into(),
        );
    }
    Ok(list)
}

/// `BTEQUALIMAGE_PROC`.
const EQUAL_IMAGE: i16 = 4;
/// What the place of a row takes in an entry of several.
const PLACE: f64 = 6.0;
/// How a table is locked that is already locked.
const NO_LOCK: i32 = 0;

/// How many entries a tree has when each keeps the places of all the rows with its values (`_bt_dedup_pass`). `None` when it
/// cannot (`_bt_allequalimage`) or it is not known how many values there are.
fn shared_entries(
    s: &mut Session,
    table: &Relation,
    info: &IndexOptInfo,
) -> SqlResult<Option<f64>> {
    if info.method != pg_am::BTREE_AM_OID || info.ncolumns != info.nkeycolumns {
        return Ok(None);
    }
    let mut all = 1.0;
    for column in 0..info.nkeycolumns {
        let (family, on) = (info.opfamily[column], info.opcintype[column]);
        let whose = match info.indexkeys[column] {
            0 => (info.indexoid, column as i16 + 1),
            attno => (table.oid, attno),
        };
        let key = [whose.0.into(), whose.1.into(), false.into()];
        let Some(row) = s.lookup(CacheId::Statrelattinh, &key)? else { return Ok(None) };
        let distinct = f64::from(row.need(pg_statistic::STADISTINCT)?.as_f32()?);
        if distinct == 0.0 {
            return Ok(None);
        }
        let function = opfamily_proc(s, family, on, on, EQUAL_IMAGE)?;
        if !function.is_valid() {
            return Ok(None);
        }
        let alike = s.call(function, info.indexcollations[column], &[Some(on.into())])?;
        if !alike.map_or(Ok(false), |alike| alike.as_bool())? {
            return Ok(None);
        }
        // Less than zero is a part of the rows.
        all *= if distinct < 0.0 { -distinct * info.tuples } else { distinct };
    }
    Ok(Some(all.min(info.tuples)))
}

/// The pages, the entries and the height of an index. The entries of the primary key are the rows (D-252), and an index just made
/// has no size yet: the pages are then those its columns would take.
fn size_index(
    s: &mut Session,
    (table, index): (&Relation, &Rc<Relation>),
    info: &mut IndexOptInfo,
    rows: f64,
) -> SqlResult<()> {
    let primary = index.index.as_ref().is_some_and(|i| i.primary);
    let (pages, tuples, _) = estimate_rel_size(s, index, None)?;
    info.tuples = if info.indpred.is_empty() { rows } else { tuples.min(rows) };
    let width = (relation_data_width(s, index.oid, &index.desc, None)? + 7) / 8 * 8 + ENTRY_HEADER;
    info.pages = if primary || pages == 0.0 {
        let mut bytes = info.tuples * f64::from(width);
        if let Some(distinct) = shared_entries(s, table, info)? {
            bytes = bytes.min(distinct * f64::from(width) + info.tuples * PLACE);
        }
        let mut level = (bytes / LEAF).ceil();
        // The first page says where the root is, and the levels above the entries have their own.
        let mut all = 1.0 + level;
        while level > 1.0 {
            level = (level / FANOUT).ceil();
            all += level;
        }
        all
    } else {
        pages
    };
    if info.method == pg_am::BTREE_AM_OID {
        // Above the pages with the entries there is a level for each time they do not go in one.
        let mut level = (info.pages - 1.0).max(1.0);
        info.tree_height = 0;
        while level > 1.0 {
            level = (level / FANOUT).ceil();
            info.tree_height += 1;
        }
    }
    Ok(())
}

/// The type, the modifier and the collation of a column of a table by its number, those of the system too.
pub fn column_type(table: &Relation, attno: i16) -> SqlResult<(Oid, i32, Oid)> {
    use teseladb_rel_core::ids::pg_type;
    if attno > 0 {
        let found = table.desc.attribute(attno).map(|c| (c.type_oid, c.type_mod, c.collation));
        return found
            .ok_or_else(|| SqlError::internal(format!("invalid attribute number {attno}")));
    }
    let of = match attno {
        -1 => pg_type::TIDOID,
        -2 | -4 => pg_type::XIDOID,
        -3 | -5 => pg_type::CIDOID,
        -6 => pg_type::OIDOID,
        _ => {
            return Err(SqlError::internal(format!(
                "invalid system attribute number {attno} of {}",
                pg_attribute::ATTRIBUTE_RELATION_ID
            )));
        }
    };
    Ok((of, -1, Oid::INVALID))
}
