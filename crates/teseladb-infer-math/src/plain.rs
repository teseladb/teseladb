//! The elements of a weight read where the model file holds them (026 FR-121, D-236): bytes viewed as a slice of the
//! element type, with no copy. The model file writes its elements little-endian, so the view exists only on a
//! little-endian CPU (every one the node runs on: aarch64 and x86_64), when the bytes start at an address aligned to
//! the element and hold whole elements, and, for bools, when every byte is 0 or 1. The executor's tensors read a weight
//! of the file through [`view`], and copy it once, when the model is prepared, when its bytes are not aligned.
#![allow(unsafe_code)]

mod sealed {
    pub trait Sealed {}
}

/// An element type that any bytes of its size form, once checked: the integers, the floats and bool.
pub trait Plain: Copy + sealed::Sealed + 'static {
    /// Whether `bytes`, whole elements, are all valid values of the type.
    fn valid(bytes: &[u8]) -> bool;
}

macro_rules! plain {
    ($($t:ty),*) => {
        $(
            impl sealed::Sealed for $t {}

            impl Plain for $t {
                fn valid(_: &[u8]) -> bool {
                    true
                }
            }
        )*
    };
}

plain!(i8, u8, i16, u16, i32, u32, i64, u64, f32, f64);

impl sealed::Sealed for bool {}

impl Plain for bool {
    fn valid(bytes: &[u8]) -> bool {
        bytes.iter().all(|&b| b <= 1)
    }
}

/// `bytes` as a slice of `T`, or `None` on a big-endian CPU, for bytes not aligned to `T` or not whole elements, and
/// for bools with a byte other than 0 or 1. No bytes are no elements, wherever they lie.
#[must_use]
pub fn view<T: Plain>(bytes: &[u8]) -> Option<&[T]> {
    if bytes.is_empty() {
        return Some(&[]);
    }
    let size = size_of::<T>();
    if cfg!(target_endian = "big")
        || !bytes.len().is_multiple_of(size)
        || !bytes.as_ptr().cast::<T>().is_aligned()
        || !T::valid(bytes)
    {
        return None;
    }
    // SAFETY: `T` is one of the sealed plain types, without padding, and every byte pattern of its size is a value of
    // it (bools checked to be 0 or 1 above); the pointer is aligned to `T`, the length is a whole number of elements,
    // and the slice borrows `bytes` for its life, which nothing writes while it is shared.
    Some(unsafe { std::slice::from_raw_parts(bytes.as_ptr().cast::<T>(), bytes.len() / size) })
}

/// The bytes of `values` where they lie, in the CPU's order: what the node locks in memory for a packed weight.
#[must_use]
pub fn bytes_of<T: Plain>(values: &[T]) -> &[u8] {
    // SAFETY: `T` is one of the sealed plain types, without padding, so each of its bytes is initialized; the slice of
    // `size_of_val(values)` bytes covers exactly the elements and borrows them for its life, read-only.
    unsafe { std::slice::from_raw_parts(values.as_ptr().cast::<u8>(), size_of_val(values)) }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::{bytes_of, view};

    #[test]
    fn the_bytes_of_values_are_where_the_values_lie() {
        let values = [1.0f32, -2.5];
        let bytes = bytes_of(&values);
        assert_eq!(bytes.as_ptr(), values.as_ptr().cast::<u8>());
        assert_eq!(bytes.len(), 8);
        assert_eq!(view::<f32>(bytes).unwrap(), values);
        assert!(bytes_of::<i32>(&[]).is_empty());
        assert_eq!(bytes_of(&[true, false]), [1, 0]);
    }

    #[test]
    fn aligned_bytes_are_read_in_place() {
        let le: Vec<u8> = [1.0f32, -2.5].iter().flat_map(|v| v.to_le_bytes()).collect();
        let base = aligned_bytes(&le);
        let viewed = view::<f32>(base.as_slice()).unwrap();
        assert_eq!(viewed, [1.0, -2.5]);
        assert_eq!(viewed.as_ptr().cast::<u8>(), base.as_slice().as_ptr());
    }

    /// A copy of `bytes` from an address aligned to 8.
    struct AlignedBytes {
        raw: Vec<u8>,
        start: usize,
        len: usize,
    }

    impl AlignedBytes {
        fn as_slice(&self) -> &[u8] {
            &self.raw[self.start..self.start + self.len]
        }
    }

    fn aligned_bytes(bytes: &[u8]) -> AlignedBytes {
        let mut raw = vec![0u8; bytes.len() + 8];
        let start = raw.as_ptr().align_offset(8);
        raw[start..start + bytes.len()].copy_from_slice(bytes);
        AlignedBytes { raw, start, len: bytes.len() }
    }

    #[test]
    fn every_type_is_viewed_with_its_values() {
        let base = aligned_bytes(&[1, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0]);
        let b = base.as_slice();
        assert_eq!(view::<i64>(b).unwrap(), [1, 2]);
        assert_eq!(view::<u64>(b).unwrap(), [1, 2]);
        assert_eq!(view::<i32>(b).unwrap(), [1, 0, 2, 0]);
        assert_eq!(view::<u32>(b).unwrap(), [1, 0, 2, 0]);
        assert_eq!(view::<i16>(b).unwrap(), [1, 0, 0, 0, 2, 0, 0, 0]);
        assert_eq!(view::<u16>(b).unwrap()[4], 2);
        assert_eq!(view::<i8>(b).unwrap()[8], 2);
        let f = aligned_bytes(&1.5f64.to_le_bytes());
        assert_eq!(view::<f64>(f.as_slice()).unwrap(), [1.5]);
        let flags = aligned_bytes(&[1, 0, 1]);
        assert_eq!(view::<bool>(flags.as_slice()).unwrap(), [true, false, true]);
    }

    #[test]
    fn misaligned_partial_and_invalid_bytes_have_no_view() {
        let base = aligned_bytes(&[0u8; 17]);
        let b = base.as_slice();
        assert!(view::<f32>(&b[1..5]).is_none());
        assert!(view::<f32>(&b[..6]).is_none());
        assert!(view::<u8>(&b[1..4]).is_some());
        let flags = aligned_bytes(&[1, 2]);
        assert!(view::<bool>(flags.as_slice()).is_none());
        assert_eq!(view::<f64>(&b[..0]).map(<[f64]>::len), Some(0));
    }

    /// No bytes are no elements wherever they lie: the empty weight of a model sits at any address.
    #[test]
    fn empty_bytes_at_any_address_are_an_empty_view() {
        let base = aligned_bytes(&[0u8; 8]);
        let b = base.as_slice();
        assert_eq!(view::<f32>(&b[1..1]).map(<[f32]>::len), Some(0));
        assert_eq!(view::<i64>(&b[3..3]).map(<[i64]>::len), Some(0));
    }
}
