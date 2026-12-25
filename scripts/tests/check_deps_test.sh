#!/usr/bin/env bash
# Tests of scripts/check-deps.sh (001 FR-012) on throwaway repositories: each case builds the
# smallest tree that triggers one check and asserts the exit code and the message.
#   scripts/tests/check_deps_test.sh
set -euo pipefail
cd "$(dirname "$0")/../.."

SCRIPT=$PWD/scripts/check-deps.sh
WORK=$(mktemp -d)
trap 'find "$WORK" -depth -delete' EXIT
passed=0
failed=0

# A clean repository: a lock file without external packages, a logic crate, an I/O crate and the
# simulator, which may do I/O only in `main.rs` and `cli.rs`.
fixture() {
  local dir=$WORK/$1
  mkdir -p "$dir/scripts" "$dir/crates/teseladb-types/src" "$dir/crates/teseladb-io/src" \
    "$dir/tools/teseladb-sim/src"
  cp "$SCRIPT" "$dir/scripts/check-deps.sh"
  cat > "$dir/Cargo.lock" <<'EOF'
version = 4

[[package]]
name = "teseladb-types"
version = "0.1.0"
EOF
  printf '[package]\nname = "teseladb-types"\n' > "$dir/crates/teseladb-types/Cargo.toml"
  printf '#![forbid(unsafe_code)]\npub fn f() {}\n' > "$dir/crates/teseladb-types/src/lib.rs"
  printf '[package]\nname = "teseladb-io"\n' > "$dir/crates/teseladb-io/Cargo.toml"
  # teseladb-io denies unsafe code: two of its modules may use it (UNSAFE_MODULES, 023 FR-016).
  printf '#![deny(unsafe_code)]\nuse std::fs;\nuse std::net::TcpStream;\nuse std::thread;\n' \
    > "$dir/crates/teseladb-io/src/lib.rs"
  printf '[package]\nname = "teseladb-sim"\n' > "$dir/tools/teseladb-sim/Cargo.toml"
  printf '#![forbid(unsafe_code)]\nfn main() { std::process::exit(0) }\n' > "$dir/tools/teseladb-sim/src/main.rs"
  printf '#![forbid(unsafe_code)]\npub fn run() {}\n' > "$dir/tools/teseladb-sim/src/lib.rs"
  echo "$dir"
}

# expect NAME DIR CODE PATTERN: runs the script in DIR and checks its exit code and output.
expect() {
  local name=$1 dir=$2 code=$3 pattern=$4 out rc=0
  out=$("$dir/scripts/check-deps.sh" 2>&1) || rc=$?
  if [[ $rc -eq $code ]] && grep -Eq -- "$pattern" <<<"$out"; then
    passed=$((passed + 1))
  else
    failed=$((failed + 1))
    echo "FAILED: $name (exit $rc, expected $code; /$pattern/ in output)"
    echo "  | ${out//$'\n'/$'\n'  | }"
  fi
}

d=$(fixture clean)
expect "clean repository" "$d" 0 "^check-deps: OK$"

d=$(fixture external)
cat >> "$d/Cargo.lock" <<'EOF'

[[package]]
name = "serde"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
EOF
expect "external package in Cargo.lock" "$d" 1 "external package: serde"

d=$(fixture git-source)
printf '\n[[package]]\nname = "foo"\nversion = "0.1.0"\nsource = "git+https://example.com/foo"\n' >> "$d/Cargo.lock"
expect "git package in Cargo.lock" "$d" 1 "external package: foo"

# The generic crates are members of the workspace, used by path from crates/ (001 FR-023, D-169,
# constitution 3.4.0, principle V; owner, 14-11-2026). A package from any registry, the private one of
# viuzi included, from git or from a path outside the workspace is a finding.
REGISTRY_SOURCE="sparse+https://git.viuzi.com/api/packages/viuzi/cargo/"
generic() { # dir dependency [source]: the workspace takes teseladb-json with that dependency
  local d=$1 dep=$2 source=${3:-}
  mkdir -p "$d/crates/teseladb-json/src"
  printf '[package]\nname = "teseladb-json"\n' > "$d/crates/teseladb-json/Cargo.toml"
  printf '#![forbid(unsafe_code)]\npub fn f() {}\n' > "$d/crates/teseladb-json/src/lib.rs"
  printf '\n[[package]]\nname = "teseladb-json"\nversion = "0.1.0"\n' >> "$d/Cargo.lock"
  [[ -z $source ]] || printf 'source = "%s"\n' "$source" >> "$d/Cargo.lock"
  printf '[workspace]\nmembers = ["crates/*"]\n\n[workspace.dependencies]\nteseladb-json = %s\n' "$dep" > "$d/Cargo.toml"
}
d=$(fixture generic)
generic "$d" '{ path = "crates/teseladb-json" }'
printf '\n[dependencies]\nteseladb-json = { workspace = true }\n' >> "$d/crates/teseladb-types/Cargo.toml"
expect "a generic crate of the workspace by path" "$d" 0 "^check-deps: OK$"

