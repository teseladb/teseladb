//! Translated from `pg_cursor` of utils/mmgr/portalmem.c and `pg_prepared_statement` of commands/prepare.c of the reference
//! (see NOTICE), and `DISCARD` of commands/discard.c: what a session has open, and how it forgets it.

use std::rc::Rc;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::{
    Attribute, Datum, FnCall, Oid, PgFn, Row, Session, SqlResult, TupleDesc, functions,
};
use teseladb_rel_nodes::{
    CURSOR_OPT_BINARY, CURSOR_OPT_HOLD, CURSOR_OPT_SCROLL, DiscardMode, DiscardStmt,
};
use teseladb_rel_txn::xact::block;

use crate::{guc, links, portal, prepare, temporary};

/// The functions, by `prosrc`.
pub const FUNCTIONS: &[(&str, PgFn)] =
    &[("pg_cursor", cursors), ("pg_prepared_statement", prepared_statements)];

fn desc(columns: &[(&str, Oid)]) -> Rc<TupleDesc> {
    let column = |(name, t): &(&str, Oid)| Attribute::new(*name, *t, -1, Oid::INVALID);
    Rc::new(TupleDesc::new(columns.iter().map(column).collect()))
}

fn cursors(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let visible = portal::all(s).into_iter().filter(|p| p.visible);
    let row = |p: Rc<portal::Portal>| {
        let has = |option: i32| Some(Datum::Bool(p.options & option != 0));
        Row(vec![
            Some(Datum::text(&*p.name)),
            Some(Datum::text(&*p.text)),
            has(CURSOR_OPT_HOLD),
            has(CURSOR_OPT_BINARY),
            has(CURSOR_OPT_SCROLL),
            Some(Datum::Int8(p.created)),
        ])
    };
    call.state.set.rows = Some(visible.map(row).collect());
    call.state.set.desc = Some(desc(&[
        ("name", pg_type::TEXTOID),
        ("statement", pg_type::TEXTOID),
        ("is_holdable", pg_type::BOOLOID),
        ("is_binary", pg_type::BOOLOID),
        ("is_scrollable", pg_type::BOOLOID),
        ("creation_time", pg_type::TIMESTAMPTZOID),
    ]));
    Ok(None)
}

fn types(s: &mut Session, types: impl Iterator<Item = Oid>) -> SqlResult<Datum> {
    let layout = s.type_info(pg_type::REGTYPEOID)?.layout;
    let values = types.map(|t| Some(Datum::Oid(t))).collect();
    Array::vector(pg_type::REGTYPEOID, values).to_datum(layout)
}

fn prepared_statements(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let mut rows = Vec::new();
    for p in prepare::all(s) {
        let results = match p.source.desc() {
            Some(desc) => Some(types(s, desc.attributes.iter().map(|a| a.type_oid))?),
            None => None,
        };
        let (generic, custom) = p.source.uses();
        rows.push(Row(vec![
            Some(Datum::text(&p.name)),
            Some(Datum::text(&*p.source.text)),
            Some(Datum::Int8(p.time)),
            Some(types(s, p.source.param_types.iter().copied())?),
            results,
            Some(Datum::Bool(p.from_sql)),
            Some(Datum::Int8(generic as i64)),
            Some(Datum::Int8(custom as i64)),
        ]));
    }
    call.state.set.rows = Some(rows);
    call.state.set.desc = Some(desc(&[
        ("name", pg_type::TEXTOID),
        ("statement", pg_type::TEXTOID),
        ("prepare_time", pg_type::TIMESTAMPTZOID),
        ("parameter_types", pg_type::REGTYPEARRAYOID),
        ("result_types", pg_type::REGTYPEARRAYOID),
        ("from_sql", pg_type::BOOLOID),
        ("generic_plans", pg_type::INT8OID),
        ("custom_plans", pg_type::INT8OID),
    ]));
    Ok(None)
}

/// `DISCARD`.
pub fn discard(s: &mut Session, command: &DiscardStmt, top: bool) -> SqlResult<()> {
    let links = links::of(s);
    match command.target {
        DiscardMode::DiscardPlans => prepare::reset_plans(s),
        DiscardMode::DiscardSequences => (links.reset_sequences)(s)?,
        DiscardMode::DiscardTemp => temporary::reset(s)?,
        DiscardMode::DiscardAll => {
            block::prevent_in_transaction_block(s, top, "DISCARD ALL")?;
            portal::drop_all(s)?;
            guc::set_from_client(s, "session_authorization", None, false)?;
            guc::reset_all(s)?;
            prepare::forget_all(s);
            crate::notify::unlisten(s, None);
            s.call(functions::F_PG_ADVISORY_UNLOCK_ALL, Oid::INVALID, &[])?;
            prepare::reset_plans(s);
            temporary::reset(s)?;
            (links.reset_sequences)(s)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use teseladb_rel_core::FnState;

    use super::*;
    use crate::testing::talker;

    /// The rows of a view, as the reference gives them for the same statements.
    fn rows(s: &mut Session, function: Oid) -> Vec<Row> {
        let info = s.function(function).unwrap();
        let mut state = FnState::default();
        let mut call =
            FnCall { args: &[], collation: Oid::INVALID, info: &info, state: &mut state };
        s.invoke(&mut call).unwrap();
        state.set.rows.unwrap()
    }

    fn query(s: &mut Session, text: &str) {
        let mut body = text.as_bytes().to_vec();
        body.push(0);
        crate::dispatch::handle(s, &teseladb_sqlwire::rel::frame::Message { tag: b'Q', body });
    }

    #[test]
    fn the_views_have_what_the_session_has_open() {
        let mut c = talker();
        let s = &mut c.kit.session;
        query(s, "declare b scroll cursor with hold for rows 3");
        query(s, "prepare one(int) as rows $1");
        query(s, "execute one(2)");
        let cursors = rows(s, functions::F_PG_CURSOR);
        assert_eq!(cursors.len(), 1);
        let texts: Vec<_> =
            cursors[0].0[..2].iter().flatten().map(|t| t.as_str().unwrap()).collect();
        assert_eq!(texts, ["b", "declare b scroll cursor with hold for rows 3"]);
        let marks: Vec<_> = cursors[0].0[2..5].iter().flatten().map(Datum::as_bool).collect();
        assert_eq!(marks, [Ok(true), Ok(false), Ok(true)]);
        let statements = rows(s, functions::F_PG_PREPARED_STATEMENT);
        assert_eq!(statements.len(), 1);
        let layout = s.type_info(pg_type::REGTYPEOID).unwrap().layout;
        for column in [3, 4] {
            let types = statements[0].0[column].as_ref().unwrap();
            let types = Array::from_datum(types, layout).unwrap().values;
            assert_eq!(types, [Some(Datum::Oid(pg_type::INT4OID))]);
        }
        let uses = &statements[0].0[5..];
        assert_eq!(uses, [Some(Datum::Bool(true)), Some(Datum::Int8(0)), Some(Datum::Int8(1))]);
    }
}
