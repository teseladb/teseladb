// Origin: f79b6e36ea754b58a710f983b82cebe063bee09b14f6661b5592e2486877cedc
//! The loops of the poolings over one channel (026 T254, FR-117), from the original's functors (`pool_functors.h` of
//! `core/providers/cpu/nn`): `Pool{1,2,3}DTask` (the window clamped to the input, for LpPool before opset 18 and
//! GlobalLpPool), `MaxPool{1,2,3}DTask` (dilations and the index of the maximum), `AveragePool{1,2,3}DTask` (dilations
//! and the window clamped to the input and its tail padding) and `LpPool{1,2,3}DTask`.
//!
//! The original writes one functor for each of 1, 2 and 3 spatial dimensions with the same loops nested once more for
//! each; here one loop runs over the spatial dimensions of the pooling, the output positions and the window positions
//! both in row-major order (height, then width, then depth), which is the order of the original's nested loops.

/// The shape of a pooling over one channel: the spatial dimensions of the input and the output, the kernel, the
/// strides, the dilations and the padding (each axis's start, then each axis's end).
#[derive(Clone, Debug)]
pub(crate) struct Geometry {
    pub(crate) input: Vec<i64>,
    pub(crate) pooled: Vec<i64>,
    pub(crate) kernel: Vec<i64>,
    pub(crate) strides: Vec<i64>,
    pub(crate) dilations: Vec<i64>,
    pub(crate) pads: Vec<i64>,
}

/// Calls `f` with every index of `dims` in row-major order.
fn for_each_index(dims: &[i64], mut f: impl FnMut(&[i64])) {
    if dims.iter().any(|&d| d <= 0) {
        return;
    }
    let mut index = vec![0i64; dims.len()];
    loop {
        f(&index);
        let mut axis = dims.len();
        loop {
            if axis == 0 {
                return;
            }
            axis -= 1;
            index[axis] += 1;
            if index[axis] < dims[axis] {
                break;
            }
            index[axis] = 0;
        }
    }
}

/// The original's `math::is_a_ge_zero_and_a_lt_b`.
fn is_a_ge_zero_and_a_lt_b(a: i64, b: i64) -> bool {
    a >= 0 && a < b
}

impl Geometry {
    fn rank(&self) -> usize {
        self.input.len()
    }

    /// The row-major offset of `position` in the input.
    fn input_index(&self, position: &[i64]) -> i64 {
        position.iter().zip(&self.input).fold(0, |acc, (&p, &d)| acc * d + p)
    }

    /// The column-major offset of `position` in the input (`storage_order` 1).
    fn input_index_column_major(&self, position: &[i64]) -> i64 {
        position.iter().zip(&self.input).rev().fold(0, |acc, (&p, &d)| acc * d + p)
    }

    /// The window of output position `pooled`: each axis's start (its stride times the position, less its padding)
    /// and its end, `kernel · dilation` after the start.
    fn window(&self, pooled: &[i64]) -> (Vec<i64>, Vec<i64>) {
        let start: Vec<i64> =
            (0..self.rank()).map(|a| pooled[a] * self.strides[a] - self.pads[a]).collect();
        let end = (0..self.rank()).map(|a| start[a] + self.kernel[a] * self.dilations[a]).collect();
        (start, end)
    }

    /// Calls `f` with each position from `start` to `end` by the dilations, in row-major order, that falls inside the
    /// input.
    fn for_each_in_window(&self, start: &[i64], end: &[i64], mut f: impl FnMut(&[i64])) {
        let steps: Vec<i64> = (0..self.rank())
            .map(|a| {
                if end[a] > start[a] { (end[a] - start[a] - 1) / self.dilations[a] + 1 } else { 0 }
            })
            .collect();
        let mut position = vec![0i64; self.rank()];
        for_each_index(&steps, |step| {
            for a in 0..position.len() {
                position[a] = start[a] + step[a] * self.dilations[a];
            }
            if position.iter().zip(&self.input).all(|(&p, &d)| is_a_ge_zero_and_a_lt_b(p, d)) {
                f(&position);
            }
        });
    }
}

/// The operation of the original's `Pool{1,2,3}DTask`: `AveragePool`, `MaxPool<1>` or `LpPool` of `pool_base.h`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum PoolType {
    Average { count_include_pad: bool },
    Max,
    Lp { p: i64 },
}

