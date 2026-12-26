#!/usr/bin/env bash
# Gate of the constitution's principles II and V (001 FR-012), one message per finding:
#  - Cargo.lock only holds workspace packages (no registry, the private one included, and no git), and
#    no manifest takes a dependency by a path outside the repository: the generic crates are members
#    in crates/teseladb-* (001 FR-023, D-169, constitution 3.4.0, principle V; owner, 14-11-2026);
#  - logic crates do not depend on the I/O crates nor use the network, files, threads, the system
#    clock, the process, the environment or the standard input and output;
#  - the Multi-Raft engine has no Git types and no crate links the test state machine;
#  - every crate root forbids unsafe code, except the crates that talk to the system or to the CPU
#    (FR-001);
#  - the crates of the hot path share no lock between threads: no `Mutex`, `RwLock` or `Condvar`
#    (012 FR-008);
#  - the I/O crates start no thread of their own outside the admitted files: everything runs on the
#    engine's shards and engine threads (023 T067);
#  - every manifest that takes the engine takes it without its default features and without the
#    features that link gnutls, c-ares, hwloc or DPDK (023 FR-002, SC-015).
# With --needed <binary> it checks a built release binary instead (023 SC-015, Linux): the dynamic
# libraries it needs (`readelf -d`, `NEEDED`) include none of gnutls, c-ares, hwloc or DPDK.
#   scripts/check-deps.sh
#   scripts/check-deps.sh --needed target/x86_64-unknown-linux-gnu/release/teseladb
# Bash 3.2 (macOS) or later.
set -euo pipefail
cd "$(dirname "$0")/.."

# Crates whose job is I/O. Every other crate of `crates/` is a logic crate.
IO_CRATES=(teseladb-io teseladb-sys teseladb-server teseladb-engine)
# Tools: the benchmark measures the real system, the Unicode and time zone generators read the
# official files and write their tables, and the battery's comparator reads the runners' output files
# (constitution, principle II); the simulator is logic except these files (artifacts, histories
# and child processes);
# the parser generator reads the grammar and writes its tables (028 FR-002);
# the node of the battery serves a socket (032 T015);
# the embedding list's generator reads the pinned originals and writes the list and the default model (026 T060).
IO_TOOLS=(teseladb-bench teseladb-unicodegen teseladb-tzgen teseladb-embedgen
  teseladb-lalrgen teseladb-rel-node)
# A session of the relational layer has a thread of its own there, and one thread runs at a time (027 FR-013).
SIM_IO_FILES=(tools/teseladb-sim/src/main.rs tools/teseladb-sim/src/cli.rs tools/teseladb-sim/src/sql_session.rs)
# Files of the crates only tests link (check_test_crates_not_linked) that read the clock and the environment: how long
# a fuzzing runs and with which seed (027 FR-020).
TEST_IO_FILES=(crates/teseladb-rel-testkit/src/fuzz.rs)
# Crates whose code runs on a core's thread for each operation (012 FR-008): no lock shared between
# threads there.
# Cryptography runs on every authenticated or encrypted operation (D-090), and Raft and its log on
# every write.
HOT_CRATES=(teseladb-sys teseladb-io teseladb-devlog teseladb-multiraft teseladb-lsm teseladb-range teseladb-hlc
  teseladb-txn teseladb-index teseladb-meta teseladb-search teseladb-crypto teseladb-raft teseladb-raftlog
  teseladb-sqlparse teseladb-sqlplan teseladb-columns teseladb-sqlfn teseladb-sqlexec teseladb-parquet
  teseladb-objstore teseladb-sqlwire
  teseladb-embed teseladb-infer teseladb-infer-ops teseladb-infer-math)
# The crates of the embeddings and of the graph executor (026 FR-007, FR-130): logic with no I/O (none is in
# IO_CRATES) on the hot path. Outside their tests they share nothing between threads and start no thread: a job's
# deadline, its cancellation and its split over the inference threads come in through traits the server implements.
EMBED_CRATES=(teseladb-embed teseladb-infer teseladb-infer-ops teseladb-infer-math)
# The crates of the relational layer (027 FR-019): the same rules.
REL_CRATES=(teseladb-rel-core teseladb-rel-nodes teseladb-rel-parse teseladb-rel-types teseladb-rel-data teseladb-rel-catalog
  teseladb-rel-ddl teseladb-rel-store teseladb-rel-txn teseladb-rel-plan teseladb-rel-exec teseladb-rel-session
  teseladb-rel-lang teseladb-rel-admin teseladb-rel-search teseladb-rel-ext teseladb-rel-testkit)
