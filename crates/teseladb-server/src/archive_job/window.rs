//! One window of a range archived: its documents read at the frozen mark, cut by dates into files, written to the
//! object store, checked and proposed (025 FR-061, contracts/archive.md).

use super::*;

impl ArchiveJob {
    /// Reads, writes, checks and proposes the files of `window`: false when an intent stayed
    /// pending and the window waits for a later pass.
    pub(super) fn archive_window(
        &mut self,
        backend: &mut ServerBackend,
        (coll, rule): (&CollectionEntry, &ArchiveRule),
        (route, span, window): (&RouteEntry, &Span, (i64, i64)),
        (cluster, frozen_at): (&str, Hlc),
        report: &mut PassReport,
    ) -> Result<bool, StepError> {
        let bucketed =
            matches!(teseladb_wire::commands::kinds::kind_of(coll)?, CollectionKind::TimeSeries(_));
        let Some((mark, docs)) =
            self.read_window(backend, (span, window), (rule, bucketed), frozen_at, coll.id)?
        else {
            report.waited += 1;
            return Ok(false);
        };
        let (schema, version) = table_schema(backend, coll.id)?;
        let parts = cut_by_dates(docs, window, file::MAX_FILE_BYTES);
        for (sequence, (part_window, rows)) in parts.into_iter().enumerate() {
            let header = FileHeader {
                mark,
                span: span.clone(),
                collection: coll.id,
                schema_version: version,
                field: rule.field.clone(),
            };
            let rows: Vec<ArchiveRow> =
                rows.into_iter().map(|r| ArchiveRow { key: r.key, doc: r.doc }).collect();
            let written = file::write_file(&schema, &header, rows, FileLayout::default())
                .map_err(internal)?;
            // The store puts its own prefix before every key.
            let seq = u32::try_from(sequence).unwrap_or(u32::MAX);
            // The stored bytes, sealed with the cluster's archive key on a node with encryption
            // at rest; the manifest records their length (contract: «cifras del objeto»). A
            // sealed object's name says so, as other readers cannot open it as a Parquet file.
            let sealing = self.sealing_key(backend)?;
            let place = (route.group.0, mark, seq);
            let name = job::object_name("", cluster, coll.id, place, sealing.is_some());
            let stored = match sealing {
                Some((id, ring)) => {
                    crate::at_rest::seal_object_keyed(&ring, id, &name, &written.bytes)
                        .map_err(internal)?
                }
                None => written.bytes,
            };
            self.put(&name, &stored)?;
            self.check(&name, written.checksum)?;
            let stored_bytes = stored.len() as u64;
            let entry = ManifestEntry {
                object: name,
                range: route.group.0,
                span: span.clone(),
                window: part_window,
                mark,
                rows: written.rows,
                bytes: stored_bytes,
                checksum: written.checksum,
                min: written.min,
                max: written.max,
                schema_version: version,
                released: rule.release,
                ..ManifestEntry::default()
            };
            let add =
                CatalogCommand::ArchiveManifestAdd { collection: coll.id, entry: Box::new(entry) };
            backend.catalog_write(add)?;
            report.files += 1;
            report.rows += written.rows;
            report.bytes += stored_bytes;
        }
        Ok(true)
    }

