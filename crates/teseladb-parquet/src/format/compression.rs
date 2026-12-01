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

//! The codecs of the pages (025 FR-062): zstd and snappy of `teseladb-compress`, gzip of `teseladb-deflate`
//! and lz4 (the framed one of Hadoop and the raw one) of `teseladb-lz4`. Brotli and LZO are refused with an
//! error that names the codec: the node reads the files it writes, which use zstd.

use crate::format::basic::Compression as CodecType;
use crate::format::errors::{ParquetError, Result};

/// The most bytes a page decompresses to when its header does not say: the bound of a page
/// ([`MAX_PAGE_BYTES`](crate::format::file::MAX_PAGE_BYTES)) that the reader also checks before it reserves
/// memory.
pub(crate) const MAX_DECOMPRESSED_LEN: usize = crate::format::file::MAX_PAGE_BYTES;

/// Parquet compression codec interface.
pub trait Codec {
    /// Compresses data stored in slice `input_buf` and appends the compressed result
    /// to `output_buf`.
    ///
    /// Note that you'll need to call `clear()` before reusing the same `output_buf`
    /// across different `compress` calls.
    fn compress(&mut self, input_buf: &[u8], output_buf: &mut Vec<u8>) -> Result<()>;

    /// Decompresses data stored in slice `input_buf` and appends output to `output_buf`.
    ///
    /// If the uncompress_size is provided the output must be exactly that long; otherwise it may be at most
    /// [`MAX_DECOMPRESSED_LEN`] bytes long.
    ///
    /// Returns the total number of bytes written.
    fn decompress(
        &mut self,
        input_buf: &[u8],
        output_buf: &mut Vec<u8>,
        uncompress_size: Option<usize>,
    ) -> Result<usize>;
}

/// Struct to hold `Codec` creation options.
#[derive(Debug, PartialEq, Eq)]
pub struct CodecOptions {
    /// Whether or not to fallback to the raw LZ4 on error in LZ4_HADOOP.
    backward_compatible_lz4: bool,
}

impl Default for CodecOptions {
    fn default() -> Self {
        CodecOptionsBuilder::default().build()
    }
}

/// Builds [`CodecOptions`].
pub struct CodecOptionsBuilder {
    /// Whether or not to fallback to the raw LZ4 on error in LZ4_HADOOP.
    backward_compatible_lz4: bool,
}

impl Default for CodecOptionsBuilder {
    fn default() -> Self {
        Self { backward_compatible_lz4: true }
    }
}

impl CodecOptionsBuilder {
    /// Enable/disable backward compatible LZ4.
    ///
    /// If backward compatible LZ4 is enabled, on LZ4_HADOOP error it falls back to the raw LZ4 blocks that
    /// older writers put under the same codec. The LZ4 frame format of even older writers is not read.
    ///
    /// If backward compatible LZ4 is disabled, on LZ4_HADOOP error it will return the error.
    pub fn set_backward_compatible_lz4(mut self, value: bool) -> CodecOptionsBuilder {
        self.backward_compatible_lz4 = value;
        self
    }

    /// The options.
    pub fn build(self) -> CodecOptions {
        CodecOptions { backward_compatible_lz4: self.backward_compatible_lz4 }
    }
}

/// Defines valid compression levels.
pub(crate) trait CompressionLevel<T: std::fmt::Display + std::cmp::PartialOrd> {
    const MINIMUM_LEVEL: T;
    const MAXIMUM_LEVEL: T;

    /// Tests if the provided compression level is valid.
    fn is_valid_level(level: T) -> Result<()> {
        let compression_range = Self::MINIMUM_LEVEL..=Self::MAXIMUM_LEVEL;
        if compression_range.contains(&level) {
            Ok(())
        } else {
            Err(ParquetError::General(format!(
                "valid compression range {}..={} exceeded.",
                compression_range.start(),
                compression_range.end()
            )))
        }
    }
}

