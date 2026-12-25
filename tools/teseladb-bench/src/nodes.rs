//! The nodes a scenario starts with a configuration of its own, each in a process of its own (one node per process, D4,
//! 023 FR-034): this binary with [`NODE_PROCESS`] and the scenario's recipe runs the node; the scenario holds its
//! [`NodeProc`]. The local clusters without a recipe are `teseladb dev`'s members ([`crate::client::Target`]).

use std::path::Path;
use std::time::Duration;

use teseladb_server::node::NodeConfig;
use teseladb_server::procs::{NodeArgs, NodeProc, log_path, run_node_process};

use crate::client::{program_dir, text};
use crate::scenarios::vector;

pub use teseladb_server::procs::NODE_PROCESS;

/// This program's name: the node processes are this binary.
const PROGRAM: &str = "teseladb-bench";
/// Exit code of a node process with a recipe it does not know or cannot build.
const USAGE: i32 = 2;

/// What a recipe makes of a node process's arguments.
type Recipe = fn(&NodeArgs) -> Result<NodeConfig, String>;

/// The recipes, by name: what each makes of its arguments.
const RECIPES: &[(&str, Recipe)] = &[(vector::RECIPE, vector::node_config)];

/// The configuration of recipe `a.recipe`.
///
/// # Errors
///
/// An unknown recipe, or one that cannot be built.
pub fn config(a: &NodeArgs) -> Result<NodeConfig, String> {
    let (_, make) = RECIPES
        .iter()
        .find(|(name, _)| *name == a.recipe)
        .ok_or_else(|| format!("unknown recipe {}", a.recipe))?;
    make(a)
}

/// Runs a node process: `args` follow [`NODE_PROCESS`]. Returns its exit code.
pub fn run_process(args: &[String]) -> i32 {
    let made = NodeArgs::parse(args).and_then(|a| config(&a));
    match made {
        Ok(cfg) => run_node_process(args, &|_: &NodeArgs| cfg.clone()),
        Err(e) => {
            println!("error usage {e}");
            USAGE
        }
    }
}

/// Starts the node of `recipe` in a process of its own, which creates its cluster on the files of `dir`; it serves within
/// `ready` or it is stopped and that is the error.
///
/// # Errors
///
/// When it does not start or does not serve in time.
pub fn start(recipe: &str, dir: &Path, ready: Duration) -> Result<NodeProc, String> {
    let a =
        NodeArgs { recipe: recipe.to_owned(), dir: Some(dir.to_owned()), ..NodeArgs::default() };
    let program = program_dir()?.join(PROGRAM);
    let node = NodeProc::spawn(&program, &a.to_args(), Some(&log_path(recipe))).map_err(text)?;
    if node.wait_ready(ready) {
        return Ok(node);
    }
    node.stop();
    Err(format!("the node of {recipe} did not start"))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    use crate::scenarios::DataDir;

    fn args(recipe: &str) -> NodeArgs {
        NodeArgs { recipe: recipe.to_owned(), ..NodeArgs::default() }
    }

    #[test]
    fn the_recipe_makes_the_node_of_its_scenario() {
        let vectors = config(&args(vector::RECIPE)).unwrap();
        assert_eq!(vectors.cores, Some(2));
        assert!(vectors.rel.is_some_and(|r| r.access.insecure && r.tls.is_none()));
    }

    #[test]
    fn an_unknown_recipe_is_refused() {
        assert_eq!(config(&args("none")).unwrap_err(), "unknown recipe none");
        assert_eq!(run_process(&["none".to_owned()]), USAGE);
        assert_eq!(run_process(&[]), USAGE);
    }

    #[test]
    fn a_node_not_ready_in_time_is_stopped_with_the_error() {
        let dir = DataDir::new(None, "node").unwrap();
        let err = start(vector::RECIPE, &dir.path, Duration::ZERO).unwrap_err();
        assert!(err.contains("did not start"), "{err}");
    }
}
