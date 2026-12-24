//! Translated from `pgstat_init_function_usage` and `pgstat_end_function_usage` of the reference (see NOTICE): the service
//! that runs the functions that are not written in Rust, which counts them if `track_functions` says so.

use std::rc::Rc;

use teseladb_rel_core::fmgr::FnCall;
use teseladb_rel_core::ids::pg_language;
use teseladb_rel_core::services::{CheckRun, FetchDirection, Spi, SpiPlan, SpiResult};
use teseladb_rel_core::{Datum, Oid, Session, SqlResult};

use super::table::function;
use super::{function_key, of};

/// The service over the real one.
pub struct SessionSpi(pub Rc<dyn Spi>);

/// Whether the functions of a language are counted.
fn is_counted(s: &Session, language: Oid) -> bool {
    match s.guc.get("track_functions") {
        Some("all") => true,
        Some("pl") => language != pg_language::SQLLANGUAGE_ID,
        _ => false,
    }
}

impl Spi for SessionSpi {
    fn prepare(&self, s: &mut Session, text: &str, types: &[Oid]) -> SqlResult<SpiPlan> {
        self.0.prepare(s, text, types)
    }

    fn execute(
        &self,
        s: &mut Session,
        plan: &SpiPlan,
        args: &[Option<Datum>],
        read_only: bool,
        limit: u64,
    ) -> SqlResult<SpiResult> {
        self.0.execute(s, plan, args, read_only, limit)
    }

    fn execute_check(
        &self,
        s: &mut Session,
        plan: &SpiPlan,
        args: &[Option<Datum>],
        how: CheckRun,
    ) -> SqlResult<SpiResult> {
        self.0.execute_check(s, plan, args, how)
    }

    fn open(
        &self,
        s: &mut Session,
        name: Option<&str>,
        plan: &SpiPlan,
        args: &[Option<Datum>],
        read_only: bool,
    ) -> SqlResult<String> {
        self.0.open(s, name, plan, args, read_only)
    }

    fn fetch(&self, s: &mut Session, cursor: &str, count: i64) -> SqlResult<SpiResult> {
        self.0.fetch(s, cursor, count)
    }

    fn close(&self, s: &mut Session, cursor: &str) -> SqlResult<()> {
        self.0.close(s, cursor)
    }

    fn is_open(&self, s: &mut Session, cursor: &str) -> SqlResult<bool> {
        self.0.is_open(s, cursor)
    }

    fn open_scroll(
        &self,
        s: &mut Session,
        name: Option<&str>,
        plan: &SpiPlan,
        args: &[Option<Datum>],
        read_only: bool,
        scroll: Option<bool>,
    ) -> SqlResult<String> {
        self.0.open_scroll(s, name, plan, args, read_only, scroll)
    }

    fn scroll(
        &self,
        s: &mut Session,
        cursor: &str,
        direction: FetchDirection,
        count: i64,
        only_move: bool,
    ) -> SqlResult<SpiResult> {
        self.0.scroll(s, cursor, direction, count, only_move)
    }

    fn pin(&self, s: &mut Session, cursor: &str, pinned: bool) -> SqlResult<()> {
        self.0.pin(s, cursor, pinned)
    }

    fn end_transaction(&self, s: &mut Session, commit: bool, chain: bool) -> SqlResult<()> {
        self.0.end_transaction(s, commit, chain)
    }

    fn call(&self, s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
        if !is_counted(s, call.info.language) {
            return self.0.call(s, call);
        }
        let key = function_key(s, call.info.oid);
        let start = s.env().now();
        let stats = of(s);
        // The time of the calls it makes to itself is not added twice.
        let before = stats.pending.other(key).get(function::TOTAL);
        let elsewhere = stats.functions;
        let result = self.0.call(s, call)?;
        let total = (s.env().now() - start).max(0);
        let stats = of(s);
        let own = total - (stats.functions - elsewhere);
        stats.functions += own;
        let counters = stats.pending.other(key);
        *counters.at(function::CALLS) += 1;
        *counters.at(function::TOTAL) = before + total;
        *counters.at(function::OWN) += own;
        Ok(result)
    }
}
