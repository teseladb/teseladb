// Origin: 24d0850f75d29b9f3406734890bc05d14c300d19bac6c775c0d27d41b23e8eed
//! Tests of RotaryEmbedding translated from the original's `test/providers/cpu/llm/rotary_embedding_op_test.cc` (026
//! T257, FR-117, FR-128), part 2 of 3: each test keeps its name, data and expected values. What stays out is listed in
//! `llm/tests.rs`.

use crate::tests::support::OpTester;

// RotaryEmbeddingTest.RotaryEmbedding_NotInterleaved_LargeData_LlamaMSFT_4D_Input
#[test]
fn rotary_embedding_not_interleaved_large_data_llama_msft_4_d_input() {
    let batch_size: i64 = 2;
    let sequence_length: i64 = 8;
    let num_heads: i64 = 4;
    let head_size: i64 = 6;
    let rotary_embedding_dim: i64 = 0;
    let max_sequence_length: i64 = 16;
    let interleaved: i64 = 0;
    let input_data: Vec<f32> = vec![
        -1.0408, 0.9166, -1.3042, -1.1097, -1.2188, 1.1676, -1.019, 0.3157, -1.6036, 1.8493,
        0.0447, 1.5853, 0.1036, -0.3514, 0.2421, 0.6463, 0.873, -0.9276, 1.0311, -1.9557, -0.1482,
        1.7376, 2.2039, -0.6589, -1.0574, -0.1188, -0.9078, 0.3452, -0.5713, -0.2351, -0.5912,
        1.1312, 0.7562, -1.2023, -0.5833, -0.4407, 0.1766, 1.0224, -0.4826, -0.5421, -0.5342,
        -0.6413, 1.3314, -0.4498, 0.5493, 0.0539, 0.2601, 0.857, 1.0076, -0.7529, -0.225, -0.4327,
        -1.5071, -0.4586, -1.9791, 0.7787, -0.7749, -0.1398, 1.1414, -0.6354, 0.0352, -0.4765,
        -0.0409, 1.1993, 0.5374, -0.193, 2.5211, -0.0452, -0.3105, -0.9407, -0.0034, 1.5199,
        -0.848, 0.5266, 0.0299, -0.0498, 1.0651, 0.886, -1.4702, -0.2134, -0.8707, 1.6159, -0.2356,
        0.9444, 0.5937, 0.7203, 0.5061, 1.5192, -0.4897, 0.9231, 0.2654, -0.1441, 0.5407, -1.5476,
        0.6455, -1.1382, 0.464, -0.4986, 0.1289, 2.7631, 0.1405, 1.1191, 2.1134, -0.9754, 0.1757,
        -0.1319, -0.2735, 0.3355, -0.6008, -1.1164, 0.2577, -0.7226, -0.9244, 1.8737, 0.6052,
        1.1904, 1.2195, -0.047, -1.0914, 1.0223, 0.3152, 1.7528, -0.765, 1.8299, -0.2784, -0.2719,
        0.1885, 2.1432, 0.8527, 0.0965, -0.0625, 0.8269, 1.0122, -1.4482, -0.0644, 0.3215, 0.5908,
        -1.4197, 0.2113, 0.0306, 0.3604, 0.3166, -0.8975, -0.6393, -1.2944, -0.0243, -0.2354,
        -0.7087, 1.1566, 0.4296, 0.5599, -0.7776, 0.3339, 0.1759, 2.1108, 1.0702, 0.8279, -0.2969,
        0.712, -0.2068, -0.1548, 0.1553, 0.6207, -0.169, -0.5816, 1.2632, 0.0695, 1.1862, -1.1874,
        -0.7468, -0.932, -0.8579, -0.9647, -0.0991, 0.0195, 1.1213, -1.4873, -0.2043, -1.0466,
        -1.5772, -0.0489, 0.343, 0.1264, 0.1519, -1.3639, -1.6593, 1.8127, -1.4459, -0.2158,
        -0.9792, -1.4392, 0.6508, 0.8964, 0.5717, -0.239, 0.6983, -1.3416, 0.2715, -0.2852, 0.6051,
        0.2167, -0.2181, -1.6306, 1.4788, 0.2754, -0.0261, -0.4618, -0.5646, -1.0389, 0.5819,
        1.3697, 0.0002, 1.5333, -1.0556, -0.1254, 0.1527, -0.5996, -1.0962, 1.6327, 1.3951, 0.8784,
        0.3389, 1.2907, 0.3124, 0.7299, 1.422, 0.3375, 0.0438, 1.8698, -0.2635, -2.0799, -0.6313,
        0.409, -1.1458, 0.0784, -1.8848, -1.6165, 0.6179, 0.9905, -0.0729, 0.5054, -0.6681,
        -1.4382, 1.7547, -0.9605, -0.4558, -1.6105, 0.2979, 1.1537, -1.5604, 1.2779, -1.2514,
        0.6056, 0.5763, -3.3558, 0.2836, 0.6909, -0.7631, 2.4451, -0.35, 1.3289, -0.6494, 0.3478,
        1.0038, -0.2937, 0.9238, -1.2185, 0.4138, 0.5033, 0.9174, 1.8131, 1.4436, -0.4207, 0.022,
        -0.6807, -1.3306, 1.5646, 0.3338, 0.7105, 0.4683, -0.6179, 0.0818, -0.0488, -0.981,
        -1.3632, 0.0929, -1.7926, -0.2921, -0.4792, 0.6756, -0.3413, -0.2242, -0.2111, 0.6282,
        0.1667, -1.4055, 1.5895, 1.0838, -0.9077, -0.806, 0.7967, -2.9351, 2.4179, -0.4026, 0.6451,
        1.6845, -0.0901, 0.6106, 2.3603, 1.3908, -0.7917, -0.6734, -0.1213, -1.1116, -0.7401,
        -0.7879, 0.0606, -2.3337, -1.2603, -1.7245, -0.3533, -0.9421, -0.1776, 0.3992, -1.7142,
        -0.5319, -0.8848, 0.6513, 1.0002, -1.4699, -1.4254, 0.7013, 0.2414, 0.2551, -0.7457,
        0.3133, -1.0941, -0.3682, -0.0163, -0.0645, -0.8101, 0.1415, 0.0551, 0.5873, -0.5887,
        -1.4733, -0.8565, 0.74, -0.5033, 0.0553, 0.9265, -0.8652, -0.0288, -0.2209, 0.061, 0.6776,
        0.4361, -0.8052, 0.3955, 0.8988, 0.8238, 0.2262, 1.2912, 0.6488, 1.2114, 1.3569, 0.2983,
        0.4718, -1.1936, 0.7928, -0.8665, 0.9468, 1.1629, 0.0616, -1.3136, -0.2764, 0.0277,
        -0.1126, 0.2342, -0.5866, -1.8219, 1.1079, 0.5795, -1.4249,
    ];
    let position_ids: Vec<i64> = vec![0, 1, 2, 3, 4, 5, 6, 7, 0, 1, 2, 3, 4, 5, 6, 7];
    let cos_cache: Vec<f32> = vec![
        1.0, 1.0, 1.0, 0.5403, 0.9989, 1.0, -0.4161, 0.9957, 1.0, -0.99, 0.9903, 1.0, -0.6536,
        0.9828, 1.0, 0.2837, 0.9732, 0.9999, 0.9602, 0.9615, 0.9999, 0.7539, 0.9477, 0.9999,
        -0.1455, 0.9318, 0.9999, -0.9111, 0.914, 0.9998, -0.8391, 0.8942, 0.9998, 0.0044, 0.8725,
        0.9997, 0.8439, 0.8488, 0.9997, 0.9074, 0.8234, 0.9996, 0.1367, 0.7962, 0.9995, -0.7597,
        0.7673, 0.9995,
    ];
    let sin_cache: Vec<f32> = vec![
        0.0, 0.0, 0.0, 0.8415, 0.0464, 0.0022, 0.9093, 0.0927, 0.0043, 0.1411, 0.1388, 0.0065,
        -0.7568, 0.1846, 0.0086, -0.9589, 0.23, 0.0108, -0.2794, 0.2749, 0.0129, 0.657, 0.3192,
        0.0151, 0.9894, 0.3629, 0.0172, 0.4121, 0.4057, 0.0194, -0.544, 0.4477, 0.0215, -1.0,
        0.4887, 0.0237, -0.5366, 0.5286, 0.0259, 0.4202, 0.5675, 0.028, 0.9906, 0.605, 0.0302,
        0.6503, 0.6413, 0.0323,
    ];
    let output_data: Vec<f32> = vec![
        -1.0408,
        0.9166,
        -1.3042,
        -1.1097,
        -1.2188,
        1.1676,
        -2.1067517,
        0.31327865,
        -1.6070877,
        0.14168829,
        0.05929931,
        1.5817721,
        -0.6307886,
        -0.43081608,
        0.24608868,
        -0.17472194,
        0.83667135,
        -0.926559,
        -1.2659644,
        -2.2426312,
        -0.14391716,
        -1.5747358,
        1.9110712,
        -0.6598633,
        0.95236397,
        -0.0112946555,
        -0.90577817,
        0.57461756,
        -0.5834041,
        -0.24290708,
        -1.3206089,
        1.2350428,
        0.7608839,
        0.22580919,
        -0.30749154,
        -0.43248895,
        0.018108577,
        1.1298891,
        -0.47427896,
        -0.5698665,
        -0.23257557,
        -0.6474614,
        0.96833014,
        -0.5092994,
        0.53630435,
        0.91536504,
        0.10292061,
        0.8652087,
        1.0076,
        -0.7529,
        -0.225,
        -0.4327,
        -1.5071,
        -0.4586,
        -0.9516661,
        0.7248825,
        -0.7735021,
        -1.7409467,
        1.1762762,
        -0.63710475,
        -1.1051704,
        -0.52426803,
        -0.040070098,
        -0.46702138,
        0.49091765,
        -0.19317587,
        -2.3631563,
        -0.04428964,
        -0.32037935,
        1.2870202,
        -0.00964078,
        1.5178818,
        0.5165642,
        0.32092503,
        0.022280399,
        0.67431563,
        1.1439906,
        0.8862571,
        1.1323907,
        -0.1534929,
        -0.88081247,
        1.8682055,
        -0.27836794,
        0.93490195,
        0.9945352,
        0.827187,
        0.4941414,
        1.2928561,
        -0.27283606,
        0.92953634,
        1.2168583,
        -0.34260717,
        0.5578328,
        -0.99236786,
        0.5657436,
        -1.1299217,
        0.464,
        -0.4986,
        0.1289,
        2.7631,
        0.1405,
        1.1191,
        1.2528639,
        -0.9616366,
        0.1749619,
        1.7071605,
        -0.3184577,
        0.33588654,
        0.90705305,
        -1.0259075,
        0.24964309,
        -0.2456336,
        -1.0239153,
        1.8748082,
        -0.5925163,
        1.3303394,
        1.212855,
        0.13192372,
        -0.9155859,
        1.0302267,
        1.1788536,
        1.7740445,
        -0.76266164,
        -1.434566,
        0.049955368,
        -0.278479,
        0.1460113,
        2.1001372,
        0.8436842,
        -0.1533756,
        0.432111,
        0.83602643,
        1.0617416,
        -1.5548551,
        -0.046079427,
        0.025895655,
        0.16994405,
        -1.4203888,
        -0.048707128,
        0.31548163,
        0.37001735,
        0.37750882,
        -0.8407932,
        -0.633794,
        -1.2944,
        -0.0243,
        -0.2354,
        -0.7087,
        1.1566,
        0.4296,
        0.1544941,
        -0.8746857,
        0.33154556,
        0.5661946,
        2.0723975,
        1.0709345,
        -0.15644594,
        -0.28127337,
        0.7113322,
        0.83885896,
        -0.18165699,
        0.15836161,
        -0.79273057,
        -0.17700729,
        -0.5893103,
        -1.1629872,
        0.04536865,
        1.1824197,
        0.12682587,
        -0.5558714,
        -0.9311477,
        1.4593477,
        -1.0859663,
        -0.1071152,
        -0.19037113,
        1.3319672,
        -1.4701174,
        -0.07665846,
        -0.7606521,
        -1.5931052,
        -0.0045129247,
        0.7047306,
        0.14779232,
        0.15951703,
        -1.2170991,
        -1.6575035,
        2.009929,
        -0.91088676,
        -0.2256055,
        0.45272505,
        -1.8254611,
        0.6474763,
        0.8964,
        0.5717,
        -0.239,
        0.6983,
        -1.3416,
        0.2715,
        0.029437587,
        0.68009424,
        0.21344665,
        -0.35783523,
        -1.6007297,
        1.4792768,
        0.39879683,
        0.07031825,
        -0.46430218,
        0.48535126,
        -1.0368522,
        0.5799143,
        -1.2070577,
        0.017603582,
        1.5323075,
        1.2383087,
        -0.124155864,
        0.16266645,
        1.4477103,
        -1.239498,
        1.6297854,
        -0.45806006,
        0.660933,
        0.35294122,
        1.7297274,
        0.2264027,
        0.72935396,
        -0.8342308,
        0.400307,
        0.05167854,
        1.6189967,
        -0.36578935,
        -2.0649111,
        -1.1285963,
        0.32081735,
        -1.1725161,
        -0.34685457,
        -2.1023927,
        -1.6152376,
        0.51734364,
        0.33706868,
        -0.097301856,
        0.5054,
        -0.6681,
        -1.4382,
        1.7547,
        -0.9605,
        -0.4558,
        0.4429235,
        0.23827776,
        1.1564531,
        -2.19832,
        1.2903168,
        -1.2488619,
        -0.50986767,
        0.5097755,
        -3.3525186,
        0.43266615,
        0.74135214,
        -0.77752995,
        -2.3290186,
        -0.39487964,
        1.3223753,
        0.9879097,
        0.29584634,
        1.0124379,
        0.5051262,
        0.8150015,
        -1.2263896,
        -0.04818751,
        0.66517675,
        0.9069209,
        0.5354723,
        1.5614727,
        -0.40628746,
        -1.7323401,
        -0.33042926,
        -1.3350105,
        1.6331719,
        0.49080938,
        0.7093737,
        0.012512445,
        -0.50234926,
        0.09095727,
        -0.09782562,
        -0.35749578,
        -1.3586528,
        0.037975714,
        -2.0119822,
        -0.31265512,
        -0.4792,
        0.6756,
        -0.3413,
        -0.2242,
        -0.2111,
        0.6282,
        -0.8219496,
        -1.3618368,
        1.5912732,
        0.7258552,
        -0.9719167,
        -0.8025031,
        0.03457731,
        -2.98228,
        2.4106567,
        0.89196116,
        0.3702423,
        1.6948969,
        -0.10704289,
        0.71456516,
        2.3646772,
        -1.389605,
        -0.6992693,
        -0.65805805,
        -0.51700103,
        -1.1036673,
        -0.7200302,
        0.60677123,
        -0.14564368,
        -2.3400648,
        -1.2609267,
        -1.6374353,
        -0.357576,
        0.9412279,
        -0.5694753,
        0.3953444,
        -1.4640017,
        -0.78637683,
        -0.8657498,
        1.1043258,
        0.815473,
        -1.481167,
        -1.2422098,
        0.9026495,
        0.23664503,
        -0.7441679,
        -0.48284495,
        0.31691384,
        -1.0941,
        -0.3682,
        -0.0163,
        -0.0645,
        -0.8101,
        0.1415,
        1.2695524,
        0.6263955,
        -0.590328,
        -0.7496574,
        -0.82830715,
        0.73870486,
        0.9961495,
        0.05773197,
        0.9274499,
        -0.09764102,
        -0.02354985,
        -0.21691605,
        0.053223714,
        0.6161319,
        0.4302578,
        0.8057551,
        0.48571452,
        0.9016347,
        -0.04742384,
        -0.0013150722,
        1.2795306,
        -1.0475075,
        1.2323204,
        1.3680043,
        0.8448436,
        0.6584508,
        -1.2037061,
        -0.061122507,
        -0.7347638,
        0.9338144,
        1.0393904,
        0.05161367,
        -1.312016,
        -0.59031355,
        0.04356739,
        -0.12953417,
        -0.55132693,
        -0.74089724,
        -1.8002018,
        0.98911524,
        0.36194944,
        -1.4522682,
    ];
    run_tests!(
        &input_data,
        &position_ids,
        &cos_cache,
        &sin_cache,
        &output_data,
        batch_size,
        sequence_length,
        head_size,
        rotary_embedding_dim,
        num_heads,
        max_sequence_length,
        interleaved,
        true
    );
}

