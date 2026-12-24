//! The error function and the gamma function, which the standard library does not have yet.
//!
//! The error function and the logarithm of the gamma function are translated from s_erf.c and e_lgamma_r.c:
//!
//! Copyright (C) 1993 by Sun Microsystems, Inc. All rights reserved. Developed at SunPro, a Sun Microsystems, Inc.
//! business. Permission to use, copy, modify, and distribute this software is freely granted, provided that this notice
//! is preserved.
//!
//! The gamma function is the approximation of Lanczos with the constants of tgamma.c, which are under the MIT licence.

use std::f64::consts::PI;

const ERX: f64 = 0.845_062_911_510_467_5;
const EFX8: f64 = 1.027_033_336_764_100_7;
const PP: [f64; 5] = [
    0.128_379_167_095_512_56,
    -0.325_042_107_247_001_5,
    -0.028_481_749_575_598_51,
    -0.005_770_270_296_489_442,
    -2.376_301_665_665_016_3e-5,
];
const QQ: [f64; 6] = [
    1.0,
    0.397_917_223_959_155_35,
    0.065_022_249_988_767_3,
    0.005_081_306_281_875_766,
    0.000_132_494_738_004_321_64,
    -3.960_228_278_775_368e-6,
];
const PA: [f64; 7] = [
    -0.002_362_118_560_752_659_4,
    0.414_856_118_683_748_33,
    -0.372_207_876_035_701_3,
    0.318_346_619_901_161_75,
    -0.110_894_694_282_396_68,
    0.035_478_304_325_618_236,
    -0.002_166_375_594_868_791,
];
const QA: [f64; 7] = [
    1.0,
    0.106_420_880_400_844_23,
    0.540_397_917_702_171,
    0.071_828_654_414_196_27,
    0.126_171_219_808_761_64,
    0.013_637_083_912_029_05,
    0.011_984_499_846_799_107,
];
const RA: [f64; 8] = [
    -0.009_864_944_034_847_148,
    -0.693_858_572_707_181_8,
    -10.558_626_225_323_291,
    -62.375_332_450_326_006,
    -162.396_669_462_573_47,
    -184.605_092_906_711_04,
    -81.287_435_506_306_6,
    -9.814_329_344_169_145,
];
const SA: [f64; 9] = [
    1.0,
    19.651_271_667_439_257,
    137.657_754_143_519_04,
    434.565_877_475_229_23,
    645.387_271_733_267_9,
    429.008_140_027_567_83,
    108.635_005_541_779_44,
    6.570_249_770_319_282,
    -0.060_424_415_214_858_1,
];
const RB: [f64; 7] = [
    -0.009_864_942_924_700_1,
    -0.799_283_237_680_523,
    -17.757_954_917_754_752,
    -160.636_384_855_821_92,
    -637.566_443_368_389_6,
    -1_025.095_131_611_077_2,
    -483.519_191_608_651_4,
];
const SB: [f64; 8] = [
    1.0,
    30.338_060_743_482_46,
    325.792_512_996_573_9,
    1_536.729_586_084_437,
    3_199.858_219_508_595_5,
    2_553.050_406_433_164_4,
    474.528_541_206_955_37,
    -22.440_952_446_585_82,
];

