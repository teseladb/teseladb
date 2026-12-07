// Origin: c2f7f30d19378ceb2ccb40e068b75e5a40e03ab14e14b1cc56aa92df15a05564
//! Tests of the symmetric convolution (026 T227). The original has no unit tests and no portable code for this path:
//! each kernel is compared here with a scalar reference of the arithmetic its instructions do, over the shapes the
//! original's `QLinearConv` hands it (direct and indirect input, kernels of 1, 2, 3, 4, 9 and 25 elements, the channel
//! counts of each kernel's alignment, every count of outputs of one call and more than the original's block of 240),
//! both activation signs and output zero points from end to end of their range, with a scale per tensor and per
//! channel. The products the kernels add in 16 bits are the reference's too: saturated pairs of consecutive input
//! channels for `vpmaddubsw`, wrapped pairs for `smlal`.

use super::{ConvSym, ConvSymError, ConvSymParams, GROUP_ALIGN, SymInput, pack_blocks};
use crate::miri_sample::runs;
use crate::qgemm::QuantKernel;

/// Under Miri, every this many cases of a table run.
const MIRI_STRIDE: usize = 240;
/// Under Miri, every this many of the long or wide cases run (251 outputs, 64 input channels), counted over every
/// kernel set so that the sample moves from one zero point (and input form) to the next across them.
const MIRI_WIDE_STRIDE: usize = 11;

/// A small deterministic generator.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u32 {
        self.0 =
            self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) as u32
    }

    /// A byte, often at an end of its range so that the 16-bit sums of the kernels reach their limits.
    fn byte(&mut self) -> u8 {
        match self.next() % 8 {
            0 => 0,
            1 => 0x80,
            2 => 0xff,
            3 => 0x7f,
            _ => self.next() as u8,
        }
    }

    fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.byte()).collect()
    }
}

/// How a kernel adds its products.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sum {
    /// Exactly, in 32 bits.
    Exact,
    /// Each pair of consecutive input channels in 16 bits with saturation (`vpmaddubsw`).
    SaturatedPairs,
    /// In blocks of 16 input channels, channel `c` with `c + 8` in 16 bits that wrap (`smull`, `smlal`); a last block
    /// of 8 one by one.
    WrappedChannelPairs,
}

fn sum_of(name: &str) -> Sum {
    match name {
        "avx2" | "avx512core" => Sum::SaturatedPairs,
        "neon-u8" | "neon-s8" => Sum::WrappedChannelPairs,
        _ => Sum::Exact,
    }
}

/// The pairs of kernel elements a depthwise kernel adds in 16 bits that wrap, and the elements it adds alone.
fn depthwise_pairs(name: &str, kernel_size: usize, channels: usize) -> Vec<Vec<usize>> {
    if !(name.starts_with("neon") || name.starts_with("dot")) {
        return (0..kernel_size).map(|k| vec![k]).collect();
    }
    if kernel_size == 9 && channels.is_multiple_of(16) {
        return vec![vec![0, 2], vec![1, 3], vec![4, 6], vec![5, 7], vec![8]];
    }
    (0..kernel_size).step_by(2).map(|k| (k..kernel_size.min(k + 2)).collect()).collect()
}

/// The value a kernel multiplies for an activation byte.
fn activation(conv: &ConvSym, x: u8) -> i32 {
    if conv.input_signed() {
        i32::from(x as i8)
    } else if conv.fixup_input_zero_point(0) != 0 {
        i32::from((x ^ 0x80) as i8)
    } else {
        i32::from(x)
    }
}

/// The requantized byte of a sum.
fn requantize(conv: &ConvSym, sum: i32, scale: f32, zero_point: i32) -> u8 {
    let (lo, hi) = if conv.input_signed() { (-128, 127) } else { (0, 255) };
    let v = (sum as f32 * scale).round_ties_even();
    let r = v.clamp((lo - zero_point) as f32, (hi - zero_point) as f32) as i32 + zero_point;
    r as u8
}

