// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use std::rc::Rc;

use teseladb_columns::array::{Array, BooleanArray};
use teseladb_sqlplan::common::Result;

pub(super) type StaticFilterRef = Rc<dyn StaticFilter>;

/// Trait for InList static filters.
///
/// Static filters store a pre-computed set of values (the haystack) and check
/// whether needle values are contained in that set. The haystack is always
/// represented in its non-dictionary (value) type. Dictionary haystacks are
/// flattened before construction.
///
/// Dictionary-encoded needles are unwrapped before the concrete filter is called.
pub(super) trait StaticFilter {
    fn null_count(&self) -> usize;

    /// Checks if non-dictionary needles are contained in this filter's haystack.
    fn contains(&self, needles: &dyn Array, negated: bool) -> Result<BooleanArray>;
}
