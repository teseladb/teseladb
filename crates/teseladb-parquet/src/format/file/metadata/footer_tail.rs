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

use crate::format::errors::{ParquetError, Result};
use crate::format::file::{FOOTER_SIZE, PARQUET_MAGIC};

/// Parsed Parquet footer tail (last 8 bytes of a Parquet file)
///
/// There are 8 bytes at the end of the Parquet footer with the following layout:
/// * 4 bytes for the metadata length
/// * 4 bytes for the magic bytes 'PAR1'
///
/// A footer of the format's modular encryption (`PARE`) is refused as any other magic: an archived object is
/// encrypted whole (`crate::crypt`), never by the format (025 FR-066, D-204).
///
/// ```text
/// +-----+--------+
/// | len | 'PAR1' |
/// +-----+--------+
/// ```
///
/// # Examples
/// ```
/// # use teseladb_parquet::format::file::metadata::FooterTail;
/// // a footer with 28 bytes of metadata
/// let last_8_bytes: [u8; 8] = [0x1C, 0x00, 0x00, 0x00, b'P', b'A', b'R', b'1'];
/// let footer_tail = FooterTail::try_from(last_8_bytes).unwrap();
/// assert_eq!(footer_tail.metadata_length(), 28);
/// let encrypted = [0x00, 0x02, 0x00, 0x00, b'P', b'A', b'R', b'E'];
/// assert!(FooterTail::try_from(&encrypted[..]).is_err());
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FooterTail {
    metadata_length: usize,
}

impl FooterTail {
    /// Try to decode the footer tail from the given 8 bytes
    pub fn try_new(slice: &[u8; FOOTER_SIZE]) -> Result<FooterTail> {
        if slice[4..] != PARQUET_MAGIC {
            return Err(general_err!("Invalid Parquet file. Corrupt footer"));
        }
        // get the metadata length from the footer
        let metadata_len = u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]);

        Ok(FooterTail {
            // u32 won't be larger than usize in most cases
            metadata_length: metadata_len.try_into()?,
        })
    }

    /// The length of the footer metadata in bytes
    pub fn metadata_length(&self) -> usize {
        self.metadata_length
    }
}

impl TryFrom<[u8; FOOTER_SIZE]> for FooterTail {
    type Error = ParquetError;

    fn try_from(value: [u8; FOOTER_SIZE]) -> Result<Self> {
        Self::try_new(&value)
    }
}

impl TryFrom<&[u8]> for FooterTail {
    type Error = ParquetError;

    fn try_from(value: &[u8]) -> Result<Self> {
        if value.len() != FOOTER_SIZE {
            return Err(general_err!(
                "Invalid footer length {}, expected {FOOTER_SIZE}",
                value.len()
            ));
        }
        let slice: &[u8; FOOTER_SIZE] = value.try_into().unwrap();
        Self::try_new(slice)
    }
}
