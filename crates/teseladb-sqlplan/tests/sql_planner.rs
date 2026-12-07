//! From the syntax tree to the logical plan (025 FR-009, FR-018, FR-022): the tables of a catalogue, names that
//! keep their case, the paths into a document, the statements in scope and the height a plan may have.

use std::rc::Rc;
use teseladb_sqlplan::common::HashMap;

use teseladb_columns::datatypes::{DataType, Field, Fields, Schema};
use teseladb_sqlparse::ast::Statement;
use teseladb_sqlparse::depth::{MAX_HEIGHT, STACK_BYTES};
use teseladb_sqlparse::dialect::Dialect;
use teseladb_sqlparse::parser::{Parser, ParserError};
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::common::{Result, SqlError, TableReference};
use teseladb_sqlplan::expr::logical_plan::builder::table_source;
use teseladb_sqlplan::expr::planner::{
    ContextProvider, ExprPlanner, PlannerResult, RawFieldAccessExpr,
};
use teseladb_sqlplan::expr::{
    AggregateUDF, Expr, GetFieldAccess, HigherOrderUDF, ScalarUDF, TableSource, WindowUDF, lit,
};
use teseladb_sqlplan::sql::planner::SqlToRel;
use teseladb_sqlplan::sql::scope::{StatementKind, kind_of};

/// Plans a path into a document as a text that names what was reached: the functions that do it come with the
/// functions of the node, and what is tested here is what the planner asks of them.
#[derive(Debug)]
struct Paths;

impl ExprPlanner for Paths {
    fn plan_field_access(
        &self,
        expr: RawFieldAccessExpr,
        _schema: &teseladb_sqlplan::common::DFSchema,
    ) -> Result<PlannerResult<RawFieldAccessExpr>> {
        let GetFieldAccess::NamedStructField { name } = &expr.field_access else {
            return Ok(PlannerResult::Original(expr));
        };
        Ok(PlannerResult::Planned(lit(format!("field {name} of {}", expr.expr))))
    }

    fn plan_compound_identifier(
        &self,
        field: &Field,
        qualifier: Option<&TableReference>,
        nested_names: &[String],
    ) -> Result<PlannerResult<Vec<Expr>>> {
        let table = qualifier.map(|table| format!("{table}.")).unwrap_or_default();
        let path = nested_names.join(".");
        Ok(PlannerResult::Planned(lit(format!("field {path} of {table}{}", field.name()))))
    }
}

struct Catalogue {
    tables: HashMap<&'static str, Rc<dyn TableSource>>,
    options: ConfigOptions,
    planners: Vec<Rc<dyn ExprPlanner>>,
}

impl Catalogue {
    fn new() -> Self {
        let address = DataType::Struct(Fields::from(vec![
            Field::new("city", DataType::Utf8, true),
            Field::new("zip", DataType::Utf8, true),
        ]));
        let orders = Schema::new(vec![
            Field::new("id", DataType::Int32, false),
            Field::new("total", DataType::Float64, true),
            Field::new("city", DataType::Utf8, true),
            Field::new("address", address, true),
        ]);
        // A collection whose name and whose fields differ from others only in their case.
        let capital = Schema::new(vec![
            Field::new("Id", DataType::Int32, false),
            Field::new("id", DataType::Utf8, true),
        ]);
        let tables = <HashMap<_, _>>::from_iter([
            ("orders", table_source(&orders)),
            ("Orders", table_source(&capital)),
        ]);
        Self { tables, options: ConfigOptions::default(), planners: vec![Rc::new(Paths)] }
    }
}

impl ContextProvider for Catalogue {
    fn get_table_source(&self, name: TableReference) -> Result<Rc<dyn TableSource>> {
        self.tables
            .get(name.table())
            .cloned()
            .ok_or_else(|| SqlError::Plan(format!("table '{name}' not found")))
    }

    fn get_expr_planners(&self) -> &[Rc<dyn ExprPlanner>] {
        &self.planners
    }

    fn get_function_meta(&self, _name: &str) -> Option<Rc<ScalarUDF>> {
        None
    }

    fn get_higher_order_meta(&self, _name: &str) -> Option<Rc<HigherOrderUDF>> {
        None
    }

    fn get_aggregate_meta(&self, _name: &str) -> Option<Rc<AggregateUDF>> {
        None
    }

