// Origin: 78502c3bf3707d5bed7054aed3c38fa2382821d04ebbde41d18a2af2e1f1dc37
//! The graphs of the original's attention cases that name its own domain (026 T289, FR-126, FR-128). The pinned
//! source has no generator script for them: each one is built here node for node from the pinned graph file
//! (`test/testdata/transform/fusion`), with its weights, as the original's `Model::Load` reads it.

use super::*;

/// `fusion/attention_past_unidir` of the original's test data, node for node.
pub(super) fn attention_past_unidir() -> (Graph, Vec<Weight<'static>>) {
    let mut b = Builder::named("attention_past_unidir");
    b.input("input_ids", sym(DataType::I64, &["batch_size", "seq_len"]));
    b.input("position_ids", sym(DataType::I64, &["batch_size", "seq_len"]));
    b.input("attention_mask", sym(DataType::F32, &["batch_size", "total_seq_len"]));
    b.input("past_0", sym(DataType::F32, &["2", "batch_size", "2", "past_seq_len", "2"]));
    b.weight("410", DataType::I64, &[3], i64s(&[0, 0, -1]));
    b.weight("3646", DataType::I64, &[1], i64s(&[-1]));
    b.weight("3647", DataType::I64, &[1], i64s(&[-1]));
    b.weight("3649", DataType::I64, &[1], i64s(&[-1]));
    b.weight("3650", DataType::I64, &[1], i64s(&[12]));
    b.weight("290", DataType::I64, &[4], i64s(&[0, 0, 2, -1]));
    b.weight("338", DataType::I64, &[4], i64s(&[0, 0, 2, -1]));
    b.weight("314", DataType::I64, &[4], i64s(&[0, 0, 2, -1]));
    b.weight("3654", DataType::I64, &[1], i64s(&[2]));
    b.weight("3655", DataType::I64, &[1], i64s(&[0]));
    b.weight("3656", DataType::I64, &[1], i64s(&[3]));
    b.f32_weight("3657", &[], &[-1.0e4]);
    b.weight("3658", DataType::I64, &[1], i64s(&[-1]));
    b.weight("3659", DataType::I64, &[1], i64s(&[4]));
    b.weight("3661", DataType::I64, &[1], i64s(&[-1]));
    b.weight("3662", DataType::I64, &[1], i64s(&[16]));
    b.weight("3663", DataType::I64, &[1], i64s(&[-1]));
    b.weight("3664", DataType::I64, &[1], i64s(&[4]));
    b.weight(
        "transformer.h.0.attn.bias_resize",
        DataType::U8,
        &[1, 1, 8, 8],
        vec![
            1, 0, 0, 0, 0, 0, 0, 0, 1, 1, 0, 0, 0, 0, 0, 0, 1, 1, 1, 0, 0, 0, 0, 0, 1, 1, 1, 1, 0,
            0, 0, 0, 1, 1, 1, 1, 1, 0, 0, 0, 1, 1, 1, 1, 1, 1, 0, 0, 1, 1, 1, 1, 1, 1, 1, 0, 1, 1,
            1, 1, 1, 1, 1, 1,
        ],
    );
    b.f32_weight(
        "transformer.h.0.attn.c_attn.bias_resize",
        &[12],
        &[
            0.48033914,
            -0.5254326,
            -0.42926455,
            -0.2059525,
            -0.1277338,
            -0.09542736,
            -0.35286078,
            -0.07646318,
            -0.045903143,
            -0.037528504,
            -0.0137644885,
            -0.18478283,
        ],
    );
    b.f32_weight(
        "transformer.h.0.attn.c_attn.weight_resize",
        &[4, 12],
        &[
            -0.4738484,
            -0.26136586,
            -0.09780374,
            -0.34988934,
            0.22432406,
            -0.042920556,
            0.41869533,
            0.17441125,
            -0.18825532,
            0.18357256,
            -0.58064836,
            -0.022514876,
            0.08742206,
            0.1473427,
            0.23870145,
            0.2884027,
            0.64908344,
            0.16965826,
            -0.06346885,
            0.40739733,
            -0.030709455,
            0.4110258,
            0.078968085,
            0.16783114,
            0.0038893644,
            0.06946629,
            0.3668052,
            -0.072610594,
            -0.14960581,
            0.020944256,
            -0.09378613,
            -0.13367423,
            0.06061395,
            0.22059144,
            -0.0351991,
            -0.18405692,
            0.2214996,
            -0.18843609,
            -0.014074507,
            0.42524403,
            0.24987127,
            -0.3139642,
            0.14036843,
            0.28541926,
            0.09709841,
            0.09935075,
            -0.012154421,
            0.25758165,
        ],
    );
    b.f32_weight(
        "transformer.h.0.attn.c_proj.bias_resize",
        &[4],
        &[0.15029159, -0.15426147, -0.14663069, -0.09912773],
    );
    b.f32_weight(
        "transformer.h.0.attn.c_proj.weight_resize",
        &[4, 4],
        &[
            0.31271818,
            -0.18741347,
            0.098024875,
            -0.03033928,
            -0.2441914,
            -0.19776976,
            -0.10981242,
            0.03465089,
            -0.4300631,
            0.15438755,
            0.05378212,
            -0.0095676575,
            0.041477125,
            -0.022861784,
            0.19028571,
            -0.0014934207,
        ],
    );
    b.f32_weight(
        "transformer.h.0.ln_1.bias_resize",
        &[4],
        &[-0.003677325, 0.027196737, -0.06404091, -0.0049628904],
    );
    b.f32_weight(
        "transformer.h.0.ln_1.weight_resize",
        &[4],
        &[0.22322033, 0.18195866, 0.15343246, 0.19168256],
    );
    b.f32_weight(
        "transformer.h.0.ln_2.bias_resize",
        &[4],
        &[0.04247827, 0.032626733, 0.0044880672, 0.015759379],
    );
    b.f32_weight(
        "transformer.h.0.ln_2.weight_resize",
        &[4],
        &[0.13096605, 0.20933688, 0.20659243, 1.2542268],
    );
    b.f32_weight(
        "transformer.h.0.mlp.c_fc.bias_resize",
        &[16],
        &[
            0.03961948,
            -0.08812532,
            -0.14024909,
            -0.033150904,
            -0.01605977,
            -0.0147047825,
            -0.19732018,
            0.12343803,
            -0.003439988,
            0.0073190243,
            -0.038716752,
            0.1870614,
            -0.068038024,
            -0.09193191,
            -0.07458716,
            -0.014410524,
        ],
    );
    b.f32_weight(
        "transformer.h.0.mlp.c_fc.weight_resize",
        &[4, 16],
        &[
            0.09420195,
            0.09824043,
            -0.032102212,
            0.067147315,
            -0.11544462,
            0.002601798,
            0.004777287,
            -0.13497317,
            -0.020366482,
            -0.04724137,
            0.15269932,
            0.09759153,
            -0.04553854,
            0.008376304,
            -0.0443807,
            0.07265908,
            -0.12645245,
            -0.06710183,
            0.030514386,
            -0.011940902,
            -0.046205122,
            -0.003122597,
            0.08560255,
            -0.08701846,
            -0.051691744,
            0.118724905,
            0.05870253,
            0.076632574,
            -0.048623163,
            -0.068385966,
            0.0478351,
            0.01738472,
            0.049611192,
            -0.037294436,
            -0.048338354,
            -0.0049954266,
            0.123120084,
            0.13786598,
            0.1650018,
            -0.010165284,
            -0.03187366,
            -0.100357994,
            0.05867383,
            -0.000572414,
            -0.07935756,
            -0.101102084,
            -0.083070315,
            -0.004505995,
            -0.011630606,
            0.15751988,
            0.25487122,
            -0.14827754,
            0.26784864,
            -0.17895824,
            -0.25707257,
            -0.09913184,
            -0.20690364,
            -0.10574491,
            -0.021644369,
            -0.03679305,
            0.23831676,
            0.27348986,
            -0.3158789,
            -0.24630892,
        ],
    );
    b.f32_weight(
        "transformer.h.0.mlp.c_proj.bias_resize",
        &[4],
        &[0.04502327, 0.032263055, -0.08854542, -0.008162474],
    );
    b.f32_weight(
        "transformer.h.0.mlp.c_proj.weight_resize",
        &[16, 4],
        &[
            -0.10660641,
            0.15278405,
            0.03310481,
            0.023700204,
            0.036397286,
            -0.059368346,
            0.084828384,
            -0.011294159,
            -0.07666593,
            0.008386842,
            -0.09474386,
            0.06704489,
            0.09239361,
            0.03167028,
            0.046798836,
            0.060812283,
            -0.03752035,
            0.06843158,
            0.0672589,
            -0.10048246,
            -0.10563356,
            0.025372984,
            0.03849645,
            -0.03381754,
            0.14420302,
            -0.025412591,
            0.03650458,
            -0.116917014,
            -0.07613208,
            0.064506054,
            0.038651288,
            -0.0841857,
            -0.12788413,
            -0.0063228626,
            0.04025699,
            -0.015634706,
            0.02017359,
            -0.13694195,
            -0.1139548,
            0.08059261,
            0.025209203,
            -0.02951205,
            0.070202455,
            -0.14624093,
            -0.026476737,
            0.11090184,
            0.121534,
            0.089687854,
            -0.018649785,
            -0.0050788657,
            -0.013320383,
            0.071739726,
            0.07502896,
            0.08377892,
            0.0438473,
            0.11949529,
            -0.020843485,
            -0.11320498,
            0.006057048,
            -0.05229599,
            -0.047212992,
            0.09728924,
            -0.026288299,
            -0.116405,
        ],
    );
    b.f32_weight(
        "transformer.wpe.weight_resize",
        &[8, 4],
        &[
            -0.01882072,
            -0.1974186,
            0.004026725,
            0.011346859,
            0.023959434,
            -0.053792033,
            -0.094878644,
            -0.012909378,
            0.0042160717,
            -0.084763914,
            0.05451493,
            -0.004668267,
            -0.00028336607,
            -0.073802635,
            0.10552647,
            0.0006516331,
            0.0076374277,
            -0.025090257,
            0.12695636,
            -0.0062536835,
            0.009602269,
            -0.03388517,
            0.13123271,
            -0.0038547362,
            0.0026787813,
            -0.020530066,
            0.11961327,
            -0.0029060536,
            0.0025307713,
            -0.0031787092,
            0.11741426,
            -0.0022430771,
        ],
    );
    b.f32_weight(
        "transformer.wte.weight_resize",
        &[20, 4],
        &[
            -0.11010301,
            -0.039266724,
            0.033107508,
            0.13382645,
            0.040340327,
            -0.048615035,
            0.046248693,
            -0.09900099,
            -0.12746179,
            0.047937956,
            0.18410145,
            -0.08931495,
            -0.09271405,
            -0.305332,
            0.21120381,
            -0.04194934,
            -0.05063773,
            -0.11109029,
            0.1057948,
            -0.100095615,
            0.011226525,
            -0.1511064,
            0.19035979,
            0.012968189,
            -0.083867446,
            0.031879574,
            0.06838713,
            -0.15410665,
            -0.12996386,
            -0.2115079,
            0.13152497,
            0.08767039,
            -0.079741806,
            -0.12479907,
            0.056255974,
            0.08003703,
            -0.040132973,
            0.052311186,
            0.122148275,
            -0.059319112,
            -0.039673608,
            -0.10401103,
            0.10352227,
            -0.15537524,
            0.01149669,
            -0.0029490476,
            0.032314133,
            0.05518324,
            0.061386205,
            -0.014965321,
            0.05657467,
            -0.08933078,
            0.04664114,
            -0.01130235,
            0.028327782,
            0.046350785,
            -0.032830767,
            -0.13524216,
            0.039317977,
            0.17516734,
            -0.0654567,
            -0.014818025,
            0.06285013,
            -0.034492522,
            -0.10872964,
            -0.15666676,
            0.09924976,
            0.1326873,
            -0.07616974,
            -0.082126535,
            0.13129173,
            0.035684172,
            -0.09134071,
            -0.029743716,
            0.16860081,
            0.11671097,
            -0.11315987,
            -0.04349894,
            0.092239045,
            -0.07529479,
        ],
    );
    b.weight("191", DataType::I64, &[], i64s(&[1]));
    b.weight("199", DataType::I64, &[], i64s(&[0]));
    b.f32_weight("214", &[], &[1.0]);
    b.f32_weight("216", &[], &[-1.0e4]);
    b.f32_weight("221", &[], &[0.0]);
    b.weight("243", DataType::I64, &[], i64s(&[0]));
    b.weight("246", DataType::I64, &[], i64s(&[1]));
    b.weight("249", DataType::I64, &[1], i64s(&[0]));
    b.weight("250", DataType::I64, &[1], i64s(&[-1]));
    b.weight("251", DataType::I64, &[1], i64s(&[9223372036854775807]));
    b.weight("454", DataType::I64, &[], i64s(&[1]));
    b.weight("459", DataType::I64, &[1], i64s(&[9223372036854775807]));
    b.weight("491", DataType::I64, &[], i64s(&[1]));
    b.weight("488", DataType::I64, &[], i64s(&[0]));
    b.weight("451", DataType::I64, &[], i64s(&[0]));
    b.weight("457", DataType::I64, &[1], i64s(&[0]));
    b.weight("421", DataType::I64, &[1], i64s(&[9223372036854775807]));
    b.weight("420", DataType::I64, &[1], i64s(&[-1]));
    b.weight("458", DataType::I64, &[1], i64s(&[-1]));
    b.weight("341", DataType::I64, &[], i64s(&[0]));
    b.weight("344", DataType::I64, &[], i64s(&[1]));
    b.weight("356", DataType::I64, &[1], i64s(&[0]));
    b.weight("357", DataType::I64, &[1], i64s(&[-2]));
    b.weight("358", DataType::I64, &[1], i64s(&[-1]));
    b.weight("362", DataType::I64, &[1], i64s(&[0]));
    b.weight("363", DataType::I64, &[1], i64s(&[-1]));
    b.weight("364", DataType::I64, &[1], i64s(&[9223372036854775807]));
    b.weight("372", DataType::I64, &[1], i64s(&[1]));
    b.weight("379", DataType::I64, &[1], i64s(&[1]));
    b.weight("196", DataType::I64, &[2], i64s(&[-1, 0]));
    b.f32_weight("353", &[], &[std::f32::consts::SQRT_2]);
    b.weight("413", DataType::I64, &[], i64s(&[0]));
    b.weight("416", DataType::I64, &[], i64s(&[1]));
    b.weight("419", DataType::I64, &[1], i64s(&[0]));
    b.weight("496", DataType::I64, &[1], i64s(&[9223372036854775807]));
    b.weight("495", DataType::I64, &[1], i64s(&[-1]));
    b.weight("494", DataType::I64, &[1], i64s(&[0]));
    let n = b.node_in("", 11, "Gather_135", "Gather", &["past_0", "341"], &["342"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Transpose_136", "Transpose", &["342"], &["343"]);
    b.attribute(n, "perm", AttrValue::Ints(vec![0, 1, 3, 2]));
    b.node_in("", 11, "Shape_3", "Shape", &["input_ids"], &["190"]);
    let n = b.node_in("", 11, "Gather_5", "Gather", &["190", "191"], &["192"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_12", "Unsqueeze", &["192"], &["203"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_13", "Concat", &["3646", "203"], &["204"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_14", "Reshape", &["position_ids", "204"], &["205"]);
    let n = b.node_in(
        "",
        11,
        "Gather_26",
        "Gather",
        &["transformer.wpe.weight_resize", "205"],
        &["219"],
    );
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_8", "Reshape", &["input_ids", "196"], &["197"]);
    let n = b.node_in(
        "",
        11,
        "Gather_25",
        "Gather",
        &["transformer.wte.weight_resize", "197"],
        &["218"],
    );
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Add_27", "Add", &["218", "219"], &["220"]);
    b.node_in("", 11, "Add_29", "Add", &["220", "221"], &["222"]);
    b.node_in("", 11, "Shape_50", "Shape", &["241"], &["245"]);
    let n = b.node_in("", 11, "Gather_52", "Gather", &["245", "246"], &["247"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_64", "Unsqueeze", &["247"], &["262"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Gather_49", "Gather", &["245", "243"], &["244"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_63", "Unsqueeze", &["244"], &["261"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_65", "Concat", &["261", "262", "3650"], &["264"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Slice_57", "Slice", &["245", "250", "251", "249"], &["252"]);
    let n = b.node_in("", 11, "Squeeze_58", "Squeeze", &["252"], &["253"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Unsqueeze_59", "Unsqueeze", &["253"], &["256"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_60", "Concat", &["3649", "256"], &["257"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_61", "Reshape", &["241", "257"], &["258"]);
    let n = b.node_in(
        "",
        11,
        "Gemm_62",
        "Gemm",
        &[
            "258",
            "transformer.h.0.attn.c_attn.weight_resize",
            "transformer.h.0.attn.c_attn.bias_resize",
        ],
        &["259"],
    );
    b.attribute(n, "alpha", AttrValue::Float(1.0));
    b.attribute(n, "beta", AttrValue::Float(1.0));
    b.attribute(n, "transA", AttrValue::Int(0));
    b.attribute(n, "transB", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_66", "Reshape", &["259", "264"], &["265"]);
    let n = b.node_in("", 11, "Split_67", "Split", &["265"], &["query.1", "key.1", "value.1"]);
    b.attribute(n, "axis", AttrValue::Int(2));
    b.attribute(n, "split", AttrValue::Ints(vec![4, 4, 4]));
    b.node_in("", 11, "Reshape_110", "Reshape", &["key.1", "314"], &["315"]);
    let n = b.node_in("", 11, "Transpose_111", "Transpose", &["315"], &["316"]);
    b.attribute(n, "perm", AttrValue::Ints(vec![0, 2, 3, 1]));
    let n = b.node_in("", 11, "Concat_139", "Concat", &["343", "316"], &["346"]);
    b.attribute(n, "axis", AttrValue::Int(-1));
    b.node_in("", 11, "Reshape_88", "Reshape", &["query.1", "290"], &["291"]);
    let n = b.node_in("", 11, "Transpose_89", "Transpose", &["291"], &["292"]);
    b.attribute(n, "perm", AttrValue::Ints(vec![0, 2, 1, 3]));
    b.node_in("", 11, "MatMul_145", "MatMul", &["292", "346"], &["352"]);
    b.node_in("", 11, "Div_147", "Div", &["352", "353"], &["354"]);
    b.node_in("", 11, "Shape_154", "Shape", &["354"], &["361"]);
    b.node_in("", 11, "Slice_158", "Slice", &["361", "363", "364", "362"], &["365"]);
    let n = b.node_in("", 11, "Squeeze_159", "Squeeze", &["365"], &["366"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Unsqueeze_165", "Unsqueeze", &["366"], &["377"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in("", 11, "Slice_152", "Slice", &["361", "357", "358", "356"], &["359"]);
    let n = b.node_in("", 11, "Squeeze_153", "Squeeze", &["359"], &["360"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in("", 11, "Sub_160", "Sub", &["366", "360"], &["367"]);
    let n = b.node_in("", 11, "Unsqueeze_161", "Unsqueeze", &["367"], &["369"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in(
        "",
        11,
        "Slice_164",
        "Slice",
        &["transformer.h.0.attn.bias_resize", "369", "377", "3654", "372"],
        &["373"],
    );
    b.node_in("", 11, "Slice_167", "Slice", &["373", "3655", "377", "3656", "379"], &["380"]);
    let n = b.node_in("", 11, "Cast_168", "Cast", &["380"], &["381"]);
    b.attribute(n, "to", AttrValue::Int(9));
    b.node_in("", 11, "Where_169", "Where", &["381", "354", "3657"], &["383"]);
    b.node_in("", 11, "Shape_9", "Shape", &["197"], &["198"]);
    let n = b.node_in("", 11, "Gather_11", "Gather", &["198", "199"], &["200"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_15", "Unsqueeze", &["200"], &["207"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_16", "Concat", &["207", "3647"], &["209"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_17", "Reshape", &["attention_mask", "209"], &["210"]);
    let n = b.node_in("", 11, "Unsqueeze_18", "Unsqueeze", &["210"], &["211"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![1]));
    let n = b.node_in("", 11, "Unsqueeze_19", "Unsqueeze", &["211"], &["212"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![2]));
    b.node_in("", 11, "Sub_22", "Sub", &["214", "212"], &["215"]);
    b.node_in("", 11, "Mul_24", "Mul", &["215", "216"], &["217"]);
    b.node_in("", 11, "Add_170", "Add", &["383", "217"], &["384"]);
    let n = b.node_in("", 11, "Softmax_171", "Softmax", &["384"], &["385"]);
    b.attribute(n, "axis", AttrValue::Int(3));
    let n = b.node_in("", 11, "Gather_138", "Gather", &["past_0", "344"], &["345"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_132", "Reshape", &["value.1", "338"], &["339"]);
    let n = b.node_in("", 11, "Transpose_133", "Transpose", &["339"], &["340"]);
    b.attribute(n, "perm", AttrValue::Ints(vec![0, 2, 1, 3]));
    let n = b.node_in("", 11, "Concat_140", "Concat", &["345", "340"], &["347"]);
    b.attribute(n, "axis", AttrValue::Int(-2));
    b.node_in("", 11, "MatMul_172", "MatMul", &["385", "347"], &["386"]);
    let n = b.node_in("", 11, "Transpose_173", "Transpose", &["386"], &["387"]);
    b.attribute(n, "perm", AttrValue::Ints(vec![0, 2, 1, 3]));
    b.node_in("", 11, "Reshape_197", "Reshape", &["387", "410"], &["411"]);
    b.node_in("", 11, "Shape_201", "Shape", &["411"], &["415"]);
    let n = b.node_in("", 11, "Gather_203", "Gather", &["415", "416"], &["417"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_215", "Unsqueeze", &["417"], &["432"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Gather_200", "Gather", &["415", "413"], &["414"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_214", "Unsqueeze", &["414"], &["431"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_216", "Concat", &["431", "432", "3659"], &["434"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Slice_208", "Slice", &["415", "420", "421", "419"], &["422"]);
    let n = b.node_in("", 11, "Squeeze_209", "Squeeze", &["422"], &["423"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Unsqueeze_210", "Unsqueeze", &["423"], &["426"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_211", "Concat", &["3658", "426"], &["427"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_212", "Reshape", &["411", "427"], &["428"]);
    let n = b.node_in(
        "",
        11,
        "Gemm_213",
        "Gemm",
        &[
            "428",
            "transformer.h.0.attn.c_proj.weight_resize",
            "transformer.h.0.attn.c_proj.bias_resize",
        ],
        &["429"],
    );
    b.attribute(n, "alpha", AttrValue::Float(1.0));
    b.attribute(n, "beta", AttrValue::Float(1.0));
    b.attribute(n, "transA", AttrValue::Int(0));
    b.attribute(n, "transB", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_217", "Reshape", &["429", "434"], &["435"]);
    b.node_in("", 11, "Add_218", "Add", &["222", "435"], &["436"]);
    b.node_in("", 11, "Shape_233", "Shape", &["449"], &["453"]);
    let n = b.node_in("", 11, "Gather_235", "Gather", &["453", "454"], &["455"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_247", "Unsqueeze", &["455"], &["470"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Gather_232", "Gather", &["453", "451"], &["452"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_246", "Unsqueeze", &["452"], &["469"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_248", "Concat", &["469", "470", "3662"], &["472"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Slice_240", "Slice", &["453", "458", "459", "457"], &["460"]);
    let n = b.node_in("", 11, "Squeeze_241", "Squeeze", &["460"], &["461"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Unsqueeze_242", "Unsqueeze", &["461"], &["464"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_243", "Concat", &["3661", "464"], &["465"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_244", "Reshape", &["449", "465"], &["466"]);
    let n = b.node_in(
        "",
        11,
        "Gemm_245",
        "Gemm",
        &["466", "transformer.h.0.mlp.c_fc.weight_resize", "transformer.h.0.mlp.c_fc.bias_resize"],
        &["467"],
    );
    b.attribute(n, "alpha", AttrValue::Float(1.0));
    b.attribute(n, "beta", AttrValue::Float(1.0));
    b.attribute(n, "transA", AttrValue::Int(0));
    b.attribute(n, "transB", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_249", "Reshape", &["467", "472"], &["473"]);
    b.node_in("", 11, "Shape_266", "Shape", &["486"], &["490"]);
    let n = b.node_in("", 11, "Gather_268", "Gather", &["490", "491"], &["492"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_280", "Unsqueeze", &["492"], &["507"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Gather_265", "Gather", &["490", "488"], &["489"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_279", "Unsqueeze", &["489"], &["506"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_281", "Concat", &["506", "507", "3664"], &["509"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Slice_273", "Slice", &["490", "495", "496", "494"], &["497"]);
    let n = b.node_in("", 11, "Squeeze_274", "Squeeze", &["497"], &["498"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Unsqueeze_275", "Unsqueeze", &["498"], &["501"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_276", "Concat", &["3663", "501"], &["502"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_277", "Reshape", &["486", "502"], &["503"]);
    let n = b.node_in(
        "",
        11,
        "Gemm_278",
        "Gemm",
        &[
            "503",
            "transformer.h.0.mlp.c_proj.weight_resize",
            "transformer.h.0.mlp.c_proj.bias_resize",
        ],
        &["504"],
    );
    b.attribute(n, "alpha", AttrValue::Float(1.0));
    b.attribute(n, "beta", AttrValue::Float(1.0));
    b.attribute(n, "transA", AttrValue::Int(0));
    b.attribute(n, "transB", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_282", "Reshape", &["504", "509"], &["510"]);
    b.node_in("", 11, "Add_283", "Add", &["436", "510"], &["511"]);
    let n = b.node_in("", 11, "Unsqueeze_143", "Unsqueeze", &["347"], &["350"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Transpose_141", "Transpose", &["346"], &["348"]);
    b.attribute(n, "perm", AttrValue::Ints(vec![0, 1, 3, 2]));
    let n = b.node_in("", 11, "Unsqueeze_142", "Unsqueeze", &["348"], &["349"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_144", "Concat", &["349", "350"], &["present_0"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in(
        "",
        11,
        "",
        "LayerNormalization",
        &["222", "transformer.h.0.ln_1.weight_resize", "transformer.h.0.ln_1.bias_resize"],
        &["241"],
    );
    b.attribute(n, "epsilon", AttrValue::Float(1.0e-5));
    let n = b.node_in(
        "",
        11,
        "",
        "LayerNormalization",
        &["436", "transformer.h.0.ln_2.weight_resize", "transformer.h.0.ln_2.bias_resize"],
        &["449"],
    );
    b.attribute(n, "epsilon", AttrValue::Float(1.0e-5));
    b.node_in(CONTRIB, 1, "FastGelu_1", "FastGelu", &["473"], &["486"]);
    b.output("present_0");
    b.output("511");
    infer(sorted(b), 11)
}
/// `fusion/attention_past_no_unidir` of the original's test data, node for node.
pub(super) fn attention_past_no_unidir() -> (Graph, Vec<Weight<'static>>) {
    let mut b = Builder::named("attention_past_no_unidir");
    b.input("input_ids", sym(DataType::I64, &["batch_size", "seq_len"]));
    b.input("position_ids", sym(DataType::I64, &["batch_size", "seq_len"]));
    b.input("attention_mask", sym(DataType::F32, &["batch_size", "total_seq_len"]));
    b.input("past_0", sym(DataType::F32, &["2", "batch_size", "2", "past_seq_len", "2"]));
    b.weight("410", DataType::I64, &[3], i64s(&[0, 0, -1]));
    b.weight("3646", DataType::I64, &[1], i64s(&[-1]));
    b.weight("3647", DataType::I64, &[1], i64s(&[-1]));
    b.weight("3649", DataType::I64, &[1], i64s(&[-1]));
    b.weight("3650", DataType::I64, &[1], i64s(&[12]));
    b.weight("290", DataType::I64, &[4], i64s(&[0, 0, 2, -1]));
    b.weight("338", DataType::I64, &[4], i64s(&[0, 0, 2, -1]));
    b.weight("314", DataType::I64, &[4], i64s(&[0, 0, 2, -1]));
    b.weight("3654", DataType::I64, &[1], i64s(&[2]));
    b.weight("3655", DataType::I64, &[1], i64s(&[0]));
    b.weight("3656", DataType::I64, &[1], i64s(&[3]));
    b.f32_weight("3657", &[], &[-1.0e4]);
    b.weight("3658", DataType::I64, &[1], i64s(&[-1]));
    b.weight("3659", DataType::I64, &[1], i64s(&[4]));
    b.weight("3661", DataType::I64, &[1], i64s(&[-1]));
    b.weight("3662", DataType::I64, &[1], i64s(&[16]));
    b.weight("3663", DataType::I64, &[1], i64s(&[-1]));
    b.weight("3664", DataType::I64, &[1], i64s(&[4]));
    b.weight(
        "transformer.h.0.attn.bias_resize",
        DataType::U8,
        &[1, 1, 8, 8],
        vec![
            1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
            1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
            1, 1, 1, 1, 1, 1,
        ],
    );
    b.f32_weight(
        "transformer.h.0.attn.c_attn.bias_resize",
        &[12],
        &[
            0.48033914,
            -0.5254326,
            -0.42926455,
            -0.2059525,
            -0.1277338,
            -0.09542736,
            -0.35286078,
            -0.07646318,
            -0.045903143,
            -0.037528504,
            -0.0137644885,
            -0.18478283,
        ],
    );
    b.f32_weight(
        "transformer.h.0.attn.c_attn.weight_resize",
        &[4, 12],
        &[
            -0.4738484,
            -0.26136586,
            -0.09780374,
            -0.34988934,
            0.22432406,
            -0.042920556,
            0.41869533,
            0.17441125,
            -0.18825532,
            0.18357256,
            -0.58064836,
            -0.022514876,
            0.08742206,
            0.1473427,
            0.23870145,
            0.2884027,
            0.64908344,
            0.16965826,
            -0.06346885,
            0.40739733,
            -0.030709455,
            0.4110258,
            0.078968085,
            0.16783114,
            0.0038893644,
            0.06946629,
            0.3668052,
            -0.072610594,
            -0.14960581,
            0.020944256,
            -0.09378613,
            -0.13367423,
            0.06061395,
            0.22059144,
            -0.0351991,
            -0.18405692,
            0.2214996,
            -0.18843609,
            -0.014074507,
            0.42524403,
            0.24987127,
            -0.3139642,
            0.14036843,
            0.28541926,
            0.09709841,
            0.09935075,
            -0.012154421,
            0.25758165,
        ],
    );
    b.f32_weight(
        "transformer.h.0.attn.c_proj.bias_resize",
        &[4],
        &[0.15029159, -0.15426147, -0.14663069, -0.09912773],
    );
    b.f32_weight(
        "transformer.h.0.attn.c_proj.weight_resize",
        &[4, 4],
        &[
            0.31271818,
            -0.18741347,
            0.098024875,
            -0.03033928,
            -0.2441914,
            -0.19776976,
            -0.10981242,
            0.03465089,
            -0.4300631,
            0.15438755,
            0.05378212,
            -0.0095676575,
            0.041477125,
            -0.022861784,
            0.19028571,
            -0.0014934207,
        ],
    );
    b.f32_weight(
        "transformer.h.0.ln_1.bias_resize",
        &[4],
        &[-0.003677325, 0.027196737, -0.06404091, -0.0049628904],
    );
    b.f32_weight(
        "transformer.h.0.ln_1.weight_resize",
        &[4],
        &[0.22322033, 0.18195866, 0.15343246, 0.19168256],
    );
    b.f32_weight(
        "transformer.h.0.ln_2.bias_resize",
        &[4],
        &[0.04247827, 0.032626733, 0.0044880672, 0.015759379],
    );
    b.f32_weight(
        "transformer.h.0.ln_2.weight_resize",
        &[4],
        &[0.13096605, 0.20933688, 0.20659243, 1.2542268],
    );
    b.f32_weight(
        "transformer.h.0.mlp.c_fc.bias_resize",
        &[16],
        &[
            0.03961948,
            -0.08812532,
            -0.14024909,
            -0.033150904,
            -0.01605977,
            -0.0147047825,
            -0.19732018,
            0.12343803,
            -0.003439988,
            0.0073190243,
            -0.038716752,
            0.1870614,
            -0.068038024,
            -0.09193191,
            -0.07458716,
            -0.014410524,
        ],
    );
    b.f32_weight(
        "transformer.h.0.mlp.c_fc.weight_resize",
        &[4, 16],
        &[
            0.09420195,
            0.09824043,
            -0.032102212,
            0.067147315,
            -0.11544462,
            0.002601798,
            0.004777287,
            -0.13497317,
            -0.020366482,
            -0.04724137,
            0.15269932,
            0.09759153,
            -0.04553854,
            0.008376304,
            -0.0443807,
            0.07265908,
            -0.12645245,
            -0.06710183,
            0.030514386,
            -0.011940902,
            -0.046205122,
            -0.003122597,
            0.08560255,
            -0.08701846,
            -0.051691744,
            0.118724905,
            0.05870253,
            0.076632574,
            -0.048623163,
            -0.068385966,
            0.0478351,
            0.01738472,
            0.049611192,
            -0.037294436,
            -0.048338354,
            -0.0049954266,
            0.123120084,
            0.13786598,
            0.1650018,
            -0.010165284,
            -0.03187366,
            -0.100357994,
            0.05867383,
            -0.000572414,
            -0.07935756,
            -0.101102084,
            -0.083070315,
            -0.004505995,
            -0.011630606,
            0.15751988,
            0.25487122,
            -0.14827754,
            0.26784864,
            -0.17895824,
            -0.25707257,
            -0.09913184,
            -0.20690364,
            -0.10574491,
            -0.021644369,
            -0.03679305,
            0.23831676,
            0.27348986,
            -0.3158789,
            -0.24630892,
        ],
    );
    b.f32_weight(
        "transformer.h.0.mlp.c_proj.bias_resize",
        &[4],
        &[0.04502327, 0.032263055, -0.08854542, -0.008162474],
    );
    b.f32_weight(
        "transformer.h.0.mlp.c_proj.weight_resize",
        &[16, 4],
        &[
            -0.10660641,
            0.15278405,
            0.03310481,
            0.023700204,
            0.036397286,
            -0.059368346,
            0.084828384,
            -0.011294159,
            -0.07666593,
            0.008386842,
            -0.09474386,
            0.06704489,
            0.09239361,
            0.03167028,
            0.046798836,
            0.060812283,
            -0.03752035,
            0.06843158,
            0.0672589,
            -0.10048246,
            -0.10563356,
            0.025372984,
            0.03849645,
            -0.03381754,
            0.14420302,
            -0.025412591,
            0.03650458,
            -0.116917014,
            -0.07613208,
            0.064506054,
            0.038651288,
            -0.0841857,
            -0.12788413,
            -0.0063228626,
            0.04025699,
            -0.015634706,
            0.02017359,
            -0.13694195,
            -0.1139548,
            0.08059261,
            0.025209203,
            -0.02951205,
            0.070202455,
            -0.14624093,
            -0.026476737,
            0.11090184,
            0.121534,
            0.089687854,
            -0.018649785,
            -0.0050788657,
            -0.013320383,
            0.071739726,
            0.07502896,
            0.08377892,
            0.0438473,
            0.11949529,
            -0.020843485,
            -0.11320498,
            0.006057048,
            -0.05229599,
            -0.047212992,
            0.09728924,
            -0.026288299,
            -0.116405,
        ],
    );
    b.f32_weight(
        "transformer.wpe.weight_resize",
        &[8, 4],
        &[
            -0.01882072,
            -0.1974186,
            0.004026725,
            0.011346859,
            0.023959434,
            -0.053792033,
            -0.094878644,
            -0.012909378,
            0.0042160717,
            -0.084763914,
            0.05451493,
            -0.004668267,
            -0.00028336607,
            -0.073802635,
            0.10552647,
            0.0006516331,
            0.0076374277,
            -0.025090257,
            0.12695636,
            -0.0062536835,
            0.009602269,
            -0.03388517,
            0.13123271,
            -0.0038547362,
            0.0026787813,
            -0.020530066,
            0.11961327,
            -0.0029060536,
            0.0025307713,
            -0.0031787092,
            0.11741426,
            -0.0022430771,
        ],
    );
    b.f32_weight(
        "transformer.wte.weight_resize",
        &[20, 4],
        &[
            -0.11010301,
            -0.039266724,
            0.033107508,
            0.13382645,
            0.040340327,
            -0.048615035,
            0.046248693,
            -0.09900099,
            -0.12746179,
            0.047937956,
            0.18410145,
            -0.08931495,
            -0.09271405,
            -0.305332,
            0.21120381,
            -0.04194934,
            -0.05063773,
            -0.11109029,
            0.1057948,
            -0.100095615,
            0.011226525,
            -0.1511064,
            0.19035979,
            0.012968189,
            -0.083867446,
            0.031879574,
            0.06838713,
            -0.15410665,
            -0.12996386,
            -0.2115079,
            0.13152497,
            0.08767039,
            -0.079741806,
            -0.12479907,
            0.056255974,
            0.08003703,
            -0.040132973,
            0.052311186,
            0.122148275,
            -0.059319112,
            -0.039673608,
            -0.10401103,
            0.10352227,
            -0.15537524,
            0.01149669,
            -0.0029490476,
            0.032314133,
            0.05518324,
            0.061386205,
            -0.014965321,
            0.05657467,
            -0.08933078,
            0.04664114,
            -0.01130235,
            0.028327782,
            0.046350785,
            -0.032830767,
            -0.13524216,
            0.039317977,
            0.17516734,
            -0.0654567,
            -0.014818025,
            0.06285013,
            -0.034492522,
            -0.10872964,
            -0.15666676,
            0.09924976,
            0.1326873,
            -0.07616974,
            -0.082126535,
            0.13129173,
            0.035684172,
            -0.09134071,
            -0.029743716,
            0.16860081,
            0.11671097,
            -0.11315987,
            -0.04349894,
            0.092239045,
            -0.07529479,
        ],
    );
    b.weight("191", DataType::I64, &[], i64s(&[1]));
    b.weight("199", DataType::I64, &[], i64s(&[0]));
    b.f32_weight("214", &[], &[1.0]);
    b.f32_weight("216", &[], &[-1.0e4]);
    b.f32_weight("221", &[], &[0.0]);
    b.weight("243", DataType::I64, &[], i64s(&[0]));
    b.weight("246", DataType::I64, &[], i64s(&[1]));
    b.weight("249", DataType::I64, &[1], i64s(&[0]));
    b.weight("250", DataType::I64, &[1], i64s(&[-1]));
    b.weight("251", DataType::I64, &[1], i64s(&[9223372036854775807]));
    b.weight("454", DataType::I64, &[], i64s(&[1]));
    b.weight("459", DataType::I64, &[1], i64s(&[9223372036854775807]));
    b.weight("491", DataType::I64, &[], i64s(&[1]));
    b.weight("488", DataType::I64, &[], i64s(&[0]));
    b.weight("451", DataType::I64, &[], i64s(&[0]));
    b.weight("457", DataType::I64, &[1], i64s(&[0]));
    b.weight("421", DataType::I64, &[1], i64s(&[9223372036854775807]));
    b.weight("420", DataType::I64, &[1], i64s(&[-1]));
    b.weight("458", DataType::I64, &[1], i64s(&[-1]));
    b.weight("341", DataType::I64, &[], i64s(&[0]));
    b.weight("344", DataType::I64, &[], i64s(&[1]));
    b.weight("356", DataType::I64, &[1], i64s(&[0]));
    b.weight("357", DataType::I64, &[1], i64s(&[-2]));
    b.weight("358", DataType::I64, &[1], i64s(&[-1]));
    b.weight("362", DataType::I64, &[1], i64s(&[0]));
    b.weight("363", DataType::I64, &[1], i64s(&[-1]));
    b.weight("364", DataType::I64, &[1], i64s(&[9223372036854775807]));
    b.weight("372", DataType::I64, &[1], i64s(&[1]));
    b.weight("379", DataType::I64, &[1], i64s(&[1]));
    b.weight("196", DataType::I64, &[2], i64s(&[-1, 0]));
    b.f32_weight("353", &[], &[std::f32::consts::SQRT_2]);
    b.weight("413", DataType::I64, &[], i64s(&[0]));
    b.weight("416", DataType::I64, &[], i64s(&[1]));
    b.weight("419", DataType::I64, &[1], i64s(&[0]));
    b.weight("496", DataType::I64, &[1], i64s(&[9223372036854775807]));
    b.weight("495", DataType::I64, &[1], i64s(&[-1]));
    b.weight("494", DataType::I64, &[1], i64s(&[0]));
    let n = b.node_in("", 11, "Gather_135", "Gather", &["past_0", "341"], &["342"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Transpose_136", "Transpose", &["342"], &["343"]);
    b.attribute(n, "perm", AttrValue::Ints(vec![0, 1, 3, 2]));
    b.node_in("", 11, "Shape_3", "Shape", &["input_ids"], &["190"]);
    let n = b.node_in("", 11, "Gather_5", "Gather", &["190", "191"], &["192"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_12", "Unsqueeze", &["192"], &["203"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_13", "Concat", &["3646", "203"], &["204"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_14", "Reshape", &["position_ids", "204"], &["205"]);
    let n = b.node_in(
        "",
        11,
        "Gather_26",
        "Gather",
        &["transformer.wpe.weight_resize", "205"],
        &["219"],
    );
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_8", "Reshape", &["input_ids", "196"], &["197"]);
    let n = b.node_in(
        "",
        11,
        "Gather_25",
        "Gather",
        &["transformer.wte.weight_resize", "197"],
        &["218"],
    );
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Add_27", "Add", &["218", "219"], &["220"]);
    b.node_in("", 11, "Add_29", "Add", &["220", "221"], &["222"]);
    b.node_in("", 11, "Shape_50", "Shape", &["241"], &["245"]);
    let n = b.node_in("", 11, "Gather_52", "Gather", &["245", "246"], &["247"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_64", "Unsqueeze", &["247"], &["262"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Gather_49", "Gather", &["245", "243"], &["244"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_63", "Unsqueeze", &["244"], &["261"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_65", "Concat", &["261", "262", "3650"], &["264"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Slice_57", "Slice", &["245", "250", "251", "249"], &["252"]);
    let n = b.node_in("", 11, "Squeeze_58", "Squeeze", &["252"], &["253"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Unsqueeze_59", "Unsqueeze", &["253"], &["256"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_60", "Concat", &["3649", "256"], &["257"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_61", "Reshape", &["241", "257"], &["258"]);
    let n = b.node_in(
        "",
        11,
        "Gemm_62",
        "Gemm",
        &[
            "258",
            "transformer.h.0.attn.c_attn.weight_resize",
            "transformer.h.0.attn.c_attn.bias_resize",
        ],
        &["259"],
    );
    b.attribute(n, "alpha", AttrValue::Float(1.0));
    b.attribute(n, "beta", AttrValue::Float(1.0));
    b.attribute(n, "transA", AttrValue::Int(0));
    b.attribute(n, "transB", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_66", "Reshape", &["259", "264"], &["265"]);
    let n = b.node_in("", 11, "Split_67", "Split", &["265"], &["query.1", "key.1", "value.1"]);
    b.attribute(n, "axis", AttrValue::Int(2));
    b.attribute(n, "split", AttrValue::Ints(vec![4, 4, 4]));
    b.node_in("", 11, "Reshape_110", "Reshape", &["key.1", "314"], &["315"]);
    let n = b.node_in("", 11, "Transpose_111", "Transpose", &["315"], &["316"]);
    b.attribute(n, "perm", AttrValue::Ints(vec![0, 2, 3, 1]));
    let n = b.node_in("", 11, "Concat_139", "Concat", &["343", "316"], &["346"]);
    b.attribute(n, "axis", AttrValue::Int(-1));
    b.node_in("", 11, "Reshape_88", "Reshape", &["query.1", "290"], &["291"]);
    let n = b.node_in("", 11, "Transpose_89", "Transpose", &["291"], &["292"]);
    b.attribute(n, "perm", AttrValue::Ints(vec![0, 2, 1, 3]));
    b.node_in("", 11, "MatMul_145", "MatMul", &["292", "346"], &["352"]);
    b.node_in("", 11, "Div_147", "Div", &["352", "353"], &["354"]);
    b.node_in("", 11, "Shape_154", "Shape", &["354"], &["361"]);
    b.node_in("", 11, "Slice_158", "Slice", &["361", "363", "364", "362"], &["365"]);
    let n = b.node_in("", 11, "Squeeze_159", "Squeeze", &["365"], &["366"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Unsqueeze_165", "Unsqueeze", &["366"], &["377"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in("", 11, "Slice_152", "Slice", &["361", "357", "358", "356"], &["359"]);
    let n = b.node_in("", 11, "Squeeze_153", "Squeeze", &["359"], &["360"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in("", 11, "Sub_160", "Sub", &["366", "360"], &["367"]);
    let n = b.node_in("", 11, "Unsqueeze_161", "Unsqueeze", &["367"], &["369"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in(
        "",
        11,
        "Slice_164",
        "Slice",
        &["transformer.h.0.attn.bias_resize", "369", "377", "3654", "372"],
        &["373"],
    );
    b.node_in("", 11, "Slice_167", "Slice", &["373", "3655", "377", "3656", "379"], &["380"]);
    let n = b.node_in("", 11, "Cast_168", "Cast", &["380"], &["381"]);
    b.attribute(n, "to", AttrValue::Int(9));
    b.node_in("", 11, "Where_169", "Where", &["381", "354", "3657"], &["383"]);
    b.node_in("", 11, "Shape_9", "Shape", &["197"], &["198"]);
    let n = b.node_in("", 11, "Gather_11", "Gather", &["198", "199"], &["200"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_15", "Unsqueeze", &["200"], &["207"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_16", "Concat", &["207", "3647"], &["209"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_17", "Reshape", &["attention_mask", "209"], &["210"]);
    let n = b.node_in("", 11, "Unsqueeze_18", "Unsqueeze", &["210"], &["211"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![1]));
    let n = b.node_in("", 11, "Unsqueeze_19", "Unsqueeze", &["211"], &["212"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![2]));
    b.node_in("", 11, "Sub_22", "Sub", &["214", "212"], &["215"]);
    b.node_in("", 11, "Mul_24", "Mul", &["215", "216"], &["217"]);
    b.node_in("", 11, "Add_170", "Add", &["383", "217"], &["384"]);
    let n = b.node_in("", 11, "Softmax_171", "Softmax", &["384"], &["385"]);
    b.attribute(n, "axis", AttrValue::Int(3));
    let n = b.node_in("", 11, "Gather_138", "Gather", &["past_0", "344"], &["345"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_132", "Reshape", &["value.1", "338"], &["339"]);
    let n = b.node_in("", 11, "Transpose_133", "Transpose", &["339"], &["340"]);
    b.attribute(n, "perm", AttrValue::Ints(vec![0, 2, 1, 3]));
    let n = b.node_in("", 11, "Concat_140", "Concat", &["345", "340"], &["347"]);
    b.attribute(n, "axis", AttrValue::Int(-2));
    b.node_in("", 11, "MatMul_172", "MatMul", &["385", "347"], &["386"]);
    let n = b.node_in("", 11, "Transpose_173", "Transpose", &["386"], &["387"]);
    b.attribute(n, "perm", AttrValue::Ints(vec![0, 2, 1, 3]));
    b.node_in("", 11, "Reshape_197", "Reshape", &["387", "410"], &["411"]);
    b.node_in("", 11, "Shape_201", "Shape", &["411"], &["415"]);
    let n = b.node_in("", 11, "Gather_203", "Gather", &["415", "416"], &["417"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_215", "Unsqueeze", &["417"], &["432"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Gather_200", "Gather", &["415", "413"], &["414"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_214", "Unsqueeze", &["414"], &["431"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_216", "Concat", &["431", "432", "3659"], &["434"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Slice_208", "Slice", &["415", "420", "421", "419"], &["422"]);
    let n = b.node_in("", 11, "Squeeze_209", "Squeeze", &["422"], &["423"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Unsqueeze_210", "Unsqueeze", &["423"], &["426"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_211", "Concat", &["3658", "426"], &["427"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_212", "Reshape", &["411", "427"], &["428"]);
    let n = b.node_in(
        "",
        11,
        "Gemm_213",
        "Gemm",
        &[
            "428",
            "transformer.h.0.attn.c_proj.weight_resize",
            "transformer.h.0.attn.c_proj.bias_resize",
        ],
        &["429"],
    );
    b.attribute(n, "alpha", AttrValue::Float(1.0));
    b.attribute(n, "beta", AttrValue::Float(1.0));
    b.attribute(n, "transA", AttrValue::Int(0));
    b.attribute(n, "transB", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_217", "Reshape", &["429", "434"], &["435"]);
    b.node_in("", 11, "Add_218", "Add", &["222", "435"], &["436"]);
    b.node_in("", 11, "Shape_233", "Shape", &["449"], &["453"]);
    let n = b.node_in("", 11, "Gather_235", "Gather", &["453", "454"], &["455"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_247", "Unsqueeze", &["455"], &["470"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Gather_232", "Gather", &["453", "451"], &["452"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_246", "Unsqueeze", &["452"], &["469"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_248", "Concat", &["469", "470", "3662"], &["472"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Slice_240", "Slice", &["453", "458", "459", "457"], &["460"]);
    let n = b.node_in("", 11, "Squeeze_241", "Squeeze", &["460"], &["461"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Unsqueeze_242", "Unsqueeze", &["461"], &["464"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_243", "Concat", &["3661", "464"], &["465"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_244", "Reshape", &["449", "465"], &["466"]);
    let n = b.node_in(
        "",
        11,
        "Gemm_245",
        "Gemm",
        &["466", "transformer.h.0.mlp.c_fc.weight_resize", "transformer.h.0.mlp.c_fc.bias_resize"],
        &["467"],
    );
    b.attribute(n, "alpha", AttrValue::Float(1.0));
    b.attribute(n, "beta", AttrValue::Float(1.0));
    b.attribute(n, "transA", AttrValue::Int(0));
    b.attribute(n, "transB", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_249", "Reshape", &["467", "472"], &["473"]);
    b.node_in("", 11, "Shape_266", "Shape", &["486"], &["490"]);
    let n = b.node_in("", 11, "Gather_268", "Gather", &["490", "491"], &["492"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_280", "Unsqueeze", &["492"], &["507"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Gather_265", "Gather", &["490", "488"], &["489"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_279", "Unsqueeze", &["489"], &["506"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_281", "Concat", &["506", "507", "3664"], &["509"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Slice_273", "Slice", &["490", "495", "496", "494"], &["497"]);
    let n = b.node_in("", 11, "Squeeze_274", "Squeeze", &["497"], &["498"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Unsqueeze_275", "Unsqueeze", &["498"], &["501"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_276", "Concat", &["3663", "501"], &["502"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_277", "Reshape", &["486", "502"], &["503"]);
    let n = b.node_in(
        "",
        11,
        "Gemm_278",
        "Gemm",
        &[
            "503",
            "transformer.h.0.mlp.c_proj.weight_resize",
            "transformer.h.0.mlp.c_proj.bias_resize",
        ],
        &["504"],
    );
    b.attribute(n, "alpha", AttrValue::Float(1.0));
    b.attribute(n, "beta", AttrValue::Float(1.0));
    b.attribute(n, "transA", AttrValue::Int(0));
    b.attribute(n, "transB", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_282", "Reshape", &["504", "509"], &["510"]);
    b.node_in("", 11, "Add_283", "Add", &["436", "510"], &["511"]);
    let n = b.node_in("", 11, "Unsqueeze_143", "Unsqueeze", &["347"], &["350"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Transpose_141", "Transpose", &["346"], &["348"]);
    b.attribute(n, "perm", AttrValue::Ints(vec![0, 1, 3, 2]));
    let n = b.node_in("", 11, "Unsqueeze_142", "Unsqueeze", &["348"], &["349"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_144", "Concat", &["349", "350"], &["present_0"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in(
        "",
        11,
        "",
        "LayerNormalization",
        &["222", "transformer.h.0.ln_1.weight_resize", "transformer.h.0.ln_1.bias_resize"],
        &["241"],
    );
    b.attribute(n, "epsilon", AttrValue::Float(1.0e-5));
    let n = b.node_in(
        "",
        11,
        "",
        "LayerNormalization",
        &["436", "transformer.h.0.ln_2.weight_resize", "transformer.h.0.ln_2.bias_resize"],
        &["449"],
    );
    b.attribute(n, "epsilon", AttrValue::Float(1.0e-5));
    b.node_in(CONTRIB, 1, "FastGelu_1", "FastGelu", &["473"], &["486"]);
    b.output("present_0");
    b.output("511");
    infer(sorted(b), 11)
}
/// `fusion/gpt2_past_mask_one_layer` of the original's test data, node for node.
pub(super) fn gpt2_past_mask_one_layer() -> (Graph, Vec<Weight<'static>>) {
    let mut b = Builder::named("gpt2_past_mask_one_layer");
    b.input("input_ids", sym(DataType::I64, &["batch_size", "seq_len"]));
    b.input("past_0", sym(DataType::F32, &["2", "batch_size", "2", "past_seq_len", "2"]));
    b.input("attention_mask", sym(DataType::F32, &["batch_size", "past_seq_len+seq_len"]));
    b.input("position_ids", sym(DataType::I64, &["batch_size", "seq_len"]));
    b.weight("3594", DataType::I64, &[1], i64s(&[-1]));
    b.weight("3595", DataType::I64, &[1], i64s(&[-1]));
    b.weight("3596", DataType::I64, &[1], i64s(&[-1]));
    b.weight("3597", DataType::I64, &[1], i64s(&[12]));
    b.weight("3601", DataType::I64, &[1], i64s(&[2]));
    b.weight("3602", DataType::I64, &[1], i64s(&[0]));
    b.weight("3603", DataType::I64, &[1], i64s(&[3]));
    b.f32_weight("3604", &[], &[-1.0e4]);
    b.weight("3605", DataType::I64, &[1], i64s(&[-1]));
    b.weight("3606", DataType::I64, &[1], i64s(&[4]));
    b.weight("3607", DataType::I64, &[1], i64s(&[-1]));
    b.weight("3608", DataType::I64, &[1], i64s(&[16]));
    b.weight("3609", DataType::I64, &[1], i64s(&[-1]));
    b.weight("3610", DataType::I64, &[1], i64s(&[4]));
    b.weight("310", DataType::I64, &[4], i64s(&[0, 0, 2, -1]));
    b.weight("191", DataType::I64, &[], i64s(&[1]));
    b.weight("199", DataType::I64, &[], i64s(&[0]));
    b.f32_weight("214", &[], &[1.0]);
    b.f32_weight("216", &[], &[-1.0e4]);
    b.weight("239", DataType::I64, &[], i64s(&[0]));
    b.weight("242", DataType::I64, &[], i64s(&[1]));
    b.weight("245", DataType::I64, &[1], i64s(&[0]));
    b.weight("246", DataType::I64, &[1], i64s(&[-1]));
    b.weight("247", DataType::I64, &[1], i64s(&[9223372036854775807]));
    b.weight("286", DataType::I64, &[4], i64s(&[0, 0, 2, -1]));
    b.weight("337", DataType::I64, &[], i64s(&[0]));
    b.weight("340", DataType::I64, &[], i64s(&[1]));
    b.f32_weight("349", &[], &[std::f32::consts::SQRT_2]);
    b.weight("352", DataType::I64, &[1], i64s(&[0]));
    b.weight("353", DataType::I64, &[1], i64s(&[-2]));
    b.weight("354", DataType::I64, &[1], i64s(&[-1]));
    b.weight("358", DataType::I64, &[1], i64s(&[0]));
    b.weight("359", DataType::I64, &[1], i64s(&[-1]));
    b.weight("360", DataType::I64, &[1], i64s(&[9223372036854775807]));
    b.weight("368", DataType::I64, &[1], i64s(&[1]));
    b.weight("375", DataType::I64, &[1], i64s(&[1]));
    b.weight("409", DataType::I64, &[], i64s(&[0]));
    b.weight("412", DataType::I64, &[], i64s(&[1]));
    b.weight("415", DataType::I64, &[1], i64s(&[0]));
    b.weight("416", DataType::I64, &[1], i64s(&[-1]));
    b.weight("417", DataType::I64, &[1], i64s(&[9223372036854775807]));
    b.weight("445", DataType::I64, &[], i64s(&[0]));
    b.weight("448", DataType::I64, &[], i64s(&[1]));
    b.weight("451", DataType::I64, &[1], i64s(&[0]));
    b.weight("452", DataType::I64, &[1], i64s(&[-1]));
    b.weight("453", DataType::I64, &[1], i64s(&[9223372036854775807]));
    b.weight("482", DataType::I64, &[], i64s(&[0]));
    b.weight("485", DataType::I64, &[], i64s(&[1]));
    b.weight("488", DataType::I64, &[1], i64s(&[0]));
    b.weight("489", DataType::I64, &[1], i64s(&[-1]));
    b.weight("490", DataType::I64, &[1], i64s(&[9223372036854775807]));
    b.weight("406", DataType::I64, &[3], i64s(&[0, 0, -1]));
    b.weight("196", DataType::I64, &[2], i64s(&[-1, 0]));
    b.weight("334", DataType::I64, &[4], i64s(&[0, 0, 2, -1]));
    b.f32_weight(
        "transformer.h.0.attn.bias_resize",
        &[1, 1, 8, 8],
        &[
            1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0,
            1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0,
            1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 1.0, 1.0, 1.0,
            1.0, 1.0, 1.0, 1.0, 0.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
        ],
    );
    b.f32_weight(
        "transformer.h.0.attn.c_attn.bias_resize",
        &[12],
        &[
            0.48033914,
            -0.5254326,
            -0.42926455,
            -0.2059525,
            -0.1277338,
            -0.09542736,
            -0.35286078,
            -0.07646318,
            -0.045903143,
            -0.037528504,
            -0.0137644885,
            -0.18478283,
        ],
    );
    b.f32_weight(
        "transformer.h.0.attn.c_attn.weight_resize",
        &[4, 12],
        &[
            -0.4738484,
            -0.26136586,
            -0.09780374,
            -0.34988934,
            0.22432406,
            -0.042920556,
            0.41869533,
            0.17441125,
            -0.18825532,
            0.18357256,
            -0.58064836,
            -0.022514876,
            0.08742206,
            0.1473427,
            0.23870145,
            0.2884027,
            0.64908344,
            0.16965826,
            -0.06346885,
            0.40739733,
            -0.030709455,
            0.4110258,
            0.078968085,
            0.16783114,
            0.0038893644,
            0.06946629,
            0.3668052,
            -0.072610594,
            -0.14960581,
            0.020944256,
            -0.09378613,
            -0.13367423,
            0.06061395,
            0.22059144,
            -0.0351991,
            -0.18405692,
            0.2214996,
            -0.18843609,
            -0.014074507,
            0.42524403,
            0.24987127,
            -0.3139642,
            0.14036843,
            0.28541926,
            0.09709841,
            0.09935075,
            -0.012154421,
            0.25758165,
        ],
    );
    b.f32_weight(
        "transformer.h.0.attn.c_proj.bias_resize",
        &[4],
        &[0.15029159, -0.15426147, -0.14663069, -0.09912773],
    );
    b.f32_weight(
        "transformer.h.0.attn.c_proj.weight_resize",
        &[4, 4],
        &[
            0.31271818,
            -0.18741347,
            0.098024875,
            -0.03033928,
            -0.2441914,
            -0.19776976,
            -0.10981242,
            0.03465089,
            -0.4300631,
            0.15438755,
            0.05378212,
            -0.0095676575,
            0.041477125,
            -0.022861784,
            0.19028571,
            -0.0014934207,
        ],
    );
    b.f32_weight(
        "transformer.h.0.ln_1.bias_resize",
        &[4],
        &[-0.003677325, 0.027196737, -0.06404091, -0.0049628904],
    );
    b.f32_weight(
        "transformer.h.0.ln_1.weight_resize",
        &[4],
        &[0.22322033, 0.18195866, 0.15343246, 0.19168256],
    );
    b.f32_weight(
        "transformer.h.0.ln_2.bias_resize",
        &[4],
        &[0.04247827, 0.032626733, 0.0044880672, 0.015759379],
    );
    b.f32_weight(
        "transformer.h.0.ln_2.weight_resize",
        &[4],
        &[0.13096605, 0.20933688, 0.20659243, 1.2542268],
    );
    b.f32_weight(
        "transformer.h.0.mlp.c_fc.bias_resize",
        &[16],
        &[
            0.03961948,
            -0.08812532,
            -0.14024909,
            -0.033150904,
            -0.01605977,
            -0.0147047825,
            -0.19732018,
            0.12343803,
            -0.003439988,
            0.0073190243,
            -0.038716752,
            0.1870614,
            -0.068038024,
            -0.09193191,
            -0.07458716,
            -0.014410524,
        ],
    );
    b.f32_weight(
        "transformer.h.0.mlp.c_fc.weight_resize",
        &[4, 16],
        &[
            0.09420195,
            0.09824043,
            -0.032102212,
            0.067147315,
            -0.11544462,
            0.002601798,
            0.004777287,
            -0.13497317,
            -0.020366482,
            -0.04724137,
            0.15269932,
            0.09759153,
            -0.04553854,
            0.008376304,
            -0.0443807,
            0.07265908,
            -0.12645245,
            -0.06710183,
            0.030514386,
            -0.011940902,
            -0.046205122,
            -0.003122597,
            0.08560255,
            -0.08701846,
            -0.051691744,
            0.118724905,
            0.05870253,
            0.076632574,
            -0.048623163,
            -0.068385966,
            0.0478351,
            0.01738472,
            0.049611192,
            -0.037294436,
            -0.048338354,
            -0.0049954266,
            0.123120084,
            0.13786598,
            0.1650018,
            -0.010165284,
            -0.03187366,
            -0.100357994,
            0.05867383,
            -0.000572414,
            -0.07935756,
            -0.101102084,
            -0.083070315,
            -0.004505995,
            -0.011630606,
            0.15751988,
            0.25487122,
            -0.14827754,
            0.26784864,
            -0.17895824,
            -0.25707257,
            -0.09913184,
            -0.20690364,
            -0.10574491,
            -0.021644369,
            -0.03679305,
            0.23831676,
            0.27348986,
            -0.3158789,
            -0.24630892,
        ],
    );
    b.f32_weight(
        "transformer.h.0.mlp.c_proj.bias_resize",
        &[4],
        &[0.04502327, 0.032263055, -0.08854542, -0.008162474],
    );
    b.f32_weight(
        "transformer.h.0.mlp.c_proj.weight_resize",
        &[16, 4],
        &[
            -0.10660641,
            0.15278405,
            0.03310481,
            0.023700204,
            0.036397286,
            -0.059368346,
            0.084828384,
            -0.011294159,
            -0.07666593,
            0.008386842,
            -0.09474386,
            0.06704489,
            0.09239361,
            0.03167028,
            0.046798836,
            0.060812283,
            -0.03752035,
            0.06843158,
            0.0672589,
            -0.10048246,
            -0.10563356,
            0.025372984,
            0.03849645,
            -0.03381754,
            0.14420302,
            -0.025412591,
            0.03650458,
            -0.116917014,
            -0.07613208,
            0.064506054,
            0.038651288,
            -0.0841857,
            -0.12788413,
            -0.0063228626,
            0.04025699,
            -0.015634706,
            0.02017359,
            -0.13694195,
            -0.1139548,
            0.08059261,
            0.025209203,
            -0.02951205,
            0.070202455,
            -0.14624093,
            -0.026476737,
            0.11090184,
            0.121534,
            0.089687854,
            -0.018649785,
            -0.0050788657,
            -0.013320383,
            0.071739726,
            0.07502896,
            0.08377892,
            0.0438473,
            0.11949529,
            -0.020843485,
            -0.11320498,
            0.006057048,
            -0.05229599,
            -0.047212992,
            0.09728924,
            -0.026288299,
            -0.116405,
        ],
    );
    b.f32_weight(
        "transformer.wpe.weight_resize",
        &[8, 4],
        &[
            -0.01882072,
            -0.1974186,
            0.004026725,
            0.011346859,
            0.023959434,
            -0.053792033,
            -0.094878644,
            -0.012909378,
            0.0042160717,
            -0.084763914,
            0.05451493,
            -0.004668267,
            -0.00028336607,
            -0.073802635,
            0.10552647,
            0.0006516331,
            0.0076374277,
            -0.025090257,
            0.12695636,
            -0.0062536835,
            0.009602269,
            -0.03388517,
            0.13123271,
            -0.0038547362,
            0.0026787813,
            -0.020530066,
            0.11961327,
            -0.0029060536,
            0.0025307713,
            -0.0031787092,
            0.11741426,
            -0.0022430771,
        ],
    );
    b.f32_weight(
        "transformer.wte.weight_resize",
        &[20, 4],
        &[
            -0.11010301,
            -0.039266724,
            0.033107508,
            0.13382645,
            0.040340327,
            -0.048615035,
            0.046248693,
            -0.09900099,
            -0.12746179,
            0.047937956,
            0.18410145,
            -0.08931495,
            -0.09271405,
            -0.305332,
            0.21120381,
            -0.04194934,
            -0.05063773,
            -0.11109029,
            0.1057948,
            -0.100095615,
            0.011226525,
            -0.1511064,
            0.19035979,
            0.012968189,
            -0.083867446,
            0.031879574,
            0.06838713,
            -0.15410665,
            -0.12996386,
            -0.2115079,
            0.13152497,
            0.08767039,
            -0.079741806,
            -0.12479907,
            0.056255974,
            0.08003703,
            -0.040132973,
            0.052311186,
            0.122148275,
            -0.059319112,
            -0.039673608,
            -0.10401103,
            0.10352227,
            -0.15537524,
            0.01149669,
            -0.0029490476,
            0.032314133,
            0.05518324,
            0.061386205,
            -0.014965321,
            0.05657467,
            -0.08933078,
            0.04664114,
            -0.01130235,
            0.028327782,
            0.046350785,
            -0.032830767,
            -0.13524216,
            0.039317977,
            0.17516734,
            -0.0654567,
            -0.014818025,
            0.06285013,
            -0.034492522,
            -0.10872964,
            -0.15666676,
            0.09924976,
            0.1326873,
            -0.07616974,
            -0.082126535,
            0.13129173,
            0.035684172,
            -0.09134071,
            -0.029743716,
            0.16860081,
            0.11671097,
            -0.11315987,
            -0.04349894,
            0.092239045,
            -0.07529479,
        ],
    );
    let n = b.node_in("", 11, "Gather_22", "Gather", &["past_0", "337"], &["338"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Transpose_23", "Transpose", &["338"], &["339"]);
    b.attribute(n, "perm", AttrValue::Ints(vec![0, 1, 3, 2]));
    b.node_in("", 11, "Shape_24", "Shape", &["input_ids"], &["190"]);
    let n = b.node_in("", 11, "Gather_25", "Gather", &["190", "191"], &["192"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_26", "Unsqueeze", &["192"], &["203"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_27", "Concat", &["3594", "203"], &["204"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_28", "Reshape", &["position_ids", "204"], &["205"]);
    let n = b.node_in(
        "",
        11,
        "Gather_29",
        "Gather",
        &["transformer.wpe.weight_resize", "205"],
        &["219"],
    );
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_30", "Reshape", &["input_ids", "196"], &["197"]);
    let n = b.node_in(
        "",
        11,
        "Gather_31",
        "Gather",
        &["transformer.wte.weight_resize", "197"],
        &["218"],
    );
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Add_32", "Add", &["218", "219"], &["220"]);
    let n = b.node_in(
        "",
        11,
        "LayerNormalization_33",
        "LayerNormalization",
        &["220", "transformer.h.0.ln_1.weight_resize", "transformer.h.0.ln_1.bias_resize"],
        &["237"],
    );
    b.attribute(n, "epsilon", AttrValue::Float(1.0e-5));
    b.attribute(n, "axis", AttrValue::Int(-1));
    b.node_in("", 11, "Shape_34", "Shape", &["237"], &["241"]);
    let n = b.node_in("", 11, "Gather_35", "Gather", &["241", "242"], &["243"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_36", "Unsqueeze", &["243"], &["258"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in("", 11, "Shape_37", "Shape", &["237"], &["238"]);
    let n = b.node_in("", 11, "Gather_38", "Gather", &["238", "239"], &["240"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_39", "Unsqueeze", &["240"], &["257"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_40", "Concat", &["257", "258", "3597"], &["260"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Shape_41", "Shape", &["237"], &["244"]);
    b.node_in("", 11, "Slice_42", "Slice", &["244", "246", "247", "245"], &["248"]);
    let n = b.node_in("", 11, "Squeeze_43", "Squeeze", &["248"], &["249"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Unsqueeze_44", "Unsqueeze", &["249"], &["252"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_45", "Concat", &["3596", "252"], &["253"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_46", "Reshape", &["237", "253"], &["254"]);
    let n = b.node_in(
        "",
        11,
        "Gemm_47",
        "Gemm",
        &[
            "254",
            "transformer.h.0.attn.c_attn.weight_resize",
            "transformer.h.0.attn.c_attn.bias_resize",
        ],
        &["255"],
    );
    b.attribute(n, "alpha", AttrValue::Float(1.0));
    b.attribute(n, "beta", AttrValue::Float(1.0));
    b.attribute(n, "transA", AttrValue::Int(0));
    b.attribute(n, "transB", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_48", "Reshape", &["255", "260"], &["261"]);
    b.node_in("", 11, "Reshape_50", "Reshape", &["key.1", "310"], &["311"]);
    let n = b.node_in("", 11, "Transpose_51", "Transpose", &["311"], &["312"]);
    b.attribute(n, "perm", AttrValue::Ints(vec![0, 2, 3, 1]));
    let n = b.node_in("", 11, "Concat_52", "Concat", &["339", "312"], &["342"]);
    b.attribute(n, "axis", AttrValue::Int(-1));
    b.node_in("", 11, "Reshape_53", "Reshape", &["query.1", "286"], &["287"]);
    let n = b.node_in("", 11, "Transpose_54", "Transpose", &["287"], &["288"]);
    b.attribute(n, "perm", AttrValue::Ints(vec![0, 2, 1, 3]));
    b.node_in("", 11, "MatMul_55", "MatMul", &["288", "342"], &["348"]);
    b.node_in("", 11, "Div_56", "Div", &["348", "349"], &["350"]);
    b.node_in("", 11, "Shape_57", "Shape", &["350"], &["357"]);
    b.node_in("", 11, "Slice_58", "Slice", &["357", "359", "360", "358"], &["361"]);
    let n = b.node_in("", 11, "Squeeze_59", "Squeeze", &["361"], &["362"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Unsqueeze_60", "Unsqueeze", &["362"], &["373"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Unsqueeze_61", "Unsqueeze", &["362"], &["366"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in("", 11, "Shape_62", "Shape", &["350"], &["351"]);
    b.node_in("", 11, "Slice_63", "Slice", &["351", "353", "354", "352"], &["355"]);
    let n = b.node_in("", 11, "Squeeze_64", "Squeeze", &["355"], &["356"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in("", 11, "Sub_65", "Sub", &["362", "356"], &["363"]);
    let n = b.node_in("", 11, "Unsqueeze_66", "Unsqueeze", &["363"], &["365"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in(
        "",
        11,
        "Slice_67",
        "Slice",
        &["transformer.h.0.attn.bias_resize", "365", "366", "3601", "368"],
        &["369"],
    );
    b.node_in("", 11, "Slice_68", "Slice", &["369", "3602", "373", "3603", "375"], &["376"]);
    let n = b.node_in("", 11, "Cast_69", "Cast", &["376"], &["377"]);
    b.attribute(n, "to", AttrValue::Int(9));
    b.node_in("", 11, "Where_70", "Where", &["377", "350", "3604"], &["379"]);
    b.node_in("", 11, "Shape_71", "Shape", &["197"], &["198"]);
    let n = b.node_in("", 11, "Gather_72", "Gather", &["198", "199"], &["200"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_73", "Unsqueeze", &["200"], &["207"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_74", "Concat", &["207", "3595"], &["209"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_75", "Reshape", &["attention_mask", "209"], &["210"]);
    let n = b.node_in("", 11, "Unsqueeze_76", "Unsqueeze", &["210"], &["211"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![1]));
    let n = b.node_in("", 11, "Unsqueeze_77", "Unsqueeze", &["211"], &["212"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![2]));
    b.node_in("", 11, "Sub_78", "Sub", &["214", "212"], &["215"]);
    b.node_in("", 11, "Mul_79", "Mul", &["215", "216"], &["217"]);
    b.node_in("", 11, "Add_80", "Add", &["379", "217"], &["380"]);
    let n = b.node_in("", 11, "Softmax_81", "Softmax", &["380"], &["381"]);
    b.attribute(n, "axis", AttrValue::Int(3));
    let n = b.node_in("", 11, "Gather_82", "Gather", &["past_0", "340"], &["341"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_83", "Reshape", &["value.1", "334"], &["335"]);
    let n = b.node_in("", 11, "Transpose_84", "Transpose", &["335"], &["336"]);
    b.attribute(n, "perm", AttrValue::Ints(vec![0, 2, 1, 3]));
    let n = b.node_in("", 11, "Concat_85", "Concat", &["341", "336"], &["343"]);
    b.attribute(n, "axis", AttrValue::Int(-2));
    b.node_in("", 11, "MatMul_86", "MatMul", &["381", "343"], &["382"]);
    let n = b.node_in("", 11, "Transpose_87", "Transpose", &["382"], &["383"]);
    b.attribute(n, "perm", AttrValue::Ints(vec![0, 2, 1, 3]));
    b.node_in("", 11, "Reshape_88", "Reshape", &["383", "406"], &["407"]);
    b.node_in("", 11, "Shape_89", "Shape", &["407"], &["411"]);
    let n = b.node_in("", 11, "Gather_90", "Gather", &["411", "412"], &["413"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_91", "Unsqueeze", &["413"], &["428"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in("", 11, "Shape_92", "Shape", &["407"], &["408"]);
    let n = b.node_in("", 11, "Gather_93", "Gather", &["408", "409"], &["410"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_94", "Unsqueeze", &["410"], &["427"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_95", "Concat", &["427", "428", "3606"], &["430"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Shape_96", "Shape", &["407"], &["414"]);
    b.node_in("", 11, "Slice_97", "Slice", &["414", "416", "417", "415"], &["418"]);
    let n = b.node_in("", 11, "Squeeze_98", "Squeeze", &["418"], &["419"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Unsqueeze_99", "Unsqueeze", &["419"], &["422"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_100", "Concat", &["3605", "422"], &["423"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_101", "Reshape", &["407", "423"], &["424"]);
    let n = b.node_in(
        "",
        11,
        "Gemm_102",
        "Gemm",
        &[
            "424",
            "transformer.h.0.attn.c_proj.weight_resize",
            "transformer.h.0.attn.c_proj.bias_resize",
        ],
        &["425"],
    );
    b.attribute(n, "alpha", AttrValue::Float(1.0));
    b.attribute(n, "beta", AttrValue::Float(1.0));
    b.attribute(n, "transA", AttrValue::Int(0));
    b.attribute(n, "transB", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_103", "Reshape", &["425", "430"], &["431"]);
    b.node_in("", 11, "Add_104", "Add", &["220", "431"], &["432"]);
    let n = b.node_in(
        "",
        11,
        "LayerNormalization_105",
        "LayerNormalization",
        &["432", "transformer.h.0.ln_2.weight_resize", "transformer.h.0.ln_2.bias_resize"],
        &["443"],
    );
    b.attribute(n, "epsilon", AttrValue::Float(1.0e-5));
    b.attribute(n, "axis", AttrValue::Int(-1));
    b.node_in("", 11, "Shape_106", "Shape", &["443"], &["447"]);
    let n = b.node_in("", 11, "Gather_107", "Gather", &["447", "448"], &["449"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_108", "Unsqueeze", &["449"], &["464"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in("", 11, "Shape_109", "Shape", &["443"], &["444"]);
    let n = b.node_in("", 11, "Gather_110", "Gather", &["444", "445"], &["446"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_111", "Unsqueeze", &["446"], &["463"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_112", "Concat", &["463", "464", "3608"], &["466"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Shape_113", "Shape", &["443"], &["450"]);
    b.node_in("", 11, "Slice_114", "Slice", &["450", "452", "453", "451"], &["454"]);
    let n = b.node_in("", 11, "Squeeze_115", "Squeeze", &["454"], &["455"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Unsqueeze_116", "Unsqueeze", &["455"], &["458"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_117", "Concat", &["3607", "458"], &["459"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_118", "Reshape", &["443", "459"], &["460"]);
    let n = b.node_in(
        "",
        11,
        "Gemm_119",
        "Gemm",
        &["460", "transformer.h.0.mlp.c_fc.weight_resize", "transformer.h.0.mlp.c_fc.bias_resize"],
        &["461"],
    );
    b.attribute(n, "alpha", AttrValue::Float(1.0));
    b.attribute(n, "beta", AttrValue::Float(1.0));
    b.attribute(n, "transA", AttrValue::Int(0));
    b.attribute(n, "transB", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_120", "Reshape", &["461", "466"], &["467"]);
    b.node_in(CONTRIB, 1, "FastGelu_121", "FastGelu", &["467"], &["480"]);
    b.node_in("", 11, "Shape_122", "Shape", &["480"], &["484"]);
    let n = b.node_in("", 11, "Gather_123", "Gather", &["484", "485"], &["486"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_124", "Unsqueeze", &["486"], &["501"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in("", 11, "Shape_125", "Shape", &["480"], &["481"]);
    let n = b.node_in("", 11, "Gather_126", "Gather", &["481", "482"], &["483"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_127", "Unsqueeze", &["483"], &["500"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_128", "Concat", &["500", "501", "3610"], &["503"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Shape_129", "Shape", &["480"], &["487"]);
    b.node_in("", 11, "Slice_130", "Slice", &["487", "489", "490", "488"], &["491"]);
    let n = b.node_in("", 11, "Squeeze_131", "Squeeze", &["491"], &["492"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Unsqueeze_132", "Unsqueeze", &["492"], &["495"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_133", "Concat", &["3609", "495"], &["496"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_134", "Reshape", &["480", "496"], &["497"]);
    let n = b.node_in(
        "",
        11,
        "Gemm_135",
        "Gemm",
        &[
            "497",
            "transformer.h.0.mlp.c_proj.weight_resize",
            "transformer.h.0.mlp.c_proj.bias_resize",
        ],
        &["498"],
    );
    b.attribute(n, "alpha", AttrValue::Float(1.0));
    b.attribute(n, "beta", AttrValue::Float(1.0));
    b.attribute(n, "transA", AttrValue::Int(0));
    b.attribute(n, "transB", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_136", "Reshape", &["498", "503"], &["504"]);
    b.node_in("", 11, "Add_137", "Add", &["432", "504"], &["505"]);
    let n = b.node_in("", 11, "Unsqueeze_1250", "Unsqueeze", &["343"], &["346"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Transpose_1251", "Transpose", &["342"], &["344"]);
    b.attribute(n, "perm", AttrValue::Ints(vec![0, 1, 3, 2]));
    let n = b.node_in("", 11, "Unsqueeze_1252", "Unsqueeze", &["344"], &["345"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_1253", "Concat", &["345", "346"], &["present_0"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Split_49", "Split", &["261"], &["query.1", "key.1", "value.1"]);
    b.attribute(n, "axis", AttrValue::Int(2));
    b.attribute(n, "split", AttrValue::Ints(vec![4, 4, 4]));
    b.output("present_0");
    b.output("505");
    infer(sorted(b), 11)
}
/// `fusion/gpt2_past_one_layer` of the original's test data, node for node.
pub(super) fn gpt2_past_one_layer() -> (Graph, Vec<Weight<'static>>) {
    let mut b = Builder::named("gpt2_past_one_layer");
    b.input("input_ids", sym(DataType::I64, &["batch_size", "seq_len"]));
    b.input("past_0", sym(DataType::F32, &["2", "batch_size", "2", "past_seq_len", "2"]));
    b.weight("3580", DataType::I64, &[], i64s(&[1]));
    b.weight("3581", DataType::I64, &[1], i64s(&[-1]));
    b.weight("3582", DataType::I64, &[1], i64s(&[-1]));
    b.weight("3583", DataType::I64, &[1], i64s(&[12]));
    b.weight("3587", DataType::I64, &[1], i64s(&[2]));
    b.weight("3588", DataType::I64, &[1], i64s(&[0]));
    b.weight("3589", DataType::I64, &[1], i64s(&[3]));
    b.f32_weight("3590", &[], &[-1.0e4]);
    b.weight("3591", DataType::I64, &[1], i64s(&[-1]));
    b.weight("3592", DataType::I64, &[1], i64s(&[4]));
    b.weight("3593", DataType::I64, &[1], i64s(&[-1]));
    b.weight("3594", DataType::I64, &[1], i64s(&[16]));
    b.weight("3595", DataType::I64, &[1], i64s(&[-1]));
    b.weight("3596", DataType::I64, &[1], i64s(&[4]));
    b.weight("284", DataType::I64, &[4], i64s(&[0, 0, 2, -1]));
    b.weight("308", DataType::I64, &[4], i64s(&[0, 0, 2, -1]));
    b.weight("189", DataType::I64, &[], i64s(&[1]));
    b.weight("196", DataType::I64, &[], i64s(&[0]));
    b.weight("199", DataType::I64, &[1], i64s(&[0]));
    b.weight("200", DataType::I64, &[1], i64s(&[-2]));
    b.weight("201", DataType::I64, &[1], i64s(&[-1]));
    b.weight("237", DataType::I64, &[], i64s(&[0]));
    b.weight("240", DataType::I64, &[], i64s(&[1]));
    b.weight("243", DataType::I64, &[1], i64s(&[0]));
    b.weight("244", DataType::I64, &[1], i64s(&[-1]));
    b.weight("245", DataType::I64, &[1], i64s(&[9223372036854775807]));
    b.weight("335", DataType::I64, &[], i64s(&[0]));
    b.weight("338", DataType::I64, &[], i64s(&[1]));
    b.f32_weight("347", &[], &[std::f32::consts::SQRT_2]);
    b.weight("350", DataType::I64, &[1], i64s(&[0]));
    b.weight("351", DataType::I64, &[1], i64s(&[-2]));
    b.weight("352", DataType::I64, &[1], i64s(&[-1]));
    b.weight("356", DataType::I64, &[1], i64s(&[0]));
    b.weight("357", DataType::I64, &[1], i64s(&[-1]));
    b.weight("358", DataType::I64, &[1], i64s(&[9223372036854775807]));
    b.weight("366", DataType::I64, &[1], i64s(&[1]));
    b.weight("373", DataType::I64, &[1], i64s(&[1]));
    b.weight("406", DataType::I64, &[], i64s(&[0]));
    b.weight("409", DataType::I64, &[], i64s(&[1]));
    b.weight("412", DataType::I64, &[1], i64s(&[0]));
    b.weight("413", DataType::I64, &[1], i64s(&[-1]));
    b.weight("414", DataType::I64, &[1], i64s(&[9223372036854775807]));
    b.weight("442", DataType::I64, &[], i64s(&[0]));
    b.weight("445", DataType::I64, &[], i64s(&[1]));
    b.weight("448", DataType::I64, &[1], i64s(&[0]));
    b.weight("449", DataType::I64, &[1], i64s(&[-1]));
    b.weight("450", DataType::I64, &[1], i64s(&[9223372036854775807]));
    b.weight("479", DataType::I64, &[], i64s(&[0]));
    b.weight("482", DataType::I64, &[], i64s(&[1]));
    b.weight("485", DataType::I64, &[1], i64s(&[0]));
    b.weight("486", DataType::I64, &[1], i64s(&[-1]));
    b.weight("487", DataType::I64, &[1], i64s(&[9223372036854775807]));
    b.weight("403", DataType::I64, &[3], i64s(&[0, 0, -1]));
    b.weight("332", DataType::I64, &[4], i64s(&[0, 0, 2, -1]));
    b.weight("194", DataType::I64, &[2], i64s(&[-1, 0]));
    b.f32_weight(
        "transformer.h.0.attn.bias_resize",
        &[1, 1, 8, 8],
        &[
            1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0,
            1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0,
            1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 1.0, 1.0, 1.0,
            1.0, 1.0, 1.0, 1.0, 0.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
        ],
    );
    b.f32_weight(
        "transformer.h.0.attn.c_attn.bias_resize",
        &[12],
        &[
            0.48033914,
            -0.5254326,
            -0.42926455,
            -0.2059525,
            -0.1277338,
            -0.09542736,
            -0.35286078,
            -0.07646318,
            -0.045903143,
            -0.037528504,
            -0.0137644885,
            -0.18478283,
        ],
    );
    b.f32_weight(
        "transformer.h.0.attn.c_attn.weight_resize",
        &[4, 12],
        &[
            -0.4738484,
            -0.26136586,
            -0.09780374,
            -0.34988934,
            0.22432406,
            -0.042920556,
            0.41869533,
            0.17441125,
            -0.18825532,
            0.18357256,
            -0.58064836,
            -0.022514876,
            0.08742206,
            0.1473427,
            0.23870145,
            0.2884027,
            0.64908344,
            0.16965826,
            -0.06346885,
            0.40739733,
            -0.030709455,
            0.4110258,
            0.078968085,
            0.16783114,
            0.0038893644,
            0.06946629,
            0.3668052,
            -0.072610594,
            -0.14960581,
            0.020944256,
            -0.09378613,
            -0.13367423,
            0.06061395,
            0.22059144,
            -0.0351991,
            -0.18405692,
            0.2214996,
            -0.18843609,
            -0.014074507,
            0.42524403,
            0.24987127,
            -0.3139642,
            0.14036843,
            0.28541926,
            0.09709841,
            0.09935075,
            -0.012154421,
            0.25758165,
        ],
    );
    b.f32_weight(
        "transformer.h.0.attn.c_proj.bias_resize",
        &[4],
        &[0.15029159, -0.15426147, -0.14663069, -0.09912773],
    );
    b.f32_weight(
        "transformer.h.0.attn.c_proj.weight_resize",
        &[4, 4],
        &[
            0.31271818,
            -0.18741347,
            0.098024875,
            -0.03033928,
            -0.2441914,
            -0.19776976,
            -0.10981242,
            0.03465089,
            -0.4300631,
            0.15438755,
            0.05378212,
            -0.0095676575,
            0.041477125,
            -0.022861784,
            0.19028571,
            -0.0014934207,
        ],
    );
    b.f32_weight(
        "transformer.h.0.ln_1.bias_resize",
        &[4],
        &[-0.003677325, 0.027196737, -0.06404091, -0.0049628904],
    );
    b.f32_weight(
        "transformer.h.0.ln_1.weight_resize",
        &[4],
        &[0.22322033, 0.18195866, 0.15343246, 0.19168256],
    );
    b.f32_weight(
        "transformer.h.0.ln_2.bias_resize",
        &[4],
        &[0.04247827, 0.032626733, 0.0044880672, 0.015759379],
    );
    b.f32_weight(
        "transformer.h.0.ln_2.weight_resize",
        &[4],
        &[0.13096605, 0.20933688, 0.20659243, 1.2542268],
    );
    b.f32_weight(
        "transformer.h.0.mlp.c_fc.bias_resize",
        &[16],
        &[
            0.03961948,
            -0.08812532,
            -0.14024909,
            -0.033150904,
            -0.01605977,
            -0.0147047825,
            -0.19732018,
            0.12343803,
            -0.003439988,
            0.0073190243,
            -0.038716752,
            0.1870614,
            -0.068038024,
            -0.09193191,
            -0.07458716,
            -0.014410524,
        ],
    );
    b.f32_weight(
        "transformer.h.0.mlp.c_fc.weight_resize",
        &[4, 16],
        &[
            0.09420195,
            0.09824043,
            -0.032102212,
            0.067147315,
            -0.11544462,
            0.002601798,
            0.004777287,
            -0.13497317,
            -0.020366482,
            -0.04724137,
            0.15269932,
            0.09759153,
            -0.04553854,
            0.008376304,
            -0.0443807,
            0.07265908,
            -0.12645245,
            -0.06710183,
            0.030514386,
            -0.011940902,
            -0.046205122,
            -0.003122597,
            0.08560255,
            -0.08701846,
            -0.051691744,
            0.118724905,
            0.05870253,
            0.076632574,
            -0.048623163,
            -0.068385966,
            0.0478351,
            0.01738472,
            0.049611192,
            -0.037294436,
            -0.048338354,
            -0.0049954266,
            0.123120084,
            0.13786598,
            0.1650018,
            -0.010165284,
            -0.03187366,
            -0.100357994,
            0.05867383,
            -0.000572414,
            -0.07935756,
            -0.101102084,
            -0.083070315,
            -0.004505995,
            -0.011630606,
            0.15751988,
            0.25487122,
            -0.14827754,
            0.26784864,
            -0.17895824,
            -0.25707257,
            -0.09913184,
            -0.20690364,
            -0.10574491,
            -0.021644369,
            -0.03679305,
            0.23831676,
            0.27348986,
            -0.3158789,
            -0.24630892,
        ],
    );
    b.f32_weight(
        "transformer.h.0.mlp.c_proj.bias_resize",
        &[4],
        &[0.04502327, 0.032263055, -0.08854542, -0.008162474],
    );
    b.f32_weight(
        "transformer.h.0.mlp.c_proj.weight_resize",
        &[16, 4],
        &[
            -0.10660641,
            0.15278405,
            0.03310481,
            0.023700204,
            0.036397286,
            -0.059368346,
            0.084828384,
            -0.011294159,
            -0.07666593,
            0.008386842,
            -0.09474386,
            0.06704489,
            0.09239361,
            0.03167028,
            0.046798836,
            0.060812283,
            -0.03752035,
            0.06843158,
            0.0672589,
            -0.10048246,
            -0.10563356,
            0.025372984,
            0.03849645,
            -0.03381754,
            0.14420302,
            -0.025412591,
            0.03650458,
            -0.116917014,
            -0.07613208,
            0.064506054,
            0.038651288,
            -0.0841857,
            -0.12788413,
            -0.0063228626,
            0.04025699,
            -0.015634706,
            0.02017359,
            -0.13694195,
            -0.1139548,
            0.08059261,
            0.025209203,
            -0.02951205,
            0.070202455,
            -0.14624093,
            -0.026476737,
            0.11090184,
            0.121534,
            0.089687854,
            -0.018649785,
            -0.0050788657,
            -0.013320383,
            0.071739726,
            0.07502896,
            0.08377892,
            0.0438473,
            0.11949529,
            -0.020843485,
            -0.11320498,
            0.006057048,
            -0.05229599,
            -0.047212992,
            0.09728924,
            -0.026288299,
            -0.116405,
        ],
    );
    b.f32_weight(
        "transformer.wpe.weight_resize",
        &[8, 4],
        &[
            -0.01882072,
            -0.1974186,
            0.004026725,
            0.011346859,
            0.023959434,
            -0.053792033,
            -0.094878644,
            -0.012909378,
            0.0042160717,
            -0.084763914,
            0.05451493,
            -0.004668267,
            -0.00028336607,
            -0.073802635,
            0.10552647,
            0.0006516331,
            0.0076374277,
            -0.025090257,
            0.12695636,
            -0.0062536835,
            0.009602269,
            -0.03388517,
            0.13123271,
            -0.0038547362,
            0.0026787813,
            -0.020530066,
            0.11961327,
            -0.0029060536,
            0.0025307713,
            -0.0031787092,
            0.11741426,
            -0.0022430771,
        ],
    );
    b.f32_weight(
        "transformer.wte.weight_resize",
        &[20, 4],
        &[
            -0.11010301,
            -0.039266724,
            0.033107508,
            0.13382645,
            0.040340327,
            -0.048615035,
            0.046248693,
            -0.09900099,
            -0.12746179,
            0.047937956,
            0.18410145,
            -0.08931495,
            -0.09271405,
            -0.305332,
            0.21120381,
            -0.04194934,
            -0.05063773,
            -0.11109029,
            0.1057948,
            -0.100095615,
            0.011226525,
            -0.1511064,
            0.19035979,
            0.012968189,
            -0.083867446,
            0.031879574,
            0.06838713,
            -0.15410665,
            -0.12996386,
            -0.2115079,
            0.13152497,
            0.08767039,
            -0.079741806,
            -0.12479907,
            0.056255974,
            0.08003703,
            -0.040132973,
            0.052311186,
            0.122148275,
            -0.059319112,
            -0.039673608,
            -0.10401103,
            0.10352227,
            -0.15537524,
            0.01149669,
            -0.0029490476,
            0.032314133,
            0.05518324,
            0.061386205,
            -0.014965321,
            0.05657467,
            -0.08933078,
            0.04664114,
            -0.01130235,
            0.028327782,
            0.046350785,
            -0.032830767,
            -0.13524216,
            0.039317977,
            0.17516734,
            -0.0654567,
            -0.014818025,
            0.06285013,
            -0.034492522,
            -0.10872964,
            -0.15666676,
            0.09924976,
            0.1326873,
            -0.07616974,
            -0.082126535,
            0.13129173,
            0.035684172,
            -0.09134071,
            -0.029743716,
            0.16860081,
            0.11671097,
            -0.11315987,
            -0.04349894,
            0.092239045,
            -0.07529479,
        ],
    );
    let n = b.node_in("", 11, "Gather_22", "Gather", &["past_0", "335"], &["336"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Transpose_23", "Transpose", &["336"], &["337"]);
    b.attribute(n, "perm", AttrValue::Ints(vec![0, 1, 3, 2]));
    b.node_in("", 11, "Shape_24", "Shape", &["input_ids"], &["188"]);
    let n = b.node_in("", 11, "Gather_25", "Gather", &["188", "189"], &["190"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_26", "Unsqueeze", &["190"], &["213"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_27", "Concat", &["3581", "213"], &["214"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Gather_28", "Gather", &["past_0", "196"], &["197"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Shape_29", "Shape", &["197"], &["198"]);
    b.node_in("", 11, "Slice_30", "Slice", &["198", "200", "201", "199"], &["202"]);
    let n = b.node_in("", 11, "Squeeze_31", "Squeeze", &["202"], &["203"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in("", 11, "Add_32", "Add", &["190", "203"], &["204"]);
    b.node_in("", 11, "Range_33", "Range", &["203", "204", "3580"], &["209"]);
    let n = b.node_in("", 11, "Unsqueeze_34", "Unsqueeze", &["209"], &["210"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in("", 11, "Reshape_35", "Reshape", &["210", "214"], &["215"]);
    let n = b.node_in(
        "",
        11,
        "Gather_36",
        "Gather",
        &["transformer.wpe.weight_resize", "215"],
        &["217"],
    );
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_37", "Reshape", &["input_ids", "194"], &["195"]);
    let n = b.node_in(
        "",
        11,
        "Gather_38",
        "Gather",
        &["transformer.wte.weight_resize", "195"],
        &["216"],
    );
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Add_39", "Add", &["216", "217"], &["218"]);
    let n = b.node_in(
        "",
        11,
        "LayerNormalization_40",
        "LayerNormalization",
        &["218", "transformer.h.0.ln_1.weight_resize", "transformer.h.0.ln_1.bias_resize"],
        &["235"],
    );
    b.attribute(n, "epsilon", AttrValue::Float(1.0e-5));
    b.attribute(n, "axis", AttrValue::Int(-1));
    b.node_in("", 11, "Shape_41", "Shape", &["235"], &["239"]);
    let n = b.node_in("", 11, "Gather_42", "Gather", &["239", "240"], &["241"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_43", "Unsqueeze", &["241"], &["256"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in("", 11, "Shape_44", "Shape", &["235"], &["236"]);
    let n = b.node_in("", 11, "Gather_45", "Gather", &["236", "237"], &["238"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_46", "Unsqueeze", &["238"], &["255"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_47", "Concat", &["255", "256", "3583"], &["258"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Shape_48", "Shape", &["235"], &["242"]);
    b.node_in("", 11, "Slice_49", "Slice", &["242", "244", "245", "243"], &["246"]);
    let n = b.node_in("", 11, "Squeeze_50", "Squeeze", &["246"], &["247"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Unsqueeze_51", "Unsqueeze", &["247"], &["250"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_52", "Concat", &["3582", "250"], &["251"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_53", "Reshape", &["235", "251"], &["252"]);
    let n = b.node_in(
        "",
        11,
        "Gemm_54",
        "Gemm",
        &[
            "252",
            "transformer.h.0.attn.c_attn.weight_resize",
            "transformer.h.0.attn.c_attn.bias_resize",
        ],
        &["253"],
    );
    b.attribute(n, "alpha", AttrValue::Float(1.0));
    b.attribute(n, "beta", AttrValue::Float(1.0));
    b.attribute(n, "transA", AttrValue::Int(0));
    b.attribute(n, "transB", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_55", "Reshape", &["253", "258"], &["259"]);
    b.node_in("", 11, "Reshape_57", "Reshape", &["key.1", "308"], &["309"]);
    let n = b.node_in("", 11, "Transpose_58", "Transpose", &["309"], &["310"]);
    b.attribute(n, "perm", AttrValue::Ints(vec![0, 2, 3, 1]));
    let n = b.node_in("", 11, "Concat_59", "Concat", &["337", "310"], &["340"]);
    b.attribute(n, "axis", AttrValue::Int(-1));
    b.node_in("", 11, "Reshape_60", "Reshape", &["query.1", "284"], &["285"]);
    let n = b.node_in("", 11, "Transpose_61", "Transpose", &["285"], &["286"]);
    b.attribute(n, "perm", AttrValue::Ints(vec![0, 2, 1, 3]));
    b.node_in("", 11, "MatMul_62", "MatMul", &["286", "340"], &["346"]);
    b.node_in("", 11, "Div_63", "Div", &["346", "347"], &["348"]);
    b.node_in("", 11, "Shape_64", "Shape", &["348"], &["355"]);
    b.node_in("", 11, "Slice_65", "Slice", &["355", "357", "358", "356"], &["359"]);
    let n = b.node_in("", 11, "Squeeze_66", "Squeeze", &["359"], &["360"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Unsqueeze_67", "Unsqueeze", &["360"], &["371"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Unsqueeze_68", "Unsqueeze", &["360"], &["364"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in("", 11, "Shape_69", "Shape", &["348"], &["349"]);
    b.node_in("", 11, "Slice_70", "Slice", &["349", "351", "352", "350"], &["353"]);
    let n = b.node_in("", 11, "Squeeze_71", "Squeeze", &["353"], &["354"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in("", 11, "Sub_72", "Sub", &["360", "354"], &["361"]);
    let n = b.node_in("", 11, "Unsqueeze_73", "Unsqueeze", &["361"], &["363"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in(
        "",
        11,
        "Slice_74",
        "Slice",
        &["transformer.h.0.attn.bias_resize", "363", "364", "3587", "366"],
        &["367"],
    );
    b.node_in("", 11, "Slice_75", "Slice", &["367", "3588", "371", "3589", "373"], &["374"]);
    let n = b.node_in("", 11, "Cast_76", "Cast", &["374"], &["375"]);
    b.attribute(n, "to", AttrValue::Int(9));
    b.node_in("", 11, "Where_77", "Where", &["375", "348", "3590"], &["377"]);
    let n = b.node_in("", 11, "Softmax_78", "Softmax", &["377"], &["378"]);
    b.attribute(n, "axis", AttrValue::Int(3));
    let n = b.node_in("", 11, "Gather_79", "Gather", &["past_0", "338"], &["339"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_80", "Reshape", &["value.1", "332"], &["333"]);
    let n = b.node_in("", 11, "Transpose_81", "Transpose", &["333"], &["334"]);
    b.attribute(n, "perm", AttrValue::Ints(vec![0, 2, 1, 3]));
    let n = b.node_in("", 11, "Concat_82", "Concat", &["339", "334"], &["341"]);
    b.attribute(n, "axis", AttrValue::Int(-2));
    b.node_in("", 11, "MatMul_83", "MatMul", &["378", "341"], &["379"]);
    let n = b.node_in("", 11, "Transpose_84", "Transpose", &["379"], &["380"]);
    b.attribute(n, "perm", AttrValue::Ints(vec![0, 2, 1, 3]));
    b.node_in("", 11, "Reshape_85", "Reshape", &["380", "403"], &["404"]);
    b.node_in("", 11, "Shape_86", "Shape", &["404"], &["408"]);
    let n = b.node_in("", 11, "Gather_87", "Gather", &["408", "409"], &["410"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_88", "Unsqueeze", &["410"], &["425"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in("", 11, "Shape_89", "Shape", &["404"], &["405"]);
    let n = b.node_in("", 11, "Gather_90", "Gather", &["405", "406"], &["407"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_91", "Unsqueeze", &["407"], &["424"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_92", "Concat", &["424", "425", "3592"], &["427"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Shape_93", "Shape", &["404"], &["411"]);
    b.node_in("", 11, "Slice_94", "Slice", &["411", "413", "414", "412"], &["415"]);
    let n = b.node_in("", 11, "Squeeze_95", "Squeeze", &["415"], &["416"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Unsqueeze_96", "Unsqueeze", &["416"], &["419"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_97", "Concat", &["3591", "419"], &["420"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_98", "Reshape", &["404", "420"], &["421"]);
    let n = b.node_in(
        "",
        11,
        "Gemm_99",
        "Gemm",
        &[
            "421",
            "transformer.h.0.attn.c_proj.weight_resize",
            "transformer.h.0.attn.c_proj.bias_resize",
        ],
        &["422"],
    );
    b.attribute(n, "alpha", AttrValue::Float(1.0));
    b.attribute(n, "beta", AttrValue::Float(1.0));
    b.attribute(n, "transA", AttrValue::Int(0));
    b.attribute(n, "transB", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_100", "Reshape", &["422", "427"], &["428"]);
    b.node_in("", 11, "Add_101", "Add", &["218", "428"], &["429"]);
    let n = b.node_in(
        "",
        11,
        "LayerNormalization_102",
        "LayerNormalization",
        &["429", "transformer.h.0.ln_2.weight_resize", "transformer.h.0.ln_2.bias_resize"],
        &["440"],
    );
    b.attribute(n, "epsilon", AttrValue::Float(1.0e-5));
    b.attribute(n, "axis", AttrValue::Int(-1));
    b.node_in("", 11, "Shape_103", "Shape", &["440"], &["444"]);
    let n = b.node_in("", 11, "Gather_104", "Gather", &["444", "445"], &["446"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_105", "Unsqueeze", &["446"], &["461"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in("", 11, "Shape_106", "Shape", &["440"], &["441"]);
    let n = b.node_in("", 11, "Gather_107", "Gather", &["441", "442"], &["443"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_108", "Unsqueeze", &["443"], &["460"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_109", "Concat", &["460", "461", "3594"], &["463"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Shape_110", "Shape", &["440"], &["447"]);
    b.node_in("", 11, "Slice_111", "Slice", &["447", "449", "450", "448"], &["451"]);
    let n = b.node_in("", 11, "Squeeze_112", "Squeeze", &["451"], &["452"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Unsqueeze_113", "Unsqueeze", &["452"], &["455"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_114", "Concat", &["3593", "455"], &["456"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_115", "Reshape", &["440", "456"], &["457"]);
    let n = b.node_in(
        "",
        11,
        "Gemm_116",
        "Gemm",
        &["457", "transformer.h.0.mlp.c_fc.weight_resize", "transformer.h.0.mlp.c_fc.bias_resize"],
        &["458"],
    );
    b.attribute(n, "alpha", AttrValue::Float(1.0));
    b.attribute(n, "beta", AttrValue::Float(1.0));
    b.attribute(n, "transA", AttrValue::Int(0));
    b.attribute(n, "transB", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_117", "Reshape", &["458", "463"], &["464"]);
    b.node_in(CONTRIB, 1, "FastGelu_118", "FastGelu", &["464"], &["477"]);
    b.node_in("", 11, "Shape_119", "Shape", &["477"], &["481"]);
    let n = b.node_in("", 11, "Gather_120", "Gather", &["481", "482"], &["483"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_121", "Unsqueeze", &["483"], &["498"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in("", 11, "Shape_122", "Shape", &["477"], &["478"]);
    let n = b.node_in("", 11, "Gather_123", "Gather", &["478", "479"], &["480"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_124", "Unsqueeze", &["480"], &["497"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_125", "Concat", &["497", "498", "3596"], &["500"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Shape_126", "Shape", &["477"], &["484"]);
    b.node_in("", 11, "Slice_127", "Slice", &["484", "486", "487", "485"], &["488"]);
    let n = b.node_in("", 11, "Squeeze_128", "Squeeze", &["488"], &["489"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Unsqueeze_129", "Unsqueeze", &["489"], &["492"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_130", "Concat", &["3595", "492"], &["493"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_131", "Reshape", &["477", "493"], &["494"]);
    let n = b.node_in(
        "",
        11,
        "Gemm_132",
        "Gemm",
        &[
            "494",
            "transformer.h.0.mlp.c_proj.weight_resize",
            "transformer.h.0.mlp.c_proj.bias_resize",
        ],
        &["495"],
    );
    b.attribute(n, "alpha", AttrValue::Float(1.0));
    b.attribute(n, "beta", AttrValue::Float(1.0));
    b.attribute(n, "transA", AttrValue::Int(0));
    b.attribute(n, "transB", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_133", "Reshape", &["495", "500"], &["501"]);
    b.node_in("", 11, "Add_134", "Add", &["429", "501"], &["502"]);
    let n = b.node_in("", 11, "Unsqueeze_1236", "Unsqueeze", &["341"], &["344"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Transpose_1237", "Transpose", &["340"], &["342"]);
    b.attribute(n, "perm", AttrValue::Ints(vec![0, 1, 3, 2]));
    let n = b.node_in("", 11, "Unsqueeze_1238", "Unsqueeze", &["342"], &["343"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_1239", "Concat", &["343", "344"], &["present_0"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Split_56", "Split", &["259"], &["query.1", "key.1", "value.1"]);
    b.attribute(n, "axis", AttrValue::Int(2));
    b.attribute(n, "split", AttrValue::Ints(vec![4, 4, 4]));
    b.output("present_0");
    b.output("502");
    infer(sorted(b), 11)
}
/// `fusion/gpt2_one_layer` of the original's test data, node for node.
pub(super) fn gpt2_one_layer() -> (Graph, Vec<Weight<'static>>) {
    let mut b = Builder::named("gpt2_one_layer");
    b.input("input_ids", sym(DataType::I64, &["batch_size", "seq_len"]));
    b.weight("3426", DataType::I64, &[], i64s(&[0]));
    b.weight("3427", DataType::I64, &[], i64s(&[1]));
    b.weight("3428", DataType::I64, &[1], i64s(&[-1]));
    b.weight("3429", DataType::I64, &[1], i64s(&[-1]));
    b.weight("3430", DataType::I64, &[1], i64s(&[12]));
    b.weight("3434", DataType::I64, &[1], i64s(&[2]));
    b.weight("3435", DataType::I64, &[1], i64s(&[0]));
    b.weight("3436", DataType::I64, &[1], i64s(&[3]));
    b.f32_weight("3437", &[], &[-1.0e4]);
    b.weight("3438", DataType::I64, &[1], i64s(&[-1]));
    b.weight("3439", DataType::I64, &[1], i64s(&[4]));
    b.weight("3440", DataType::I64, &[1], i64s(&[-1]));
    b.weight("3441", DataType::I64, &[1], i64s(&[16]));
    b.weight("3442", DataType::I64, &[1], i64s(&[-1]));
    b.weight("3443", DataType::I64, &[1], i64s(&[4]));
    b.weight("288", DataType::I64, &[4], i64s(&[0, 0, 2, -1]));
    b.weight("177", DataType::I64, &[], i64s(&[1]));
    b.weight("217", DataType::I64, &[], i64s(&[0]));
    b.weight("220", DataType::I64, &[], i64s(&[1]));
    b.weight("223", DataType::I64, &[1], i64s(&[0]));
    b.weight("224", DataType::I64, &[1], i64s(&[-1]));
    b.weight("225", DataType::I64, &[1], i64s(&[9223372036854775807]));
    b.f32_weight("316", &[], &[std::f32::consts::SQRT_2]);
    b.weight("319", DataType::I64, &[1], i64s(&[0]));
    b.weight("320", DataType::I64, &[1], i64s(&[-2]));
    b.weight("321", DataType::I64, &[1], i64s(&[-1]));
    b.weight("325", DataType::I64, &[1], i64s(&[0]));
    b.weight("326", DataType::I64, &[1], i64s(&[-1]));
    b.weight("327", DataType::I64, &[1], i64s(&[9223372036854775807]));
    b.weight("335", DataType::I64, &[1], i64s(&[1]));
    b.weight("342", DataType::I64, &[1], i64s(&[1]));
    b.weight("372", DataType::I64, &[3], i64s(&[0, 0, -1]));
    b.weight("182", DataType::I64, &[2], i64s(&[-1, 0]));
    b.weight("375", DataType::I64, &[], i64s(&[0]));
    b.weight("378", DataType::I64, &[], i64s(&[1]));
    b.weight("381", DataType::I64, &[1], i64s(&[0]));
    b.weight("382", DataType::I64, &[1], i64s(&[-1]));
    b.weight("383", DataType::I64, &[1], i64s(&[9223372036854775807]));
    b.weight("411", DataType::I64, &[], i64s(&[0]));
    b.weight("414", DataType::I64, &[], i64s(&[1]));
    b.weight("417", DataType::I64, &[1], i64s(&[0]));
    b.weight("418", DataType::I64, &[1], i64s(&[-1]));
    b.weight("419", DataType::I64, &[1], i64s(&[9223372036854775807]));
    b.weight("448", DataType::I64, &[], i64s(&[0]));
    b.weight("451", DataType::I64, &[], i64s(&[1]));
    b.weight("454", DataType::I64, &[1], i64s(&[0]));
    b.weight("455", DataType::I64, &[1], i64s(&[-1]));
    b.weight("456", DataType::I64, &[1], i64s(&[9223372036854775807]));
    b.weight("312", DataType::I64, &[4], i64s(&[0, 0, 2, -1]));
    b.weight("264", DataType::I64, &[4], i64s(&[0, 0, 2, -1]));
    b.f32_weight(
        "h.0.attn.bias_resize",
        &[1, 1, 8, 8],
        &[
            1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0,
            1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0,
            1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 1.0, 1.0, 1.0,
            1.0, 1.0, 1.0, 1.0, 0.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
        ],
    );
    b.f32_weight(
        "h.0.attn.c_attn.bias_resize",
        &[12],
        &[
            0.48033914,
            -0.5254326,
            -0.42926455,
            -0.2059525,
            -0.1277338,
            -0.09542736,
            -0.35286078,
            -0.07646318,
            -0.045903143,
            -0.037528504,
            -0.0137644885,
            -0.18478283,
        ],
    );
    b.f32_weight(
        "h.0.attn.c_attn.weight_resize",
        &[4, 12],
        &[
            -0.4738484,
            -0.26136586,
            -0.09780374,
            -0.34988934,
            0.22432406,
            -0.042920556,
            0.41869533,
            0.17441125,
            -0.18825532,
            0.18357256,
            -0.58064836,
            -0.022514876,
            0.08742206,
            0.1473427,
            0.23870145,
            0.2884027,
            0.64908344,
            0.16965826,
            -0.06346885,
            0.40739733,
            -0.030709455,
            0.4110258,
            0.078968085,
            0.16783114,
            0.0038893644,
            0.06946629,
            0.3668052,
            -0.072610594,
            -0.14960581,
            0.020944256,
            -0.09378613,
            -0.13367423,
            0.06061395,
            0.22059144,
            -0.0351991,
            -0.18405692,
            0.2214996,
            -0.18843609,
            -0.014074507,
            0.42524403,
            0.24987127,
            -0.3139642,
            0.14036843,
            0.28541926,
            0.09709841,
            0.09935075,
            -0.012154421,
            0.25758165,
        ],
    );
    b.f32_weight(
        "h.0.attn.c_proj.bias_resize",
        &[4],
        &[0.15029159, -0.15426147, -0.14663069, -0.09912773],
    );
    b.f32_weight(
        "h.0.attn.c_proj.weight_resize",
        &[4, 4],
        &[
            0.31271818,
            -0.18741347,
            0.098024875,
            -0.03033928,
            -0.2441914,
            -0.19776976,
            -0.10981242,
            0.03465089,
            -0.4300631,
            0.15438755,
            0.05378212,
            -0.0095676575,
            0.041477125,
            -0.022861784,
            0.19028571,
            -0.0014934207,
        ],
    );
    b.f32_weight(
        "h.0.ln_1.bias_resize",
        &[4],
        &[-0.003677325, 0.027196737, -0.06404091, -0.0049628904],
    );
    b.f32_weight("h.0.ln_1.weight_resize", &[4], &[0.22322033, 0.18195866, 0.15343246, 0.19168256]);
    b.f32_weight(
        "h.0.ln_2.bias_resize",
        &[4],
        &[0.04247827, 0.032626733, 0.0044880672, 0.015759379],
    );
    b.f32_weight("h.0.ln_2.weight_resize", &[4], &[0.13096605, 0.20933688, 0.20659243, 1.2542268]);
    b.f32_weight(
        "h.0.mlp.c_fc.bias_resize",
        &[16],
        &[
            0.03961948,
            -0.08812532,
            -0.14024909,
            -0.033150904,
            -0.01605977,
            -0.0147047825,
            -0.19732018,
            0.12343803,
            -0.003439988,
            0.0073190243,
            -0.038716752,
            0.1870614,
            -0.068038024,
            -0.09193191,
            -0.07458716,
            -0.014410524,
        ],
    );
    b.f32_weight(
        "h.0.mlp.c_fc.weight_resize",
        &[4, 16],
        &[
            0.09420195,
            0.09824043,
            -0.032102212,
            0.067147315,
            -0.11544462,
            0.002601798,
            0.004777287,
            -0.13497317,
            -0.020366482,
            -0.04724137,
            0.15269932,
            0.09759153,
            -0.04553854,
            0.008376304,
            -0.0443807,
            0.07265908,
            -0.12645245,
            -0.06710183,
            0.030514386,
            -0.011940902,
            -0.046205122,
            -0.003122597,
            0.08560255,
            -0.08701846,
            -0.051691744,
            0.118724905,
            0.05870253,
            0.076632574,
            -0.048623163,
            -0.068385966,
            0.0478351,
            0.01738472,
            0.049611192,
            -0.037294436,
            -0.048338354,
            -0.0049954266,
            0.123120084,
            0.13786598,
            0.1650018,
            -0.010165284,
            -0.03187366,
            -0.100357994,
            0.05867383,
            -0.000572414,
            -0.07935756,
            -0.101102084,
            -0.083070315,
            -0.004505995,
            -0.011630606,
            0.15751988,
            0.25487122,
            -0.14827754,
            0.26784864,
            -0.17895824,
            -0.25707257,
            -0.09913184,
            -0.20690364,
            -0.10574491,
            -0.021644369,
            -0.03679305,
            0.23831676,
            0.27348986,
            -0.3158789,
            -0.24630892,
        ],
    );
    b.f32_weight(
        "h.0.mlp.c_proj.bias_resize",
        &[4],
        &[0.04502327, 0.032263055, -0.08854542, -0.008162474],
    );
    b.f32_weight(
        "h.0.mlp.c_proj.weight_resize",
        &[16, 4],
        &[
            -0.10660641,
            0.15278405,
            0.03310481,
            0.023700204,
            0.036397286,
            -0.059368346,
            0.084828384,
            -0.011294159,
            -0.07666593,
            0.008386842,
            -0.09474386,
            0.06704489,
            0.09239361,
            0.03167028,
            0.046798836,
            0.060812283,
            -0.03752035,
            0.06843158,
            0.0672589,
            -0.10048246,
            -0.10563356,
            0.025372984,
            0.03849645,
            -0.03381754,
            0.14420302,
            -0.025412591,
            0.03650458,
            -0.116917014,
            -0.07613208,
            0.064506054,
            0.038651288,
            -0.0841857,
            -0.12788413,
            -0.0063228626,
            0.04025699,
            -0.015634706,
            0.02017359,
            -0.13694195,
            -0.1139548,
            0.08059261,
            0.025209203,
            -0.02951205,
            0.070202455,
            -0.14624093,
            -0.026476737,
            0.11090184,
            0.121534,
            0.089687854,
            -0.018649785,
            -0.0050788657,
            -0.013320383,
            0.071739726,
            0.07502896,
            0.08377892,
            0.0438473,
            0.11949529,
            -0.020843485,
            -0.11320498,
            0.006057048,
            -0.05229599,
            -0.047212992,
            0.09728924,
            -0.026288299,
            -0.116405,
        ],
    );
    b.f32_weight(
        "wpe.weight_resize",
        &[8, 4],
        &[
            -0.01882072,
            -0.1974186,
            0.004026725,
            0.011346859,
            0.023959434,
            -0.053792033,
            -0.094878644,
            -0.012909378,
            0.0042160717,
            -0.084763914,
            0.05451493,
            -0.004668267,
            -0.00028336607,
            -0.073802635,
            0.10552647,
            0.0006516331,
            0.0076374277,
            -0.025090257,
            0.12695636,
            -0.0062536835,
            0.009602269,
            -0.03388517,
            0.13123271,
            -0.0038547362,
            0.0026787813,
            -0.020530066,
            0.11961327,
            -0.0029060536,
            0.0025307713,
            -0.0031787092,
            0.11741426,
            -0.0022430771,
        ],
    );
    b.f32_weight(
        "wte.weight_resize",
        &[20, 4],
        &[
            -0.11010301,
            -0.039266724,
            0.033107508,
            0.13382645,
            0.040340327,
            -0.048615035,
            0.046248693,
            -0.09900099,
            -0.12746179,
            0.047937956,
            0.18410145,
            -0.08931495,
            -0.09271405,
            -0.305332,
            0.21120381,
            -0.04194934,
            -0.05063773,
            -0.11109029,
            0.1057948,
            -0.100095615,
            0.011226525,
            -0.1511064,
            0.19035979,
            0.012968189,
            -0.083867446,
            0.031879574,
            0.06838713,
            -0.15410665,
            -0.12996386,
            -0.2115079,
            0.13152497,
            0.08767039,
            -0.079741806,
            -0.12479907,
            0.056255974,
            0.08003703,
            -0.040132973,
            0.052311186,
            0.122148275,
            -0.059319112,
            -0.039673608,
            -0.10401103,
            0.10352227,
            -0.15537524,
            0.01149669,
            -0.0029490476,
            0.032314133,
            0.05518324,
            0.061386205,
            -0.014965321,
            0.05657467,
            -0.08933078,
            0.04664114,
            -0.01130235,
            0.028327782,
            0.046350785,
            -0.032830767,
            -0.13524216,
            0.039317977,
            0.17516734,
            -0.0654567,
            -0.014818025,
            0.06285013,
            -0.034492522,
            -0.10872964,
            -0.15666676,
            0.09924976,
            0.1326873,
            -0.07616974,
            -0.082126535,
            0.13129173,
            0.035684172,
            -0.09134071,
            -0.029743716,
            0.16860081,
            0.11671097,
            -0.11315987,
            -0.04349894,
            0.092239045,
            -0.07529479,
        ],
    );
    b.node_in("", 11, "Shape_0", "Shape", &["input_ids"], &["176"]);
    let n = b.node_in("", 11, "Gather_1", "Gather", &["176", "177"], &["178"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_2", "Unsqueeze", &["178"], &["193"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_3", "Concat", &["3428", "193"], &["194"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Range_4", "Range", &["3426", "178", "3427"], &["189"]);
    let n = b.node_in("", 11, "Unsqueeze_5", "Unsqueeze", &["189"], &["190"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in("", 11, "Reshape_6", "Reshape", &["190", "194"], &["195"]);
    let n = b.node_in("", 11, "Gather_7", "Gather", &["wpe.weight_resize", "195"], &["197"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_8", "Reshape", &["input_ids", "182"], &["183"]);
    let n = b.node_in("", 11, "Gather_9", "Gather", &["wte.weight_resize", "183"], &["196"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Add_10", "Add", &["196", "197"], &["198"]);
    let n = b.node_in(
        "",
        11,
        "LayerNormalization_11",
        "LayerNormalization",
        &["198", "h.0.ln_1.weight_resize", "h.0.ln_1.bias_resize"],
        &["215"],
    );
    b.attribute(n, "epsilon", AttrValue::Float(1.0e-5));
    b.attribute(n, "axis", AttrValue::Int(-1));
    b.node_in("", 11, "Shape_12", "Shape", &["215"], &["219"]);
    let n = b.node_in("", 11, "Gather_13", "Gather", &["219", "220"], &["221"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_14", "Unsqueeze", &["221"], &["236"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in("", 11, "Shape_15", "Shape", &["215"], &["216"]);
    let n = b.node_in("", 11, "Gather_16", "Gather", &["216", "217"], &["218"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_17", "Unsqueeze", &["218"], &["235"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_18", "Concat", &["235", "236", "3430"], &["238"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Shape_19", "Shape", &["215"], &["222"]);
    b.node_in("", 11, "Slice_20", "Slice", &["222", "224", "225", "223"], &["226"]);
    let n = b.node_in("", 11, "Squeeze_21", "Squeeze", &["226"], &["227"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Unsqueeze_22", "Unsqueeze", &["227"], &["230"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_23", "Concat", &["3429", "230"], &["231"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_24", "Reshape", &["215", "231"], &["232"]);
    let n = b.node_in(
        "",
        11,
        "Gemm_25",
        "Gemm",
        &["232", "h.0.attn.c_attn.weight_resize", "h.0.attn.c_attn.bias_resize"],
        &["233"],
    );
    b.attribute(n, "alpha", AttrValue::Float(1.0));
    b.attribute(n, "beta", AttrValue::Float(1.0));
    b.attribute(n, "transA", AttrValue::Int(0));
    b.attribute(n, "transB", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_26", "Reshape", &["233", "238"], &["239"]);
    b.node_in("", 11, "Reshape_28", "Reshape", &["key.1", "288"], &["289"]);
    let n = b.node_in("", 11, "Transpose_29", "Transpose", &["289"], &["290"]);
    b.attribute(n, "perm", AttrValue::Ints(vec![0, 2, 3, 1]));
    b.node_in("", 11, "Reshape_30", "Reshape", &["query.1", "264"], &["265"]);
    let n = b.node_in("", 11, "Transpose_31", "Transpose", &["265"], &["266"]);
    b.attribute(n, "perm", AttrValue::Ints(vec![0, 2, 1, 3]));
    b.node_in("", 11, "MatMul_32", "MatMul", &["266", "290"], &["315"]);
    b.node_in("", 11, "Div_33", "Div", &["315", "316"], &["317"]);
    b.node_in("", 11, "Shape_34", "Shape", &["317"], &["324"]);
    b.node_in("", 11, "Slice_35", "Slice", &["324", "326", "327", "325"], &["328"]);
    let n = b.node_in("", 11, "Squeeze_36", "Squeeze", &["328"], &["329"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Unsqueeze_37", "Unsqueeze", &["329"], &["340"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Unsqueeze_38", "Unsqueeze", &["329"], &["333"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in("", 11, "Shape_39", "Shape", &["317"], &["318"]);
    b.node_in("", 11, "Slice_40", "Slice", &["318", "320", "321", "319"], &["322"]);
    let n = b.node_in("", 11, "Squeeze_41", "Squeeze", &["322"], &["323"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in("", 11, "Sub_42", "Sub", &["329", "323"], &["330"]);
    let n = b.node_in("", 11, "Unsqueeze_43", "Unsqueeze", &["330"], &["332"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in(
        "",
        11,
        "Slice_44",
        "Slice",
        &["h.0.attn.bias_resize", "332", "333", "3434", "335"],
        &["336"],
    );
    b.node_in("", 11, "Slice_45", "Slice", &["336", "3435", "340", "3436", "342"], &["343"]);
    let n = b.node_in("", 11, "Cast_46", "Cast", &["343"], &["344"]);
    b.attribute(n, "to", AttrValue::Int(9));
    b.node_in("", 11, "Where_47", "Where", &["344", "317", "3437"], &["346"]);
    let n = b.node_in("", 11, "Softmax_48", "Softmax", &["346"], &["347"]);
    b.attribute(n, "axis", AttrValue::Int(3));
    b.node_in("", 11, "Reshape_49", "Reshape", &["value.1", "312"], &["313"]);
    let n = b.node_in("", 11, "Transpose_50", "Transpose", &["313"], &["314"]);
    b.attribute(n, "perm", AttrValue::Ints(vec![0, 2, 1, 3]));
    b.node_in("", 11, "MatMul_51", "MatMul", &["347", "314"], &["348"]);
    let n = b.node_in("", 11, "Transpose_52", "Transpose", &["348"], &["349"]);
    b.attribute(n, "perm", AttrValue::Ints(vec![0, 2, 1, 3]));
    b.node_in("", 11, "Reshape_53", "Reshape", &["349", "372"], &["373"]);
    b.node_in("", 11, "Shape_54", "Shape", &["373"], &["377"]);
    let n = b.node_in("", 11, "Gather_55", "Gather", &["377", "378"], &["379"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_56", "Unsqueeze", &["379"], &["394"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in("", 11, "Shape_57", "Shape", &["373"], &["374"]);
    let n = b.node_in("", 11, "Gather_58", "Gather", &["374", "375"], &["376"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_59", "Unsqueeze", &["376"], &["393"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_60", "Concat", &["393", "394", "3439"], &["396"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Shape_61", "Shape", &["373"], &["380"]);
    b.node_in("", 11, "Slice_62", "Slice", &["380", "382", "383", "381"], &["384"]);
    let n = b.node_in("", 11, "Squeeze_63", "Squeeze", &["384"], &["385"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Unsqueeze_64", "Unsqueeze", &["385"], &["388"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_65", "Concat", &["3438", "388"], &["389"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_66", "Reshape", &["373", "389"], &["390"]);
    let n = b.node_in(
        "",
        11,
        "Gemm_67",
        "Gemm",
        &["390", "h.0.attn.c_proj.weight_resize", "h.0.attn.c_proj.bias_resize"],
        &["391"],
    );
    b.attribute(n, "alpha", AttrValue::Float(1.0));
    b.attribute(n, "beta", AttrValue::Float(1.0));
    b.attribute(n, "transA", AttrValue::Int(0));
    b.attribute(n, "transB", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_68", "Reshape", &["391", "396"], &["397"]);
    b.node_in("", 11, "Add_69", "Add", &["198", "397"], &["398"]);
    let n = b.node_in(
        "",
        11,
        "LayerNormalization_70",
        "LayerNormalization",
        &["398", "h.0.ln_2.weight_resize", "h.0.ln_2.bias_resize"],
        &["409"],
    );
    b.attribute(n, "epsilon", AttrValue::Float(1.0e-5));
    b.attribute(n, "axis", AttrValue::Int(-1));
    b.node_in("", 11, "Shape_71", "Shape", &["409"], &["413"]);
    let n = b.node_in("", 11, "Gather_72", "Gather", &["413", "414"], &["415"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_73", "Unsqueeze", &["415"], &["430"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in("", 11, "Shape_74", "Shape", &["409"], &["410"]);
    let n = b.node_in("", 11, "Gather_75", "Gather", &["410", "411"], &["412"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_76", "Unsqueeze", &["412"], &["429"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_77", "Concat", &["429", "430", "3441"], &["432"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Shape_78", "Shape", &["409"], &["416"]);
    b.node_in("", 11, "Slice_79", "Slice", &["416", "418", "419", "417"], &["420"]);
    let n = b.node_in("", 11, "Squeeze_80", "Squeeze", &["420"], &["421"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Unsqueeze_81", "Unsqueeze", &["421"], &["424"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_82", "Concat", &["3440", "424"], &["425"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_83", "Reshape", &["409", "425"], &["426"]);
    let n = b.node_in(
        "",
        11,
        "Gemm_84",
        "Gemm",
        &["426", "h.0.mlp.c_fc.weight_resize", "h.0.mlp.c_fc.bias_resize"],
        &["427"],
    );
    b.attribute(n, "alpha", AttrValue::Float(1.0));
    b.attribute(n, "beta", AttrValue::Float(1.0));
    b.attribute(n, "transA", AttrValue::Int(0));
    b.attribute(n, "transB", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_85", "Reshape", &["427", "432"], &["433"]);
    b.node_in(CONTRIB, 1, "FastGelu_86", "FastGelu", &["433"], &["446"]);
    b.node_in("", 11, "Shape_87", "Shape", &["446"], &["450"]);
    let n = b.node_in("", 11, "Gather_88", "Gather", &["450", "451"], &["452"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_89", "Unsqueeze", &["452"], &["467"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in("", 11, "Shape_90", "Shape", &["446"], &["447"]);
    let n = b.node_in("", 11, "Gather_91", "Gather", &["447", "448"], &["449"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "Unsqueeze_92", "Unsqueeze", &["449"], &["466"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_93", "Concat", &["466", "467", "3443"], &["469"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Shape_94", "Shape", &["446"], &["453"]);
    b.node_in("", 11, "Slice_95", "Slice", &["453", "455", "456", "454"], &["457"]);
    let n = b.node_in("", 11, "Squeeze_96", "Squeeze", &["457"], &["458"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Unsqueeze_97", "Unsqueeze", &["458"], &["461"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "Concat_98", "Concat", &["3442", "461"], &["462"]);
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_99", "Reshape", &["446", "462"], &["463"]);
    let n = b.node_in(
        "",
        11,
        "Gemm_100",
        "Gemm",
        &["463", "h.0.mlp.c_proj.weight_resize", "h.0.mlp.c_proj.bias_resize"],
        &["464"],
    );
    b.attribute(n, "alpha", AttrValue::Float(1.0));
    b.attribute(n, "beta", AttrValue::Float(1.0));
    b.attribute(n, "transA", AttrValue::Int(0));
    b.attribute(n, "transB", AttrValue::Int(0));
    b.node_in("", 11, "Reshape_101", "Reshape", &["464", "469"], &["470"]);
    b.node_in("", 11, "Add_102", "Add", &["398", "470"], &["471"]);
    let n = b.node_in("", 11, "Split_27", "Split", &["239"], &["query.1", "key.1", "value.1"]);
    b.attribute(n, "axis", AttrValue::Int(2));
    b.attribute(n, "split", AttrValue::Ints(vec![4, 4, 4]));
    b.output("471");
    infer(sorted(b), 11)
}
