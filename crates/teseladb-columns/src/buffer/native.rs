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

use crate::buffer::{IntervalDayTime, IntervalMonthDayNano, i256};

mod private {
    pub trait Sealed {}
}

// Required so that `[T]` satisfies the `Sealed` supertrait of `ToByteSlice`.
impl<T: ArrowNativeType> private::Sealed for [T] {}

/// Trait expressing a Rust type that has the same in-memory representation as
/// Arrow.
///
/// This includes `i16`, `f32`, but excludes `bool` (which in arrow is
/// represented in bits).
///
/// In little endian machines, types that implement [`ArrowNativeType`] can be
/// memcopied to arrow buffers as is.
///
/// # Transmute Safety
///
/// A type T implementing this trait means that any arbitrary slice of bytes of length and
/// alignment `size_of::<T>()` can be safely interpreted as a value of that type without
/// being unsound, i.e. potentially resulting in undefined behaviour.
///
/// Note: in the case of floating point numbers this transmutation can result in a signalling
/// NaN, which, whilst sound, can be unwieldy. In general, whilst it is perfectly sound to
/// reinterpret bytes as different types using this trait, it is likely unwise. For more information
/// see [f32::from_bits] and [f64::from_bits].
///
/// Note: `bool` is restricted to `0` or `1`, and so `bool: !ArrowNativeType`
///
/// # Sealed
///
/// Due to the above restrictions, this trait is sealed to prevent accidental misuse
pub trait ArrowNativeType:
    std::fmt::Debug + Copy + PartialOrd + Default + private::Sealed + 'static
{
    /// Returns the byte width of this native type.
    fn get_byte_width() -> usize {
        std::mem::size_of::<Self>()
    }

    /// Convert native integer type from usize
    ///
    /// Returns `None` if [`Self`] is not an integer or conversion would result
    /// in truncation/overflow
    fn from_usize(_: usize) -> Option<Self>;

    /// Convert to usize according to the [`as`] operator
    ///
    /// [`as`]: https://doc.rust-lang.org/reference/expressions/operator-expr.html#numeric-cast
    fn as_usize(self) -> usize;

    /// Convert from usize according to the [`as`] operator
    ///
    /// [`as`]: https://doc.rust-lang.org/reference/expressions/operator-expr.html#numeric-cast
    fn usize_as(i: usize) -> Self;

    /// Convert native type to usize.
    ///
    /// Returns `None` if [`Self`] is not an integer or conversion would result
    /// in truncation/overflow
    fn to_usize(self) -> Option<usize>;

    /// Convert native type to isize.
    ///
    /// Returns `None` if [`Self`] is not an integer or conversion would result
    /// in truncation/overflow
    fn to_isize(self) -> Option<isize>;

    /// Convert native type to i64.
    ///
    /// Returns `None` if [`Self`] is not an integer or conversion would result
    /// in truncation/overflow
    fn to_i64(self) -> Option<i64>;
}

macro_rules! native_integer {
    ($t: ty $(, $from:ident)*) => {
        impl private::Sealed for $t {}
        impl ArrowNativeType for $t {
            #[inline]
            fn from_usize(v: usize) -> Option<Self> {
                v.try_into().ok()
            }

            #[inline]
            fn to_usize(self) -> Option<usize> {
                self.try_into().ok()
            }

            #[inline]
            fn to_isize(self) -> Option<isize> {
                self.try_into().ok()
            }

            #[inline]
            fn to_i64(self) -> Option<i64> {
                self.try_into().ok()
            }

            #[inline]
            fn as_usize(self) -> usize {
                self as _
            }

            #[inline]
            fn usize_as(i: usize) -> Self {
                i as _
            }
        }
    };
}

native_integer!(i8);
native_integer!(i16);
native_integer!(i32);
native_integer!(i64);
native_integer!(i128);
native_integer!(u8);
native_integer!(u16);
native_integer!(u32);
native_integer!(u64);
native_integer!(u128);

macro_rules! native_float {
    ($t:ty, $s:ident, $as_usize: expr, $i:ident, $usize_as: expr) => {
        impl private::Sealed for $t {}
        impl ArrowNativeType for $t {
            #[inline]
            fn from_usize(_: usize) -> Option<Self> {
                None
            }

            #[inline]
            fn to_usize(self) -> Option<usize> {
                None
            }

            #[inline]
            fn to_isize(self) -> Option<isize> {
                None
            }

            #[inline]
            fn to_i64(self) -> Option<i64> {
                None
            }

            #[inline]
            fn as_usize($s) -> usize {
                $as_usize
            }

            #[inline]
            fn usize_as($i: usize) -> Self {
                $usize_as
            }
        }
    };
}

native_float!(f32, self, self as _, i, i as _);
native_float!(f64, self, self as _, i, i as _);

impl private::Sealed for i256 {}
impl ArrowNativeType for i256 {
    fn from_usize(u: usize) -> Option<Self> {
        Some(Self::from_parts(u as u128, 0))
    }