    fn get_window_meta(&self, _name: &str) -> Option<Rc<WindowUDF>> {
        None
    }

    fn get_variable_type(&self, _variable_names: &[String]) -> Option<DataType> {
        None
    }

    fn options(&self) -> &ConfigOptions {
        &self.options
    }

    fn udf_names(&self) -> Vec<String> {
        Vec::new()
    }

    fn higher_order_function_names(&self) -> Vec<String> {
        Vec::new()
    }

    fn udaf_names(&self) -> Vec<String> {
        Vec::new()
    }

    fn udwf_names(&self) -> Vec<String> {
        Vec::new()
    }
}

fn statement(sql: &str) -> Statement {
    Parser::parse_sql(&Dialect, sql).unwrap_or_else(|e| panic!("{sql}: {e}")).remove(0)
}

/// What a refused statement got: the kind of the root of its error and its text. The error itself holds what is
/// shared within a thread and does not leave the thread that planned.
#[derive(Debug)]
struct Refusal {
    kind: Kind,
    text: String,
}

#[derive(Debug, PartialEq)]
enum Kind {
    Depth,
    Plan,
    NotImplemented,
    Other,
}

impl Refusal {
    fn of(error: &SqlError) -> Self {
        let kind = match error.find_root() {
            SqlError::SQL(inner, _) if **inner == ParserError::RecursionLimitExceeded => {
                Kind::Depth
            }
            SqlError::Plan(_) => Kind::Plan,
            SqlError::NotImplemented(_) => Kind::NotImplemented,
            _ => Kind::Other,
        };
        Self { kind, text: error.to_string() }
    }
}

/// The text of the plan of a statement, or its refusal, planned where the node plans: on the stack of the
/// analysis.
fn planned(sql: impl Into<String>) -> std::result::Result<String, Refusal> {
    let sql = sql.into();
    let work = std::thread::Builder::new().stack_size(STACK_BYTES).spawn(move || {
        let catalogue = Catalogue::new();
        SqlToRel::new(&catalogue)
            .sql_statement_to_plan(statement(&sql))
            .map(|plan| plan.display_indent().to_string())
            .map_err(|error| Refusal::of(&error))
    });
    work.expect("a thread").join().expect("planning overflows no stack")
}

/// The distance operators of vectors (026 FR-052) are functions the node's vector planner writes them as; without
/// it, `<->` and `<#>` are refused by their name and `<=>` keeps its meaning.
#[test]
fn a_distance_operator_without_the_vector_planner_is_refused_by_its_name() {
    for op in ["<->", "<#>"] {
        let refusal = planned(format!("SELECT id {op} id FROM orders")).expect_err("refused");
        assert_eq!(refusal.kind, Kind::NotImplemented, "{refusal:?}");
        assert!(
            refusal.text.contains(&format!("the operator {op} takes two vectors")),
            "{refusal:?}"
        );
    }
    let spaceship = planned("SELECT id <=> id FROM orders").expect("planned");
    assert!(spaceship.contains("IS NOT DISTINCT FROM"), "{spaceship}");
}

#[test]
fn a_select_becomes_a_plan_over_the_tables_of_the_catalogue() -> std::result::Result<(), Refusal> {
    assert_eq!(
        planned("SELECT id, total FROM orders WHERE total > 10 ORDER BY id LIMIT 5")?,
        "Limit: skip=0, fetch=5\n  Sort: orders.id ASC NULLS LAST\n    Projection: orders.id, orders.total\n      Filter: orders.total > Int64(10)\n        TableScan: orders"
    );
    assert_eq!(
        planned("SELECT o.city FROM orders AS o JOIN orders AS p ON o.id = p.id")?,
        "Projection: o.city\n  Inner Join:  Filter: o.id = p.id\n    SubqueryAlias: o\n      TableScan: orders\n    SubqueryAlias: p\n      TableScan: orders"
    );
    let unknown = planned("SELECT id FROM nothing").expect_err("no such table");
    assert!(unknown.text.contains("nothing"), "{unknown:?}");
    Ok(())
}