/// Given the compression type `codec`, returns a codec used to compress and decompress
/// bytes for the compression type.
/// This returns `None` if the codec type is `UNCOMPRESSED`.
pub fn create_codec(codec: CodecType, options: &CodecOptions) -> Result<Option<Box<dyn Codec>>> {
    match codec {
        CodecType::GZIP(level) => Ok(Some(Box::new(GZipCodec::new(level)))),
        CodecType::SNAPPY => Ok(Some(Box::new(SnappyCodec::new()))),
        CodecType::LZ4 => Ok(Some(Box::new(LZ4HadoopCodec::new(options.backward_compatible_lz4)))),
        CodecType::ZSTD(level) => Ok(Some(Box::new(ZSTDCodec::new(level)))),
        CodecType::LZ4_RAW => Ok(Some(Box::new(LZ4RawCodec::new()))),
        CodecType::UNCOMPRESSED => Ok(None),
        CodecType::BROTLI(_) | CodecType::LZO => Err(nyi_err!(
            "the codec {} is not supported: the node reads zstd, snappy, gzip, lz4 and uncompressed pages",
            codec
        )),
    }
}

/// The length a decompression may produce: exactly the header's, or the bound of a page.
fn decompress_limit(uncompress_size: Option<usize>) -> usize {
    uncompress_size.unwrap_or(MAX_DECOMPRESSED_LEN)
}

/// Checks the length a codec produced against the one the page header gave.
fn check_len(codec: &str, produced: usize, uncompress_size: Option<usize>) -> Result<usize> {
    match uncompress_size {
        Some(expected) if expected != produced => Err(ParquetError::General(format!(
            "{codec}: the page decompressed to {produced} bytes, its header says {expected}"
        ))),
        _ => Ok(produced),
    }
}

/// Codec for Snappy compression format.
pub struct SnappyCodec {}

impl SnappyCodec {
    /// Creates new Snappy compression codec.
    pub(crate) fn new() -> Self {
        Self {}
    }
}

impl Codec for SnappyCodec {
    fn decompress(
        &mut self,
        input_buf: &[u8],
        output_buf: &mut Vec<u8>,
        uncompress_size: Option<usize>,
    ) -> Result<usize> {
        let out =
            teseladb_compress::snappy::decompress(input_buf, decompress_limit(uncompress_size))
                .map_err(|e| general_err!("snappy: {}", e))?;
        output_buf.extend_from_slice(&out);
        check_len("snappy", out.len(), uncompress_size)
    }

    fn compress(&mut self, input_buf: &[u8], output_buf: &mut Vec<u8>) -> Result<()> {
        let out = teseladb_compress::snappy::compress(input_buf)
            .map_err(|e| general_err!("snappy: {}", e))?;
        output_buf.extend_from_slice(&out);
        Ok(())
    }
}

/// Codec for GZIP compression algorithm.
pub struct GZipCodec {
    level: GzipLevel,
}

impl GZipCodec {
    /// Creates new GZIP compression codec.
    pub(crate) fn new(level: GzipLevel) -> Self {
        Self { level }
    }
}

impl Codec for GZipCodec {
    fn decompress(
        &mut self,
        input_buf: &[u8],
        output_buf: &mut Vec<u8>,
        uncompress_size: Option<usize>,
    ) -> Result<usize> {
        let offset = output_buf.len();
        let limit = decompress_limit(uncompress_size) as u64;
        let mut decoder = teseladb_deflate::gzip::GzipDecoder::with_limit(limit);
        let fed = decoder.feed(input_buf, output_buf);
        if let Err(e) = fed {
            output_buf.truncate(offset);
            return Err(general_err!("gzip: {}", e));
        }
        if !decoder.at_member_boundary() {
            output_buf.truncate(offset);
            return Err(general_err!("gzip: the data ends inside a member"));
        }
        check_len("gzip", output_buf.len() - offset, uncompress_size)
    }

    fn compress(&mut self, input_buf: &[u8], output_buf: &mut Vec<u8>) -> Result<()> {
        // The level is at most 9 (`GzipLevel::MAXIMUM_LEVEL`), so it fits in a byte.
        let level = u8::try_from(self.level.0).unwrap_or(9);
        output_buf.extend_from_slice(&teseladb_deflate::gzip::compress(input_buf, level));
        Ok(())
    }
}

/// Represents a valid gzip compression level.
///
/// Defaults to 6.
///
/// * 0: least compression
/// * 9: most compression
#[derive(Debug, Eq, PartialEq, Hash, Clone, Copy)]
pub struct GzipLevel(u32);