d=$(fixture generic-registry)
generic "$d" '{ version = "0.1.0", registry = "viuzi" }' "$REGISTRY_SOURCE"
expect "a crate of the private registry" "$d" 1 "Cargo.lock: external package: teseladb-json"

d=$(fixture generic-crates-io)
generic "$d" '{ version = "0.1.0" }' "registry+https://github.com/rust-lang/crates.io-index"
expect "a crate from crates.io" "$d" 1 "Cargo.lock: external package: teseladb-json"

d=$(fixture generic-git)
generic "$d" '{ git = "https://example.com/crates" }' "git+https://example.com/crates#0"
expect "a crate from git" "$d" 1 "Cargo.lock: external package: teseladb-json"

d=$(fixture generic-outside-path)
generic "$d" '{ path = "../../other-repository/crates/bson" }'
expect "a workspace dependency by a path outside the workspace" "$d" 1 \
  "Cargo.toml: teseladb-json: path outside the workspace \(../../other-repository/crates/bson\)"

d=$(fixture generic-member-path)
generic "$d" '{ path = "crates/teseladb-json" }'
printf '\n[dependencies]\nteseladb-json = { path = "../../../elsewhere/teseladb-json" }\n' >> "$d/crates/teseladb-types/Cargo.toml"
expect "a member with a path outside the workspace" "$d" 1 \
  "crates/teseladb-types/Cargo.toml: teseladb-json: path outside the workspace \(../../../elsewhere/teseladb-json\)"

d=$(fixture outside)
printf '\n[[package]]\nname = "foo"\nversion = "0.1.0"\n' >> "$d/Cargo.lock"
expect "a path package outside the workspace" "$d" 1 "Cargo.lock: package outside the workspace: foo"

for api in "std::fs::read" "std::net::TcpListener" "std::thread::spawn" "std::time::Instant" \
  "std::time::SystemTime" "std::process::exit" "std::env::var" "std::io::stdin" "std::io::stdout"; do
  d=$(fixture "api-${api//:/_}")
  printf 'pub fn g() {\n    let _ = %s;\n}\n' "$api" >> "$d/crates/teseladb-types/src/lib.rs"
  expect "$api in a logic crate" "$d" 1 "crates/teseladb-types/src/lib.rs:4: .*${api}"
done

d=$(fixture grouped-import)
printf 'use std::{\n    collections::HashMap,\n    fs,\n};\n' >> "$d/crates/teseladb-types/src/lib.rs"
expect "grouped import of std::fs" "$d" 1 "crates/teseladb-types/src/lib.rs:5: +fs,"

d=$(fixture grouped-io)
printf 'use std::io::{Read, stdout};\n' >> "$d/crates/teseladb-types/src/lib.rs"
expect "grouped import of stdout" "$d" 1 "crates/teseladb-types/src/lib.rs:3: .*stdout"

d=$(fixture io-crate-is-free)
printf 'use std::env;\nuse std::process;\n' >> "$d/crates/teseladb-io/src/lib.rs"
expect "I/O allowed in an I/O crate" "$d" 0 "^check-deps: OK$"

d=$(fixture depends-on-io)
printf '[dependencies]\nteseladb-io = { path = "../teseladb-io" }\n' >> "$d/crates/teseladb-types/Cargo.toml"
expect "logic crate depending on an I/O crate" "$d" 1 "teseladb-types depends on the I/O crate teseladb-io"

d=$(fixture sim-lib-io)
printf 'pub fn h() { let _ = std::fs::read("x"); }\n' >> "$d/tools/teseladb-sim/src/lib.rs"
expect "I/O in the simulator outside main.rs and cli.rs" "$d" 1 "tools/teseladb-sim/src/lib.rs:3: "

