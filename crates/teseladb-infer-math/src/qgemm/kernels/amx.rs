// Origin: 91a1856654e999df1fe64583c5ee8c1b571480e4c119d1936099caf2d6cc1906
// Origin: f1e54e5ef154215c6b2b737f9c96057bcb2ba80e57035bba8150fc847aa40163
// Origin: 42f5d8e350e70311155424cd6d9794775f22d4ba5e399516d00219405da77d49
// Origin: 93f4874452958eedbc6a532031b93c8fb572d39afe101436f04dbd79a0fb0d73
//! The AMX kernel of an unsigned `A` by a signed `B` (`MlasGemmU8S8DispatchAmx`), and the check the original's
//! platform makes before choosing it (`MlasInitAMX`).
//!
//! Rust has no stable AMX intrinsics, so the tile instructions go through `asm!`, the sequence of the original:
//! `ldtilecfg`, `tileloadd` of `A` and of `B`, `tdpbusd`, `tilestored`. A panel of `B` is already the layout `tdpbusd`
//! takes (for each group of 4 `K`, a row of 64 bytes with the 4 bytes of each of the 16 columns), so one tile of `B`
//! is up to 16 groups of the panel, 64 bytes apart, and one tile of `A` is the [`ROWS`] packed rows, `kp` bytes apart,
//! 64 bytes of `K` at a time. The original runs tiles of 16 rows and pads `K` to 64; here a call takes the crate's
//! block of [`ROWS`] × [`PANEL`] and the depth of whole groups the packing gives, the last tiles of `A` and `B`
//! narrower when it is not a multiple of 64 (tiles 3 and 4 of the configuration). Every call loads its configuration,
//! which sets the tiles to zero, and releases the tiles at the end.
//!
//! Linux hands the tile state to a process only after it asks with `arch_prctl(ARCH_REQ_XCOMP_PERM,
//! XFEATURE_XTILEDATA)`; without that, the first tile instruction faults. [`tiles_allowed`] asks once, as the
//! original does, and the kernel is chosen only if the request and the check after it succeed.

use std::arch::asm;
use std::arch::x86_64::{__cpuid, __cpuid_count, _xgetbv};
use std::sync::OnceLock;

use crate::qgemm::pack::{GROUP_BYTES, PANEL, ROWS};

/// The bytes of `K` of one full tile of `A` (the original's `TILE_K`).
const TILE_K: usize = 64;
/// The state components of the tiles in `XCR0` and in the permissions of `arch_prctl`.
const XFEATURE_XTILECFG: u32 = 17;
const XFEATURE_XTILEDATA: u32 = 18;
const XFEATURE_MASK_XTILE: u64 = (1 << XFEATURE_XTILECFG) | (1 << XFEATURE_XTILEDATA);
/// The bits of AMX-TILE and AMX-INT8 in `EDX` of `CPUID` leaf 7, and of `OSXSAVE` in `ECX` of leaf 1.
const CPUID7_EDX_AMX_TILE: u32 = 1 << 24;
const CPUID7_EDX_AMX_INT8: u32 = 1 << 25;
const CPUID1_ECX_OSXSAVE: u32 = 1 << 27;

/// The tile configuration of palette 1, the 64 bytes `ldtilecfg` reads.
#[repr(C, align(64))]
struct TileConfig {
    palette_id: u8,
    start_row: u8,
    reserved: [u8; 14],
    colsb: [u16; 16],
    rows: [u8; 16],
}

/// Whether this CPU has AMX-TILE and AMX-INT8, the operating system saves their state, and (on Linux) the process
/// may use them. Asked once per process.
pub(crate) fn tiles_allowed() -> bool {
    static ALLOWED: OnceLock<bool> = OnceLock::new();
    *ALLOWED.get_or_init(|| cpu_has_tiles() && request_tiles())
}

/// AMX-TILE and AMX-INT8 in `CPUID` and the tile state enabled in `XCR0`.
fn cpu_has_tiles() -> bool {
    let leaf7 = __cpuid_count(7, 0);
    let both = CPUID7_EDX_AMX_TILE | CPUID7_EDX_AMX_INT8;
    if leaf7.edx & both != both || __cpuid(1).ecx & CPUID1_ECX_OSXSAVE == 0 {
        return false;
    }
    // SAFETY: `OSXSAVE` is set, so `xgetbv` exists and the operating system enabled it.
    let xcr0 = unsafe { read_xcr0() };
    xcr0 & XFEATURE_MASK_XTILE == XFEATURE_MASK_XTILE
}

/// `XCR0`.
///
/// # Safety
///
/// The CPU has `xgetbv` enabled (`OSXSAVE`).
#[target_feature(enable = "xsave")]
unsafe fn read_xcr0() -> u64 {
    // SAFETY: the caller's contract.
    unsafe { _xgetbv(0) }
}

