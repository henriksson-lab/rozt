//! Compiled scalar predicates shared by object tables and cross-dataset collections.
//!
//! Wire domains keep their own query language.  They lower their scalar clauses to this small
//! typed plan exactly once, after resolving column identity and numeric type against their own
//! schema.  Evaluation then contains no string lookup policy, allocation, or dynamic dispatch.

/// Whether a source query language accepts reversed range endpoints.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RangeOrder {
    Normalize,
    RejectReversed,
}

/// Domain-neutral input used while lowering a wire predicate.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ScalarRange<'a> {
    pub(crate) column: &'a str,
    pub(crate) minimum: f64,
    pub(crate) maximum: f64,
}

#[derive(Clone, Debug, PartialEq)]
struct CompiledRange<Column> {
    column: Column,
    minimum: f64,
    maximum: f64,
}

/// An AND of scalar numeric ranges whose columns have already been resolved by a domain schema.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CompiledScalarPredicates<Column> {
    ranges: Vec<CompiledRange<Column>>,
}

impl<Column> CompiledScalarPredicates<Column> {
    pub(crate) fn compile<'a>(
        ranges: impl IntoIterator<Item = ScalarRange<'a>>,
        order: RangeOrder,
        mut resolve_numeric: impl FnMut(&str) -> Result<Column, String>,
    ) -> Result<Self, String> {
        let ranges = ranges
            .into_iter()
            .map(|range| {
                if !range.minimum.is_finite() || !range.maximum.is_finite() {
                    return Err(format!(
                        "range predicate for {} must have finite endpoints",
                        range.column
                    ));
                }
                let (minimum, maximum) = match order {
                    RangeOrder::Normalize => (
                        range.minimum.min(range.maximum),
                        range.minimum.max(range.maximum),
                    ),
                    RangeOrder::RejectReversed if range.minimum > range.maximum => {
                        return Err(format!(
                            "range predicate for {} has reversed endpoints",
                            range.column
                        ));
                    }
                    RangeOrder::RejectReversed => (range.minimum, range.maximum),
                };
                Ok(CompiledRange {
                    column: resolve_numeric(range.column)?,
                    minimum,
                    maximum,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(Self { ranges })
    }

    /// Evaluate one logical row. Missing and non-finite values never match.
    pub(crate) fn matches(
        &self,
        mut value: impl FnMut(&Column) -> Result<Option<f64>, String>,
    ) -> Result<bool, String> {
        for range in &self.ranges {
            let Some(value) = value(&range.column)? else {
                return Ok(false);
            };
            if !value.is_finite() || value < range.minimum || value > range.maximum {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Intersect an existing row mask with the compiled scalar clauses. Values are fetched
    /// directly from domain-owned columnar storage; no row object is constructed.
    pub(crate) fn intersect_mask(
        &self,
        mask: &mut [bool],
        mut value: impl FnMut(&Column, usize) -> Result<Option<f64>, String>,
    ) -> Result<(), String> {
        for range in &self.ranges {
            for (row, included) in mask.iter_mut().enumerate() {
                if !*included {
                    continue;
                }
                let Some(value) = value(&range.column, row)? else {
                    *included = false;
                    continue;
                };
                *included = value.is_finite() && value >= range.minimum && value <= range.maximum;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, collections::BTreeMap, time::Instant};

    #[test]
    fn compilation_resolves_columns_once_and_evaluation_is_typed() {
        let resolutions = Cell::new(0);
        let plan = CompiledScalarPredicates::compile(
            [
                ScalarRange {
                    column: "area",
                    minimum: 2.0,
                    maximum: 8.0,
                },
                ScalarRange {
                    column: "signal",
                    minimum: 3.0,
                    maximum: 9.0,
                },
            ],
            RangeOrder::RejectReversed,
            |name| {
                resolutions.set(resolutions.get() + 1);
                Ok(match name {
                    "area" => 0,
                    "signal" => 1,
                    _ => return Err("unknown column".into()),
                })
            },
        )
        .unwrap();
        assert_eq!(resolutions.get(), 2);
        let rows = [[Some(4.0), Some(7.0)], [Some(4.0), None]];
        assert!(plan.matches(|column| Ok(rows[0][*column])).unwrap());
        assert!(!plan.matches(|column| Ok(rows[1][*column])).unwrap());
        assert_eq!(resolutions.get(), 2);
    }

    #[test]
    fn columnar_mask_matches_row_evaluation() {
        let columns = BTreeMap::from([
            ("area", vec![1.0, 4.0, f64::NAN, 7.0]),
            ("signal", vec![9.0, 5.0, 5.0, 2.0]),
        ]);
        let plan = CompiledScalarPredicates::compile(
            [
                ScalarRange {
                    column: "area",
                    minimum: 2.0,
                    maximum: 8.0,
                },
                ScalarRange {
                    column: "signal",
                    minimum: 3.0,
                    maximum: 6.0,
                },
            ],
            RangeOrder::RejectReversed,
            |name| Ok(name.to_owned()),
        )
        .unwrap();
        let mut mask = vec![true; 4];
        plan.intersect_mask(&mut mask, |column, row| {
            Ok(Some(columns[column.as_str()][row]))
        })
        .unwrap();
        assert_eq!(mask, vec![false, true, false, false]);
        for row in 0..mask.len() {
            assert_eq!(
                mask[row],
                plan.matches(|column| Ok(Some(columns[column.as_str()][row])))
                    .unwrap()
            );
        }
    }

    #[test]
    fn range_order_and_schema_errors_are_explicit() {
        let reversed = [ScalarRange {
            column: "area",
            minimum: 8.0,
            maximum: 2.0,
        }];
        assert!(
            CompiledScalarPredicates::compile(reversed, RangeOrder::RejectReversed, |_| Ok(0usize))
                .is_err()
        );
        assert!(
            CompiledScalarPredicates::compile(reversed, RangeOrder::Normalize, |_| {
                Err::<usize, _>("identity columns are not gateable".into())
            })
            .is_err()
        );
    }

    #[test]
    fn object_collection_and_tracking_scalar_semantics_agree() {
        let columns = [
            vec![Some(0.0), Some(2.0), None, Some(f64::NAN), Some(8.0)],
            vec![Some(1.0), Some(4.0), Some(5.0), Some(6.0), Some(9.0)],
        ];
        let ranges = [
            ScalarRange {
                column: "area",
                minimum: 0.0,
                maximum: 8.0,
            },
            ScalarRange {
                column: "signal",
                minimum: 1.0,
                maximum: 6.0,
            },
        ];
        let object = CompiledScalarPredicates::compile(
            ranges,
            RangeOrder::Normalize,
            |name| match name {
                "area" => Ok(0usize),
                "signal" => Ok(1usize),
                _ => Err("unknown object column".into()),
            },
        )
        .unwrap();
        let collection = CompiledScalarPredicates::compile(
            ranges,
            RangeOrder::RejectReversed,
            |name| match name {
                "area" => Ok(0usize),
                "signal" => Ok(1usize),
                _ => Err("unknown collection column".into()),
            },
        )
        .unwrap();
        let mut object_mask = vec![true; columns[0].len()];
        let mut collection_mask = object_mask.clone();
        object
            .intersect_mask(&mut object_mask, |column, row| Ok(columns[*column][row]))
            .unwrap();
        collection
            .intersect_mask(&mut collection_mask, |column, row| {
                Ok(columns[*column][row])
            })
            .unwrap();
        assert_eq!(object_mask, collection_mask);
        assert_eq!(object_mask, [true, true, false, false, false]);
        for row in 0..object_mask.len() {
            assert_eq!(
                object_mask[row],
                object
                    .matches(|column| Ok(columns[*column][row]))
                    .unwrap(),
                "tracking row evaluation diverged at row {row}"
            );
        }
    }

    /// Evidence-only release benchmark. It deliberately has no wall-clock assertion: CI machine
    /// speed is not a semantic contract. The mask and numeric columns are the only row-sized
    /// allocations, proving that evaluation does not construct a property map per observation.
    #[test]
    #[ignore = "run explicitly in release mode when evaluating columnar scale"]
    fn columnar_predicate_scale_100k_and_500k() {
        for rows in [100_000usize, 500_000] {
            let area = (0..rows).map(|row| (row % 101) as f64).collect::<Vec<_>>();
            let signal = (0..rows)
                .map(|row| ((row.wrapping_mul(17)) % 97) as f64)
                .collect::<Vec<_>>();
            let plan = CompiledScalarPredicates::compile(
                [
                    ScalarRange {
                        column: "area",
                        minimum: 20.0,
                        maximum: 80.0,
                    },
                    ScalarRange {
                        column: "signal",
                        minimum: 10.0,
                        maximum: 70.0,
                    },
                ],
                RangeOrder::RejectReversed,
                |name| match name {
                    "area" => Ok(0usize),
                    "signal" => Ok(1usize),
                    _ => Err("unknown benchmark column".into()),
                },
            )
            .unwrap();
            let mut mask = vec![true; rows];
            let started = Instant::now();
            plan.intersect_mask(&mut mask, |column, row| {
                Ok(Some(if *column == 0 { area[row] } else { signal[row] }))
            })
            .unwrap();
            let matched = mask.iter().filter(|included| **included).count();
            assert!(matched > 0 && matched < rows);
            eprintln!(
                "columnar predicate: {rows} rows, {matched} matched, {:.3} ms, {} row bytes",
                started.elapsed().as_secs_f64() * 1_000.0,
                area.len() * size_of::<f64>()
                    + signal.len() * size_of::<f64>()
                    + mask.len() * size_of::<bool>()
            );
        }
    }
}