/// One test case of a convolution.
struct Case {
    input_channels: usize,
    output_channels: usize,
    kernel_size: usize,
    output_count: usize,
    direct: bool,
    per_channel_scale: bool,
    output_zero_point: i32,
}

/// The data of a case: the rows, their offsets, the filter `oc × ic × k`, the bias and the scale.
struct Data {
    rows: Vec<u8>,
    offsets: Vec<usize>,
    filter: Vec<i8>,
    bias: Vec<i32>,
    scale: Vec<f32>,
}

fn data(case: &Case, rng: &mut Lcg, row_len: usize, filter_len: usize, channels: usize) -> Data {
    let row_count = if case.direct { case.output_count } else { case.output_count + 3 };
    let rows = rng.bytes(row_count * row_len);
    let offsets = (0..case.output_count * case.kernel_size)
        .map(|_| (rng.next() as usize % row_count) * row_len)
        .collect();
    let filter = rng.bytes(filter_len).into_iter().map(|b| b as i8).collect();
    let bias = (0..channels).map(|_| (rng.next() % 40_001) as i32 - 20_000).collect();
    let scale = (0..channels).map(|_| 0.000_5 + (rng.next() % 1000) as f32 * 0.000_02).collect();
    Data { rows, offsets, filter, bias, scale }
}

/// The reference of a convolution, from the arithmetic of the kernel's instructions.
fn reference(conv: &ConvSym, case: &Case, d: &Data) -> Vec<u8> {
    let (ic, oc, ks) = (case.input_channels, case.output_channels, case.kernel_size);
    let sum = sum_of(conv.name());
    let mut out = vec![0u8; case.output_count * oc];
    for p in 0..case.output_count {
        for c in 0..oc {
            let mut acc = 0i32;
            for k in 0..ks {
                let row = if case.direct { p * ic } else { d.offsets[p * ks + k] };
                let product = |i: usize| {
                    activation(conv, d.rows[row + i]) * i32::from(d.filter[(c * ic + i) * ks + k])
                };
                acc = acc.wrapping_add(match sum {
                    Sum::Exact => (0..ic).map(product).sum(),
                    Sum::SaturatedPairs => (0..ic)
                        .step_by(2)
                        .map(|i| (product(i) + product(i + 1)).clamp(-32_768, 32_767))
                        .sum(),
                    Sum::WrappedChannelPairs => {
                        let full = ic / 16 * 16;
                        let pairs: i32 = (0..full)
                            .filter(|i| i % 16 < 8)
                            .map(|i| i32::from((product(i) + product(i + 8)) as i16))
                            .sum();
                        pairs + (full..ic).map(product).sum::<i32>()
                    }
                });
            }
            let scale = d.scale[if case.per_channel_scale { c } else { 0 }];
            out[p * oc + c] =
                requantize(conv, acc.wrapping_add(d.bias[c]), scale, case.output_zero_point);
        }
    }
    out
}

/// The reference of a depthwise convolution.
fn depthwise_reference(conv: &ConvSym, case: &Case, d: &Data) -> Vec<u8> {
    let (ch, ks) = (case.output_channels, case.kernel_size);
    let pairs = depthwise_pairs(conv.name(), ks, ch);
    let wrap = conv.name().starts_with("neon") || conv.name().starts_with("dot");
    let mut out = vec![0u8; case.output_count * ch];
    for p in 0..case.output_count {
        for c in 0..ch {
            let product = |k: usize| {
                activation(conv, d.rows[d.offsets[p * ks + k] + c])
                    * i32::from(d.filter[k * ch + c])
            };
            let acc: i32 = pairs
                .iter()
                .map(|group| {
                    let s: i32 = group.iter().map(|&k| product(k)).sum();
                    if wrap { i32::from(s as i16) } else { s }
                })
                .sum();
            let scale = d.scale[if case.per_channel_scale { c } else { 0 }];
            out[p * ch + c] =
                requantize(conv, acc.wrapping_add(d.bias[c]), scale, case.output_zero_point);
        }
    }
    out
}

