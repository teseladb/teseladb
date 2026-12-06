//! The cases of `bench_sconv.cpp`: `MlasConv` of `f32` in two dimensions with the shapes of its captures, on the
//! calling thread (`SCONV_NCHW`, no pool) or with the bench's pool of four threads (`SCONV_NCHW_THREADED`), whose tasks
//! run in turn here ([`InTurn`]).
//!
//! `SCONV_NHWC_KLEIDIAI` has no case: it calls the original's glue to KleidiAI, a library the copy does not carry
//! (`import/runtime-files.tsv`), and the original skips it on a build without it.

use std::hint::black_box;

use teseladb_infer_math::conv::{Activation, Conv};
use teseladb_infer_math::platform::FloatKernel;

use super::{Body, Case, InTurn, Kernel, uniform};
use crate::client::text;

/// The arguments of a case, in the order of `ArgNamesForConv(2)`: rank, images, groups, input channels and filters per
/// group, the input's two axes, the kernel's two, the padding before and after each, the strides and the dilations.
pub(super) const CONV_ARGS: usize = 17;
pub(super) type ConvArgs = [usize; CONV_ARGS];

/// The threads of the pool of `SCONV_NCHW_THREADED` (`GetMlasThreadPoolForConvBenchmark`).
const CONV_THREADS: usize = 4;

/// `ResNet50` of `bench_sconv.cpp`.
const RESNET50: [ConvArgs; 23] = [
    [2, 1, 1, 3, 64, 224, 224, 7, 7, 3, 3, 3, 3, 2, 2, 1, 1],
    [2, 1, 1, 64, 64, 56, 56, 1, 1, 0, 0, 0, 0, 1, 1, 1, 1],
    [2, 1, 1, 64, 64, 56, 56, 3, 3, 1, 1, 1, 1, 1, 1, 1, 1],
    [2, 1, 1, 64, 256, 56, 56, 1, 1, 0, 0, 0, 0, 1, 1, 1, 1],
    [2, 1, 1, 256, 64, 56, 56, 1, 1, 0, 0, 0, 0, 1, 1, 1, 1],
    [2, 1, 1, 256, 128, 56, 56, 1, 1, 0, 0, 0, 0, 1, 1, 1, 1],
    [2, 1, 1, 128, 128, 56, 56, 3, 3, 1, 1, 1, 1, 2, 2, 1, 1],
    [2, 1, 1, 128, 512, 28, 28, 1, 1, 0, 0, 0, 0, 1, 1, 1, 1],
    [2, 1, 1, 256, 512, 56, 56, 1, 1, 0, 0, 0, 0, 2, 2, 1, 1],
    [2, 1, 1, 512, 128, 28, 28, 1, 1, 0, 0, 0, 0, 1, 1, 1, 1],
    [2, 1, 1, 128, 128, 28, 28, 3, 3, 1, 1, 1, 1, 1, 1, 1, 1],
    [2, 1, 1, 512, 256, 28, 28, 1, 1, 0, 0, 0, 0, 1, 1, 1, 1],
    [2, 1, 1, 256, 256, 28, 28, 3, 3, 1, 1, 1, 1, 2, 2, 1, 1],
    [2, 1, 1, 256, 1024, 14, 14, 1, 1, 0, 0, 0, 0, 1, 1, 1, 1],
    [2, 1, 1, 512, 1024, 28, 28, 1, 1, 0, 0, 0, 0, 2, 2, 1, 1],
    [2, 1, 1, 1024, 256, 14, 14, 1, 1, 0, 0, 0, 0, 1, 1, 1, 1],
    [2, 1, 1, 256, 256, 14, 14, 3, 3, 1, 1, 1, 1, 1, 1, 1, 1],
    [2, 1, 1, 1024, 512, 14, 14, 1, 1, 0, 0, 0, 0, 1, 1, 1, 1],
    [2, 1, 1, 512, 512, 14, 14, 3, 3, 1, 1, 1, 1, 2, 2, 1, 1],
    [2, 1, 1, 512, 2048, 7, 7, 1, 1, 0, 0, 0, 0, 1, 1, 1, 1],
    [2, 1, 1, 1024, 2048, 14, 14, 1, 1, 0, 0, 0, 0, 2, 2, 1, 1],
    [2, 1, 1, 2048, 512, 7, 7, 1, 1, 0, 0, 0, 0, 1, 1, 1, 1],
    [2, 1, 1, 512, 512, 7, 7, 3, 3, 1, 1, 1, 1, 1, 1, 1, 1],
];

