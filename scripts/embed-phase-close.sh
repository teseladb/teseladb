#!/usr/bin/env bash
# The closure of a phase of the embeddings (026 FR-048, T028): runs the gates plan.md gives the phase of a closing task
# (T053, T121, T143, T166, T206, T339, T353, or phase0 to phase6) on the commit checked out, and keeps their evidence
# with that commit.
#
# Every phase runs the format, the lints and tests of the crates it touched (those of the logic crates on the host and
# on x86_64, those of the Linux-only crates on the Linux kernel), scripts/check-deps.sh, the check of other products'
# names and the traceability of the specifications; then its own gates:
#   phase0  the pinned original of the graph executor, the pinned weights and the pinned exported sparse graphs
#           (scripts/embed-exported.sha256, from teseladb-compat, which must be there with their SHA-256:
#           scripts/check-pinned-present.sh), both inventories of brought code;
#   phase1  Miri on the embeddings, the inventory of brought code, 500 seeds of the simulator's `embed` workload;
#   phase2  500 seeds of `embed`, chunking included;
#   phase3  scripts/check-sql-import.sh, 500 seeds of `sql`;
#   phase4  TLC of EmbedDerived, 1,000 seeds of `embed`;
#   phase5  Miri on the embeddings and on the graph executor, both inventories, 500 seeds of `embed`;
#   phase6  the common gates.
# The crates a phase touched are those changed between the base (--since, by default the merge base with main) and
# the commit. The measures each closing task names are published by the runs of scripts/ and teseladb-runs, and the
# task checks them there.
#
# Every gate runs, also after one fails. The evidence goes to <evidence>/<phase>/<commit>/: one log for each gate,
# `NN-<gate>.log`, and summary.tsv with the commit, the task, the phase, the base, the crates and one line for each gate
# (`gate`, its name, pass or fail, its seconds, its command). A tree with changes not committed runs nothing, since its
# evidence would belong to no commit.
#   scripts/embed-phase-close.sh <task|phase> [--since <rev>] [--evidence <dir>] [--list]
#     --evidence  where the evidence goes (TESELADB_EMBED_EVIDENCE, by default .tools/evidence/026)
#     --list      prints the gates and runs nothing
# Exit 0 when every gate passes, 1 when one fails, 2 for a wrong invocation or a tree with changes.
# teseladb-specs: scripts/specs-dir.sh. Bash 3.2 (macOS) or later.
set -uo pipefail
cd "$(dirname "$0")/.." || exit 2
# shellcheck source=scripts/specs-dir.sh
. scripts/specs-dir.sh

# The packages that build and run only on Linux (scripts/ci.sh, 023 FR-007).
LINUX_PACKAGES=(teseladb teseladb-sys teseladb-io teseladb-server teseladb-bench)
SIM=(cargo run -q --offline --release -p teseladb-sim --)

usage() {
  echo "usage: scripts/embed-phase-close.sh <T053|T121|T143|T166|T206|T339|T353|phase0..phase6>" \
    "[--since <rev>] [--evidence <dir>] [--list]" >&2
  exit 2
}

phase_of() {
  case $1 in
    T053 | phase0) echo phase0 ;;
    T121 | phase1) echo phase1 ;;
    T143 | phase2) echo phase2 ;;
    T166 | phase3) echo phase3 ;;
    T206 | phase4) echo phase4 ;;
    T339 | phase5) echo phase5 ;;
    T353 | phase6) echo phase6 ;;
    *) return 1 ;;
  esac
}