d=$(fixture git-in-engine)
mkdir -p "$d/crates/teseladb-multiraft/src"
printf '[package]\nname = "teseladb-multiraft"\n' > "$d/crates/teseladb-multiraft/Cargo.toml"
printf 'pub struct Core;\n\npub fn f(o: Oid) {}\n' > "$d/crates/teseladb-multiraft/src/lib.rs"
expect "Git type in the Multi-Raft engine" "$d" 1 "crates/teseladb-multiraft/src/lib.rs:3: .*Oid"

d=$(fixture testkv-linked)
printf '[dependencies]\nteseladb-testkv = { path = "../teseladb-testkv" }\n' >> "$d/crates/teseladb-types/Cargo.toml"
expect "test state machine in [dependencies]" "$d" 1 "teseladb-types depends on teseladb-testkv"

d=$(fixture testkv-dev)
printf '[dev-dependencies]\nteseladb-testkv = { path = "../teseladb-testkv" }\n' >> "$d/crates/teseladb-types/Cargo.toml"
expect "test state machine in [dev-dependencies]" "$d" 0 "^check-deps: OK$"

d=$(fixture rel-testkit-linked)
printf '[dependencies]\nteseladb-rel-testkit.workspace = true\n' >> "$d/crates/teseladb-types/Cargo.toml"
expect "the session in memory in [dependencies]" "$d" 1 "teseladb-types depends on teseladb-rel-testkit"

d=$(fixture rel-testkit-fuzz)
mkdir -p "$d/crates/teseladb-rel-testkit/src"
printf '#![forbid(unsafe_code)]\npub mod fuzz;\n' > "$d/crates/teseladb-rel-testkit/src/lib.rs"
printf 'use std::time::Instant;\n' > "$d/crates/teseladb-rel-testkit/src/fuzz.rs"
printf 'use std::thread;\n' > "$d/tools/teseladb-sim/src/sql_session.rs"
expect "the clock of the fuzzing and the threads of the simulated sessions" "$d" 0 "^check-deps: OK$"
printf 'use std::time::Instant;\n' > "$d/crates/teseladb-rel-testkit/src/store.rs"
expect "the clock in another file of the session in memory" "$d" 1 "crates/teseladb-rel-testkit/src/store.rs:1: "

d=$(fixture unsafe-binary)
printf 'fn main() {}\n' > "$d/tools/teseladb-sim/src/main.rs"
expect "a binary that does not forbid unsafe code" "$d" 1 \
  "tools/teseladb-sim/src/main.rs: no #!\[forbid\(unsafe_code\)\]"

d=$(fixture unsafe-sys)
mkdir -p "$d/crates/teseladb-sys/src"
printf '[package]\nname = "teseladb-sys"\n' > "$d/crates/teseladb-sys/Cargo.toml"
printf '#![deny(unsafe_code)]\npub fn f() {}\n' > "$d/crates/teseladb-sys/src/lib.rs"
expect "teseladb-sys may use unsafe code" "$d" 0 "^check-deps: OK$"

d=$(fixture several)
printf 'pub fn g() {\n    let _ = std::env::var("A");\n    let _ = std::fs::read("b");\n}\n' \
  >> "$d/crates/teseladb-types/src/lib.rs"
printf 'use std::sync::Mutex;\n' >> "$d/crates/teseladb-io/src/lib.rs"
out=$("$d/scripts/check-deps.sh" 2>&1 || true)
if [[ $(grep -c "^check-deps: " <<<"$out") -eq 3 ]]; then
  passed=$((passed + 1))
else
  failed=$((failed + 1))
  echo "FAILED: one message per finding"
  echo "  | ${out//$'\n'/$'\n'  | }"
fi

# No lock shared between threads in the crates of the hot path (012 FR-008): a `Mutex`, an
# `RwLock` or a `Condvar` there is a finding; in another crate, or only in a comment, it is not.
for lock in "std::sync::Mutex" "std::sync::{Arc, RwLock}" "std::sync::Condvar"; do
  d=$(fixture "lock-$(tr -c 'a-zA-Z' '-' <<<"$lock")")
  printf 'use %s;\n' "$lock" >> "$d/crates/teseladb-io/src/lib.rs"
  expect "$lock in a hot-path crate" "$d" 1 "crates/teseladb-io/src/lib.rs:[0-9]+: .*\\(a lock in a hot-path crate\\)"