/// Where the gamma function is smallest, its logarithm there and the rest of that logarithm.
const TC: f64 = 1.461_632_144_968_362_2;
const TF: f64 = -0.121_486_290_535_849_61;
const TT: f64 = -3.638_676_997_039_505e-18;
const A_EVEN: [f64; 6] = [
    0.077_215_664_901_532_87,
    0.067_352_301_053_129_27,
    0.007_385_550_860_814_029,
    0.001_192_707_631_833_620_7,
    0.000_220_862_790_713_908_39,
    2.521_445_654_512_573_3e-5,
];
const A_ODD: [f64; 6] = [
    0.322_467_033_424_113_6,
    0.020_580_808_432_516_733,
    0.002_890_513_836_734_156_3,
    0.000_510_069_792_153_511_3,
    0.000_108_011_567_247_583_94,
    4.486_409_496_189_151_6e-5,
];
const T_0: [f64; 5] = [
    0.483_836_122_723_810_05,
    -0.032_788_541_075_985_965,
    0.006_100_538_702_462_913,
    -0.001_403_464_699_892_328_4,
    0.000_315_632_070_903_625_95,
];
const T_1: [f64; 5] = [
    -0.147_587_722_994_593_9,
    0.017_970_675_081_182_04,
    -0.003_684_520_167_811_382_6,
    0.000_881_081_882_437_654,
    -0.000_312_754_168_375_120_86,
];
const T_2: [f64; 5] = [
    0.064_624_940_239_133_39,
    -0.010_314_224_129_834_144,
    0.002_259_647_809_006_124_7,
    -0.000_538_595_305_356_740_5,
    0.000_335_529_192_635_519_1,
];
const U: [f64; 6] = [
    -0.077_215_664_901_532_87,
    0.632_827_064_025_093_4,
    1.454_922_501_372_347_7,
    0.977_717_527_963_372_7,
    0.228_963_728_064_692_45,
    0.013_381_091_853_678_766,
];
const V: [f64; 6] = [
    1.0,
    2.455_977_937_130_411_3,
    2.128_489_763_798_934,
    0.769_285_150_456_672_8,
    0.104_222_645_593_369_13,
    0.003_217_092_422_824_239,
];
const S: [f64; 7] = [
    -0.077_215_664_901_532_87,
    0.214_982_415_960_608_85,
    0.325_778_796_408_931,
    0.146_350_472_652_464_45,
    0.026_642_270_303_363_86,
    0.001_840_284_514_073_377_2,
    3.194_753_265_841_009e-5,
];
const R: [f64; 7] = [
    1.0,
    1.392_005_334_676_210_5,
    0.721_935_547_567_138_1,
    0.171_933_865_632_803_08,
    0.018_645_919_171_565_29,
    0.000_777_942_496_381_893_6,
    7.326_684_307_446_256e-6,
];
const W: [f64; 6] = [
    0.083_333_333_333_332_97,
    -0.002_777_777_777_287_755_4,
    0.000_793_650_558_643_019_6,
    -0.000_595_187_557_450_34,
    0.000_836_339_918_996_282_1,
    -0.001_630_929_340_965_752_7,
];
const W0: f64 = 0.418_938_533_204_672_7;

/// What the approximation of the gamma function adds to its argument.
const GMHALF: f64 = 5.524_680_040_776_73;
const SNUM: [f64; 13] = [
    23_531_376_880.410_76,
    42_919_803_642.649_1,
    35_711_959_237.355_67,
    17_921_034_426.037_21,
    6_039_542_586.352_028,
    1_439_720_407.311_721_6,
    248_874_557.862_054_17,
    31_426_415.585_400_194,
    2_876_370.628_935_372_5,
    186_056.265_395_223_48,
    8_071.672_002_365_816,
    210.824_277_751_579_36,
    2.506_628_274_631_000_2,
];
const SDEN: [f64; 13] = [
    0.0,
    39_916_800.0,
    120_543_840.0,
    150_917_976.0,
    105_258_076.0,
    45_995_730.0,
    13_339_535.0,
    2_637_558.0,
    357_423.0,
    32_670.0,
    1_925.0,
    66.0,
    1.0,
];

/// A polynomial, its constant first.
fn poly(x: f64, of: &[f64]) -> f64 {
    let (last, rest) = of.split_last().unwrap_or((&0.0, &[]));
    rest.iter().rev().fold(*last, |sum, c| c + x * sum)
}

