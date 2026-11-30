// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

// Support optional features for encryption in Parquet files.
//! This module provides types and functions related to encryption in Parquet files.

/// The properties a file is decrypted with. Empty: the node reads no encrypted file of another format.
#[derive(Default, Clone, Debug)]
pub struct FileDecryptionProperties;
/// The properties a file is encrypted with. Empty: the node writes no file of another format.
#[derive(Default, Clone, Debug)]
pub struct FileEncryptionProperties;

pub use crate::common::config::{ConfigFileDecryptionProperties, ConfigFileEncryptionProperties};