// RotaryEmbeddingTest.RotaryEmbedding_NotInterleaved_SmallData_LlamaMSFT
#[test]
fn rotary_embedding_not_interleaved_small_data_llama_msft() {
    let batch_size: i64 = 1;
    let sequence_length: i64 = 2;
    let num_heads: i64 = 3;
    let head_size: i64 = 6;
    let rotary_embedding_dim: i64 = 0;
    let max_sequence_length: i64 = 4;
    let interleaved: i64 = 0;
    let input_data: Vec<f32> = vec![
        -1.0408, 0.9166, -1.3042, -1.1097, -1.2188, 1.1676, 1.0076, -0.7529, -0.225, -0.4327,
        -1.5071, -0.4586, -0.8663, -0.2656, 0.1665, 0.7911, -0.932, -0.8579, -1.0574, -0.1188,
        -0.9078, 0.3452, -0.5713, -0.2351, -0.848, 0.5266, -1.2944, -0.0243, -0.2354, -0.7087,
        -0.9647, -0.0991, -0.2994, -0.065, -1.572, -1.3211,
    ];
    let position_ids: Vec<i64> = vec![0, 1];
    let cos_cache: Vec<f32> =
        vec![1.0, 1.0, 1.0, 0.5403, 0.9989, 1.0, -0.4161, 0.9957, 1.0, -0.99, 0.9903, 1.0];
    let sin_cache: Vec<f32> =
        vec![0.0, 0.0, 0.0, 0.8415, 0.0464, 0.0022, 0.9093, 0.0927, 0.0043, 0.1411, 0.1388, 0.0065];
    let output_data: Vec<f32> = vec![
        -1.0408, 0.9166, -1.3042, -1.1097, -1.2188, 1.1676, 1.0076, -0.7529, -0.225, -0.4327,
        -1.5071, -0.4586, -0.8663, -0.2656, 0.1665, 0.7911, -0.932, -0.8579, -0.8618, -0.0922,
        -0.9073, -0.7032, -0.5762, -0.2371, -0.4377, 0.537, -1.2929, -0.7267, -0.2107, -0.7115,
        -0.4666, -0.0261, -0.2965, -0.8469, -1.5749, -1.3217,
    ];
    run_tests!(
        &input_data,
        &position_ids,
        &cos_cache,
        &sin_cache,
        &output_data,
        batch_size,
        sequence_length,
        head_size,
        rotary_embedding_dim,
        num_heads,
        max_sequence_length,
        interleaved,
        false
    );
}