    /// The documents of `window` in `span` and the mark they were read at, above `frozen_at`
    /// (the `Freeze`'s mark), once no intent of the span is pending; `None` when one stays
    /// pending through [`INTENT_ROUNDS`] reads.
    fn read_window(
        &mut self,
        backend: &mut ServerBackend,
        (span, window): (&Span, (i64, i64)),
        (rule, bucketed): (&ArchiveRule, bool),
        frozen_at: Hlc,
        collection: u32,
    ) -> Result<Option<(Hlc, Vec<Read>)>, StepError> {
        'rounds: for _ in 0..INTENT_ROUNDS {
            let now = backend.clock_mark();
            let mark = match frozen_at >= now {
                true => Hlc { physical: frozen_at.physical, logical: frozen_at.logical + 1 },
                false => now,
            };
            let mut docs = Vec::new();
            let mut from = span.0.clone();
            loop {
                let rows = match backend.scan_at_mark((&from, &span.1), mark, SCAN_BATCH) {
                    Ok(rows) => rows,
                    Err(e) if is_intent_pending(&e) => {
                        teseladb_io::engine::wait::sleep(INTENT_PAUSE);
                        continue 'rounds;
                    }
                    Err(e) => return Err(e.into()),
                };
                let Some((last, _)) = rows.last() else { break };
                from = [last.as_slice(), &[0]].concat();
                let full = rows.len() == SCAN_BATCH;
                for (key, doc) in rows {
                    // A stored document that does not read as one is not archived: it is counted and logged, and
                    // the pass goes on with the others (before, the window's test dropped it without a trace).
                    if let Err(e) = crate::archive_cleanup::stored_document(&doc) {
                        crate::archive_metrics::corrupt_skipped(collection, &key, &e);
                        continue;
                    }
                    let inside = if bucketed {
                        job::bucket_in_window(&doc, &rule.field, window)
                    } else {
                        job::in_window(&doc, &rule.field, window)
                    };
                    if inside {
                        let date = date_of(&doc, &rule.field, bucketed);
                        docs.push(Read { key, doc, date });
                    }
                }
                if !full {
                    break;
                }
            }
            return Ok(Some((mark, docs)));
        }
        Ok(None)
    }

    /// Stores `bytes` under `name`, by parts when they are many.
    fn put(&mut self, name: &str, bytes: &[u8]) -> Result<(), StepError> {
        let mut upload =
            Upload::new(name.to_owned(), PART_BYTES.max(MIN_PART_BYTES)).map_err(internal)?;
        upload.push(bytes);
        upload.close();
        while let Some(op) = upload.next_op() {
            match self.store.run(op) {
                Ok(reply) => upload.done(reply).map_err(internal)?,
                Err(e) => {
                    // The upload's own failure is the one returned; an abort that fails too leaves the parts in the
                    // store until its own rule for unfinished uploads removes them, and the log says so.
                    if let Some(abort) = upload.abort()
                        && let Err(abort_error) = self.store.run(abort)
                    {
                        crate::log::defer_failure(
                            crate::log::Level::Warn,
                            "An unfinished upload to the archive's store was not aborted",
                            &abort_error,
                        );
                    }
                    return Err(e.into());
                }
            }
        }
        match upload.stored() {
            Some(_) => Ok(()),
            None => Err(internal(format!("the upload of {name} did not end"))),
        }
    }

    /// Reads `name` back whole and checks its pages and the checksum of its documents.
    fn check(&mut self, name: &str, checksum: u64) -> Result<(), StepError> {
        match self.store.run(Op::Get { key: name.to_owned(), range: None })? {
            Reply::Bytes(bytes) => {
                let plain = crate::at_rest::open_archived(
                    &self.keys,
                    self.encryption.as_ref(),
                    name,
                    &bytes,
                )
                .map_err(internal)?;
                file::check_file(&plain, checksum).map_err(internal)?;
                Ok(())
            }
            other => Err(internal(format!("{name} read back as {other:?}"))),
        }
    }
}

/// The date of a document (or a bucket's last measurement) that orders it in the files and
/// places it in a file's sub-window: the date the range freezes and hides it by. The document was read once
/// already (a corrupt one is skipped before), so `.ok()` here drops nothing; a document without the date sorts
/// first.
fn date_of(doc: &[u8], field: &str, bucketed: bool) -> i64 {
    let path = job::frozen_field(field, bucketed);
    teseladb_bson::RawDoc::from_bytes(doc)
        .ok()
        .and_then(|d| teseladb_range::archive::date_of(d, &path))
        .unwrap_or(i64::MIN)
}

/// The schema of collection `id`'s table at its current version: the declared or sampled one,
/// or `_id` and `_doc` alone when it has none.
fn table_schema(
    backend: &mut ServerBackend,
    id: u32,
) -> Result<(teseladb_columns::datatypes::SchemaRef, u64), StepError> {
    use teseladb_sql::schema::{Source, SqlSchema};

    let entry = backend.sql_schema(id);
    let version = entry.as_ref().map_or(0, |e| e.version);
    let schema = match entry.and_then(|e| e.schema) {
        Some(record) => teseladb_sql::catalog::schema_of(&record, version).map_err(internal)?,
        None => SqlSchema::new(Vec::new(), Source::Sampled),
    };
    // Every column of a file takes nulls, `_id` too: a document whose `_id` is not of the type the
    // schema says (an integer where the default is an ObjectId) still goes into the file, whole in
    // `_doc`, with a null `_id` column.
    let table = schema.table_schema();
    let fields: Vec<teseladb_columns::datatypes::Field> =
        table.fields().iter().map(|f| f.as_ref().clone().with_nullable(true)).collect();
    Ok((Rc::new(teseladb_columns::datatypes::Schema::new(fields)), version))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::date_of;

    #[test]
    fn a_document_that_does_not_read_or_has_no_date_sorts_first() {
        assert_eq!(date_of(&[1, 2, 3], "at", false), i64::MIN);
        let no_date = teseladb_bson::Document::new().with("x", 1).to_bytes().expect("a document");
        assert_eq!(date_of(&no_date, "at", false), i64::MIN);
    }

    #[test]
    fn a_document_s_date_orders_it() {
        let at = teseladb_bson::Value::DateTime(1_700_000_000_000);
        let doc = teseladb_bson::Document::new().with("at", at).to_bytes().expect("a document");
        assert_eq!(date_of(&doc, "at", false), 1_700_000_000_000);
    }
}
