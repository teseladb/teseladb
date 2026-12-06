//! `teseladb-upgrade --old <published image by digest> --new <image of this checkout>
//! [--scenario sql|embed] [--min-ratio 0.5] [--window-secs 10] [--keep]`: the rolling upgrade of a
//! cluster of three nodes to this checkout's binary, in Docker. The scenario `sql` (the default)
//! goes from the published 0.2.2 with an MQL load checked at every step (025 FR-056); the scenario
//! `embed` goes from the published version before this one and checks the catalog of embedding
//! models, the `autoEmbed` indexes and the operator sets across the versions (026 FR-012, FR-017,
//! FR-115, FR-118). `scripts/upgrade-check.sh` builds the new image and runs it. Without `--keep`
//! the containers, volumes and network go at the end, whatever happened; with it they stay for a
//! look after a failure.
#![forbid(unsafe_code)]

mod client;
mod docker;
mod embed;
// The small `graph` model of the server's tests, written by the importer from a graph of the format.
#[path = "../../../crates/teseladb-server/tests/common/graph_model.rs"]
mod graph_model;
mod load;
// The writer of the graph format the importer reads, shared with `teseladb-embed`'s tests.
#[path = "../../../crates/teseladb-embed/src/import/tests/onnx.rs"]
#[allow(dead_code, reason = "the tool writes one graph with the writer the tests share")]
mod onnx;
mod scenario;

use std::process::ExitCode;
use std::time::Duration;

/// Which upgrade runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scenario {
    /// 025's: from 0.2.2 under an MQL load.
    Sql,
    /// 026's: the catalog of models, the `autoEmbed` indexes and the operator sets.
    Embed,
}

/// The options of the command line.
#[derive(Debug)]
struct Args {
    scenario: Scenario,
    cfg: scenario::Config,
    keep: bool,
}

fn parse(args: &[String]) -> Result<Args, String> {
    let (mut old, mut new, mut min_ratio, mut window, mut keep) = (None, None, 0.5, 10, false);
    let mut which = Scenario::Sql;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = || it.next().cloned().ok_or(format!("{a} takes a value"));
        match a.as_str() {
            "--old" => old = Some(value()?),
            "--new" => new = Some(value()?),
            "--scenario" => {
                which = match value()?.as_str() {
                    "sql" => Scenario::Sql,
                    "embed" => Scenario::Embed,
                    other => return Err(format!("--scenario {other}: sql or embed")),
                };
            }
            "--min-ratio" => {
                min_ratio = value()?.parse::<f64>().map_err(|e| format!("--min-ratio: {e}"))?;
            }
            "--window-secs" => {
                window = value()?.parse::<u64>().map_err(|e| format!("--window-secs: {e}"))?;
            }
            "--keep" => keep = true,
            other => return Err(format!("unknown option {other}")),
        }
    }
    let old = old.ok_or("--old is needed")?;
    // The published image by its digest: a tag may move, the test is about that one build.
    if !old.contains("@sha256:") {
        return Err(format!("--old {old}: give the published image by digest (name@sha256:...)"));
    }
    let new = new.ok_or("--new is needed")?;
    if !(0.0..=1.0).contains(&min_ratio) {
        return Err(format!("--min-ratio {min_ratio}: between 0 and 1"));
    }
    let window = Duration::from_secs(window.max(1));
    Ok(Args { scenario: which, cfg: scenario::Config { old, new, min_ratio, window }, keep })
}

/// Runs the scenario of `args`.
fn run(args: &Args) -> Result<(), String> {
    match args.scenario {
        Scenario::Sql => scenario::Run::new(args.cfg.clone()).all(),
        Scenario::Embed => {
            let cfg = embed::Config { old: args.cfg.old.clone(), new: args.cfg.new.clone() };
            embed::all(&cfg, &graph_model::graph_file(embed::GRAPH))
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args = match parse(&args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("teseladb-upgrade: {e}");
            return ExitCode::from(2);
        }
    };
    let result = run(&args);
    if !args.keep {
        docker::remove();
    }
    match result {
        Ok(()) => {
            println!("== upgrade: every step passed");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("teseladb-upgrade: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn the_old_image_goes_by_digest_and_the_rest_has_defaults() {
        let a =
            parse(&args(&["--old", "teseladb/teseladb@sha256:ab", "--new", "t:local"])).unwrap();
        assert_eq!((a.cfg.min_ratio, a.cfg.window, a.keep), (0.5, Duration::from_secs(10), false));
        let e = parse(&args(&["--old", "teseladb/teseladb:0.2.2", "--new", "x"])).unwrap_err();
        assert!(e.contains("by digest"), "{e}");
        assert!(parse(&args(&["--new", "x"])).is_err());
        assert!(parse(&args(&["--old", "a@sha256:1", "--new", "x", "--min-ratio", "2"])).is_err());
        let kept =
            parse(&args(&["--old", "a@sha256:1", "--new", "x", "--keep", "--window-secs", "3"]));
        assert_eq!(kept.map(|a| (a.keep, a.cfg.window)), Ok((true, Duration::from_secs(3))));
        assert!(parse(&args(&["--bogus"])).is_err());
        let plain = parse(&args(&["--old", "a@sha256:1", "--new", "x"]));
        assert_eq!(plain.map(|a| a.scenario), Ok(Scenario::Sql), "025's scenario by default");
    }

    #[test]
    fn the_scenario_is_sql_or_embed() {
        let embed = parse(&args(&["--old", "a@sha256:1", "--new", "x", "--scenario", "embed"]));
        assert_eq!(embed.map(|a| a.scenario), Ok(Scenario::Embed));
        let e = parse(&args(&["--old", "a@sha256:1", "--new", "x", "--scenario", "other"]));
        assert!(e.is_err_and(|e| e.contains("sql or embed")));
    }
}
