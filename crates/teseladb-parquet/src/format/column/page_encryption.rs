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

// The modular encryption of the format is not used: an archived object is encrypted whole, by chunks
// (`crate::crypt`, FR-066). The methods below keep the signatures the writer calls, so that it needs no
// branch of its own; no value of the type can be made.
#![expect(clippy::needless_pass_by_ref_mut, reason = "mirrors the signatures the writer calls")]

use crate::format::column::page::CompressedPage;
use crate::format::errors::Result;
use crate::format::file::metadata::thrift::PageHeader;
use std::io::Write;

/// A page encryptor that can never be made: the writer holds it as `None`.
#[derive(Debug)]
pub(crate) struct PageEncryptor {
    _empty: (),
}

impl PageEncryptor {
    pub fn increment_page(&mut self) {}

    pub fn encrypt_compressed_page(&mut self, _page: CompressedPage) -> Result<CompressedPage> {
        unreachable!("no page encryptor is ever made")
    }

    pub fn encrypt_page_header<W: Write>(
        &mut self,
        _page_header: &PageHeader,
        _sink: &mut W,
    ) -> Result<()> {
        unreachable!("no page encryptor is ever made")
    }
}
