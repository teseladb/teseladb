// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use teseladb_columns::array::{ArrayRef, BooleanArray};
use teseladb_columns::downcast_dictionary_array;
use teseladb_sqlplan::arrow_error;
use teseladb_sqlplan::common::ScalarValue;
use teseladb_sqlplan::expr_common::accumulator::Accumulator;
use teseladb_sqlplan::internal_err;

/// Dictionary count accumulator.
#[derive(Debug)]
pub struct DictionaryCountAccumulator {
    inner: Box<dyn Accumulator>,
}

impl DictionaryCountAccumulator {
    /// Makes it with its signature.
    pub fn new(inner: Box<dyn Accumulator>) -> Self {
        Self { inner }
    }
}

impl Accumulator for DictionaryCountAccumulator {
    fn update_batch(&mut self, values: &[ArrayRef]) -> teseladb_sqlplan::common::Result<()> {
        let values: Vec<_> = values
            .iter()
            .map(|dict| {
                downcast_dictionary_array! {
                    dict => {
                        let buff: BooleanArray = dict.occupancy().into();
                        teseladb_columns::compute::filter(
                            dict.values(),
                            &buff
                        ).map_err(|e| arrow_error!(e))
                    },
                    _ => internal_err!("DictionaryCountAccumulator only supports dictionary arrays")
                }
            })
            .collect::<Result<Vec<_>, _>>()?;
        self.inner.update_batch(values.as_slice())
    }

    fn evaluate(&mut self) -> teseladb_sqlplan::common::Result<ScalarValue> {
        self.inner.evaluate()
    }

    fn size(&self) -> usize {
        self.inner.size()
    }

    fn state(&mut self) -> teseladb_sqlplan::common::Result<Vec<ScalarValue>> {
        self.inner.state()
    }

    fn merge_batch(&mut self, states: &[ArrayRef]) -> teseladb_sqlplan::common::Result<()> {
        self.inner.merge_batch(states)
    }
}
