//! A keyed stage's specification as it travels: [`StageSpec`] written to a document and read back, with its join
//! kind by name and its columns by place.

use super::*;

pub(super) fn join_name(kind: JoinType) -> Option<&'static str> {
    Some(match kind {
        JoinType::Inner => "inner",
        JoinType::Left => "left",
        JoinType::Right => "right",
        JoinType::Full => "full",
        JoinType::Semi => "semi",
        JoinType::Anti => "anti",
        JoinType::Cross => return None,
    })
}

fn join_of(name: &str) -> Result<JoinType> {
    Ok(match name {
        "inner" => JoinType::Inner,
        "left" => JoinType::Left,
        "right" => JoinType::Right,
        "full" => JoinType::Full,
        "semi" => JoinType::Semi,
        "anti" => JoinType::Anti,
        _ => return Err(bad("kind of join")),
    })
}

fn columns_value(columns: &[usize]) -> Value {
    Value::Array(
        columns
            .iter()
            .map(|&column| Value::Int64(i64::try_from(column).unwrap_or(i64::MAX)))
            .collect(),
    )
}

fn columns_of(doc: &Document, key: &str) -> Result<Vec<usize>> {
    array(doc, key)?
        .iter()
        .map(|value| match value {
            Value::Int64(column) => usize::try_from(*column).map_err(|_| bad(key)),
            Value::Int32(column) => usize::try_from(*column).map_err(|_| bad(key)),
            _ => Err(bad(key)),
        })
        .collect()
}

fn u32_of(doc: &Document, key: &str) -> Result<u32> {
    u32::try_from(int(doc, key)?).map_err(|_| bad(key))
}

/// Whether a chain is one: no step with a limit, and only the last one reduces.
fn chain_is_one(post: &[FragmentSpec]) -> bool {
    let last = post.len().saturating_sub(1);
    post.iter()
        .enumerate()
        .all(|(index, step)| step.scan.limit.is_none() && (step.partial.is_none() || index == last))
}

impl StageSpec {
    /// What the functions of the stage see of the statement: its first input's.
    pub fn statement(&self) -> StatementSpec {
        self.inputs.first().map(|input| input.source.spec().statement.clone()).unwrap_or_default()
    }

    /// Gives every input what the functions see of the statement (FR-040) and the client's rows per batch (FR-029).
    pub fn set_statement(&mut self, statement: &StatementSpec, client_batch_rows: Option<u32>) {
        for input in &mut self.inputs {
            let spec = input.source.spec_mut();
            spec.statement = statement.clone();
            spec.client_batch_rows = client_batch_rows;
        }
    }

    /// Whether it is fed by another stage, has a chain, or sends elsewhere than to the coordinator: a stage of
    /// [`CHAINED_SPEC_VERSION`].
    pub fn chained(&self) -> bool {
        !self.post.is_empty()
            || self.out.kind != OutKind::Gather
            || self.inputs.iter().any(|input| matches!(input.source, StageSource::Stage(_)))
            || matches!(self.op, StageOp::HashJoin { null_aware: true, .. })
    }

