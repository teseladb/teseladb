// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use std::rc::Rc;

use teseladb_columns::array::cast::AsArray;
use teseladb_columns::array::types::Int32Type;
use teseladb_columns::array::{Array, PrimitiveArray};
use teseladb_columns::buffer::NullBuffer;
use teseladb_columns::datatypes::DataType::Time32;
use teseladb_columns::datatypes::{DataType, Time32SecondType, TimeUnit};
use teseladb_columns::time::prelude::*;

use teseladb_sqlplan::common::types::{NativeType, logical_int32, logical_string};
use teseladb_sqlplan::common::{Result, ScalarValue, utils::take_function_args};
use teseladb_sqlplan::exec_err;
use teseladb_sqlplan::expr::{
    ColumnarValue, Documentation, ScalarFunctionArgs, ScalarUDFImpl, Signature, Volatility,
};
use teseladb_sqlplan::expr_common::signature::{Coercion, TypeSignatureClass};

/// The SQL function `make_time`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct MakeTimeFunc {
    signature: Signature,
}

impl MakeTimeFunc {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(crate::doc::section("Time and Date Functions"), "Make a time from hour/minute/second component parts.".to_string(), "make_time(hour, minute, second)".to_string())
                .with_sql_example(r#"```sql
> select make_time(13, 23, 1);
+-------------------------------------------+
| make_time(Int64(13),Int64(23),Int64(1))   |
+-------------------------------------------+
| 13:23:01                                  |
+-------------------------------------------+
> select make_time('23', '01', '31');
+-----------------------------------------------+
| make_time(Utf8("23"),Utf8("01"),Utf8("31"))   |
+-----------------------------------------------+
| 23:01:31                                      |
+-----------------------------------------------+
```

Additional examples can be found [here](https://github.com/apache/tessellate/blob/main/tessellate-examples/examples/builtin_functions/date_time.rs)
"#)
                .with_argument("hour", "Hour to use when making the time. Can be a constant, column or function, and any combination of arithmetic operators.")
                .with_argument("minute", "Minute to use when making the time. Can be a constant, column or function, and any combination of arithmetic operators.")
                .with_argument("second", "Second to use when making the time. Can be a constant, column or function, and any combination of arithmetic operators.")
                .build()
        })
    }
}

impl Default for MakeTimeFunc {
    fn default() -> Self {
        Self::new()
    }
}

impl MakeTimeFunc {
    /// Makes it with its signature.
    pub fn new() -> Self {
        let int = Coercion::new_implicit(
            TypeSignatureClass::Native(logical_int32()),
            vec![TypeSignatureClass::Integer, TypeSignatureClass::Native(logical_string())],
            NativeType::Int32,
        );
        Self { signature: Signature::coercible(vec![int; 3], Volatility::Immutable) }
    }
}

impl ScalarUDFImpl for MakeTimeFunc {
    fn name(&self) -> &str {
        "make_time"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _arg_types: &[DataType]) -> Result<DataType> {
        Ok(Time32(TimeUnit::Second))
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let [hours, minutes, seconds] = take_function_args(self.name(), args.args)?;

        match (hours, minutes, seconds) {
            (ColumnarValue::Scalar(h), _, _) if h.is_null() => {
                Ok(ColumnarValue::Scalar(ScalarValue::Time32Second(None)))
            }
            (_, ColumnarValue::Scalar(m), _) if m.is_null() => {
                Ok(ColumnarValue::Scalar(ScalarValue::Time32Second(None)))
            }
            (_, _, ColumnarValue::Scalar(s)) if s.is_null() => {
                Ok(ColumnarValue::Scalar(ScalarValue::Time32Second(None)))
            }
            (
                ColumnarValue::Scalar(ScalarValue::Int32(Some(hours))),
                ColumnarValue::Scalar(ScalarValue::Int32(Some(minutes))),
                ColumnarValue::Scalar(ScalarValue::Int32(Some(seconds))),
            ) => {
                let mut value = 0;
                make_time_inner(hours, minutes, seconds, |seconds: i32| value = seconds)?;
                Ok(ColumnarValue::Scalar(ScalarValue::Time32Second(Some(value))))
            }
            (hours, minutes, seconds) => {
                let len = args.number_rows;
                let hours = hours.into_array(len)?;
                let minutes = minutes.into_array(len)?;
                let seconds = seconds.into_array(len)?;

                let hours = hours.as_primitive::<Int32Type>();
                let minutes = minutes.as_primitive::<Int32Type>();
                let seconds = seconds.as_primitive::<Int32Type>();

                let nulls =
                    NullBuffer::union_many([hours.nulls(), minutes.nulls(), seconds.nulls()]);

                let mut values = Vec::with_capacity(len);
                for i in 0..len {
                    if nulls.as_ref().is_some_and(|n| n.is_null(i)) {
                        values.push(0);
                    } else {
                        make_time_inner(
                            hours.value(i),
                            minutes.value(i),
                            seconds.value(i),
                            |seconds: i32| values.push(seconds),
                        )?;
                    }
                }

                Ok(ColumnarValue::Array(Rc::new(PrimitiveArray::<Time32SecondType>::new(
                    values.into(),
                    nulls,
                ))))
            }
        }
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}

/// Converts the hour/minute/second fields to an `i32` representing the seconds from
/// midnight and invokes `time_consumer_fn` with the value
fn make_time_inner<F: FnMut(i32)>(
    hour: i32,
    minute: i32,
    second: i32,
    mut time_consumer_fn: F,
) -> Result<()> {
    let h = match hour {
        0..=24 => hour as u32,
        _ => return exec_err!("Hour value '{hour:?}' is out of range"),
    };
    let m = match minute {
        0..=60 => minute as u32,
        _ => return exec_err!("Minute value '{minute:?}' is out of range"),
    };
    let s = match second {
        0..=60 => second as u32,
        _ => return exec_err!("Second value '{second:?}' is out of range"),
    };

    if let Some(time) = NaiveTime::from_hms_opt(h, m, s) {
        time_consumer_fn(time.num_seconds_from_midnight() as i32);
        Ok(())
    } else {
        exec_err!("Unable to parse time from {hour}, {minute}, {second}")
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use crate::scalar::datetime::make_time::MakeTimeFunc;
    use std::rc::Rc;
    use teseladb_columns::array::{Array, Int32Array, Time32SecondArray};
    use teseladb_columns::datatypes::TimeUnit::Second;
    use teseladb_columns::datatypes::{DataType, Field};
    use teseladb_sqlplan::common::SqlError;
    use teseladb_sqlplan::common::config::ConfigOptions;
    use teseladb_sqlplan::expr::{ColumnarValue, ScalarFunctionArgs, ScalarUDFImpl};

    fn invoke_make_time_with_args(
        args: Vec<ColumnarValue>,
        number_rows: usize,
    ) -> Result<ColumnarValue, SqlError> {
        let arg_fields = args
            .iter()
            .map(|arg| Field::new("a", arg.data_type(), true).into())
            .collect::<Vec<_>>();
        let args = ScalarFunctionArgs {
            args,
            arg_fields,
            number_rows,
            return_field: Field::new("f", DataType::Time32(Second), true).into(),
            config_options: Rc::new(ConfigOptions::default()),
        };

        MakeTimeFunc::new().invoke_with_args(args)
    }

    #[test]
    fn test_make_time() {
        let hours = Rc::new((4..8).map(Some).collect::<Int32Array>());
        let minutes = Rc::new((1..5).map(Some).collect::<Int32Array>());
        let seconds = Rc::new((11..15).map(Some).collect::<Int32Array>());
        let batch_len = hours.len();
        let res = invoke_make_time_with_args(
            vec![
                ColumnarValue::Array(hours),
                ColumnarValue::Array(minutes),
                ColumnarValue::Array(seconds),
            ],
            batch_len,
        )
        .unwrap();

        if let ColumnarValue::Array(array) = res {
            assert_eq!(array.len(), 4);

            let mut builder = Time32SecondArray::builder(4);
            builder.append_value(14_471);
            builder.append_value(18_132);
            builder.append_value(21_793);
            builder.append_value(25_454);
            assert_eq!(&builder.finish() as &dyn Array, array.as_ref());
        } else {
            panic!("Expected a columnar array")
        }
    }
}
