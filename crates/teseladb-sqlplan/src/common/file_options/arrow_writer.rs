// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! Options related to how Arrow files should be written

/// The options of a writer of the format of interchange of the columns. It has none yet.
#[derive(Clone, Debug)]
pub struct ArrowWriterOptions {}

impl ArrowWriterOptions {
    /// The options, which are none.
    pub fn new() -> Self {
        Self {}
    }
}

impl Default for ArrowWriterOptions {
    fn default() -> Self {
        Self::new()
    }
}