impl Default for GzipLevel {
    fn default() -> Self {
        Self(6)
    }
}

impl CompressionLevel<u32> for GzipLevel {
    const MINIMUM_LEVEL: u32 = 0;
    const MAXIMUM_LEVEL: u32 = 9;
}

impl GzipLevel {
    /// Attempts to create a gzip compression level.
    pub fn try_new(level: u32) -> Result<Self> {
        Self::is_valid_level(level).map(|()| Self(level))
    }

    /// Returns the compression level.
    pub fn compression_level(&self) -> u32 {
        self.0
    }
}

/// Represents a valid brotli compression level: the codec is named in the metadata of a file, which the
/// node refuses to read.
#[derive(Debug, Eq, PartialEq, Hash, Clone, Copy)]
pub struct BrotliLevel(u32);

impl Default for BrotliLevel {
    fn default() -> Self {
        Self(1)
    }
}

impl CompressionLevel<u32> for BrotliLevel {
    const MINIMUM_LEVEL: u32 = 0;
    const MAXIMUM_LEVEL: u32 = 11;
}

impl BrotliLevel {
    /// Attempts to create a brotli compression level.
    ///
    /// Compression levels must be valid.
    pub fn try_new(level: u32) -> Result<Self> {
        Self::is_valid_level(level).map(|()| Self(level))
    }

    /// Returns the compression level.
    pub fn compression_level(&self) -> u32 {
        self.0
    }
}

/// Codec for Zstandard compression algorithm.
///
/// The encoder of the node has one level: the level of the file is recorded and does not change the bytes.
pub struct ZSTDCodec {}

impl ZSTDCodec {
    /// Creates new Zstandard compression codec.
    pub(crate) fn new(_level: ZstdLevel) -> Self {
        Self {}
    }
}

impl Codec for ZSTDCodec {
    fn decompress(
        &mut self,
        input_buf: &[u8],
        output_buf: &mut Vec<u8>,
        uncompress_size: Option<usize>,
    ) -> Result<usize> {
        let out = teseladb_compress::zstd::decompress(input_buf, decompress_limit(uncompress_size))
            .map_err(|e| general_err!("zstd: {}", e))?;
        output_buf.extend_from_slice(&out);
        check_len("zstd", out.len(), uncompress_size)
    }

    fn compress(&mut self, input_buf: &[u8], output_buf: &mut Vec<u8>) -> Result<()> {
        output_buf.extend_from_slice(&teseladb_compress::zstd::compress(input_buf));
        Ok(())
    }
}

/// Represents a valid zstd compression level.
#[derive(Debug, Eq, PartialEq, Hash, Clone, Copy)]
pub struct ZstdLevel(i32);

impl CompressionLevel<i32> for ZstdLevel {
    const MINIMUM_LEVEL: i32 = -131072;
    const MAXIMUM_LEVEL: i32 = 22;
}

impl ZstdLevel {
    /// Attempts to create a zstd compression level from a given compression level.
    pub fn try_new(level: i32) -> Result<Self> {
        Self::is_valid_level(level).map(|()| Self(level))
    }

    /// Returns the compression level.
    pub fn compression_level(&self) -> i32 {
        self.0
    }
}

impl Default for ZstdLevel {
    fn default() -> Self {
        Self(1)
    }
}

/// Codec for LZ4 Raw compression algorithm.
pub struct LZ4RawCodec {}

impl LZ4RawCodec {
    /// Creates new LZ4 Raw compression codec.
    pub(crate) fn new() -> Self {
        Self {}
    }
}

impl Codec for LZ4RawCodec {
    fn decompress(
        &mut self,
        input_buf: &[u8],
        output_buf: &mut Vec<u8>,
        uncompress_size: Option<usize>,
    ) -> Result<usize> {
        let Some(required_len) = uncompress_size else {
            return Err(ParquetError::General(
                "LZ4RawCodec unsupported without uncompress_size".into(),
            ));
        };
        teseladb_lz4::decompress_block_into(input_buf, required_len, output_buf).map_err(|_| {
            ParquetError::General(format!(
                "lz4: the block does not decompress to the {required_len} bytes its page header says"
            ))
        })?;
        Ok(required_len)
    }