    fn as_usize(self) -> usize {
        self.to_parts().0 as usize
    }

    fn usize_as(i: usize) -> Self {
        Self::from_parts(i as u128, 0)
    }

    fn to_usize(self) -> Option<usize> {
        let (low, high) = self.to_parts();
        if high != 0 {
            return None;
        }
        low.try_into().ok()
    }

    fn to_isize(self) -> Option<isize> {
        self.to_i128()?.try_into().ok()
    }

    fn to_i64(self) -> Option<i64> {
        self.to_i128()?.try_into().ok()
    }
}

impl private::Sealed for IntervalMonthDayNano {}
impl ArrowNativeType for IntervalMonthDayNano {
    fn from_usize(_: usize) -> Option<Self> {
        None
    }

    fn as_usize(self) -> usize {
        ((self.months as u64) | ((self.days as u64) << 32)) as usize
    }

    fn usize_as(i: usize) -> Self {
        Self::new(i as _, ((i as u64) >> 32) as _, 0)
    }

    fn to_usize(self) -> Option<usize> {
        None
    }

    fn to_isize(self) -> Option<isize> {
        None
    }

    fn to_i64(self) -> Option<i64> {
        None
    }
}

impl private::Sealed for IntervalDayTime {}
impl ArrowNativeType for IntervalDayTime {
    fn from_usize(_: usize) -> Option<Self> {
        None
    }

    fn as_usize(self) -> usize {
        ((self.days as u64) | ((self.milliseconds as u64) << 32)) as usize
    }

    fn usize_as(i: usize) -> Self {
        Self::new(i as _, ((i as u64) >> 32) as _)
    }

    fn to_usize(self) -> Option<usize> {
        None
    }

    fn to_isize(self) -> Option<isize> {
        None
    }

    fn to_i64(self) -> Option<i64> {
        None
    }
}

/// Allows conversion from supported Arrow types to a byte slice.
pub trait ToByteSlice: private::Sealed {
    /// Converts this instance into a byte slice
    fn to_byte_slice(&self) -> &[u8];
}

impl<T: ArrowNativeType> ToByteSlice for [T] {
    #[inline]
    fn to_byte_slice(&self) -> &[u8] {
        let raw_ptr = self.as_ptr().cast::<u8>();
        // SAFETY: a slice of native values is `size_of_val` initialised bytes with no padding, and
        // the bytes are borrowed for as long as the slice is.
        unsafe { std::slice::from_raw_parts(raw_ptr, std::mem::size_of_val(self)) }
    }
}

/// Gives the bytes of a slice of native values to be written: every byte pattern is a valid native value, so
/// no write through the bytes can make a value invalid.
pub trait ToByteSliceMut: private::Sealed {
    /// The bytes of this slice, writable.
    fn to_byte_slice_mut(&mut self) -> &mut [u8];
}

impl<T: ArrowNativeType> ToByteSliceMut for [T] {
    #[inline]
    fn to_byte_slice_mut(&mut self) -> &mut [u8] {
        let len = std::mem::size_of_val(self);
        let raw_ptr = self.as_mut_ptr().cast::<u8>();
        // SAFETY: a slice of native values is `size_of_val` initialised bytes with no padding; the native types
        // admit every byte pattern, and the bytes are borrowed exclusively for as long as the slice is.
        unsafe { std::slice::from_raw_parts_mut(raw_ptr, len) }
    }
}

/// `values` as a slice of another native type of the same size and alignment, such as `i32` as `u32`.
///
/// # Panics
///
/// If the two types differ in size or alignment.
#[inline]
pub fn cast_native_slice<T: ArrowNativeType, U: ArrowNativeType>(values: &[T]) -> &[U] {
    assert!(
        std::mem::size_of::<T>() == std::mem::size_of::<U>()
            && std::mem::align_of::<T>() == std::mem::align_of::<U>(),
        "native types of different layouts"
    );
    // SAFETY: `T` and `U` have the same size and alignment, both admit every byte pattern and have no padding,
    // so the same memory holds `values.len()` valid values of `U`, borrowed as long as `values` is.
    unsafe { std::slice::from_raw_parts(values.as_ptr().cast::<U>(), values.len()) }
}

/// `values`, writable, as a slice of another native type of the same size and alignment.
///
/// # Panics
///
/// If the two types differ in size or alignment.
#[inline]
pub fn cast_native_slice_mut<T: ArrowNativeType, U: ArrowNativeType>(values: &mut [T]) -> &mut [U] {
    assert!(
        std::mem::size_of::<T>() == std::mem::size_of::<U>()
            && std::mem::align_of::<T>() == std::mem::align_of::<U>(),
        "native types of different layouts"
    );
    // SAFETY: as in `cast_native_slice`; the borrow is exclusive, and any value of `U` written is a valid `T`.
    unsafe { std::slice::from_raw_parts_mut(values.as_mut_ptr().cast::<U>(), values.len()) }
}