/// `erfc` between 0.84375 and 28.
fn erfc_middle(x: f64) -> f64 {
    let x = x.abs();
    if x < 1.25 {
        let s = x - 1.0;
        return 1.0 - ERX - poly(s, &PA) / poly(s, &QA);
    }
    let s = 1.0 / (x * x);
    let ratio =
        if x < 1.0 / 0.35 { poly(s, &RA) / poly(s, &SA) } else { poly(s, &RB) / poly(s, &SB) };
    let z = f64::from_bits(x.to_bits() & 0xffff_ffff_0000_0000);
    (-z * z - 0.5625).exp() * ((z - x) * (z + x) + ratio).exp() / x
}

/// The error function.
pub fn erf(x: f64) -> f64 {
    let size = x.abs();
    if x.is_nan() || size >= 6.0 {
        return if x.is_nan() { x } else { x.signum() };
    }
    if size < 0.84375 {
        if size < 2f64.powi(-28) {
            return 0.125 * (8.0 * x + EFX8 * x);
        }
        let z = x * x;
        return x + x * (poly(z, &PP) / poly(z, &QQ));
    }
    x.signum() * (1.0 - erfc_middle(x))
}

/// One minus the error function.
pub fn erfc(x: f64) -> f64 {
    let size = x.abs();
    if x.is_nan() {
        return x;
    }
    if size < 0.84375 {
        if size < 2f64.powi(-56) {
            return 1.0 - x;
        }
        let z = x * x;
        let y = poly(z, &PP) / poly(z, &QQ);
        return if x < 0.25 { 1.0 - (x + x * y) } else { 0.5 - (x - 0.5 + x * y) };
    }
    let positive = if size < 28.0 { erfc_middle(x) } else { 0.0 };
    if x < 0.0 { 2.0 - positive } else { positive }
}

/// The sine of `x` times pi for a number not below zero.
fn sin_pi(x: f64) -> f64 {
    let x = x % 2.0;
    let quarter = ((x * 4.0) as i32 + 1) / 2;
    let rest = (x - f64::from(quarter) * 0.5) * PI;
    match quarter {
        1 => rest.cos(),
        2 => (-rest).sin(),
        3 => -rest.cos(),
        _ => rest.sin(),
    }
}

/// The gamma function. It is not a number for the integers below zero and infinite when it is too large.
pub fn gamma(x: f64) -> f64 {
    if x.is_nan() || x == f64::INFINITY {
        return x;
    }
    if x.abs() < 2f64.powi(-54) {
        return 1.0 / x;
    }
    if x == x.floor() {
        if x < 0.0 {
            return f64::NAN;
        }
        if x <= 23.0 {
            return (2..x as u32).fold(1.0, |all, n| all * f64::from(n));
        }
    }
    if x.abs() >= 184.0 {
        return if x < 0.0 { 0.0 } else { f64::INFINITY };
    }
    let size = x.abs();
    let mut y = size + GMHALF;
    // What was lost in the sum.
    let mut lost = if size > GMHALF { y - size - GMHALF } else { y - GMHALF - size };
    let mut z = size - 0.5;
    let sum = if size < 8.0 {
        poly(size, &SNUM) / poly(size, &SDEN)
    } else {
        let down = |of: &[f64]| of.iter().fold(0.0, |sum, c| sum / size + c);
        down(&SNUM) / down(&SDEN)
    };
    let mut r = sum * (-y).exp();
    if x < 0.0 {
        r = -PI / (sin_pi(size) * size * r);
        (lost, z) = (-lost, -z);
    }
    r += lost * (GMHALF + 0.5) * r / y;
    z = y.powf(0.5 * z);
    y = r * z * z;
    y
}

/// The natural logarithm of the gamma function without its sign.
pub fn ln_gamma(x: f64) -> f64 {
    if !x.is_finite() {
        return x * x;
    }
    let size = x.abs();
    if size < 2f64.powi(-70) {
        return -size.ln();
    }
    if x < 0.0 {
        let sine = sin_pi(size).abs();
        if sine == 0.0 {
            return f64::INFINITY;
        }
        return (PI / (sine * size)).ln() - ln_gamma_positive(size);
    }
    ln_gamma_positive(size)
}

