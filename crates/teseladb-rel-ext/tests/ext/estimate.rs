//! How many rows the planner takes the conditions of the extensions to give: the statistics and the numbers are those of the
//! reference for a table of 2000 arrays (`floor(random()^2 * 40)`, up to 6 in each, and one null in ten).

use teseladb_rel_core::ids::pg_type::{FLOAT4OID, INT4ARRAYOID, INT4OID};
use teseladb_rel_core::ids::{
    pg_class, pg_depend, pg_extension, pg_language, pg_proc, pg_statistic, pg_type,
};
use teseladb_rel_core::{Datum, Oid, Row, functions};
use teseladb_rel_ext::intarray::EXTENSION;
use teseladb_rel_nodes::{JoinType, Node, RTEKind, RTEPermissionInfo, RangeTblEntry, Var};
use teseladb_rel_plan::info::rel::RelOptInfo;
use teseladb_rel_plan::info::{Planner, Root, RootId, State};
use teseladb_rel_plan::selfuncs::{EstimateArgs, call_estimator, clamp_row_est};
use teseladb_rel_plan::util::make::constant;
use teseladb_rel_testkit::vector;

use crate::common::{Library, text};

const ROWS: f64 = 2000.0;
const NULLS: f32 = 0.1;
/// How often each of the numbers from 0 to 39 is in the rows, and then the least, the most and the nulls.
const FREQUENCIES: [f32; 43] = [
    0.36944443,
    0.17944445,
    0.14722222,
    0.12555556,
    0.10166667,
    0.085,
    0.082777776,
    0.083333336,
    0.07111111,
    0.075555556,
    0.057777777,
    0.072222225,
    0.07055555,
    0.06111111,
    0.057777777,
    0.057777777,
    0.055,
    0.055,
    0.04777778,
    0.04611111,
    0.049444444,
    0.05111111,
    0.055,
    0.056111112,
    0.040555555,
    0.04777778,
    0.045555554,
    0.044444446,
    0.046666667,
    0.04888889,
    0.046666667,
    0.043333333,
    0.042777777,
    0.04,
    0.033333335,
    0.036666665,
    0.038333334,
    0.04,
    0.035,
    0.038333334,
    0.00055555557,
    0.36944443,
    0.0,
];

struct Table {
    library: Library,
    function: Oid,
    query: Oid,
    state: State,
    root: RootId,
}

/// Says that an object is of an extension.
fn belongs(library: &mut Library, class: Oid, object: Oid, extension: Oid) {
    let s = &mut library.kit.session;
    let row = Row(vec![
        Some(class.into()),
        Some(object.into()),
        Some(0.into()),
        Some(pg_extension::EXTENSION_RELATION_ID.into()),
        Some(extension.into()),
        Some(0.into()),
        Some(b'e'.into()),
    ]);
    s.catalog().insert(s, pg_depend::DEPEND_RELATION_ID, row).unwrap();
}

fn statistics(table: Oid) -> Row {
    let mut row = Row(vec![None; pg_statistic::NATTS_PG_STATISTIC as usize]);
    let mut set = |attnum: i16, value: Datum| row.0[attnum as usize - 1] = Some(value);
    set(pg_statistic::STARELID, table.into());
    set(pg_statistic::STAATTNUM, 1i16.into());
    set(pg_statistic::STAINHERIT, false.into());
    set(pg_statistic::STANULLFRAC, NULLS.into());
    set(pg_statistic::STAWIDTH, 33.into());
    set(pg_statistic::STADISTINCT, (-0.6f32).into());
    for slot in 0..5 {
        set(pg_statistic::STAKIND1 + slot, 0i16.into());
        set(pg_statistic::STAOP1 + slot, Oid::INVALID.into());
        set(pg_statistic::STACOLL1 + slot, Oid::INVALID.into());
    }
    let elements: Vec<i32> = (0..40).collect();
    set(pg_statistic::STAKIND1, (pg_statistic::STATISTIC_KIND_MCELEM as i16).into());
    set(pg_statistic::STAVALUES1, vector(INT4OID, &elements));
    set(pg_statistic::STANUMBERS1, vector(FLOAT4OID, &FREQUENCIES));
    row
}

impl Table {
    /// A table whose only column is of arrays, and the extension as its scripts leave it.
    fn new(with_statistics: bool) -> Table {
        Table::with_function(with_statistics, functions::F_ARRAYCONTSEL, "_int_matchsel")
    }

    /// The same with the function that estimates, which is made as one of the server.
    fn with_function(with_statistics: bool, like: Oid, name: &str) -> Table {
        let mut library = Library::new(&EXTENSION);
        let table = library.kit.table("m", &[("a", INT4ARRAYOID)], &[]);
        let query = library.add_type(
            INT4ARRAYOID,
            &[(pg_type::TYPNAME, "query_int".into()), (pg_type::TYPELEM, Oid::INVALID.into())],
        );
        let s = &mut library.kit.session;
        let procedures = pg_proc::PROCEDURE_RELATION_ID;
        let function = s.catalog().new_oid(s, procedures).unwrap();
        let like = [(pg_proc::OID, like.into())];
        let row = (*s.catalog().scan(s, procedures, &like).unwrap().remove(0)).clone();
        let row = row
            .with(pg_proc::OID, Some(function.into()))
            .with(pg_proc::PRONAME, Some(name.into()))
            .with(pg_proc::PROLANG, Some(pg_language::CLANGUAGE_ID.into()))
            .with(pg_proc::PROSRC, Some(name.into()))
            .with(pg_proc::PROBIN, Some("$libdir/_int".into()));
        s.catalog().insert(s, procedures, row).unwrap();
        if with_statistics {
            let relation = pg_statistic::STATISTIC_RELATION_ID;
            s.catalog().insert(s, relation, statistics(table)).unwrap();
        }
        let extension = Oid(90_000);
        belongs(&mut library, procedures, function, extension);
        belongs(&mut library, pg_type::TYPE_RELATION_ID, query, extension);

        let mut state = State::default();
        let mut root = Root::default();
        let entry = RangeTblEntry {
            rtekind: RTEKind::RteRelation,
            relid: table,
            relkind: pg_class::RELKIND_RELATION,
            perminfoindex: 1,
            ..RangeTblEntry::default()
        };
        root.parse.rtable = vec![entry.into()];
        let info = RTEPermissionInfo { relid: table, ..RTEPermissionInfo::default() };
        root.parse.rteperminfos = vec![info.into()];
        let rel = RelOptInfo {
            relid: 1,
            tuples: ROWS,
            relids: [1].into_iter().collect(),
            ..RelOptInfo::default()
        };
        root.simple_rels = vec![None, Some(state.add_rel(rel))];
        let root = state.add_root(root);
        Table { library, function, query, state, root }
    }