    fn compress(&mut self, input_buf: &[u8], output_buf: &mut Vec<u8>) -> Result<()> {
        teseladb_lz4::compress_block_into(input_buf, output_buf);
        Ok(())
    }
}

/// Size of u32 type.
const SIZE_U32: usize = std::mem::size_of::<u32>();

/// Length of the LZ4_HADOOP prefix.
const PREFIX_LEN: usize = SIZE_U32 * 2;

/// Codec for LZ4 Hadoop compression algorithm.
pub struct LZ4HadoopCodec {
    /// Whether or not to fallback to the raw LZ4 on error.
    backward_compatible_lz4: bool,
}

impl LZ4HadoopCodec {
    /// Creates new LZ4 Hadoop compression codec.
    pub(crate) fn new(backward_compatible_lz4: bool) -> Self {
        Self { backward_compatible_lz4 }
    }
}

/// Decompresses the buffer as if it was compressed with the Hadoop LZ4 codec: frames of a big-endian
/// decompressed size, a big-endian compressed size and a raw LZ4 block. Appends to `output_buf` and returns
/// the bytes appended; on an error `output_buf` may hold part of the output.
fn try_decompress_hadoop(input_buf: &[u8], output_buf: &mut Vec<u8>, max: usize) -> Result<usize> {
    let mut input = input_buf;
    let mut read_bytes = 0usize;
    while input.len() >= PREFIX_LEN {
        let expected_decompressed_size =
            u32::from_be_bytes([input[0], input[1], input[2], input[3]]) as usize;
        let expected_compressed_size =
            u32::from_be_bytes([input[4], input[5], input[6], input[7]]) as usize;
        input = &input[PREFIX_LEN..];
        if input.len() < expected_compressed_size {
            return Err(general_err!("Not enough bytes for Hadoop frame"));
        }
        if max - read_bytes < expected_decompressed_size {
            return Err(general_err!("Not enough bytes to hold advertised output"));
        }
        teseladb_lz4::decompress_block_into(
            &input[..expected_compressed_size],
            expected_decompressed_size,
            output_buf,
        )
        .map_err(|_| general_err!("Unexpected decompressed size"))?;
        read_bytes += expected_decompressed_size;
        input = &input[expected_compressed_size..];
    }
    if input.is_empty() { Ok(read_bytes) } else { Err(general_err!("Not all input are consumed")) }
}

impl Codec for LZ4HadoopCodec {
    fn decompress(
        &mut self,
        input_buf: &[u8],
        output_buf: &mut Vec<u8>,
        uncompress_size: Option<usize>,
    ) -> Result<usize> {
        let output_len = output_buf.len();
        let Some(required_len) = uncompress_size else {
            return Err(ParquetError::General(
                "LZ4HadoopCodec unsupported without uncompress_size".into(),
            ));
        };
        match try_decompress_hadoop(input_buf, output_buf, required_len) {
            Ok(n) if n == required_len => Ok(n),
            Ok(_) => Err(ParquetError::General(
                "LZ4HadoopCodec uncompress_size is not the expected one".into(),
            )),
            Err(e) if !self.backward_compatible_lz4 => {
                output_buf.truncate(output_len);
                Err(e)
            }
            Err(_) => {
                output_buf.truncate(output_len);
                LZ4RawCodec::new().decompress(input_buf, output_buf, uncompress_size)
            }
        }
    }