    /// The specification as a document.
    pub fn to_document(&self) -> Document {
        let mut stage = Document::new();
        stage.push("partition", Value::Int64(i64::from(self.partition)));
        stage.push("core", Value::Int64(i64::from(self.core)));
        let inputs = self
            .inputs
            .iter()
            .map(|input| {
                let mut item = Document::new();
                item.push("exchange", Value::Int64(i64::from(input.exchange)));
                item.push("firstSender", Value::Int64(i64::from(input.first_sender)));
                item.push("senders", Value::Int64(i64::from(input.senders)));
                match &input.source {
                    StageSource::Leaf(leaf) => {
                        item.push("leaf", Value::Document(leaf.to_document()))
                    }
                    StageSource::Stage(step) => {
                        item.push("stage", Value::Document(step.to_document()));
                    }
                }
                Value::Document(item)
            })
            .collect();
        stage.push("inputs", Value::Array(inputs));
        let mut op = Document::new();
        match &self.op {
            StageOp::FinalAggregate => op.push("kind", "finalAggregate"),
            StageOp::HashJoin {
                kind,
                left_keys,
                right_keys,
                filter,
                null_equal,
                build,
                null_aware,
            } => {
                op.push("kind", "hashJoin");
                op.push("join", join_name(*kind).unwrap_or("inner"));
                op.push("leftKeys", columns_value(left_keys));
                op.push("rightKeys", columns_value(right_keys));
                if let Some(filter) = filter {
                    op.push("filter", filter.to_value());
                }
                op.push("nullEqual", *null_equal);
                op.push(
                    "build",
                    match build {
                        BuildSide::Left => "left",
                        BuildSide::Right => "right",
                    },
                );
                // Only for `NOT IN`: every other join's specification is unchanged.
                if *null_aware {
                    op.push("nullAware", true);
                }
            }
        }
        stage.push("op", Value::Document(op));
        // Only with a chain: the specification of every other stage is unchanged.
        if !self.post.is_empty() {
            let post = self.post.iter().map(|step| Value::Document(step.to_document())).collect();
            stage.push("post", Value::Array(post));
        }
        stage.push("out", self.out.to_value());
        stage.push("batchRows", Value::Int64(i64::from(self.batch_rows)));
        stage.push("credit", Value::Int64(i64::try_from(self.credit).unwrap_or(i64::MAX)));
        let mut doc = Document::new();
        let version = if self.chained() { CHAINED_SPEC_VERSION } else { SPEC_VERSION };
        doc.push("v", Value::Int32(version));
        doc.push(STAGE, Value::Document(stage));
        doc
    }

    /// The specification as bytes of BSON.
    ///
    /// # Errors
    ///
    /// The document does not encode.
    pub fn encode(&self) -> Result<Vec<u8>> {
        self.to_document()
            .to_bytes()
            .map_err(|e| SqlError::Internal(format!("a keyed stage does not encode: {e}")))
    }

    /// Whether `bytes`, the spec of an `SqlFragment` frame, are a keyed stage's (else a leaf's, or nothing).
    pub fn is_stage(bytes: &[u8]) -> bool {
        RawDoc::from_bytes_with(bytes, Limits::default())
            .is_ok_and(|raw| Document::from(raw).get(STAGE).is_some())
    }