/// Every kernel set of this CPU: each level's for both signs, and the signed ones on a core with narrow loads.
fn every_conv() -> Vec<ConvSym> {
    let mut out: Vec<ConvSym> = Vec::new();
    for kernel in QuantKernel::available() {
        for signed in [false, true] {
            let Some(conv) = ConvSym::new(kernel, signed) else { continue };
            if out.iter().any(|c| c.name() == conv.name()) {
                continue;
            }
            out.push(conv);
            if signed {
                out.push(conv.on_narrow_load_core(true));
            }
        }
    }
    out
}

fn zero_points(conv: &ConvSym) -> [i32; 4] {
    if conv.input_signed() { [-128, 0, 5, 127] } else { [0, 128, 3, 255] }
}

/// Runs a case of a convolution and compares it with the reference.
fn check_conv(conv: &ConvSym, case: &Case, rng: &mut Lcg) {
    let (ic, oc, ks) = (case.input_channels, case.output_channels, case.kernel_size);
    let d = data(case, rng, ic, oc * ic * ks, oc);
    let size = super::packed_filter_len(conv.dispatch, ic, oc, ks).unwrap();
    let mut packed = vec![0i8; size];
    pack_blocks(conv.dispatch, ic, oc, ks, &d.filter, &mut packed);
    let input = if case.direct {
        SymInput::Direct(&d.rows)
    } else {
        SymInput::Indirect { data: &d.rows, offsets: &d.offsets }
    };
    let params = params(case, input, &packed, &d);
    let mut out = vec![0u8; case.output_count * oc];
    conv.run(&params, &mut out).unwrap();
    let want = reference(conv, case, &d);
    assert!(
        out == want,
        "{} ic {ic} oc {oc} k {ks} outputs {} direct {} per-channel {} zero point {}:\n{:?}\n{:?}",
        conv.name(),
        case.output_count,
        case.direct,
        case.per_channel_scale,
        case.output_zero_point,
        out,
        want
    );
}

fn params<'a>(
    case: &Case,
    input: SymInput<'a>,
    filter: &'a [i8],
    d: &'a Data,
) -> ConvSymParams<'a> {
    ConvSymParams {
        input,
        filter,
        input_channels: case.input_channels,
        output_channels: case.output_channels,
        output_count: case.output_count,
        kernel_size: case.kernel_size,
        bias: &d.bias,
        scale: &d.scale,
        per_channel_scale: case.per_channel_scale,
        output_zero_point: case.output_zero_point,
    }
}

/// The channel counts of a kernel's alignment, small and large.
fn channel_counts(align: usize, list: &[usize]) -> Vec<usize> {
    list.iter().copied().filter(|n| n.is_multiple_of(align)).collect()
}

#[test]
fn every_kernel_with_indirect_input_gives_the_reference_bytes() {
    let mut rng = Lcg(1);
    for conv in every_conv() {
        let d = conv.dispatch;
        let mut n = 0usize;
        for ks in [1, 2, 3, 4, 9, 25] {
            for ic in channel_counts(d.input_channel_alignment, &[4, 8, 12, 16, 24, 32, 40, 64, 72])
            {
                for oc in
                    channel_counts(d.output_channel_alignment, &[4, 8, 16, 24, 32, 40, 48, 64, 80])
                {
                    n += 1;
                    if !runs(n, MIRI_STRIDE) {
                        continue;
                    }
                    let case = Case {
                        input_channels: ic,
                        output_channels: oc,
                        kernel_size: ks,
                        output_count: 1 + n % 7,
                        direct: false,
                        per_channel_scale: n.is_multiple_of(2),
                        output_zero_point: zero_points(&conv)[n % 4],
                    };
                    check_conv(&conv, &case, &mut rng);
                }
            }
        }
    }
}

