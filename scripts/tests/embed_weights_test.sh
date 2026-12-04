#!/usr/bin/env bash
# Tests of scripts/embed-weights.sha256 (026 T022, FR-002): a list for scripts/fetch-pinned.sh whose
# source is the model hub and whose destination is .tools/embed/, ignored by git; one line per file
# with its SHA-256 and the path of the file at a pinned revision (`<author>/<model>/resolve/<40 hex>/
# <file>`), each path once; every model of the closed list (research.md R2) at its revision, with
# the SHA-256 that R2 gives for its weights and with its tokenizer; and nothing in the build, the
# crates or the images reads the list or the hub, so nothing is fetched at build or start.
#   scripts/tests/embed_weights_test.sh
set -euo pipefail
cd "$(dirname "$0")/../.."

LIST=scripts/embed-weights.sha256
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
  echo "embed_weights_test: 0 passed, 1 failed"
  exit 1
fi

# Header: one https host as source, .tools/embed as destination, and .tools/ ignored by git. The host is read from the
# list, the one file allowed to name it (D-170).
SOURCE=$(sed -n 's/^# source //p' "$LIST")
ok=1
[[ $(grep -c '^# source ' "$LIST") -eq 1 && $SOURCE =~ ^https://[a-z0-9.-]+$ ]] && grep -qx "# dest .tools/embed" "$LIST" \
  && ok=0
check "the list fetches from the hub into .tools/embed" "$ok"
ok=1
git check-ignore -q .tools/embed/weights.safetensors && ok=0
check ".tools/embed is ignored by git" "$ok"

# File lines: a SHA-256, two spaces and a path at a pinned revision, each path once.
lines=$(grep -v '^#' "$LIST")
bad=$(grep -vE '^[0-9a-f]{64}  [A-Za-z0-9._-]+/[A-Za-z0-9._-]+/resolve/[0-9a-f]{40}/[A-Za-z0-9_][A-Za-z0-9._/-]*$' \
  <<<"$lines" || true)
check "every line is a SHA-256 and a path at a pinned revision" "$([[ -z $bad ]] && echo 0 || echo 1)" "$bad"
bad=$(grep -F '/../' <<<"$lines" || true)
check "no path climbs out of its directory" "$([[ -z $bad ]] && echo 0 || echo 1)" "$bad"
dups=$(cut -c67- <<<"$lines" | sort | uniq -d)
check "every path is listed once" "$([[ -z $dups ]] && echo 0 || echo 1)" "$dups"

# The closed list of R2: each revision with the SHA-256 of its weights, as R2 gives them.
R2=(
  "73908c3438cf03b6a01bcb9611d62b23d0726f08 model.safetensors 14b5eb39cb4ce5666da8ad1f3dc6be4346e9b2d601c073302fa0a31bf7943397"
  "b68f4122911bcffcd6e1f695f2d99cd6788972d8 0_StaticEmbedding/model.safetensors 8245ab78ee71dded845a82d2270fcb9e785b29dad0e1619f69d5390c47d9ba00"
  "6fc8051fab2a1e0ee76689cf08c853792ac285e7 model.safetensors 07609e5bd33aad37900b3fd62f4ec96f6daec88ca4d46b9d8b928bfababf6ea0"
  "f60985c706f192d45d218078e49e5a8b6f15283a 0_StaticEmbedding/model.safetensors 164fc63ee9f9267be7378fcbd7df99d09788a2f45244c92aa99ae5a574925716"
  "4262131b32c3182bd06e67e92ae69d7bd66e0c5c onnx/model.onnx 9546f40fdbf194103951b7dd3bbf82a14489cab8cc55e9540c13f1dce957573f"
  "4262131b32c3182bd06e67e92ae69d7bd66e0c5c onnx/model.onnx_data c509bc3c7759c3d851cf610b02b47908e5456f334c19743fa74b1a4cee8fdc27"
  "1ed41b22ce166d66c24f88ebfc340e1f03adb20f onnx/model.onnx a3baf4329593c418e720da8634d67ec4eb75a929e9cb197ab3463941a2bd4a39"
  "1ed41b22ce166d66c24f88ebfc340e1f03adb20f onnx/model.onnx_data d23ff906eeec6861adf43f7771238323dfcd32e95ce2b9d7cce432054714eded"
  "d0638e6c9b1f30388df3fd3187951b547c422883 onnx/model.onnx 68e592b160673d30250824c1116bc6ab33f70efb22b97c9e1d7ce1e69c1c9d70"
  "233902d25c440f23af6f7d6e94d2946bac0bee0a onnx/model.onnx 5d3e70fd0c9ff14b9b5169a51e957b7a9c74897afd0a35ce4bd318150c1d4d4a"
  "1427fd652930e4ba29e8149678df786c240d8825 onnx/model.onnx 3e9a03ed1e966f7c5288dd4230e3d6a9bf5e3a170a06f1f4241c5bca12c6487c"
  "babf71f3c48695e2e53a978208e8aba48335e3c0 model.safetensors 83a3cc9757876b8590aac53f4f6685012f89d7fb4bbeb540815a54d325f7f70a"
  "babf71f3c48695e2e53a978208e8aba48335e3c0 query_0_SparseStaticEmbedding/model.safetensors 711ec64837a7962d2ae106996079782b7ee87860089a0b2348bf7cb840f252d3"
  "1e0f096c2b51c234f1d20725c793e1b5b6d556db model.safetensors 492d8aa1951c7c64ed5386743d47bb5245b1a62f929cbc1720f99aba995f02f8"
  "1e0f096c2b51c234f1d20725c793e1b5b6d556db query_0_SparseStaticEmbedding/model.safetensors 336ae862c6ee224095e2155085bbe79f076af77caa4b403a11e8cd0ec9f0ceb5"
)
revisions=()
for entry in "${R2[@]}"; do
  read -r rev file sha <<<"$entry"
  revisions+=("$rev")
  ok=1
  grep -qE "^$sha  [^/]+/[^/]+/resolve/$rev/$file\$" <<<"$lines" && ok=0
  check "the weights $file of revision $rev have the SHA-256 of R2" "$ok"
done

# Every revision of the list is one of R2's, and each has its tokenizer.
listed=$(sed -nE 's|^[0-9a-f]{64}  [^/]+/[^/]+/resolve/([0-9a-f]{40})/.*$|\1|p' <<<"$lines" | sort -u)
known=$(printf '%s\n' "${revisions[@]}" | sort -u)
check "the list has the eleven revisions of R2 and no other" "$([[ $listed == "$known" ]] && echo 0 || echo 1)" \
  "$(diff <(echo "$listed") <(echo "$known") || true)"
while read -r rev; do
  ok=1
  grep -qE "/resolve/$rev/([^/]+/)?tokenizer\.json\$" <<<"$lines" && ok=0
  check "revision $rev has its tokenizer" "$ok"
done <<<"$known"

# Nothing at build or start reads the list or the hub: not the crates, the build configuration,
# the tools nor the images.
places=()
for p in crates tools Cargo.toml .cargo scripts/docker scripts/release; do
  [[ -e $p ]] && places+=("$p")
done
readers=$(git grep -n -I -F -e "embed-weights" -e "${SOURCE#https://}" -e ".tools/embed" -- "${places[@]}" || true)
check "nothing at build or start fetches a weight" "$([[ -z $readers ]] && echo 0 || echo 1)" "$readers"

echo "embed_weights_test: $passed passed, $failed failed"
[[ $failed -eq 0 ]]
