use crate::RigidPlacement;
use serde::{Deserialize, Serialize};

/// Immutable dataset-relative GLB geometry referenced by a mesh annotation.
///
/// Geometry bytes deliberately do not live in annotation JSON. `content_sha256` pins both remote
/// and local reads to one revision and is the renderer cache identity after the source authority is
/// added by the owning session.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MeshAsset {
    pub path: String,
    pub content_sha256: String,
    pub physical_units_per_asset_unit: f64,
    #[serde(default, skip_serializing_if = "RigidPlacement::is_identity")]
    pub placement: RigidPlacement,
    #[serde(default = "default_true")]
    pub smooth_shading: bool,
    #[serde(default = "default_true")]
    pub two_sided: bool,
    #[serde(default)]
    pub wireframe: bool,
}

impl MeshAsset {
    pub const MAX_ASSET_BYTES: u64 = spatial_mesh_asset::DEFAULT_MAX_ASSET_BYTES;
    pub const MAX_VERTICES: usize = spatial_mesh_asset::DEFAULT_MAX_VERTICES;
    pub const MAX_TRIANGLES: usize = spatial_mesh_asset::DEFAULT_MAX_TRIANGLES;

    pub fn validate(&self) -> Result<(), String> {
        self.unvalidated_interchange_ref()?.validate()
    }

    /// Lossless interchange record shared with Blockflow producers.
    ///
    /// ROZT's three presentation flags intentionally remain outside this
    /// record: they are viewer state, not geometry identity.
    pub fn interchange_ref(&self) -> Result<spatial_mesh_asset::MeshAssetRef, String> {
        let asset = self.unvalidated_interchange_ref()?;
        asset.validate()?;
        Ok(asset)
    }

    fn unvalidated_interchange_ref(&self) -> Result<spatial_mesh_asset::MeshAssetRef, String> {
        Ok(spatial_mesh_asset::MeshAssetRef {
            path: self.path.clone(),
            content_sha256: self.content_sha256.clone(),
            physical_units_per_asset_unit: self.physical_units_per_asset_unit,
            placement: spatial_mesh_asset::MeshPlacement::new(
                self.placement.rotation_xyzw,
                self.placement.translation_xyz,
            )?,
        })
    }

    pub fn from_interchange_ref(asset: spatial_mesh_asset::MeshAssetRef) -> Result<Self, String> {
        asset.validate()?;
        Ok(Self {
            path: asset.path,
            content_sha256: asset.content_sha256,
            physical_units_per_asset_unit: asset.physical_units_per_asset_unit,
            placement: RigidPlacement::new(
                asset.placement.rotation_xyzw,
                asset.placement.translation_xyz,
            )?,
            smooth_shading: true,
            two_sided: true,
            wireframe: false,
        })
    }
}

fn default_true() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference(path: &str) -> MeshAsset {
        MeshAsset {
            path: path.into(),
            content_sha256: "a".repeat(64),
            physical_units_per_asset_unit: 1.0,
            placement: RigidPlacement::IDENTITY,
            smooth_shading: true,
            two_sided: true,
            wireframe: false,
        }
    }

    #[test]
    fn reference_requires_normal_glb_path_hash_and_scale() {
        assert!(reference("annotations/cell.glb").validate().is_ok());
        for path in ["/cell.glb", "../cell.glb", "a//cell.glb", "cell.obj"] {
            assert!(reference(path).validate().is_err(), "accepted {path}");
        }
        let mut invalid = reference("cell.glb");
        invalid.content_sha256 = "A".repeat(64);
        assert!(invalid.validate().is_err());
        invalid.content_sha256 = "a".repeat(64);
        invalid.physical_units_per_asset_unit = 0.0;
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn interchange_keeps_geometry_identity_but_not_rozt_presentation() {
        let mut rozt = reference("annotations/meshes/assets/cell.glb");
        rozt.smooth_shading = false;
        rozt.wireframe = true;
        let shared = rozt.interchange_ref().unwrap();
        assert_eq!(shared.path, rozt.path);
        let restored = MeshAsset::from_interchange_ref(shared).unwrap();
        assert!(restored.smooth_shading);
        assert!(!restored.wireframe);
    }
}
