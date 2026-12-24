//! The name of an address, as the system's resolver knows it (036 FR-002).

use std::ffi::{CStr, c_char};
use std::io;
use std::net::IpAddr;

/// `struct sockaddr_in`.
#[repr(C)]
struct SockaddrIn {
    family: u16,
    port: u16,
    address: [u8; 4],
    zero: [u8; 8],
}

/// `struct sockaddr_in6`.
#[repr(C)]
struct SockaddrIn6 {
    family: u16,
    port: u16,
    flow: u32,
    address: [u8; 16],
    scope: u32,
}

const AF_INET: u16 = 2;
const AF_INET6: u16 = 10;
/// `NI_MAXHOST`.
const MAX_HOST: usize = 1025;
/// Fails when the address has no name, instead of writing the address.
const NI_NAMEREQD: i32 = 8;

unsafe extern "C" {
    fn getnameinfo(
        address: *const u8,
        length: u32,
        host: *mut c_char,
        host_length: u32,
        service: *mut c_char,
        service_length: u32,
        flags: i32,
    ) -> i32;
}

/// The name of an address. It blocks until the resolver answers: no shard calls it.
///
/// # Errors
///
/// It has none, or nobody answers.
pub fn name_of(address: IpAddr) -> io::Result<String> {
    let mut host = [0 as c_char; MAX_HOST];
    let mut ask = |address: *const u8, length: usize| {
        // SAFETY: `address` is a whole socket address of `length` bytes that lives until the call returns, `host` is valid
        // for writes of `MAX_HOST` bytes, and a null service of no length asks for none.
        unsafe {
            getnameinfo(
                address,
                length as u32,
                host.as_mut_ptr(),
                MAX_HOST as u32,
                std::ptr::null_mut(),
                0,
                NI_NAMEREQD,
            )
        }
    };
    let status = match address {
        IpAddr::V4(a) => {
            let of = SockaddrIn { family: AF_INET, port: 0, address: a.octets(), zero: [0; 8] };
            ask((&raw const of).cast(), size_of::<SockaddrIn>())
        }
        IpAddr::V6(a) => {
            let address = a.octets();
            let of = SockaddrIn6 { family: AF_INET6, port: 0, flow: 0, address, scope: 0 };
            ask((&raw const of).cast(), size_of::<SockaddrIn6>())
        }
    };
    if status != 0 {
        return Err(io::Error::new(io::ErrorKind::NotFound, "the address has no name"));
    }
    // SAFETY: the call succeeded, so `host` has a text that ends in a zero inside it.
    let name = unsafe { CStr::from_ptr(host.as_ptr()) };
    Ok(name.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_nobody_names_is_an_error() {
        // 192.0.2.0/24 is for the documents (RFC 5737).
        assert!(name_of("192.0.2.1".parse().unwrap()).is_err());
    }
}