// RotaryEmbeddingTest.RotaryEmbedding_CustomRotaryDim_SmallData_Phi
#[test]
fn rotary_embedding_custom_rotary_dim_small_data_phi() {
    let batch_size: i64 = 1;
    let sequence_length: i64 = 2;
    let num_heads: i64 = 1;
    let head_size: i64 = 6;
    let rotary_embedding_dim: i64 = 4;
    let max_sequence_length: i64 = 2;
    let interleaved: i64 = 0;
    let input_data: Vec<f32> = vec![
        -1.0408, 0.9166, -1.3042, -1.1097, -1.2188, 1.1676, 1.0076, -0.7529, -0.225, -0.4327,
        -1.5071, -0.4586,
    ];
    let position_ids: Vec<i64> = vec![0, 1];
    let cos_cache: Vec<f32> = vec![1.0, 1.0, 1.0, 0.5403];
    let sin_cache: Vec<f32> = vec![0.0, 0.0, 0.0, 0.8415];
    let output_data: Vec<f32> = vec![
        -1.0408, 0.9166, -1.3042, -1.1097, -1.2188, 1.1676, 1.0076, -0.0427, -0.225, -0.8673,
        -1.5071, -0.4586,
    ];
    run_tests!(
        &input_data,
        &position_ids,
        &cos_cache,
        &sin_cache,
        &output_data,
        batch_size,
        sequence_length,
        head_size,
        rotary_embedding_dim,
        num_heads,
        max_sequence_length,
        interleaved,
        false
    );
}