/// `TeamsModel` of `bench_sconv.cpp`.
const TEAMS_MODEL: [ConvArgs; 17] = [
    [2, 1, 1, 40, 24, 24, 40, 3, 3, 1, 1, 1, 1, 1, 1, 1, 1],
    [2, 1, 1, 24, 24, 24, 40, 3, 3, 1, 1, 1, 1, 1, 1, 1, 1],
    [2, 1, 1, 4, 24, 96, 160, 3, 3, 0, 0, 1, 1, 2, 2, 1, 1],
    [2, 1, 1, 12, 72, 48, 80, 1, 1, 0, 0, 0, 0, 1, 1, 1, 1],
    [2, 1, 1, 12, 8, 48, 80, 3, 3, 1, 1, 1, 1, 1, 1, 1, 1],
    [2, 1, 24, 1, 1, 48, 80, 3, 3, 1, 1, 1, 1, 1, 1, 1, 1],
    [2, 1, 1, 8, 8, 48, 80, 3, 3, 1, 1, 1, 1, 1, 1, 1, 1],
    [2, 1, 72, 1, 1, 48, 80, 3, 3, 0, 0, 1, 1, 2, 2, 1, 1],
    [2, 1, 72, 1, 1, 24, 40, 3, 3, 1, 1, 1, 1, 2, 2, 1, 1],
    [2, 1, 1, 24, 12, 48, 80, 1, 1, 0, 0, 0, 0, 1, 1, 1, 1],
    [2, 1, 1, 12, 72, 24, 40, 1, 1, 0, 0, 0, 0, 1, 1, 1, 1],
    [2, 1, 1, 24, 144, 12, 20, 1, 1, 0, 0, 0, 0, 1, 1, 1, 1],
    [2, 1, 1, 12, 12, 48, 80, 1, 1, 0, 0, 0, 0, 1, 1, 1, 1],
    [2, 1, 1, 12, 72, 48, 80, 1, 1, 0, 0, 0, 0, 1, 1, 1, 1],
    [2, 1, 256, 1, 1, 378, 378, 3, 3, 1, 1, 1, 1, 1, 1, 1, 1],
    [2, 1, 512, 1, 1, 378, 378, 3, 3, 1, 1, 1, 1, 1, 1, 1, 1],
    [2, 1, 960, 1, 1, 378, 378, 3, 3, 1, 1, 1, 1, 1, 1, 1, 1],
];

/// `MobileClip` of `bench_sconv.cpp`.
const MOBILE_CLIP: [ConvArgs; 3] = [
    [2, 1, 64, 1, 2, 64, 64, 7, 7, 3, 3, 3, 3, 2, 2, 1, 1],
    [2, 1, 128, 1, 2, 32, 32, 7, 7, 3, 3, 3, 3, 2, 2, 1, 1],
    [2, 1, 256, 1, 2, 16, 16, 7, 7, 3, 3, 3, 3, 2, 2, 1, 1],
];

/// `KleidiAiNhwcComparison` of `bench_sconv.cpp`, whose `NchwBaseline` capture runs `MlasConv` itself.
const NHWC_COMPARISON: [ConvArgs; 4] = [
    [2, 1, 1, 64, 64, 56, 56, 3, 3, 1, 1, 1, 1, 1, 1, 1, 1],
    [2, 1, 1, 128, 128, 28, 28, 3, 3, 1, 1, 1, 1, 1, 1, 1, 1],
    [2, 1, 64, 1, 1, 56, 56, 3, 3, 1, 1, 1, 1, 1, 1, 1, 1],
    [2, 1, 72, 1, 1, 48, 80, 3, 3, 1, 1, 1, 1, 2, 2, 1, 1],
];

/// `General_Conv2d` of `bench_sconv.cpp`: every groups, channels and first input axis (`ArgsProduct` varies the last
/// argument fastest).
fn general_conv2d() -> Vec<ConvArgs> {
    let mut out = Vec::new();
    for groups in [1, 2] {
        for channels in [3, 12] {
            for height in [24, 72] {
                out.push([2, 1, groups, channels, 6, height, 36, 3, 3, 0, 0, 0, 0, 1, 1, 1, 1]);
            }
        }
    }
    out
}

/// The shape of a case.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ConvShape {
    pub(super) batch: usize,
    pub(super) groups: usize,
    pub(super) input_channels: usize,
    pub(super) filters: usize,
    pub(super) input: [usize; 2],
    pub(super) kernel: [usize; 2],
    pub(super) padding: [usize; 4],
    pub(super) strides: [usize; 2],
    pub(super) dilations: [usize; 2],
}

impl ConvShape {
    pub(super) fn of(a: ConvArgs) -> ConvShape {
        ConvShape {
            batch: a[1],
            groups: a[2],
            input_channels: a[3],
            filters: a[4],
            input: [a[5], a[6]],
            kernel: [a[7], a[8]],
            padding: [a[9], a[10], a[11], a[12]],
            strides: [a[13], a[14]],
            dilations: [a[15], a[16]],
        }
    }

