//! Physical-unit validation and placement conversion for composed image instances.

use newvolim_portable::session::LocalSession;

fn physical_length_scale(unit: &str) -> Option<f64> {
    match unit.trim().to_ascii_lowercase().as_str() {
        "meter" | "metre" | "m" => Some(1.),
        "millimeter" | "millimetre" | "mm" => Some(1e-3),
        "micrometer" | "micrometre" | "um" | "µm" => Some(1e-6),
        "nanometer" | "nanometre" | "nm" => Some(1e-9),
        _ => None,
    }
}

pub(crate) fn validated_image_placement(
    session: &LocalSession,
    layer_id: u64,
    edit: &newvolim_protocol::ImageInstancePlacementEdit,
) -> Result<newvolim_scene::RigidPlacement, String> {
    let layers = session.layer_channels();
    let primary = layers
        .iter()
        .find(|layer| layer.instance_id == "primary")
        .ok_or("scene has no primary image reference")?;
    let target = layers
        .iter()
        .find(|layer| layer.layer_id == layer_id)
        .ok_or("image instance is absent")?;
    if target.instance_id == "primary" && !edit.placement.is_identity() {
        return Err("the primary image is the fixed placement reference".into());
    }
    let unit_for = |id| -> Result<f64, String> {
        let xy = session
            .portable_layer_plane_unit(newvolim_scene::LayerId(id), 0, 1)
            .map_err(|error| error.to_string())?
            .ok_or("image XY axes need known matching physical units")?;
        let xz = session
            .portable_layer_plane_unit(newvolim_scene::LayerId(id), 0, 2)
            .map_err(|error| error.to_string())?
            .ok_or("image XZ axes need known matching physical units")?;
        let scale = physical_length_scale(&xy).ok_or("image physical unit is unsupported")?;
        if Some(scale) != physical_length_scale(&xz) {
            return Err("image axes use inconsistent physical units".into());
        }
        Ok(scale)
    };
    let scene_unit = unit_for(primary.layer_id)?;
    let input_unit = physical_length_scale(&edit.physical_unit)
        .ok_or("placement requires an explicit supported physical length unit")?;
    let placement = edit.placement.validated()?;
    newvolim_scene::RigidPlacement::new(
        placement.rotation_xyzw,
        placement
            .translation_xyz
            .map(|value| value * (input_unit / scene_unit)),
    )
}
