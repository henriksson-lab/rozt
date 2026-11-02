use super::*;

fn key(value: &str) -> PropertyKey {
    PropertyKey::new(value).unwrap()
}

fn scope() -> PropertyScope {
    PropertyScope {
        dataset_id: crate::objects::collection::DatasetId("dataset-a".into()),
        publication: None,
        source_id: PropertySourceId::new("tracking/cells").unwrap(),
        source_revision: "sha256:abc".into(),
    }
}

#[test]
fn canonical_property_keys_are_namespaced_and_validated_on_decode() {
    assert_eq!(key("user:phenotype").as_str(), "user:phenotype");
    for invalid in ["phenotype", "User:phenotype", "user:", ":name", "user:a:b"] {
        assert!(PropertyKey::new(invalid).is_err(), "accepted {invalid:?}");
        assert!(serde_json::from_value::<PropertyKey>(serde_json::json!(invalid)).is_err());
    }
}

#[test]
fn finite_numbers_reject_nonfinite_messagepack_values() {
    assert!(FinitePropertyNumber::new(f64::NAN).is_err());
    assert!(FinitePropertyNumber::new(f64::INFINITY).is_err());
    let bytes = rmp_serde::to_vec(&f64::NAN).unwrap();
    assert!(rmp_serde::from_slice::<FinitePropertyNumber>(&bytes).is_err());
}

#[test]
fn property_wire_contract_round_trips_typed_subjects_and_predicates() {
    let request = PropertyQueryRequest {
        scope: scope(),
        subject_kind: PropertySubjectKind::Division,
        predicate: PropertyPredicate::All {
            predicates: vec![
                PropertyPredicate::Exists {
                    key: key("user:reviewed"),
                },
                PropertyPredicate::NumberRange {
                    key: key("measure:area"),
                    minimum: Some(FinitePropertyNumber::new(3.0).unwrap()),
                    maximum: Some(FinitePropertyNumber::new(8.0).unwrap()),
                },
            ],
        },
        limit: 100,
    };
    let json = serde_json::to_string(&request).unwrap();
    assert_eq!(
        serde_json::from_str::<PropertyQueryRequest>(&json).unwrap(),
        request
    );
    let msgpack = rmp_serde::to_vec_named(&request).unwrap();
    assert_eq!(
        rmp_serde::from_slice::<PropertyQueryRequest>(&msgpack).unwrap(),
        request
    );
}

#[test]
fn property_definitions_separate_category_dictionary_from_other_kinds() {
    let mut definition = PropertyDefinition {
        key: key("user:phenotype"),
        value_kind: PropertyValueKind::Category,
        display_name: "Phenotype".into(),
        description: None,
        unit: None,
        categories: vec!["normal".into(), "abnormal".into()],
        gateable: true,
        indexed: true,
        colorable: true,
        allowed_subjects: vec![PropertySubjectKind::Lineage],
    };
    assert_eq!(definition.validate(), Ok(()));
    definition.value_kind = PropertyValueKind::Text;
    assert!(definition.validate().is_err());
}

#[test]
fn subject_kind_is_exhaustive_for_supported_property_subjects() {
    let cases = [
        (PropertySubject::Image, PropertySubjectKind::Image),
        (
            PropertySubject::Division { parent_track_id: 7 },
            PropertySubjectKind::Division,
        ),
        (
            PropertySubject::TrackingLink { link_id: 9 },
            PropertySubjectKind::TrackingLink,
        ),
        (
            PropertySubject::GraphEdge {
                graph_id: "vessels".into(),
                edge_id: "edge-3".into(),
            },
            PropertySubjectKind::GraphEdge,
        ),
    ];
    for (subject, expected) in cases {
        assert_eq!(subject.kind(), expected);
    }
}

#[test]
fn patches_reject_duplicate_keys_invalid_confidence_and_invalid_subjects() {
    let assignment = PropertyAssignment {
        key: key("user:phenotype"),
        value: PropertyValue::Category("mixed".into()),
        provenance: Some(PropertyProvenance {
            source: PropertyProvenanceSource::Model {
                model: "classifier".into(),
                revision: Some("v1".into()),
            },
            recorded_at: None,
            confidence: Some(FinitePropertyNumber::new(1.1).unwrap()),
            method: None,
        }),
    };
    assert!(assignment.validate().is_err());
    let patch = PropertyPatch {
        scope: scope(),
        subject: PropertySubject::Annotation {
            annotation_id: " ".into(),
        },
        operations: vec![
            PropertyPatchOperation::Set {
                assignment: assignment.clone(),
            },
            PropertyPatchOperation::Remove {
                key: assignment.key.clone(),
            },
        ],
    };
    assert!(patch.validate().is_err());
}

#[test]
fn predicates_reject_empty_reversed_and_unbounded_forms() {
    assert!(PropertyPredicate::All { predicates: vec![] }
        .validate()
        .is_err());
    assert!(PropertyPredicate::NumberRange {
        key: key("measure:area"),
        minimum: None,
        maximum: None,
    }
    .validate()
    .is_err());
    assert!(PropertyPredicate::NumberRange {
        key: key("measure:area"),
        minimum: Some(FinitePropertyNumber::new(9.0).unwrap()),
        maximum: Some(FinitePropertyNumber::new(2.0).unwrap()),
    }
    .validate()
    .is_err());
}
