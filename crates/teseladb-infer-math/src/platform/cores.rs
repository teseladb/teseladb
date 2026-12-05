// Origin: 6db41de705a2ebeffa1cac97e3343a62812e58046878c001e7e7aca9919ffced
// Origin: 2ea1e00c1e2d4801e23db405ff1652c1e4c4582ec7eb68a48e193ecfa76d24ed
// Origin: 77ccc4887a23326cbdec8aa43819fa1d0030c69f596abde45b1b22d1fe359111
//! The aarch64 cores with narrow loads (026 FR-081), from the original's `IsCoreArmv8NarrowLd`,
//! `IsCurrentCoreArmv8NarrowLd` and `decodeMIDR`: the Cortex-A53 and Cortex-A55, and Qualcomm's low-power Kryo cores
//! built on them, load 64 bits where the others load 128, and the symmetric convolution of signed activations has a
//! kernel of their own ([`crate::conv`]).
//!
//! A core is known by its MIDR (implementer, variant, part and revision). On Linux the original reads the MIDR of
//! every core from sysfs (`/sys/devices/system/cpu/cpuN/regs/identification/midr_el1`) or `/proc/cpuinfo` through its
//! CPU library, and at each convolution asks which core the thread is on. This crate reads no file (principle II):
//! [`CoreTable`] builds the same table from the text of those files when the caller reads them, and
//! [`is_current_core_narrow_load`] asks the current core directly for its MIDR, which Linux serves to a program (it
//! emulates the read of `MIDR_EL1` from user space since 4.11, with the value of the core the thread runs on, the
//! value it publishes in sysfs). On macOS the original leaves its table empty, so no core has narrow loads; the same on
//! every other system.
#![allow(unsafe_code)]

/// Arm's implementer code.
const ARM: u32 = 0x41;
/// Qualcomm's implementer code.
const QUALCOMM: u32 = 0x51;
/// The parts of Arm's cores with narrow loads: Cortex-A53 and Cortex-A55.
const ARM_NARROW_PARTS: [u32; 2] = [0xd03, 0xd05];
/// The parts of Qualcomm's cores with narrow loads: the "Silver" Kryo 260/280 (Cortex-A53), Kryo 385 (Cortex-A55 r0)
/// and Kryo 485 (Cortex-A55).
const QUALCOMM_NARROW_PARTS: [u32; 3] = [0x801, 0x803, 0x805];

fn implementer(midr: u32) -> u32 {
    midr >> 24
}

fn part(midr: u32) -> u32 {
    (midr >> 4) & 0xfff
}

/// Whether the core of this MIDR has narrow loads: the original's micro-architectures Cortex-A53, Cortex-A55 r0 and
/// Cortex-A55, as its `decodeMIDR` finds them.
#[must_use]
pub fn is_narrow_load_midr(midr: u32) -> bool {
    match implementer(midr) {
        ARM => ARM_NARROW_PARTS.contains(&part(midr)),
        QUALCOMM => QUALCOMM_NARROW_PARTS.contains(&part(midr)),
        _ => false,
    }
}

/// The MIDR in the text of a core's sysfs file: a hexadecimal number with its `0x`, the register's 32 low bits.
#[must_use]
pub fn midr_from_sysfs(text: &str) -> Option<u32> {
    let digits = text.trim().strip_prefix("0x")?;
    u64::from_str_radix(digits, 16).ok().map(|v| v as u32)
}

/// The MIDR of each core `/proc/cpuinfo` describes, by the core's number: each block of a `processor` line gives its
/// MIDR from its `CPU implementer`, `CPU variant`, `CPU part` and `CPU revision` lines, with the architecture field
/// of ARMv8 (0xF). A block without one of them is left out.
#[must_use]
pub fn midrs_from_cpuinfo(text: &str) -> Vec<(usize, u32)> {
    #[derive(Default)]
    struct Block {
        core: Option<usize>,
        implementer: Option<u32>,
        variant: Option<u32>,
        part: Option<u32>,
        revision: Option<u32>,
    }
    let hex = |v: &str| u32::from_str_radix(v.strip_prefix("0x").unwrap_or(v), 16).ok();
    let finish = |b: &Block| -> Option<(usize, u32)> {
        Some((
            b.core?,
            (b.implementer? << 24)
                | (b.variant? << 20)
                | (0xf << 16)
                | (b.part? << 4)
                | b.revision?,
        ))
    };
    let mut found = Vec::new();
    let mut block = Block::default();
    for line in text.lines().chain(std::iter::once("")) {
        let Some((key, value)) = line.split_once(':') else {
            if line.trim().is_empty() {
                found.extend(finish(&block));
                block = Block::default();
            }
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "processor" => block.core = value.parse().ok(),
            "CPU implementer" => block.implementer = hex(value),
            "CPU variant" => block.variant = hex(value),
            "CPU part" => block.part = hex(value),
            "CPU revision" => block.revision = value.parse().ok(),
            _ => {}
        }
    }
    found
}

/// Which cores have narrow loads, by core number (the original's `is_armv8_narrow_ld_`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CoreTable {
    narrow: Vec<bool>,
}

impl CoreTable {
    /// The table of the cores of these MIDRs; a core without one has no narrow loads.
    #[must_use]
    pub fn from_midrs(midrs: &[(usize, u32)]) -> CoreTable {
        let len = midrs.iter().map(|&(core, _)| core + 1).max().unwrap_or(0);
        let mut narrow = vec![false; len];
        for &(core, midr) in midrs {
            narrow[core] = is_narrow_load_midr(midr);
        }
        CoreTable { narrow }
    }

    /// Whether core `core` has narrow loads (`IsCoreArmv8NarrowLd`): a core past the table has not.
    #[must_use]
    pub fn is_core_narrow_load(&self, core: usize) -> bool {
        self.narrow.get(core).copied().unwrap_or(false)
    }
}

/// The MIDR of the core the thread runs on, where the system serves it: Linux on aarch64.
#[must_use]
pub fn current_core_midr() -> Option<u32> {
    read_midr()
}

/// Whether the core the thread runs on has narrow loads (`IsCurrentCoreArmv8NarrowLd`).
#[must_use]
pub fn is_current_core_narrow_load() -> bool {
    current_core_midr().is_some_and(is_narrow_load_midr)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64", not(miri)))]
fn read_midr() -> Option<u32> {
    let midr: u64;
    // SAFETY: the instruction reads one system register into a general register and touches no memory, stack or
    // flags; Linux answers a read of `MIDR_EL1` from user space with the value of the core the thread runs on.
    unsafe {
        std::arch::asm!("mrs {}, midr_el1", out(reg) midr, options(nomem, nostack, preserves_flags));
    }
    Some(midr as u32)
}

#[cfg(not(all(target_os = "linux", target_arch = "aarch64", not(miri))))]
fn read_midr() -> Option<u32> {
    None
}