done
# Cryptography runs on every authenticated or encrypted operation (D-090: a generator per thread),
# and Raft and its log on every write: their crates are on the hot path (001 FR-023).
for crate in teseladb-crypto teseladb-raft teseladb-raftlog; do
  d=$(fixture "lock-$crate")
  mkdir -p "$d/crates/$crate/src"
  printf '[package]\nname = "%s"\n' "$crate" > "$d/crates/$crate/Cargo.toml"
  printf '#![forbid(unsafe_code)]\nuse std::sync::Mutex;\n' > "$d/crates/$crate/src/lib.rs"
  expect "a lock in $crate" "$d" 1 "crates/$crate/src/lib.rs:2: .*\\(a lock in a hot-path crate\\)"
done
d=$(fixture test-threads)
printf '#[cfg(test)]\nmod tests {\n    fn t() {\n        std::thread::spawn(|| ());\n    }\n}\n' \
  >> "$d/crates/teseladb-types/src/lib.rs"
expect "threads in the tests of a logic crate" "$d" 0 "^check-deps: OK$"

d=$(fixture io-after-test)
printf '#[cfg(test)]\nfn helper() {}\npub fn g() {\n    let _ = std::fs::read("x");\n}\n' \
  >> "$d/crates/teseladb-types/src/lib.rs"
expect "I/O after a test item" "$d" 1 "crates/teseladb-types/src/lib.rs:6: .*std::fs::read"

d=$(fixture unsafe-module)
mkdir -p "$d/crates/teseladb-lsm/src"
printf '[package]\nname = "teseladb-lsm"\n' > "$d/crates/teseladb-lsm/Cargo.toml"
printf '#![deny(unsafe_code)]\nmod skiplist;\n' > "$d/crates/teseladb-lsm/src/lib.rs"
printf '#![allow(unsafe_code)]\npub fn f() {}\n' > "$d/crates/teseladb-lsm/src/skiplist.rs"
expect "a module of D-151 allows unsafe code" "$d" 0 "^check-deps: OK$"
printf '#![forbid(unsafe_code)]\nmod skiplist;\n' > "$d/crates/teseladb-lsm/src/lib.rs"
expect "the crate of a module of D-151 denies unsafe code" "$d" 1 \
  "crates/teseladb-lsm/src/lib.rs: no #!\\[deny\\(unsafe_code\\)\\]"

d=$(fixture unsafe-elsewhere)
printf '#![allow(unsafe_code)]\npub fn g() {}\n' > "$d/crates/teseladb-types/src/other.rs"
expect "unsafe code allowed outside the modules of D-151" "$d" 1 \
  "crates/teseladb-types/src/other.rs: allows unsafe code outside the modules of D-151"

d=$(fixture lock-elsewhere)
printf 'use std::sync::Mutex;\n' >> "$d/crates/teseladb-types/src/lib.rs"
printf '// A Mutex would hold up the core.\n' >> "$d/crates/teseladb-io/src/lib.rs"
expect "a lock outside the hot path, or in a comment" "$d" 0 "^check-deps: OK$"

# The engine without its default features and without TLS, DNS, DPDK or hwloc in every manifest
# that takes it (023 FR-002, SC-015).
engine_dep() { # dir dependency: teseladb-io takes the engine with that dependency
  mkdir -p "$1/crates/teseladb-engine/src"
  printf '[package]\nname = "teseladb"\n[features]\ndefault = ["tls"]\ntls = []\n' \
    > "$1/crates/teseladb-engine/Cargo.toml"
  printf '#![allow(unsafe_code)]\npub fn f() {}\n' > "$1/crates/teseladb-engine/src/lib.rs"
  printf '\n[[package]]\nname = "teseladb"\nversion = "0.1.0"\n' >> "$1/Cargo.lock"
  printf '\n[dependencies]\nteseladb = %s\n' "$2" >> "$1/crates/teseladb-io/Cargo.toml"
}
d=$(fixture engine-off)
engine_dep "$d" '{ path = "../teseladb-engine", default-features = false }'
expect "the engine without its default features" "$d" 0 "^check-deps: OK$"

