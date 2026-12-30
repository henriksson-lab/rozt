//! Layer deformation records of the HTTP contract. The field document and its evaluation live in
//! `blockflow-bspline` (one implementation for ROZT and the stitching pipeline) and are re-exported here.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub use blockflow_bspline::*;

/// ROZT policy for accepting a submitted field in a live editing session.
pub trait BSplineEdit: Sized {
    /// Admit a submitted grid as an edit of `current`. Pairs exceeding the fold limit are
    /// tolerated only where they are unchanged from `current` or from the dataset `sidecar` (so
    /// a loaded field is never rewritten and Undo or Reset can restore it). Otherwise, if exactly
    /// one knot differs from `current`, that knot alone is clamped into its fold-safe interval.
    /// A grid change (refine, extend, crop, coarsen) of a grid that already exceeds the limit is
    /// admitted when it does not raise the fold bound; any other violation is an error. Returns
    /// the admitted grid and whether it was clamped.
    fn admit_edit(self, current: Option<&Self>, sidecar: Option<&Self>) -> Result<(Self, bool), String>;
}

impl BSplineEdit for BSplineDisplacementV1 {
    fn admit_edit(
        self,
        current: Option<&Self>,
        sidecar: Option<&Self>,
    ) -> Result<(Self, bool), String> {
        let same_grid = |other: &Self| {
            self.axes == other.axes
                && self.origin_um == other.origin_um
                && self.spacing_um == other.spacing_um
                && self.shape == other.shape
                && self.levels == other.levels
        };
        let unchanged_in = |reference: Option<&Self>, violation: &BSplineFoldViolation| {
            reference.is_some_and(|reference| {
                same_grid(reference)
                    && violation.knots.iter().all(|&knot| {
                        reference.coefficient_at(violation.component, knot)
                            == self.coefficient_at(violation.component, knot)
                    })
            })
        };
        let violations: Vec<_> = self
            .fold_violations()
            .into_iter()
            .filter(|violation| !unchanged_in(current, violation) && !unchanged_in(sidecar, violation))
            .collect();
        let Some(first) = violations.first().copied() else {
            return Ok((self, false));
        };
        if let Some(current) = current.filter(|current| !same_grid(current)) {
            if self.max_jacobian_entry() <= current.max_jacobian_entry() * (1.0 + 1e-9) {
                return Ok((self, false));
            }
        }
        let changed: Option<Vec<KnotIndex>> = current
            .filter(|current| same_grid(current))
            .map(|current| self.knots().filter(|&knot| self.control3(knot) != current.control3(knot)).collect());
        if let Some([knot]) = changed.as_deref() {
            let at = knot.map(|v| v as i64);
            if violations.iter().all(|violation| violation.knots.contains(&at)) {
                let knot = *knot;
                let mut admitted = self;
                let (value, _) = admitted.clamp_control_fold_safe3(knot, admitted.control3(knot));
                admitted.set_control3(knot, value);
                return Ok((admitted, true));
            }
        }
        let axis = (0..3).find(|&d| first.knots[0][d] != first.knots[1][d]).unwrap_or(0);
        let spacing = self.spacing_um[axis.min(self.dims() - 1)];
        Err(format!(
            "the deformation could fold: component {} differs by {:.1} um between knots {:?} and \
             {:?} ({:.3} of the {spacing} um knot spacing; the limit is {BSPLINE_MAX_JACOBIAN_ENTRY}). \
             Only a single-knot edit is clamped automatically.",
            first.component,
            first.ratio * spacing,
            first.knots[0],
            first.knots[1],
            first.ratio,
        ))
    }
}

/// Current displacement of one live image layer. `revision` increases on every accepted edit
/// and is the cache authority for derived renderer resources.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LayerDeformation {
    pub revision: u64,
    /// `sidecar`, `edited`, `restored` or `api`.
    pub origin: String,
    pub field: BSplineDisplacementV1,
}

impl LayerDeformation {
    /// Whether renderers must warp this layer: false for an identity (all-zero) field, which is
    /// drawn through the ordinary undeformed tile and pyramid paths.
    pub fn displaces(&self) -> bool {
        !self.field.is_identity()
    }
}

