//! `vector-sql` (011 SC-005, 026 T163, SC-009): over `--records` vectors of 768 dimensions (a million for the criteria)
//! with an `hnsw` index by the cosine distance, the top 10 of `order by v <=> … limit 10` through the index and by the
//! exact order of every row, each timed, and the recall@10 of the first against the second. SC-005 asks for a recall of at
//! least 0.95 and a p50 under 20 ms with 100 candidates; SC-009, for the index to be faster than the exact order. Against
//! `--target`, or a node of [`CORES`] cores of its own.
//!
//! The vectors come from a fixed seed, and the share of the 10 nearest computed here that the exact order gives is
//! reported too, so that a wrong order does not pass as the measure of the recall.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use teseladb_server::node::NodeConfig;
use teseladb_server::procs::NodeArgs;
use teseladb_server::rel::{Access, RelPortConfig};
use teseladb_types::Histogram;

use super::tables;
use super::ycsb_gen::Rng;
use super::{DataDir, keep_going, warm_up};
use crate::cli::Args;
use crate::client::{Client, Target, numbers};
use crate::report::{Report, Target as Goal};

const TABLE: &str = "vectors";
/// Dimensions of each vector (SC-005).
const DIMENSIONS: usize = 768;
/// Rows of a query and candidates the index looks at.
const LIMIT: usize = 10;
const CANDIDATES: usize = 100;
/// SC-005: recall@10 at least 0.95, p50 under 20 ms.
const RECALL: f64 = 0.95;
const P50_NS: f64 = 20_000_000.0;
/// Rows per insert.
const BATCH: u64 = 100;
/// Queries measured at least, whatever the duration.
const MIN_QUERIES: u64 = 20;
const SEED: u64 = 0x5645_4354;

/// The recipe of the scenario's node ([`crate::nodes`]).
pub const RECIPE: &str = "vector-sql";
/// The cores of that node.
const CORES: u16 = 2;
/// Longest wait for it to serve.
const NODE_READY: Duration = Duration::from_secs(600);

/// The configuration of the node of [`RECIPE`]: its ports on the loopback, its files in `--dir`.
///
/// # Errors
///
/// None: the recipe takes no parameter.
pub fn node_config(a: &NodeArgs) -> Result<NodeConfig, String> {
    let loopback = SocketAddr::from(([127, 0, 0, 1], 0));
    let access = Access { insecure: true, ..Access::default() };
    Ok(NodeConfig {
        cores: Some(CORES),
        rel: Some(RelPortConfig { addrs: vec![loopback], tls: None, access }),
        admin_listen: Some(loopback),
        data_dir: a.dir.clone(),
        ..NodeConfig::default()
    })
}