    /// The specification in `bytes`, which come from another node: whatever they hold, a specification or an error.
    ///
    /// # Errors
    ///
    /// Bytes that are not BSON, or a document that is not a keyed stage of a version this node reads.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let raw = RawDoc::from_bytes_with(bytes, Limits::default())
            .map_err(|e| SqlError::Plan(format!("a keyed stage specification is not BSON: {e}")))?;
        let doc = Document::from(raw);
        let version = int(&doc, "v")?;
        if version != i64::from(SPEC_VERSION) && version != i64::from(CHAINED_SPEC_VERSION) {
            return Err(SqlError::Plan("a keyed stage specification of another version".into()));
        }
        let stage = document(get(&doc, STAGE)?, STAGE)?;
        let inputs = array(stage, "inputs")?
            .iter()
            .map(|value| {
                let item = document(value, "input")?;
                let source = match item.get("stage") {
                    Some(step) => {
                        StageSource::Stage(FragmentSpec::from_document(document(step, "stage")?)?)
                    }
                    None => StageSource::Leaf(FragmentSpec::from_document(document(
                        get(item, "leaf")?,
                        "leaf",
                    )?)?),
                };
                Ok(StageInput {
                    exchange: u32_of(item, "exchange")?,
                    first_sender: u32_of(item, "firstSender")?,
                    senders: u32_of(item, "senders")?,
                    source,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let op_doc = document(get(stage, "op")?, "op")?;
        let op = match string(op_doc, "kind")?.as_str() {
            "finalAggregate" => {
                let partial = inputs.first().and_then(|input| input.source.spec().partial.as_ref());
                if inputs.len() != 1 || !matches!(partial, Some(PartialSpec::Aggregate { .. })) {
                    return Err(bad("input of a final aggregation"));
                }
                StageOp::FinalAggregate
            }
            "hashJoin" => {
                if inputs.len() != 2 {
                    return Err(bad("inputs of a join"));
                }
                let left_keys = columns_of(op_doc, "leftKeys")?;
                let right_keys = columns_of(op_doc, "rightKeys")?;
                if left_keys.is_empty() || left_keys.len() != right_keys.len() {
                    return Err(bad("keys of a join"));
                }
                let kind = join_of(&string(op_doc, "join")?)?;
                let build = match string(op_doc, "build")?.as_str() {
                    "left" => BuildSide::Left,
                    "right" => BuildSide::Right,
                    _ => return Err(bad("build side")),
                };
                let null_aware = match op_doc.get("nullAware") {
                    None => false,
                    Some(_) => boolean(op_doc, "nullAware")?,
                };
                // `NOT IN` is an anti join that builds its right side, as the coordinator plans it.
                if null_aware
                    && !(matches!(kind, JoinType::Anti) && matches!(build, BuildSide::Right))
                {
                    return Err(bad("a null-aware join that is not an anti join building right"));
                }
                StageOp::HashJoin {
                    kind,
                    left_keys,
                    right_keys,
                    filter: op_doc
                        .get("filter")
                        .map(|value| ExprSpec::from_value(value, "filter"))
                        .transpose()?,
                    null_equal: boolean(op_doc, "nullEqual")?,
                    build,
                    null_aware,
                }
            }
            _ => return Err(bad("kind of keyed stage")),
        };
        let post = match stage.get("post") {
            None => Vec::new(),
            Some(_) => array(stage, "post")?
                .iter()
                .map(|value| FragmentSpec::from_document(document(value, "post")?))
                .collect::<Result<Vec<_>>>()?,
        };
        if !chain_is_one(&post) {
            return Err(bad("chain of a keyed stage"));
        }
        let batch_rows = u32_of(stage, "batchRows")?;
        if batch_rows == 0 || batch_rows > MAX_BATCH_ROWS {
            return Err(bad("batchRows"));
        }
        let spec = Self {
            partition: u32_of(stage, "partition")?,
            core: u32_of(stage, "core")?,
            inputs,
            op,
            post,
            out: OutSpec::from_value(get(stage, "out")?)?,
            batch_rows,
            credit: u64::try_from(int(stage, "credit")?).map_err(|_| bad("credit"))?,
        };
        // What only the chained version carries never comes under the first one.
        if version == i64::from(SPEC_VERSION) && spec.chained() {
            return Err(bad("a keyed stage of version 1 with a chain"));
        }
        Ok(spec)
    }

    /// Every function the stage names: those of what feeds its inputs, of its join condition and of its chain.
    pub fn functions(&self) -> Vec<&str> {
        let mut out: Vec<&str> =
            self.inputs.iter().flat_map(|input| input.source.spec().functions()).collect();
        if let StageOp::HashJoin { filter: Some(filter), .. } = &self.op {
            filter.functions(&mut out);
        }
        out.extend(self.post.iter().flat_map(FragmentSpec::functions));
        for key in &self.out.keys {
            key.functions(&mut out);
        }
        out
    }

    /// Checks that the node knows every function the stage names; an unknown one refuses it with
    /// `CommandNotSupported`.
    ///
    /// # Errors
    ///
    /// `CommandNotSupported` naming the first unknown function.
    pub fn check_functions(&self, known: impl Fn(&str) -> bool) -> Result<()> {
        match self.functions().into_iter().find(|name| !known(name)) {
            Some(name) => Err(error::not_supported(format!(
                "the function {name} of a keyed stage is not known here"
            ))),
            None => Ok(()),
        }
    }
}