// RotaryEmbeddingTest.RotaryEmbedding_NotInterleaved_NoPosIds_SmallData_LlamaMSFT
#[test]
fn rotary_embedding_not_interleaved_no_pos_ids_small_data_llama_msft() {
    let batch_size: i64 = 1;
    let sequence_length: i64 = 2;
    let num_heads: i64 = 3;
    let head_size: i64 = 6;
    let rotary_embedding_dim: i64 = 0;
    let max_sequence_length: i64 = 4;
    let interleaved: i64 = 0;
    let input_data: Vec<f32> = vec![
        -1.0408, 0.9166, -1.3042, -1.1097, -1.2188, 1.1676, 1.0076, -0.7529, -0.225, -0.4327,
        -1.5071, -0.4586, -0.8663, -0.2656, 0.1665, 0.7911, -0.932, -0.8579, -1.0574, -0.1188,
        -0.9078, 0.3452, -0.5713, -0.2351, -0.848, 0.5266, -1.2944, -0.0243, -0.2354, -0.7087,
        -0.9647, -0.0991, -0.2994, -0.065, -1.572, -1.3211,
    ];
    let cos_cache: Vec<f32> = vec![1.0, 1.0, 1.0, 0.5403, 0.9989, 1.0];
    let sin_cache: Vec<f32> = vec![0.0, 0.0, 0.0, 0.8415, 0.0464, 0.0022];
    let position_ids: Vec<i64> = vec![];
    let output_data: Vec<f32> = vec![
        -1.0408, 0.9166, -1.3042, -1.1097, -1.2188, 1.1676, 1.0076, -0.7529, -0.225, -0.4327,
        -1.5071, -0.4586, -0.8663, -0.2656, 0.1665, 0.7911, -0.932, -0.8579, -0.8618, -0.0922,
        -0.9073, -0.7032, -0.5762, -0.2371, -0.4377, 0.537, -1.2929, -0.7267, -0.2107, -0.7115,
        -0.4666, -0.0261, -0.2965, -0.8469, -1.5749, -1.3217,
    ];
    run_tests!(
        &input_data,
        &position_ids,
        &cos_cache,
        &sin_cache,
        &output_data,
        batch_size,
        sequence_length,
        head_size,
        rotary_embedding_dim,
        num_heads,
        max_sequence_length,
        interleaved,
        false
    );
}

