//! A session with a node in memory.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use teseladb_rel_catalog::RelCatalog;
use teseladb_rel_catalog::bootstrap::initial;
use teseladb_rel_catalog::forms::{Form, PgAuthid, PgProc};
use teseladb_rel_catalog::lease::{Leases, MemoryHost};
use teseladb_rel_core::fmgr::FnState;
use teseladb_rel_core::ids::{pg_proc, pg_type};
use teseladb_rel_core::record::deform;
use teseladb_rel_core::server_file::FileError;
use teseladb_rel_core::{
    Datum, FnCall, FnTable, Oid, Services, Session, SqlError, SqlResult, states,
};
use teseladb_rel_testkit::Kit;

use crate::control::{Checkpoint, Control};
use crate::node::{Administration, Backup, FileStat, Log, Lsn, Node, Pause, ReadError, Recovery};

pub(crate) const SEGMENT: u64 = 16 << 20;
/// The moment of everything in the node.
pub(crate) const TIME: i64 = 820_454_400_000_000;

/// A node whose log is where it is told.
pub(crate) struct Double {
    pub log: Cell<Log>,
    pub recovery: Cell<Option<Recovery>>,
    /// The files with what they have; a folder has nothing.
    pub files: RefCell<BTreeMap<String, Option<Vec<u8>>>>,
    /// What it was asked to do.
    pub asked: RefCell<Vec<String>>,
    pub promotes: Cell<bool>,
}

impl Double {
    fn ask(&self, what: String) {
        self.asked.borrow_mut().push(what);
    }

    fn found(&self, path: &str) -> Result<Option<Vec<u8>>, FileError> {
        self.files.borrow().get(path).cloned().ok_or_else(|| failure(states::UNDEFINED_FILE))
    }
}

fn failure(code: teseladb_rel_core::SqlState) -> FileError {
    let reason = match code {
        states::UNDEFINED_FILE => "No such file or directory",
        states::WRONG_OBJECT_TYPE => "Not a directory",
        _ => "Invalid argument",
    };
    FileError { code, reason: reason.to_owned() }
}

impl Node for Double {
    fn log(&self) -> Log {
        self.log.get()
    }
    fn started(&self) -> i64 {
        TIME
    }
    fn control(&self, _: &mut Session) -> SqlResult<Control> {
        let checkpoint = Checkpoint {
            at: 0x1_0200_0028,
            redo: 0x1_0200_0000,
            timeline: 1,
            previous_timeline: 1,
            full_page_writes: true,
            next_xid: (2 << 32) + 750,
            next_oid: Oid(16_384),
            next_multi: 1,
            oldest_xid: 731,
            oldest_xid_database: Oid(1),
            oldest_multi: 1,
            oldest_multi_database: Oid(1),
            time: TIME,
            ..Checkpoint::default()
        };
        Ok(Control { system: 7, modified: TIME, checkpoint, ..Control::default() })
    }
    fn recovery(&self) -> Option<Recovery> {
        self.recovery.get()
    }
    fn received(&self) -> Lsn {
        self.recovery.get().map_or(0, |r| r.replayed_end + 1)
    }
    fn pause_recovery(&self, _: &mut Session, pause: bool) -> SqlResult<()> {
        let state = if pause { Pause::Requested } else { Pause::Running };
        self.recovery.set(self.recovery.get().map(|r| Recovery { pause: state, ..r }));
        Ok(())
    }
    fn promote(&self, _: &mut Session, wait: Option<i32>) -> SqlResult<bool> {
        self.ask(format!("promote {wait:?}"));
        Ok(self.promotes.get())
    }
    fn restore_point(&self, _: &mut Session, name: &str) -> SqlResult<Lsn> {
        self.ask(format!("restore point {name}"));
        Ok(self.log.get().insert)
    }
    fn start_backup(&self, _: &mut Session, label: &str, fast: bool) -> SqlResult<Lsn> {
        self.ask(format!("backup {label} {fast}"));
        Ok(self.log.get().redo)
    }
    fn stop_backup(&self, _: &mut Session, _: bool) -> SqlResult<Backup> {
        let label = String::from("LABEL");
        Ok(Backup { stop: self.log.get().flush, label, tablespaces: String::new() })
    }
    fn has_slot(&self, _: &mut Session, name: &str) -> SqlResult<bool> {
        Ok(name == "slot")
    }
    fn data_directory(&self) -> String {
        String::from("/data")
    }
    fn stat(&self, _: &mut Session, path: &str) -> Result<FileStat, FileError> {
        let found = self.found(path)?;
        Ok(FileStat {
            size: found.as_ref().map_or(0, |f| f.len() as i64),
            access: TIME,
            modification: TIME,
            change: TIME,
            is_directory: found.is_none(),
            is_regular: found.is_some(),
        })
    }
    fn list(&self, _: &mut Session, path: &str) -> Result<Vec<String>, FileError> {
        if self.found(path)?.is_some() {
            return Err(failure(states::WRONG_OBJECT_TYPE));
        }
        let start = format!("{path}/");
        let files = self.files.borrow();
        let names = files.keys().filter_map(|f| f.strip_prefix(&start));
        Ok(names.filter(|n| !n.contains('/')).map(str::to_owned).collect())
    }
    fn read(
        &self,
        _: &mut Session,
        path: &str,
        from: i64,
        most: usize,
    ) -> Result<Vec<u8>, ReadError> {
        let Some(bytes) = self.found(path).map_err(ReadError::Open)? else {
            let reason = String::from("Is a directory");
            return Err(ReadError::Read(FileError { code: states::WRONG_OBJECT_TYPE, reason }));
        };
        let from = if from < 0 { bytes.len() as i64 + from } else { from };
        let from = usize::try_from(from)
            .map_err(|_| ReadError::Seek(failure(states::INTERNAL_ERROR)))?
            .min(bytes.len());
        Ok(bytes[from..].iter().take(most).copied().collect())
    }
    fn log_memory(&self, _: &mut Session, pid: i32) -> SqlResult<bool> {
        Ok(pid == 42)
    }
}