impl<T: ArrowNativeType> ToByteSlice for T {
    #[inline]
    fn to_byte_slice(&self) -> &[u8] {
        let raw_ptr = std::ptr::from_ref::<T>(self).cast::<u8>();
        // SAFETY: a native value is `size_of::<T>()` initialised bytes with no padding, and the
        // bytes are borrowed for as long as the value is.
        unsafe { std::slice::from_raw_parts(raw_ptr, std::mem::size_of::<T>()) }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn floats_and_intervals_are_never_indexes() {
        assert_eq!((f32::from_usize(3), 1.5f32.to_usize(), 1.5f32.to_isize()), (None, None, None));
        assert_eq!(2.5f32.to_i64(), None);
        assert_eq!((2.9f64.as_usize(), f64::usize_as(4)), (2, 4.0));
        assert_eq!((f64::from_usize(3), 1.5f64.to_i64()), (None, None));
        let nano = IntervalMonthDayNano::new(1, 2, 3);
        assert_eq!(IntervalMonthDayNano::from_usize(1), None);
        assert_eq!((nano.to_usize(), nano.to_isize(), nano.to_i64()), (None, None, None));
        assert_eq!(
            IntervalMonthDayNano::usize_as(nano.as_usize()),
            IntervalMonthDayNano::new(1, 2, 0)
        );
        let millis = IntervalDayTime::new(4, 5);
        assert_eq!(IntervalDayTime::from_usize(1), None);
        assert_eq!((millis.to_usize(), millis.to_isize(), millis.to_i64()), (None, None, None));
        assert_eq!(IntervalDayTime::usize_as(millis.as_usize()), millis);
        assert_eq!(i256::from_i128(-1).to_i64(), Some(-1));
        assert_eq!(i256::MAX.to_i64(), None);
    }

    #[test]
    #[should_panic(expected = "native types of different layouts")]
    fn a_slice_is_not_cast_to_a_native_type_of_another_size() {
        let _ = cast_native_slice::<i32, i64>(&[1]);
    }

    #[test]
    #[should_panic(expected = "native types of different layouts")]
    fn a_slice_is_not_cast_to_a_native_type_of_another_alignment() {
        let _ = cast_native_slice::<IntervalDayTime, i64>(&[IntervalDayTime::new(1, 2)]);
    }

    #[test]
    #[should_panic(expected = "native types of different layouts")]
    fn a_writable_slice_is_not_cast_to_a_native_type_of_another_size() {
        let _ = cast_native_slice_mut::<i32, i64>(&mut [1]);
    }

    #[test]
    #[should_panic(expected = "native types of different layouts")]
    fn a_writable_slice_is_not_cast_to_a_native_type_of_another_alignment() {
        let _ = cast_native_slice_mut::<IntervalDayTime, i64>(&mut [IntervalDayTime::new(1, 2)]);
    }

    #[test]
    fn writable_bytes_and_casts_see_the_same_values() {
        let mut values = [1i32, -1, 0x0102_0304];
        values.to_byte_slice_mut()[0] = 2;
        let mut expected = 1i32.to_ne_bytes();
        expected[0] = 2;
        assert_eq!(values[0], i32::from_ne_bytes(expected));
        let unsigned: &[u32] = cast_native_slice(&values);
        assert_eq!(unsigned[1], u32::MAX);
        let unsigned: &mut [u32] = cast_native_slice_mut(&mut values);
        unsigned[1] = 7;
        assert_eq!(values[1..], [7, 0x0102_0304]);
    }

    #[test]
    #[should_panic(expected = "native types of different layouts")]
    fn a_cast_between_different_sizes_panics() {
        let values = [1i32];
        let _: &[u64] = cast_native_slice(&values);
    }

    #[test]
    fn test_i256() {
        let a = i256::from_parts(0, 0);
        assert_eq!(a.as_usize(), 0);
        assert_eq!(a.to_usize().unwrap(), 0);
        assert_eq!(a.to_isize().unwrap(), 0);

        let a = i256::from_parts(0, -1);
        assert_eq!(a.as_usize(), 0);
        assert!(a.to_usize().is_none());
        assert!(a.to_usize().is_none());

        let a = i256::from_parts(u128::MAX, -1);
        assert_eq!(a.as_usize(), usize::MAX);
        assert!(a.to_usize().is_none());
        assert_eq!(a.to_isize().unwrap(), -1);
    }

    #[test]
    fn test_interval_usize() {
        assert_eq!(IntervalDayTime::new(1, 0).as_usize(), 1);
        assert_eq!(IntervalMonthDayNano::new(1, 0, 0).as_usize(), 1);

        let a = IntervalDayTime::new(23, 53);
        let b = IntervalDayTime::usize_as(a.as_usize());
        assert_eq!(a, b);

        let a = IntervalMonthDayNano::new(23, 53, 0);
        let b = IntervalMonthDayNano::usize_as(a.as_usize());
        assert_eq!(a, b);
    }
}