#[test]
fn every_kernel_with_direct_input_gives_the_reference_bytes() {
    let mut rng = Lcg(2);
    for conv in every_conv() {
        let d = conv.dispatch;
        for (n, ic) in channel_counts(d.input_channel_alignment, &[4, 8, 16, 24, 64, 128])
            .into_iter()
            .enumerate()
        {
            for oc in channel_counts(d.output_channel_alignment, &[4, 8, 16, 24, 48, 64, 136]) {
                for outputs in 1..=7 {
                    if !runs(n * 7 + outputs, MIRI_STRIDE) {
                        continue;
                    }
                    let case = Case {
                        input_channels: ic,
                        output_channels: oc,
                        kernel_size: 1,
                        output_count: outputs,
                        direct: true,
                        per_channel_scale: (n + outputs) % 2 == 0,
                        output_zero_point: zero_points(&conv)[outputs % 4],
                    };
                    check_conv(&conv, &case, &mut rng);
                }
            }
        }
    }
}

#[test]
fn every_kernel_crosses_the_block_of_240_outputs() {
    let mut rng = Lcg(3);
    let mut n = 0usize;
    for conv in every_conv() {
        let d = conv.dispatch;
        let ic = d.input_channel_alignment.max(8);
        let oc = d.output_channel_alignment.max(d.filter_output_channel_pack);
        for (direct, ks) in [(true, 1), (false, 9)] {
            for zero_point in zero_points(&conv) {
                n += 1;
                if !runs(n - 1, MIRI_WIDE_STRIDE) {
                    continue;
                }
                let case = Case {
                    input_channels: ic,
                    output_channels: oc,
                    kernel_size: ks,
                    output_count: 251,
                    direct,
                    per_channel_scale: zero_point.unsigned_abs().is_multiple_of(2),
                    output_zero_point: zero_point,
                };
                check_conv(&conv, &case, &mut rng);
            }
        }
    }
}

/// Runs a case of a depthwise convolution and compares it with the reference. With `extreme`, every activation is the
/// one the kernel multiplies as -128 and every filter value is -128, so that each 16-bit pair is 32 768.
fn check_depthwise(conv: &ConvSym, case: &Case, rng: &mut Lcg, extreme: bool) {
    let (ch, ks) = (case.output_channels, case.kernel_size);
    let mut d = data(case, rng, ch, ch * ks, ch);
    if extreme {
        let byte =
            if conv.input_signed() || conv.fixup_input_zero_point(0) == 0 { 0x80 } else { 0 };
        d.rows.fill(byte);
        d.filter.fill(i8::MIN);
    }
    let input = SymInput::Indirect { data: &d.rows, offsets: &d.offsets };
    let params = params(case, input, &d.filter, &d);
    let mut out = vec![0u8; case.output_count * ch];
    conv.run_depthwise(&params, &mut out).unwrap();
    let want = depthwise_reference(conv, case, &d);
    assert!(
        out == want,
        "{} depthwise channels {ch} k {ks} outputs {} per-channel {} zero point {}:\n{:?}\n{:?}",
        conv.name(),
        case.output_count,
        case.per_channel_scale,
        case.output_zero_point,
        out,
        want
    );
}

#[test]
fn every_depthwise_kernel_gives_the_reference_bytes() {
    let mut rng = Lcg(4);
    for conv in every_conv() {
        let mut n = 0usize;
        for ks in [1, 2, 3, 4, 9, 25] {
            for ch in channel_counts(GROUP_ALIGN, &[8, 16, 24, 32, 48, 64, 72, 80, 128]) {
                for outputs in [1, 2, 3, 4, 5, 6, 7, 13] {
                    n += 1;
                    if !runs(n, MIRI_STRIDE) {
                        continue;
                    }
                    let case = Case {
                        input_channels: ch,
                        output_channels: ch,
                        kernel_size: ks,
                        output_count: outputs,
                        direct: false,
                        per_channel_scale: n.is_multiple_of(2),
                        output_zero_point: zero_points(&conv)[n % 4],
                    };
                    check_depthwise(&conv, &case, &mut rng, false);
                    check_depthwise(&conv, &case, &mut rng, n.is_multiple_of(5));
                }
            }
        }
    }
}

