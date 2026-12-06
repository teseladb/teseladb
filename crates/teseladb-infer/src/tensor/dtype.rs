// Origin: 2452e3075336f4178f9a85f4718c55e6d26a65f0c4c56f08c3a5b4642bbfa7ae
// Origin: 57df75e92a26fe00c96f121bf4639aa24698bf2e81828edcc677602bcf659d52
// Origin: 02532adb60908bf8c7dbe92a9d1c673668c3c006e0688efb8fba990ca95b7250
// Origin: 87e2bfc8fd8e547f2e7277de1704ddb408dfe6ca34ac0bc0de88596250722dc3
// Origin: 1aa66225ceea0ea96cc5543f5382ca2e1cc39bad517a3cd482aba7667f180354
//! Element types of the executor's tensors (026 FR-117), from the original's data types, their element type lists and
//! the map to the codes of the format.
//!
//! The executor has the eleven types of `contracts/graph-runtime.md` («Tipos»). The original also has strings,
//! 16-bit and 8-bit floats, 4- and 2-bit integers and complex numbers; their codes are refused with
//! [`UnsupportedType`], and the importer turns 16-bit floats into `f32` before a model reaches the executor.

use std::fmt;

/// Type of the elements of a tensor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum DataType {
    /// One byte, 0 or 1.
    Bool,
    /// Signed 8-bit integer.
    I8,
    /// Unsigned 8-bit integer.
    U8,
    /// Signed 16-bit integer.
    I16,
    /// Unsigned 16-bit integer.
    U16,
    /// Signed 32-bit integer.
    I32,
    /// Unsigned 32-bit integer.
    U32,
    /// Signed 64-bit integer.
    I64,
    /// Unsigned 64-bit integer.
    U64,
    /// IEEE 754 binary32.
    F32,
    /// IEEE 754 binary64.
    F64,
}

/// Names of the format's element types by code, as the format writes them in a type (`tensor(<name>)`).
const FORMAT_TYPE_NAMES: [&str; 27] = [
    "undefined",
    "float",
    "uint8",
    "int8",
    "uint16",
    "int16",
    "int32",
    "int64",
    "string",
    "bool",
    "float16",
    "double",
    "uint32",
    "uint64",
    "complex64",
    "complex128",
    "bfloat16",
    "float8e4m3fn",
    "float8e4m3fnuz",
    "float8e5m2",
    "float8e5m2fnuz",
    "uint4",
    "int4",
    "float4e2m1",
    "float8e8m0",
    "uint2",
    "int2",
];

/// The name of a code of the format's element types, or `"unknown"` for a code the format does not define.
#[must_use]
pub fn format_type_name(code: i32) -> &'static str {
    usize::try_from(code).ok().and_then(|c| FORMAT_TYPE_NAMES.get(c)).copied().unwrap_or("unknown")
}

impl DataType {
    /// Every type, in the order of the enum.
    pub const ALL: [DataType; 11] = [
        DataType::Bool,
        DataType::I8,
        DataType::U8,
        DataType::I16,
        DataType::U16,
        DataType::I32,
        DataType::U32,
        DataType::I64,
        DataType::U64,
        DataType::F32,
        DataType::F64,
    ];

    /// Bytes of one element.
    #[must_use]
    pub const fn size(self) -> usize {
        match self {
            DataType::Bool | DataType::I8 | DataType::U8 => 1,
            DataType::I16 | DataType::U16 => 2,
            DataType::I32 | DataType::U32 | DataType::F32 => 4,
            DataType::I64 | DataType::U64 | DataType::F64 => 8,
        }
    }

    /// Code of the type in the format (`TensorProto.DataType`).
    #[must_use]
    pub const fn format_code(self) -> i32 {
        match self {
            DataType::F32 => 1,
            DataType::U8 => 2,
            DataType::I8 => 3,
            DataType::U16 => 4,
            DataType::I16 => 5,
            DataType::I32 => 6,
            DataType::I64 => 7,
            DataType::Bool => 9,
            DataType::F64 => 11,
            DataType::U32 => 12,
            DataType::U64 => 13,
        }
    }

    /// The type of a code of the format, or the code the executor does not take.
    ///
    /// # Errors
    ///
    /// [`UnsupportedType`] for a code outside the eleven types, defined by the format or not.
    pub fn from_format_code(code: i32) -> Result<DataType, UnsupportedType> {
        DataType::ALL.into_iter().find(|t| t.format_code() == code).ok_or(UnsupportedType { code })
    }

