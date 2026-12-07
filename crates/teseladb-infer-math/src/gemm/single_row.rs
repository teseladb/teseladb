// Origin: 1554aa0b046c3c02734613ef8ab1105bd55449f7d76116d342d17e1c630cb523
//! The products of one row, as the original's `MlasSgemmOperation` takes them before packing `B`: with `M = 1`, `A`
//! not transposed, `alpha` 1 and `beta` 0 or 1, the kernel of one row reads `B` where it is stored. With `N = 1` and
//! `B` and `C` contiguous (`ldb = ldc = 1`) the product is the same one transposed, `Cᵀ = op(B)ᵀ · op(A)ᵀ`, so the
//! same kernels run with `A` and `B` swapped and the transposition of `A` flipped; the original does that only on
//! x86_64. Which kernels exist depends on the instruction set ([`KernelElement::single_row_kernel`]): on x86_64 from
//! AVX up, on aarch64 with NEON when `B` is not transposed; `f64` has none.

use super::kernels::{SingleRowArgs, SingleRowKernel};
use super::{Element, Gemm, Transpose};
use crate::inplace::StridedMut;
use crate::platform::FloatKernel;

/// How a product maps onto a kernel of one row: whether its operands are swapped, and the transposition of the
/// matrix the kernel reads.
fn shape<T: Element>(g: &Gemm<'_, T>, ldc: usize) -> Option<(bool, Transpose)> {
    let unit = g.alpha == T::from(1.0) && (g.beta == T::from(0.0) || g.beta == T::from(1.0));
    if !unit {
        return None;
    }
    if g.m == 1 && g.trans_a == Transpose::No {
        return Some((false, g.trans_b));
    }
    if g.n == 1 && g.ldb == 1 && ldc == 1 {
        let flipped = match g.trans_a {
            Transpose::No => Transpose::Yes,
            Transpose::Yes => Transpose::No,
        };
        return Some((true, flipped));
    }
    None
}

/// The kernel of one row that runs the product with `kernel`, or [`SingleRowKernel::None`].
pub(crate) fn path<T: Element>(
    g: &Gemm<'_, T>,
    kernel: FloatKernel,
    ldc: usize,
) -> SingleRowKernel {
    match shape(g, ldc) {
        Some((swapped, trans)) => T::single_row_kernel(kernel.choice(), trans, swapped),
        None => SingleRowKernel::None,
    }
}

/// Runs the product with a kernel of one row if it has one, and says whether it did. The caller checked the operands
/// against the shape and that `m`, `n` and `k` are not 0.
pub(crate) fn run<T: Element>(
    g: &Gemm<'_, T>,
    kernel: FloatKernel,
    c: &mut StridedMut<'_, T>,
) -> bool {
    let chosen = path(g, kernel, c.ld());
    if chosen == SingleRowKernel::None {
        return false;
    }
    // A kernel was chosen, so `shape` matched: one row of a plain `A`, or else, on x86_64 alone (the other
    // architectures have no kernel for swapped operands, see `single_row_kernel`), one column with swapped operands.
    let zero_mode = g.beta == T::from(0.0);
    #[cfg(target_arch = "x86_64")]
    if !(g.m == 1 && g.trans_a == Transpose::No) {
        // `op(B)` is one column of `k` contiguous elements and `C` one column of `m`, contiguous with `ldc = 1`.
        let mut column = c.sub(0..g.m, 0..1);
        let Some(column) = column.contiguous_mut() else {
            unreachable!("one column with a leading dimension of 1 is contiguous")
        };
        let args = SingleRowArgs {
            a: &g.b[..g.k],
            b: g.a,
            ldb: g.lda,
            c: column,
            k: g.k,
            n: g.m,
            zero_mode,
        };
        T::run_single_row(chosen, args);
        return true;
    }
    let row = &mut c.row_mut(0)[..g.n];
    let args =
        SingleRowArgs { a: &g.a[..g.k], b: g.b, ldb: g.ldb, c: row, k: g.k, n: g.n, zero_mode };
    T::run_single_row(chosen, args);
    true
}