#[test]
fn a_name_is_the_name_as_it_is_written_with_quotes_or_without_them()
-> std::result::Result<(), Refusal> {
    // `Orders` and `orders` are two tables, and `Id` and `id` two columns of the first (FR-018).
    let both = "Projection: Orders.Id, Orders.id\n  TableScan: Orders";
    assert_eq!(planned("SELECT Id, id FROM Orders")?, both);
    assert_eq!(planned(r#"SELECT "Id", "id" FROM "Orders""#)?, both);
    assert_eq!(
        planned("select Id, id from Orders")?,
        both,
        "the words of the language have no case"
    );
    assert_eq!(
        planned("SELECT id AS Total FROM orders")?,
        "Projection: orders.id AS Total\n  TableScan: orders"
    );
    assert!(planned("SELECT ID FROM Orders").is_err(), "no column is written ID");
    assert!(planned("SELECT id FROM ORDERS").is_err(), "no table is written ORDERS");
    assert!(planned("SELECT Total FROM orders").is_err(), "the column is written total");
    assert_eq!(
        planned("SELECT t.Id FROM Orders AS t WHERE t.id = 'a'")?,
        "Projection: t.Id\n  Filter: t.id = Utf8(\"a\")\n    SubqueryAlias: t\n      TableScan: Orders"
    );
    assert!(planned("SELECT T.Id FROM Orders AS t").is_err(), "the alias is written t");
    Ok(())
}

#[test]
fn a_field_of_a_subdocument_is_reached_with_a_point_or_with_brackets()
-> std::result::Result<(), Refusal> {
    let by_point = planned("SELECT address.city FROM orders")?;
    assert!(by_point.contains("field city of orders.address"), "{by_point}");
    let qualified = planned("SELECT orders.address.zip FROM orders")?;
    assert!(qualified.contains("field zip of orders.address"), "{qualified}");
    let by_brackets = planned("SELECT address['city'] FROM orders")?;
    assert!(by_brackets.contains("field city of orders.address"), "{by_brackets}");
    // A name with a point in it is one name when it is quoted.
    assert!(planned(r#"SELECT "address.city" FROM orders"#).is_err(), "no column has that name");
    Ok(())
}

#[test]
fn each_statement_in_scope_has_its_kind_and_its_plan() -> std::result::Result<(), Refusal> {
    let kinds = [
        ("SELECT 1", StatementKind::Query),
        ("WITH t AS (SELECT 1) SELECT * FROM t", StatementKind::Query),
        ("EXPLAIN SELECT 1", StatementKind::Explain),
        ("EXPLAIN ANALYZE SELECT 1", StatementKind::Explain),
        ("SHOW ALL", StatementKind::Show),
        ("SHOW TABLES", StatementKind::Show),
        ("SHOW COLUMNS FROM orders", StatementKind::Show),
        ("SHOW FUNCTIONS", StatementKind::Show),
        ("SET extra_float_digits = 3", StatementKind::Set),
        ("SET TIME ZONE 'UTC'", StatementKind::Set),
        ("BEGIN", StatementKind::Transaction),
        ("START TRANSACTION READ ONLY", StatementKind::Transaction),
        ("COMMIT", StatementKind::Transaction),
        ("ROLLBACK", StatementKind::Transaction),
        ("DISCARD ALL", StatementKind::Cleanup),
        ("DEALLOCATE ALL", StatementKind::Cleanup),
        ("RESET ALL", StatementKind::Cleanup),
    ];
    for (sql, kind) in kinds {
        assert_eq!(kind_of(&statement(sql)), kind, "{sql}");
    }
    assert_eq!(
        planned("EXPLAIN SELECT id FROM orders")?,
        "Explain\n  Projection: orders.id\n    TableScan: orders"
    );
    assert_eq!(
        planned("EXPLAIN ANALYZE SELECT id FROM orders")?,
        "Analyze\n  Projection: orders.id\n    TableScan: orders"
    );
    assert_eq!(
        planned("SET extra_float_digits = 3")?,
        r#"SetVariable: set "extra_float_digits" to "3""#
    );
    assert_eq!(
        planned("SET TIME ZONE 'UTC'")?,
        r#"SetVariable: set "teseladb.execution.time_zone" to "UTC""#
    );
    // What a statement of a transaction or of cleaning does is the connection's: it has no plan.
    for sql in ["BEGIN", "COMMIT", "ROLLBACK", "DISCARD ALL", "DEALLOCATE ALL", "RESET ALL"] {
        let refused = planned(sql).expect_err("no plan");
        assert_eq!(refused.kind, Kind::Plan, "{sql}: {refused:?}");
    }
    Ok(())
}

#[test]
fn what_is_out_of_scope_is_refused_by_its_name() {
    let recursive = planned(
        "WITH RECURSIVE r AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM r) SELECT * FROM r",
    )
    .expect_err("no recursive CTE");
    assert_eq!(recursive.kind, Kind::NotImplemented, "{recursive:?}");
    assert!(recursive.text.to_lowercase().contains("recursive"), "{recursive:?}");
    let function =
        planned("SELECT no_such_function(id) FROM orders").expect_err("no such function");
    assert!(function.text.contains("no_such_function"), "{function:?}");
}

/// FR-022: `SELECT … INTO` creates a table, so it is refused as a statement that writes, with the error class of
/// every refused statement (the server answers it with CommandNotSupported, 115, and SQLSTATE 0A000).
#[test]
fn a_select_into_is_refused_as_a_statement_that_writes() {
    for sql in [
        "SELECT id INTO copy FROM orders",
        "SELECT * INTO TEMPORARY copy FROM orders WHERE id > 1",
        "SELECT id INTO copy FROM orders ORDER BY id LIMIT 1",
    ] {
        let refusal = planned(sql).expect_err("SELECT INTO writes");
        assert_eq!(refusal.kind, Kind::NotImplemented, "{sql}: {refusal:?}");
        assert!(refusal.text.contains("SELECT INTO writes a table"), "{sql}: {refusal:?}");
    }
}

#[test]
fn a_plan_taller_than_the_tree_of_a_statement_may_be_is_an_error_of_depth()
-> std::result::Result<(), Refusal> {
    let joins = |tables: usize| {
        let more: String =
            (1..tables).map(|n| format!(" JOIN orders AS t{n} ON t0.id = t{n}.id")).collect();
        format!("SELECT t0.id FROM orders AS t0{more}")
    };
    let chained = |tables: usize| {
        let more: String =
            (1..tables).map(|n| format!(", c{n} AS (SELECT * FROM c{})", n - 1)).collect();
        format!("WITH c0 AS (SELECT * FROM orders){more} SELECT id FROM c{}", tables - 1)
    };
    // The text of neither nests anything, so the analyser reads both: the plan is what grows.
    for (what, sql) in [("joins", joins(4 * MAX_HEIGHT)), ("chained CTEs", chained(4 * MAX_HEIGHT))]
    {
        assert!(Parser::parse_sql(&Dialect, &sql).is_ok(), "{what}");
        let refused = planned(sql).expect_err(what);
        assert_eq!(refused.kind, Kind::Depth, "{what}: {refused:?}");
    }
    // A plan well under the limit is planned and shown on the stack of the analysis.
    assert_eq!(planned(joins(200))?.lines().count(), 1 + 199 + 2 * 200);
    assert_eq!(
        planned(chained(100))?.lines().filter(|line| line.contains("SubqueryAlias")).count(),
        100
    );
    // A long filter is a short tree, and so is its plan.
    let filter = format!("SELECT id FROM orders WHERE id = 0{}", " OR id = 1".repeat(100_000));
    assert!(
        planned(filter)?.starts_with("Projection: orders.id\n  Filter: orders.id = Int64(0) OR")
    );
    Ok(())
}

/// The rarer forms of SHOW and SET the grammar reads are refused by the planner by their form.
#[test]
fn rarer_forms_of_show_and_set_are_refused() {
    let forms = [
        ("SHOW TABLES HISTORY", Kind::NotImplemented),
        ("SHOW EXTERNAL TABLES", Kind::NotImplemented),
        ("SHOW TABLES LIMIT 1", Kind::NotImplemented),
        ("SHOW TABLES LIMIT 1 FROM 'x'", Kind::NotImplemented),
        ("SHOW COLUMNS FROM orders LIMIT 1", Kind::NotImplemented),
        ("SHOW COLUMNS FROM orders LIMIT 1 FROM 'x'", Kind::NotImplemented),
        ("SHOW COLUMNS FROM orders STARTS WITH 'i'", Kind::NotImplemented),
        ("SHOW TABLES STARTS WITH 'o'", Kind::NotImplemented),
        ("SHOW COLUMNS IN TABLE orders", Kind::NotImplemented),
        ("SHOW COLUMNS", Kind::Plan),
        ("SET HIVEVAR:x = 1", Kind::NotImplemented),
    ];
    let mut wrong = Vec::new();
    for (sql, kind) in forms {
        if let Err(error) = Parser::parse_sql(&Dialect, sql) {
            wrong.push(format!("{sql} => not read: {error}"));
            continue;
        }
        match planned(sql) {
            Err(refusal) if refusal.kind == kind => {}
            other => wrong.push(format!("{sql} => {other:?}")),
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// SHOW and SET: each form the planner takes becomes its plan, each other form is refused by its name.
#[test]
fn show_and_set_become_their_plans_or_are_refused_by_their_form() {
    let plans = [
        ("SHOW TABLES", "ShowTables"),
        ("SHOW COLUMNS FROM orders", "ShowColumns"),
        ("SHOW FULL COLUMNS FROM orders", "ShowColumns"),
        ("SHOW EXTENDED COLUMNS FROM orders", "ShowColumns"),
        ("SHOW FUNCTIONS", "ShowFunctions"),
        ("SHOW FUNCTIONS LIKE 'ab%'", "ShowFunctions"),
        ("SHOW ALL", "ShowVariables"),
        ("SHOW timezone", "ShowVariables"),
        ("SHOW teseladb.execution.time_zone VERBOSE", "ShowVariables"),
        ("SET timezone = 'UTC'", "teseladb.execution.time_zone"),
        ("SET time.zone TO '+01:00'", "teseladb.execution.time_zone"),
        ("SET TIME ZONE 'Europe/Madrid'", "teseladb.execution.time_zone"),
        // A value written as a name is taken as the original takes it, in lower case.
        ("SET TIME ZONE LOCAL_NAME", "local_name"),
        ("SET x = 1", "set \"x\" to \"1\""),
        ("SET x = -1", "-1"),
        ("SET x = +1", "+1"),
        ("SET x = on", "on"),
        ("SET x = 'a b'", "a b"),
    ];
    let mut wrong = Vec::new();
    for (sql, part) in plans {
        let plan = planned(sql).unwrap_or_else(|e| format!("{e:?}"));
        if !plan.contains(part) {
            wrong.push(format!("{sql} => {plan}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    let refused = [
        ("SHOW EXTENDED TABLES", Kind::NotImplemented),
        ("SHOW FULL TABLES", Kind::NotImplemented),
        ("SHOW TERSE TABLES", Kind::NotImplemented),
        ("SHOW TABLES IN shop", Kind::NotImplemented),
        ("SHOW TABLES LIKE 'o%'", Kind::NotImplemented),
        ("SHOW COLUMNS FROM orders LIKE 'i%'", Kind::NotImplemented),
        ("SHOW COLUMNS FROM orders WHERE x = 1", Kind::NotImplemented),
        ("SHOW COLUMNS FROM nowhere", Kind::Plan),
        ("SHOW FUNCTIONS WHERE x = 1", Kind::Plan),
        ("SET x = 1, 2", Kind::Plan),
        ("SET x = (1)", Kind::Plan),
        ("SET x = NOT 1", Kind::Plan),
        ("SET LOCAL x = 1", Kind::NotImplemented),
        ("SET LOCAL TIME ZONE 'UTC'", Kind::NotImplemented),
        ("SET TIME ZONE 1 + 1", Kind::Plan),
        ("SET (a, b) = (1, 2)", Kind::NotImplemented),
    ];
    let mut wrong = Vec::new();
    for (sql, kind) in refused {
        if let Err(error) = Parser::parse_sql(&Dialect, sql) {
            wrong.push(format!("{sql} => not read: {error}"));
            continue;
        }
        match planned(sql) {
            Err(refusal) if refusal.kind == kind => {}
            other => wrong.push(format!("{sql} => {other:?}")),
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn clauses_written_twice_or_unknown_inside_a_call_are_refused_by_their_name() {
    for (sql, wanted) in [
        (
            "SELECT f(id ORDER BY id) WITHIN GROUP (ORDER BY id) FROM orders",
            "cannot be used together",
        ),
        ("SELECT f(id ORDER BY id ORDER BY total) FROM orders", "Duplicated ORDER BY"),
        ("SELECT f(id IGNORE NULLS) IGNORE NULLS FROM orders", "Duplicated null treatment"),
        (
            "SELECT f(id) WITHIN GROUP (ORDER BY id, total) FROM orders",
            "Only a single ordering expression",
        ),
        (
            "SELECT f(id) WITHIN GROUP (ORDER BY id) OVER () FROM orders",
            "OVER and WITHIN GROUP clause cannot be used together",
        ),
        // A name of several parts is looked up whole.
        ("SELECT s.f(id) FROM orders", "Invalid function 's.f'"),
    ] {
        if Parser::parse_sql(&Dialect, sql).is_err() {
            continue;
        }
        let refused = planned(sql).expect_err(sql);
        assert!(refused.text.contains(wanted), "{sql}: {}", refused.text);
    }
}

#[test]
fn with_spans_collected_columns_qualified_or_not_are_planned_alike() {
    let sql = "SELECT o.id, o.total, city, address.zip FROM orders AS o \
               WHERE EXISTS (SELECT 1 FROM orders AS i WHERE i.id = o.id)";
    let work = std::thread::Builder::new().stack_size(STACK_BYTES).spawn(move || {
        let mut catalogue = Catalogue::new();
        catalogue.options.sql_parser.collect_spans = true;
        SqlToRel::new(&catalogue)
            .sql_statement_to_plan(statement(sql))
            .map(|plan| plan.display_indent().to_string())
            .map_err(|error| error.to_string())
    });
    let planned = work.expect("a thread").join().expect("no overflow");
    // The spans do not change the plan.
    assert_eq!(planned, planned_text(sql));
}

fn planned_text(sql: &str) -> std::result::Result<String, String> {
    planned(sql).map_err(|refusal| refusal.text)
}

#[test]
fn slices_without_a_bound_and_paths_the_planner_cannot_read_are_refused() {
    for (sql, wanted) in [
        ("SELECT id[:2] FROM orders", "requires a lower bound"),
        ("SELECT id[1:] FROM orders", "requires an upper bound"),
        ("SELECT address:city FROM orders", ""),
        ("SELECT id:x FROM orders", "not a path of fields"),
        ("SELECT id FROM orders WHERE id + ANY (SELECT id FROM orders)", "Unsupported AnyOp"),
        ("SELECT id FROM orders WHERE id + ALL (SELECT id FROM orders)", "Unsupported AllOp"),
    ] {
        if Parser::parse_sql(&Dialect, sql).is_err() {
            continue;
        }
        match planned(sql) {
            Err(refusal) => assert!(refusal.text.contains(wanted), "{sql}: {}", refusal.text),
            Ok(plan) => assert!(wanted.is_empty(), "{sql} planned: {plan}"),
        }
    }
}

#[test]
fn subqueries_of_set_operations_or_with_aliases_are_planned() {
    for sql in [
        "SELECT id FROM orders WHERE id IN (SELECT 1 UNION SELECT 2)",
        "SELECT (SELECT 1 UNION ALL SELECT 2) FROM orders",
        "SELECT (SELECT o2.id AS x FROM orders o2 LIMIT 1) FROM orders",
        "SELECT id FROM orders WHERE id IN (SELECT o2.id AS x FROM orders o2)",
    ] {
        let plan = planned(sql).unwrap_or_else(|refusal| panic!("{sql}: {}", refusal.text));
        assert!(plan.contains("Subquery"), "{sql}: {plan}");
    }
}

#[test]
fn a_variable_of_several_parts_without_a_type_is_refused() {
    let refused = planned("SELECT @shop.size FROM orders").expect_err("no type for the variable");
    assert!(refused.text.contains("has no type information"), "{}", refused.text);
}

#[test]
fn a_field_of_an_outer_column_inside_a_subquery_is_not_reached_yet() {
    let refused = planned(
        "SELECT id FROM orders o WHERE EXISTS (SELECT 1 FROM \"Orders\" c WHERE c.id = o.address.city)",
    )
    .expect_err("a nested outer reference");
    assert_eq!(refused.kind, Kind::NotImplemented, "{}", refused.text);
    assert!(refused.text.contains("OuterReferenceColumn"), "{}", refused.text);
}
