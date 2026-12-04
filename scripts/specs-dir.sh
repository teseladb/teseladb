#!/usr/bin/env bash
# Sourced by the scripts that read teseladb-specs (scripts/import-origin.sh, scripts/embed-phase-close.sh).
# specs_dir prints the specifications repository: the one TESELADB_SPECS names, or the one beside this repository or
# beside the parent of its worktree; it is run from the root of this repository.

specs_dir() {
  local candidate
  if [[ -n ${TESELADB_SPECS:-} ]]; then
    echo "$TESELADB_SPECS"
    return
  fi
  for candidate in ../teseladb-specs ../../teseladb-specs; do
    if [[ -d $candidate ]]; then
      (cd "$candidate" && pwd)
      return
    fi
  done
  echo ../teseladb-specs
}
