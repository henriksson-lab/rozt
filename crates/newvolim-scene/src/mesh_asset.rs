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
    pub const MAX_ASSET_BYTES: u64 = 256 * 1024 * 1024;
    pub const MAX_VERTICES: usize = 2_000_000;
    pub const MAX_TRIANGLES: usize = 2_000_000;

    pub fn validate(&self) -> Result<(), String> {
        if !normal_relative_glb_path(&self.path) {
            return Err("mesh asset path must be a normal dataset-relative .glb path".into());
        }
        if self.content_sha256.len() != 64
            || !self
                .content_sha256
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err("mesh asset revision must be a lowercase SHA-256 hex digest".into());
        }
        if !self.physical_units_per_asset_unit.is_finite()
            || self.physical_units_per_asset_unit <= 0.0
        {
            return Err("mesh asset physical scale must be finite and positive".into());
        }
        self.placement.validated().map(|_| ())
    }
}

fn default_true() -> bool {
    true
}

fn normal_relative_glb_path(path: &str) -> bool {
    !path.is_empty()
        && path.ends_with(".glb")
        && !path.starts_with('/')
        && !path.contains('\\')
        && path
            .split('/')
            .all(|component| !component.is_empty() && component != "." && component != "..")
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
}