    fn constant(&mut self, of: Oid, value: Option<Datum>) -> Node {
        constant(&mut self.library.kit.session, of, -1, Oid::INVALID, value).unwrap().into()
    }

    /// The condition as a constant.
    fn asked(&mut self, query: &str) -> Node {
        let value = self.library.call("bqarr_in", &[text(query)], &[]).unwrap();
        self.constant(self.query, value)
    }

    fn rows(&mut self, args: Vec<Node>) -> f64 {
        clamp_row_est(self.part(args, "restriction") * ROWS)
    }

    fn part(&mut self, args: Vec<Node>, kind: &str) -> f64 {
        let args = EstimateArgs {
            root: self.root,
            operator: Oid(90_001),
            collation: Oid::INVALID,
            args,
            var_relid: 0,
            jointype: JoinType::JoinInner,
            sjinfo: None,
        };
        let p = &mut Planner { s: &mut self.library.kit.session, st: &mut self.state };
        call_estimator(p, self.function, args, kind).unwrap()
    }
}

fn column(of: Oid) -> Node {
    Var { varno: 1, varattno: 1, vartype: of, vartypmod: -1, ..Var::default() }.into()
}

#[test]
fn a_query_of_integers_gives_the_rows_the_reference_says() {
    let mut table = Table::new(true);
    for (query, expected) in [
        ("1", 323.0),
        ("0&1", 119.0),
        ("0|1|2", 1006.0),
        ("!0", 1135.0),
        ("!0&(3|39)", 181.0),
        ("500", 1.0),
    ] {
        let query = table.asked(query);
        assert_eq!(table.rows(vec![column(INT4ARRAYOID), query.clone()]), expected);
        assert_eq!(table.rows(vec![query, column(INT4ARRAYOID)]), expected);
    }
    // With a null there is no row, which a plan has as one.
    let null = table.constant(table.query, None);
    assert_eq!(table.rows(vec![column(INT4ARRAYOID), null]), 1.0);
}

#[test]
fn what_is_not_a_query_over_a_column_is_taken_for_an_equality() {
    let mut table = Table::new(true);
    let equality = 10.0;
    let query = table.asked("0");
    let number = table.constant(INT4OID, Some(0.into()));
    for args in [
        vec![column(INT4ARRAYOID), number],
        vec![column(INT4ARRAYOID), column(table.query)],
        vec![column(table.query), query.clone()],
        vec![query.clone(), query],
    ] {
        assert_eq!(table.rows(args), equality);
    }
    let mut table = Table::new(false);
    let query = table.asked("0");
    assert_eq!(table.rows(vec![column(INT4ARRAYOID), query]), equality);
}

/// The elements of an array, and the rows with the column before the operator and after it.
type Case = (&'static [i32], f64, f64);

/// The operators of the extension over arrays give the rows of those of the server.
#[test]
fn the_operators_of_sets_give_the_rows_the_reference_says() {
    let cases: [(&str, &[Case]); 3] = [
        ("_int_overlap_sel", &[(&[1], 323.0, 323.0), (&[0, 3], 808.0, 808.0), (&[500], 1.0, 1.0)]),
        ("_int_contains_sel", &[(&[1], 323.0, 9.0), (&[0, 3], 83.0, 9.0), (&[500], 1.0, 9.0)]),
        ("_int_contained_sel", &[(&[1], 9.0, 323.0), (&[0, 3], 9.0, 83.0)]),
    ];
    for (name, cases) in cases {
        let mut table = Table::with_function(true, functions::F_ARRAYCONTSEL, name);
        for (elements, column_first, column_last) in cases {
            let array = table.constant(INT4ARRAYOID, Some(vector(INT4OID, elements)));
            let first = table.rows(vec![column(INT4ARRAYOID), array.clone()]);
            let last = table.rows(vec![array, column(INT4ARRAYOID)]);
            assert_eq!((first, last), (*column_first, *column_last), "{name} {elements:?}");
        }
    }
}

#[test]
fn a_join_of_sets_gives_the_part_the_reference_says() {
    let joined = functions::F_ARRAYCONTJOINSEL;
    for (name, part) in [
        ("_int_overlap_joinsel", 0.01),
        ("_int_contains_joinsel", 0.005),
        ("_int_contained_joinsel", 0.005),
    ] {
        let mut table = Table::with_function(true, joined, name);
        assert_eq!(table.part(vec![column(INT4ARRAYOID), column(INT4ARRAYOID)], "join"), part);
    }
}
