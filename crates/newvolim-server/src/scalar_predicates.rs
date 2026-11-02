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
    use std::{cell::Cell, collections::BTreeMap};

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
}