/// With the input zero point folded into the bias as the original's operator does, and filters small enough that no
/// 16-bit sum of any kernel saturates or wraps, every kernel gives the convolution of `x - zero point`.
#[test]
fn the_folded_input_zero_point_gives_the_convolution_of_the_centred_input() {
    let mut rng = Lcg(5);
    let mut n = 0usize;
    for conv in every_conv() {
        let d = conv.dispatch;
        let (ic, oc, ks, outputs) = (64, d.filter_output_channel_pack.max(16), 9, 5);
        for input_zero_point in zero_points(&conv) {
            n += 1;
            if !runs(n - 1, MIRI_WIDE_STRIDE) {
                continue;
            }
            let case = Case {
                input_channels: ic,
                output_channels: oc,
                kernel_size: ks,
                output_count: outputs,
                direct: false,
                per_channel_scale: true,
                output_zero_point: zero_points(&conv)[1],
            };
            let mut data = data(&case, &mut rng, ic, oc * ic * ks, oc);
            for w in &mut data.filter {
                *w /= 2;
            }
            let x = |b: u8| if conv.input_signed() { i32::from(b as i8) } else { i32::from(b) };
            let mut want = vec![0u8; outputs * oc];
            for p in 0..outputs {
                for c in 0..oc {
                    let mut acc = data.bias[c];
                    for k in 0..ks {
                        for i in 0..ic {
                            let v = x(data.rows[data.offsets[p * ks + k] + i]) - input_zero_point;
                            acc += v * i32::from(data.filter[(c * ic + i) * ks + k]);
                        }
                    }
                    want[p * oc + c] =
                        requantize(&conv, acc, data.scale[c], case.output_zero_point);
                }
            }
            let fixup = conv.fixup_input_zero_point(input_zero_point);
            for c in 0..oc {
                let sum: i32 =
                    data.filter[c * ic * ks..(c + 1) * ic * ks].iter().map(|&w| i32::from(w)).sum();
                data.bias[c] -= sum * fixup;
            }
            let mut packed = vec![0i8; super::packed_filter_len(d, ic, oc, ks).unwrap()];
            pack_blocks(d, ic, oc, ks, &data.filter, &mut packed);
            let input = SymInput::Indirect { data: &data.rows, offsets: &data.offsets };
            let mut out = vec![0u8; outputs * oc];
            conv.run(&params(&case, input, &packed, &data), &mut out).unwrap();
            assert_eq!(out, want, "{} input zero point {input_zero_point}", conv.name());
        }
    }
}

#[test]
fn each_level_takes_the_original_kernels_for_each_sign() {
    assert!(ConvSym::new(QuantKernel::scalar(), false).is_none());
    assert!(ConvSym::new(QuantKernel::scalar(), true).is_none());
    for kernel in QuantKernel::available() {
        let names = [false, true].map(|s| ConvSym::new(kernel, s).map(|c| c.name()));
        let want: [Option<&str>; 2] = match kernel.name() {
            _ if cfg!(all(miri, target_arch = "aarch64")) => [None, None],
            "neon" => [Some("neon-u8"), Some("neon-s8")],
            "dot" | "i8mm" => [Some("dot-u8"), Some("dot-s8")],
            "avx2" => [Some("avx2"), None],
            "avxvnni" => [Some("avxvnni"), None],
            "avx512core" => [Some("avx512core"), None],
            "avx512vnni" => [Some("avx512vnni"), None],
            "avxvnniint8" | "amx" => names,
            _ => [None, None],
        };
        assert_eq!(names, want, "{}", kernel.name());
    }
}