    /// Name of the type in the format (`float`, `int64`, `bool`...).
    #[must_use]
    pub fn name(self) -> &'static str {
        format_type_name(self.format_code())
    }

    /// The type as the format writes the type of a tensor: `tensor(<name>)`.
    #[must_use]
    pub fn type_string(self) -> String {
        format!("tensor({})", self.name())
    }

    /// The type of a text written as [`DataType::type_string`] writes it.
    #[must_use]
    pub fn from_type_string(text: &str) -> Option<DataType> {
        let name = text.strip_prefix("tensor(")?.strip_suffix(')')?;
        DataType::ALL.into_iter().find(|t| t.name() == name)
    }
}

impl fmt::Display for DataType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// An element type of the format that the executor does not take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnsupportedType {
    /// Code of the type in the format.
    pub code: i32,
}

impl fmt::Display for UnsupportedType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "element type {} ({}) is not supported", format_type_name(self.code), self.code)
    }
}

impl std::error::Error for UnsupportedType {}

mod sealed {
    pub trait Sealed {}
}

/// A Rust type that holds one element of a [`DataType`].
pub trait Element:
    Copy
    + PartialEq
    + fmt::Debug
    + Default
    + sealed::Sealed
    + teseladb_infer_math::plain::Plain
    + 'static
{
    /// The type of the elements.
    const DATA_TYPE: DataType;

    /// The element written little-endian in `bytes`, which hold exactly [`DataType::size`] bytes. A bool is true for
    /// any byte other than 0.
    fn read_le(bytes: &[u8]) -> Self;

    /// The element written little-endian into `out`, which holds exactly [`DataType::size`] bytes.
    fn write_le(self, out: &mut [u8]);

    #[doc(hidden)]
    fn wrap(values: Vec<Self>) -> super::dense::Buffer;

    #[doc(hidden)]
    fn view(buffer: &super::dense::Buffer) -> Option<&[Self]>;

    #[doc(hidden)]
    fn view_mut(buffer: &mut super::dense::Buffer) -> Option<&mut [Self]>;
}

macro_rules! element {
    ($t:ty, $dtype:ident, $n:literal) => {
        impl sealed::Sealed for $t {}

        impl Element for $t {
            const DATA_TYPE: DataType = DataType::$dtype;

            fn read_le(bytes: &[u8]) -> Self {
                let mut raw = [0u8; $n];
                raw.copy_from_slice(&bytes[..$n]);
                <$t>::from_le_bytes(raw)
            }

            fn write_le(self, out: &mut [u8]) {
                out[..$n].copy_from_slice(&self.to_le_bytes());
            }

            fn wrap(values: Vec<Self>) -> super::dense::Buffer {
                super::dense::Buffer::$dtype(values)
            }

            fn view(buffer: &super::dense::Buffer) -> Option<&[Self]> {
                match buffer {
                    super::dense::Buffer::$dtype(v) => Some(v),
                    _ => None,
                }
            }

            fn view_mut(buffer: &mut super::dense::Buffer) -> Option<&mut [Self]> {
                match buffer {
                    super::dense::Buffer::$dtype(v) => Some(v),
                    _ => None,
                }
            }
        }
    };
}

element!(i8, I8, 1);
element!(u8, U8, 1);
element!(i16, I16, 2);
element!(u16, U16, 2);
element!(i32, I32, 4);
element!(u32, U32, 4);
element!(i64, I64, 8);
element!(u64, U64, 8);
element!(f32, F32, 4);
element!(f64, F64, 8);

impl sealed::Sealed for bool {}

impl Element for bool {
    const DATA_TYPE: DataType = DataType::Bool;

    fn read_le(bytes: &[u8]) -> Self {
        bytes[0] != 0
    }

    fn write_le(self, out: &mut [u8]) {
        out[0] = u8::from(self);
    }

    fn wrap(values: Vec<Self>) -> super::dense::Buffer {
        super::dense::Buffer::Bool(values)
    }

    fn view(buffer: &super::dense::Buffer) -> Option<&[Self]> {
        match buffer {
            super::dense::Buffer::Bool(v) => Some(v),
            _ => None,
        }
    }

    fn view_mut(buffer: &mut super::dense::Buffer) -> Option<&mut [Self]> {
        match buffer {
            super::dense::Buffer::Bool(v) => Some(v),
            _ => None,
        }
    }
}
