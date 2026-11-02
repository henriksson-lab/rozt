pub(crate) fn protocol_metadata_property(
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

pub(crate) fn blockflow_metadata_document(
    value: newvolim_protocol::ImageMetadataDocument,
) -> Result<blockflow::image_metadata::ImageMetadataDocument, String> {
    if value.schema_version != newvolim_protocol::IMAGE_METADATA_SCHEMA_VERSION {
        return Err(format!(
            "unsupported image metadata schema version {}",
            value.schema_version
        ));
    }
    Ok(blockflow::image_metadata::ImageMetadataDocument {
        schema_version: value.schema_version,
        properties: value
            .properties
            .into_iter()
            .map(|(key, value)| (key, blockflow_metadata_property(value)))
            .collect(),
        provenance: value.provenance.map(|value| {
            blockflow::image_metadata::ImageMetadataProvenance {
                writer: value.writer,
                updated_at_ms: value.updated_at_ms,
            }
        }),
    })
}

fn blockflow_metadata_property(
    value: newvolim_protocol::ImageMetadataProperty,
) -> blockflow::image_metadata::ImageMetadataProperty {
    use blockflow::image_metadata::ImageMetadataProperty as B;
    use newvolim_protocol::ImageMetadataProperty as P;
    match value {
        P::Categorical {
            value,
            display_name,
            unit,
            description,
        } => B::Categorical {
            value,
            display_name,
            unit,
            description,
        },
        P::String {
            value,
            display_name,
            unit,
            description,
        } => B::String {
            value,
            display_name,
            unit,
            description,
        },
        P::Boolean {
            value,
            display_name,
            unit,
            description,
        } => B::Boolean {
            value,
            display_name,
            unit,
            description,
        },
        P::Integer {
            value,
            display_name,
            unit,
            description,
        } => B::Integer {
            value,
            display_name,
            unit,
            description,
        },
        P::Float {
            value,
            display_name,
            unit,
            description,
        } => B::Float {
            value,
            display_name,
            unit,
            description,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn blockflow_adapter_round_trips_without_json_translation() {
        let document = newvolim_protocol::ImageMetadataDocument {
            schema_version: newvolim_protocol::IMAGE_METADATA_SCHEMA_VERSION,
            properties: BTreeMap::from([
                (
                    "condition".into(),
                    newvolim_protocol::ImageMetadataProperty::Categorical {
                        value: "treated".into(),
                        display_name: Some("Condition".into()),
                        unit: None,
                        description: Some("experimental condition".into()),
                    },
                ),
                (
                    "exposure".into(),
                    newvolim_protocol::ImageMetadataProperty::Float {
                        value: 4.5,
                        display_name: None,
                        unit: Some("ms".into()),
                        description: None,
                    },
                ),
            ]),
            provenance: Some(newvolim_protocol::ImageMetadataProvenance {
                writer: "test".into(),
                updated_at_ms: 7,
            }),
        };
        let blockflow = blockflow_metadata_document(document.clone()).unwrap();
        let projected = crate::dataset::metadata::document::protocol_metadata_document(blockflow);
        assert_eq!(projected, document);
    }

    #[test]
    fn blockflow_adapter_rejects_unknown_schema_versions() {
        let mut document = newvolim_protocol::ImageMetadataDocument::default();
        document.schema_version += 1;
        assert!(blockflow_metadata_document(document).is_err());
    }
}
