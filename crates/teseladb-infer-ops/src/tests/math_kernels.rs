//! Every kernel that computes with the math kernels names the ones of the CPU it is built for (026 FR-081, FR-121,
//! T374): its float and quantized kernels are this CPU's fastest, the ones a model prepared for it computes with.

use teseladb_infer::tensor::Element;
use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::cpu::detected_cpu;
use crate::tests::support::OpTester;

/// Which math kernels a node names.
#[derive(Clone, Copy, Debug)]
enum Names {
    Float,
    Quant,
    Both,
}

/// A node of `op` with inputs of the given element types (of one element each) and integer attributes.
struct Node {
    op: &'static str,
    tester: OpTester,
}

impl Node {
    fn standard(op: &'static str, version: i64) -> Node {
        Node { op, tester: OpTester::with_opset(op, version) }
    }

    fn contrib(op: &'static str) -> Node {
        Node { op, tester: OpTester::with_domain(op, 1, ONNX_DOMAIN_CONTRIB) }
    }

    fn input<T: Element + Default>(mut self, dims: &[usize]) -> Node {
        let n = dims.iter().product();
        self.tester.add_input::<T>(dims, &vec![T::default(); n]);
        self
    }

    fn weight<T: Element + Default>(mut self, dims: &[usize]) -> Node {
        let n = dims.iter().product();
        self.tester.add_input_initializer::<T>(dims, &vec![T::default(); n], true);
        self
    }

    fn int(mut self, name: &str, value: i64) -> Node {
        self.tester.add_attribute_int(name, value);
        self
    }

    fn ints(mut self, name: &str, values: &[i64]) -> Node {
        self.tester.add_attribute_ints(name, values);
        self
    }

    fn string(mut self, name: &str, value: &str) -> Node {
        self.tester.add_attribute_string(name, value);
        self
    }

    fn output<T: Element + Default>(mut self) -> Node {
        self.tester.add_output::<T>(&[1], &[T::default()]);
        self
    }

    /// The node names this CPU's kernels: those of `names`, and no other CPU's.
    fn check(self, names: Names) {
        let cpu = detected_cpu();
        let op = self.op;
        let (float, quant) = self.tester.math_kernels().unwrap_or_else(|e| panic!("{op}: {e}"));
        let (want_float, want_quant) = match names {
            Names::Float => (Some(cpu.float_kernel()), None),
            Names::Quant => (None, Some(cpu.quant_kernel())),
            Names::Both => (Some(cpu.float_kernel()), Some(cpu.quant_kernel())),
        };
        assert_eq!((float, quant), (want_float, want_quant), "{op}");
    }
}

#[test]
fn the_activations_and_unary_functions_name_the_cpus_float_kernel() {
    Node::standard("Tanh", 13).input::<f32>(&[2]).output::<f32>().check(Names::Float);
    Node::standard("Sigmoid", 13).input::<f32>(&[2]).output::<f32>().check(Names::Float);
    Node::standard("Gelu", 20).input::<f32>(&[2]).output::<f32>().check(Names::Float);
    Node::standard("Exp", 13).input::<f32>(&[2]).output::<f32>().check(Names::Float);
    Node::contrib("QuickGelu").input::<f32>(&[2]).output::<f32>().check(Names::Float);
    Node::contrib("BiasGelu")
        .input::<f32>(&[2])
        .input::<f32>(&[2])
        .output::<f32>()
        .check(Names::Float);
}

