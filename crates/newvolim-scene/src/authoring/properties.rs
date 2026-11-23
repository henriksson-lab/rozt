//! Canonical property projection for authored annotations.
//!
//! Geometry and scientific semantics remain fields on [`Annotation`]. This adapter exposes the
//! two legacy scalar maps and the native typed bag through one property vocabulary without
//! rewriting persisted legacy keys.

use std::collections::BTreeMap;

use newvolim_protocol::properties::ports::{PropertySchemaSource, PropertySubjectResolver};
#[cfg(test)]
use newvolim_protocol::{
    PropertyAssignment, PropertyBagEntry, PropertyPatch, PropertyPatchOperation,
};
use newvolim_protocol::{
    PropertyDefinition, PropertyKey, PropertyScope, PropertySubject, PropertySubjectKind,
    PropertyValue, PropertyValueKind,
};

use super::Annotation;

pub use super::document::{ANNOTATION_MEASUREMENT_NAMESPACE, ANNOTATION_METADATA_NAMESPACE};

pub fn annotation_property_definitions(
    annotations: &[Annotation],
) -> Result<Vec<PropertyDefinition>, String> {
    let mut definitions = BTreeMap::<PropertyKey, PropertyDefinition>::new();
    for annotation in annotations {
        for assignment in annotation.property_assignments()? {
            let value_kind = assignment.value.kind();
            let key = assignment.key.clone();
            let display_name = key
                .decode_legacy(ANNOTATION_MEASUREMENT_NAMESPACE)
                .or_else(|| key.decode_legacy(ANNOTATION_METADATA_NAMESPACE))
                .transpose()?
                .unwrap_or_else(|| key.as_str().to_owned());
            let candidate = PropertyDefinition {
                key: key.clone(),
                value_kind,
                display_name,
                description: None,
                unit: None,
                categories: match &assignment.value {
                    PropertyValue::Category(value) => vec![value.clone()],
                    _ => Vec::new(),
                },
                gateable: matches!(
                    value_kind,
                    PropertyValueKind::Boolean
                        | PropertyValueKind::Integer
                        | PropertyValueKind::Number
                        | PropertyValueKind::Category
                ),
                indexed: true,
                colorable: value_kind != PropertyValueKind::Text,
                allowed_subjects: vec![PropertySubjectKind::Annotation],
            };
            match definitions.get_mut(&key) {
                Some(current) if current.value_kind != candidate.value_kind => {
                    return Err(format!(
                        "annotation property {} has inconsistent value kinds",
                        key
                    ));
                }
                Some(current) if value_kind == PropertyValueKind::Category => {
                    current.categories.extend(candidate.categories);
                    current.categories.sort();
                    current.categories.dedup();
                }
                Some(_) => {}
                None => {
                    definitions.insert(key, candidate);
                }
            }
        }
    }
    let definitions = definitions.into_values().collect::<Vec<_>>();
    for definition in &definitions {
        definition.validate().map_err(str::to_owned)?;
    }
    Ok(definitions)
}

pub struct AnnotationPropertySet<'a> {
    annotations: &'a [Annotation],
}

impl<'a> AnnotationPropertySet<'a> {
    pub fn new(annotations: &'a [Annotation]) -> Self {
        Self { annotations }
    }
}

impl PropertySchemaSource for AnnotationPropertySet<'_> {
    type Error = String;

    fn property_definitions(
        &self,
        _scope: &PropertyScope,
        kind: PropertySubjectKind,
    ) -> Result<Vec<PropertyDefinition>, Self::Error> {
        if kind == PropertySubjectKind::Annotation {
            annotation_property_definitions(self.annotations)
        } else {
            Ok(Vec::new())
        }
    }
}

impl PropertySubjectResolver for AnnotationPropertySet<'_> {
    type Error = String;

    fn validate_property_subject(
        &self,
        _scope: &PropertyScope,
        subject: &PropertySubject,
    ) -> Result<(), Self::Error> {
        let PropertySubject::Annotation { annotation_id } = subject else {
            return Err("annotation properties require an annotation subject".into());
        };
        let id = annotation_id
            .parse::<u64>()
            .map_err(|_| "annotation property subject ID is not numeric")?;
        self.annotations
            .iter()
            .any(|annotation| annotation.id == id)
            .then_some(())
            .ok_or_else(|| "annotation property subject does not exist".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use newvolim_protocol::properties::ports::PropertySubjectAdapter;
    use newvolim_protocol::{
        DatasetId, PropertyProvenance, PropertyProvenanceSource, PropertySourceId,
    };

    fn scope() -> PropertyScope {
        PropertyScope {
            dataset_id: DatasetId("sample".into()),
            publication: None,
            source_id: PropertySourceId::new("annotation-layer:1").unwrap(),
            source_revision: "revision-4".into(),
        }
    }

    #[test]
    fn legacy_maps_project_losslessly_and_typed_patches_are_transactional() {
        let mut annotation = Annotation::default();
        annotation.id = 7;
        annotation.measurements.insert("Area µm²".into(), 12.5);
        annotation
            .metadata
            .insert("Reviewer Name".into(), "Ada".into());
        let assignments = annotation.property_assignments().unwrap();
        assert_eq!(assignments.len(), 2);
        assert!(assignments.iter().any(|assignment| {
            assignment.value == PropertyValue::Text("Ada".into())
                && assignment.key.as_str().starts_with("metadata:k")
        }));

        let native = PropertyAssignment {
            key: PropertyKey::new("user:phenotype").unwrap(),
            value: PropertyValue::Category("mitotic".into()),
            provenance: Some(PropertyProvenance {
                source: PropertyProvenanceSource::User {
                    actor: "curator".into(),
                },
                recorded_at: None,
                confidence: None,
                method: None,
            }),
        };
        let patch = PropertyPatch {
            scope: scope(),
            subject: annotation.property_subject(),
            operations: vec![PropertyPatchOperation::Set {
                assignment: native.clone(),
            }],
        };
        assert!(annotation.apply_property_patch(&patch).unwrap());
        assert_eq!(
            annotation.properties.get(&native.key),
            Some(&PropertyBagEntry {
                value: native.value.clone(),
                provenance: native.provenance.clone(),
            })
        );
        assert!(!annotation.apply_property_patch(&patch).unwrap());

        let mut invalid = patch;
        invalid.operations = vec![PropertyPatchOperation::Set {
            assignment: PropertyAssignment {
                key: PropertyKey::new("measurement:k41").unwrap(),
                value: PropertyValue::Text("not a number".into()),
                provenance: None,
            },
        }];
        let before = annotation.clone();
        assert!(annotation.apply_property_patch(&invalid).is_err());
        assert_eq!(annotation, before);
    }

    #[test]
    fn schema_and_subject_ports_are_narrow() {
        let mut annotation = Annotation::default();
        annotation.id = 9;
        annotation.measurements.insert("area".into(), 3.0);
        let annotations = [annotation];
        let view = AnnotationPropertySet::new(&annotations);
        assert_eq!(
            view.property_definitions(&scope(), PropertySubjectKind::Annotation)
                .unwrap()
                .len(),
            1
        );
        assert!(view
            .validate_property_subject(
                &scope(),
                &PropertySubject::Annotation {
                    annotation_id: "9".into(),
                },
            )
            .is_ok());
        assert!(view
            .validate_property_subject(&scope(), &PropertySubject::Track { track_id: 9 })
            .is_err());
    }
}
