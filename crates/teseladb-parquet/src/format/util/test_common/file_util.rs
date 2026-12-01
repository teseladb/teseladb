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
#[cfg_attr(coverage, coverage(off))]
mod files {
    use std::cell::Cell;
    use std::{fs, path::PathBuf};

    /// The variable that names the folder `data` of the format's shared test files.
    pub const TEST_DATA_VARIABLE: &str = "PARQUET_TEST_DATA";

    /// Why a test that reads the format's shared test files did not find them.
    pub const NEEDS_TEST_FILES: &str = "reads the format's shared test files: set PARQUET_TEST_DATA to the folder `data` of their checkout";

    /// The folder of the format's shared test files, from `PARQUET_TEST_DATA`. The repository does not hold
    /// them; a test that needs them fails, naming the variable, when it is unset or names no folder.
    pub fn parquet_test_data() -> String {
        let folder = match std::env::var(TEST_DATA_VARIABLE) {
            Ok(folder) => folder,
            _ => {
                panic!("{TEST_DATA_VARIABLE} is not set: this test {NEEDS_TEST_FILES}");
            }
        };
        if !PathBuf::from(&folder).is_dir() {
            panic!("{TEST_DATA_VARIABLE}={folder} is not a folder: this test {NEEDS_TEST_FILES}");
        }
        folder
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
        let path = scratch_path(number);
        let file = fs::OpenOptions::new().read(true).write(true).create_new(true).open(&path)?;
        fs::remove_file(&path)?;
        Ok(file)
    }

    /// A name in the temp folder no other scratch file or folder of the tests has.
    fn scratch_path(number: u64) -> PathBuf {
        let thread = format!("{:?}", std::thread::current().id());
        let thread: String = thread.chars().filter(char::is_ascii_digit).collect();
        std::env::temp_dir()
            .join(format!("teseladb-parquet-test-{}-{thread}-{number}", std::process::id()))
    }

    /// Writes `bytes` as the whole file at `path`.
    pub fn write(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
        fs::write(path, bytes)
    }

    /// A new, empty folder in the temp folder, deleted with what it holds when this goes.
    #[derive(Debug)]
    pub struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        /// Creates the folder.
        pub fn new() -> std::io::Result<TempDir> {
            let number = NEXT_SCRATCH.with(|next| {
                let number = next.get();
                next.set(number + 1);
                number
            });
            let path = scratch_path(number);
            fs::create_dir(&path)?;
            Ok(TempDir { path })
        }

        /// Where the folder is.
        pub fn path(&self) -> &std::path::Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            // A folder that cannot be deleted stays in the temp folder; the test's result does not depend on it.
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}