d=$(fixture engine-default)
engine_dep "$d" '{ path = "../teseladb-engine" }'
expect "the engine with its default features" "$d" 1 \
  "crates/teseladb-io/Cargo.toml: the engine with its default features"

for feature in tls dns dpdk hwloc; do
  d=$(fixture "engine-$feature")
  engine_dep "$d" "{ path = \"../teseladb-engine\", default-features = false, features = [\"$feature\"] }"
  expect "the engine's feature $feature" "$d" 1 \
    "crates/teseladb-io/Cargo.toml: the engine's feature $feature"
done

d=$(fixture engine-allowed-feature)
engine_dep "$d" \
  '{ path = "../teseladb-engine", default-features = false, features = ["alloc_failure_injection"] }'
expect "another feature of the engine" "$d" 0 "^check-deps: OK$"

d=$(fixture engine-table)
engine_dep "$d" '{ path = "../teseladb-engine", default-features = false }'
printf '\n[dev-dependencies.teseladb]\npath = "../teseladb-engine"\n' >> "$d/crates/teseladb-io/Cargo.toml"
expect "the engine's dependency in a table of its own" "$d" 1 \
  "crates/teseladb-io/Cargo.toml: the engine's dependency in a table of its own"

# The I/O crates start no thread of their own (023 FR-026, T067): a `thread::spawn` or a
# `thread::Builder` outside their tests and the admitted files is a finding.
for spawn in "std::thread::spawn(|| ());" "std::thread::Builder::new().spawn(|| ());"; do
  d=$(fixture engine-thread)
  printf 'pub fn f() {\n    %s\n}\n' "$spawn" >> "$d/crates/teseladb-io/src/lib.rs"
  expect "a thread of its own: $spawn" "$d" 1 \
    "crates/teseladb-io/src/lib.rs:[0-9]+: .*a thread of its own in an I/O crate"
done
d=$(fixture engine-thread-test)
printf '#[cfg(test)]\nmod tests {\n    fn t() {\n        std::thread::spawn(|| ());\n    }\n}\n' \
  >> "$d/crates/teseladb-io/src/lib.rs"
expect "threads in the tests of an I/O crate" "$d" 0 "^check-deps: OK$"
d=$(fixture engine-thread-admitted)
mkdir -p "$d/crates/teseladb-io/src/engine"
printf 'pub fn start() {\n    std::thread::Builder::new().name("engine".into());\n}\n' \
  > "$d/crates/teseladb-io/src/engine/node_engine.rs"
expect "the thread the engine runs on" "$d" 0 "^check-deps: OK$"
d=$(fixture engine-thread-gone)
mkdir -p "$d/crates/teseladb-io/src/engine"
printf 'pub fn f() {\n    std::thread::Builder::new().name("peer-join".into());\n}\n' \
  > "$d/crates/teseladb-io/src/engine/offload.rs"
expect "the peer layer's calls run in engine threads" "$d" 1 \
  "crates/teseladb-io/src/engine/offload.rs:2: .*a thread of its own in an I/O crate"

# --needed reads the NEEDED entries of a release binary (023 SC-015): only on Linux, with readelf
# and a C compiler to make the binaries.
d=$(fixture needed)
if [[ $(uname -s) == Linux ]] && command -v readelf >/dev/null && command -v cc >/dev/null; then
  printf 'int main(void) { return 0; }\n' > "$d/plain.c"
  cc -o "$d/plain" "$d/plain.c"
  out=$("$d/scripts/check-deps.sh" --needed "$d/plain" 2>&1) && rc=0 || rc=$?
  if [[ $rc -eq 0 && $out == *": OK" ]]; then
    passed=$((passed + 1))
  else
    failed=$((failed + 1))
    echo "FAILED: a binary that needs only the C library (exit $rc): $out"
  fi
  # A binary that needs a library named like gnutls: a shared object of that name made here.
  printf 'int gnutls_global_init(void) { return 0; }\n' > "$d/fake.c"
  cc -shared -fPIC -o "$d/libgnutls.so.30" -Wl,-soname,libgnutls.so.30 "$d/fake.c"
  printf 'int gnutls_global_init(void);\nint main(void) { return gnutls_global_init(); }\n' > "$d/uses.c"
  cc -o "$d/uses" "$d/uses.c" "$d/libgnutls.so.30"
  out=$("$d/scripts/check-deps.sh" --needed "$d/uses" 2>&1) && rc=0 || rc=$?
  if [[ $rc -eq 1 && $out == *"needs libgnutls.so.30 (023 SC-015)"* ]]; then
    passed=$((passed + 1))
  else
    failed=$((failed + 1))
    echo "FAILED: a binary that needs gnutls (exit $rc): $out"
  fi