// RotaryEmbeddingTest.RotaryEmbedding_Interleaved_NoPosIds_SmallData_LlamaMSFT
#[test]
fn rotary_embedding_interleaved_no_pos_ids_small_data_llama_msft() {
    let batch_size: i64 = 1;
    let sequence_length: i64 = 3;
    let num_heads: i64 = 2;
    let head_size: i64 = 4;
    let rotary_embedding_dim: i64 = 0;
    let max_sequence_length: i64 = 8;
    let interleaved: i64 = 1;
    let input_data: Vec<f32> = vec![
        -1.0408, 0.9166, -1.3042, -1.1097, -0.132, -0.2751, -0.235, 0.0937, -1.2188, 1.1676,
        -1.0574, -0.1188, -0.7396, -1.2425, -0.1752, 0.699, -0.811, 0.6737, -1.1233, -0.0919,
        -0.6861, 0.7202, 0.1963, 0.6142,
    ];
    let cos_cache: Vec<f32> = vec![1.0, 1.0, 0.5403, 0.9999, -0.4161, 0.9998];
    let sin_cache: Vec<f32> = vec![0.0, 0.0, 0.8415, 0.01, 0.9093, 0.02];
    let output_data: Vec<f32> = vec![
        -1.0408, 0.9166, -1.3042, -1.1097, -0.132, -0.2751, -0.235, 0.0937, -1.6411, -0.3948,
        -1.0561, -0.1294, 0.646, -1.2937, -0.1822, 0.6972, -0.2751, -1.0178, -1.1212, -0.1143,
        -0.3694, -0.9235, 0.184, 0.618,
    ];
    let position_ids: Vec<i64> = vec![];
    run_tests!(
        &input_data,
        &position_ids,
        &cos_cache,
        &sin_cache,
        &output_data,
        batch_size,
        sequence_length,
        head_size,
        rotary_embedding_dim,
        num_heads,
        max_sequence_length,
        interleaved,
        false
    );
}