# The crates of the native SQL (025 FR-006, FR-007): logic with no I/O (none is in IO_CRATES), whose plans, batches
# and buffers live in one shard. Outside their tests they share nothing between threads.
# With them goes the derive of the analyser's traversal, which runs at build time (D-199).
SQL_CRATES=(teseladb-sqlparse teseladb-sqlplan teseladb-columns teseladb-sqlfn teseladb-sqlexec teseladb-parquet
  teseladb-objstore teseladb-sqlwire teseladb-sqlparse-derive "${REL_CRATES[@]}")
# Crates that may use unsafe code: system calls and CPU intrinsics, and the engine (023, D2), whose
# reactor, allocator and I/O talk to the kernel and manage memory directly.
# The columns of the native SQL are a system crate too (025 FR-010): buffers and compute kernels, under Miri in the
# gates.
UNSAFE_CRATES=(teseladb-sys teseladb-engine teseladb-columns)
# Modules that D-151 admits with unsafe code for a measured performance gain: their crate denies
# it and only these files allow it; Miri runs their tests in the gates (scripts/ci.sh). An entry that ends in `/`
# admits every file under that folder.
# 026 FR-007, FR-130: the SIMD kernels of the static model, and the math kernels of the graph executor with the
# instructions of each CPU, under Miri through scripts/miri-embed.sh and scripts/miri-infer.sh.
UNSAFE_MODULES=(crates/teseladb-embed/src/static_model/kernels/
  crates/teseladb-infer-math/src/
  crates/teseladb-lsm/src/skiplist.rs crates/teseladb-lsm/src/shared.rs
  crates/teseladb-lsm/src/art.rs crates/teseladb-lsm/src/sst/lz4.rs
  crates/teseladb-mql/src/simd.rs
  crates/teseladb-search/src/segment/lanes.rs
  crates/teseladb-search/src/byte_simd.rs
  crates/teseladb-hash/src/arch/mod.rs crates/teseladb-crypto/src/arch/mod.rs crates/teseladb-bson/src/arch/mod.rs
  crates/teseladb-keys/src/prefetch.rs
  # 025 FR-010: the hashing of the values of a column, which reads them without the check of their place the
  # loop over the column already made. The module holds the file that hashes with any hasher too.
  crates/teseladb-sqlplan/src/common/hash_utils.rs
  # 025 R23: spreading the values of the selected rows back to their places, which builds arrays whose parts
  # were already checked.
  crates/teseladb-sqlplan/src/physical_common/utils.rs
  # The translation of liblz4 (004 FR-037): its copies through raw pointers.
  crates/teseladb-lz4/src/block.rs
  # 023 FR-016, FR-029: plaintext handed to the engine's streams in the vectors TLS made (no copy),
  # and glibc's asynchronous resolver.
  crates/teseladb-io/src/engine/tls_stream.rs crates/teseladb-io/src/engine/blocking.rs)

# The engine's package path, and the features of the engine that no TeselaDB crate turns on: TLS
# and DNS (gnutls, c-ares), DPDK and hwloc stay out of the binary (023 FR-002, D-175, SC-015).
ENGINE_DIR=crates/teseladb-engine
ENGINE_FORBIDDEN_FEATURES=(tls dns dpdk hwloc gnutls_legacy)
# The libraries of those features: none may be among the release binary's `NEEDED` (SC-015).
FORBIDDEN_LIBRARIES='gnutls|cares|hwloc|dpdk|librte_'

fail=0
finding() {
  echo "check-deps: $*" >&2
  fail=1
}