/// Replace (or with `None`, remove) one live layer's displacement.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LayerDeformationEdit {
    pub field: Option<BSplineDisplacementV1>,
    /// Optional free text for the audit file, e.g. `knot drag`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Optional rigid placement applied in the same commit (a gesture that changes both the
    /// field and the placement is saved atomically; validated like the placement endpoint).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement: Option<crate::ImageInstancePlacementEdit>,
}

/// Export record for pipelines: every image layer with its stable identity and displacement.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LayerDeformationExport {
    pub layer_id: u64,
    pub instance_id: String,
    pub dataset_id: String,
    pub source_path: String,
    pub name: String,
    pub deformation: Option<LayerDeformation>,
    /// The instance's canonical rigid placement when the record was made (world from the layer's
    /// own physical frame); absent for records written before placements were exported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement: Option<crate::RigidPlacement>,
}

/// A durable record of the last committed edit of one image instance, independent of the
/// browser view scope that made it.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SavedLayerDeformation {
    /// Canonical dataset ID of the view's primary (reference) image.
    pub primary_dataset_id: String,
    pub layer: LayerDeformationExport,
    pub saved_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// `GET /v1/datasets/{dataset}/deformations`: the caller's live layers and every saved edit for
/// views whose primary image is this dataset.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LayerDeformationsResponse {
    pub live: Vec<LayerDeformationExport>,
    pub saved: Vec<SavedLayerDeformation>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example() -> BSplineDisplacementV1 {
        let mut field = BSplineDisplacementV1 {
            kind: BSPLINE_DISPLACEMENT_V1.into(),
            frame: BSPLINE_FRAME_LAYER_PHYSICAL_UM.into(),
            axes: vec!["x".into(), "y".into()],
            origin_um: vec![1000.0, 2000.0],
            spacing_um: vec![500.0, 400.0],
            shape: vec![3, 4],
            ctrl_um: ControlGrid::zeros(2, [4, 3, 1]),
            basis: BSPLINE_BASIS_UNIFORM_CUBIC.into(),
            knot_origin_offset: -1,
            levels: Vec::new(),
            min_reader_version: None,
            extra: Default::default(),
        };
        field.ctrl_um.set(0, 0, 1, 2, 100.0);
        field.ctrl_um.set(1, 0, 1, 1, -60.0);
        field
    }

    #[test]
    fn a_layer_with_a_nonzero_field_displaces() {
        let mut field =
            BSplineDisplacementV1::zero_covering([0, 1], [0.0, 0.0], [100.0, 80.0], [20.0, 20.0]);
        field.set_control(2, 3, [0.0, -0.01]);
        let deformation = LayerDeformation {
            revision: 1,
            origin: "sidecar".into(),
            field,
        };
        assert!(deformation.displaces());
    }

    #[test]
    fn combined_edit_and_export_keep_old_bodies_valid() {
        let old: LayerDeformationEdit =
            serde_json::from_str(r#"{"field": null, "reason": "knot drag"}"#).unwrap();
        assert_eq!(old.placement, None);
        let placement = crate::RigidPlacement::new([0.0, 0.0, 0.2, 0.98], [10.0, -5.0, 0.0]).unwrap();
        let combined = LayerDeformationEdit {
            field: Some(example()),
            reason: Some("rotate layer".into()),
            placement: Some(crate::ImageInstancePlacementEdit {
                placement,
                source_revision: "rev".into(),
                physical_unit: "micrometer".into(),
            }),
        };
        let wire = serde_json::to_value(&combined).unwrap();
        assert_eq!(wire["placement"]["sourceRevision"], "rev");
        assert_eq!(serde_json::from_value::<LayerDeformationEdit>(wire).unwrap(), combined);
        let export: LayerDeformationExport = serde_json::from_str(
            r#"{"layerId": 3, "instanceId": "upper", "datasetId": "d", "sourcePath": "/p", "name": "n", "deformation": null}"#,
        )
        .unwrap();
        assert_eq!(export.placement, None);
    }

    #[test]
    fn admit_edit_clamps_one_knot_and_rejects_other_folding_grids() {
        let current = example();
        assert!(!current.exceeds_fold_limit());
        // Within the limit: unchanged.
        let mut small = current.clone();
        small.set_control(1, 2, [90.0, 5.0]);
        assert_eq!(small.clone().admit_edit(Some(&current), None).unwrap(), (small, false));
        // One knot far beyond the limit: that knot is clamped.
        let mut large = current.clone();
        large.set_control(1, 2, [5000.0, -4000.0]);
        let (admitted, clamped) = large.admit_edit(Some(&current), None).unwrap();
        assert!(clamped && !admitted.exceeds_fold_limit());
        assert_eq!(admitted.control(0, 0), current.control(0, 0));
        // Two knots changed into a folding grid: rejected.
        let mut two = current.clone();
        two.set_control(1, 2, [5000.0, 0.0]);
        two.set_control(0, 0, [-5000.0, 0.0]);
        assert!(two.clone().admit_edit(Some(&current), None).is_err());
        // A whole new folding grid without a current one: rejected.
        assert!(two.admit_edit(None, None).is_err());
    }

    #[test]
    fn loaded_fields_beyond_the_limit_are_kept_and_restorable() {
        let mut sidecar = example();
        sidecar.set_control(0, 0, [900.0, 0.0]); // 900 / 500 > 0.25
        assert!(sidecar.exceeds_fold_limit());
        // An edit elsewhere keeps the loaded violation untouched.
        let mut edit = sidecar.clone();
        edit.set_control(2, 3, [10.0, 10.0]);
        let (admitted, clamped) = edit.clone().admit_edit(Some(&sidecar), Some(&sidecar)).unwrap();
        assert!(!clamped);
        assert_eq!(admitted.control(0, 0), [900.0, 0.0]);
        // Editing the violating knot clamps only that knot relative to its neighbours.
        let mut drag = sidecar.clone();
        drag.set_control(0, 0, [2000.0, 0.0]);
        let (admitted, clamped) = drag.admit_edit(Some(&sidecar), Some(&sidecar)).unwrap();
        assert!(clamped);
        assert_eq!(admitted.control(0, 0)[0], admitted.fold_safe_interval(0, 0, 0)[1]);
        assert_eq!(admitted.control(2, 3), sidecar.control(2, 3));
        // Undo back to the loaded values is admitted unchanged.
        let (restored, clamped) = sidecar.clone().admit_edit(Some(&admitted), Some(&sidecar)).unwrap();
        assert!(!clamped);
        assert_eq!(restored, sidecar);
    }

    #[test]
    fn grid_changes_of_an_exceeding_grid_are_admitted_when_not_worse() {
        let mut loaded = example();
        loaded.set_control(1, 1, [400.0, 0.0]);
        assert!(loaded.exceeds_fold_limit());
        let fine = loaded.refined();
        assert!(fine.exceeds_fold_limit());
        assert!(fine.admit_edit(Some(&loaded), None).is_ok());
        let mut worse = loaded.extended(1);
        worse.set_control(2, 2, [900.0, 0.0]);
        assert!(worse.admit_edit(Some(&loaded), None).is_err());
    }

    #[test]
    fn three_axis_edit_clamps_the_changed_knot() {
        let mut field = example().with_added_axis(2, 0.0, 900.0, 300.0).unwrap();
        let mut seed = 41_u64;
        for value in field.ctrl_um.values_mut() {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            *value = 40.0 * (((seed >> 11) as f64 / (1u64 << 53) as f64) * 2.0 - 1.0);
        }
        assert!(!field.exceeds_fold_limit());
        let knot = [2, 1, 3];
        let mut far = field.clone();
        far.set_control3(knot, [9_000.0, 0.0, 0.0]);
        let (admitted, clamped) = far.admit_edit(Some(&field), None).unwrap();
        assert!(clamped && !admitted.exceeds_fold_limit());
    }
}