/// Vector `i` of the corpus: components drawn from the seed.
fn vector(seed: u64, i: u64) -> Vec<f64> {
    let mut rng = Rng::new(seed ^ i.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    (0..DIMENSIONS).map(|_| rng.below(2_001) as f64 / 1_000.0 - 1.0).collect()
}

fn cosine(a: &[f64], b: &[f64]) -> f64 {
    let dot: f64 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let na: f64 = a.iter().map(|x| x * x).sum::<f64>().sqrt();
    let nb: f64 = b.iter().map(|x| x * x).sum::<f64>().sqrt();
    dot / (na * nb)
}

/// The numbers of the `LIMIT` vectors of the corpus nearest to `q` by cosine, best first.
fn exact(corpus: &[Vec<f64>], q: &[f64]) -> Vec<i64> {
    let mut all: Vec<(f64, i64)> =
        corpus.iter().enumerate().map(|(i, v)| (cosine(v, q), i as i64)).collect();
    all.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    all.into_iter().take(LIMIT).map(|(_, i)| i).collect()
}

/// The share of `want` that `got` holds.
fn recall(got: &[i64], want: &[i64]) -> f64 {
    if want.is_empty() {
        return 1.0;
    }
    want.iter().filter(|w| got.contains(w)).count() as f64 / want.len() as f64
}

/// `v` as the text of a value of its type.
fn text_of(v: &[f64]) -> String {
    let parts: Vec<String> = v.iter().map(f64::to_string).collect();
    format!("'[{}]'", parts.join(","))
}

/// The statement: the `LIMIT` rows nearest to `q`.
fn nearest(q: &[f64]) -> String {
    format!("select id from {TABLE} order by v <=> {} limit {LIMIT}", text_of(q))
}

/// A session whose statements go through the index, or order every row.
fn session(addr: SocketAddr, indexed: bool) -> Result<Client, String> {
    let mut c = Client::connect(addr)?;
    match indexed {
        // Not the plan the costs would choose: the index is what is measured.
        true => c.run(&format!("set enable_seqscan = off; set hnsw.ef_search = {CANDIDATES}"))?,
        false => c.run("set enable_indexscan = off")?,
    }
    Ok(c)
}

/// What the scenario measured.
#[derive(Default)]
struct Measured {
    indexed: Histogram,
    exact: Histogram,
    /// Sums over the queries: the recall through the index and the share of the neighbours computed here that the exact
    /// order gives.
    recall: f64,
    agreement: f64,
    queries: u64,
}

fn measure(args: &Args, addr: SocketAddr) -> Result<Measured, String> {
    let corpus: Vec<Vec<f64>> = (0..args.records).map(|i| vector(SEED, i)).collect();
    let mut setup = Client::connect(addr)?;
    setup.run("create extension if not exists vector")?;
    tables::create(
        &mut setup,
        TABLE,
        &format!("id bigint primary key, v vector({DIMENSIONS}) not null"),
    )?;
    tables::load(&mut setup, TABLE, args.records, BATCH, |i| {
        format!("{i}, {}", text_of(&corpus[i as usize]))
    })?;
    setup.run(&format!("create index on {TABLE} using hnsw (v vector_cosine_ops)"))?;
    let (mut through, mut ordered) = (session(addr, true)?, session(addr, false)?);
    let mut n = 0;
    let mut next = || {
        n += 1;
        vector(SEED.rotate_left(17), n)
    };
    warm_up(args.warmup, || through.run(&nearest(&next())).map_err(String::from))?;
    let mut m = Measured::default();
    let start = Instant::now();
    while keep_going(m.queries, MIN_QUERIES, start.elapsed() >= args.duration) {
        let q = next();
        let sql = nearest(&q);
        let asked = Instant::now();
        let got = numbers(&through.query(&sql)?)?;
        m.indexed.record(asked.elapsed().as_nanos() as u64);
        let asked = Instant::now();
        let want = numbers(&ordered.query(&sql)?)?;
        m.exact.record(asked.elapsed().as_nanos() as u64);
        if want.len() != LIMIT.min(corpus.len()) {
            return Err(format!("the exact order gave {} rows: {want:?}", want.len()));
        }
        m.recall += recall(&got, &want);
        m.agreement += recall(&want, &exact(&corpus, &q));
        m.queries += 1;
    }
    Ok(m)
}

/// Runs the scenario.
pub fn run(args: &Args) -> Result<Report, String> {
    let m = match args.target.as_deref() {
        Some(target) => measure(args, Target::open(Some(target))?.addr()?)?,
        None => {
            let dir = DataDir::new(args.data.as_deref(), RECIPE)?;
            let node = crate::nodes::start(RECIPE, &dir.path, NODE_READY)?;
            let addr = node.rel_addrs().first().copied().ok_or("a node without a port of SQL");
            let measured = addr.map_err(str::to_owned).and_then(|addr| measure(args, addr));
            node.stop();
            measured?
        }
    };
    let queries = m.queries as f64;
    let mut report = Report::new("vector-sql");
    report.latency("vector_sql.index", &m.indexed, Some(P50_NS), None);
    report.latency("vector_sql.exact", &m.exact, None, None);
    let speedup = m.exact.percentile(50.0) as f64 / m.indexed.percentile(50.0).max(1) as f64;
    report.push("vector_sql.exact_over_index_p50", "ratio", speedup, Some(Goal::AtLeast(1.0)));
    let recalled = m.recall / queries;
    report.push("vector_sql.recall@10", "ratio", recalled, Some(Goal::AtLeast(RECALL)));
    report.push("vector_sql.exact_agreement", "ratio", m.agreement / queries, None);
    report.notes.push(format!(
        "{} vectors of {DIMENSIONS} dimensions, cosine, limit {LIMIT} with {CANDIDATES} candidates; recall against the \
         exact order of the same statement; exact_agreement is the share of the nearest computed by the bench in Float64 \
         that the exact order gives; target {}",
        args.records,
        args.target.as_deref().unwrap_or("a node of two cores")
    ));
    Ok(report)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn the_exact_neighbours_and_the_recall_follow_the_corpus() {
        let corpus: Vec<Vec<f64>> = (0..30).map(|i| vector(SEED, i)).collect();
        assert_eq!(corpus[0].len(), DIMENSIONS);
        assert_eq!(vector(SEED, 3), corpus[3]);
        let nearest = exact(&corpus, &corpus[7]);
        assert_eq!((nearest.len(), nearest[0]), (LIMIT, 7));
        assert_eq!(recall(&nearest, &nearest), 1.0);
        assert_eq!(recall(&nearest[..5], &nearest), 0.5);
        assert_eq!(recall(&[], &[]), 1.0);
    }

    #[test]
    fn the_statement_orders_by_the_cosine_distance_with_the_limit() {
        assert_eq!(
            nearest(&[0.5, -1.0]),
            "select id from vectors order by v <=> '[0.5,-1]' limit 10"
        );
    }
}