# Turns grep's `file:line:text` lines on stdin into findings `file:line: text (why)`.
grep_findings() {
  local why=$1 hit file line
  while IFS= read -r hit; do
    hit=${hit#./}
    file=${hit%%:*}
    line=${hit#*:}
    finding "$file:${line%%:*}: ${line#*:} ($why)"
  done
}

contains() {
  local needle=$1
  shift
  for x in "$@"; do [[ $x == "$needle" ]] && return 0; done
  return 1
}

check_lock() {
  [[ -f Cargo.lock ]] || cargo metadata --offline --format-version 1 >/dev/null
  while IFS= read -r name; do
    finding "Cargo.lock: external package: $name"
  done < <(awk '
    /^\[\[package\]\]/ { name = "" }
    /^name = / { name = $3; gsub(/"/, "", name) }
    /^source = / { print name }
  ' Cargo.lock)
  local members=() m name
  for m in crates/*/Cargo.toml tools/*/Cargo.toml; do
    [[ -f $m ]] && members+=("$(awk -F'"' '/^name = / { print $2; exit }' "$m")")
  done
  while IFS= read -r name; do
    contains "$name" "${members[@]}" ||
      finding "Cargo.lock: package outside the workspace: $name"
  done < <(awk '
    /^\[\[package\]\]/ { if (name != "" && !src) print name; name = ""; src = 0 }
    /^name = / { name = $3; gsub(/"/, "", name) }
    /^source = / { src = 1 }
    END { if (name != "" && !src) print name }
  ' Cargo.lock)
  check_paths
}

# Prints the path `$1/$2` relative to the repository with its `.` and `..` resolved in the text, so
# a path that leaves the repository starts with `..`.
normalize() {
  awk -v p="$1/$2" 'BEGIN {
    n = split(p, part, "/"); k = 0
    for (i = 1; i <= n; i++) {
      if (part[i] == "" || part[i] == ".") continue
      if (part[i] == ".." && k > 0 && out[k] != "..") { k--; continue }
      out[++k] = part[i]
    }
    s = ""; for (i = 1; i <= k; i++) s = s (i > 1 ? "/" : "") out[i]
    print s
  }'
}

# Every dependency by path, in the workspace's manifest or in a member's, points inside the repository.
check_paths() {
  local m name path
  for m in Cargo.toml crates/*/Cargo.toml tools/*/Cargo.toml; do
    [[ -f $m ]] || continue
    while IFS=$'\t' read -r name path; do
      [[ $path != /* && $(normalize "$(dirname "$m")" "$path") != ..* ]] ||
        finding "$m: $name: path outside the workspace ($path)"
    done < <(sed -nE 's/^([A-Za-z0-9_-]+) = \{.*path = "([^"]+)".*/\1\t\2/p' "$m")
  done
}

# Prints `file:line: text` for every forbidden use in the given sources: paths written out in full
# and names brought in by grouped imports (`use std::{fs, io::{Read, stdout}};`).
forbidden_io() {
  [[ $# -gt 0 ]] || return 0
  awk '
    function report(line, text) { printf "%s:%d: %s\n", FILENAME, line, text }
    function count(s, ch,   t) { t = s; return gsub(ch, "", t) }
    FNR == 1 { depth = 0; pending = 0; skipping = 0 }
    # The item after `#[cfg(test)]` is test code, which may run threads and time the way tests
    # in tests/ do; principle II is about the logic.
    {
      plain = $0
      sub(/\/\/.*/, "", plain)
      if (skipping) {
        tdepth += count(plain, "\\{") - count(plain, "\\}")
        if (tdepth <= 0) skipping = 0
        next
      }
      if (plain ~ /^[[:space:]]*#\[cfg\(test\)\]/) { pending = 1; next }
      if (pending) {
        if (count(plain, "\\{") > 0) {
          tdepth = count(plain, "\\{") - count(plain, "\\}")
          pending = 0
          if (tdepth > 0) skipping = 1
          next
        }
        if (plain ~ /;/) pending = 0
        next
      }
    }
    {
      code = $0
      sub(/\/\/.*/, "", code)
      if (code ~ /std::(net|fs|thread|process|env)([^[:alnum:]_]|$)/ ||
          code ~ /std::time::(Instant|SystemTime)/ ||
          code ~ /(^|[^[:alnum:]_])(Instant|SystemTime)::now/ ||
          code ~ /std::io::(stdin|stdout)([^[:alnum:]_]|$)/) {
        report(FNR, $0)
        next
      }
      if (depth == 0 && code ~ /use[[:space:]]+std::.*\{/) {
        depth = 0
        start = 1
      }
      if (start || depth > 0) {
        if (code ~ /(^|[{,[:space:]])(net|fs|thread|process|env)([,}[:space:]]|::|$)/ ||
            code ~ /(^|[^[:alnum:]_])(Instant|SystemTime|stdin|stdout)([^[:alnum:]_]|$)/) {
          report(FNR, $0)
        }
        opened = gsub(/\{/, "{", code)
        closed = gsub(/\}/, "}", code)
        depth += opened - closed
        start = 0
      }
    }
  ' "$@"
}

rust_sources() {
  [[ -d $1 ]] || return 0
  find "$1" -name '*.rs' | sort
}

depends_on_io() {
  local name=$1 manifest=$2
  for io in "${IO_CRATES[@]}"; do
    if grep -Eq "^[[:space:]]*${io}[[:space:]]*=" "$manifest"; then
      finding "$name depends on the I/O crate $io"
    fi
  done
}

check_logic_crates() {
  local dir name file sources hit
  for dir in crates/*/; do
    [[ -d $dir ]] || continue
    name=$(basename "$dir")
    contains "$name" "${IO_CRATES[@]}" && continue
    [[ -f $dir/Cargo.toml ]] && depends_on_io "$name" "$dir/Cargo.toml"
    sources=()
    while IFS= read -r file; do
      contains "$file" "${TEST_IO_FILES[@]}" || sources+=("$file")
    done < <(rust_sources "${dir%/}/src")
    while IFS= read -r hit; do
      finding "$hit (forbidden I/O in a logic crate)"
    done < <(forbidden_io ${sources[@]+"${sources[@]}"})
  done
}

check_tools() {
  local dir name file sources=() hit
  for dir in tools/*/; do
    [[ -d $dir ]] || continue
    name=$(basename "$dir")
    contains "$name" "${IO_TOOLS[@]}" && continue
    [[ -f $dir/Cargo.toml ]] && depends_on_io "$name" "$dir/Cargo.toml"
    sources=()
    while IFS= read -r file; do
      contains "$file" "${SIM_IO_FILES[@]}" || sources+=("$file")
    done < <(rust_sources "${dir%/}/src")
    while IFS= read -r hit; do
      finding "$hit (forbidden I/O in a logic tool)"
    done < <(forbidden_io ${sources[@]+"${sources[@]}"})
  done
}

# The Multi-Raft engine knows nothing of Git (001 FR-005): none of the origin's Git types or
# mechanisms appear in its sources.
check_engine_has_no_git() {
  local dir=crates/teseladb-multiraft/src
  [[ -d $dir ]] || return 0
  grep_findings "Git type or mechanism in the Multi-Raft engine" < <(
    grep -RnwE 'Oid|ObjectType|RepoId|PartitionId|RefValue|anchor|fork' "$dir" || true
  )
}

# The test state machine (001 FR-008) and the session in memory of the relational layer (027 FR-016) are never linked
# into the binary: only tools and dev dependencies may use them.
check_test_crates_not_linked() {
  local manifest name crate
  for manifest in crates/*/Cargo.toml; do
    [[ -f $manifest ]] || continue
    name=$(basename "$(dirname "$manifest")")
    for crate in teseladb-testkv teseladb-rel-testkit; do
      if awk -v crate="$crate" '
        /^\[/ { section = $0 }
        section ~ /^\[(target\..*\.)?dependencies\]$/ && $0 ~ "^[[:space:]]*" crate "(\\.workspace)?[[:space:]]*=" { found = 1 }
        END { exit !found }
      ' "$manifest"; then
        finding "$name depends on $crate (only dev-dependencies and tools may)"
      fi
    done
  done
}

# Whether a file is one of UNSAFE_MODULES or lies under one of its folders.
in_unsafe_modules() {
  local m
  for m in "${UNSAFE_MODULES[@]}"; do
    [[ $1 == "$m" ]] && return 0
    [[ $m == */ && $1 == "$m"* ]] && return 0
  done
  return 1
}

check_unsafe_forbidden() {
  local root crate
  for root in crates/*/src/lib.rs crates/*/src/main.rs tools/*/src/lib.rs tools/*/src/main.rs; do
    [[ -f $root ]] || continue
    crate=$(basename "$(dirname "$(dirname "$root")")")
    contains "$crate" "${UNSAFE_CRATES[@]}" && continue
    if grep -q "^crates/$crate/" < <(printf '%s\n' "${UNSAFE_MODULES[@]}"); then
      grep -q '^#!\[deny(unsafe_code)\]' "$root" || finding "$root: no #![deny(unsafe_code)]"
    else
      grep -q '^#!\[forbid(unsafe_code)\]' "$root" || finding "$root: no #![forbid(unsafe_code)]"
    fi
  done
  # The permission only in the admitted modules.
  local f
  while IFS= read -r f; do
    in_unsafe_modules "$f" || finding "$f: allows unsafe code outside the modules of D-151"
  done < <(grep -rl '^#!\[allow(unsafe_code)\]' crates/*/src tools/*/src 2>/dev/null \
    | grep -vE "^crates/($(IFS='|'; echo "${UNSAFE_CRATES[*]}"))/" | sort)
}

# Files of the hot-path crates whose locks no operation takes: the process's turn to start and stop
# an engine (node_engine.rs), and the hand-off to the threads that are not shards, which glibc's
# resolver and the blocking calls run on (blocking.rs, 023 FR-029).
# The track of separated values is shared by a core with its flush jobs, which take it while they write their files
# (value_track.rs, 004 FR-052).
# The handles of a disk that writes through share the table of the files they opened, which each takes the first
# time it meets a file (durable_files.rs: the log's writer on a thread of its own, a diagnosis run).
# The sessions of a node hold rows in the memory of the leader of their range (held.rs, 033 FR-021): each part of the
# table is taken with `try_lock` for a few map lookups, a session that finds it taken asks the leader, and the leader
# turns until it has it.
# The board of a level-2 job's split is shared by the inference thread that runs the job and those lent to it, never
# by a shard (task_board.rs, 026 FR-124).
LOCK_FILES=(crates/teseladb-io/src/engine/node_engine.rs crates/teseladb-io/src/engine/blocking.rs
  crates/teseladb-lsm/src/value_track.rs crates/teseladb-io/src/durable_files.rs
  crates/teseladb-range/src/rows/held.rs crates/teseladb-sys/src/task_board.rs)

check_hot_path_locks() {
  local crate f files=()
  for crate in "${HOT_CRATES[@]}"; do
    [[ -d crates/$crate/src ]] || continue
    while IFS= read -r f; do
      contains "$f" "${LOCK_FILES[@]}" || files+=("$f")
    done < <(find "crates/$crate/src" -name '*.rs' | sort)
  done
  [[ ${#files[@]} -gt 0 ]] || return 0
  # The code of each line without its comment.
  grep_findings "a lock in a hot-path crate" < <(awk '
    { code = $0; sub(/\/\/.*/, "", code) }
    code ~ /(^|[^[:alnum:]_])(Mutex|RwLock|Condvar)([^[:alnum:]_]|$)/ {
      printf "%s:%d: %s\n", FILENAME, FNR, $0
    }
  ' "${files[@]}")
}

# Prints the sources of the given crates, one per line.
crate_sources() {
  local crate
  for crate in "$@"; do
    rust_sources "crates/$crate/src"
  done
}

# Nothing shared between threads in the given crates (025 FR-007, 026 FR-007): an `Arc`, an atomic type or a channel
# outside their tests is a finding. A file's tests are what follows its `#[cfg(test)]` at the start of a line.
#   check_shard_local <what the crates are> <crate>...
check_shard_local() {
  local what=$1 f files=()
  shift
  while IFS= read -r f; do files+=("$f"); done < <(crate_sources "$@")
  [[ ${#files[@]} -gt 0 ]] || return 0
  grep_findings "shared between threads in $what" < <(awk '
    FNR == 1 { tests = 0 }
    /^#\[cfg\(test\)\]/ { tests = 1 }
    tests { next }
    { code = $0; sub(/\/\/.*/, "", code) }
    code ~ /(^|[^[:alnum:]_])(Arc|Atomic[A-Z][[:alnum:]]*|mpsc)([^[:alnum:]_]|$)/ {
      printf "%s:%d: %s\n", FILENAME, FNR, $0
    }
  ' "${files[@]}")
}

# The hash maps and sets of the native SQL take the node's hasher (025 FR-007, D-201): the aliases of
# `teseladb_columns::hash_table`, re-exported by the plan's common. The standard library's hasher draws its seed from
# the system, so plans and results would change from run to run, and a writer of statements could not be kept from
# choosing keys that land together. A finding is, in the sources of a crate of the native SQL, its tests and the
# examples of its documentation included (a plain `//` comment is left out):
# - the standard map or set by its path (`std::collections::HashMap`, `HashSet`), alone or in an import group;
# - the standard library's `RandomState` (`hash_map::RandomState`, `std::hash::RandomState`);
# - `HashMap::new`, `with_capacity` or `from` (and the same of `HashSet`), called or named as a function
#   (`.then(HashSet::new)`): they exist only with that hasher, so they build it even through the node's aliases. `<HashMap<_, _>>::default()`, `with_capacity_and_hasher` and `collect`
#   take the node's.
# The file that defines the aliases names the standard types with their hasher.
SQL_STD_HASH_FILES=(crates/teseladb-columns/src/hash_table.rs)

check_sql_std_hasher() {
  local crate f files=()
  for crate in "${SQL_CRATES[@]}"; do
    while IFS= read -r f; do
      contains "$f" "${SQL_STD_HASH_FILES[@]}" || files+=("$f")
    done < <(rust_sources "crates/$crate/src")
  done
  [[ ${#files[@]} -gt 0 ]] || return 0
  grep_findings "the standard library's random hasher in a crate of the native SQL: take teseladb_columns::hash_table's (025 FR-007)" < <(awk '
    FNR == 1 { group = 0 }
    {
      code = $0
      if (code ~ /^[[:space:]]*\/\/[\/!]/) sub(/^[[:space:]]*\/\/[\/!]/, "", code)
      else sub(/\/\/.*/, "", code)
      hit = 0
    }
    group {
      if (code ~ /(^|[^[:alnum:]_])Hash(Map|Set)([^[:alnum:]_]|$)/) hit = 1
      if (code ~ /[}]/) group = 0
    }
    code ~ /collections::[{]/ {
      if (code ~ /collections::[{][^}]*Hash(Map|Set)/) hit = 1
      if (code !~ /collections::[{][^}]*[}]/) group = 1
    }
    code ~ /collections::Hash(Map|Set)([^[:alnum:]_]|$)/ { hit = 1 }
    code ~ /(hash_map|std::hash)::RandomState/ { hit = 1 }
    code ~ /(^|[^[:alnum:]_:])Hash(Map|Set)(::<[^>]*>)?::(new|with_capacity|from)([^[:alnum:]_]|$)/ { hit = 1 }
    hit { printf "%s:%d: %s\n", FILENAME, FNR, $0 }
  ' "${files[@]}")
}

# Crates whose code runs on the engine (023 T067): no thread of their own (`std::thread::spawn`,
# `thread::Builder`) outside the tests and the files below.
ENGINE_CRATES=(teseladb-io teseladb-sys teseladb-server)
# Threads admitted on the engine (023 T067): the thread an engine runs on (the node's, the one of a
# command-line process), the process harness that reads a child's standard input and output (one
# process per node, D4), and the network namespaces of the AF_XDP tests (a namespace belongs to a
# thread).
# The fold threads fold the parts of aggregations away from the cores (012 FR-037), and the log's writer may run on a
# thread of its own for a diagnosis run (thread_writer.rs); a node starts neither unless it is told to.
# The offload threads of blocking.rs are the process's threads that are not shards: a blocking call
# (a file system call, a file written and synced) waits there instead of on a shard (023 FR-029).
# The inference threads run the models of level 2 away from the reactors (026 FR-082); a node starts them only with
# `--inference-threads`.
THREAD_FILES=(crates/teseladb-server/src/inference_pool.rs
crates/teseladb-io/src/engine/node_engine.rs crates/teseladb-io/src/engine/blocking.rs
  crates/teseladb-server/src/shard_client.rs
  crates/teseladb-server/src/procs.rs crates/teseladb-server/src/procs/parent.rs
  crates/teseladb-sys/src/linux/netns.rs
  crates/teseladb-server/src/fold_pool.rs crates/teseladb-io/src/device_log/thread_writer.rs)

# Prints `file:line: text` for every thread started outside the tests in the given sources. Code
# after a `#[cfg(test)]` at the start of a line is a test's up to the end of its item: the next `}`
# at the start of a line, or the item's own line when it ends with `;`.
thread_spawns() {
  [[ $# -gt 0 ]] || return 0
  awk '
    FNR == 1 { test = 0; attr = 0 }
    /^#\[cfg\(test\)\]/ { attr = 1; next }
    attr && /^#\[/ { next }
    attr {
      attr = 0
      if ($0 !~ /;[[:space:]]*$/) test = 1
      next
    }
    test { if ($0 ~ /^}/) test = 0; next }
    { code = $0; sub(/\/\/.*/, "", code) }
    code ~ /thread::spawn|thread::Builder|Builder::new\(\)\.name/ {
      printf "%s:%d: %s\n", FILENAME, FNR, $0
    }
  ' "$@"
}

check_engine_threads() {
  local crate f files=()
  for crate in "${ENGINE_CRATES[@]}"; do
    [[ -d crates/$crate/src ]] || continue
    while IFS= read -r f; do
      contains "$f" "${THREAD_FILES[@]}" || files+=("$f")
    done < <(rust_sources "crates/$crate/src")
  done
  grep_findings "a thread of its own in an I/O crate: run it on the engine (023 T067)" < <(
    thread_spawns ${files[@]+"${files[@]}"}
  )
}

# The crates of the embeddings start no thread outside their tests (026 FR-007, FR-130), not even through a builder
# brought in by name: the work of a job is split over the node's inference threads by the server.
check_embed_threads() {
  local f files=()
  while IFS= read -r f; do files+=("$f"); done < <(crate_sources "${EMBED_CRATES[@]}")
  grep_findings "a thread of its own in a crate of the embeddings" < <(thread_spawns ${files[@]+"${files[@]}"})
}

# Every manifest that takes the engine (its dependency names the engine's path) takes it with
# `default-features = false` and turns on none of ENGINE_FORBIDDEN_FEATURES (023 FR-002). The
# dependency is written on one line, as every dependency of the workspace is; a table of its own
# (`[dependencies.teseladb]`) is a finding, since this check cannot read it.
check_engine_features() {
  local m line f re
  for m in Cargo.toml crates/*/Cargo.toml tools/*/Cargo.toml; do
    [[ -f $m && $m != "$ENGINE_DIR/Cargo.toml" ]] || continue
    if grep -Eq '^\[([a-z.-]*\.)?(dev-|build-)?dependencies\.teseladb\]' "$m"; then
      finding "$m: the engine's dependency in a table of its own; write it on one line (023 FR-002)"
    fi
    while IFS= read -r line; do
      [[ $line == *'default-features = false'* ]] ||
        finding "$m: the engine with its default features (023 FR-002): $line"
      for f in "${ENGINE_FORBIDDEN_FEATURES[@]}"; do
        re="features[[:space:]]*=[[:space:]]*\\[[^]]*\"$f\""
        if [[ $line =~ $re ]]; then
          finding "$m: the engine's feature $f (023 FR-002, SC-015): $line"
        fi
      done
    done < <(grep -E "path[[:space:]]*=[[:space:]]*\"[^\"]*${ENGINE_DIR#crates/}\"" "$m" || true)
  done
}

# The dynamic libraries a release binary needs hold none of the engine's features left out
# (023 SC-015): gnutls, c-ares, hwloc and DPDK.
check_release_needed() {
  local bin=$1 needed lib
  [[ -f $bin ]] || { finding "$bin: no such binary"; return; }
  command -v readelf >/dev/null || { finding "readelf is needed to read $bin"; return; }
  needed=$(readelf -d "$bin" | sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1/p')
  [[ -n $needed ]] || finding "$bin: no NEEDED entry; is it a dynamic ELF binary?"
  while IFS= read -r lib; do
    [[ -n $lib ]] || continue
    if grep -Eq "$FORBIDDEN_LIBRARIES" <<<"$lib"; then
      finding "$bin needs $lib (023 SC-015)"
    fi
  done <<<"$needed"
}

if [[ ${1:-} == --needed ]]; then
  [[ $# -eq 2 ]] || { echo "usage: scripts/check-deps.sh [--needed <binary>]" >&2; exit 2; }
  check_release_needed "$2"
  [[ $fail -eq 0 ]] || exit 1
  echo "check-deps: $2: OK"
  exit 0
fi
[[ $# -eq 0 ]] || { echo "usage: scripts/check-deps.sh [--needed <binary>]" >&2; exit 2; }

check_lock
check_logic_crates
check_tools
check_engine_has_no_git
check_test_crates_not_linked
check_unsafe_forbidden
check_hot_path_locks
check_shard_local "a crate of the native SQL" "${SQL_CRATES[@]}"
check_shard_local "a crate of the embeddings" "${EMBED_CRATES[@]}"
check_sql_std_hasher
check_engine_threads
check_embed_threads
check_engine_features

[[ $fail -eq 0 ]] || exit 1
echo "check-deps: OK"
