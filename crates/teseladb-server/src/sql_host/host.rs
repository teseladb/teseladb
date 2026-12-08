//! The node as the host of its fragments ([`NodeHost`], the production [`FragmentHost`]): their reads, spills,
//! exchanges and filters.

use super::*;
use teseladb_sql::schema_gate::{PLANNED_WITH, SchemaAt, wait_for_planned};

/// The longest a fragment waits for its node to apply the schema record its statement was planned with.
const SCHEMA_WAIT: Duration = Duration::from_secs(10);

/// The pause between two reads of the node's copy of the catalogue while a fragment waits for a schema record.
const SCHEMA_PAUSE: Duration = Duration::from_millis(2);

/// How long a fragment whose statement ends at `deadline_ms` (Unix milliseconds) waits at `now_ms` for a schema record:
/// until then, at most [`SCHEMA_WAIT`].
fn schema_wait(deadline_ms: u64, now_ms: u64) -> Duration {
    Duration::from_millis(deadline_ms.saturating_sub(now_ms)).min(SCHEMA_WAIT)
}

/// The clock, in Unix milliseconds.
fn unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

impl NodeHost {
    pub(super) fn new(handle: NodeHandle, post: Option<PiecePost>, node: FragmentNode) -> Self {
        let seed = handle.node.0;
        Self {
            handle: handle.clone(),
            backend: ServerBackend::new(handle, seed),
            functions: node_functions(),
            config: Rc::new(ConfigOptions::default()),
            env: None,
            post,
            stop: Arc::new(AtomicBool::new(false)),
            node,
            peers: crate::sql::peers::Watch::default(),
            vector: false,
            deadline_ms: u64::MAX,
        }
    }

    /// The reader of the operators of piece `piece` of `spec` at `mark`: the search of the range's vector index when the
    /// fragment has one (026 FR-053), the scan `scan` otherwise (`teseladb_sqlexec::vector_search::fragment_reader`).
    fn piece_source(
        &mut self,
        spec: &FragmentSpec,
        mark: Hlc,
        scan: impl FnOnce() -> Result<Box<dyn Operator>>,
    ) -> Result<Box<dyn Operator>> {
        let mut index = vector::NodeVectorReader {
            node: &mut self.backend,
            shared: &self.handle.sessions,
            tools: (&self.functions, &self.config),
            read: (PieceRead::of(mark, &spec.statement), self.deadline_ms),
        };
        teseladb_sqlexec::vector_search::fragment_reader(spec, scan, &mut index)
    }

    /// A seed for the backend of a piece read on another reactor.
    fn backend_seed(&mut self) -> u64 {
        teseladb_wire::commands::Backend::random(&mut self.backend)
    }

    /// Whether what its pieces read away comes from fold threads, whose rows are copied onto the fragment's shard.
    pub(super) fn copies_away(&self) -> bool {
        self.handle.folds.is_some()
    }

    /// The rows of the batches of the fragment `spec` here (FR-029, FR-082): on a node dedicated to reads, this node's
    /// `sqlBatchRows` or 8,192; elsewhere the coordinator's.
    fn batch_rows(&self, spec: &FragmentSpec) -> usize {
        let dedicated = driver::dedicated();
        if !dedicated {
            return driver::leaf_batch_rows(spec.batch_rows, &self.node.params, false);
        }
        driver::leaf_batch_rows(spec.batch_rows, &self.node.params, true)
    }

    /// Whether this node's copy of the catalogue keeps version `planned` of the schema of collection `id` (`collection`
    /// as the fragment names it), the one its statement was planned with (025 FR-019, FR-023). The coordinator planned
    /// after applying the record; this node may not have applied it yet (F013: the first statement after a rename
    /// proposes the record of the new name), and waits for it until the statement's deadline, at most
    /// [`SCHEMA_WAIT`].
    fn planned_schema(
        &mut self,
        collection: &str,
        id: u32,
        planned: u64,
        deadline_ms: u64,
    ) -> Result<()> {
        let until = Instant::now() + schema_wait(deadline_ms, unix_ms());
        let at = wait_for_planned(
            planned,
            || self.backend.sql_schema(id).map(|schema| schema.version),
            || {
                if Instant::now() >= until {
                    return false;
                }
                wait::sleep(SCHEMA_PAUSE);
                true
            },
        );
        match at {
            SchemaAt::Planned => Ok(()),
            SchemaAt::Changed => Err(not_supported(format!(
                "the schema of {collection} is not at the version {planned} {PLANNED_WITH}"
            ))),
            SchemaAt::Behind => Err(not_supported(format!(
                "this node did not apply in time the version {planned} of the schema of {collection}"
            ))),
        }
    }

