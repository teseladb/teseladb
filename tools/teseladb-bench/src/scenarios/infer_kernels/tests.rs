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
    assert_eq!(count("BM_"), 4 * 18);
    let families = ["SGEMM/", "QGEMM/", "SYMMQGEMM/", "COMPUTESOFTMAXINPLACE/", "BM_"];
    assert_eq!(all.len(), families.iter().map(|f| count(f)).sum::<usize>());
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
    let names: HashSet<&str> = all.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names.len(), all.len(), "a name twice");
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
