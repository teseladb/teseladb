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

//! The files of the tests: the format's shared test files and scratch files. Only the tests do I/O.

#[cfg(test)]
pub use files::*;

#[cfg(test)]
mod files {
    use std::cell::Cell;
    use std::{fs, path::PathBuf};

    /// Why a test that reads the format's shared test files may not run: the files are not in the repository.
    pub const NEEDS_TEST_FILES: &str = "reads the format's shared test files, which are not in the repository (tests/parquet-testing/data)";

    /// The folder of the format's shared test files: `TESELADB_PARQUET_TESTING` or the crate's
    /// `tests/parquet-testing/data`.
    pub fn parquet_test_data() -> String {
        std::env::var("TESELADB_PARQUET_TESTING").unwrap_or_else(|_| {
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/parquet-testing/data").to_string()
        })
    }

    /// Returns path to the test parquet file in 'data' directory
    pub fn get_test_path(file_name: &str) -> PathBuf {
        PathBuf::from(parquet_test_data()).join(file_name)
    }

    /// Returns file handle for a test parquet file from 'data' directory
    pub fn get_test_file(file_name: &str) -> fs::File {
        let path = get_test_path(file_name);
        fs::File::open(path.as_path()).unwrap_or_else(|err| {
            panic!("Test file {} could not be opened ({NEEDS_TEST_FILES}): {}", path.display(), err)
        })
    }

    thread_local! {
        /// The number of the next scratch file of this thread.
        static NEXT_SCRATCH: Cell<u64> = const { Cell::new(0) };
    }

    /// A new, empty file opened to read and write, whose name is already gone: it is deleted when it is
    /// closed.
    pub fn tempfile() -> std::io::Result<fs::File> {
        let number = NEXT_SCRATCH.with(|next| {
            let number = next.get();
            next.set(number + 1);
            number
        });
        let thread = format!("{:?}", std::thread::current().id());
        let thread: String = thread.chars().filter(char::is_ascii_digit).collect();
        let path = std::env::temp_dir()
            .join(format!("teseladb-parquet-test-{}-{thread}-{number}", std::process::id()));
        let file = fs::OpenOptions::new().read(true).write(true).create_new(true).open(&path)?;
        fs::remove_file(&path)?;
        Ok(file)
    }
}
