//! Translated from the cursors of executor/spi.c of the reference (see NOTICE): the statements that the functions keep and
//! their cursors, which are the portals of the session.

use std::rc::Rc;

use teseladb_rel_core::services::{FetchDirection, Snapshot};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, TupleDesc, states};
use teseladb_rel_nodes::kept::{CursorDefinition, KeptStatement, Portals};
use teseladb_rel_nodes::pipeline::{Dest, ParamTypes, Params};
use teseladb_rel_nodes::{self as nodes, CURSOR_OPT_SCROLL, PlannedStmt, RawStmt};

use super::cursor::{self, undefined};
use super::{Definition, Portal, Same};
use crate::prepare::Source;

impl KeptStatement for Source {
    fn tag(&self) -> &'static str {
        self.tag
    }

    fn desc(&self) -> Option<Rc<TupleDesc>> {
        Source::desc(self)
    }

    fn plans(&self, s: &mut Session, params: &Params) -> SqlResult<Vec<Rc<PlannedStmt>>> {
        Source::plans(self, s, params)
    }
}

fn keep(
    s: &mut Session,
    raw: RawStmt,
    text: &str,
    types: &[Oid],
) -> SqlResult<Rc<dyn KeptStatement>> {
    let types = ParamTypes { types: types.to_vec(), fixed: true };
    Ok(Rc::new(Source::new(s, Some(raw), text, types, 0)?))
}

/// `CreatePortal` of `SPI_cursor_open_internal`, which comes before the plan.
pub fn reserve(s: &mut Session, name: Option<&str>) -> SqlResult<Option<String>> {
    let definition = Definition::default();
    let portal = match name.filter(|n| !n.is_empty()) {
        Some(name) => super::create(s, name, Same::Fail, definition)?,
        None => super::create_unnamed(s, definition)?,
    };
    portal.is_reserved.set(true);
    Ok(Some(portal.name.to_string()))
}

fn open(s: &mut Session, cursor: CursorDefinition) -> SqlResult<String> {
    let CursorDefinition { name, text, tag, statements, params, options, snapshot } = cursor;
    let options = cursor::moves(s, options, &statements)?;
    let locks = matches!(&statements[..], [plan] if !plan.row_marks.is_empty());
    let definition =
        Definition { text, tag, statements, params, options, visible: true, prepared: None };
    let reserved = name.as_deref().and_then(|name| super::get(s, name));
    if let Some(reserved) = reserved.filter(|p| p.is_reserved.get()) {
        super::forget(s, &reserved);
    }
    let portal = match name.filter(|n| !n.is_empty()) {
        Some(name) => super::create(s, &name, Same::Fail, definition)?,
        None => super::create_unnamed(s, definition)?,
    };
    let started = start(s, &portal, options & CURSOR_OPT_SCROLL != 0 && locks, snapshot);
    if started.is_err() {
        portal.fail();
    }
    started.map(|()| portal.name.to_string())
}

fn start(s: &mut Session, portal: &Portal, refused: bool, at: Snapshot) -> SqlResult<()> {
    if refused {
        let message = "DECLARE SCROLL CURSOR ... FOR UPDATE/SHARE is not supported";
        let detail = "Scrollable cursors must be READ ONLY.";
        return Err(SqlError::unsupported(message).detail(detail));
    }
    super::run::start_at(s, portal, Some(at))
}

fn need(s: &mut Session, name: &str) -> SqlResult<Rc<Portal>> {
    super::get(s, name).ok_or_else(|| undefined(name))
}

fn fetch(
    s: &mut Session,
    name: &str,
    direction: FetchDirection,
    count: i64,
    dest: Option<&mut dyn Dest>,
) -> SqlResult<u64> {
    let portal = need(s, name)?;
    let direction = match direction {
        FetchDirection::Forward => nodes::FetchDirection::FetchForward,
        FetchDirection::Backward => nodes::FetchDirection::FetchBackward,
        FetchDirection::Absolute => nodes::FetchDirection::FetchAbsolute,
        FetchDirection::Relative => nodes::FetchDirection::FetchRelative,
    };
    super::run_fetch(s, &portal, direction, count, dest)
}

fn desc(s: &mut Session, name: &str) -> SqlResult<Rc<TupleDesc>> {
    let desc = need(s, name)?.desc();
    desc.ok_or_else(|| {
        let message = format!("cursor \"{name}\" gives no rows");
        SqlError::new(states::INVALID_CURSOR_STATE, message)
    })
}

