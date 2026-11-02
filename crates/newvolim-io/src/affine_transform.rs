// Extracted mechanically by rust-refactor; replace this compatibility import with explicit dependencies.
use super::*;

fn check_operation_values(dimensions: usize, values: &[f64]) -> Result<(), TransformError> {
    if values.len() != dimensions {
        return Err(TransformError::DimensionMismatch {
            expected: dimensions,
            actual: values.len(),
        });
    }
    if values.iter().any(|value| !value.is_finite()) {
        return Err(TransformError::NonFiniteValue);
    }
    Ok(())
}

/// A dense homogeneous matrix. `matrix[row][column]` maps an `n`-element input into an
/// `n`-element output through an `(n + 1) × (n + 1)` affine matrix.
#[derive(Clone, Debug, PartialEq)]
pub struct AffineTransform {
    pub(super) matrix: Vec<Vec<f64>>,
}

impl AffineTransform {
    pub fn identity(dimensions: usize) -> Self {
        let mut matrix = vec![vec![0.0; dimensions + 1]; dimensions + 1];
        for (index, row) in matrix.iter_mut().enumerate() {
            row[index] = 1.0;
        }
        Self { matrix }
    }

    pub fn from_matrix(matrix: Vec<Vec<f64>>) -> Result<Self, TransformError> {
        let rows = matrix.len();
        if rows < 2 || matrix.iter().any(|row| row.len() != rows) {
            return Err(TransformError::InvalidAffineShape);
        }
        if matrix.iter().flatten().any(|value| !value.is_finite()) {
            return Err(TransformError::NonFiniteValue);
        }
        Ok(Self { matrix })
    }

    pub fn dimensions(&self) -> usize {
        self.matrix.len() - 1
    }

    pub fn matrix(&self) -> &[Vec<f64>] {
        &self.matrix
    }

    pub fn apply(&self, point: &[f64]) -> Result<Vec<f64>, TransformError> {
        if point.len() != self.dimensions() {
            return Err(TransformError::DimensionMismatch {
                expected: self.dimensions(),
                actual: point.len(),
            });
        }
        if point.iter().any(|value| !value.is_finite()) {
            return Err(TransformError::NonFiniteValue);
        }
        let homogeneous = point.iter().copied().chain(std::iter::once(1.0));
        let input: Vec<_> = homogeneous.collect();
        Ok(self.matrix[..self.dimensions()]
            .iter()
            .map(|row| row.iter().zip(&input).map(|(a, b)| a * b).sum())
            .collect())
    }

    /// Maps a physical point back to source coordinates when the affine's linear component is
    /// invertible. This is used for display-only annotation projections; physical coordinates
    /// remain the annotation authority.
    pub fn inverse_apply(&self, point: &[f64]) -> Result<Vec<f64>, TransformError> {
        let dimensions = self.dimensions();
        if point.len() != dimensions {
            return Err(TransformError::DimensionMismatch {
                expected: dimensions,
                actual: point.len(),
            });
        }
        if point.iter().any(|value| !value.is_finite()) {
            return Err(TransformError::NonFiniteValue);
        }
        let mut augmented = vec![vec![0.0; dimensions + 1]; dimensions];
        for (row_index, row) in augmented.iter_mut().enumerate() {
            for (column, value) in row.iter_mut().take(dimensions).enumerate() {
                *value = self.matrix[row_index][column];
            }
            row[dimensions] = point[row_index] - self.matrix[row_index][dimensions];
        }
        for pivot in 0..dimensions {
            let best = (pivot..dimensions)
                .max_by(|left, right| {
                    augmented[*left][pivot]
                        .abs()
                        .total_cmp(&augmented[*right][pivot].abs())
                })
                .expect("pivot range is non-empty");
            if augmented[best][pivot].abs() <= f64::EPSILON {
                return Err(TransformError::NonInvertible);
            }
            augmented.swap(pivot, best);
            let divisor = augmented[pivot][pivot];
            for value in &mut augmented[pivot][pivot..] {
                *value /= divisor;
            }
            let pivot_row = augmented[pivot].clone();
            for (row_index, row) in augmented.iter_mut().enumerate() {
                if row_index == pivot {
                    continue;
                }
                let factor = row[pivot];
                for (value, pivot_value) in row[pivot..].iter_mut().zip(&pivot_row[pivot..]) {
                    *value -= factor * pivot_value;
                }
            }
        }
        Ok(augmented.into_iter().map(|row| row[dimensions]).collect())
    }