/// The original's `MlasInitAMX` on Linux: asks for the tile data and checks the permission granted.
#[cfg(target_os = "linux")]
fn request_tiles() -> bool {
    const SYS_ARCH_PRCTL: i64 = 158;
    const ARCH_GET_XCOMP_PERM: u64 = 0x1022;
    const ARCH_REQ_XCOMP_PERM: u64 = 0x1023;
    let mut bitmask: u64 = 0;
    let rc: i64;
    // SAFETY: the `arch_prctl` system call with a request code and a number; it reads and writes no memory of the
    // process. `syscall` clobbers `rcx` and `r11`, declared.
    unsafe {
        asm!(
            "syscall",
            inlateout("rax") SYS_ARCH_PRCTL => rc,
            in("rdi") ARCH_REQ_XCOMP_PERM,
            in("rsi") u64::from(XFEATURE_XTILEDATA),
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack),
        );
    }
    if rc != 0 {
        return false;
    }
    let rc: i64;
    // SAFETY: `arch_prctl(ARCH_GET_XCOMP_PERM, &bitmask)` writes the 8 bytes of `bitmask`, a live local.
    unsafe {
        asm!(
            "syscall",
            inlateout("rax") SYS_ARCH_PRCTL => rc,
            in("rdi") ARCH_GET_XCOMP_PERM,
            in("rsi") &raw mut bitmask,
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack),
        );
    }
    rc == 0 && bitmask & XFEATURE_MASK_XTILE != 0
}

/// Elsewhere the original asks nothing: the operating system grants the tiles with `XCR0`.
#[cfg(not(target_os = "linux"))]
fn request_tiles() -> bool {
    true
}

/// The sums of [`ROWS`] rows of `a` by the panel `b`, into `out` ([`ROWS`] × [`PANEL`]), with `tdpbusd`.
///
/// # Safety
///
/// `a` holds `ROWS` rows of `kp` bytes, `b` holds `kp / 4` groups of the panel, `out` holds `ROWS · PANEL` elements,
/// `kp` is a positive multiple of 4; [`tiles_allowed`] is `true`.
pub(super) unsafe fn raw(a: *const u8, kp: usize, b: *const u8, out: *mut i32) {
    let (full, tail) = (kp / TILE_K, kp % TILE_K);
    let mut cfg = TileConfig {
        palette_id: 1,
        start_row: 0,
        reserved: [0; 14],
        colsb: [0; 16],
        rows: [0; 16],
    };
    // Tile 0: the sums, ROWS × PANEL 32-bit elements. Tiles 1 and 2: a full tile of A and its groups of B. Tiles 3
    // and 4: the narrower last ones.
    let shapes = [
        (ROWS, PANEL * 4),
        (ROWS, TILE_K),
        (TILE_K / 4, GROUP_BYTES),
        (ROWS, tail),
        (tail / 4, GROUP_BYTES),
    ];
    for (t, &(rows, colsb)) in shapes.iter().enumerate() {
        if rows > 0 && colsb > 0 {
            cfg.rows[t] = rows as u8;
            cfg.colsb[t] = colsb as u16;
        }
    }
    // SAFETY: `cfg` is a valid palette-1 configuration of 64 aligned bytes (rows ≤ 16, colsb ≤ 64, tiles 1 and 3 as
    // wide as tiles 2 and 4 are tall times 4); the CPU has AMX and the process its tiles (the caller's contract).
    unsafe {
        asm!("ldtilecfg [{cfg}]", "tilezero tmm0", cfg = in(reg) &raw const cfg, options(nostack, readonly));
    }
    for c in 0..full {
        // SAFETY: bytes `64c..64c + 64 ≤ kp` of each of the `ROWS` rows of `a`, `kp` apart, and groups `16c..16c + 16`
        // of `b`, 64 bytes each; all inside the caller's bounds.
        unsafe {
            asm!(
                "tileloadd tmm1, [{a} + {lda}*1]",
                "tileloadd tmm2, [{b} + {ldb}*1]",
                "tdpbusd tmm0, tmm1, tmm2",
                a = in(reg) a.add(c * TILE_K),
                lda = in(reg) kp,
                b = in(reg) b.add(c * TILE_K / 4 * GROUP_BYTES),
                ldb = in(reg) GROUP_BYTES,
                options(nostack, readonly),
            );
        }
    }
    if tail > 0 {
        // SAFETY: the last `tail` bytes of each row of `a` and the last `tail / 4` groups of `b`, inside the bounds.
        unsafe {
            asm!(
                "tileloadd tmm3, [{a} + {lda}*1]",
                "tileloadd tmm4, [{b} + {ldb}*1]",
                "tdpbusd tmm0, tmm3, tmm4",
                a = in(reg) a.add(full * TILE_K),
                lda = in(reg) kp,
                b = in(reg) b.add(full * TILE_K / 4 * GROUP_BYTES),
                ldb = in(reg) GROUP_BYTES,
                options(nostack, readonly),
            );
        }
    }
    // SAFETY: `ROWS` rows of `PANEL` 32-bit elements of `out`, `PANEL · 4` bytes apart, inside its `ROWS · PANEL`.
    unsafe {
        asm!(
            "tilestored [{out} + {ldo}*1], tmm0",
            "tilerelease",
            out = in(reg) out,
            ldo = in(reg) PANEL * 4,
            options(nostack),
        );
    }
}