// RotaryEmbeddingTest.RotaryEmbedding_PositionIds_ExceedsMaxSeqLen
#[test]
fn rotary_embedding_position_ids_exceeds_max_seq_len() {
    let batch_size: i64 = 1;
    let sequence_length: i64 = 1;
    let num_heads: i64 = 2;
    let head_size: i64 = 4;
    let max_sequence_length: i64 = 8;
    let hidden_size: i64 = num_heads * head_size;
    let mut test = OpTester::with_opset("RotaryEmbedding", 23);
    test.add_attribute_int("interleaved", 0);
    test.add_attribute_int("num_heads", num_heads);
    test.add_input::<f32>(
        &[batch_size as usize, sequence_length as usize, hidden_size as usize],
        &vec![1.0; hidden_size as usize],
    );
    test.add_input::<f32>(
        &[max_sequence_length as usize, head_size as usize / 2],
        &vec![1.0; max_sequence_length as usize * head_size as usize / 2],
    );
    test.add_input::<f32>(
        &[max_sequence_length as usize, head_size as usize / 2],
        &vec![0.0; max_sequence_length as usize * head_size as usize / 2],
    );
    test.add_input::<i64>(&[batch_size as usize, sequence_length as usize], &[2048]);
    test.add_output::<f32>(
        &[batch_size as usize, sequence_length as usize, hidden_size as usize],
        &vec![0.0; hidden_size as usize],
    );
    test.run_expect_failure("position_ids value 2048 at index 0 is out of range");
}