#[test]
fn the_packed_filter_follows_the_original_layout() {
    for conv in every_conv() {
        let d = conv.dispatch;
        let (ic, oc, ks) = (d.input_channel_alignment * 3, d.output_channel_alignment * 3, 2);
        let w: Vec<i8> = (0..oc * ic * ks).map(|i| (i % 251) as i8).collect();
        let mut packed = vec![0i8; super::packed_filter_len(d, ic, oc, ks).unwrap()];
        pack_blocks(d, ic, oc, ks, &w, &mut packed);
        let (icp, ocp) = (d.filter_input_channel_pack, d.filter_output_channel_pack);
        let icr = ic.div_ceil(icp) * icp;
        for (at, &got) in packed.iter().enumerate() {
            let block = at / (ocp * icr * ks);
            let rest = at % (ocp * icr * ks);
            let (k, rest) = (rest / (ocp * icr), rest % (ocp * icr));
            let (ib, rest) = (rest / (ocp * icp), rest % (ocp * icp));
            let (o, i) = (block * ocp + rest / icp, ib * icp + rest % icp);
            let want = if o < oc && i < ic { w[(o * ic + i) * ks + k] } else { 0 };
            assert_eq!(got, want, "{} at {at}", conv.name());
        }
    }
}

#[test]
fn the_pack_size_is_zero_where_the_original_packs_nothing() {
    for conv in every_conv() {
        let d = conv.dispatch;
        let ocp = d.filter_output_channel_pack;
        assert_eq!(conv.pack_size(GROUP_ALIGN * 2, 1, 1, 9), GROUP_ALIGN * 2 * 9);
        assert_eq!(conv.pack_size(GROUP_ALIGN + 1, 1, 1, 9), 0);
        assert_eq!(conv.pack_size(GROUP_ALIGN * 2, 2, 1, 9), 0);
        assert_eq!(conv.pack_size(1, 64, ocp * 2, 9), ocp * 2 * 64 * 9);
        assert_eq!(conv.pack_size(1, 64, ocp * 2 + d.output_channel_alignment / 2, 9), 0);
        assert_eq!(conv.pack_size(1, 64 + d.input_channel_alignment / 2, ocp, 9), 0);
        if ocp > d.output_channel_alignment {
            assert_eq!(conv.pack_size(1, 64, d.output_channel_alignment, 9), 0);
        }
        let small = conv.pack_size(1, 32, ocp, 9);
        let pointwise = conv.pack_size(1, 64, ocp, 1);
        if cfg!(target_arch = "aarch64") {
            assert_eq!((small, pointwise), (0, 0), "{}", conv.name());
        } else {
            assert_eq!((small, pointwise), (32 * ocp * 9, 64 * ocp), "{}", conv.name());
        }
        let mut packed = vec![0i8; 1];
        assert_eq!(
            conv.pack(GROUP_ALIGN + 1, 1, 1, 9, &[0; 900], &mut packed),
            Err(ConvSymError::Unsupported)
        );
        assert_eq!(
            conv.fixup_input_zero_point(10),
            if d.fixup_input_zero_point { -118 } else { 10 }
        );
    }
}

#[test]
fn the_pack_writes_the_depthwise_and_the_blocked_layouts_and_refuses_short_slices() {
    for conv in every_conv() {
        let d = conv.dispatch;
        // Depthwise: `groups × kernel` weights go kernel element by kernel element.
        let groups = GROUP_ALIGN * 2;
        let w: Vec<i8> = (0..groups * 9).map(|i| (i % 127) as i8).collect();
        let mut packed = vec![-1i8; groups * 9];
        assert_eq!(conv.pack(groups, 1, 1, 9, &w, &mut packed), Ok(()), "{}", conv.name());
        for (gc, k) in (0..groups).flat_map(|g| (0..9).map(move |k| (g, k))) {
            assert_eq!(packed[k * groups + gc], w[gc * 9 + k], "{}", conv.name());
        }
        let short = conv.pack(groups, 1, 1, 9, &w[1..], &mut packed);
        assert_eq!(short, Err(ConvSymError::ShortFilter));
        let small = conv.pack(groups, 1, 1, 9, &w, &mut packed[1..]);
        assert_eq!(small, Err(ConvSymError::ShortFilter));
        // A group of more than one output channel packs nothing.
        assert_eq!(conv.pack_size(groups, 1, 2, 9), 0);
        // The blocked layout, as `pack_blocks` writes it, for a shape every level packs.
        let (ic, oc, ks) = (64, d.filter_output_channel_pack * 2, 9);
        let w: Vec<i8> = (0..oc * ic * ks).map(|i| (i % 251) as i8).collect();
        let size = conv.pack_size(1, ic, oc, ks);
        let mut packed = vec![0i8; size];
        assert_eq!(conv.pack(1, ic, oc, ks, &w, &mut packed), Ok(()), "{}", conv.name());
        let mut want = vec![0i8; size];
        pack_blocks(d, ic, oc, ks, &w, &mut want);
        assert_eq!(packed, want, "{}", conv.name());
        let short = conv.pack(1, ic, oc, ks, &w[1..], &mut packed);
        assert_eq!(short, Err(ConvSymError::ShortFilter));
        // Fewer output channels than one pack.
        assert_eq!(conv.pack_size(1, ic, 1, ks), 0);
    }
}

