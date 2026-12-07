// Origin: a61661e228407cee945c853af4b24b79391cc8c7d2241e4a15672eaa9f47051d
// Origin: 13372e14d6a14a52de522eaf73ac007e9c6d9a5b00d37f56f3950417fa6c1c68
//! The arithmetic of the original's `Initializer` that the fusions of a Conv run on its weights (026 FR-126): element
//! by element addition, subtraction, product and division of weights of one size, a square root, and the scale of
//! each block of a weight along an axis. The elements are of single or double precision; each step is worked in double
//! precision and rounded to the weight's type, which gives what the type's own arithmetic gives.

use crate::model::Weight;
use crate::optimize::graph_edit::weight_f64s;
use crate::tensor::DataType;

/// A weight of floating point elements, to compute on.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct FloatWeight {
    pub(super) dtype: DataType,
    pub(super) dims: Vec<usize>,
    values: Vec<f64>,
}

impl FloatWeight {
    /// The weight, when its elements are of single or double precision.
    pub(super) fn of(weight: &Weight<'_>) -> Option<FloatWeight> {
        matches!(weight.dtype, DataType::F32 | DataType::F64).then(|| FloatWeight {
            dtype: weight.dtype,
            dims: weight.dims.clone(),
            values: weight_f64s(weight),
        })
    }

    /// Its number of elements.
    pub(super) fn size(&self) -> usize {
        self.values.len()
    }

    fn round(&self, v: f64) -> f64 {
        if self.dtype == DataType::F32 { f64::from(v as f32) } else { v }
    }

    fn zip(&mut self, other: &FloatWeight, f: fn(f64, f64) -> f64) {
        let rounded: Vec<f64> =
            self.values.iter().zip(&other.values).map(|(&a, &b)| self.round(f(a, b))).collect();
        self.values = rounded;
    }

    pub(super) fn add(&mut self, other: &FloatWeight) {
        self.zip(other, |a, b| a + b);
    }

    pub(super) fn sub(&mut self, other: &FloatWeight) {
        self.zip(other, |a, b| a - b);
    }

    pub(super) fn mul(&mut self, other: &FloatWeight) {
        self.zip(other, |a, b| a * b);
    }

    pub(super) fn div(&mut self, other: &FloatWeight) {
        self.zip(other, |a, b| a / b);
    }

    /// Adds `value`, of the weight's type, to every element.
    pub(super) fn add_scalar(&mut self, value: f64) {
        let value = self.round(value);
        let rounded: Vec<f64> = self.values.iter().map(|&a| self.round(a + value)).collect();
        self.values = rounded;
    }

    pub(super) fn sqrt(&mut self) {
        let rounded: Vec<f64> = self.values.iter().map(|&a| self.round(a.sqrt())).collect();
        self.values = rounded;
    }

    /// Multiplies each block of the dimensions from `axis` on by its scaler, or every element by the only one, as the
    /// original's `scale_by_axis` in row-major order; `false` when the scalers fit neither.
    pub(super) fn scale_by_axis(&mut self, scalers: &FloatWeight, axis: usize) -> bool {
        if !self.fits(scalers, axis, false) {
            return false;
        }
        let block: usize = self.dims.iter().skip(axis).product();
        if block == 0 {
            return true;
        }
        let scaled: Vec<f64> = self
            .values
            .iter()
            .enumerate()
            .map(|(k, &v)| {
                let s =
                    if scalers.size() == 1 { scalers.values[0] } else { scalers.values[k / block] };
                self.round(v * s)
            })
            .collect();
        self.values = scaled;
        true
    }

    /// Multiplies each element of each block of the dimensions from `axis` on by the scaler of its place in the block,
    /// or every element by the only one, as the original's `scale_by_axis` in column-major order; `false` when the
    /// scalers fit neither.
    pub(super) fn scale_by_axis_column_major(
        &mut self,
        scalers: &FloatWeight,
        axis: usize,
    ) -> bool {
        if !self.fits(scalers, axis, true) {
            return false;
        }
        let block: usize = self.dims.iter().skip(axis).product();
        if block == 0 {
            return true;
        }
        let scaled: Vec<f64> = self
            .values
            .iter()
            .enumerate()
            .map(|(k, &v)| {
                let s =
                    if scalers.size() == 1 { scalers.values[0] } else { scalers.values[k % block] };
                self.round(v * s)
            })
            .collect();
        self.values = scaled;
        true
    }

    /// Whether `scalers` fit a scale of this weight along `axis`: of its type, and one value, or one per block
    /// (`column_major` false) or per place in a block (true), the blocks being the dimensions from `axis` on.
    fn fits(&self, scalers: &FloatWeight, axis: usize, column_major: bool) -> bool {
        let block: usize = self.dims.iter().skip(axis).product();
        let blocks: usize = self.dims.iter().take(axis).product();
        scalers.dtype == self.dtype
            && (scalers.size() == 1 || scalers.size() == if column_major { block } else { blocks })
    }

    /// Its elements, little-endian.
    pub(super) fn bytes(&self) -> Vec<u8> {
        match self.dtype {
            DataType::F32 => self.values.iter().flat_map(|&v| (v as f32).to_le_bytes()).collect(),
            _ => self.values.iter().flat_map(|&v| v.to_le_bytes()).collect(),
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::FloatWeight;
    use crate::tensor::DataType;

    fn zeros(dtype: DataType, dims: &[usize]) -> FloatWeight {
        FloatWeight { dtype, dims: dims.to_vec(), values: vec![0.0; dims.iter().product()] }
    }

    // OptimizerInitializerTest.ScaleByAxisEmptyTensor
    #[test]
    fn scale_by_axis_empty_tensor() {
        let mut target = zeros(DataType::F32, &[2, 0]);
        assert!(target.scale_by_axis(&zeros(DataType::F32, &[2]), 1));
        assert_eq!(target.size(), 0);

        let mut target = zeros(DataType::F32, &[2, 0]);
        assert!(target.scale_by_axis_column_major(&zeros(DataType::F32, &[0]), 1));
        assert_eq!(target.size(), 0);

        let mut target = zeros(DataType::F32, &[0]);
        assert!(target.scale_by_axis(&zeros(DataType::F32, &[]), 0));
        assert_eq!(target.size(), 0);

        let mut target = zeros(DataType::F32, &[2, 0]);
        assert!(!target.scale_by_axis(&zeros(DataType::F32, &[3]), 1));

        let mut target = zeros(DataType::F32, &[2, 0]);
        assert!(!target.scale_by_axis(&zeros(DataType::F64, &[2]), 1));
    }
}