// RotaryEmbeddingTest.RotaryEmbedding_PositionIds_Negative
#[test]
fn rotary_embedding_position_ids_negative() {
    let batch_size: i64 = 1;
    let sequence_length: i64 = 1;
    let num_heads: i64 = 2;
    let head_size: i64 = 4;
    let max_sequence_length: i64 = 8;
    let hidden_size: i64 = num_heads * head_size;
    let mut test = OpTester::with_opset("RotaryEmbedding", 23);
    test.add_attribute_int("interleaved", 0);
    test.add_attribute_int("num_heads", num_heads);
    test.add_input::<f32>(
        &[batch_size as usize, sequence_length as usize, hidden_size as usize],
        &vec![1.0; hidden_size as usize],
    );
    test.add_input::<f32>(
        &[max_sequence_length as usize, head_size as usize / 2],
        &vec![1.0; max_sequence_length as usize * head_size as usize / 2],
    );
    test.add_input::<f32>(
        &[max_sequence_length as usize, head_size as usize / 2],
        &vec![0.0; max_sequence_length as usize * head_size as usize / 2],
    );
    test.add_input::<i64>(&[batch_size as usize, sequence_length as usize], &[-1]);
    test.add_output::<f32>(
        &[batch_size as usize, sequence_length as usize, hidden_size as usize],
        &vec![0.0; hidden_size as usize],
    );
    test.run_expect_failure("position_ids value -1 at index 0 is out of range");
}

