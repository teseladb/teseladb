// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use teseladb_columns::array::{Array, ArrayRef, AsArray, BinaryArray, BinaryArrayType};
use teseladb_columns::datatypes::DataType;

use std::fmt;
use std::rc::Rc;
use std::str::FromStr;
use teseladb_columns::compute::StringArrayType;
use teseladb_sqlplan::common::{Result, ScalarValue, SqlError};
use teseladb_sqlplan::expr::ColumnarValue;
use teseladb_sqlplan::{exec_err, plan_err};

use crate::scalar::crypto::blake::{blake2b512, blake2s256, blake3};

#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub(crate) enum DigestAlgorithm {
    Md5,
    Sha224,
    Sha256,
    Sha384,
    Sha512,
    Blake2s,
    Blake2b,
    Blake3,
}

impl FromStr for DigestAlgorithm {
    type Err = SqlError;
    fn from_str(name: &str) -> Result<DigestAlgorithm> {
        Ok(match name {
            "md5" => Self::Md5,
            "sha224" => Self::Sha224,
            "sha256" => Self::Sha256,
            "sha384" => Self::Sha384,
            "sha512" => Self::Sha512,
            "blake2b" => Self::Blake2b,
            "blake2s" => Self::Blake2s,
            "blake3" => Self::Blake3,
            _ => {
                let options = [
                    Self::Md5,
                    Self::Sha224,
                    Self::Sha256,
                    Self::Sha384,
                    Self::Sha512,
                    Self::Blake2s,
                    Self::Blake2b,
                    Self::Blake3,
                ]
                .iter()
                .map(|i| i.to_string())
                .collect::<Vec<_>>()
                .join(", ");
                return plan_err!(
                    "There is no built-in digest algorithm named '{name}', currently supported algorithms are: {options}"
                );
            }
        })
    }
}

impl fmt::Display for DigestAlgorithm {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}", format!("{self:?}").to_lowercase())
    }
}

impl DigestAlgorithm {
    /// The digest of `bytes`.
    fn digest(self, bytes: &[u8]) -> Vec<u8> {
        match self {
            Self::Md5 => teseladb_hash::md5(bytes).to_vec(),
            Self::Sha224 => teseladb_crypto::sha224::sha224(bytes).to_vec(),
            Self::Sha256 => teseladb_hash::sha256(bytes).to_vec(),
            Self::Sha384 => teseladb_crypto::sha512::sha384(bytes).to_vec(),
            Self::Sha512 => teseladb_crypto::sha512::sha512(bytes).to_vec(),
            Self::Blake2b => blake2b512(bytes).to_vec(),
            Self::Blake2s => blake2s256(bytes).to_vec(),
            Self::Blake3 => blake3(bytes).to_vec(),
        }
    }

    /// digest an optional string to its hash value, null values are returned as is
    fn digest_scalar(self, value: Option<&[u8]>) -> ColumnarValue {
        ColumnarValue::Scalar(ScalarValue::Binary(value.map(|v| self.digest(v))))
    }

    fn digest_utf8_array_impl<'a, StringArrType>(self, input_value: &StringArrType) -> ArrayRef
    where
        StringArrType: StringArrayType<'a>,
    {
        let binary_array: BinaryArray =
            input_value.iter().map(|x| x.map(|x| self.digest(x.as_bytes()))).collect();
        Rc::new(binary_array)
    }

    fn digest_binary_array_impl<'a, BinaryArrType>(self, input_value: &BinaryArrType) -> ArrayRef
    where
        BinaryArrType: BinaryArrayType<'a>,
    {
        let binary_array: BinaryArray =
            input_value.iter().map(|x| x.map(|x| self.digest(x))).collect();
        Rc::new(binary_array)
    }
}

pub(crate) fn digest_process(
    value: &ColumnarValue,
    digest_algorithm: DigestAlgorithm,
) -> Result<ColumnarValue> {
    match value {
        ColumnarValue::Array(a) => {
            let output = match a.data_type() {
                DataType::Utf8View => digest_algorithm.digest_utf8_array_impl(&a.as_string_view()),
                DataType::Utf8 => digest_algorithm.digest_utf8_array_impl(&a.as_string::<i32>()),
                DataType::LargeUtf8 => {
                    digest_algorithm.digest_utf8_array_impl(&a.as_string::<i64>())
                }
                DataType::Binary => {
                    digest_algorithm.digest_binary_array_impl(&a.as_binary::<i32>())
                }
                DataType::LargeBinary => {
                    digest_algorithm.digest_binary_array_impl(&a.as_binary::<i64>())
                }
                DataType::BinaryView => {
                    digest_algorithm.digest_binary_array_impl(&a.as_binary_view())
                }
                other => {
                    return exec_err!(
                        "Unsupported data type {other:?} for function {digest_algorithm}"
                    );
                }
            };
            Ok(ColumnarValue::Array(output))
        }
        ColumnarValue::Scalar(scalar) => match scalar {
            ScalarValue::Utf8View(a) | ScalarValue::Utf8(a) | ScalarValue::LargeUtf8(a) => {
                Ok(digest_algorithm.digest_scalar(a.as_ref().map(|s: &String| s.as_bytes())))
            }
            ScalarValue::Binary(a) | ScalarValue::LargeBinary(a) | ScalarValue::BinaryView(a) => {
                Ok(digest_algorithm.digest_scalar(a.as_ref().map(|v: &Vec<u8>| v.as_slice())))
            }
            other => exec_err!("Unsupported data type {other:?} for function {digest_algorithm}"),
        },
    }
}