TASK="" SINCE="" LIST=0 EVIDENCE=${TESELADB_EMBED_EVIDENCE:-.tools/evidence/026}
while [[ $# -gt 0 ]]; do
  case $1 in
    --since) [[ $# -ge 2 ]] || usage; SINCE=$2; shift 2 ;;
    --evidence) [[ $# -ge 2 ]] || usage; EVIDENCE=$2; shift 2 ;;
    --list) LIST=1; shift ;;
    -*) usage ;;
    *) [[ -z $TASK ]] || usage; TASK=$1; shift ;;
  esac
done
[[ -n $TASK ]] || usage
PHASE=$(phase_of "$TASK") || usage

if [[ -z $SINCE ]]; then
  SINCE=$(git merge-base HEAD main 2>/dev/null) || {
    echo "embed-phase-close: no merge base with main; give the base with --since" >&2
    exit 2
  }
fi
git rev-parse -q --verify "$SINCE^{commit}" >/dev/null || {
  echo "embed-phase-close: $SINCE is not a commit" >&2
  exit 2
}

is_linux() {
  local p
  for p in "${LINUX_PACKAGES[@]}"; do [[ $1 == "$p" ]] && return 0; done
  return 1
}

# The packages of the crates and tools changed between the base and the commit, by the names of their manifests.
LOGIC=() LINUX=()
while IFS= read -r dir; do
  [[ -f $dir/Cargo.toml ]] || continue
  package=$(awk -F'"' '/^name = / { print $2; exit }' "$dir/Cargo.toml")
  if is_linux "$package"; then LINUX+=("$package"); else LOGIC+=("$package"); fi
done < <(git diff --name-only "$SINCE" HEAD -- crates tools | awk -F/ 'NF > 2 { print $1 "/" $2 }' | sort -u)

GATE_NAMES=() GATE_COMMANDS=()
gate() { # <name> <command>...
  local name=$1
  shift
  GATE_NAMES+=("$name")
  GATE_COMMANDS+=("$(printf '%q ' "$@")")
}

packages=()
for p in ${LOGIC[@]+"${LOGIC[@]}"}; do packages+=(-p "$p"); done
gate fmt cargo fmt --all -- --check
if [[ ${#LOGIC[@]} -gt 0 ]]; then
  gate clippy cargo clippy --offline "${packages[@]}" --all-targets -- -D warnings
  gate tests cargo test --offline -q "${packages[@]}"
  gate x86_64 scripts/test-x86_64.sh "${LOGIC[@]}"
fi
if [[ ${#LINUX[@]} -gt 0 ]]; then
  gate linux-lints scripts/test-linux.sh --lints "${LINUX[@]}"
  gate linux scripts/test-linux.sh "${LINUX[@]}"
fi
gate check-deps scripts/check-deps.sh
case $PHASE in
  phase0)
    gate runtime-origin scripts/fetch-pinned.sh scripts/runtime-origin.sha256
    gate embed-weights scripts/fetch-pinned.sh scripts/embed-weights.sha256
    gate embed-exported scripts/fetch-pinned.sh scripts/embed-exported.sha256
    # fetch-pinned.sh skips the local list until the export has run; the close needs the graphs themselves.
    gate embed-exported-present scripts/check-pinned-present.sh scripts/embed-exported.sha256
    gate embed-import scripts/check-embed-import.sh
    gate runtime-import scripts/check-runtime-import.sh
    ;;
  phase1)
    gate miri-embed scripts/miri-embed.sh
    gate embed-import scripts/check-embed-import.sh
    gate sim-embed "${SIM[@]}" --seeds 500 --workload embed
    ;;
  phase2)
    gate sim-embed "${SIM[@]}" --seeds 500 --workload embed
    ;;
  phase3)
    gate sql-import scripts/check-sql-import.sh
    gate sim-sql "${SIM[@]}" --seeds 500 --workload sql
    ;;
  phase4)
    gate tlc-embed-derived scripts/tlc.sh spec/tla/EmbedDerived.tla
    gate sim-embed "${SIM[@]}" --seeds 1000 --workload embed
    ;;
  phase5)
    gate miri-embed scripts/miri-embed.sh
    gate miri-infer scripts/miri-infer.sh
    gate embed-import scripts/check-embed-import.sh
    gate runtime-import scripts/check-runtime-import.sh
    gate sim-embed "${SIM[@]}" --seeds 500 --workload embed
    ;;
  phase6) ;;
esac
SPECS=$(specs_dir)
gate product-names "$SPECS/scripts/check-product-names.sh" --tree "$PWD"
gate traceability "$SPECS/scripts/check-traceability.sh"

if [[ $LIST -eq 1 ]]; then
  for i in "${!GATE_NAMES[@]}"; do
    printf '%02d-%s: %s\n' "$((i + 1))" "${GATE_NAMES[$i]}" "${GATE_COMMANDS[$i]}"
  done
  exit 0
fi

if [[ -n $(git status --porcelain) ]]; then
  echo "embed-phase-close: the tree has changes not committed; commit them so the evidence belongs to a commit" >&2
  exit 2
fi

COMMIT=$(git rev-parse HEAD)
DIR=$EVIDENCE/$PHASE/$COMMIT
mkdir -p "$DIR" || exit 2
SUMMARY=$DIR/summary.tsv
{
  printf 'commit\t%s\n' "$COMMIT"
  printf 'task\t%s\n' "$TASK"
  printf 'phase\t%s\n' "$PHASE"
  printf 'base\t%s\n' "$(git rev-parse "$SINCE")"
  touched=(${LOGIC[@]+"${LOGIC[@]}"} ${LINUX[@]+"${LINUX[@]}"})
  printf 'crates\t%s\n' "${touched[*]+${touched[*]}}"
  printf 'started\t%s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
} >"$SUMMARY"

failures=0
for i in "${!GATE_NAMES[@]}"; do
  name=$(printf '%02d-%s' "$((i + 1))" "${GATE_NAMES[$i]}")
  log=$DIR/$name.log
  start=$SECONDS
  # The command was written with printf %q, one quoted word per argument.
  if eval "${GATE_COMMANDS[$i]}" >"$log" 2>&1; then status=pass; else status=fail; fi
  seconds=$((SECONDS - start))
  printf 'gate\t%s\t%s\t%s\t%s\n' "$name" "$status" "$seconds" "${GATE_COMMANDS[$i]}" >>"$SUMMARY"
  if [[ $status == pass ]]; then
    echo "embed-phase-close: $name OK ($seconds s)"
  else
    echo "embed-phase-close: $name FAILED ($seconds s), $log:" >&2
    tail -20 "$log" >&2
    failures=$((failures + 1))
  fi
done

if [[ $failures -gt 0 ]]; then
  echo "embed-phase-close: $PHASE at ${COMMIT:0:12}: FAILED ($failures of ${#GATE_NAMES[@]} gates), evidence in $DIR" >&2
  exit 1
fi
echo "embed-phase-close: $PHASE at ${COMMIT:0:12}: OK"
