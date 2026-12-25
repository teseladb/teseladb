//! `COPY` against what a server of the reference answered, in `conversations.txt`.

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_rel_core::ids::{pg_attribute, pg_class, pg_database, pg_type};
use teseladb_rel_core::server_file::{FileError, FileUse, ServerFile, ServerFiles, ServerPrograms};
use teseladb_rel_core::{Datum, Oid, Relation, Row, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::definitions::{Definitions, ExprScope};
use teseladb_rel_nodes::pipeline::{Pipeline, RowSink};
use teseladb_rel_nodes::{Const, Node, OpExpr, PartitionBoundSpec, Var};

use crate::links::Links;
use crate::testing::conversation::{answers, check, message};
use crate::testing::{Client, talker_with_types};

const INT4: Oid = pg_type::INT4OID;
const TEXT: Oid = pg_type::TEXTOID;
/// `int4 = int4`.
const INT4_EQ: Oid = Oid(96);
const LIST: u8 = b'l';
const XMIN: i16 = -2;
const TABLEOID: i16 = -6;

/// A table that takes its rows as they come: the triggers and the rest are of the executor.
struct Plain(Rc<Relation>);

impl RowSink for Plain {
    fn row(&mut self, s: &mut Session, row: &Row) -> SqlResult<bool> {
        s.store().insert(s, &self.0, row, None)?;
        Ok(true)
    }

    fn finish(&mut self, _: &mut Session) -> SqlResult<()> {
        Ok(())
    }
}

fn constant(consttype: Oid, value: Datum) -> Node {
    Const { consttype, consttypmod: -1, constvalue: Some(value), ..Const::default() }.into()
}

/// `column = number`.
fn expression(s: &mut Session, node: &Node, scope: &ExprScope) -> SqlResult<Node> {
    let bad = || SqlError::internal("the tests only compare a column and a number");
    let Node::A_Expr(e) = node else { return Err(bad()) };
    let (Some(Node::ColumnRef(column)), Some(Node::A_Const(n))) = (&e.lexpr, &e.rexpr) else {
        return Err(bad());
    };
    let name = column.fields[0].as_string().ok_or_else(bad)?;
    let desc = s.relation(scope.relation)?.desc.clone();
    let varattno = match name {
        "xmin" => XMIN,
        "tableoid" => TABLEOID,
        _ => desc.attributes.iter().position(|a| &*a.name == name).ok_or_else(bad)? as i16 + 1,
    };
    let Node::Integer(n) = n.val else { return Err(bad()) };
    let var = Var { varno: 1, varattno, vartype: INT4, ..Var::default() };
    let args = vec![var.into(), constant(INT4, Datum::Int4(n))];
    Ok(OpExpr { opno: INT4_EQ, args, ..OpExpr::default() }.into())
}

fn evaluate(_: &mut Session, node: &Node, row: &Row) -> SqlResult<Option<Datum>> {
    match node {
        Node::Const(n) => Ok(n.constvalue.clone()),
        Node::CoerceToDomain(n) => match n.arg.as_ref() {
            Some(Node::Const(n)) if n.constvalue.is_none() => {
                let message = "domain dn does not allow null values";
                Err(SqlError::new(states::NOT_NULL_VIOLATION, message))
            }
            Some(Node::Const(n)) => Ok(n.constvalue.clone()),
            _ => Err(SqlError::internal("not a value of the tests")),
        },
        Node::Var(v) => Ok(row.0[v.varattno as usize - 1].clone()),
        Node::OpExpr(e) => {
            let (Node::Var(v), Node::Const(n)) = (&e.args[0], &e.args[1]) else {
                return Err(SqlError::internal("not a comparison of the tests"));
            };
            Ok(Some(Datum::Bool(row.0[v.varattno as usize - 1] == n.constvalue)))
        }
        _ => Err(SqlError::internal("not an expression of the tests")),
    }
}

fn change(c: &mut Client, catalog: Oid, keys: &[(i16, Datum)], at: i16, value: Datum) {
    let s = &mut c.kit.session;
    let rows = s.catalog().scan(s, catalog, keys).expect("the catalog");
    for row in rows {
        s.catalog().update(s, catalog, row.with(at, Some(value.clone()))).expect("the row");
    }
}

fn relation(c: &mut Client, name: &str, kind: u8, columns: &[(&str, Oid)]) -> Oid {
    let table = c.kit.table(name, columns, &[]);
    let keys = [(pg_class::OID, table.into())];
    change(c, pg_class::RELATION_RELATION_ID, &keys, pg_class::RELKIND, kind.into());
    table
}

fn list(value: Node) -> PartitionBoundSpec {
    PartitionBoundSpec { strategy: LIST, listdatums: vec![value], ..PartitionBoundSpec::default() }
}

/// `CREATE DOMAIN dn AS int NOT NULL`.
fn domain(c: &mut Client) -> Oid {
    let s = &mut c.kit.session;
    let catalog = pg_type::TYPE_RELATION_ID;
    let base = s.catalog().scan(s, catalog, &[(pg_type::OID, INT4.into())]).expect("the types");
    let oid = s.catalog().new_oid(s, catalog).expect("a number");
    let row = base[0]
        .with(pg_type::OID, Some(oid.into()))
        .with(pg_type::TYPNAME, Some(Datum::text("dn")))
        .with(pg_type::TYPNAMESPACE, Some(Oid(2200).into()))
        .with(pg_type::TYPTYPE, Some(pg_type::TYPTYPE_DOMAIN.into()))
        .with(pg_type::TYPINPUT, Some(teseladb_rel_core::functions::F_DOMAIN_IN.into()))
        .with(pg_type::TYPBASETYPE, Some(INT4.into()))
        .with(pg_type::TYPNOTNULL, Some(true.into()));
    s.catalog().insert(s, catalog, row).expect("the type");
    oid
}

/// A client with the relations of the conversations.
fn client() -> Client {
    let mut c = talker_with_types();
    let table = c.kit.table("t", &[("a", INT4), ("b", TEXT), ("c", TEXT)], &[]);
    c.kit.index(table, "i", &[1], false);
    for (name, number) in [("xmin", XMIN), ("tableoid", TABLEOID)] {
        let s = &mut c.kit.session;
        let (catalog, first) = (pg_attribute::ATTRIBUTE_RELATION_ID, Datum::Int2(1));
        let keys = [(pg_attribute::ATTRELID, table.into()), (pg_attribute::ATTNUM, first)];
        let row = s.catalog().scan(s, catalog, &keys).expect("the catalog")[0]
            .with(pg_attribute::ATTNUM, Some(Datum::Int2(number)))
            .with(pg_attribute::ATTNAME, Some(Datum::text(name)));
        s.catalog().insert(s, catalog, row).expect("the column");
    }
    for (name, kind) in [
        ("v", pg_class::RELKIND_VIEW),
        ("m", pg_class::RELKIND_MATVIEW),
        ("f", pg_class::RELKIND_FOREIGN_TABLE),
    ] {
        relation(&mut c, name, kind, &[("a", INT4)]);
    }
    let sequence = [("last_value", INT4), ("log_cnt", INT4), ("is_called", INT4)];
    relation(&mut c, "s", pg_class::RELKIND_SEQUENCE, &sequence);
    let is_view = [(pg_class::RELKIND, pg_class::RELKIND_MATVIEW.into())];
    let populated = pg_class::RELISPOPULATED;
    change(&mut c, pg_class::RELATION_RELATION_ID, &is_view, populated, false.into());

    let parent = c.kit.partitioned("p", &[("a", INT4), ("b", TEXT)], LIST, &[1]);
    let one = list(constant(INT4, Datum::Int4(1)));
    let first = c.kit.partition(parent, "p1", &[("b", TEXT), ("a", INT4)], one);
    let two = list(constant(INT4, Datum::Int4(2)));
    let second = c.kit.partition(parent, "p2", &[("a", INT4), ("b", TEXT)], two);
    c.kit.rows(first, vec![vec![Some(Datum::text("one")), Some(Datum::Int4(1))]]);
    c.kit.rows(second, vec![vec![Some(Datum::Int4(2)), Some(Datum::text("two"))]]);

    let generated = c.kit.table("g", &[("a", INT4), ("b", INT4)], &[]);
    let keys = [(pg_attribute::ATTRELID, generated.into()), (pg_attribute::ATTNUM, Datum::Int2(2))];
    let (catalog, at) = (pg_attribute::ATTRIBUTE_RELATION_ID, pg_attribute::ATTGENERATED);
    change(&mut c, catalog, &keys, at, b's'.into());
    let domain = domain(&mut c);
    c.kit.table("d", &[("a", domain)], &[]);

    let s = &mut c.kit.session;
    s.slot::<Definitions>().expression = expression;
    let stages = s.slot::<Pipeline>();
    stages.evaluate = evaluate;
    stages.insert = |_, relation| Ok(Box::new(Plain(relation.clone())));
    let links = s.slot::<Links>();
    links.column_default = |_, relation, at| {
        let has = &*relation.name == "t" && at == 3;
        Ok(has.then(|| constant(TEXT, Datum::text("dd"))))
    };
    links.check_permissions = |_, _| Ok(());
    links.row_security = |_, _| Ok(false);
    links.is_new_table = |_, _| Ok(false);
    c
}

#[test]
fn a_copy_goes_as_in_the_reference() {
    check(&[include_str!("conversations.txt")], client);
}

/// What a client is answered to a query.
fn ask(c: &mut Client, text: &str) -> Vec<String> {
    crate::dispatch::handle(&mut c.kit.session, &message(&format!("Q {text}")));
    answers(c).into()
}

#[derive(Default)]
struct Disk(RefCell<Vec<u8>>);

struct OnDisk(usize);

impl ServerFile for OnDisk {
    fn read(&mut self, s: &mut Session, into: &mut [u8]) -> Result<usize, FileError> {
        let disk = s.slot::<Rc<Disk>>().clone();
        let bytes = disk.0.borrow();
        // A few at once, so that the lines come in pieces.
        let count = (bytes.len() - self.0).min(5);
        into[..count].copy_from_slice(&bytes[self.0..self.0 + count]);
        self.0 += count;
        Ok(count)
    }

    fn write(&mut self, s: &mut Session, bytes: &[u8]) -> Result<(), FileError> {
        s.slot::<Rc<Disk>>().0.borrow_mut().extend_from_slice(bytes);
        Ok(())
    }

    fn close(self: Box<Self>, _: &mut Session) -> Result<(), FileError> {
        Ok(())
    }
}

#[test]
fn a_file_of_the_node_is_written_and_read() {
    let mut c = client();
    *c.kit.session.slot::<ServerFiles>() = ServerFiles(|s, path, wanted| {
        if path != "/data/t" {
            let reason = "No such file or directory".to_owned();
            return Err(FileError { code: states::UNDEFINED_FILE, reason });
        }
        if wanted == FileUse::Write {
            s.slot::<Rc<Disk>>().0.borrow_mut().clear();
        }
        Ok(Box::new(OnDisk(0)))
    });
    assert_eq!(ask(&mut c, "copy p to '/data/t' (format csv)"), ["C COPY 2", "Z I"]);
    let written = c.kit.session.slot::<Rc<Disk>>().0.borrow().clone();
    assert_eq!(written, b"1,one\n2,two\n");
    let from = "copy t (a, b) from '/data/t' (format csv)";
    assert_eq!(ask(&mut c, from), ["C COPY 2", "Z I"]);
    let product = teseladb_names::rel::PRODUCT;
    let client_side = "a file. You may want a client-side facility such as psql's \\copy.";
    for (command, what, way) in [
        ("copy t from '/no/f'", "reading", "COPY FROM instructs the % server process to read"),
        ("copy t to '/no/f'", "writing", "COPY TO instructs the % server process to write"),
    ] {
        let hint = way.replace('%', product);
        let told = format!(
            "E ERROR 58P01 could not open file \"/no/f\" for {what}: No such file or directory | {hint} {client_side}"
        );
        assert_eq!(ask(&mut c, command), [told.as_str(), "Z I"]);
    }
    let told = "E ERROR 42602 relative path not allowed for COPY to file";
    assert_eq!(ask(&mut c, "copy t to 'f'"), [told, "Z I"]);
}

/// A program that gives a line and ends as its name says.
struct Program(Option<String>, bool);

impl ServerFile for Program {
    fn read(&mut self, _: &mut Session, into: &mut [u8]) -> Result<usize, FileError> {
        if std::mem::replace(&mut self.1, true) {
            return Ok(0);
        }
        into[..6].copy_from_slice(b"1\tone\n");
        Ok(6)
    }

    fn write(&mut self, _: &mut Session, _: &[u8]) -> Result<(), FileError> {
        Ok(())
    }

    fn close(self: Box<Self>, _: &mut Session) -> Result<(), FileError> {
        let code = states::EXTERNAL_ROUTINE_EXCEPTION;
        self.0.map_or(Ok(()), |reason| Err(FileError { code, reason }))
    }
}

#[test]
fn a_program_has_to_end_well() {
    let mut c = client();
    *c.kit.session.slot::<ServerPrograms>() = ServerPrograms(|_, line, _| {
        let failed = line.contains("false");
        let how = failed.then(|| "child process exited with exit code 1".to_owned());
        Ok(Box::new(Program(how, false)))
    });
    assert_eq!(ask(&mut c, "copy t (a, b) from program 'cat t'"), ["C COPY 1", "Z I"]);
    assert_eq!(ask(&mut c, "copy t to program 'cat'"), ["C COPY 1", "Z I"]);
    for command in ["copy t (a, b) from program 'false'", "copy t to program 'false'"] {
        let told = "E ERROR 38000 program \"false\" failed | child process exited with exit code 1";
        assert_eq!(ask(&mut c, command), [told, "Z I"]);
    }
}

#[test]
fn a_role_without_the_right_role_uses_no_file() {
    let mut c = client();
    let s = &mut c.kit.session;
    let mut database = Row(vec![None; pg_database::NATTS_PG_DATABASE as usize])
        .with(pg_database::OID, Some(s.database.into()));
    database = database.with(pg_database::DATDBA, Some(s.user.into()));
    let catalog = pg_database::DATABASE_RELATION_ID;
    s.catalog().insert(s, catalog, database).expect("the database");
    s.user = Oid(77);
    let hint =
        "Anyone can COPY to stdout or from stdin. psql's \\copy command also works for anyone.";
    for (command, what, role) in [
        ("copy t from '/f'", "from a file", "pg_read_server_files"),
        ("copy t to '/f'", "to a file", "pg_write_server_files"),
        ("copy t to program 'x'", "to or from an external program", "pg_execute_server_program"),
    ] {
        let told = format!(
            "E ERROR 42501 permission denied to COPY {what} | Only roles with privileges of the \"{role}\" role may COPY {what}. | {hint}"
        );
        assert_eq!(ask(&mut c, command), [told.as_str(), "Z I"]);
    }
}

#[test]
fn the_policies_of_a_table_are_kept() {
    let mut c = client();
    c.kit.session.slot::<Links>().row_security = |_, _| Ok(true);
    let told = "E ERROR 0A000 COPY FROM not supported with row-level security | Use INSERT statements instead.";
    assert_eq!(ask(&mut c, "copy t from stdin"), [told, "Z I"]);
}

/// A table whose rows wait for the end, and where the one with 7 cannot be written.
#[derive(Default)]
struct Late(Vec<Row>, Option<u64>);

impl RowSink for Late {
    fn row(&mut self, _: &mut Session, row: &Row) -> SqlResult<bool> {
        self.0.push(row.clone());
        Ok(true)
    }

    fn behind(&self) -> Option<u64> {
        self.1
    }

    fn write_waiting(&mut self, _: &mut Session) -> SqlResult<()> {
        let is_wrong = |row: &Row| row.0[0] == Some(Datum::Int4(7));
        let Some(at) = self.0.iter().position(is_wrong) else { return Ok(()) };
        self.1 = Some((self.0.len() - at - 1) as u64);
        Err(SqlError::new(states::UNIQUE_VIOLATION, "it was there"))
    }

    fn finish(&mut self, _: &mut Session) -> SqlResult<()> {
        Ok(())
    }
}

#[test]
fn the_error_of_a_row_that_waited_says_its_line() {
    let mut c = client();
    c.kit.session.slot::<Pipeline>().insert = |_, _| Ok(Box::new(Late::default()));
    // The header and a value of two lines make the number of a row and that of its line differ.
    let lines = b"a,b\n1,a\n2,\"b\nb\"\n7,c\n8,d\n9,e\n";
    *c.kit.session.slot::<ServerFiles>() = ServerFiles(|_, _, _| Ok(Box::new(OnDisk(0))));
    c.kit.session.slot::<Rc<Disk>>().0.borrow_mut().extend_from_slice(lines);
    let told = "E ERROR 23505 it was there @ COPY t, line 5";
    let command = "copy t (a, b) from '/f' (format csv, header)";
    assert_eq!(ask(&mut c, command), [told, "Z I"]);
}
