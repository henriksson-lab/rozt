//! Adapter from legacy image metadata documents to the shared property ports.

use super::{
    ports::{PropertySchemaSource, PropertySubjectResolver},
    PropertyDefinition, PropertyScope, PropertySubject, PropertySubjectKind,
};
use crate::sources::metadata::{canonical_image_metadata_key, ImageMetadataDocument};
use crate::ImageMetadataPropertyExt;

impl PropertySchemaSource for ImageMetadataDocument {
    type Error = &'static str;

    fn property_definitions(
        &self,
        _scope: &PropertyScope,
        kind: PropertySubjectKind,
    ) -> Result<Vec<PropertyDefinition>, Self::Error> {
        if kind != PropertySubjectKind::Image {
            return Ok(Vec::new());
        }
        self.properties
            .iter()
            .map(|(legacy_key, property)| {
                let key = canonical_image_metadata_key(legacy_key)?;
                let categories = property.category_text().into_iter().collect();
                let definition = property.property_definition(key, categories);
                definition.validate()?;
                Ok(definition)
            })
            .collect()
    }
}

impl PropertySubjectResolver for ImageMetadataDocument {
    type Error = &'static str;

    fn validate_property_subject(
        &self,
        _scope: &PropertyScope,
        subject: &PropertySubject,
    ) -> Result<(), Self::Error> {
        if subject == &PropertySubject::Image {
            Ok(())
        } else {
            Err("image metadata only supports the image property subject")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DatasetId, PropertySourceId};

    fn scope() -> PropertyScope {
        PropertyScope {
            dataset_id: DatasetId("sample".into()),
            publication: None,
            source_id: PropertySourceId::new("image-metadata").unwrap(),
            source_revision: "r1".into(),
        }
    }

    #[test]
    fn image_metadata_adapts_to_property_ports() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../fixtures/property_compat/image-metadata-v1.json"
        )))
        .unwrap();
        let document: ImageMetadataDocument = serde_json::from_value(fixture).unwrap();
        let definitions = document
            .property_definitions(&scope(), PropertySubjectKind::Image)
            .unwrap();
        assert_eq!(definitions.len(), 2);
        assert!(definitions
            .iter()
            .all(|definition| definition.validate().is_ok()));
        assert!(document
            .validate_property_subject(&scope(), &PropertySubject::Image)
            .is_ok());
        assert!(document
            .validate_property_subject(&scope(), &PropertySubject::Track { track_id: 1 })
            .is_err());
    }
}