/// The original's `Pool{1,2,3}DTask<float, PoolType>` over one channel: each window clamped to the input, with no
/// dilation.
pub(crate) fn pool_task(geometry: &Geometry, pool: PoolType, x_d: &[f32], y_d: &mut [f32]) {
    let mut pool_index = 0;
    for_each_index(&geometry.pooled.clone(), |pooled| {
        let rank = geometry.rank();
        let (mut start, mut end) = (vec![0i64; rank], vec![0i64; rank]);
        for a in 0..rank {
            let s = pooled[a] * geometry.strides[a] - geometry.pads[a];
            end[a] = (s + geometry.kernel[a]).min(geometry.input[a]);
            start[a] = s.max(0);
        }
        let mut yh = match pool {
            PoolType::Max => f32::MIN,
            PoolType::Average { .. } | PoolType::Lp { .. } => 0.0,
        };
        let extent: Vec<i64> = (0..rank).map(|a| end[a] - start[a]).collect();
        for_each_index(&extent, |offset| {
            let position: Vec<i64> = (0..rank).map(|a| start[a] + offset[a]).collect();
            let x = x_d[geometry.input_index(&position) as usize];
            match pool {
                PoolType::Average { .. } => yh += x,
                PoolType::Max => {
                    if x > yh {
                        yh = x;
                    }
                }
                PoolType::Lp { p } => yh += f64::from(x.abs()).powf(p as f64) as f32,
            }
        });
        match pool {
            PoolType::Average { count_include_pad: true } => {
                yh /= geometry.kernel.iter().product::<i64>() as f32;
            }
            PoolType::Average { count_include_pad: false } => {
                yh /= extent.iter().product::<i64>() as f32;
            }
            PoolType::Max => {}
            PoolType::Lp { p } => yh = yh.powf(1.0f32 / p as f32),
        }
        y_d[pool_index] = yh;
        pool_index += 1;
    });
}

/// An element MaxPool takes: its lowest value.
pub(crate) trait MaxValue: Copy + PartialOrd {
    const LOWEST: Self;
}

impl MaxValue for f32 {
    const LOWEST: f32 = f32::MIN;
}
impl MaxValue for f64 {
    const LOWEST: f64 = f64::MIN;
}
impl MaxValue for i8 {
    const LOWEST: i8 = i8::MIN;
}
impl MaxValue for u8 {
    const LOWEST: u8 = u8::MIN;
}

/// The original's `MaxPool{1,2,3}DTask` over channel `c`: the largest element of each dilated window and, when
/// `i_d` is given, its index in the whole input (`x_step` elements per channel) in the order `storage_order` says.
pub(crate) fn max_pool_task<T: MaxValue>(
    geometry: &Geometry,
    (c, x_step, storage_order): (i64, i64, i64),
    x_d: &[T],
    y_d: &mut [T],
    mut i_d: Option<&mut [i64]>,
) {
    let mut pool_index = 0;
    for_each_index(&geometry.pooled.clone(), |pooled| {
        let (start, end) = geometry.window(pooled);
        let mut yh = T::LOWEST;
        let mut found: Option<Vec<i64>> = None;
        geometry.for_each_in_window(&start, &end, |position| {
            let x = x_d[geometry.input_index(position) as usize];
            if found.is_none() || x > yh {
                yh = x;
                found = Some(position.to_vec());
            }
        });
        y_d[pool_index] = yh;
        if let Some(i_d) = i_d.as_deref_mut() {
            // The original's index of an empty window is that of -1 on each axis.
            let position = found.unwrap_or_else(|| vec![-1; geometry.rank()]);
            let offset = if storage_order == 0 || geometry.rank() == 1 {
                geometry.input_index(&position)
            } else {
                geometry.input_index_column_major(&position)
            };
            i_d[pool_index] = c * x_step + offset;
        }
        pool_index += 1;
    });
}

/// The original's `AveragePool{1,2,3}DTask` over one channel: the average of each dilated window, its end clamped to
/// the input and its tail padding, divided by the elements inside the input or, with `count_include_pad`, by the
/// window's positions up to that end.
pub(crate) fn average_pool_task(
    geometry: &Geometry,
    count_include_pad: bool,
    x_d: &[f32],
    y_d: &mut [f32],
) {
    let rank = geometry.rank();
    let mut pool_index = 0;
    for_each_index(&geometry.pooled.clone(), |pooled| {
        let (start, mut end) = geometry.window(pooled);
        for (a, end) in end.iter_mut().enumerate() {
            *end = (*end).min(geometry.input[a] + geometry.pads[rank + a]);
        }
        let mut y = 0.0f32;
        let mut total_elements = 0i32;
        geometry.for_each_in_window(&start, &end, |position| {
            y += x_d[geometry.input_index(position) as usize];
            total_elements += 1;
        });
        if total_elements > 0 {
            if count_include_pad {
                let size: i64 = (0..rank)
                    .map(|a| 1 + (end[a] - start[a] - 1) / geometry.dilations[a])
                    .product();
                y /= size as f32;
            } else {
                y /= total_elements as f32;
            }
        }
        y_d[pool_index] = y;
        pool_index += 1;
    });
}

/// The original's `LpPool{1,2,3}DTask` over one channel: the `p`-norm of each dilated window.
pub(crate) fn lp_pool_task(geometry: &Geometry, p: i64, x_d: &[f32], y_d: &mut [f32]) {
    let mut pool_index = 0;
    for_each_index(&geometry.pooled.clone(), |pooled| {
        let (start, end) = geometry.window(pooled);
        let mut y = 0.0f32;
        geometry.for_each_in_window(&start, &end, |position| {
            y +=
                f64::from(x_d[geometry.input_index(position) as usize].abs()).powf(p as f64) as f32;
        });
        y_d[pool_index] = y.powf(1.0f32 / p as f32);
        pool_index += 1;
    });
}