fn close(s: &mut Session, name: &str) -> SqlResult<()> {
    let portal = need(s, name)?;
    super::drop_portal(s, &portal)
}

/// What the functions use of the session.
pub fn portals() -> Portals {
    Portals {
        keep,
        open,
        fetch,
        desc,
        close,
        is_open: |s, name| super::get(s, name).is_some(),
        pin: |s, name, pinned| super::pin(&*need(s, name)?, pinned),
        hold_pinned: super::hold_pinned,
    }
}

#[cfg(test)]
mod tests {
    use teseladb_rel_core::{Datum, Row, Severity};
    use teseladb_rel_nodes::hooks::ParseContext;
    use teseladb_rel_nodes::pipeline::Pipeline;
    use teseladb_rel_nodes::{CURSOR_OPT_HOLD, CURSOR_OPT_NO_SCROLL, CURSOR_OPT_SCROLL};
    use teseladb_rel_txn::xact::block;

    use super::*;
    use crate::testing::{Client, talker};

    #[derive(Default)]
    struct Numbers(Vec<i32>);

    impl Dest for Numbers {
        fn start(&mut self, _: &mut Session, _: &Rc<TupleDesc>) -> SqlResult<()> {
            Ok(())
        }

        fn row(&mut self, _: &mut Session, row: &Row) -> SqlResult<bool> {
            let n = row.0[0].as_ref().map(Datum::as_i32);
            self.0.push(n.expect("a number")?);
            Ok(true)
        }
    }

    /// A session inside a transaction.
    fn begun() -> Client {
        let mut c = talker();
        block::start_transaction_command(&mut c.kit.session).expect("a transaction");
        c
    }

    fn opened(s: &mut Session, name: Option<&str>, text: &str, options: i32) -> SqlResult<String> {
        let parse = s.slot::<Pipeline>().parse;
        let raw = parse(s, text)?.remove(0);
        let kept = ParseContext::default().scope(s, |s| (portals().keep)(s, raw, text, &[]))?;
        assert_eq!((kept.tag(), kept.desc().is_some()), ("SELECT", true));
        let params = Params::default();
        let statements = kept.plans(s, &params)?;
        let snapshot = s.txn().statement_snapshot(s)?;
        let (name, text) = (name.map(str::to_owned), Rc::from(text));
        let cursor =
            CursorDefinition { name, text, tag: "SELECT", statements, params, options, snapshot };
        (portals().open)(s, cursor)
    }

    fn read(s: &mut Session, name: &str, how: FetchDirection, count: i64) -> Vec<i32> {
        let mut rows = Numbers::default();
        let given = (portals().fetch)(s, name, how, count, Some(&mut rows)).expect("rows");
        assert_eq!(given, rows.0.len() as u64);
        rows.0
    }

    #[test]
    fn a_function_reads_its_cursor_by_parts() {
        let mut c = begun();
        let s = &mut c.kit.session;
        let name = opened(s, None, "rows 5", 0).expect("a cursor");
        assert_eq!(name, "<unnamed portal 1>");
        assert_eq!((portals().desc)(s, &name).expect("columns").attributes.len(), 1);
        assert_eq!(read(s, &name, FetchDirection::Forward, 2), [1, 2]);
        assert_eq!(read(s, &name, FetchDirection::Backward, 1), [1]);
        assert_eq!(read(s, &name, FetchDirection::Absolute, 4), [4]);
        assert_eq!(read(s, &name, FetchDirection::Relative, -2), [2]);
        let moved = (portals().fetch)(s, &name, FetchDirection::Forward, i64::MAX, None);
        assert_eq!(moved.expect("moved"), 3);
        (portals().close)(s, &name).expect("closed");
        assert!(!(portals().is_open)(s, &name));
        let e = (portals().close)(s, &name).expect_err("closed twice");
        assert_eq!(e.message, "cursor \"<unnamed portal 1>\" does not exist");
    }