fi
out=$("$d/scripts/check-deps.sh" --needed "$d/missing" 2>&1) && rc=0 || rc=$?
if [[ $rc -eq 1 && $out == *"$d/missing: no such binary"* ]]; then
  passed=$((passed + 1))
else
  failed=$((failed + 1))
  echo "FAILED: --needed of a missing binary (exit $rc): $out"
fi
out=$("$d/scripts/check-deps.sh" --other 2>&1) && rc=0 || rc=$?
if [[ $rc -eq 2 && $out == usage:* ]]; then
  passed=$((passed + 1))
else
  failed=$((failed + 1))
  echo "FAILED: an unknown option is a usage error (exit $rc): $out"
fi

# The crates of the native SQL (025 FR-006, FR-007): logic with no I/O, whose plans and batches live in one shard.
# Outside their tests they share nothing between threads: no `Arc`, no atomic type, no channel, and no lock as in
# any crate of the hot path. `teseladb-columns` alone may use unsafe code.
sql_crate() { # DIR CRATE LINES...
  local dir=$1 crate=$2
  shift 2
  mkdir -p "$dir/crates/$crate/src"
  printf '[package]\nname = "%s"\n' "$crate" > "$dir/crates/$crate/Cargo.toml"
  printf '%s\n' "$@" > "$dir/crates/$crate/src/lib.rs"
}
for shared in "use std::sync::Arc;" "use std::sync::atomic::AtomicU64;" "use std::sync::mpsc::channel;" \
  "pub struct Plan(pub std::sync::Arc<u8>);"; do
  d=$(fixture "sql-shared-$(tr -c 'a-zA-Z' '-' <<<"$shared")")
  sql_crate "$d" teseladb-sqlexec '#![forbid(unsafe_code)]' "$shared"
  expect "'$shared' in a crate of the native SQL" "$d" 1 \
    "crates/teseladb-sqlexec/src/lib.rs:2: .*\\(shared between threads in a crate of the native SQL\\)"
done
d=$(fixture sql-local)
sql_crate "$d" teseladb-sqlplan '#![deny(unsafe_code)]' 'use std::rc::Rc;' '// An Arc would cross shards.' \
  'pub struct Plan(pub Rc<u8>);' '#[cfg(test)]' 'mod tests { use std::sync::Arc; }'
expect "Rc, a comment and a test in a crate of the native SQL" "$d" 0 "^check-deps: OK$"
d=$(fixture sql-lock)
sql_crate "$d" teseladb-sqlfn '#![forbid(unsafe_code)]' 'use std::sync::Mutex;'
expect "a lock in a crate of the native SQL" "$d" 1 "crates/teseladb-sqlfn/src/lib.rs:2: .*\\(a lock in a hot-path crate\\)"
d=$(fixture sql-io)
sql_crate "$d" teseladb-sqlexec '#![forbid(unsafe_code)]' 'use std::fs;'
expect "I/O in a crate of the native SQL" "$d" 1 "crates/teseladb-sqlexec/src/lib.rs:2: .*\\(forbidden I/O in a logic crate\\)"
d=$(fixture sql-columns)
sql_crate "$d" teseladb-columns 'pub fn f() {}'
expect "the columns crate may use unsafe code" "$d" 0 "^check-deps: OK$"
d=$(fixture sql-unsafe)
sql_crate "$d" teseladb-parquet 'pub fn f() {}'
expect "another crate of the native SQL forbids unsafe code" "$d" 1 "crates/teseladb-parquet/src/lib.rs: no #!\\[forbid\\(unsafe_code\\)\\]"

