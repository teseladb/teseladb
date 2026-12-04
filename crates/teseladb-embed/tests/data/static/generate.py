"""Generates the test data of the level-1 maths of teseladb-embed (026 T058, T071) with quantize_static.py.

The tool lives in embed/tools/ of the compatibility repository. Run once with its pinned environment
(embed/tools/venv.sh prints its python):
  <venv python> -I generate.py <compatibility repository>/embed/tools <this folder>
Each conversion case is the tool's command run end to end on a fixed input; the encode cases call its `encode`.
Prints the SHA-256 of every file written.
"""

import hashlib
import pathlib
import subprocess
import sys

import numpy as np

tools = pathlib.Path(sys.argv[1]).resolve()
out = pathlib.Path(sys.argv[2]).resolve()
sys.path.insert(0, str(tools))
import quantize_static as qs  # noqa: E402

out.mkdir(parents=True, exist_ok=True)
written = []


def convert_case(name, tensor_name, table, dims, scale=None):
    source = out / f"{name}.in.safetensors"
    result = out / f"{name}.out.safetensors"
    qs.write_safetensors(source, {tensor_name: table})
    args = [sys.executable, "-I", str(tools / "quantize_static.py"), "--input", str(source), "--dims", str(dims),
            "--output", str(result)]
    if scale is not None:
        args += ["--scale", repr(scale)]
    done = subprocess.run(args, check=True, capture_output=True, text=True)
    print(name, done.stdout.strip())
    written.extend([source, result])


# A: the hand case of the tool's tests, default scale.
convert_case("table_a", "embeddings", np.array([[0.5, -1.0, 9.0], [1.0, 0.0, -9.0]], dtype=np.float32), 2)

# B: explicit scale 3: the exact product of float32(1/6) * 3, halves to even and saturation on both sides.
sixth = float(np.float32(1.0 / 6.0))
convert_case(
    "table_b",
    "embedding.weight",
    np.array(
        [
            [sixth, 0.5, 1.5, 2.5, -0.5, 42.5, -42.5, 100.0, 7.0],
            [-sixth, 0.0, -0.0, 1e-8, -1.5, 42.0, -42.4, -100.0, 7.0],
        ],
        dtype=np.float32,
    ),
    8,
    3.0,
)

rng = np.random.default_rng(20261204)
# C: a float16 table of 50 x 24 cut to 16 dimensions, default scale.
convert_case("table_c", "embeddings", rng.normal(0.0, 0.3, size=(50, 24)).astype(np.float16), 16)
# D: a float64 table of 33 x 20 kept whole, scale 64 that saturates its largest values.
convert_case("table_d", "embeddings", rng.normal(0.0, 1.0, size=(33, 20)).astype(np.float64), 20, 64.0)

# Encode cases: rows, weights and token lists, with the tool's vectors, normalized and not.
rows = rng.integers(-127, 128, size=(40, 24), dtype=np.int64).astype(np.int8)
rows[0, :] = 127
rows[1, :] = -127
weights = rng.integers(0, 256, size=40, dtype=np.int64).astype(np.uint8)
weights[0] = 255
weights[1] = 255
scale = np.float32(97.25)
tensors = {"rows": rows, "weights": weights, "scale": np.array([scale], dtype=np.float32)}
lists = [
    [5],
    [5, 5],
    [2, 3, 4, 5, 6],
    rng.integers(2, 40, size=17).tolist(),
    rng.integers(0, 40, size=300).tolist(),
    rng.integers(0, 40, size=16384).tolist(),
    [0] * 16384,
]
for i, tokens in enumerate(lists):
    tensors[f"tokens_{i}"] = np.array(tokens, dtype=np.int32)
    for label, w in (("weighted", weights), ("plain", None)):
        normalized = qs.encode(rows, tokens, weights=w)
        plain = qs.encode(rows, tokens, weights=w, normalize=False, scale=scale)
        tensors[f"normalized_{label}_{i}"] = normalized
        tensors[f"unnormalized_{label}_{i}"] = plain
encode_path = out / "encode_cases.safetensors"
qs.write_safetensors(encode_path, tensors)
written.append(encode_path)

for path in written:
    print(path.name, hashlib.sha256(path.read_bytes()).hexdigest())