/// A session of a superuser in a node with some files.
pub(crate) fn kit() -> (Kit, Rc<Double>) {
    let initial = initial().expect("the initial catalogs");
    let versions = Rc::new(Leases::new(Rc::new(MemoryHost::new())));
    let catalog = RelCatalog::new(&initial, versions).expect("the catalogs");
    let mut kit = Kit::with_catalogs(&[], initial.tables, |services| Services {
        catalog: Rc::new(catalog),
        ..services
    });
    let mut functions = FnTable::default();
    teseladb_rel_types::register(&mut functions);
    teseladb_rel_catalog::register(&mut functions);
    crate::register(&mut functions);
    let s = &kit.session;
    let services = Services {
        catalog: s.catalog(),
        store: s.store(),
        txn: s.txn(),
        env: s.env(),
        spi: s.spi(),
    };
    kit.session = teseladb_rel_testkit::session(services, Rc::new(functions), s.user, s.database);
    let log = Log {
        insert: 0x1_0234_5700,
        write: 0x1_0234_5678,
        flush: 0x1_0234_5600,
        redo: 0x1_0200_0000,
        timeline: 1,
        segment: SEGMENT,
    };
    let node = Rc::new(Double {
        log: Cell::new(log),
        recovery: Cell::new(None),
        files: RefCell::default(),
        asked: RefCell::default(),
        promotes: Cell::new(true),
    });
    kit.session.slot::<Administration>().0 = Some(node.clone());
    kit.session.guc.set("timezone", "UTC");
    (kit, node)
}

/// Makes the user one that has nothing.
pub(crate) fn become_plain(s: &mut Session) {
    let row = PgAuthid {
        oid: Oid(90_000),
        rolname: "plain".into(),
        rolinherit: true,
        rolconnlimit: -1,
        ..PgAuthid::default()
    };
    s.catalog().insert(s, PgAuthid::CATALOG, row.row()).unwrap();
    teseladb_rel_catalog::increment(s).unwrap();
    s.user = Oid(90_000);
}

fn text(s: &mut Session, type_oid: Oid, value: Option<&Datum>) -> SqlResult<String> {
    let Some(value) = value else { return Ok(String::new()) };
    if type_oid == pg_type::RECORDOID {
        let (desc, row) = deform(s, value)?;
        let columns = desc.attributes.iter().zip(&row.0);
        let all = columns.map(|(c, v)| text(s, c.type_oid, v.as_ref()));
        return Ok(all.collect::<SqlResult<Vec<_>>>()?.join("|"));
    }
    let output = s.type_info(type_oid)?.io[1];
    let shown = s.call(output, Oid::INVALID, &[Some(value.clone())])?;
    Ok(shown.expect("a text").as_str()?.to_owned())
}

fn answer(s: &mut Session, source: &str, args: &[Option<Datum>]) -> SqlResult<String> {
    let filter = [(pg_proc::PROSRC, source.into())];
    let row = s.catalog().scan(s, PgProc::CATALOG, &filter)?;
    let of = PgProc::of(row.first().unwrap_or_else(|| panic!("no function {source}")))?;
    assert_eq!(usize::from(of.pronargs.unsigned_abs()), args.len(), "the arguments of {source}");
    let info = s.function(of.oid)?;
    let mut state = FnState::default();
    let collation = Oid::INVALID;
    let value = s.invoke(&mut FnCall { args, collation, info: &info, state: &mut state })?;
    if !of.proretset {
        return text(s, of.prorettype, value.as_ref());
    }
    let types = of.proallargtypes.clone().unwrap_or_default();
    let mut lines = Vec::new();
    for row in state.set.rows.unwrap_or_default() {
        let types =
            if types.is_empty() { vec![of.prorettype] } else { types[args.len()..].to_vec() };
        assert_eq!(types.len(), row.0.len(), "the columns of {source}");
        let values = types.iter().zip(&row.0).map(|(t, v)| text(s, *t, v.as_ref()));
        lines.push(values.collect::<SqlResult<Vec<_>>>()?.join("|"));
    }
    Ok(lines.join("\n"))
}

fn said(error: &SqlError) -> String {
    let mut out = format!("{}: {}", error.code.as_str(), error.message);
    for (label, more) in [("DETAIL", &error.fields.detail), ("HINT", &error.fields.hint)] {
        if let Some(more) = more {
            out += &format!("\n{label}: {more}");
        }
    }
    out
}

/// What a function says, as the client of the reference writes it: its value, its rows or its error.
pub(crate) fn ask(s: &mut Session, source: &str, args: &[Datum]) -> String {
    let args = args.iter().cloned().map(Some).collect::<Vec<_>>();
    answer(s, source, &args).unwrap_or_else(|error| said(&error))
}
