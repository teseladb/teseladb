#!/usr/bin/env bash
# Tests of scripts/embed-exported.sha256 (026 T030, FR-003, D-234): a list for scripts/fetch-pinned.sh whose source
# is the export output of the teseladb-compat checkout (`compat:embed/reference/onnx/.models`, where its export tool
# leaves `<model>/onnx/model.onnx`) and whose destination is .tools/embed-exported/, ignored by git; one line per
# exported graph, the document model of each of the two sparse models of research.md R2, with the SHA-256 that two
# exports in a row give, for the model whose safetensors scripts/embed-weights.sha256 pins; and nothing in the
# build, the crates or the images reads the list.
#   scripts/tests/embed_exported_test.sh
set -euo pipefail
cd "$(dirname "$0")/../.."

LIST=scripts/embed-exported.sha256
WEIGHTS=scripts/embed-weights.sha256
passed=0
failed=0

check() {
  if [[ $2 -eq 0 ]]; then
    passed=$((passed + 1))
  else
    failed=$((failed + 1))
    echo "FAILED: $1"
    [[ -n ${3:-} ]] && echo "$3"
  fi
}

if [[ ! -f $LIST ]]; then
  echo "FAILED: $LIST does not exist"
  echo "embed_exported_test: 0 passed, 1 failed"
  exit 1
fi

# Header: the compat export output as the only source, .tools/embed-exported as destination, ignored by git.
ok=1
[[ $(grep -c '^# source ' "$LIST") -eq 1 ]] && grep -qx "# source compat:embed/reference/onnx/.models" "$LIST" \
  && grep -qx "# dest .tools/embed-exported" "$LIST" && ok=0
check "the list fetches the compat export output into .tools/embed-exported" "$ok"
ok=1
[[ $(grep -c '^# mirror ' "$LIST") -eq 0 ]] && ok=0
check "the list has no mirror: the graphs exist only as the export output" "$ok"
ok=1
git check-ignore -q .tools/embed-exported/model/onnx/model.onnx && ok=0
check ".tools/embed-exported is ignored by git" "$ok"

# File lines: a SHA-256, two spaces and `<model>/onnx/model.onnx`, each path once.
lines=$(grep -v '^#' "$LIST")
bad=$(grep -vE '^[0-9a-f]{64}  [A-Za-z0-9._-]+/onnx/model\.onnx$' <<<"$lines" || true)
check "every line is a SHA-256 and the path of an exported graph" "$([[ -z $bad ]] && echo 0 || echo 1)" "$bad"
dups=$(cut -c67- <<<"$lines" | sort | uniq -d)
check "every path is listed once" "$([[ -z $dups ]] && echo 0 || echo 1)" "$dups"

# The two exported graphs of R2, with the digest that two exports in a row give. Each model is named by the revision
# of the safetensors it is exported from, which scripts/embed-weights.sha256 pins: only those lists name models.
EXPORTED=(
  "babf71f3c48695e2e53a978208e8aba48335e3c0 21ea1b0cda6b4f35b9597110373023910dd40fdd36d0fbf585513e90b383532c"
  "1e0f096c2b51c234f1d20725c793e1b5b6d556db 4bf342e40fbc1c1444adfa994fdeb2dc94c6034d0016eb5fb3fab457f32527df"
)
for entry in "${EXPORTED[@]}"; do
  read -r rev sha <<<"$entry"
  model=$(sed -nE "s|^[0-9a-f]{64}  [^/]+/([^/]+)/resolve/$rev/model\.safetensors\$|\1|p" "$WEIGHTS")
  ok=1
  [[ -n $model ]] && ok=0
  check "$WEIGHTS pins the safetensors of revision $rev" "$ok"
  ok=1
  [[ -n $model ]] && grep -qx "$sha  $model/onnx/model.onnx" <<<"$lines" && ok=0
  check "the graph exported from revision $rev has the SHA-256 of R2" "$ok"
done
check "the list has the two exported graphs and no other" "$([[ $(wc -l <<<"$lines") -eq ${#EXPORTED[@]} ]] \
  && echo 0 || echo 1)" "$lines"

# Nothing at build or start reads the list or its destination.
places=()
for p in crates tools Cargo.toml .cargo scripts/docker scripts/release; do
  [[ -e $p ]] && places+=("$p")
done
readers=$(git grep -n -I -F -e "embed-exported" -- "${places[@]}" || true)
check "nothing at build or start fetches an exported graph" "$([[ -z $readers ]] && echo 0 || echo 1)" "$readers"

echo "embed_exported_test: $passed passed, $failed failed"
[[ $failed -eq 0 ]]
