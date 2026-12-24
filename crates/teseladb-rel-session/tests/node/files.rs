//! Tables that are files, from the statement that makes them to their rows. The statements and what they give are those of
//! contrib/file_fdw of the reference (see NOTICE).

use std::fs::{self, File};
use std::io::Read;
use std::path::PathBuf;

use teseladb_rel_core::server_file::{FileError, FileUse, ServerFile, ServerFiles, ServerPrograms};
use teseladb_rel_core::{Oid, Session, states};

use crate::statements::Client;

const FILES: [(&str, &str); 6] = [
    ("agg.data", "56\t7.8\n100\t99.097\n0\t0.09561\n42\t324.78\n"),
    ("agg.csv", "56;@7.8@\n100;@99.097@\n0;@0.09561@\n42;@324.78@\n"),
    ("agg.bad", "56;@7.8@\n100;@99.097@\n0;@aaa@\n42;@324.78@\n1;@bbb@\n"),
    ("list1.csv", "1,foo\n1,bar\n"),
    ("lines.csv", "first header line\nsecond header line\n1,alpha\n2,beta\n"),
    (
        "text.csv",
        "AAA,aaa,123,\"\"\nXYZ,xyz,\"\",321\nNULL,NULL,NULL,NULL\nNULL,NULL,\"NULL\",NULL\nABC,abc,\"\",\"\"\n",
    ),
];

struct Disk(File);

impl ServerFile for Disk {
    fn size(&self) -> Option<u64> {
        self.0.metadata().ok().map(|m| m.len())
    }

    fn read(&mut self, _: &mut Session, into: &mut [u8]) -> Result<usize, FileError> {
        Ok(self.0.read(into).expect("read"))
    }

    fn write(&mut self, _: &mut Session, _: &[u8]) -> Result<(), FileError> {
        unreachable!("these files are only read")
    }

    fn close(self: Box<Self>, _: &mut Session) -> Result<(), FileError> {
        Ok(())
    }
}

/// Opens a file as a node does: only for a role with the right to read them.
fn open(s: &mut Session, path: &str, _: FileUse) -> Result<Box<dyn ServerFile>, FileError> {
    if s.user != Oid(10) {
        let reason = "Permission denied".to_owned();
        return Err(FileError { code: states::INSUFFICIENT_PRIVILEGE, reason });
    }
    let gone = |_| FileError {
        code: states::UNDEFINED_FILE,
        reason: "No such file or directory".to_owned(),
    };
    Ok(Box::new(Disk(File::open(path).map_err(gone)?)))
}

/// A folder with the files, for one test.
struct Folder(PathBuf);

