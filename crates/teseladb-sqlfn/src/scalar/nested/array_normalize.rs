// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! [`ScalarUDFImpl`] definitions for array_normalize function.

use crate::scalar::nested::utils::{make_scalar_function, needs_norm_scale, norm_scale};
use std::rc::Rc;
use teseladb_columns::array::{
    Array, ArrayRef, Float64Array, GenericListArray, NullBufferBuilder, OffsetSizeTrait,
};
use teseladb_columns::buffer::OffsetBuffer;
use teseladb_columns::datatypes::{
    DataType,
    DataType::{FixedSizeList, LargeList, List, Null},
    Field,
};
use teseladb_sqlplan::common::cast::{as_float64_array, as_generic_list_array};
use teseladb_sqlplan::common::utils::{
    ListCoercion, coerced_type_with_base_type_only, offset_span_len,
};
use teseladb_sqlplan::common::{Result, utils::take_function_args};
use teseladb_sqlplan::expr::{
    ColumnarValue, Documentation, ScalarFunctionArgs, ScalarUDFImpl, Signature, Volatility,
};
use teseladb_sqlplan::{internal_err, plan_err};

make_udf_expr_and_func!(
    ArrayNormalize,
    array_normalize,
    array,
    "returns the L2-normalized vector for a numeric array.",
    array_normalize_udf
);

/// The SQL function `array_normalize`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct ArrayNormalize {
    signature: Signature,
    aliases: Vec<String>,
}

impl ArrayNormalize {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(crate::doc::section("Array Functions"), "Returns the L2-normalized vector for the input numeric array, computed as `array[i] / sqrt(sum(array[i]^2))` per element. Returns NULL if the input is NULL, contains NULL elements, or has zero magnitude (all elements are zero). Returns an empty array for an empty input array.".to_string(), "array_normalize(array)".to_string())
                .with_sql_example(r#"```sql
> select array_normalize([3.0, 4.0]);
+----------------------------------+
| array_normalize(List([3.0,4.0])) |
+----------------------------------+
| [0.6, 0.8]                       |
+----------------------------------+
```"#)
                .with_argument("array", "Array expression. Can be a constant, column, or function, and any combination of array operators.")
                .build()
        })
    }
}

impl Default for ArrayNormalize {
    fn default() -> Self {
        Self::new()
    }
}

impl ArrayNormalize {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self {
            signature: Signature::user_defined(Volatility::Immutable),
            aliases: vec!["list_normalize".to_string()],
        }
    }
}

impl ScalarUDFImpl for ArrayNormalize {
    fn name(&self) -> &str {
        "array_normalize"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, arg_types: &[DataType]) -> Result<DataType> {
        // After `coerce_types`, `arg_types[0]` is one of List(Float64) or LargeList(Float64).
        Ok(arg_types[0].clone())
    }

    fn coerce_types(&self, arg_types: &[DataType]) -> Result<Vec<DataType>> {
        let [arg_type] = take_function_args(self.name(), arg_types)?;
        let coercion = Some(&ListCoercion::FixedSizedListToList);

        if !matches!(arg_type, Null | List(_) | LargeList(_) | FixedSizeList(..)) {
            return plan_err!("{} does not support type {arg_type}", self.name());
        }

        let coerced = if matches!(arg_type, Null) {
            List(Rc::new(Field::new_list_field(DataType::Float64, true)))
        } else {
            coerced_type_with_base_type_only(arg_type, &DataType::Float64, coercion)
        };

        Ok(vec![coerced])
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        make_scalar_function(array_normalize_inner)(&args.args)
    }

    fn aliases(&self) -> &[String] {
        &self.aliases
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}

fn array_normalize_inner(args: &[ArrayRef]) -> Result<ArrayRef> {
    let [array] = take_function_args("array_normalize", args)?;
    match array.data_type() {
        List(_) => general_array_normalize::<i32>(args),
        LargeList(_) => general_array_normalize::<i64>(args),
        arg_type => {
            internal_err!("array_normalize received unexpected type after coercion: {arg_type}")
        }
    }
}

fn general_array_normalize<O: OffsetSizeTrait>(arrays: &[ArrayRef]) -> Result<ArrayRef> {
    let list_array = as_generic_list_array::<O>(&arrays[0])?;
    let values = as_float64_array(list_array.values())?;
    let offsets = list_array.offsets();

    let mut new_values: Vec<f64> = Vec::with_capacity(offset_span_len(offsets));
    let mut new_offsets = Vec::<O>::with_capacity(list_array.len() + 1);
    new_offsets.push(O::zero());
    let mut nulls = NullBufferBuilder::new(list_array.len());

    for row in 0..list_array.len() {
        if list_array.is_null(row) {
            nulls.append_null();
            new_offsets.push(new_offsets[row]);
            continue;
        }

        let start = offsets[row].as_usize();
        let end = offsets[row + 1].as_usize();
        let len = end - start;

        let slice = values.slice(start, len);
        if slice.null_count() != 0 {
            nulls.append_null();
            new_offsets.push(new_offsets[row]);
            continue;
        }

        let vals = slice.values();

        // Empty array: return empty array (no normalization needed, no division by zero risk)
        if len == 0 {
            nulls.append_non_null();
            new_offsets.push(new_offsets[row]);
            continue;
        }

        // Compute squared magnitude.
        let mut sq_sum = 0.0;
        for i in 0..len {
            sq_sum += vals[i] * vals[i];
        }

        // If a square may have overflowed or underflowed, recompute with scaled
        // values. Dividing the scaled values by the scaled magnitude gives the
        // same unit vector.
        let scale =
            if needs_norm_scale(sq_sum, len) { norm_scale(vals.iter().copied()) } else { None };
        if let Some(scale) = scale {
            sq_sum = 0.0;
            for i in 0..len {
                let scaled = vals[i] * scale;
                sq_sum += scaled * scaled;
            }
        }

        // Zero magnitude: undefined normalization. Emit NULL row.
        if sq_sum == 0.0 {
            nulls.append_null();
            new_offsets.push(new_offsets[row]);
            continue;
        }

        let mag = sq_sum.sqrt();
        match scale {
            Some(scale) => new_values.extend(vals.iter().map(|v| v * scale / mag)),
            None => new_values.extend(vals.iter().map(|v| v / mag)),
        }
        nulls.append_non_null();
        new_offsets.push(new_offsets[row] + O::usize_as(len));
    }

    let values_array = Rc::new(Float64Array::from(new_values));
    let field = Rc::new(Field::new_list_field(DataType::Float64, true));

    Ok(Rc::new(GenericListArray::<O>::try_new(
        field,
        OffsetBuffer::new(new_offsets.into()),
        values_array,
        nulls.finish(),
    )?))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn test_sliced_capacity() -> Result<()> {
        crate::scalar::nested::utils::tests::check_sliced_list_behavior(|input| {
            array_normalize_inner(std::slice::from_ref(input))
        })
    }
}
