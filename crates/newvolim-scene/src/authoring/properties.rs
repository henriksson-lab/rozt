//! Canonical property projection for authored annotations.
//!
//! Geometry and scientific semantics remain fields on [`Annotation`]. This adapter exposes the
//! two legacy QuPath scalar maps and the native typed bag through one property vocabulary without
//! rewriting persisted legacy keys.

use std::collections::BTreeMap;

use newvolim_protocol::properties::ports::{
    PropertySchemaSource, PropertySubjectAdapter, PropertySubjectResolver,
};
use newvolim_protocol::{
    FinitePropertyNumber, PropertyAssignment, PropertyBagEntry, PropertyDefinition, PropertyKey,
    PropertyPatch, PropertyPatchOperation, PropertyScope, PropertySubject, PropertySubjectKind,
    PropertyValue, PropertyValueKind,
};

use super::Annotation;

pub const ANNOTATION_MEASUREMENT_NAMESPACE: &str = "measurement";
pub const ANNOTATION_METADATA_NAMESPACE: &str = "metadata";

fn encode_legacy_key(namespace: &str, key: &str) -> Result<PropertyKey, &'static str> {
    let mut encoded = String::with_capacity(key.len().saturating_mul(2).saturating_add(2));
    encoded.push('k');
    for byte in key.as_bytes() {
        use std::fmt::Write as _;
        write!(&mut encoded, "{byte:02x}").expect("writing to String cannot fail");
    }
    PropertyKey::new(format!("{namespace}:{encoded}"))
}

fn decode_legacy_key<'a>(key: &'a PropertyKey, namespace: &str) -> Option<Result<String, String>> {
    let (actual, encoded) = key.as_str().split_once(':')?;
    if actual != namespace {
        return None;
    }
    let encoded = encoded.strip_prefix('k')?;
    if encoded.len() % 2 != 0 {
        return Some(Err("encoded annotation property key has odd length".into()));
    }
    let bytes = (0..encoded.len())
        .step_by(2)
        .map(|offset| u8::from_str_radix(&encoded[offset..offset + 2], 16))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| "encoded annotation property key is not hexadecimal".to_owned());
    Some(bytes.and_then(|bytes| {
        String::from_utf8(bytes)
            .map_err(|_| "encoded annotation property key is not UTF-8".to_owned())
    }))
}

impl PropertySubjectAdapter for Annotation {
    fn property_subject(&self) -> PropertySubject {
        PropertySubject::Annotation {
            annotation_id: self.id.to_string(),
        }
    }
}

impl Annotation {
    pub fn property_assignments(&self) -> Result<Vec<PropertyAssignment>, String> {
        let mut assignments = Vec::with_capacity(
            self.measurements.len() + self.metadata.len() + self.properties.len(),
        );
        for (key, value) in &self.measurements {
            let assignment = PropertyAssignment {
                key: encode_legacy_key(ANNOTATION_MEASUREMENT_NAMESPACE, key)
                    .map_err(str::to_owned)?,
                value: PropertyValue::Number(
                    FinitePropertyNumber::new(*value).map_err(str::to_owned)?,
                ),
                provenance: None,
            };
            assignment.validate().map_err(str::to_owned)?;
            assignments.push(assignment);
        }
        for (key, value) in &self.metadata {
            let assignment = PropertyAssignment {
                key: encode_legacy_key(ANNOTATION_METADATA_NAMESPACE, key)
                    .map_err(str::to_owned)?,
                value: PropertyValue::Text(value.clone()),
                provenance: None,
            };
            assignment.validate().map_err(str::to_owned)?;
            assignments.push(assignment);
        }
        self.properties.validate().map_err(str::to_owned)?;
        for (key, entry) in self.properties.iter() {
            if key.as_str().starts_with("measurement:") || key.as_str().starts_with("metadata:") {
                return Err("native properties cannot use reserved legacy namespaces".into());
            }
            assignments.push(PropertyAssignment {
                key: key.clone(),
                value: entry.value.clone(),
                provenance: entry.provenance.clone(),
            });
        }
        assignments.sort_by(|left, right| left.key.cmp(&right.key));
        Ok(assignments)
    }

    /// Apply a validated patch to this annotation. Store adapters provide revision/CAS authority.
    pub fn apply_property_patch(&mut self, patch: &PropertyPatch) -> Result<bool, String> {
        patch.validate().map_err(str::to_owned)?;
        if patch.subject != self.property_subject() {
            return Err("property patch subject does not identify this annotation".into());
        }
        let mut next = self.clone();
        let mut changed = false;
        for operation in &patch.operations {
            match operation {
                PropertyPatchOperation::Set { assignment } => {
                    if let Some(decoded) =
                        decode_legacy_key(&assignment.key, ANNOTATION_MEASUREMENT_NAMESPACE)
                    {
                        let key = decoded?;
                        let PropertyValue::Number(value) = &assignment.value else {
                            return Err("annotation measurement properties must be numbers".into());
                        };
                        if assignment.provenance.is_some() {
                            return Err(
                                "legacy measurement properties cannot retain provenance; use a native key"
                                    .into(),
                            );
                        }
                        changed |= next.measurements.insert(key, value.get()) != Some(value.get());
                    } else if let Some(decoded) =
                        decode_legacy_key(&assignment.key, ANNOTATION_METADATA_NAMESPACE)
                    {
                        let key = decoded?;
                        let PropertyValue::Text(value) = &assignment.value else {
                            return Err("annotation metadata properties must be text".into());
                        };
                        if assignment.provenance.is_some() {
                            return Err(
                                "legacy metadata properties cannot retain provenance; use a native key"
                                    .into(),
                            );
                        }
                        changed |= next.metadata.insert(key, value.clone()).as_ref() != Some(value);
                    } else {
                        if assignment.key.as_str().starts_with("measurement:")
                            || assignment.key.as_str().starts_with("metadata:")
                        {
                            return Err("legacy annotation property key is malformed".into());
                        }
                        let entry = PropertyBagEntry {
                            value: assignment.value.clone(),
                            provenance: assignment.provenance.clone(),
                        };
                        changed |= next
                            .properties
                            .insert(assignment.key.clone(), entry.clone())
                            .map_err(str::to_owned)?
                            .as_ref()
                            != Some(&entry);
                    }
                }
                PropertyPatchOperation::Remove { key } => {
                    if let Some(decoded) = decode_legacy_key(key, ANNOTATION_MEASUREMENT_NAMESPACE)
                    {
                        changed |= next.measurements.remove(&decoded?).is_some();
                    } else if let Some(decoded) =
                        decode_legacy_key(key, ANNOTATION_METADATA_NAMESPACE)
                    {
                        changed |= next.metadata.remove(&decoded?).is_some();
                    } else {
                        if key.as_str().starts_with("measurement:")
                            || key.as_str().starts_with("metadata:")
                        {
                            return Err("legacy annotation property key is malformed".into());
                        }
                        changed |= next.properties.remove(key).is_some();
                    }
                }
            }
        }
        if changed {
            *self = next;
        }
        Ok(changed)
    }
}

pub fn annotation_property_definitions(
    annotations: &[Annotation],
) -> Result<Vec<PropertyDefinition>, String> {
    let mut definitions = BTreeMap::<PropertyKey, PropertyDefinition>::new();
    for annotation in annotations {
        for assignment in annotation.property_assignments()? {
            let value_kind = assignment.value.kind();
            let key = assignment.key.clone();
            let display_name = decode_legacy_key(&key, ANNOTATION_MEASUREMENT_NAMESPACE)
                .or_else(|| decode_legacy_key(&key, ANNOTATION_METADATA_NAMESPACE))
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