#[test]
fn the_convolutions_and_products_name_the_cpus_kernels() {
    Node::standard("Conv", 11)
        .input::<f32>(&[1, 1, 3, 3])
        .weight::<f32>(&[1, 1, 2, 2])
        .output::<f32>()
        .check(Names::Float);
    Node::standard("ConvTranspose", 11)
        .input::<f32>(&[1, 1, 3, 3])
        .weight::<f32>(&[1, 1, 2, 2])
        .output::<f32>()
        .check(Names::Float);
    Node::standard("Einsum", 12)
        .string("equation", "ij,jk->ik")
        .input::<f32>(&[2, 2])
        .input::<f32>(&[2, 2])
        .output::<f32>()
        .check(Names::Float);
    Node::standard("ConvInteger", 10)
        .input::<u8>(&[1, 1, 3, 3])
        .weight::<u8>(&[1, 1, 2, 2])
        .output::<i32>()
        .check(Names::Quant);
    Node::standard("QLinearConv", 10)
        .input::<u8>(&[1, 1, 3, 3])
        .input::<f32>(&[])
        .input::<u8>(&[])
        .weight::<u8>(&[1, 1, 2, 2])
        .input::<f32>(&[])
        .input::<u8>(&[])
        .input::<f32>(&[])
        .input::<u8>(&[])
        .output::<u8>()
        .check(Names::Both);
    Node::standard("QLinearMatMul", 10)
        .input::<u8>(&[2, 2])
        .input::<f32>(&[])
        .input::<u8>(&[])
        .weight::<u8>(&[2, 2])
        .input::<f32>(&[])
        .input::<u8>(&[])
        .input::<f32>(&[])
        .input::<u8>(&[])
        .output::<u8>()
        .check(Names::Both);
    Node::standard("QuantizeLinear", 21)
        .input::<f32>(&[2])
        .input::<f32>(&[])
        .input::<u8>(&[])
        .output::<u8>()
        .check(Names::Float);
    Node::contrib("DynamicQuantizeMatMul")
        .input::<f32>(&[2, 2])
        .weight::<i8>(&[2, 2])
        .input::<f32>(&[])
        .output::<f32>()
        .check(Names::Both);
    Node::contrib("MatMulIntegerToFloat")
        .input::<u8>(&[2, 2])
        .weight::<u8>(&[2, 2])
        .input::<f32>(&[])
        .input::<f32>(&[])
        .output::<f32>()
        .check(Names::Quant);
    Node::contrib("QGemm")
        .input::<u8>(&[2, 2])
        .input::<f32>(&[])
        .input::<u8>(&[])
        .weight::<u8>(&[2, 2])
        .input::<f32>(&[])
        .input::<u8>(&[])
        .output::<f32>()
        .check(Names::Both);
}

#[test]
fn the_attentions_and_rotary_embeddings_name_the_cpus_float_kernel() {
    Node::standard("Attention", 23)
        .input::<f32>(&[1, 1, 2, 8])
        .input::<f32>(&[1, 1, 2, 8])
        .input::<f32>(&[1, 1, 2, 8])
        .output::<f32>()
        .check(Names::Float);
    Node::standard("RotaryEmbedding", 23)
        .input::<f32>(&[1, 1, 2, 8])
        .input::<f32>(&[2, 4])
        .input::<f32>(&[2, 4])
        .output::<f32>()
        .check(Names::Float);
    Node::contrib("Attention")
        .int("num_heads", 1)
        .input::<f32>(&[1, 2, 8])
        .weight::<f32>(&[8, 24])
        .output::<f32>()
        .check(Names::Float);
    Node::contrib("MultiHeadAttention")
        .int("num_heads", 1)
        .input::<f32>(&[1, 2, 8])
        .output::<f32>()
        .check(Names::Float);
    Node::contrib("GroupQueryAttention")
        .int("num_heads", 1)
        .int("kv_num_heads", 1)
        .input::<f32>(&[1, 2, 8])
        .output::<f32>()
        .check(Names::Float);
    Node::contrib("RotaryEmbedding")
        .input::<f32>(&[1, 2, 8])
        .input::<i64>(&[1])
        .input::<f32>(&[2, 4])
        .input::<f32>(&[2, 4])
        .output::<f32>()
        .check(Names::Float);
    Node::contrib("MRotaryEmbedding")
        .ints("mrope_section", &[2, 1, 1])
        .input::<f32>(&[1, 2, 8])
        .input::<i64>(&[3, 1, 2])
        .input::<f32>(&[2, 4])
        .input::<f32>(&[2, 4])
        .output::<f32>()
        .check(Names::Float);
    Node::contrib("LinearAttention")
        .int("q_num_heads", 1)
        .int("kv_num_heads", 1)
        .input::<f32>(&[1, 2, 8])
        .output::<f32>()
        .check(Names::Float);
    Node::contrib("QAttention")
        .int("num_heads", 1)
        .input::<u8>(&[1, 2, 8])
        .weight::<u8>(&[8, 24])
        .input::<f32>(&[24])
        .input::<f32>(&[])
        .input::<f32>(&[])
        .output::<f32>()
        .check(Names::Both);
    Node::contrib("DynamicQuantizeLSTM")
        .int("hidden_size", 2)
        .input::<f32>(&[1, 1, 2])
        .weight::<i8>(&[1, 2, 8])
        .weight::<i8>(&[1, 2, 8])
        .output::<f32>()
        .check(Names::Quant);
}