fn ln_gamma_positive(x: f64) -> f64 {
    if x == 1.0 || x == 2.0 {
        return 0.0;
    }
    if x < 2.0 {
        return ln_gamma_small(x);
    }
    if x < 8.0 {
        let whole = x.floor();
        let y = x - whole;
        let r = 0.5 * y + y * poly(y, &S) / poly(y, &R);
        let product = (2..whole as i32).rev().fold(1.0, |z, n| z * (y + f64::from(n)));
        return if whole >= 3.0 { r + product.ln() } else { r };
    }
    if x < 2f64.powi(58) {
        let (t, z) = (x.ln(), 1.0 / x);
        return (x - 0.5) * (t - 1.0) + (W0 + z * poly(z * z, &W));
    }
    x * (x.ln() - 1.0)
}

/// Below two, from the value near its smallest point, near one or near two.
fn ln_gamma_small(x: f64) -> f64 {
    let (start, x) = if x <= 0.9 { (-x.ln(), x + 1.0) } else { (0.0, x) };
    if x >= 1.7316 {
        let y = 2.0 - x;
        let z = y * y;
        return start + (y * poly(z, &A_EVEN) + z * poly(z, &A_ODD) - 0.5 * y);
    }
    if x >= 1.23 {
        let y = x - TC;
        let (z, w) = (y * y, y * y * y);
        let rest = TT - w * (poly(w, &T_1) + y * poly(w, &T_2));
        return start + (TF + (z * poly(w, &T_0) - rest));
    }
    let y = x - 1.0;
    start + (-0.5 * y + y * poly(y, &U) / poly(y, &V))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The battery writes fifteen digits at most.
    fn near(value: f64, expected: f64) {
        assert!((value - expected).abs() <= expected.abs() * 5e-14, "{value} is not {expected}");
    }

    #[test]
    fn the_values_of_the_battery() {
        for (x, e, c) in [
            (-3.4, -0.999_998_478_006_64, 1.999_998_478_006_6),
            (-1.1, -0.880_205_069_574_08, 1.880_205_069_574_1),
            (0.45, 0.475_481_719_786_92, 0.524_518_280_213_08),
            (2.1, 0.997_020_533_343_67, 0.002_979_466_656_333),
            (-1.2e-9, -1.354_055_000_514_6e-9, 1.000_000_001_354_1),
        ] {
            near(erf(x), e);
            near(erfc(x), c);
        }
        assert_eq!((erf(f64::NEG_INFINITY), erfc(f64::INFINITY), erf(0.0)), (-1.0, 0.0, 0.0));
        near(erfc(3.4), 1.521_993_362_862_3e-6);
        for (x, g, l) in [
            (0.5, 1.772_453_850_905_5, 0.572_364_942_924_7),
            (4.0, 6.0, 1.791_759_469_228_1),
            (5.0, 24.0, 3.178_053_830_347_9),
        ] {
            near(gamma(x), g);
            near(ln_gamma(x), l);
        }
        near(ln_gamma(-1000.5), -5_914.437_701_116_9);
        near(ln_gamma(1000.0), 5_905.220_423_209_2);
        assert!(ln_gamma(0.0).is_infinite() && ln_gamma(-1.0).is_infinite());
        assert_eq!(gamma(23.0), 1.124_000_727_777_607_7e21);
    }

    #[test]
    fn the_pieces_meet() {
        // gamma(x + 1) = x gamma(x) across every range.
        for n in 1..800 {
            let x = f64::from(n) / 23.0;
            near(gamma(x + 1.0), x * gamma(x));
            assert!((ln_gamma(x + 1.0) - x.ln() - ln_gamma(x)).abs() < 1e-13 * x.max(1.0), "{x}");
        }
    }
}
