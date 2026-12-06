// Origin: ccc8a5d42c4024ddec206b9ba7bb79cc9c7fbab98b8d39ca56a9b55407ecf574
// Origin: bf9646e5a43b324d2dd4f74991dfdd434e3a8b9122676f5096b1b3558cfa77f3
//! The selectors of Q/DQ groups the transformer of level 2 does not register and the manager of selectors
//! ([`super::SelectorManager`]) does, from the original's `qdq_selectors`.

use super::selectors::{NodeGroupSelector, Selection, is_16bit};
use crate::tensor::DataType;

/// A DQ of the input, up to two of the bounds, a Clip, and a Q of the type of the input.
#[derive(Clone, Copy, Debug)]
pub struct ClipNodeGroupSelector {
    /// 16-bit types too.
    pub allow_16bit: bool,
}

impl Default for ClipNodeGroupSelector {
    fn default() -> ClipNodeGroupSelector {
        ClipNodeGroupSelector { allow_16bit: true }
    }
}

impl NodeGroupSelector for ClipNodeGroupSelector {
    fn check(&self, s: &Selection<'_, '_>) -> bool {
        if !(1..=3).contains(&s.dq.len()) || !s.check_qdq_nodes(Some(s.dq.len()), false) {
            return false;
        }
        let input = s.dq_type(0);
        input == s.q_type(0) && (self.allow_16bit || !is_16bit(input))
    }
}

/// The checks of a selector whose Q node is optional and whose DQ types are limited, as the original's Einsum and
/// Reciprocal selectors.
fn optional_q_check(s: &Selection<'_, '_>, allow_int8: bool, allow_16bit: bool) -> bool {
    if !s.check_qdq_nodes(None, true) {
        return false;
    }
    let types_ok = (0..s.dq.len()).all(|k| {
        let dtype = s.dq_type(k);
        (allow_int8 || dtype != Some(DataType::I8)) && (allow_16bit || !is_16bit(dtype))
    });
    types_ok && (s.q.is_empty() || s.dq_type(0) == s.q_type(0))
}

/// DQ nodes of each input, an Einsum, and an optional Q.
#[derive(Clone, Copy, Debug)]
pub struct EinsumNodeGroupSelector {
    /// Signed 8-bit types too.
    pub allow_int8: bool,
    /// 16-bit types too.
    pub allow_16bit: bool,
}

impl Default for EinsumNodeGroupSelector {
    fn default() -> EinsumNodeGroupSelector {
        EinsumNodeGroupSelector { allow_int8: true, allow_16bit: true }
    }
}

impl NodeGroupSelector for EinsumNodeGroupSelector {
    fn check(&self, s: &Selection<'_, '_>) -> bool {
        optional_q_check(s, self.allow_int8, self.allow_16bit)
    }
}

/// A DQ, a Reciprocal, and an optional Q.
#[derive(Clone, Copy, Debug)]
pub struct ReciprocalNodeGroupSelector {
    /// Signed 8-bit types too.
    pub allow_int8: bool,
    /// 16-bit types too.
    pub allow_16bit: bool,
}

impl Default for ReciprocalNodeGroupSelector {
    fn default() -> ReciprocalNodeGroupSelector {
        ReciprocalNodeGroupSelector { allow_int8: true, allow_16bit: true }
    }
}

impl NodeGroupSelector for ReciprocalNodeGroupSelector {
    fn check(&self, s: &Selection<'_, '_>) -> bool {
        optional_q_check(s, self.allow_int8, self.allow_16bit)
    }
}

/// A DQ of the data and an optional one of the constant value, a Pad, and a Q of one type.
#[derive(Clone, Copy, Debug, Default)]
pub struct PadNodeGroupSelector;

impl NodeGroupSelector for PadNodeGroupSelector {
    fn check(&self, s: &Selection<'_, '_>) -> bool {
        if !(1..=2).contains(&s.dq.len()) || !s.check_qdq_nodes(Some(s.dq.len()), false) {
            return false;
        }
        let input = s.dq_type(0);
        input == s.q_type(0) && (s.dq.len() == 1 || s.dq_type(1) == input)
    }
}

