//! What `EXPLAIN` (034) asks of the crates it cannot depend on. They fill [`Explaining`], in a slot of the session.

use std::rc::Rc;

use teseladb_rel_core::{Session, SqlError, SqlResult};

use crate::pipeline::{Dest, Params};
use crate::{
    Bitmapset, CreateTableAsStmt, ExecuteStmt, IntoClause, Node, PlannedStmt, Query, WindowAgg,
};

/// Where in a plan an expression is.
#[derive(Clone, Copy, Debug)]
pub struct PlanPlace<'a> {
    /// The node that has it.
    pub plan: &'a Node,
    /// The nodes and the `SubPlan`s over it, from the farthest to the nearest.
    pub ancestors: &'a [&'a Node],
}

/// How an expression of a plan is written.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlanStyle {
    /// Whether the columns go with the name of their table.
    pub prefix: bool,
    /// Whether the implicit conversion at the top is written.
    pub show_implicit: bool,
}

/// The texts of the expressions of a plan.
pub trait PlanTexts {
    /// The name of each table of the statement; `None` for those nothing in the plan names.
    fn names(&self) -> &[Option<Rc<str>>];
    /// `set_deparse_context_plan` and `deparse_expression`.
    fn text<'a>(
        &'a self,
        s: &mut Session,
        place: PlanPlace<'a>,
        expr: &'a Node,
        style: PlanStyle,
    ) -> SqlResult<String>;
    /// `get_window_frame_options_for_explain`: the frame of a window whose options are not the default ones.
    fn frame<'a>(
        &'a self,
        s: &mut Session,
        place: PlanPlace<'a>,
        window: &'a WindowAgg,
        prefix: bool,
    ) -> SqlResult<String>;
}

/// Gives the texts of a plan, with the numbers of the tables that it names: `select_rtable_names_for_explain` and
/// `deparse_context_for_plan_tree`.
pub type OpenTexts =
    for<'a> fn(&mut Session, &'a PlannedStmt, &Bitmapset) -> SqlResult<Box<dyn PlanTexts + 'a>>;

/// The plans of a prepared statement with the values of its parameters.
pub type Prepared =
    fn(&mut Session, &ExecuteStmt, &Params, &str) -> SqlResult<(Vec<Rc<PlannedStmt>>, Params)>;

/// The name of a variable and what it has.
pub type Setting = (String, Option<String>);

/// The memory a session has: the bytes in use, and those it took for them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(missing_docs)]
pub struct MemoryUse {
    pub used: u64,
    pub allocated: u64,
}

/// What `EXPLAIN` asks for.
#[derive(Clone, Copy)]
pub struct Explaining {
    /// 028: the texts of the expressions.
    pub texts: OpenTexts,
    /// 028: gives a query its identifier, when the session wants them (`jumble::identify`). The text is that of the statement.
    pub identify: fn(&mut Session, &mut Query, &str) -> SqlResult<()>,
    /// 036: the plans of `EXECUTE`: `ExplainExecuteQuery` up to `GetCachedPlan`.
    pub prepared: Prepared,
    /// 036: the variables that change the plans and do not have their first value, with what they have:
    /// `get_explain_guc_options`.
    pub settings: fn(&mut Session) -> SqlResult<Vec<Setting>>,
    /// 036: the memory of the session now.
    pub memory: fn(&mut Session) -> SqlResult<MemoryUse>,
    /// 037: whether the table of a `CREATE TABLE AS` is there already: `CreateTableAsRelExists`.
    pub table_exists: fn(&mut Session, &CreateTableAsStmt) -> SqlResult<bool>,
    /// 037: what makes that table and takes its rows: `CreateIntoRelDestReceiver`.
    pub new_table: for<'a> fn(&'a IntoClause) -> SqlResult<Box<dyn Dest + 'a>>,
}

macro_rules! absent {
    ($what:literal) => {
        Err(SqlError::internal(concat!("EXPLAIN has no ", $what)))
    };
}

impl Default for Explaining {
    fn default() -> Explaining {
        Explaining {
            texts: |_, _, _| absent!("texts of the expressions"),
            identify: |_, _, _| absent!("identifiers of the queries"),
            prepared: |_, _, _, _| absent!("prepared statements"),
            settings: |_| absent!("configuration variables"),
            memory: |_| absent!("count of the memory"),
            table_exists: |_, _| absent!("new tables"),
            new_table: |_| absent!("new tables"),
        }
    }
}

/// Why the next plan is made ready, in a slot that `Pipeline::execute` takes as it does with `instrument::Measure`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Purpose {
    /// To run it.
    #[default]
    Run,
    /// Only to show it: nothing outside is opened (`EXEC_FLAG_EXPLAIN_ONLY`).
    Show,
    /// The same, without the values of its parameters: they leave no partition out (`EXEC_FLAG_EXPLAIN_GENERIC`).
    ShowGeneric,
}