# The hash maps and sets of the native SQL take the node's hasher (025 FR-007): the standard library's, by its path,
# its RandomState or a constructor that only it has, is a finding, in a test or an example of the documentation too.
for std_hash in "use std::collections::HashMap;" "use std::collections::{BTreeMap, HashSet};" \
  "use std::{collections::HashSet, rc::Rc};" "use std::hash::RandomState;" \
  "pub type S = std::collections::hash_map::RandomState;" \
  "pub fn f() -> HashMap<u8, u8> { HashMap::new() }" "fn g() { let _s = HashSet::<u8>::with_capacity(4); }" \
  "fn h() { let _m = HashMap::from([(1, 2)]); }" "/// # use std::collections::HashSet;" \
  "fn i(b: bool) -> Option<HashSet<u8>> { b.then(HashSet::new) }" \
  "fn j(m: Option<HashMap<u8, u8>>) -> HashMap<u8, u8> { m.unwrap_or_else(HashMap::new) }" \
  "fn k() -> Vec<HashMap<u8, u8>> { [1].into_iter().map(HashMap::with_capacity).collect() }" \
  "fn l() -> Option<HashSet<u8>> { Some([1]).map(HashSet::from) }"; do
  d=$(fixture "sql-std-hash-$(tr -c 'a-zA-Z' '-' <<<"$std_hash")")
  sql_crate "$d" teseladb-sqlexec '#![forbid(unsafe_code)]' "$std_hash"
  expect "'$std_hash' in a crate of the native SQL" "$d" 1 \
    "crates/teseladb-sqlexec/src/lib.rs:2: .*\\(the standard library's random hasher in a crate of the native SQL"
done
d=$(fixture sql-std-hash-group)
sql_crate "$d" teseladb-sqlfn '#![forbid(unsafe_code)]' 'use std::collections::{' '    BTreeMap,' '    HashMap,' '};'
expect "the standard map in an import group of several lines" "$d" 1 \
  "crates/teseladb-sqlfn/src/lib.rs:4: .*\\(the standard library's random hasher in a crate of the native SQL"
d=$(fixture sql-node-hash)
sql_crate "$d" teseladb-sqlplan '#![deny(unsafe_code)]' 'use teseladb_columns::hash_table::{HashMap, HashSet};' \
  'use std::collections::hash_map::Entry;' 'use std::collections::{' '    BTreeMap,' '    VecDeque,' '};' \
  '// std::collections::HashMap draws its seed from the system.' \
  'pub fn f() -> HashMap<u8, u8> { <HashMap<_, _>>::default() }' \
  'pub fn g() -> HashSet<u8> { <HashSet<_>>::with_capacity_and_hasher(4, Default::default()) }' \
  'pub fn h() -> HashMap<u8, u8> { HashMap::from_iter([(1, 2)]) }' \
  'pub fn i(b: bool) -> Option<HashSet<u8>> { b.then(HashSet::default) }' \
  'pub fn j() -> Vec<HashMap<u8, u8>> { [1].into_iter().map(|_| HashMap::new_in_node()).collect() }'
mkdir -p "$d/crates/teseladb-columns/src"
printf '[package]\nname = "teseladb-columns"\n' > "$d/crates/teseladb-columns/Cargo.toml"
printf 'pub mod hash_table;\n' > "$d/crates/teseladb-columns/src/lib.rs"
printf 'pub type HashMap<K, V, S = H> = std::collections::HashMap<K, V, S>;\n' \
  > "$d/crates/teseladb-columns/src/hash_table.rs"
expect "the node's maps, other collections, a comment and the file of the aliases" "$d" 0 "^check-deps: OK$"

