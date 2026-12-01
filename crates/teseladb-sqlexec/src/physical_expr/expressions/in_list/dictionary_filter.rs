// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use teseladb_columns::array::{Array, AsArray, BooleanArray};
use teseladb_columns::compute::take;
use teseladb_sqlplan::common::Result;

use super::static_filter::{StaticFilter, StaticFilterRef};

/// Adds dictionary-encoded needle support to a filter that expects plain arrays.
/// This wrapper is only used when the input expression returns dictionaries.
pub(super) struct DictionaryFilter {
    inner: StaticFilterRef,
}

impl DictionaryFilter {
    pub(super) fn new(inner: StaticFilterRef) -> Self {
        Self { inner }
    }
}

impl StaticFilter for DictionaryFilter {
    fn null_count(&self) -> usize {
        self.inner.null_count()
    }

    fn contains(&self, needles: &dyn Array, negated: bool) -> Result<BooleanArray> {
        let Some(dictionary) = needles.as_any_dictionary_opt() else {
            return self.inner.contains(needles, negated);
        };
        let values_contains = self.contains(dictionary.values().as_ref(), negated)?;
        let result = take(&values_contains, dictionary.keys(), None)?;
        Ok(result.as_boolean().clone())
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::rc::Rc;

    use teseladb_columns::array::{
        ArrayRef, Decimal128Array, DictionaryArray, Int8Array, Int16Array, Int32Array, Int64Array,
        TimestampNanosecondArray, UInt8Array, UInt16Array, UInt32Array, UInt64Array,
    };

    use super::super::strategy::instantiate_static_filter;
    use super::*;

    #[test]
    fn dictionary_needles_support_all_key_types() -> Result<()> {
        let values: ArrayRef = Rc::new(Int32Array::from(vec![1, 2]));
        let expected = BooleanArray::from(vec![Some(true), Some(false), None]);

        macro_rules! check_keys {
            ($keys:expr) => {{
                let needles = DictionaryArray::try_new($keys, Rc::clone(&values))?;
                let filter = instantiate_static_filter(
                    Rc::new(Int32Array::from(vec![1, 3])),
                    needles.data_type(),
                )?;
                assert_eq!(filter.contains(&needles, false)?, expected);
            }};
        }

        check_keys!(Int8Array::from(vec![Some(0), Some(1), None]));
        check_keys!(Int16Array::from(vec![Some(0), Some(1), None]));
        check_keys!(Int32Array::from(vec![Some(0), Some(1), None]));
        check_keys!(Int64Array::from(vec![Some(0), Some(1), None]));
        check_keys!(UInt8Array::from(vec![Some(0), Some(1), None]));
        check_keys!(UInt16Array::from(vec![Some(0), Some(1), None]));
        check_keys!(UInt32Array::from(vec![Some(0), Some(1), None]));
        check_keys!(UInt64Array::from(vec![Some(0), Some(1), None]));

        Ok(())
    }

    #[test]
    fn nested_dictionary_needles_preserve_nulls() -> Result<()> {
        let values: ArrayRef = Rc::new(Int32Array::from(vec![Some(1), Some(2), None]));
        let inner: ArrayRef =
            Rc::new(DictionaryArray::try_new(Int8Array::from(vec![0, 1, 2]), values)?);
        let needles = DictionaryArray::try_new(
            Int16Array::from(vec![Some(0), Some(1), Some(2), None]),
            inner,
        )?;
        let filter =
            instantiate_static_filter(Rc::new(Int32Array::from(vec![1, 3])), needles.data_type())?;

        assert_eq!(
            filter.contains(&needles, false)?,
            BooleanArray::from(vec![Some(true), Some(false), None, None])
        );
        assert_eq!(
            filter.contains(&needles, true)?,
            BooleanArray::from(vec![Some(false), Some(true), None, None])
        );

        Ok(())
    }

    #[test]
    fn dictionary_timestamp_needles_keep_timezone_compatibility() -> Result<()> {
        let timestamps: ArrayRef =
            Rc::new(TimestampNanosecondArray::from(vec![1, 3]).with_timezone("UTC"));
        let values: ArrayRef =
            Rc::new(TimestampNanosecondArray::from(vec![1, 2]).with_timezone("Europe/Paris"));
        let needles = DictionaryArray::try_new(Int8Array::from(vec![0, 1]), values)?;
        let filter = instantiate_static_filter(timestamps, needles.data_type())?;
        assert_eq!(filter.contains(&needles, false)?, BooleanArray::from(vec![true, false]));

        Ok(())
    }

    #[test]
    fn dictionary_decimal_needles_keep_precision_scale_compatibility() -> Result<()> {
        // Five list values use the hash-set filter.
        let decimals: ArrayRef =
            Rc::new(Decimal128Array::from(vec![1, 3, 5, 7, 9]).with_precision_and_scale(10, 2)?);
        let values: ArrayRef =
            Rc::new(Decimal128Array::from(vec![1, 2]).with_precision_and_scale(11, 3)?);
        let needles = DictionaryArray::try_new(Int8Array::from(vec![0, 1]), values)?;
        let filter = instantiate_static_filter(decimals, needles.data_type())?;
        assert_eq!(filter.contains(&needles, false)?, BooleanArray::from(vec![true, false]));

        Ok(())
    }
}