    /// Whether `user` may `find` on `ns`, with this node's users and roles.
    fn authorize(&mut self, user: &UserName, ns: &Namespace) -> Result<()> {
        let roles =
            self.backend.user(user).map_err(from_command)?.map(|u| u.roles).unwrap_or_default();
        let privileges =
            Graph::new(&mut self.backend).inherit(&roles, None).map_err(from_command)?.privileges;
        if authz::allows(&privileges, &Target::collection(&ns.db, &ns.coll), ActionType::Find) {
            Ok(())
        } else {
            Err(coded(
                13,
                "Unauthorized",
                format!("not authorized on {} to read {}", ns.db, ns.coll),
            ))
        }
    }
}

impl FragmentHost for NodeHost {
    fn admit(&mut self, frame: &SqlFragment, spec: &FragmentSpec) -> Result<()> {
        let (db, coll) =
            spec.scan.collection.split_once('.').ok_or_else(|| {
                SqlError::Plan("a fragment's collection without its database".into())
            })?;
        let ns = Namespace { db: db.to_owned(), coll: coll.to_owned() };
        let entry = self.backend.collection(&ns).map_err(from_command)?.ok_or_else(|| {
            coded(26, "NamespaceNotFound", format!("table '{}' not found", spec.scan.collection))
        })?;
        // The keys the fragment reads are the collection's documents (of one of its partitions): the user is
        // authorized below on the collection the specification names, and a span of other keys would read another
        // collection's documents, or its indexes, under that authorization.
        let (first, past) = teseladb_wire::commands::query::documents_of(&entry);
        let spans = teseladb_wire::commands::partition_spans(&mut self.backend, &first, &past)
            .unwrap_or_else(|| vec![(first, past)]);
        let (start, end) = (&spec.scan.start, &spec.scan.end);
        if !spans.iter().any(|(first, past)| span_within(start, end, first, past)) {
            return Err(coded(
                13,
                "Unauthorized",
                format!("a fragment of {} reads keys that are not its documents", ns.coll),
            ));
        }
        if let Ok(planned) = u64::try_from(spec.scan.schema_version)
            && planned > 0
        {
            self.planned_schema(&spec.scan.collection, entry.id, planned, frame.deadline_ms)?;
        }
        if !frame.user.is_empty() {
            let user = UserName { user: frame.user.clone(), db: frame.auth_db.clone() };
            self.authorize(&user, &ns)?;
        }
        // On a node dedicated to reads its own batch rows (lane L, T200); elsewhere the coordinator's.
        let rows = self.batch_rows(spec);
        let (functions, config, env) = statement_tools(spec, rows)?;
        self.functions = functions;
        self.config = config;
        spec.check_functions(|name| self.functions.knows(name))?;
        // In the shard's share and with the node's operator limit (FR-034, FR-038).
        self.env = Some(self.node.bound(env));
        self.backend.set_read_mark(read_mark_at(frame.mark));
        self.vector = spec.vector.is_some();
        self.deadline_ms = frame.deadline_ms;
        Ok(())
    }

    fn send_away(&mut self, piece: AwayPiece) -> std::result::Result<(), AwayPiece> {
        // The search of a vector index reads its one piece where its fragment runs.
        if self.vector {
            return Err(piece);
        }
        let Some(post) = self.post else { return Err(piece) };
        let reactors = self.handle.senders.len();
        // As the folds: a node told to fold each range on its core (`TESELADB_FOLD_PIECES=0`) or with one reactor
        // and no fold thread reads each piece where its fragment runs.
        if self.handle.folds.is_none() && (self.handle.fold_pieces == 0 || reactors < 2) {
            return Err(piece);
        }
        let seed = self.backend_seed();
        let h = &self.handle;
        let kept = piece.clone();
        let job = AwayJob { piece, post, stop: Arc::clone(&self.stop) };
        let queued = match h.folds.as_ref() {
            Some(pool) => pool
                .submit(Box::new(move |backend: &mut ServerBackend| job.on_fold_thread(backend)))
                .is_ok(),
            None => {
                let h = NodeHandle { folds: None, fold_pieces: 0, ..h.clone() };
                crate::backend::queue_piece(reactors, Box::new(move || job.on_reactor(h, seed)))
                    .is_ok()
            }
        };
        if queued { Ok(()) } else { Err(kept) }
    }