# The crates of the embeddings and of the graph executor (026 FR-007, FR-130): logic with no I/O on the hot path. Outside
# their tests they share nothing between threads and start no thread: no lock, `Arc`, atomic type or channel. Unsafe code
# only in the static model's kernels and in the math kernels, whose crates deny it at their root (D-151).
EMBED_CRATES=(teseladb-embed teseladb-infer teseladb-infer-ops teseladb-infer-math)
embed_root() { # CRATE: the root its crate needs
  case $1 in
    teseladb-embed | teseladb-infer-math) echo '#![deny(unsafe_code)]' ;;
    *) echo '#![forbid(unsafe_code)]' ;;
  esac
}
for crate in "${EMBED_CRATES[@]}"; do
  d=$(fixture "embed-lock-$crate")
  sql_crate "$d" "$crate" "$(embed_root "$crate")" 'use std::sync::RwLock;'
  expect "a lock in $crate" "$d" 1 "crates/$crate/src/lib.rs:2: .*\\(a lock in a hot-path crate\\)"
  for shared in "use std::sync::Arc;" "use std::sync::atomic::AtomicUsize;" "use std::sync::mpsc::Sender;"; do
    d=$(fixture "embed-shared-$crate-$(tr -c 'a-zA-Z' '-' <<<"$shared")")
    sql_crate "$d" "$crate" "$(embed_root "$crate")" "$shared"
    expect "'$shared' in $crate" "$d" 1 \
      "crates/$crate/src/lib.rs:2: .*\\(shared between threads in a crate of the embeddings\\)"
  done
  d=$(fixture "embed-thread-$crate")
  sql_crate "$d" "$crate" "$(embed_root "$crate")" 'pub fn f() {' '    Builder::new().name("job".into());' '}'
  expect "a thread of its own in $crate" "$d" 1 \
    "crates/$crate/src/lib.rs:3: .*\\(a thread of its own in a crate of the embeddings\\)"
  d=$(fixture "embed-io-$crate")
  sql_crate "$d" "$crate" "$(embed_root "$crate")" 'use std::fs;'
  expect "I/O in $crate" "$d" 1 "crates/$crate/src/lib.rs:2: .*\\(forbidden I/O in a logic crate\\)"
  d=$(fixture "embed-tests-$crate")
  sql_crate "$d" "$crate" "$(embed_root "$crate")" 'use std::rc::Rc;' '// An Arc would cross cores.' \
    'pub struct Job(pub Rc<u8>);' '#[cfg(test)]' 'mod tests {' '    use std::sync::Arc;' \
    '    fn t() { Builder::new().name("t".into()); let _ = Arc::new(1); }' '}'
  expect "Rc, a comment and a test in $crate" "$d" 0 "^check-deps: OK$"
done
d=$(fixture embed-kernels)
sql_crate "$d" teseladb-embed '#![deny(unsafe_code)]' 'pub mod static_model;'
mkdir -p "$d/crates/teseladb-embed/src/static_model/kernels"
printf '#![allow(unsafe_code)]\npub fn f() {}\n' > "$d/crates/teseladb-embed/src/static_model/kernels/neon.rs"
expect "the static model's kernels allow unsafe code" "$d" 0 "^check-deps: OK$"
printf '#![allow(unsafe_code)]\npub fn f() {}\n' > "$d/crates/teseladb-embed/src/static_model/pool.rs"
expect "unsafe code in the static model outside its kernels" "$d" 1 \
  "crates/teseladb-embed/src/static_model/pool.rs: allows unsafe code outside the modules of D-151"
d=$(fixture embed-forbid)
sql_crate "$d" teseladb-embed '#![forbid(unsafe_code)]' 'pub mod static_model;'
expect "the embeddings crate denies unsafe code at its root" "$d" 1 \
  "crates/teseladb-embed/src/lib.rs: no #!\\[deny\\(unsafe_code\\)\\]"
d=$(fixture infer-math-kernels)
sql_crate "$d" teseladb-infer-math '#![deny(unsafe_code)]' 'pub mod gemm;'
mkdir -p "$d/crates/teseladb-infer-math/src/gemm"
printf '#![allow(unsafe_code)]\npub fn f() {}\n' > "$d/crates/teseladb-infer-math/src/gemm/avx2.rs"
expect "the math kernels allow unsafe code" "$d" 0 "^check-deps: OK$"
for crate in teseladb-infer teseladb-infer-ops; do
  d=$(fixture "infer-unsafe-$crate")
  sql_crate "$d" "$crate" '#![forbid(unsafe_code)]' 'pub mod kernels;'
  printf '#![allow(unsafe_code)]\npub fn f() {}\n' > "$d/crates/$crate/src/kernels.rs"
  expect "unsafe code in $crate" "$d" 1 "crates/$crate/src/kernels.rs: allows unsafe code outside the modules of D-151"
  d=$(fixture "infer-deny-$crate")
  sql_crate "$d" "$crate" '#![deny(unsafe_code)]'
  expect "$crate forbids unsafe code at its root" "$d" 1 "crates/$crate/src/lib.rs: no #!\\[forbid\\(unsafe_code\\)\\]"
done

echo "check_deps_test: $passed passed, $failed failed"
[[ $failed -eq 0 ]]
