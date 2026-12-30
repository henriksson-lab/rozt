//! Layer deformation records of the HTTP contract. The field document and its evaluation live in
//! `newvolim-bspline` (one implementation for ROZT and the stitching pipeline) and are re-exported here.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub use newvolim_bspline::*;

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
}