#[test]
fn the_kernels_report_their_outputs_per_call_and_their_refusals() {
    for conv in every_conv() {
        let d = conv.dispatch;
        assert_eq!(conv.kernel_output_count(), d.kernel_output_count);
        assert_eq!(conv.depthwise_output_count(), d.depthwise_output_count);
    }
    let messages = [
        ConvSymError::Shape,
        ConvSymError::TooLarge,
        ConvSymError::ShortInput,
        ConvSymError::ShortFilter,
        ConvSymError::ShortBias,
        ConvSymError::ShortOutput,
        ConvSymError::Unsupported,
    ]
    .map(|e| e.to_string());
    assert_eq!(
        messages,
        [
            "the symmetric convolution's kernels do not take this shape",
            "the symmetric convolution's sizes do not fit the address space",
            "the symmetric convolution's input is shorter than its shape",
            "the symmetric convolution's filter is shorter than its shape",
            "the symmetric convolution's bias or scale is shorter than its channels",
            "the symmetric convolution's output is shorter than its shape",
            "the symmetric convolution packs no filter for this shape",
        ]
    );
}

#[test]
fn counts_of_zero_short_scales_and_offsets_and_misaligned_channels_are_refused() {
    let Some(conv) = every_conv().into_iter().next() else { return };
    let d = conv.dispatch;
    let (ic, oc) = (d.input_channel_alignment, d.output_channel_alignment);
    let filter = vec![0i8; super::packed_filter_len(d, ic, oc + 1, 1).unwrap()];
    let rows = vec![0u8; ic * 2];
    let bias = vec![0i32; oc + 1];
    let scale = vec![1.0f32; oc + 1];
    let base = ConvSymParams {
        input: SymInput::Direct(&rows),
        filter: &filter,
        input_channels: ic,
        output_channels: oc,
        output_count: 2,
        kernel_size: 1,
        bias: &bias,
        scale: &scale,
        per_channel_scale: true,
        output_zero_point: 0,
    };
    let mut out = vec![0u8; (oc + 1) * 2];
    assert_eq!(conv.run(&base, &mut out), Ok(()));
    for zero in [
        ConvSymParams { input_channels: 0, ..base },
        ConvSymParams { output_channels: 0, ..base },
        ConvSymParams { kernel_size: 0, ..base },
        ConvSymParams { output_channels: oc + 1, ..base },
    ] {
        assert_eq!(conv.run(&zero, &mut out), Err(ConvSymError::Shape));
    }
    let few_scales = ConvSymParams { scale: &scale[..oc - 1], ..base };
    assert_eq!(conv.run(&few_scales, &mut out), Err(ConvSymError::ShortBias));
    let offsets = [0];
    let few_rows =
        ConvSymParams { input: SymInput::Indirect { data: &rows, offsets: &offsets }, ..base };
    assert_eq!(conv.run(&few_rows, &mut out), Err(ConvSymError::ShortInput));
    // Depthwise: channels in and out differ, channels off the group alignment, a short filter.
    let offsets = [0, 0];
    let indirect = SymInput::Indirect { data: &rows, offsets: &offsets };
    let channels = GROUP_ALIGN;
    let depthwise = ConvSymParams {
        input: indirect,
        input_channels: channels,
        output_channels: channels,
        ..base
    };
    let mut wide = vec![0u8; channels * 4];
    let unequal = ConvSymParams { input_channels: channels * 2, ..depthwise };
    assert_eq!(conv.run_depthwise(&unequal, &mut wide), Err(ConvSymError::Shape));
    let odd =
        ConvSymParams { input_channels: channels + 1, output_channels: channels + 1, ..depthwise };
    assert_eq!(conv.run_depthwise(&odd, &mut wide), Err(ConvSymError::Shape));
    let short = ConvSymParams { filter: &filter[..channels - 1], ..depthwise };
    assert_eq!(conv.run_depthwise(&short, &mut wide), Err(ConvSymError::ShortFilter));
}

