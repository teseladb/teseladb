//! A fragment where it runs: its frame checked against its specification, its output partitioned, and the
//! [`FragmentRun`] that drives its operators and sends what they give.

use super::*;

pub(super) fn partitioning(spec: &FragmentSpec, schema: &SchemaRef) -> Result<Partitioning> {
    partitioning_of(&spec.out, schema)
}

/// What a fragment frame from another node must hold before anything runs: an attempt the coordinator runs (1 to
/// [`MAX_ATTEMPTS`]), a destination for its output (the sender indexes them by partition), and, on a retry, pieces
/// inside the span of its specification (they are read as they come: a piece outside it would read keys of another
/// collection than the one the user was authorized on).
fn check_frame(frame: &SqlFragment, spec: &FragmentSpec) -> Result<()> {
    if frame.attempt == 0 || frame.attempt > MAX_ATTEMPTS {
        return Err(coded::internal(format!(
            "fragment {} opened at attempt {}, outside 1 to {MAX_ATTEMPTS}",
            frame.fragment, frame.attempt
        )));
    }
    if frame.outputs.is_empty() {
        return Err(coded::internal(format!(
            "fragment {} opened without a destination",
            frame.fragment
        )));
    }
    let (start, end) = (&spec.scan.start, &spec.scan.end);
    if frame.pieces.iter().any(|piece| !span_within(&piece.start, &piece.end, start, end)) {
        return Err(coded::internal(format!(
            "fragment {} retried with a piece outside its span",
            frame.fragment
        )));
    }
    Ok(())
}

impl FragmentRun {
    /// Opens the fragment `frame` came with from `coordinator`.
    ///
    /// # Errors
    ///
    /// The specification is not one, names a function or a table the node does not know, the user may not read
    /// the collection, or the range cannot be cut. The caller answers [`end_frame`] to the coordinator.
    pub fn open(
        coordinator: NodeId,
        frame: SqlFragment,
        host: &mut dyn FragmentHost,
    ) -> Result<Self> {
        let spec = FragmentSpec::decode(&frame.spec)?;
        check_frame(&frame, &spec)?;
        host.admit(&frame, &spec)?;
        let schema = host.output_schema(&spec)?;
        let mark = read_mark(&frame);
        let pieces =
            if frame.pieces.is_empty() { host.pieces(&spec, mark)? } else { frame.pieces.clone() };
        let mut sender = ExchangeSender::try_new(
            frame.exchange,
            frame.fragment,
            frame.attempt,
            partitioning(&spec, &schema)?,
            frame.outputs.len(),
            schema,
            statement_seed(frame.statement),
        )?;
        sender.set_max_frame_bytes(MAX_FRAME_ROWS_BYTES);
        Ok(Self {
            frame,
            coordinator,
            spec,
            mark,
            pieces,
            next_piece: 0,
            current: None,
            sender,
            announced: false,
            finished: false,
            filters: Vec::new(),
            live: crate::sql_filters::SharedFilters::default(),
            store: Box::new(MemorySpillStore::default()),
            ended: None,
            away: BTreeMap::new(),
            away_error: None,
            counters: RemoteCounters::default(),
            credit_waiting: false,
        })
    }

    /// What its operators did so far, by their number, and the peak of its memory: what its `SqlEnd` carries when it
    /// ends well.
    pub fn counters(&self) -> &RemoteCounters {
        &self.counters
    }

    /// Notes whether its sender waits for credit now, counting each wait once, when it starts
    /// (`teseladb_sql_exchange_credit_waits_total`).
    fn note_credit(&mut self, waiting: bool) {
        if waiting && !self.credit_waiting {
            crate::sql::metrics::credit_wait();
        }
        self.credit_waiting = waiting;
    }

    /// Ends it with `outcome`, counting the end once by its result (`teseladb_sql_fragments_total{result}`).
    fn record_end(&mut self, outcome: Outcome) {
        use crate::sql::metrics::{FragmentResult, fragment_ended};
        if self.ended.is_none() {
            fragment_ended(match outcome {
                Outcome::Done => FragmentResult::Ok,
                Outcome::Cancelled => FragmentResult::Cancelled,
                Outcome::Failed(_) => FragmentResult::Error,
            });
        }
        self.ended = Some(outcome);
    }

    /// The same fragment, its operators spilling to `store` (the node's temporary store on the shard it runs on).
    #[must_use]
    pub fn with_spill(mut self, store: Box<dyn FragmentSpill>) -> Self {
        self.store.clear();
        self.store = store;
        self
    }

    /// Takes what a piece read away gave (FR-045): the rows of the first piece away go to the exchange at once,
    /// those of a later piece wait until every piece before it ended, so the chunks leave in the order of the
    /// pieces. What comes for a piece that is not away (the fragment ended, or another attempt sent it) is dropped.
    pub fn on_piece(&mut self, out: PieceOut) {
        match out {
            PieceOut::Rows { piece, partition, bytes } => {
                let first = self.away.keys().next() == Some(&piece);
                match self.away.get_mut(&piece) {
                    Some(_) if first => self.sender.push_rows(piece, partition, bytes),
                    Some(away) => away.rows.push((partition, bytes)),
                    None => {}
                }
            }
            PieceOut::Done { piece, counters } => {
                if let Some(away) = self.away.get_mut(&piece) {
                    away.done = true;
                    self.counters.add(&counters);
                    self.settle();
                }
            }
            PieceOut::Failed { piece, error } => {
                if self.away.contains_key(&piece) && self.away_error.is_none() {
                    self.away_error = Some(error);
                }
            }
        }
    }

