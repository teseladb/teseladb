//! A session in memory whose objects this crate drops.

mod analysis;
mod cluster;
mod extensions;
mod kept;
pub(crate) mod script;
mod variables;

use std::rc::Rc;

use teseladb_rel_catalog::RelCatalog;
use teseladb_rel_catalog::bootstrap::initial;
use teseladb_rel_catalog::forms::PgAttribute;
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::lease::{Leases, MemoryHost};
use teseladb_rel_catalog::lsyscache::get_type;
use teseladb_rel_core::error::Severity;
use teseladb_rel_core::{FnTable, Oid, Row, Services, Session, SqlError, SqlResult, TupleDesc};
use teseladb_rel_lang::utility::Command;
use teseladb_rel_nodes::hooks::{
    CommandTag, ExpressionFacts, SettingName, Settings, WrittenNumbers,
};
use teseladb_rel_nodes::pipeline::{Collect, ParamTypes, Params, Pipeline, TopLevel};
use teseladb_rel_nodes::{CmdType, Node, PlannedStmt};
use teseladb_rel_plan::util::clauses::check_functions;
use teseladb_rel_plan::util::const_fold::mutable_after_planning;
use teseladb_rel_testkit::Kit;

pub(crate) fn kit() -> Kit {
    let initial = initial().expect("the initial catalogs");
    let versions = Rc::new(Leases::new(Rc::new(MemoryHost::new())));
    let catalog = RelCatalog::new(&initial, versions).expect("the catalogs");
    let mut kit = Kit::with_catalogs(&[], initial.tables, |services| Services {
        catalog: Rc::new(catalog),
        ..services
    });
    let s = &kit.session;
    let mut functions = FnTable::default();
    teseladb_rel_types::register(&mut functions);
    teseladb_rel_data::register(&mut functions);
    teseladb_rel_catalog::register(&mut functions);
    teseladb_rel_lang::register(&mut functions);
    teseladb_rel_parse::register(&mut functions);
    crate::register(&mut functions);
    extensions::EXTENSIONS.iter().for_each(|e| functions.add_extension(e));
    functions.add(teseladb_rel_plan::selfuncs::FUNCTIONS);
    let services = Services {
        catalog: s.catalog(),
        store: s.store(),
        txn: s.txn(),
        env: s.env(),
        spi: teseladb_rel_exec::spi(),
    };
    let (user, database) = (s.user, s.database);
    let variables = *kit.session.slot::<Settings>();
    kit.session = Session::new(services, Rc::new(functions), user, database);
    *kit.session.slot::<Settings>() = variables;
    teseladb_rel_types::prepare(&mut kit.session);
    teseladb_rel_data::prepare(&mut kit.session);
    teseladb_rel_parse::prepare(&mut kit.session);
    teseladb_rel_plan::prepare(&mut kit.session);
    teseladb_rel_lang::prepare(&mut kit.session);
    analysis::install(&mut kit.session);
    kept::install(&mut kit.session);
    *kit.session.slot::<ExpressionFacts>() =
        ExpressionFacts { mutable: mutable_after_planning, functions: check_functions };
    *kit.session.slot::<SettingName>() = SettingName(variables::known);
    crate::install(&mut kit.session);
    let stages = kit.session.slot::<Pipeline>();
    stages.utility = |s, plan, text, params, dest| {
        if let Some(Node::VariableSetStmt(stmt)) = &plan.utility_stmt {
            return variables::set(s, stmt);
        }
        let command = Command { plan, text, params: &params, atomic: true };
        match teseladb_rel_lang::utility::process(s, &command, dest)? {
            Some(done) => Ok(done),
            None => crate::process_utility(s, plan, text, params, dest),
        }
    };
    stages.execute = teseladb_rel_exec::execute;
    stages.evaluate = teseladb_rel_exec::evaluate;
    stages.insert = teseladb_rel_exec::insert;
    stages.rewrite = |_, query| Ok(vec![query]);
    *kit.session.slot::<CommandTag>() = CommandTag(Node::tag);
    let numbers = kit.session.slot::<WrittenNumbers>();
    numbers.real = |text| Ok(text.trim().parse().ok());
    numbers.int = |text| Ok(text.trim().parse::<f64>().ok().map(|v| v.round_ties_even() as i32));
    kit
}