    /// The extent of the kernel on axis `d` with its dilation.
    fn reach(self, d: usize) -> usize {
        1 + self.dilations[d] * (self.kernel[d] - 1)
    }

    /// The output's two axes, as `ParseConvBenchmarkArgs` computes them.
    pub(super) fn output(self) -> [usize; 2] {
        std::array::from_fn(|d| {
            (self.padding[d] + self.padding[d + 2] + self.input[d] - self.reach(d))
                / self.strides[d]
                + 1
        })
    }
}

/// The same convolution with its groups, channels and filters at most `most` and each input axis at most `most` or
/// the kernel's extent: for the scenario's tests.
#[cfg(test)]
pub(super) fn shrunk(args: ConvArgs, most: usize) -> ConvArgs {
    let shape = ConvShape::of(args);
    std::array::from_fn(|i| match i {
        2..=4 => args[i].min(most),
        5 | 6 => args[i].min(most).max(shape.reach(i - 5)),
        _ => args[i],
    })
}

/// The name of the arguments of a case (`ArgNamesForConv(2)`: the second value of an axis has no name).
fn args_name(a: &ConvArgs) -> String {
    format!(
        "Rank:{}/N:{}/G:{}/Cpg:{}/Fpg:{}/I:{}/{}/K:{}/{}/P:{}/{}/{}/{}/S:{}/{}/D:{}/{}",
        a[0],
        a[1],
        a[2],
        a[3],
        a[4],
        a[5],
        a[6],
        a[7],
        a[8],
        a[9],
        a[10],
        a[11],
        a[12],
        a[13],
        a[14],
        a[15],
        a[16]
    )
}

/// The cases of `bench_sconv.cpp`, in its order of registration.
pub(super) fn cases() -> Vec<Case> {
    let captures: [(&str, &str, Vec<ConvArgs>); 7] = [
        ("SCONV_NCHW", "ResNet50", RESNET50.to_vec()),
        ("SCONV_NCHW", "TeamsModel", TEAMS_MODEL.to_vec()),
        ("SCONV_NCHW_THREADED", "TeamsModel", TEAMS_MODEL.to_vec()),
        ("SCONV_NCHW", "MobileClip", MOBILE_CLIP.to_vec()),
        ("SCONV_NCHW_THREADED", "MobileClip", MOBILE_CLIP.to_vec()),
        ("SCONV_NCHW", "KleidiAiNhwcComparison_NchwBaseline", NHWC_COMPARISON.to_vec()),
        ("SCONV_NCHW", "2d", general_conv2d()),
    ];
    captures
        .into_iter()
        .flat_map(|(function, capture, shapes)| {
            let threaded = function.ends_with("_THREADED");
            shapes.into_iter().map(move |args| Case {
                name: format!("{function}/{capture}/{}/real_time", args_name(&args)),
                kernel: Kernel::Conv { args, threaded },
                m: 1,
                n: 1,
                k: 1,
                batch: 1,
                threads: if threaded { CONV_THREADS } else { 1 },
            })
        })
        .collect()
}

/// `SCONV_NCHW` and `SCONV_NCHW_THREADED`: the convolution prepared once (`MlasConvPrepare`), then run on the input
/// and filter of the bench's ranges, with no bias.
pub(super) fn body(case: &Case, args: ConvArgs, threaded: bool) -> Result<Body, String> {
    let s = ConvShape::of(args);
    let output_shape = s.output();
    let conv = Conv {
        batch: s.batch,
        groups: s.groups,
        input_channels: s.input_channels,
        filter_count: s.filters,
        input_shape: &s.input,
        kernel_shape: &s.kernel,
        dilations: &s.dilations,
        padding: &s.padding,
        strides: &s.strides,
        output_shape: &output_shape,
        activation: Activation::Identity,
        beta: 0.0,
    };
    let kernel = FloatKernel::detect();
    let plan =
        if threaded { conv.prepare_threaded(kernel, case.threads) } else { conv.prepare(kernel) }
            .map_err(text)?;
    let channels = s.groups * s.input_channels;
    let filters = s.groups * s.filters;
    let input = uniform(s.batch * channels * s.input[0] * s.input[1], 11, -2.0, 2.0);
    let filter = uniform(filters * s.input_channels * s.kernel[0] * s.kernel[1], 12, -1.0, 1.0);
    let mut output = vec![0.0f32; s.batch * filters * output_shape[0] * output_shape[1]];
    let pool = InTurn { threads: case.threads };
    Ok(Box::new(move || {
        if threaded {
            plan.run_threaded(&pool, &input, &filter, None, &mut output).map_err(text)?;
        } else {
            plan.run(&input, &filter, None, &mut output).map_err(text)?;
        }
        black_box(&output);
        Ok(())
    }))
}
