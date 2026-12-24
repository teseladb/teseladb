use std::rc::Rc;

use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::window::{ArgOfRow, Seek, Window, WindowCall};
use teseladb_rel_core::{FnCall, FnInfo, FnState, Oid, Session, SqlResult};

use crate::testing::{Test, Value, describe};

/// A row of a partition. The frame goes from the first one to the last one equal to it.
struct Rows {
    /// What each row is sorted by, and the arguments.
    rows: Rc<Vec<(String, Vec<Value>)>>,
    current: i64,
}

impl Rows {
    fn at(&self, n: usize, row: i64, end: i64) -> ArgOfRow {
        let row = usize::try_from(row).ok().filter(|_| row < end)?;
        self.rows.get(row).map(|row| row.1[n].clone())
    }
}

impl Window for Rows {
    fn check_null_treatment(&self, _: bool, _: &str) -> SqlResult<()> {
        Ok(())
    }

    fn position(&self) -> i64 {
        self.current
    }

    fn row_count(&self, _: &mut Session) -> SqlResult<i64> {
        Ok(self.rows.len() as i64)
    }

    fn set_mark(&self, _: &mut Session, position: i64) -> SqlResult<()> {
        assert!(position <= self.current);
        Ok(())
    }

    fn are_peers(&self, _: &mut Session, a: i64, b: i64) -> SqlResult<bool> {
        Ok(self.rows[a as usize].0 == self.rows[b as usize].0)
    }

    fn arg_current(&self, _: &mut Session, n: usize) -> SqlResult<Value> {
        Ok(self.rows[self.current as usize].1[n].clone())
    }

    fn arg_in_partition(
        &self,
        _: &mut Session,
        n: usize,
        offset: i32,
        from: Seek,
        _: bool,
    ) -> SqlResult<ArgOfRow> {
        assert_eq!(from, Seek::Current);
        Ok(self.at(n, self.current + i64::from(offset), self.rows.len() as i64))
    }

    fn arg_in_frame(
        &self,
        _: &mut Session,
        n: usize,
        offset: i32,
        from: Seek,
        _: bool,
    ) -> SqlResult<ArgOfRow> {
        let key = &self.rows[self.current as usize].0;
        let end = self.rows.iter().rposition(|row| row.0 == *key).unwrap() as i64 + 1;
        let first = if from == Seek::Tail { end - 1 } else { 0 };
        Ok(self.at(n, first + i64::from(offset), end))
    }
}

fn run(test: &mut Test, function: Oid, rows: &str) -> SqlResult<Vec<Value>> {
    let mut read = Vec::new();
    for row in rows.split(";;") {
        let mut cells = row.split('|');
        let key = cells.next().unwrap().to_owned();
        let value = |text| if text == "\\N" { None } else { test.val(t::INT4OID, text) };
        read.push((key, cells.map(value).collect::<Vec<Value>>()));
    }
    let rows = Rc::new(read);
    let s = test.s();
    // The executor calls it whatever its arguments are, which the function reads by itself.
    let info = FnInfo { strict: false, ..(*s.function(function)?).clone() };
    let args = vec![None; rows[0].1.len()];
    let state = &mut FnState::default();
    let mut results = Vec::new();
    for current in 0..rows.len() as i64 {
        let window = Rows { rows: rows.clone(), current };
        state.context = Some(Rc::new(WindowCall(Rc::new(window))));
        let call = &mut FnCall { args: &args, collation: Oid::INVALID, info: &info, state };
        results.push(s.invoke(call)?);
    }
    Ok(results)
}

/// The answers are of the reference, over partitions made at random (`tests/windows.py`).
#[test]
fn the_functions_of_windows_give_what_the_reference_gives() {
    let test = &mut Test::new();
    let mut wrong = Vec::new();
    for line in include_str!("cases/answers.tsv").lines() {
        let [function, result, rows, wanted] = line.split('\t').collect::<Vec<_>>()[..] else {
            panic!("{line}")
        };
        let given = match run(test, Oid(function.parse().unwrap()), rows) {
            Err(e) => format!("!{}", describe(e)),
            Ok(values) => {
                let result = Oid(result.parse().unwrap());
                let show = |v: &Value| match v {
                    None => "\\N".to_owned(),
                    Some(_) => test.show(result, v),
                };
                values.iter().map(show).collect::<Vec<_>>().join(";;")
            }
        };
        if given != wanted {
            wrong.push(format!("{line}\n    gives {given}"));
        }
    }
    assert!(wrong.is_empty(), "{} are wrong:\n{}", wrong.len(), wrong.join("\n"));
}

#[test]
fn a_function_of_windows_needs_one() {
    let test = &mut Test::new();
    let error = test.call(teseladb_rel_core::functions::F_ROW_NUMBER, &[], &[]).unwrap_err();
    assert_eq!(error.message, "window function called in non-window context");
}