// RotaryEmbeddingTest.RotaryEmbedding_PositionIds_OOB_InBatch
#[test]
fn rotary_embedding_position_ids_oob_in_batch() {
    let batch_size: i64 = 2;
    let sequence_length: i64 = 2;
    let num_heads: i64 = 2;
    let head_size: i64 = 4;
    let max_sequence_length: i64 = 8;
    let hidden_size: i64 = num_heads * head_size;
    let mut test = OpTester::with_opset("RotaryEmbedding", 23);
    test.add_attribute_int("interleaved", 0);
    test.add_attribute_int("num_heads", num_heads);
    test.add_input::<f32>(
        &[batch_size as usize, sequence_length as usize, hidden_size as usize],
        &vec![1.0; batch_size as usize * sequence_length as usize * hidden_size as usize],
    );
    test.add_input::<f32>(
        &[max_sequence_length as usize, head_size as usize / 2],
        &vec![1.0; max_sequence_length as usize * head_size as usize / 2],
    );
    test.add_input::<f32>(
        &[max_sequence_length as usize, head_size as usize / 2],
        &vec![0.0; max_sequence_length as usize * head_size as usize / 2],
    );
    test.add_input::<i64>(&[batch_size as usize, sequence_length as usize], &[0, 1, 2, 100]);
    test.add_output::<f32>(
        &[batch_size as usize, sequence_length as usize, hidden_size as usize],
        &vec![0.0; batch_size as usize * sequence_length as usize * hidden_size as usize],
    );
    test.run_expect_failure("position_ids value 100 at index 3 is out of range");
}

// RotaryEmbeddingTest.RotaryEmbedding_RejectsHiddenSizeOverflow
#[test]
fn rotary_embedding_rejects_hidden_size_overflow() {
    let mut test = OpTester::with_opset("RotaryEmbedding", 23);
    test.add_attribute_int("interleaved", 0);
    test.add_input::<f32>(&[0, 32768, 1, 65536], &[]);
    test.add_input::<f32>(&[0, 1, 32768], &[]);
    test.add_input::<f32>(&[0, 1, 32768], &[]);
    test.add_optional_input_edge::<i64>();
    test.add_output::<f32>(&[0, 32768, 1, 65536], &[]);
    test.run_expect_failure("overflows int32");
}

// RotaryEmbeddingTest.RotaryEmbedding_RejectsRank3HiddenSizeNotDivisibleByNumHeads
#[test]
fn rotary_embedding_rejects_rank3_hidden_size_not_divisible_by_num_heads() {
    let mut test = OpTester::with_opset("RotaryEmbedding", 23);
    test.add_attribute_int("num_heads", 2);
    test.add_attribute_int("interleaved", 0);
    test.add_input::<f32>(&[1, 1, 5], &[0.0, 0.0, 0.0, 0.0, 0.0]);
    test.add_input::<f32>(&[1, 1, 1], &[1.0]);
    test.add_input::<f32>(&[1, 1, 1], &[0.0]);
    test.add_optional_input_edge::<i64>();
    test.add_output::<f32>(&[1, 1, 5], &[0.0, 0.0, 0.0, 0.0, 0.0]);
    test.run_expect_failure("hidden_size=5 must be divisible by num_heads=2 for rank-3 input");
}
