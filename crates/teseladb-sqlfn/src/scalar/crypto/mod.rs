// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use std::rc::Rc;
use teseladb_sqlplan::expr::ScalarUDF;

/// The functions and helpers of `basic`.
pub mod basic;
/// The BLAKE2 and BLAKE3 digests.
pub mod blake;
/// The functions and helpers of `digest`.
pub mod digest;
/// The functions and helpers of `md5`.
pub mod md5;
/// The functions and helpers of `sha`.
pub mod sha;
make_udf_function!(digest::DigestFunc, digest);
make_udf_function!(md5::Md5Func, md5);
make_udf_function!(sha::SHAFunc, sha224, sha::SHAFunc::sha224);
make_udf_function!(sha::SHAFunc, sha256, sha::SHAFunc::sha256);
make_udf_function!(sha::SHAFunc, sha384, sha::SHAFunc::sha384);
make_udf_function!(sha::SHAFunc, sha512, sha::SHAFunc::sha512);

/// The functions and helpers of `expr_fn`.
pub mod expr_fn {
    export_functions!((
        digest,
        "Computes the binary hash of an expression using the specified algorithm.",
        input_arg1 input_arg2
    ),(
        md5,
        "Computes an MD5 128-bit checksum for a string expression.",
        input_arg
    ),(
        sha224,
        "Computes the SHA-224 hash of a binary string.",
        input_arg1
    ),(
        sha256,
        "Computes the SHA-256 hash of a binary string.",
        input_arg1
    ),(
        sha384,
        "Computes the SHA-384 hash of a binary string.",
        input_arg1
    ),(
        sha512,
        "Computes the SHA-512 hash of a binary string.",
        input_arg1
    ));
}

/// Functions.
pub fn functions() -> Vec<Rc<ScalarUDF>> {
    vec![digest(), md5(), sha224(), sha256(), sha384(), sha512()]
}