#[test]
fn a_short_slice_or_a_misaligned_shape_is_refused() {
    let Some(conv) = every_conv().into_iter().next() else { return };
    let d = conv.dispatch;
    let (ic, oc) = (d.input_channel_alignment, d.output_channel_alignment);
    let filter = vec![0i8; super::packed_filter_len(d, ic, oc, 2).unwrap()];
    let rows = vec![0u8; ic * 2];
    let bias = vec![0i32; oc];
    let scale = vec![1.0f32; oc];
    let base = ConvSymParams {
        input: SymInput::Direct(&rows),
        filter: &filter,
        input_channels: ic,
        output_channels: oc,
        output_count: 2,
        kernel_size: 1,
        bias: &bias,
        scale: &scale,
        per_channel_scale: true,
        output_zero_point: 0,
    };
    let mut out = vec![0u8; oc * 2];
    assert_eq!(conv.run(&base, &mut out), Ok(()));
    let mut out3 = vec![0u8; oc * 3];
    assert_eq!(
        conv.run(&ConvSymParams { output_count: 3, ..base }, &mut out3),
        Err(ConvSymError::ShortInput)
    );
    assert_eq!(
        conv.run(&ConvSymParams { kernel_size: 2, ..base }, &mut out),
        Err(ConvSymError::Shape)
    );
    assert_eq!(
        conv.run(&ConvSymParams { input_channels: ic + 1, ..base }, &mut out),
        Err(ConvSymError::Shape)
    );
    let short = &filter[..super::packed_filter_len(d, ic, oc, 1).unwrap() - 1];
    assert_eq!(
        conv.run(&ConvSymParams { filter: short, ..base }, &mut out),
        Err(ConvSymError::ShortFilter)
    );
    assert_eq!(
        conv.run(&ConvSymParams { bias: &bias[1..], ..base }, &mut out),
        Err(ConvSymError::ShortBias)
    );
    assert_eq!(conv.run(&base, &mut out[1..]), Err(ConvSymError::ShortOutput));
    let offsets = [0, ic + 1];
    let bad =
        ConvSymParams { input: SymInput::Indirect { data: &rows, offsets: &offsets }, ..base };
    assert_eq!(conv.run(&bad, &mut out), Err(ConvSymError::ShortInput));
    let depthwise = ConvSymParams { input_channels: oc, ..base };
    assert_eq!(conv.run_depthwise(&depthwise, &mut out), Err(ConvSymError::Shape));
}

#[test]
fn the_signed_kernels_take_the_narrow_load_kernel_on_such_a_core_by_themselves() {
    let current = crate::platform::cores::is_current_core_narrow_load();
    for kernel in QuantKernel::available() {
        for signed in [false, true] {
            let Some(conv) = ConvSym::new(kernel, signed) else { continue };
            // As the original, at each call the signed activations ask whether the current core has narrow loads.
            assert_eq!(conv.takes_narrow_load_kernel(), signed && current, "{}", conv.name());
            // A test forces either answer.
            assert_eq!(
                conv.on_narrow_load_core(true).takes_narrow_load_kernel(),
                signed,
                "{}",
                conv.name()
            );
            assert!(!conv.on_narrow_load_core(false).takes_narrow_load_kernel(), "{}", conv.name());
        }
    }
}
