// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

#![cfg_attr(test, allow(clippy::needless_pass_by_value))]
// Make sure fast / cheap clones on Rc are explicit:
#![cfg_attr(not(test), deny(clippy::clone_on_ref_ptr))]

//! Common user-defined window functionality
/// What a window function is told about the expressions of its arguments.
pub mod expr;
/// What a window function is told to say the field of its result.
pub mod field;
/// What a window function is told to make the evaluator of a partition.
pub mod partition;