    /// The pieces away that ended, from the first: each ends its chunk, and the next piece's rows go on.
    fn settle(&mut self) {
        while let Some(mut first) = self.away.first_entry() {
            let number = *first.key();
            for (partition, bytes) in std::mem::take(&mut first.get_mut().rows) {
                self.sender.push_rows(number, partition, bytes);
            }
            if !first.get().done {
                break;
            }
            first.remove();
            self.sender.end_chunk(number);
        }
    }

    /// The pieces in the node's queue or being read away.
    pub fn pieces_away(&self) -> usize {
        self.away.len()
    }

    fn away_piece(&self, number: u32) -> AwayPiece {
        AwayPiece {
            statement: self.frame.statement,
            fragment: self.frame.fragment,
            attempt: self.frame.attempt,
            spec: self.frame.spec.clone(),
            number,
            span: self.pieces[number as usize].clone(),
            mark: self.mark,
            filters: self.filters.clone(),
            partitions: self.frame.outputs.len(),
            seed: statement_seed(self.frame.statement),
        }
    }

    /// The statement.
    pub fn statement(&self) -> u128 {
        self.frame.statement
    }

    /// The fragment.
    pub fn fragment(&self) -> u32 {
        self.frame.fragment
    }

    /// Its attempt.
    pub fn attempt(&self) -> u8 {
        self.frame.attempt
    }

    /// The pieces it reads, in order.
    pub fn pieces(&self) -> &[KeySpan] {
        &self.pieces
    }

    /// The dynamic filters it applies.
    pub fn filters(&self) -> &[DynamicFilter] {
        &self.filters
    }

    /// Takes a frame for it: a credit of one of its receivers, a dynamic filter or its end.
    ///
    /// # Errors
    ///
    /// A filter whose bytes are not one.
    pub fn on_frame(&mut self, frame: &SqlFrame) -> Result<()> {
        match frame {
            SqlFrame::Credit { exchange, sender, partition, attempt, bytes, .. }
                if *exchange == self.frame.exchange
                    && *sender == self.frame.fragment
                    && *attempt == self.frame.attempt =>
            {
                self.sender.grant(*partition as usize, u64::from(*bytes));
            }
            SqlFrame::Filter { column, filter, .. } => {
                let filter = DynamicFilter::decode(column, filter)?;
                {
                    use crate::sql_filter_trace::{Step, note};
                    note(Step::FilterReceived, 1);
                    let planned = u64::try_from(self.next_piece).unwrap_or(u64::MAX);
                    let left = self.pieces.len().saturating_sub(self.next_piece);
                    note(Step::PiecesPlannedBeforeFilter, planned);
                    note(Step::PiecesLeftForFilter, u64::try_from(left).unwrap_or(u64::MAX));
                }
                // A top-k's threshold that tightened replaces the one it sent before.
                self.filters.retain(|older| !filter.supersedes(older));
                self.filters.push(filter.clone());
                // The piece being read here takes it at its next step (025 FR-052).
                self.live.borrow_mut().take(filter);
            }
            SqlFrame::End { .. } => self.record_end(Outcome::Cancelled),
            _ => {}
        }
        Ok(())
    }

    fn flush(&mut self, out: &mut Vec<(NodeId, SqlFrame)>) {
        while let Some((partition, frame)) = self.sender.next_frame() {
            let node = self.frame.outputs[partition].node;
            out.push((node, batch_to_wire(self.frame.statement, partition as u32, &frame)));
        }
    }

    fn end(&mut self, outcome: Outcome) -> Progress {
        self.current = None;
        self.store.clear();
        self.away.clear();
        self.record_end(outcome.clone());
        Progress::Ended(outcome)
    }

    pub(super) fn fail(&mut self, error: &SqlError, out: &mut Vec<(NodeId, SqlFrame)>) -> Progress {
        out.push((self.coordinator, end_frame(self.frame.statement, self.frame.fragment, error)));
        self.end(Outcome::Failed(code_of(error).unwrap_or(coded::INTERNAL_ERROR)))
    }

