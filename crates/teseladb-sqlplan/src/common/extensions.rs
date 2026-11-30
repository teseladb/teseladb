// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! A type-keyed map of opaque, `Rc`'d objects.
//!
//! [`SessionConfig`], [`ExtendedStatistics`], [`PartitionedFile`]) so that independent components
//! can each attach their own data without conflict, each keyed by its concrete Rust type.

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::rc::Rc;

/// A type-keyed map of opaque `Rc`'d values. Each Rust type `T` occupies
/// its own slot, so independent components can each attach their own data
/// without conflict.
///
/// Cloning is cheap: the backing values are reference-counted.
///
/// # Example
///
/// ```
/// # use std::rc::Rc;
/// # use teseladb_sqlplan::common::extensions::Extensions;
/// struct MyData(u32);
/// struct OtherData(&'static str);
///
/// let mut ext = Extensions::new();
/// ext.insert(MyData(42));
/// ext.insert_arc(Rc::new(OtherData("hello")));
///
/// assert_eq!(ext.get::<MyData>().unwrap().0, 42);
/// assert_eq!(ext.get::<OtherData>().unwrap().0, "hello");
/// ```
#[derive(Debug, Clone, Default)]
pub struct Extensions {
    inner: HashMap<TypeId, Rc<dyn Any>, BuildHasherDefault<IdHasher>>,
}

impl Extensions {
    /// Create an empty map.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns true if no extensions are set.
    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    /// Number of extensions set.
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    /// Insert an extension keyed by its concrete type `T`. Returns the
    /// previous value of that type, if any.
    ///
    /// The value is wrapped in an [`Rc`] internally. If the caller already
    /// has an `Rc<T>` and wants to avoid an extra allocation, use
    /// [`Self::insert_arc`].
    pub fn insert<T: Any>(&mut self, value: T) -> Option<Rc<T>> {
        self.insert_arc(Rc::new(value))
    }

    /// Insert an extension keyed by its concrete type `T`, taking an
    /// already-allocated [`Rc<T>`]. Returns the previous value of that type,
    /// if any.
    pub fn insert_arc<T: Any>(&mut self, value: Rc<T>) -> Option<Rc<T>> {
        self.inner
            .insert(TypeId::of::<T>(), value)
            .map(|p| Rc::downcast::<T>(p).expect("TypeId matches T"))
    }

    /// Insert an already-type-erased value, keyed by its dynamic
    /// [`TypeId`]. Used internally to support APIs that accept
    /// `Rc<dyn Any>` for backwards compatibility and need
    /// to recover the concrete type for keying.
    ///
    /// New code should use [`Self::insert`] or [`Self::insert_arc`], which
    /// preserve the concrete type at the call site.
    #[deprecated(
        since = "54.0.0",
        note = "use `insert` or `insert_arc`; only retained to support the deprecated `PartitionedFile::with_extensions` shim"
    )]
    pub fn insert_dyn(&mut self, value: Rc<dyn Any>) -> Option<Rc<dyn Any>> {
        let id = (*value).type_id();
        self.inner.insert(id, value)
    }

    /// Borrow the extension of type `T`, if set.
    pub fn get<T: Any>(&self) -> Option<&T> {
        self.inner.get(&TypeId::of::<T>()).and_then(|a| a.downcast_ref::<T>())
    }

    /// Get a cloned `Rc<T>` of the extension, if set.
    pub fn get_arc<T: Any>(&self) -> Option<Rc<T>> {
        self.inner
            .get(&TypeId::of::<T>())
            .map(|a| Rc::downcast::<T>(Rc::clone(a)).expect("TypeId matches T"))
    }

    /// Returns true if an extension of type `T` is set.
    pub fn contains<T: Any>(&self) -> bool {
        self.inner.contains_key(&TypeId::of::<T>())
    }

    /// Merge entries from `other` into `self`. Entries in `other` take
    /// precedence over existing entries with the same type.
    pub fn merge(&mut self, other: &Extensions) {
        for (id, ext) in &other.inner {
            self.inner.insert(*id, Rc::clone(ext));
        }
    }
}

/// Hasher specialized for [`TypeId`] keys. Since `TypeId` is already a
/// hash produced by the compiler, we don't need to hash it again — we
/// just store the `u64` it writes and return it unchanged.
#[derive(Default)]
struct IdHasher(u64);

impl Hasher for IdHasher {
    fn write(&mut self, _: &[u8]) {
        unreachable!("TypeId calls write_u64");
    }

    #[inline]
    fn write_u64(&mut self, id: u64) {
        self.0 = id;
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq)]
    struct A(u32);

    #[derive(Debug, PartialEq)]
    struct B(&'static str);

    #[test]
    fn insert_get_replace() {
        let mut ext = Extensions::new();
        assert!(ext.is_empty());

        ext.insert(A(1));
        ext.insert_arc(Rc::new(B("x")));
        assert_eq!(ext.len(), 2);
        assert_eq!(ext.get::<A>(), Some(&A(1)));
        assert_eq!(ext.get::<B>(), Some(&B("x")));
        assert!(ext.contains::<A>());

        let prev = ext.insert(A(2));
        assert_eq!(prev.as_deref(), Some(&A(1)));
        assert_eq!(ext.get::<A>(), Some(&A(2)));
    }

    #[test]
    #[expect(deprecated)]
    fn insert_dyn_keys_by_concrete_type() {
        let mut ext = Extensions::new();
        let erased: Rc<dyn Any> = Rc::new(A(7));
        ext.insert_dyn(erased);
        assert_eq!(ext.get::<A>(), Some(&A(7)));
    }

    #[test]
    fn merge_other_wins() {
        let mut a = Extensions::new();
        a.insert(A(1));
        let mut b = Extensions::new();
        b.insert(A(2));
        b.insert(B("hi"));
        a.merge(&b);
        assert_eq!(a.get::<A>(), Some(&A(2)));
        assert_eq!(a.get::<B>(), Some(&B("hi")));
    }
}