/// Runs the statements of a text, one after another, until one fails.
pub(crate) fn run(s: &mut Session, text: &str) -> SqlResult<()> {
    rows(s, text).map(|_| ())
}

/// The same, with the rows of the queries, one in each line.
pub(crate) fn rows(s: &mut Session, text: &str) -> SqlResult<String> {
    let mut out = String::new();
    for raw in teseladb_rel_parse::parse(s, text)? {
        let stages = *s.slot::<Pipeline>();
        let params: Params = Rc::from([]);
        if let Some(
            Node::SelectStmt(_) | Node::InsertStmt(_) | Node::UpdateStmt(_) | Node::DeleteStmt(_),
        ) = raw.stmt
        {
            let query = (stages.analyze)(s, &raw, text, &mut ParamTypes::default())?;
            let plan = (stages.plan)(s, query, 0, None)?;
            let mut found = Collect::default();
            let mut course = (stages.execute)(s, Rc::new(plan), params)?;
            course.run(s, true, 0, &mut found)?;
            course.finish(s)?;
            for row in &found.rows {
                out += &shown(s, &found.desc, row)?;
            }
        } else {
            let plan = PlannedStmt {
                command_type: CmdType::CmdUtility,
                utility_stmt: raw.stmt,
                stmt_location: raw.stmt_location,
                stmt_len: raw.stmt_len,
                ..PlannedStmt::default()
            };
            *s.slot::<TopLevel>() = TopLevel(true);
            (stages.utility)(s, &plan, text, params, &mut Collect::default())?;
        }
        increment(s)?;
    }
    Ok(out)
}

/// The values of a row as text, as the client of the reference writes them without alignment.
fn shown(s: &mut Session, desc: &TupleDesc, row: &Row) -> SqlResult<String> {
    let mut values = Vec::new();
    for (column, value) in desc.attributes.iter().zip(&row.0) {
        let Some(value) = value else {
            values.push(String::new());
            continue;
        };
        let output = s.type_info(column.type_oid)?.io[1];
        let text = s.call(output, Oid::INVALID, &[Some(value.clone())])?;
        values.push(text.expect("a text").as_str()?.to_owned());
    }
    Ok(values.join("|") + "\n")
}

/// The error of a text as a client sees it.
pub(crate) fn fails(s: &mut Session, text: &str) -> String {
    let error = run(s, text).expect_err(text);
    let mut out = error.message.clone();
    for (label, more) in [("DETAIL", &error.fields.detail), ("HINT", &error.fields.hint)] {
        if let Some(more) = more {
            out += &format!("\n{label}: {more}");
        }
    }
    out
}

/// What the client was told since the last time.
pub(crate) fn told(kit: &Kit) -> Vec<String> {
    kit.notices.borrow_mut().drain(..).map(|n| n.message.clone()).collect()
}

/// What the client is shown of an error or of a notice.
fn said(level: &str, of: &SqlError) -> String {
    let mut out = format!("{level}:  {}\n", of.message);
    for (label, more) in [("DETAIL", &of.fields.detail), ("HINT", &of.fields.hint)] {
        if let Some(more) = more {
            out += &format!("{label}:  {more}\n");
        }
    }
    out
}

/// The same as [`told`], with all that is shown. A client does not ask for the detail of the server.
pub(crate) fn told_all(kit: &Kit) -> Vec<String> {
    let all = kit.notices.borrow_mut().drain(..).collect::<Vec<_>>();
    let shown = all.iter().filter(|n| !matches!(n.severity, Severity::Debug(_)));
    shown
        .map(|n| said(if n.severity == Severity::Warning { "WARNING" } else { "NOTICE" }, n))
        .collect()
}

/// A column with what its type gives it.
pub(crate) fn column(s: &mut Session, name: &str, type_oid: Oid) -> PgAttribute {
    let of = get_type(s, type_oid).expect("the type");
    PgAttribute {
        attname: name.to_owned(),
        atttypid: type_oid,
        attlen: of.typlen,
        atttypmod: -1,
        attbyval: of.typbyval,
        attalign: of.typalign,
        attstorage: of.typstorage,
        attislocal: true,
        attcollation: of.typcollation,
        ..PgAttribute::default()
    }
}
