//! The reader of a range for a fragment: the read mark of a statement, a piece's read, and the operator that gives
//! the batches of a range ([`RangeReader`]).

use super::*;

/// Whether the coordinator gave a mark to read at; without one each range is read as of its latest write.
pub(super) fn mark_is_set(mark: Hlc) -> bool {
    mark.physical != 0 || mark.logical != 0
}

/// The read mark of a fragment that reads at `mark`: exactly there, without a window of uncertainty (FR-023); none
/// when the coordinator gave no mark.
pub(super) fn read_mark_at(mark: Hlc) -> Option<teseladb_txn::causal::ReadMark> {
    mark_is_set(mark).then_some(teseladb_txn::causal::ReadMark {
        at: mark,
        learned: false,
        uncertain_to: None,
    })
}

impl PieceRead {
    /// How a piece of a fragment of `statement` is read at `mark`.
    pub(super) fn of(
        mark: Hlc,
        statement: &teseladb_sqlexec::fragment::StatementSpec,
    ) -> PieceRead {
        PieceRead { mark: read_mark_at(mark), view: true, replica: statement.replica }
    }

    /// Sets `backend` to read so.
    pub(super) fn apply(self, backend: &mut ServerBackend) {
        backend.set_read_mark(self.mark);
        backend.set_view_reads_at_mark(self.view);
        backend.set_replica_reads_at_mark(self.replica);
    }
}

/// The database and the collection of `spec`'s scan, which names it `db.collection`.
pub(super) fn table_of(spec: &FragmentSpec) -> (String, String) {
    let (database, collection) = spec.scan.collection.split_once('.').unwrap_or(("", ""));
    (database.to_owned(), collection.to_owned())
}

impl std::fmt::Debug for RangeReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RangeReader").field("rows", &self.rows).finish_non_exhaustive()
    }
}

impl RangeReader {
    pub(super) fn read(
        &mut self,
        budget: &mut Budget,
    ) -> Result<Option<teseladb_sqlexec::operator::Batch>> {
        let Some(next) = self.next.take() else { return Ok(None) };
        let found = self
            .backend
            .scan(&next, &self.end, self.rows, ReadConcern::Local)
            .map_err(from_command)?;
        if found.len() == self.rows
            && let Some((key, _)) = found.last()
        {
            let mut after = key.clone();
            after.push(0);
            self.next = Some(after);
        }
        if found.is_empty() {
            return Ok(None);
        }
        let mut decoder = BatchDecoder::new(Rc::clone(&self.schema), None);
        let mut bytes = 0;
        for (_, document) in &found {
            bytes += document.len();
            decoder.push_row(document).map_err(|e| SqlError::Execution(e.to_string()))?;
        }
        budget.charge(found.len(), bytes);
        let batch = decoder.finish().map_err(|e| SqlError::Execution(e.to_string()))?;
        let (database, collection) = &self.table;
        teseladb_wire::commands::sql::scan::count_mismatches(
            database,
            collection,
            decoder.mismatches(),
        );
        // A fragment of `count(*)` reads no column: its batches are their rows.
        let options = teseladb_columns::record_batch::RecordBatchOptions::new()
            .with_row_count(Some(found.len()));
        Ok(Some(teseladb_columns::record_batch::RecordBatch::try_new_with_options(
            Rc::clone(&self.schema),
            batch.columns().to_vec(),
            &options,
        )?))
    }
}

impl Operator for RangeReader {
    fn step(&mut self, budget: &mut Budget, _input: &mut Inputs, _env: &StatementEnv) -> Step {
        match self.read(budget) {
            Ok(Some(batch)) => Step::Output(batch),
            Ok(None) => Step::Done,
            Err(error) => Step::Failed(error),
        }
    }

    fn schema(&self) -> SchemaRef {
        Rc::clone(&self.schema)
    }

    fn inputs(&self) -> usize {
        0
    }

    fn name(&self) -> &'static str {
        "RangeScan"
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_mark_of_zero_is_no_mark_and_any_other_is_one() {
        assert!(!mark_is_set(Hlc { physical: 0, logical: 0 }));
        assert!(mark_is_set(Hlc { physical: 0, logical: 1 }));
        assert!(mark_is_set(Hlc { physical: 1, logical: 0 }));
        assert!(read_mark_at(Hlc { physical: 0, logical: 1 }).is_some(), "a logical tick alone");
    }
}
