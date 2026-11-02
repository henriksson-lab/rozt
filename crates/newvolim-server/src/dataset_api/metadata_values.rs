pub(super) fn protocol_metadata_property(
    value: blockflow::image_metadata::ImageMetadataProperty,
) -> newvolim_protocol::ImageMetadataProperty {
    use blockflow::image_metadata::ImageMetadataProperty as B;
    use newvolim_protocol::ImageMetadataProperty as P;
    match value {
        B::Categorical {
            value,
            display_name,
            unit,
            description,
        } => P::Categorical {
            value,
            display_name,
            unit,
            description,
        },
        B::String {
            value,
            display_name,
            unit,
            description,
        } => P::String {
            value,
            display_name,
            unit,
            description,
        },
        B::Boolean {
            value,
            display_name,
            unit,
            description,
        } => P::Boolean {
            value,
            display_name,
            unit,
            description,
        },
        B::Integer {
            value,
            display_name,
            unit,
            description,
        } => P::Integer {
            value,
            display_name,
            unit,
            description,
        },
        B::Float {
            value,
            display_name,
            unit,
            description,
        } => P::Float {
            value,
            display_name,
            unit,
            description,
        },
    }
}

pub(super) fn blockflow_metadata_document(
    value: newvolim_protocol::ImageMetadataDocument,
) -> Result<blockflow::image_metadata::ImageMetadataDocument, String> {
    serde_json::from_value(serde_json::to_value(value).map_err(|error| error.to_string())?)
        .map_err(|error| error.to_string())
}

pub(super) fn metadata_property_kind(
    property: &newvolim_protocol::ImageMetadataProperty,
) -> &'static str {
    use newvolim_protocol::ImageMetadataProperty::*;
    match property {
        Categorical { .. } => "categorical",
        String { .. } => "string",
        Boolean { .. } => "boolean",
        Integer { .. } => "integer",
        Float { .. } => "float",
    }
}

pub(super) fn metadata_property_value(
    property: &newvolim_protocol::ImageMetadataProperty,
) -> String {
    use newvolim_protocol::ImageMetadataProperty::*;
    match property {
        Categorical { value, .. } | String { value, .. } => value.clone(),
        Boolean { value, .. } => value.to_string(),
        Integer { value, .. } => value.to_string(),
        Float { value, .. } => value.to_string(),
    }
}

pub(super) fn physical_length_scale(unit: &str) -> Option<f64> {
    match unit.trim().to_ascii_lowercase().as_str() {
        "meter" | "metre" | "m" => Some(1.),
        "millimeter" | "millimetre" | "mm" => Some(1e-3),
        "micrometer" | "micrometre" | "um" | "µm" => Some(1e-6),
        "nanometer" | "nanometre" | "nm" => Some(1e-9),
        _ => None,
    }
}
