// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! Options related to how json files should be written

use crate::common::{
    config::JsonOptions,
    error::{Result, SqlError},
    parsers::CompressionTypeVariant,
};

/// Options for writing JSON files
#[derive(Clone, Debug)]
pub struct JsonWriterOptions {
    /// How the file is compressed.
    pub compression: CompressionTypeVariant,
    /// The level of that compression, when the default is not wanted.
    pub compression_level: Option<u32>,
}

impl JsonWriterOptions {
    /// The options of a file compressed in one way, at the default level.
    pub fn new(compression: CompressionTypeVariant) -> Self {
        Self { compression, compression_level: None }
    }

    /// Create a new `JsonWriterOptions` with the specified compression and level.
    pub fn new_with_level(compression: CompressionTypeVariant, compression_level: u32) -> Self {
        Self { compression, compression_level: Some(compression_level) }
    }
}

impl TryFrom<&JsonOptions> for JsonWriterOptions {
    type Error = SqlError;

    fn try_from(value: &JsonOptions) -> Result<Self> {
        Ok(JsonWriterOptions {
            compression: value.compression,
            compression_level: value.compression_level,
        })
    }
}
