use std::collections::HashSet;
use std::time::Duration;

use teseladb_json::Value;

use super::*;

/// The sizes of the shrunk cases: every kernel runs, in no time.
const TINY: usize = 5;

#[test]
fn the_cases_are_the_original_ones_with_its_names() {
    let all = cases();
    let count = |family: &str| all.iter().filter(|c| c.name.starts_with(family)).count();
    let named = |name: &str| all.iter().any(|c| c.name == name);
    // 4 captures of 27 products, 4 of 27 products by a vector, 2 of 27 with `B` packed and 12 large ones.
    assert_eq!(count("SGEMM/"), 4 * 27 + 4 * 27 + 2 * 27 + 12);
    assert_eq!(count("QGEMM/"), 6 * 19);
    let symm = SymmQgemm::new(QuantKernel::detect()).is_some();
    assert_eq!(count("SYMMQGEMM/"), if symm { 21 } else { 0 });
    assert_eq!(count("COMPUTESOFTMAXINPLACE/"), 2 * 16);
    // The casts of `f16` are registered on aarch64 only, as the original's.
    let casts = if cfg!(target_arch = "aarch64") { 2 * 2 } else { 0 };
    assert_eq!(count("BM_Convert"), casts);
    assert_eq!(count("BM_"), 4 * 18 + casts);
    assert_eq!(count("RoPE<float>/"), 4 * 2);
    assert_eq!(count("SCONV_NCHW/"), 23 + 17 + 3 + 4 + 8);
    assert_eq!(count("SCONV_NCHW_THREADED/"), 17 + 3);
    // The single kernels of the softmax, on the x86_64 machines that have them.
    let has = |name: &str| FloatKernel::by_name(name).is_some();
    let (avx, avx512) = (has("avx"), has("avx512f"));
    let per = |on: bool, ds: usize| if on { 6 * ds } else { 0 };
    assert_eq!(count("REDUCEMAXIMUMF32KERNELAVX/"), per(avx, 11));
    assert_eq!(count("COMPUTESOFTMAXOUTPUTF32KERNELAVX/"), per(avx, 11));
    assert_eq!(count("REDUCEMAXIMUMF32KERNELAVX512F/"), per(avx512, 11));
    assert_eq!(count("COMPUTESUMEXPF32KERNELAVX512F/"), per(avx512, 10));
    let families = [
        "SGEMM/",
        "QGEMM/",
        "SYMMQGEMM/",
        "COMPUTESOFTMAXINPLACE/",
        "BM_",
        "RoPE<float>/",
        "SCONV_NCHW/",
        "SCONV_NCHW_THREADED/",
        "REDUCEMAXIMUMF32KERNELAVX/",
        "COMPUTESOFTMAXOUTPUTF32KERNELAVX/",
        "REDUCEMAXIMUMF32KERNELAVX512F/",
        "COMPUTESUMEXPF32KERNELAVX512F/",
    ];
    assert_eq!(all.len(), families.iter().map(|f| count(f)).sum::<usize>());
    assert_eq!(cfg!(target_arch = "aarch64"), named("BM_ConvertF16ToF32/aligned:0/real_time"));
    assert_eq!(cfg!(target_arch = "aarch64"), named("BM_ConvertF32ToF16/aligned:1/real_time"));
    assert!(named("RoPE<float>/rotary_emb_dim:128/interleaved:0/real_time"));
    assert!(named("RoPE<float>/rotary_emb_dim:1024/interleaved:1/real_time"));
    assert!(named(
        "SCONV_NCHW/ResNet50/Rank:2/N:1/G:1/Cpg:3/Fpg:64/I:224/224/K:7/7/P:3/3/3/3/S:2/2/D:1/1/real_time"
    ));
    assert!(named(
        "SCONV_NCHW_THREADED/TeamsModel/Rank:2/N:1/G:960/Cpg:1/Fpg:1/I:378/378/K:3/3/P:1/1/1/1/S:1/1/D:1/1/real_time"
    ));
    assert!(named(
        "SCONV_NCHW/KleidiAiNhwcComparison_NchwBaseline/Rank:2/N:1/G:72/Cpg:1/Fpg:1/I:48/80/K:3/3/P:1/1/1/1/S:2/2/D:1/1/real_time"
    ));
    assert!(named(
        "SCONV_NCHW_THREADED/MobileClip/Rank:2/N:1/G:256/Cpg:1/Fpg:2/I:16/16/K:7/7/P:3/3/3/3/S:2/2/D:1/1/real_time"
    ));
    let conv_2d: Vec<&str> =
        all.iter().map(|c| c.name.as_str()).filter(|n| n.starts_with("SCONV_NCHW/2d/")).collect();
    assert_eq!(
        conv_2d[..2],
        [
            "SCONV_NCHW/2d/Rank:2/N:1/G:1/Cpg:3/Fpg:6/I:24/36/K:3/3/P:0/0/0/0/S:1/1/D:1/1/real_time",
            "SCONV_NCHW/2d/Rank:2/N:1/G:1/Cpg:3/Fpg:6/I:72/36/K:3/3/P:0/0/0/0/S:1/1/D:1/1/real_time",
        ]
    );
    assert_eq!(avx, named("REDUCEMAXIMUMF32KERNELAVX/ByteAligned:128/D:2000/real_time"));
    assert_eq!(avx512, named("COMPUTESUMEXPF32KERNELAVX512F/ByteAligned:4/D:3/real_time"));
    assert!(named("COMPUTESOFTMAXINPLACE/ByteAligned:64/N:240000/D:2000/Threads:8/real_time"));
    assert!(named("BM_GeluErfUnfusedExact/262144/real_time"));
    assert!(named("BM_SiluDispatch/1/real_time"));
    assert_eq!(all[0].name, "SGEMM/NORMAL_NoTrans/M:63/N:63/K:63/real_time");
    assert_eq!(all[1].name, "SGEMM/NORMAL_NoTrans/M:63/N:63/K:255/real_time");
    assert!(named("SGEMM/GEMV_TransB/M:1023/N:1/K:63/real_time"));
    assert!(named("SGEMM/PACKB_TransA/M:1023/N:1023/K:1023/real_time"));
    assert!(named("SGEMM/LLM/M:2048/N:11008/K:4096/real_time"));
    assert!(named(
        "QGEMM/SignedAUnsignedBNoPackB/M:3072/N:4096/K:1024/Batch:1/Threads:16/real_time"
    ));
    assert_eq!(
        symm,
        named("SYMMQGEMM/SignedActivation/M:512/N:64/K:512/Batch:12/Threads:6/real_time")
    );
    // `TeamsModel` lists one shape twice (its `Conv_38` and `Conv_59`), so the original registers that name twice in
    // each of its two captures; no other name repeats.
    let mut seen = HashSet::new();
    let twice: Vec<&str> =
        all.iter().map(|c| c.name.as_str()).filter(|n| !seen.insert(*n)).collect();
    let teams =
        "TeamsModel/Rank:2/N:1/G:1/Cpg:12/Fpg:72/I:48/80/K:1/1/P:0/0/0/0/S:1/1/D:1/1/real_time";
    assert_eq!(
        twice,
        [format!("SCONV_NCHW/{teams}"), format!("SCONV_NCHW_THREADED/{teams}")],
        "the names twice"
    );
}