    fn compress(&mut self, input_buf: &[u8], output_buf: &mut Vec<u8>) -> Result<()> {
        let offset = output_buf.len();
        output_buf.resize(offset + PREFIX_LEN, 0);

        LZ4RawCodec::new().compress(input_buf, output_buf)?;

        let output_buf = &mut output_buf[offset..];
        let compressed_size = u32::try_from(output_buf.len() - PREFIX_LEN)
            .map_err(|_| general_err!("lz4: a page of more than 4 GiB"))?;
        let uncompressed_size = u32::try_from(input_buf.len())
            .map_err(|_| general_err!("lz4: a page of more than 4 GiB"))?;
        output_buf[..SIZE_U32].copy_from_slice(&uncompressed_size.to_be_bytes());
        output_buf[SIZE_U32..PREFIX_LEN].copy_from_slice(&compressed_size.to_be_bytes());

        Ok(())
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    use crate::format::util::test_common::rand_gen::random_bytes;

    #[test]
    fn a_level_out_of_its_codecs_range_is_refused_and_a_valid_one_kept() {
        assert_eq!(GzipLevel::try_new(9).unwrap().compression_level(), 9);
        assert_eq!(BrotliLevel::try_new(11).unwrap().compression_level(), 11);
        assert_eq!(ZstdLevel::try_new(-5).unwrap().compression_level(), -5);
        let err = GzipLevel::try_new(10).unwrap_err().to_string();
        assert!(err.contains("valid compression range 0..=9 exceeded"), "{err}");
        assert!(BrotliLevel::try_new(12).is_err());
        assert!(ZstdLevel::try_new(23).is_err());
    }

    /// A gzip page whose bytes are damaged, or that ends inside its member, is an error and leaves the output as
    /// it was.
    #[test]
    fn a_damaged_or_cut_gzip_page_is_refused_without_output() {
        let mut codec = GZipCodec::new(GzipLevel::default());
        let data = b"the same words, the same words, the same words".to_vec();
        let mut compressed = Vec::new();
        codec.compress(&data, &mut compressed).unwrap();
        let mut out = b"kept".to_vec();
        let cut = &compressed[..compressed.len() - 4];
        assert!(codec.decompress(cut, &mut out, Some(data.len())).is_err());
        assert_eq!(out, b"kept");
        let mut damaged = compressed.clone();
        damaged[0] ^= 0xff;
        assert!(codec.decompress(&damaged, &mut out, Some(data.len())).is_err());
        assert_eq!(out, b"kept");
    }

    /// LZ4 pages are read only with the length their header gives; a Hadoop frame that names more bytes than it
    /// has, more output than the page holds, or leaves bytes after it is refused, falling back to a raw block
    /// only when the options ask for it.
    #[test]
    fn lz4_pages_need_their_length_and_whole_hadoop_frames() {
        let data = b"abcabcabcabcabcabcabcabc".to_vec();
        let mut raw = LZ4RawCodec::new();
        assert!(raw.decompress(&[0], &mut Vec::new(), None).is_err());
        let mut hadoop = LZ4HadoopCodec::new(false);
        assert!(hadoop.decompress(&[0], &mut Vec::new(), None).is_err());

        let mut framed = Vec::new();
        hadoop.compress(&data, &mut framed).unwrap();
        let mut out = Vec::new();
        assert_eq!(hadoop.decompress(&framed, &mut out, Some(data.len())).unwrap(), data.len());
        assert_eq!(out, data);

        let short = &framed[..framed.len() - 1];
        assert!(hadoop.decompress(short, &mut Vec::new(), Some(data.len())).is_err());
        let mut more = Vec::new();
        assert!(hadoop.decompress(&framed, &mut more, Some(data.len() - 1)).is_err());
        assert!(more.is_empty(), "nothing is kept of a refused page");
        let mut trailing = framed.clone();
        trailing.extend_from_slice(&[1, 2, 3]);
        assert!(hadoop.decompress(&trailing, &mut Vec::new(), Some(data.len())).is_err());
        let err = hadoop.decompress(&framed, &mut Vec::new(), Some(data.len() + 5)).unwrap_err();
        assert!(err.to_string().contains("not the expected one"), "{err}");

        // A raw block read by the Hadoop codec: refused, or read as raw when backward compatible.
        let mut block = Vec::new();
        raw.compress(&data, &mut block).unwrap();
        assert!(hadoop.decompress(&block, &mut Vec::new(), Some(data.len())).is_err());
        let mut compatible = LZ4HadoopCodec::new(true);
        let mut out = Vec::new();
        assert_eq!(compatible.decompress(&block, &mut out, Some(data.len())).unwrap(), data.len());
        assert_eq!(out, data);
    }

    fn test_roundtrip(c: CodecType, data: &[u8], uncompress_size: Option<usize>) {
        let codec_options =
            CodecOptionsBuilder::default().set_backward_compatible_lz4(false).build();
        let mut c1 = create_codec(c, &codec_options).unwrap().unwrap();
        let mut c2 = create_codec(c, &codec_options).unwrap().unwrap();

        let mut compressed = Vec::new();
        let mut decompressed = Vec::new();
        c1.compress(data, &mut compressed).expect("Error when compressing");

        let decompressed_size = c2
            .decompress(compressed.as_slice(), &mut decompressed, uncompress_size)
            .expect("Error when decompressing");
        assert_eq!(data.len(), decompressed_size);
        assert_eq!(data, decompressed.as_slice());

        decompressed.clear();
        compressed.clear();

        c2.compress(data, &mut compressed).expect("Error when compressing");

        let decompressed_size = c1
            .decompress(compressed.as_slice(), &mut decompressed, uncompress_size)
            .expect("Error when decompressing");
        assert_eq!(data.len(), decompressed_size);
        assert_eq!(data, decompressed.as_slice());

        decompressed.clear();
        compressed.clear();

        let prefix = &[0xDE, 0xAD, 0xBE, 0xEF];
        decompressed.extend_from_slice(prefix);
        compressed.extend_from_slice(prefix);

        c2.compress(data, &mut compressed).expect("Error when compressing");

        assert_eq!(&compressed[..4], prefix);

        let decompressed_size = c2
            .decompress(&compressed[4..], &mut decompressed, uncompress_size)
            .expect("Error when decompressing");

        assert_eq!(data.len(), decompressed_size);
        assert_eq!(data, &decompressed[4..]);
        assert_eq!(&decompressed[..4], prefix);
    }

    fn test_codec_with_size(c: CodecType) {
        let sizes = vec![100, 10000, 100000];
        for size in sizes {
            let data = random_bytes(size);
            test_roundtrip(c, &data, Some(data.len()));
        }
    }

    fn test_codec_without_size(c: CodecType) {
        let sizes = vec![100, 10000, 100000];
        for size in sizes {
            let data = random_bytes(size);
            test_roundtrip(c, &data, None);
        }
    }

    #[test]
    fn test_codec_snappy() {
        test_codec_with_size(CodecType::SNAPPY);
        test_codec_without_size(CodecType::SNAPPY);
    }

    #[test]
    fn test_codec_gzip() {
        for level in GzipLevel::MINIMUM_LEVEL..=GzipLevel::MAXIMUM_LEVEL {
            let level = GzipLevel::try_new(level).unwrap();
            test_codec_with_size(CodecType::GZIP(level));
            test_codec_without_size(CodecType::GZIP(level));
        }
    }

    #[test]
    fn brotli_and_lzo_are_refused_naming_the_codec() {
        let options = CodecOptions::default();
        for codec in [CodecType::BROTLI(BrotliLevel::default()), CodecType::LZO] {
            let err = create_codec(codec, &options).err().unwrap().to_string();
            assert!(err.contains(&codec.to_string()), "{err}");
        }
    }

    #[test]
    fn test_codec_lz4() {
        test_codec_with_size(CodecType::LZ4);
    }

    #[test]
    fn test_codec_zstd() {
        for level in
            std::iter::once(ZstdLevel::MINIMUM_LEVEL).chain(-100..=ZstdLevel::MAXIMUM_LEVEL)
        {
            let level = ZstdLevel::try_new(level).unwrap();
            test_codec_with_size(CodecType::ZSTD(level));
            test_codec_without_size(CodecType::ZSTD(level));
        }
    }

    #[test]
    fn test_codec_lz4_raw() {
        test_codec_with_size(CodecType::LZ4_RAW);
    }

    #[test]
    fn a_page_that_decompresses_past_its_header_is_refused() {
        let options = CodecOptions::default();
        let data = random_bytes(1000);
        for codec in [CodecType::SNAPPY, CodecType::ZSTD(ZstdLevel::default())] {
            let mut c = create_codec(codec, &options).unwrap().unwrap();
            let mut compressed = Vec::new();
            c.compress(&data, &mut compressed).unwrap();
            let mut out = Vec::new();
            assert!(c.decompress(&compressed, &mut out, Some(999)).is_err());
        }
    }
}
