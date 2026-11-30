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

use crate::format::data_type::AsBytes;
use teseladb_columns::hash_table::{Entry, HashTable, thread_keyed};
use teseladb_hash::Keyed;

/// Storage trait for [`Interner`]
pub trait Storage {
    type Key: Copy;

    type Value: AsBytes + ?Sized;

    /// Gets an element by its key
    fn get(&self, idx: Self::Key) -> &Self::Value;

    /// Adds a new element, returning the key
    fn push(&mut self, value: &Self::Value) -> Self::Key;

    /// Return an estimate of the memory used in this storage, in bytes
    fn estimated_memory_size(&self) -> usize;
}

/// A generic value interner supporting various different [`Storage`]
#[derive(Debug)]
pub struct Interner<S: Storage> {
    /// The keyed hash of this thread's tables (`teseladb_columns::hash_table::thread_keyed`).
    state: Keyed,

    /// Used to provide a lookup from value to unique value
    dedup: HashTable<S::Key>,

    storage: S,
}

impl<S: Storage + Default> Default for Interner<S> {
    fn default() -> Self {
        Self::new(S::default())
    }
}

impl<S: Storage> Interner<S> {
    /// Create a new `Interner` with the provided storage
    pub fn new(storage: S) -> Self {
        Self {
            state: thread_keyed(),
            // The table grows with the distinct values (moving its entries a few blocks at a
            // time), so a column with few of them holds a few blocks, not a table of 4,096
            // entries (16 bytes each: the node's table keeps every entry's hash).
            dedup: HashTable::new(),
            storage,
        }
    }

    /// Intern the value, returning the interned key, and if this was a new value
    pub fn intern(&mut self, value: &S::Value) -> S::Key {
        let hash = self.state.bytes(value.as_bytes());

        // Compare bytes rather than directly comparing values so NaNs can be interned
        match self
            .dedup
            .entry(hash, |index| value.as_bytes() == self.storage.get(*index).as_bytes())
        {
            Entry::Occupied(key) => *key,
            Entry::Vacant(place) => {
                let key = self.storage.push(value);
                *place.insert(key)
            }
        }
    }

    /// Return estimate of the memory used, in bytes
    pub fn estimated_memory_size(&self) -> usize {
        self.storage.estimated_memory_size() + self.dedup.allocated_bytes()
    }

    /// Returns the storage for this interner
    pub fn storage(&self) -> &S {
        &self.storage
    }

    /// Unwraps the inner storage
    pub fn into_inner(self) -> S {
        self.storage
    }
}