    #[test]
    fn a_cursor_has_a_name_of_its_own_and_moves_as_it_was_told() {
        let mut c = begun();
        let s = &mut c.kit.session;
        opened(s, Some("c"), "rows 3", CURSOR_OPT_NO_SCROLL).expect("a cursor");
        let e = opened(s, Some("c"), "rows 3", 0).expect_err("a name in use");
        assert_eq!(e.message, "cursor \"c\" already exists");
        assert_eq!(read(s, "c", FetchDirection::Forward, 2), [1, 2]);
        let e = (portals().fetch)(s, "c", FetchDirection::Backward, 1, None).expect_err("backward");
        assert_eq!(e.message, "cursor can only scan forward");
    }

    /// `portals_inflight`: the plan of a cursor may run a function that closes it.
    #[test]
    fn a_cursor_whose_statement_is_being_planned_cannot_be_closed() {
        let mut c = begun();
        let s = &mut c.kit.session;
        let name = reserve(s, Some("c")).expect("a portal");
        assert_eq!(name.as_deref(), Some("c"));
        let e = (portals().close)(s, "c").expect_err("being set up");
        assert_eq!(e.message, "cannot drop portal \"c\" while it is being set up");
        super::super::drop_all(s).expect("the others closed");
        let e = reserve(s, Some("c")).expect_err("a name in use");
        assert_eq!(e.message, "cursor \"c\" already exists");
        opened(s, name.as_deref(), "rows 2", 0).expect("a cursor");
        assert_eq!(read(s, "c", FetchDirection::Forward, 2), [1, 2]);
        (portals().close)(s, "c").expect("closed");
        let name = reserve(s, None).expect("a portal");
        assert_eq!(name.as_deref(), Some("<unnamed portal 1>"));
    }

    /// What the reference tells of `MOVE` over five rows, one after another.
    #[test]
    fn going_back_to_the_start_counts_the_rows_gone_over() {
        let mut c = begun();
        let s = &mut c.kit.session;
        opened(s, Some("c"), "rows 5", CURSOR_OPT_SCROLL).expect("a cursor");
        let all = i64::MAX;
        let steps = [
            (FetchDirection::Forward, all, 5),
            (FetchDirection::Backward, all, 5),
            (FetchDirection::Forward, all, 5),
            (FetchDirection::Backward, 2, 2),
            (FetchDirection::Forward, all, 1),
            (FetchDirection::Forward, 1, 0),
            (FetchDirection::Backward, all, 5),
            (FetchDirection::Absolute, 3, 1),
            (FetchDirection::Backward, all, 2),
            (FetchDirection::Backward, all, 0),
        ];
        for (at, (how, count, gone)) in steps.into_iter().enumerate() {
            let moved = (portals().fetch)(s, "c", how, count, None).expect("moved");
            assert_eq!(moved, gone, "step {at}");
        }
    }

    #[test]
    fn a_cursor_of_a_loop_goes_on_after_its_procedure_commits() {
        let mut c = begun();
        let s = &mut c.kit.session;
        opened(s, Some("loop"), "rows 4", 0).expect("a cursor");
        opened(s, Some("other"), "rows 4", 0).expect("a cursor");
        assert_eq!(read(s, "loop", FetchDirection::Forward, 1), [1]);
        (portals().pin)(s, "loop", true).expect("pinned");
        let e = (portals().close)(s, "loop").expect_err("in use");
        assert_eq!(e.message, "cannot drop pinned portal \"loop\"");
        let e = block::commit_transaction_command(s).expect_err("not held");
        assert_eq!(
            (e.severity, &*e.message),
            (Severity::Error, "cannot commit while a portal is pinned")
        );
        (portals().hold_pinned)(s).expect("held");
        block::commit_transaction_command(s).expect("committed");
        assert!(!(portals().is_open)(s, "other"));
        block::start_transaction_command(s).expect("another transaction");
        assert_eq!(read(s, "loop", FetchDirection::Forward, 2), [2, 3]);
        // The procedure fails later: the message loop closes what it held.
        block::abort_current_transaction(s).expect("undone");
        assert!((portals().is_open)(s, "loop"));
        super::super::after_error(s).expect("closed");
        assert!(!(portals().is_open)(s, "loop"));
    }

    #[test]
    fn a_held_cursor_outlives_the_failure_of_another_statement() {
        let mut c = begun();
        let s = &mut c.kit.session;
        opened(s, Some("kept"), "rows 2", CURSOR_OPT_HOLD).expect("a cursor");
        block::commit_transaction_command(s).expect("committed");
        super::super::after_error(s).expect("nothing to close");
        assert!((portals().is_open)(s, "kept"));
    }
}
