// Licensed to the Apache Software Foundation (ASF) under one
// or more contributor license agreements.  See the NOTICE file
// distributed with this work for additional information
// regarding copyright ownership.  The ASF licenses this file
// to you under the Apache License, Version 2.0 (the
// "License"); you may not use this file except in compliance
// with the License.  You may obtain a copy of the License at
//
//   http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing,
// software distributed under the License is distributed on an
// "AS IS" BASIS, WITHOUT WARRANTIES OR CONDITIONS OF ANY
// KIND, either express or implied.  See the License for the
// specific language governing permissions and limitations
// under the License.

use crate::data::bit_iterator::BitSliceIterator;
use crate::data::contains_nulls;
use std::mem::size_of;

use crate::data::array_data::ArrayData;

use super::utils::equal_len;

pub(crate) const NULL_SLICES_SELECTIVITY_THRESHOLD: f64 = 0.4;

pub(super) fn primitive_equal<T>(
    lhs: &ArrayData,
    rhs: &ArrayData,
    lhs_start: usize,
    rhs_start: usize,
    len: usize,
) -> bool {
    let byte_width = size_of::<T>();
    let lhs_values = &lhs.buffers()[0].as_slice()[lhs.offset() * byte_width..];
    let rhs_values = &rhs.buffers()[0].as_slice()[rhs.offset() * byte_width..];

    // Only checking one null mask here because by the time the control flow reaches
    // this point, the equality of the two masks would have already been verified.
    if !contains_nulls(lhs.nulls(), lhs_start, len) {
        // without nulls, we just need to compare slices
        equal_len(
            lhs_values,
            rhs_values,
            lhs_start * byte_width,
            rhs_start * byte_width,
            len * byte_width,
        )
    } else {
        let selectivity_frac = lhs.null_count() as f64 / lhs.len() as f64;

        // The null masks of the two ranges are equal (`equal_range` and `equal` compare them
        // first), so the left mask alone says which slots and runs hold values on both sides.
        let lhs_nulls = lhs.nulls().unwrap();

        if selectivity_frac >= NULL_SLICES_SELECTIVITY_THRESHOLD {
            // with nulls, we need to compare item by item whenever it is not null
            (0..len).all(|i| {
                let lhs_pos = lhs_start + i;
                lhs_nulls.is_null(lhs_pos)
                    || equal_len(
                        lhs_values,
                        rhs_values,
                        lhs_pos * byte_width,
                        (rhs_start + i) * byte_width,
                        byte_width, // 1 * byte_width since we are comparing a single entry
                    )
            })
        } else {
            BitSliceIterator::new(lhs_nulls.validity(), lhs_start + lhs_nulls.offset(), len).all(
                |(start, end)| {
                    equal_len(
                        lhs_values,
                        rhs_values,
                        (lhs_start + start) * byte_width,
                        (rhs_start + start) * byte_width,
                        (end - start) * byte_width,
                    )
                },
            )
        }
    }
}
