//! The sqllogictest files of the vector functions (026 FR-050, FR-051), `teseladb-sqltest/slt/vector.slt`, run as
//! one shard runs a statement: parsed, planned, made physical and driven to its end over tables held in memory.

use teseladb_columns::account::MemoryAccount;
use teseladb_columns::array::Array;
use teseladb_sqlexec::memory::MemoryCatalogue;
use teseladb_sqlexec::operator::StatementEnv;
use teseladb_sqlplan::common::ScalarValue;
use teseladb_sqltest::slt::{double, run_file};

/// The rows of `sql`, each value as the reference's runner writes it, or the error's text.
fn run(catalogue: &MemoryCatalogue, sql: &str) -> Result<Vec<Vec<String>>, String> {
    let env = StatementEnv::new(1_700_000_000_000_000, 42, MemoryAccount::new(1 << 30));
    let (batches, _) = catalogue.run_in(sql, None, &env).map_err(|e| e.to_string())?;
    let mut rows = Vec::new();
    for batch in &batches {
        for row in 0..batch.num_rows() {
            let values = batch.columns().iter().map(|column| {
                let value =
                    ScalarValue::try_from_array(column.as_ref(), row).map_err(|e| e.to_string())?;
                Ok(match value {
                    _ if column.is_null(row) => "NULL".to_owned(),
                    ScalarValue::Float64(Some(v)) => double(v),
                    ScalarValue::Float32(Some(v)) => double(f64::from(v)),
                    other => other.to_string(),
                })
            });
            rows.push(values.collect::<Result<Vec<String>, String>>()?);
        }
    }
    Ok(rows)
}

#[test]
fn the_vector_file_passes() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../teseladb-sqltest/slt/vector.slt");
    let text = std::fs::read_to_string(path).expect("the file");
    let catalogue = MemoryCatalogue::new();
    let failures = run_file(&text, |sql| run(&catalogue, sql));
    assert!(failures.is_empty(), "{failures:#?}");
}