    /// One step: at most one operator step of the piece it reads, with a budget of `units`; the frames to send go
    /// to `out`.
    pub fn step(
        &mut self,
        host: &mut dyn FragmentHost,
        env: &StatementEnv,
        units: u64,
        out: &mut Vec<(NodeId, SqlFrame)>,
    ) -> Progress {
        if let Some(outcome) = &self.ended {
            return Progress::Ended(outcome.clone());
        }
        if host.now_ms() >= self.frame.deadline_ms {
            let error = coded::max_time_expired("the statement's deadline passed in a fragment");
            return self.fail(&error, out);
        }
        // The decision is the simulator's too (`teseladb_sqlexec::remote_end`).
        if teseladb_sqlexec::remote_end::ends_without_coordinator(host.is_alive(self.coordinator)) {
            return self.end(Outcome::Cancelled);
        }
        if !self.announced {
            self.announced = true;
            out.push((self.coordinator, self.pieces_frame()));
        }
        self.flush(out);
        if self.finished {
            let waiting = self.sender.waiting_frames() > 0;
            self.note_credit(waiting);
            if waiting {
                return Progress::Waiting;
            }
            // Counters only under `EXPLAIN ANALYZE`: any other statement's end carries none.
            let counters = if self.spec.statement.analyze {
                self.counters.held(env.memory.peak() as u64);
                counters_bytes(&self.counters)
            } else {
                Bytes::default()
            };
            let done = SqlFrame::End {
                statement: self.frame.statement,
                fragment: Some(self.frame.fragment),
                reason: SqlEndReason::Done,
                counters,
            };
            out.push((self.coordinator, done));
            return self.end(Outcome::Done);
        }
        match self.advance(host, env, units) {
            Ok(progress) => {
                self.flush(out);
                progress
            }
            Err(error) => self.fail(&error, out),
        }
    }

    pub(super) fn advance(
        &mut self,
        host: &mut dyn FragmentHost,
        env: &StatementEnv,
        units: u64,
    ) -> Result<Progress> {
        if let Some(error) = self.away_error.take() {
            return Err(SqlError::External(Box::new(error)));
        }
        if self.current.is_none() {
            if self.next_piece == self.pieces.len() {
                if !self.away.is_empty() {
                    return Ok(Progress::Waiting);
                }
                self.sender.finish();
                self.finished = true;
                return Ok(Progress::Working);
            }
            let no_credit = !self.sender.wants_chunks();
            self.note_credit(no_credit);
            if no_credit || self.away.len() >= MOST_PIECES_AWAY {
                return Ok(Progress::Waiting);
            }
            let number = self.next_piece as u32;
            // FR-045: the piece waits in the node's common queue; one the queue does not take is read here, once no
            // piece before it is away, so the chunks leave in order.
            if host.send_away(self.away_piece(number)).is_ok() {
                self.away.insert(number, Away::default());
                self.next_piece += 1;
                return Ok(Progress::Working);
            }
            if !self.away.is_empty() {
                return Ok(Progress::Waiting);
            }
            let piece = &self.pieces[self.next_piece];
            let planned = host.piece_plan_live(&self.spec, piece, self.mark, &self.live)?;
            let (root, count) = PieceCount::start(planned, self.spec.statement.analyze);
            self.next_piece += 1;
            self.current = Some(Current { number, root, stepper: Stepper::new(), count });
        }
        let Some(current) = self.current.as_mut() else {
            return Ok(Progress::Working);
        };
        let mut budget = Budget::new(units);
        let store = &mut self.store;
        // The step and what it spills count in the node's metrics as a statement's own steps do (FR-086).
        let operator = current.stepper.operator(&current.root);
        let start = std::time::Instant::now();
        let advanced =
            current.stepper.advance(&mut current.root, env, &mut budget, &mut |request| {
                if let IoRequest::SpillWrite { chunk, .. } = &request {
                    crate::sql::metrics::spilled(operator, chunk.len() as u64);
                }
                store.execute(request)
            })?;
        let allowed = std::time::Duration::from_micros(units / crate::sql::driver::UNITS_PER_MICRO);
        let elapsed = start.elapsed();
        if current.count.is_some() {
            // The step's time goes to the operator that took it, for `EXPLAIN ANALYZE` (FR-039).
            let micros = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
            current.stepper.charge(&current.root, micros);
        }
        crate::sql::metrics::step(operator, elapsed, allowed);
        match advanced {
            Advance::Batch(batch) => {
                let given = batch.num_rows();
                let mut batch = batch;
                for filter in &self.filters {
                    batch = filter.apply(&batch)?;
                }
                if let Some(count) = &mut current.count {
                    count.filtered(given, batch.num_rows());
                }
                self.sender.push(current.number, &batch)?;
            }
            Advance::Done => {
                if let Some(count) = &current.count {
                    self.counters.add(&count.counters());
                }
                self.sender.end_chunk(current.number);
                self.current = None;
            }
            Advance::Stepped(_) => {}
        }
        Ok(Progress::Working)
    }

    fn pieces_frame(&self) -> SqlFrame {
        SqlFrame::Batch(SqlBatch {
            statement: self.frame.statement,
            exchange: self.frame.exchange,
            sender: self.frame.fragment,
            partition: 0,
            attempt: self.frame.attempt,
            piece: 0,
            seq: 0,
            last_of_piece: false,
            last_of_sender: false,
            body: SqlBatchBody::Pieces(
                self.pieces.iter().enumerate().map(|(i, span)| (i as u32, span.clone())).collect(),
            ),
        })
    }
}