/// DQ nodes of the input, the scale and the optional bias, an InstanceNormalization or LayerNormalization, and a Q.
#[derive(Clone, Copy, Debug, Default)]
pub struct InstanceAndLayerNormalizationNodeGroupSelector;

impl NodeGroupSelector for InstanceAndLayerNormalizationNodeGroupSelector {
    fn check(&self, s: &Selection<'_, '_>) -> bool {
        s.check_qdq_nodes(None, false)
            && s.dq_type(0) == s.q_type(0)
            && (s.dq.len() <= 2 || s.dq_type(2) == Some(DataType::I32))
    }
}

/// DQ nodes of the input, the scale and the bias, and optionally of the mean and variance, a BatchNormalization, and
/// a Q.
#[derive(Clone, Copy, Debug)]
pub struct BatchNormalizationNodeGroupSelector {
    /// A signed 8-bit input, with a scale of its type.
    pub int8_allowed: bool,
}

impl Default for BatchNormalizationNodeGroupSelector {
    fn default() -> BatchNormalizationNodeGroupSelector {
        BatchNormalizationNodeGroupSelector { int8_allowed: true }
    }
}

impl NodeGroupSelector for BatchNormalizationNodeGroupSelector {
    fn check(&self, s: &Selection<'_, '_>) -> bool {
        if !(3..=5).contains(&s.dq.len()) || !s.check_qdq_nodes(Some(s.dq.len()), false) {
            return false;
        }
        let input = s.dq_type(0);
        if input != s.q_type(0) {
            return false;
        }
        input != Some(DataType::I8) || (self.int8_allowed && s.dq_type(1) == input)
    }
}

/// Two DQ nodes of one type and a comparison that writes booleans.
#[derive(Clone, Copy, Debug, Default)]
pub struct LogicalComparisonNodeGroupSelector;

impl NodeGroupSelector for LogicalComparisonNodeGroupSelector {
    fn check(&self, s: &Selection<'_, '_>) -> bool {
        s.check_qdq_nodes(None, true) && s.dq_type(0) == s.dq_type(1)
    }
}

/// A DQ, a TopK, and a Q with equal constant scalar scales and zero points.
#[derive(Clone, Copy, Debug, Default)]
pub struct TopKNodeGroupSelector;

impl NodeGroupSelector for TopKNodeGroupSelector {
    fn check(&self, s: &Selection<'_, '_>) -> bool {
        s.single_dq_group()
            && s.q.len() == 1
            && s.dq_type(0) == s.q_type(0)
            && s.pair_supported(s.q[0], s.dq[0])
    }
}

/// A DQ of the first input, a CumSum, and a Q of its type.
#[derive(Clone, Copy, Debug, Default)]
pub struct CumSumNodeGroupSelector;

impl NodeGroupSelector for CumSumNodeGroupSelector {
    fn check(&self, s: &Selection<'_, '_>) -> bool {
        s.check_qdq_nodes(Some(1), false) && s.dq_type(0) == s.q_type(0)
    }
}

/// DQ nodes of the data and the updates, a ScatterElements, and a Q, all of one type.
#[derive(Clone, Copy, Debug, Default)]
pub struct ScatterElementsNodeGroupSelector;

impl NodeGroupSelector for ScatterElementsNodeGroupSelector {
    fn check(&self, s: &Selection<'_, '_>) -> bool {
        s.check_qdq_nodes(Some(2), false)
            && s.dq_type(0) == s.dq_type(1)
            && s.dq_type(0) == s.q_type(0)
    }
}

/// DQ nodes of the input and the scale, an RMSNormalization, and a Q of the type of the input.
#[derive(Clone, Copy, Debug, Default)]
pub struct RmsNormalizationNodeGroupSelector;

impl NodeGroupSelector for RmsNormalizationNodeGroupSelector {
    fn check(&self, s: &Selection<'_, '_>) -> bool {
        s.check_qdq_nodes(None, false) && s.dq_type(0) == s.q_type(0)
    }
}
