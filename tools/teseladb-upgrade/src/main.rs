//! `teseladb-upgrade --old <image of 0.2.2 by digest> --new <image of this checkout>
//! [--min-ratio 0.5] [--window-secs 10] [--keep]`: the rolling upgrade of a cluster of three nodes
//! from the published 0.2.2 to this checkout's binary, in Docker, with an MQL load checked at every
//! step (025 FR-056). `scripts/upgrade-check.sh` builds the new image and runs it. Without
//! `--keep` the containers, volumes and network go at the end, whatever happened; with it they stay
//! for a look after a failure.
#![forbid(unsafe_code)]

mod client;
mod docker;
mod load;
mod scenario;

use std::process::ExitCode;
use std::time::Duration;

/// The options of the command line.
#[derive(Debug)]
struct Args {
    cfg: scenario::Config,
    keep: bool,
}

fn parse(args: &[String]) -> Result<Args, String> {
    let (mut old, mut new, mut min_ratio, mut window, mut keep) = (None, None, 0.5, 10, false);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = || it.next().cloned().ok_or(format!("{a} takes a value"));
        match a.as_str() {
            "--old" => old = Some(value()?),
            "--new" => new = Some(value()?),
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
        return Err(format!("--old {old}: give the image of 0.2.2 by digest (name@sha256:...)"));
    }
    let new = new.ok_or("--new is needed")?;
    if !(0.0..=1.0).contains(&min_ratio) {
        return Err(format!("--min-ratio {min_ratio}: between 0 and 1"));
    }
    let window = Duration::from_secs(window.max(1));
    Ok(Args { cfg: scenario::Config { old, new, min_ratio, window }, keep })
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
    let result = scenario::Run::new(args.cfg).all();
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
    }
}
