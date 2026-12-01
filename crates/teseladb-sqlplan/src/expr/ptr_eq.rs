// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use std::fmt::Debug;
use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::rc::Rc;

/// Compares two `Rc` pointers for equality based on their underlying pointers values.
/// This is not equivalent to [`Rc::ptr_eq`] for fat pointers, see that method
/// for more information.
pub fn arc_ptr_eq<T: ?Sized>(a: &Rc<T>, b: &Rc<T>) -> bool {
    std::ptr::eq(Rc::as_ptr(a), Rc::as_ptr(b))
}

/// Hashes an `Rc` pointer based on its underlying pointer value.
/// The general contract for this function is that if [`arc_ptr_eq`] returns `true`
/// for two `Rc`s, then this function should return the same hash value for both.
pub fn arc_ptr_hash<T: ?Sized>(a: &Rc<T>, hasher: &mut impl Hasher) {
    std::ptr::hash(Rc::as_ptr(a), hasher)
}

/// A wrapper around a pointer that implements `Eq` and `Hash` comparing
/// the underlying pointer address.
///
/// If you have pointers to a `dyn UDF impl` consider using [`super::udf_eq::UdfEq`].
#[derive(Clone)]
#[expect(private_bounds)] // This is so that PtrEq can only be used with allowed pointer types (e.g. Rc), without allowing misuse.
pub struct PtrEq<Ptr: PointerType>(Ptr);

impl<T> PartialEq for PtrEq<Rc<T>>
where
    T: ?Sized,
{
    fn eq(&self, other: &Self) -> bool {
        arc_ptr_eq(&self.0, &other.0)
    }
}
impl<T> Eq for PtrEq<Rc<T>> where T: ?Sized {}

impl<T> Hash for PtrEq<Rc<T>>
where
    T: ?Sized,
{
    fn hash<H: Hasher>(&self, state: &mut H) {
        arc_ptr_hash(&self.0, state);
    }
}

impl<Ptr> From<Ptr> for PtrEq<Ptr>
where
    Ptr: PointerType,
{
    fn from(ptr: Ptr) -> Self {
        PtrEq(ptr)
    }
}

impl<T> From<PtrEq<Rc<T>>> for Rc<T>
where
    T: ?Sized,
{
    fn from(wrapper: PtrEq<Rc<T>>) -> Self {
        wrapper.0
    }
}

impl<Ptr> Debug for PtrEq<Ptr>
where
    Ptr: PointerType + Debug,
{
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl<Ptr> Deref for PtrEq<Ptr>
where
    Ptr: PointerType,
{
    type Target = Ptr;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

trait PointerType {}
impl<T> PointerType for Rc<T> where T: ?Sized {}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use std::hash::DefaultHasher;

    #[test]
    pub fn test_ptr_eq_wrapper() {
        let a = Rc::new("Hello".to_string());
        let b = Rc::new(a.deref().clone());
        let c = Rc::new("world".to_string());

        let wrapper = PtrEq(Rc::clone(&a));
        assert_eq!(wrapper, wrapper);

        // same address (equal)
        assert_eq!(PtrEq(Rc::clone(&a)), PtrEq(Rc::clone(&a)));
        assert_eq!(hash(PtrEq(Rc::clone(&a))), hash(PtrEq(Rc::clone(&a))));

        // different address, same content (not equal)
        assert_ne!(PtrEq(Rc::clone(&a)), PtrEq(Rc::clone(&b)));

        // different address, different content (not equal)
        assert_ne!(PtrEq(Rc::clone(&a)), PtrEq(Rc::clone(&c)));
    }

    fn hash<T: Hash>(value: T) -> u64 {
        let hasher = &mut DefaultHasher::new();
        value.hash(hasher);
        hasher.finish()
    }
}