impl Folder {
    fn new(test: &str) -> Folder {
        let path = std::env::temp_dir().join(format!("rel-files-{}-{test}", std::process::id()));
        fs::create_dir_all(&path).expect("a folder");
        for (name, text) in FILES {
            fs::write(path.join(name), text).expect("a file");
        }
        Folder(path)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        // What is left behind is in the folder of the temporary files.
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Files {
    client: Client,
    folder: Folder,
}

impl Files {
    fn new(test: &str) -> Files {
        let mut client = Client::new();
        *client.session.slot::<ServerFiles>() = ServerFiles(open);
        // A program that gives the file it is asked for.
        *client.session.slot::<ServerPrograms>() =
            ServerPrograms(|s, line, wanted| open(s, line.trim_start_matches("cat "), wanted));
        let mut files = Files { client, folder: Folder::new(test) };
        files.gives("create extension file_fdw", "[CREATE EXTENSION]\n");
        files.gives("create server file_server foreign data wrapper file_fdw", "[CREATE SERVER]\n");
        files
    }

    /// Sends some statements, where `%/` is the folder of the files.
    fn send(&mut self, text: &str) -> String {
        let folder = format!("{}/", self.folder.0.display());
        self.client.send(&text.replace("%/", &folder)).replace(&folder, "%/")
    }

    fn gives(&mut self, text: &str, told: &str) {
        assert_eq!(self.send(text), told, "{text}");
    }

    fn table(&mut self, name: &str, columns: &str, options: &str) {
        let text = format!(
            "create foreign table {name} ({columns}) server file_server options ({options})"
        );
        self.gives(&text, "[CREATE FOREIGN TABLE]\n");
    }

    fn agg(&mut self, name: &str) {
        let options = "header 'true', delimiter ';', quote '@', escape '\"', null ''";
        let file = name.replace('_', ".");
        let options = format!("format 'csv', filename '%/{file}', {options}");
        self.table(name, "a int2, b float4", &options);
    }
}

#[test]
fn only_good_options_are_taken() {
    let mut f = Files::new("options");
    for (options, told) in [
        ("foo 'bar'", "invalid option \"foo\""),
        ("\"a=b\" 'true'", "invalid option name \"a=b\": must not contain \"=\""),
        ("format 'xml'", "COPY format \"xml\" not recognized"),
        ("format 'text', quote ':'", "COPY QUOTE requires CSV mode"),
        ("format 'binary', header 'true'", "cannot specify HEADER in BINARY mode"),
        ("format 'text', delimiter 'a'", "COPY delimiter cannot be \"a\""),
        (
            "format 'csv', quote '-', null '=-='",
            "CSV quote character must not appear in the NULL specification",
        ),
        ("on_error 'unsupported'", "COPY ON_ERROR \"unsupported\" not recognized"),
        ("reject_limit '1'", "COPY REJECT_LIMIT requires ON_ERROR to be set to IGNORE"),
        ("on_error 'ignore', reject_limit '0'", "REJECT_LIMIT (0) must be greater than zero"),
        ("header '-1'", "a negative integer value cannot be specified for header"),
        ("filename 'a', program 'b'", "conflicting or redundant options"),
        ("force_null '*'", "invalid option \"force_null\""),
        ("format 'csv'", "either filename or program is required for file_fdw foreign tables"),
    ] {
        let text = format!("create foreign table tbl () server file_server options ({options})");
        f.gives(&text, &format!("ERROR: {told}\n"));
    }
}

#[test]
fn the_rows_are_those_of_the_file() {
    let mut f = Files::new("rows");
    let options = "format 'text', filename '%/agg.data', delimiter E'\\t', null '\\N'";
    f.table("agg_text", "a int2 check (a >= 0), b float4", options);
    f.agg("agg_csv");
    f.gives(
        "select * from agg_text where b > 10.0 order by a",
        "a|b\n42|324.78\n100|99.097\n[SELECT 2]\n",
    );
    f.gives("select b from agg_csv", "b\n99.097\n0.09561\n324.78\n[SELECT 3]\n");
    f.gives(
        "select * from agg_csv c join agg_text t on (t.a = c.a) order by c.a",
        "a|b|a|b\n0|0.09561|0|0.09561\n42|324.78|42|324.78\n100|99.097|100|99.097\n[SELECT 3]\n",
    );
    f.gives(
        "select tableoid::regclass, b from agg_csv where a = 42",
        "tableoid|b\nagg_csv|324.78\n[SELECT 1]\n",
    );
    f.table("p", "a int2, b float4", "program 'cat %/agg.data'");
    f.gives("select count(*) from p", "count\n4\n[SELECT 1]\n");
    f.table("none", "a int", "filename '%/none'");
    let told = "ERROR: could not open file \"%/none\" for reading: No such file or directory\n";
    f.gives("select * from none", told);
}

#[test]
fn a_header_is_left_out_or_compared() {
    let mut f = Files::new("header");
    let options = "format 'csv', filename '%/list1.csv', header 'match'";
    f.table("same", "\"1\" int, foo text", options);
    f.gives("select * from same", "1|foo\n1|bar\n[SELECT 1]\n");
    f.table("other", "a int, foo text", options);
    let told =
        "a|foo\nERROR: column name mismatch in header line field 1: got \"1\", expected \"a\"\n";
    f.gives("select * from other", told);
    f.table("two", "a int, b text", "format 'csv', filename '%/lines.csv', header '2'");
    f.gives("select * from two order by a", "a|b\n1|alpha\n2|beta\n[SELECT 2]\n");
}

#[test]
fn a_column_has_options_of_its_own() {
    let mut f = Files::new("columns");
    let columns = "word1 text options (force_not_null 'true'), word2 text options (force_not_null 'off'), \
                   word3 text options (force_null 'true'), word4 text options (force_null 'off')";
    f.table("text_csv", columns, "format 'csv', filename '%/text.csv', null 'NULL'");
    f.gives(
        "select * from text_csv",
        "word1|word2|word3|word4\nAAA|aaa|123|\nXYZ|xyz||321\nNULL|null|null|null\nNULL|null|null|null\n\
         ABC|abc||\n[SELECT 5]\n",
    );
}

#[test]
fn the_rows_with_errors_are_let_go_when_it_is_asked() {
    let mut f = Files::new("errors");
    f.agg("agg_bad");
    f.gives(
        "select * from agg_bad",
        "a|b\n100|99.097\nERROR: invalid input syntax for type real: \"aaa\"\n",
    );
    f.gives(
        "alter foreign table agg_bad options (add on_error 'ignore')",
        "[ALTER FOREIGN TABLE]\n",
    );
    let rows = "a|b\n100|99.097\n42|324.78\n";
    let notice = "NOTICE: 2 rows were skipped due to data type incompatibility\n";
    f.gives("select * from agg_bad", &format!("{rows}{notice}[SELECT 2]\n"));
    f.gives(
        "alter foreign table agg_bad options (add log_verbosity 'silent', add reject_limit '1')",
        "[ALTER FOREIGN TABLE]\n",
    );
    f.gives(
        "select * from agg_bad",
        "a|b\n100|99.097\n42|324.78\nERROR: skipped more than REJECT_LIMIT (1) rows due to data type incompatibility\n",
    );
    // A limit of the errors does not stop this.
    f.gives("analyze agg_bad", "[ANALYZE]\n");
    f.gives(
        "select reltuples, relpages from pg_class where relname = 'agg_bad'",
        "reltuples|relpages\n2|1\n[SELECT 1]\n",
    );
    f.gives("select count(*) from pg_stats where tablename = 'agg_bad'", "count\n2\n[SELECT 1]\n");
}

#[test]
fn the_rows_are_not_changed() {
    let mut f = Files::new("changes");
    f.agg("agg_csv");
    for (text, what) in [
        ("insert into agg_csv values (1, 2.0)", "insert into"),
        ("update agg_csv set a = 1", "update"),
        ("delete from agg_csv where a = 100", "delete from"),
        ("truncate agg_csv", "truncate"),
    ] {
        f.gives(text, &format!("ERROR: cannot {what} foreign table \"agg_csv\"\n"));
    }
    f.gives("select a from agg_csv for update", "a\n100\n0\n42\n[SELECT 3]\n");
}

#[test]
fn who_reads_the_table_needs_no_right_to_read_files() {
    let mut f = Files::new("roles");
    f.agg("agg_csv");
    for text in [
        "create role reader",
        "grant select on agg_csv to reader",
        "grant usage on foreign server file_server to reader",
        "grant create on schema public to reader",
        "set role reader",
    ] {
        let told = f.send(text);
        assert!(!told.contains("ERROR"), "{text}: {told}");
    }
    f.gives("select count(*) from agg_csv", "count\n3\n[SELECT 1]\n");
    for (option, role) in
        [("filename", "pg_read_server_files"), ("program", "pg_execute_server_program")]
    {
        f.gives(
            &format!("create foreign table t (a int) server file_server options ({option} '/x')"),
            &format!(
                "ERROR: permission denied to set the \"{option}\" option of a file_fdw foreign table (Only roles with \
                 privileges of the \"{role}\" role may set this option.)\n"
            ),
        );
    }
}