    fn output_schema(&mut self, spec: &FragmentSpec) -> Result<SchemaRef> {
        let empty = Node::leaf(Box::new(BatchSource::new(read_schema(spec)?, Vec::new())));
        Ok(fragment_operators(spec, empty, &self.functions, &self.config)?.1)
    }

    fn pieces(&mut self, spec: &FragmentSpec, mark: Hlc) -> Result<Vec<KeySpan>> {
        // FR-045: by the block bounds of the view of the range that holds the span, when this node's core
        // publishes one; the pieces are cut on the latest LSM version, which bounds the blocks at any mark too.
        let (start, end) = (&spec.scan.start, &spec.scan.end);
        // A fragment whose range gives the count of its span at the mark reads it as one piece, its count (025,
        // `teseladb_sqlexec::statistics`); if the view moves on before the piece is planned, the piece is read whole.
        let whole = KeySpan { start: start.clone(), end: end.clone() };
        // The search of the range's vector index finds the nearest rows of the whole range at once (026 FR-053).
        if spec.vector.is_some() || piece_count(&mut self.backend, spec, &whole, mark).is_some() {
            return Ok(vec![whole]);
        }
        let view = self.handle.routes.lookup(start).and_then(|entry| {
            self.handle.views.get(usize::from(entry.core)).and_then(|views| views.get(entry.group))
        });
        Ok(crate::sql::pieces::pieces_of(view.as_deref(), start, end))
    }

    fn piece_plan(
        &mut self,
        spec: &FragmentSpec,
        piece: &KeySpan,
        mark: Hlc,
        filters: &[DynamicFilter],
    ) -> Result<Node> {
        PIECES_HERE.fetch_add(1, Ordering::Relaxed);
        let tools = (&self.functions, &self.config);
        if spec.vector.is_none()
            && let Some((root, _)) = statistics_piece(&mut self.backend, spec, piece, mark, tools)
        {
            return Ok(root);
        }
        let mut backend = self.backend.fresh();
        // The mark the fragment reads at (`sql_fragments::read_mark`), not the frame's: the seam of T083 may move it.
        PieceRead::of(mark, &spec.statement).apply(&mut backend);
        // The dynamic filters the fragment has now: one that came while an earlier piece was read tightens this one
        // (025 FR-052).
        let rows = self.batch_rows(spec);
        let scan = || piece_reader(backend, spec, piece, (filters, None), rows);
        let reader = self.piece_source(spec, mark, scan)?;
        Ok(fragment_operators(spec, Node::leaf(reader), &self.functions, &self.config)?.0)
    }

    fn piece_plan_live(
        &mut self,
        spec: &FragmentSpec,
        piece: &KeySpan,
        mark: Hlc,
        live: &crate::sql_filters::SharedFilters,
    ) -> Result<Node> {
        PIECES_HERE.fetch_add(1, Ordering::Relaxed);
        let tools = (&self.functions, &self.config);
        if spec.vector.is_none()
            && let Some((root, _)) = statistics_piece(&mut self.backend, spec, piece, mark, tools)
        {
            return Ok(root);
        }
        let mut backend = self.backend.fresh();
        PieceRead::of(mark, &spec.statement).apply(&mut backend);
        // The dynamic filters the fragment has now, and those that come while the piece is read, which its scan takes
        // at its next step (025 FR-052).
        let filters = live.borrow().filters().to_vec();
        let rows = self.batch_rows(spec);
        let scan = || piece_reader(backend, spec, piece, (filters.as_slice(), Some(live)), rows);
        let reader = self.piece_source(spec, mark, scan)?;
        // The threshold of the piece's own top-k is a filter of its fragment: the scan of this piece takes it at
        // its next step, and the pieces planned after it start with it.
        let threshold = Some(crate::sql_filters::threshold_sink(live));
        let reader = Node::leaf(reader);
        Ok(fragment_operators_sending(spec, reader, &self.functions, &self.config, threshold)?.0)
    }

    fn is_alive(&self, node: NodeId) -> bool {
        self.peers.is_alive(node)
    }

    fn now_ms(&self) -> u64 {
        crate::clock::wall_ms()
    }
}