#[test]
fn the_filter_keeps_the_cases_whose_name_holds_it() {
    let kept = selected(cases(), Some("Threads:4/"));
    assert!(!kept.is_empty());
    assert!(kept.iter().all(|c| c.name.contains("Threads:4/")));
    assert_eq!(selected(cases(), None).len(), cases().len());
}

#[test]
fn every_case_runs_once_shrunk_into_a_measure_file_of_the_contract() {
    let all = cases();
    let measured: Vec<Measured> =
        all.iter().map(|c| measure(&c.shrunk(TINY), 1, Duration::ZERO).expect(&c.name)).collect();
    let file = measure_file(&measured, "2026-12-06T10:00:00.000+00:00", "0.2.3 release abc", 6);
    let text = |k: &str| file.get(k).and_then(Value::as_str).map(str::to_owned);
    assert_eq!(text("kind").as_deref(), Some("embed-kernels"));
    assert_eq!(text("side").as_deref(), Some("teseladb"));
    assert_eq!(text("tool").as_deref(), Some("teseladb-bench"));
    assert_eq!(text("binary").as_deref(), Some("0.2.3 release abc"));
    assert_eq!(text("source_commit").as_deref(), Some(""));
    assert_eq!(text("arm_kernel").as_deref(), Some(""));
    assert_eq!(text("machine").as_deref(), Some(std::env::consts::ARCH));
    assert!(text("tool_version").is_some_and(|v| !v.is_empty()));
    assert_eq!(file.get("cores").and_then(Value::as_u64), Some(1));
    assert_eq!(file.get("cpu").and_then(Value::as_u64), Some(6));
    let out = file.get("cases").and_then(Value::as_array).expect("cases");
    assert_eq!(out.len(), all.len());
    for (case, entry) in all.iter().zip(out) {
        assert_eq!(entry.get("name").and_then(Value::as_str), Some(case.name.as_str()));
        assert_eq!(entry.get("iterations").and_then(Value::as_u64), Some(1), "{}", case.name);
        let reps = entry.get("repetitions").and_then(Value::as_array).expect("repetitions");
        assert_eq!(reps.len(), 1, "{}", case.name);
        let ns = |k: &str| reps[0].get(k).and_then(Value::as_f64);
        // One iteration of a shrunk case can fall within one tick of the clock (about 42 ns on AArch64), so 0 is a
        // valid reading here; a measure's repetitions last MIN_TIME.
        assert!(ns("real_ns").is_some_and(|v| v >= 0.0), "{}", case.name);
        assert!(ns("cpu_ns").is_some_and(|v| v >= 0.0), "{}", case.name);
    }
}