    /// Returns `next ∘ self`: apply `self`, then apply `next`.
    pub fn then(&self, next: &Self) -> Result<Self, TransformError> {
        if self.dimensions() != next.dimensions() {
            return Err(TransformError::DimensionMismatch {
                expected: self.dimensions(),
                actual: next.dimensions(),
            });
        }
        let size = self.matrix.len();
        let mut result = vec![vec![0.0; size]; size];
        for (row, result_row) in result.iter_mut().enumerate() {
            for (column, cell) in result_row.iter_mut().enumerate() {
                *cell = (0..size)
                    .map(|index| next.matrix[row][index] * self.matrix[index][column])
                    .sum();
            }
        }
        Self::from_matrix(result)
    }

    pub fn from_operations(
        dimensions: usize,
        operations: &[CoordinateTransformation],
    ) -> Result<Self, TransformError> {
        let mut result = Self::identity(dimensions);
        for operation in operations {
            let operation = match operation {
                CoordinateTransformation::Identity => Self::identity(dimensions),
                CoordinateTransformation::Scale { scale } => Self::scale(dimensions, scale)?,
                CoordinateTransformation::Translation { translation } => {
                    Self::translation(dimensions, translation)?
                }
                CoordinateTransformation::Affine { matrix } => Self::from_matrix(matrix.clone())?,
                CoordinateTransformation::Sequence { transformations } => {
                    Self::from_operations(dimensions, transformations)?
                }
                CoordinateTransformation::Coordinates { .. } => {
                    return Err(TransformError::CoordinateFieldRequiresSampling);
                }
                CoordinateTransformation::ByDimension { transformations } => {
                    Self::from_dimension_operations(dimensions, transformations)?
                }
            };
            result = result.then(&operation)?;
        }
        Ok(result)
    }

    pub(super) fn from_dimension_operations(
        dimensions: usize,
        operations: &[DimensionTransformation],
    ) -> Result<Self, TransformError> {
        let mut result = Self::identity(dimensions);
        let mut outputs = HashSet::new();
        for operation in operations {
            if operation.input_axes.len() != operation.output_axes.len()
                || operation.input_axes.iter().any(|&axis| axis >= dimensions)
                || operation.output_axes.iter().any(|&axis| axis >= dimensions)
                || operation
                    .output_axes
                    .iter()
                    .any(|axis| !outputs.insert(*axis))
            {
                return Err(TransformError::InvalidDimensionMapping);
            }
            let n = operation.input_axes.len();
            let local = match operation.transformation.as_ref() {
                // A coordinate field on a time subspace is deliberately left
                // out of the affine matrix. Its exact samples are resolved by
                // the timeline reader; spatial consumers still receive the
                // correct affine part of the same byDimension transform.
                CoordinateTransformation::Coordinates { .. } => Self::identity(n),
                other => Self::from_operations(n, std::slice::from_ref(other))?,
            };
            for (out_local, &out_global) in operation.output_axes.iter().enumerate() {
                for cell in &mut result.matrix[out_global] {
                    *cell = 0.0;
                }
                for (in_local, &in_global) in operation.input_axes.iter().enumerate() {
                    result.matrix[out_global][in_global] = local.matrix[out_local][in_local];
                }
                result.matrix[out_global][dimensions] = local.matrix[out_local][n];
            }
        }
        if outputs.len() != dimensions {
            return Err(TransformError::InvalidDimensionMapping);
        }
        Ok(result)
    }

    pub(super) fn scale(dimensions: usize, scale: &[f64]) -> Result<Self, TransformError> {
        check_operation_values(dimensions, scale)?;
        let mut result = Self::identity(dimensions);
        for (axis, value) in scale.iter().enumerate() {
            result.matrix[axis][axis] = *value;
        }
        Ok(result)
    }

    pub(super) fn translation(
        dimensions: usize,
        translation: &[f64],
    ) -> Result<Self, TransformError> {
        check_operation_values(dimensions, translation)?;
        let mut result = Self::identity(dimensions);
        for (axis, value) in translation.iter().enumerate() {
            result.matrix[axis][dimensions] = *value;
        }
        Ok(result)
    }
}