#[test]
fn the_iterations_grow_until_a_repetition_lasts_the_least_time() {
    let mut body: Body = Box::new(|| {
        std::thread::sleep(Duration::from_micros(200));
        Ok(())
    });
    let iterations = calibrate(&mut body, Duration::from_millis(20)).expect("runs");
    assert!(iterations > 1);
    let (elapsed, _) = timed(&mut body, iterations).expect("runs");
    assert!(elapsed >= Duration::from_millis(20));
}

#[test]
fn a_measured_case_gives_positive_times_per_iteration() {
    let case =
        cases().into_iter().find(|c| c.name.starts_with("BM_SiluDispatch/")).expect("a case");
    let m = measure(&case, 2, Duration::from_millis(5)).expect("runs");
    assert_eq!(m.repetitions.len(), 2);
    assert!(m.iterations > 1);
    assert!(m.repetitions.iter().all(|r| r.real_ns > 0.0 && r.cpu_ns > 0.0));
}

#[test]
fn a_buffer_starts_aligned_to_the_bytes_asked_and_not_to_twice_as_many() {
    for byte_aligned in [4, 8, 16, 32, 64, 128] {
        let buffer = vec![0.0f32; 3 + spare(byte_aligned, 4)];
        let start = restricted_start(&buffer, byte_aligned);
        let address = buffer[start..].as_ptr().addr();
        assert_eq!(address % byte_aligned, 0, "{byte_aligned}");
        assert_ne!(address % (2 * byte_aligned), 0, "{byte_aligned}");
        assert!(start + 3 <= buffer.len());
    }
}

#[test]
fn the_shrunk_conv_keeps_a_shape_that_convolves() {
    for case in cases().into_iter().filter(|c| c.name.starts_with("SCONV_")) {
        let small = case.shrunk(TINY);
        assert_eq!(small.name, case.name);
        let Kernel::Conv { args, .. } = small.kernel else { panic!("{}", case.name) };
        let shape = ConvShape::of(args);
        assert!(shape.groups <= TINY && shape.input.iter().all(|&i| i <= 7), "{}", case.name);
        assert!(shape.output().iter().all(|&o| o >= 1), "{}", case.name);
    }
}

#[test]
fn the_split_runs_every_task_on_the_calling_thread() {
    let pool = InTurn { threads: 8 };
    assert_eq!(pool.degree_of_parallelism(), 8);
    let mut done = [false; 3];
    let [a, b, c] = &mut done;
    let mut ta = || *a = true;
    let mut tb = || *b = true;
    let mut tc = || *c = true;
    pool.run(&mut [&mut ta, &mut tb, &mut tc]);
    assert_eq!(done, [true; 3]);
}

#[test]
fn the_binary_of_a_measure_names_its_version_profile_and_commit() {
    let profile = if cfg!(debug_assertions) { "debug" } else { "release" };
    assert_eq!(binary_of("0.2.3", Some("abc123")), format!("0.2.3 {profile} abc123"));
    assert_eq!(binary_of("0.2.3", Some("")), format!("0.2.3 {profile}"));
    assert_eq!(binary_of("0.2.3", None), format!("0.2.3 {profile}"));
}
