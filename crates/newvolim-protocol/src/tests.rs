// rust-refactor: test-only
use super::*;

#[test]
fn serialized_protocol_fields_are_pointer_width_independent() {
    use std::path::{Path, PathBuf};
    use syn::{GenericArgument, Item, PathArguments, ReturnType, Type};

    fn serialized(attributes: &[syn::Attribute]) -> bool {
        attributes.iter().any(|attribute| {
            attribute.path().is_ident("derive")
                && attribute.meta.require_list().is_ok_and(|list| {
                    let tokens = list.tokens.to_string();
                    tokens.contains("Serialize") || tokens.contains("Deserialize")
                })
        })
    }
    fn pointer_width(ty: &Type) -> bool {
        match ty {
            Type::Path(path) => path.path.segments.iter().any(|segment| {
                matches!(segment.ident.to_string().as_str(), "usize" | "isize")
                    || match &segment.arguments {
                        PathArguments::AngleBracketed(arguments) => arguments.args.iter().any(
                            |argument| matches!(argument, GenericArgument::Type(ty) if pointer_width(ty)),
                        ),
                        PathArguments::Parenthesized(arguments) => {
                            arguments.inputs.iter().any(pointer_width)
                                || matches!(&arguments.output, ReturnType::Type(_, ty) if pointer_width(ty))
                        }
                        PathArguments::None => false,
                    }
            }),
            Type::Array(ty) => pointer_width(&ty.elem),
            Type::BareFn(ty) => {
                ty.inputs.iter().any(|input| pointer_width(&input.ty))
                    || matches!(&ty.output, ReturnType::Type(_, ty) if pointer_width(ty))
            }
            Type::Group(ty) => pointer_width(&ty.elem),
            Type::Paren(ty) => pointer_width(&ty.elem),
            Type::Ptr(ty) => pointer_width(&ty.elem),
            Type::Reference(ty) => pointer_width(&ty.elem),
            Type::Slice(ty) => pointer_width(&ty.elem),
            Type::Tuple(ty) => ty.elems.iter().any(pointer_width),
            _ => false,
        }
    }
    fn inspect(items: &[Item], path: &Path, violations: &mut Vec<String>) {
        for item in items {
            match item {
                Item::Struct(item) if serialized(&item.attrs) => {
                    for field in &item.fields {
                        if pointer_width(&field.ty) {
                            violations.push(format!(
                                "{}: serialized struct {} has pointer-width field {}",
                                path.display(),
                                item.ident,
                                field
                                    .ident
                                    .as_ref()
                                    .map(ToString::to_string)
                                    .unwrap_or_else(|| "<unnamed>".into())
                            ));
                        }
                    }
                }
                Item::Enum(item) if serialized(&item.attrs) => {
                    for variant in &item.variants {
                        for field in &variant.fields {
                            if pointer_width(&field.ty) {
                                violations.push(format!(
                                    "{}: serialized enum {}::{} has a pointer-width field",
                                    path.display(),
                                    item.ident,
                                    variant.ident
                                ));
                            }
                        }
                    }
                }
                Item::Mod(item) => {
                    if let Some((_, items)) = &item.content {
                        inspect(items, path, violations);
                    }
                }
                _ => {}
            }
        }
    }
    fn sources(directory: &Path, output: &mut Vec<PathBuf>) {
        let mut entries = std::fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect::<Vec<_>>();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                sources(&path, output);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                output.push(path);
            }
        }
    }

    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut paths = Vec::new();
    sources(&source, &mut paths);
    let mut violations = Vec::new();
    for path in paths {
        let syntax = syn::parse_file(&std::fs::read_to_string(&path).unwrap())
            .unwrap_or_else(|error| panic!("parse {}: {error}", path.display()));
        inspect(&syntax.items, &path, &mut violations);
    }
    assert!(
        violations.is_empty(),
        "pointer-width serialized protocol fields are architecture-dependent:\n{}",
        violations.join("\n")
    );
}

#[test]
fn fixed_width_fields_preserve_legacy_json_numbers_and_reject_overflow() {
    let query: ObjectsQuery = serde_json::from_value(serde_json::json!({
        "x0": 0.0, "x1": 1.0, "y0": 0.0, "y1": 1.0, "max": 100000
    }))
    .unwrap();
    assert_eq!(query.max, 100_000);
    assert_eq!(serde_json::to_value(&query).unwrap()["max"], 100_000);
    assert!(serde_json::from_value::<ObjectsQuery>(serde_json::json!({
        "x0": 0.0, "x1": 1.0, "y0": 0.0, "y1": 1.0, "max": 4294967296u64
    }))
    .is_err());

    let conversion: ConvertOmeZarrJobPayload = serde_json::from_value(serde_json::json!({
        "uploadId": "upload", "inputFile": "image.tif",
        "series": [0, 3], "chunkZyx": [32, 64, 64]
    }))
    .unwrap();
    assert_eq!(conversion.series, vec![0, 3]);
    assert_eq!(conversion.chunk_zyx, [32, 64, 64]);
    let encoded = serde_json::to_value(conversion).unwrap();
    assert_eq!(encoded["series"], serde_json::json!([0, 3]));
    assert_eq!(encoded["chunkZyx"], serde_json::json!([32, 64, 64]));
}

#[test]
fn job_state_machine_rejects_racing_terminal_and_cancellation_events() {
    let canonical_state: crate::jobs::result::JobLifecycleState = JobLifecycleState::Accepted;
    let root_state: JobLifecycleState = canonical_state;
    assert_eq!(root_state, JobLifecycleState::Accepted);
    let canonical_version = crate::sources::version::DatasetVersion(9);
    let root_version: DatasetVersion = canonical_version;
    assert_eq!(root_version.0, 9);

    assert_eq!(
        JobStateMachine::apply(JobLifecycleState::Accepted, JobEvent::Start),
        Ok(JobLifecycleState::Starting)
    );
    assert_eq!(
        JobStateMachine::apply(JobLifecycleState::Starting, JobEvent::CancelRequested),
        Ok(JobLifecycleState::Cancelling)
    );
    assert!(JobStateMachine::apply(JobLifecycleState::Cancelling, JobEvent::Failed).is_err());
    assert!(
        JobStateMachine::apply(JobLifecycleState::Succeeded, JobEvent::CancelRequested).is_err()
    );
    assert_eq!(
        JobStateMachine::apply(JobLifecycleState::CleanupFailed, JobEvent::CleanupRetried),
        Ok(JobLifecycleState::Cleaning)
    );
}

#[test]
fn job_capabilities_are_derived_from_authoritative_state() {
    let running = JobLifecycleState::Running.capabilities(true);
    assert!(running.can_cancel && running.can_pause);
    assert!(!running.can_retry && !running.can_clear);
    let failed = JobLifecycleState::Failed.capabilities(true);
    assert!(failed.can_retry && failed.can_clear);
    assert!(!failed.can_cancel);
    assert!(
        JobLifecycleState::CleanupFailed
            .capabilities(true)
            .can_retry_cleanup
    );
}

#[test]
fn legacy_job_manifests_default_to_unpinned_single_input() {
    let manifest: JobManifest = serde_json::from_value(serde_json::json!({
        "schemaVersion": 1,
        "id": "legacy-job",
        "definitionId": "dataset.inspect",
        "definitionVersion": 1,
        "inputDataset": "cells",
        "inputDatasetVersion": 0,
        "submittedAtMs": 1,
        "submitter": "guest",
        "backend": "embeddedLocal",
        "payloadSchema": "dataset.inspect@1",
        "payloadVersion": 1,
        "payload": {},
        "output": { "kind": "inInputDataset" },
        "resources": {
            "profileId": "local",
            "backend": "embeddedLocal",
            "cpusPerNode": 1,
            "maximumMemoryPerNode": 1024,
            "gpusPerNode": 0,
            "wallTimeSeconds": 0,
            "scratchBytes": 0,
            "localConcurrency": 1
        },
        "retryOf": null
    }))
    .unwrap();
    assert_eq!(manifest.input_dataset_version, None);
    assert!(manifest.inputs.is_empty());
    assert_eq!(manifest.backend_version, None);

    let mut current = serde_json::to_value(&manifest).unwrap();
    current["backendVersion"] = serde_json::json!(1);
    let current: JobManifest = serde_json::from_value(current).unwrap();
    assert_eq!(current.backend_version, Some(1));
}

#[test]
fn job_projection_event_is_strict_revisioned_and_camel_case() {
    let value = serde_json::to_value(JobProjectionEvent {
        revision: 12,
        upserts: Vec::new(),
        removals: vec![JobId("removed-job".into())],
        dataset_changes: Vec::new(),
    })
    .unwrap();
    assert_eq!(value["revision"], 12);
    assert_eq!(value["removals"][0], "removed-job");
    let mut invalid = value;
    invalid["unexpected"] = serde_json::Value::Bool(true);
    assert!(serde_json::from_value::<JobProjectionEvent>(invalid).is_err());
}

#[test]
fn landmark_contract_is_typed_strict_and_camel_case() {
    let canonical_space = crate::annotations::landmarks::LandmarkCoordinateSpace::Physical;
    let root_space: LandmarkCoordinateSpace = canonical_space;
    assert_eq!(root_space, LandmarkCoordinateSpace::Physical);

    let coordinate_system = LandmarkCoordinateSystem {
        id: "dataset:cells:level-zero-voxel-centres".into(),
        dataset_id: "cells".into(),
        source_revision: "rev-7".into(),
        axes: vec![Axis3::X, Axis3::Y, Axis3::Z],
        units: vec![None, None, None],
        space: LandmarkCoordinateSpace::LevelZeroVoxelCenter,
    };
    let semantic = AnnotationSemantic::Landmark(LandmarkData {
        landmark_id: "landmark-23".into(),
        coordinate_system,
        position: LandmarkPosition::D3 {
            coordinates: [1.25, 2.5, 3.75],
        },
        landmark_type: Some("bifurcation".into()),
        description: None,
        confidence: Some(0.8),
        enabled: true,
    });
    let wire = serde_json::to_value(&semantic).unwrap();
    assert_eq!(wire["kind"], "landmark");
    assert_eq!(wire["data"]["landmarkId"], "landmark-23");
    assert_eq!(wire["data"]["position"]["dimensions"], "d3");
    assert_eq!(
        serde_json::from_value::<AnnotationSemantic>(wire).unwrap(),
        semantic
    );

    let create = AnnotationLayerCreateRequest {
        name: "vessels".into(),
        kind: AnnotationLayerKind::Landmark,
        coordinate_system: match &semantic {
            AnnotationSemantic::Landmark(landmark) => Some(landmark.coordinate_system.clone()),
            AnnotationSemantic::Graph(graph) => Some(graph.coordinate_system.clone()),
            AnnotationSemantic::Box3d(_) => None,
        },
    };
    let create_wire = serde_json::to_value(&create).unwrap();
    assert!(create_wire.get("coordinateSystem").is_some());
    assert!(create_wire.get("coordinate_system").is_none());
    assert_eq!(
        serde_json::from_value::<AnnotationLayerCreateRequest>(create_wire).unwrap(),
        create
    );

    let pick = LandmarkSurfacePickRequest {
        request_id: "pick-1".into(),
        width: 640,
        height: 480,
        pixel: [123, 234],
        orientation: [0.0, 0.0, 0.0, 1.0],
        zoom: 2.0,
        focus_xyz: Some([1.0, 2.0, 3.0]),
        targets: vec![LandmarkSurfaceTarget {
            layer_id: 4,
            channel: 2,
            isosurface_value: 127.5,
        }],
    };
    let pick_wire = serde_json::to_value(&pick).unwrap();
    assert_eq!(pick_wire["requestId"], "pick-1");
    assert_eq!(pick_wire["targets"][0]["isosurfaceValue"], 127.5);
    assert_eq!(
        serde_json::from_value::<LandmarkSurfacePickRequest>(pick_wire).unwrap(),
        pick
    );
    assert!(
        serde_json::from_value::<LandmarkSurfacePickRequest>(serde_json::json!({
            "requestId": "pick-1",
            "width": 640,
            "height": 480,
            "pixel": [123, 234],
            "orientation": [0, 0, 0, 1],
            "zoom": 2,
            "layerId": 4,
            "channel": 2,
            "isosurfaceValue": 127.5,
            "unknown": true
        }))
        .is_err()
    );
}

#[test]
fn object_query_has_one_strict_camel_case_wire_contract() {
    let canonical_gate = crate::objects::gating::GateDefinition::default();
    let root_gate: GateDefinition = canonical_gate;
    assert!(root_gate.all.is_empty());

    let canonical: crate::objects::query::ObjectsQuery = ObjectsQuery {
        x0: 0.0,
        x1: 1.0,
        y0: 0.0,
        y1: 1.0,
        z0: None,
        z1: None,
        max: 1,
        toggled_only: false,
        gate: None,
        include_values: false,
        t: None,
    };
    let _: ObjectsQuery = canonical;
    let query = ObjectsQuery {
        x0: 1.0,
        x1: 2.0,
        y0: 3.0,
        y1: 4.0,
        z0: None,
        z1: None,
        max: 50,
        toggled_only: true,
        gate: None,
        include_values: false,
        t: Some(4),
    };
    let wire = serde_urlencoded::to_string(&query).unwrap();
    assert!(wire.contains("toggledOnly=true"));
    assert!(wire.contains("t=4"));
    assert!(!wire.contains("toggled_only"));
    assert_eq!(
        serde_urlencoded::from_str::<ObjectsQuery>(&wire).unwrap(),
        query
    );
    assert!(
        serde_urlencoded::from_str::<ObjectsQuery>("x0=1&x1=2&y0=3&y1=4&toggled_only=true")
            .is_err()
    );
}

#[test]
fn object_overlay_has_one_strict_camel_case_wire_contract() {
    let overlay = ObjectOverlayRequest {
        name: "detections".into(),
        color: [1, 2, 3],
        opacity: 0.5,
        bounds: [0.0, 10.0, 0.0, 20.0, 0.0, 30.0],
        toggled_only: true,
        selected_id: Some(42),
        gate: Some(GateDefinition { all: Vec::new() }),
        color_by: Some(4),
        color_range: Some([2.0, 8.0]),
        size_by: Some(5),
        radius_pixels: Some(3.5),
        t: Some(2),
        categorical: true,
        trails: Some(TrailOverlay {
            back: 5,
            forward: 1,
            drift: true,
            width_pixels: 2.0,
            max_tracks: 300,
            only: Some(vec![7]),
            any_time: false,
        }),
    };
    let wire = serde_json::to_value(&overlay).unwrap();
    assert_eq!(wire["trails"]["widthPixels"], 2.0);
    assert_eq!(wire["trails"]["maxTracks"], 300);
    assert_eq!(wire["t"], 2);
    assert_eq!(wire["categorical"], true);
    assert_eq!(wire["sizeBy"], 5);
    assert_eq!(wire["radiusPixels"], 3.5);
    assert_eq!(wire["selectedId"], 42);
    assert_eq!(wire["opacity"], 0.5);
    assert_eq!(wire["toggledOnly"], true);
    assert_eq!(wire["colorBy"], 4);
    assert_eq!(wire["colorRange"], serde_json::json!([2.0, 8.0]));
    assert_eq!(
        serde_json::from_value::<ObjectOverlayRequest>(wire).unwrap(),
        overlay
    );
    assert!(
        serde_json::from_value::<ObjectOverlayRequest>(serde_json::json!({
            "name": "detections",
            "color": [1, 2, 3],
            "bounds": [0, 10, 0, 20, 0, 30],
            "toggled_only": true
        }))
        .is_err()
    );
}

#[test]
fn label_cache_fields_are_declared_contract_members() {
    let query = LabelTileQuery {
        content_authority: None,
        v: 9,
        source_revision: Some("source-r3".into()),
        label_revision: Some(11),
        outline: true,
        selected: None,
        selected_entity: None,
        opacity: 0.5,
        z: 3,
        t: 6,
        table: None,
        column: None,
        min: None,
        max: None,
        objects: Some("cells".into()),
        toggled_only: true,
        review_revision: Some(7),
        segment_map_revision: Some(4),
        color_domain: Some(label_map::DomainId::new("cells.tracks").unwrap()),
        identity_generation: Some(QueryValueV1(label_map::Generation(Vec::new()))),
        fragments: true,
        gate: None,
        highlight_gate: None,
    };
    let wire = serde_urlencoded::to_string(&query).unwrap();
    assert!(wire.contains("reviewRevision=7"));
    assert!(wire.contains("sourceRevision=source-r3"));
    assert!(wire.contains("labelRevision=11"));
    assert!(wire.contains("segmentMapRevision=4"));
    assert!(wire.contains("colorDomain=cells.tracks"));
    assert!(wire.contains("fragments=true"));
    assert_eq!(
        serde_urlencoded::from_str::<LabelTileQuery>(&wire).unwrap(),
        query
    );
}

#[test]
fn identity_mutations_are_one_shared_strict_camel_case_contract() {
    assert_eq!(
        std::any::type_name::<label_map::DomainId>(),
        "newvolim_protocol::labels::map_wire::DomainId",
        "Cargo features must not substitute an implementation type for the wire DTO",
    );
    let entity = label_map::EntityKey {
        domain: label_map::DomainId::new("cells.detections").unwrap(),
        id: label_map::ScopedId::at_time(3, 42),
    };
    let review = ReviewMutation {
        expected_revision: 7,
        ids: Vec::new(),
        entities: vec![entity.clone()],
        operation: ReviewOperation::Exclude,
    };
    let wire = serde_json::to_value(&review).unwrap();
    assert_eq!(wire["expectedRevision"], 7);
    assert_eq!(wire["entities"][0]["timepoint"], 3);
    assert!(serde_json::from_value::<ReviewMutation>(serde_json::json!({
        "expected_revision": 7,
        "entities": [entity],
        "operation": "exclude"
    }))
    .is_err());

    let edit = TrackingEditRequest {
        expected_revision: 2,
        transaction_id: Some("tx-1".into()),
        operation: label_map::TrackingEditOperation::Unlink {
            from: label_map::ScopedId::at_time(0, 1),
            to: label_map::ScopedId::at_time(1, 2),
        },
    };
    let wire = serde_json::to_value(&edit).unwrap();
    assert_eq!(wire["expectedRevision"], 2);
    assert_eq!(wire["transactionId"], "tx-1");
    assert_eq!(wire["operation"]["op"], "unlink");
}

#[test]
fn lineage_annotation_contract_is_typed_and_strict() {
    let mutation = LineageAnnotationMutation {
        expected_revision: 4,
        change: LineageAnnotationOperation::SetDaughterOutcome {
            parent_track_id: 10,
            daughter_track_id: 11,
            outcome: DaughterOutcome::NotAssessable,
        },
    };
    let wire = serde_json::to_value(&mutation).unwrap();
    assert_eq!(wire["expectedRevision"], 4);
    assert_eq!(wire["change"]["operation"], "setDaughterOutcome");
    assert_eq!(wire["change"]["parentTrackId"], 10);
    assert_eq!(wire["change"]["outcome"], "notAssessable");
    assert_eq!(
        serde_json::from_value::<LineageAnnotationMutation>(wire).unwrap(),
        mutation
    );
    assert!(
        serde_json::from_value::<LineageAnnotationMutation>(serde_json::json!({
            "expected_revision": 4,
            "change": {
                "operation": "setDaughterOutcome",
                "parentTrackId": 10,
                "daughterTrackId": 11,
                "outcome": "present"
            }
        }))
        .is_err()
    );
}

#[test]
fn catalog_filesystem_contract_uses_components_and_strict_camel_case() {
    let request = CatalogMoveDatasetsRequest {
        source_id: "teresa".into(),
        datasets: vec!["image-a".into(), "image-b".into()],
        destination: vec!["project".into(), "day-1".into()],
    };
    let wire = serde_json::to_value(&request).unwrap();
    assert_eq!(wire["sourceId"], "teresa");
    assert_eq!(wire["destination"][1], "day-1");
    assert_eq!(
        serde_json::from_value::<CatalogMoveDatasetsRequest>(wire).unwrap(),
        request
    );
    assert!(
        serde_json::from_value::<CatalogMoveDatasetsRequest>(serde_json::json!({
            "source_id": "teresa",
            "datasets": ["image-a"],
            "destination": []
        }))
        .is_err()
    );
}

#[test]
fn job_output_variant_fields_use_camel_case_and_read_old_manifests() {
    let output = JobOutputTarget::SeparateDataset {
        configured_root_id: "results".into(),
        relative_name: "run-1.ome.zarr".into(),
        conflict_policy: JobOutputConflictPolicy::Replace,
    };
    let wire = serde_json::to_value(&output).unwrap();
    assert_eq!(wire["configuredRootId"], "results");
    assert_eq!(wire["relativeName"], "run-1.ome.zarr");
    assert_eq!(wire["conflictPolicy"], "replace");
    assert!(wire.get("conflict_policy").is_none());
    assert_eq!(
        serde_json::from_value::<JobOutputTarget>(wire).unwrap(),
        output
    );
    assert_eq!(
        serde_json::from_value::<JobOutputTarget>(serde_json::json!({
            "kind": "separateDataset",
            "configured_root_id": "results",
            "relative_name": "run-1.ome.zarr",
            "conflict_policy": "replace"
        }))
        .unwrap(),
        output
    );
}

#[test]
fn derived_job_schemas_use_the_same_camel_case_names_as_serde() {
    let cases = [
        (
            serde_json::to_value(schemars::schema_for!(MeasureLabelsJobPayload)).unwrap(),
            "labelName",
            "label_name",
        ),
        (
            serde_json::to_value(schemars::schema_for!(SamWholeImageJobPayload)).unwrap(),
            "pointsPerSide",
            "points_per_side",
        ),
        (
            serde_json::to_value(schemars::schema_for!(CellposeJobPayload)).unwrap(),
            "cellprobThreshold",
            "cellprob_threshold",
        ),
        (
            serde_json::to_value(schemars::schema_for!(StardistJobPayload)).unwrap(),
            "probabilityThreshold",
            "probability_threshold",
        ),
        (
            serde_json::to_value(schemars::schema_for!(BuildPyramidJobPayload)).unwrap(),
            "targetSize",
            "target_size",
        ),
    ];
    for (schema, camel, snake) in cases {
        let properties = schema["properties"].as_object().unwrap();
        assert!(properties.contains_key(camel), "missing {camel}: {schema}");
        assert!(
            !properties.contains_key(snake),
            "unexpected {snake}: {schema}"
        );
        assert_eq!(schema["additionalProperties"], false);
    }
}

#[test]
fn sam_mask_patch_round_trips_tri_state_tiles_and_rejects_overlap() {
    let mut patch = SamMaskPatch {
        header: SamMaskPatchHeader {
            expected_revision: 4,
            z: 7,
            tile_size: SAM_MASK_TILE_SIDE,
            tiles: vec![SamMaskTileDescriptor {
                tile_x: 2,
                tile_y: 3,
                width: 3,
                height: 2,
            }],
        },
        planes: vec![SamMaskTilePlanes {
            foreground: vec![0b00_0001],
            background: vec![0b00_0110],
        }],
    };
    let encoded = encode_sam_mask_patch(&patch).unwrap();
    assert_eq!(decode_sam_mask_patch(&encoded).unwrap(), patch);

    patch.planes[0].background[0] |= 1;
    assert!(encode_sam_mask_patch(&patch)
        .unwrap_err()
        .contains("overlap"));
}

#[test]
fn sam_accept_preserves_label_ids_above_javascript_integer_precision() {
    let label_id = 9_007_199_254_740_993_u64;
    let request = SamAcceptRequest {
        preview: SamPreviewRequest {
            plane: OrthogonalPlane::Xy,
            prompts: SamPromptSet {
                revision: 1,
                z: 0,
                points: Vec::new(),
                boxes: Vec::new(),
                mask_strokes: Vec::new(),
                mask_session: None,
            },
            image_recipe_revision: 2,
            model_revision_id: None,
            work_area_id: None,
        },
        candidate: 0,
        result_name: "large-ids".into(),
        corrections: Vec::new(),
        annotation_class: None,
        label_schema_revision_id: None,
        mode: SamAcceptMode::Replace,
        label_id: Some(label_id),
    };
    let request_wire = serde_json::to_string(&request).unwrap();
    assert!(request_wire.contains("9007199254740993"));
    assert_eq!(
        serde_json::from_str::<SamAcceptRequest>(&request_wire).unwrap(),
        request
    );

    let response = SamAcceptResponse {
        result_name: "large-ids".into(),
        label_id,
        foreground_voxels: 4,
    };
    let response_wire = serde_json::to_string(&response).unwrap();
    assert!(response_wire.contains("9007199254740993"));
    assert_eq!(
        serde_json::from_str::<SamAcceptResponse>(&response_wire).unwrap(),
        response
    );
}

#[test]
fn sam_preview_binary_round_trips_bit_packed_masks() {
    let response = SamPreviewResponse {
        prompt_revision: 8,
        image_recipe_revision: 13,
        candidates: vec![SamMaskCandidate {
            candidate: 2,
            score: 0.75,
            mask: Some(SamRleMask {
                width: 5,
                height: 2,
                origin_xy: [10.0, 20.0],
                extent_xy: [5.0, 2.0],
                runs: vec![1, 3, 2, 2, 2],
            }),
            boundary: Vec::new(),
        }],
        selected_candidate: 2,
        predictor: "test".into(),
    };
    let encoded = encode_sam_preview_binary(&response).unwrap();
    assert!(encoded.len() < serde_json::to_vec(&response).unwrap().len());
    assert_eq!(decode_sam_preview_binary(&encoded).unwrap(), response);

    let mut trailing = encoded;
    trailing.push(0);
    assert!(decode_sam_preview_binary(&trailing).is_err());
}

#[test]
fn annotation_types_require_user_names_and_stable_unique_ids() {
    let mut schema = AnnotationClassSchema {
        schema_id: "cell-types".into(),
        revision_id: "r1".into(),
        name: "Cell types".into(),
        classes: vec![AnnotationClassDefinition {
            class_id: 1,
            name: "T cell".into(),
            color_rgba: [0, 255, 0, 255],
            parent_class_id: None,
            description: None,
            ontology_term: None,
            disabled: false,
        }],
    };
    assert!(schema.validate().is_ok());
    schema.classes[0].name = "  ".into();
    assert!(schema
        .validate()
        .unwrap_err()
        .contains("user-supplied name"));
}

#[test]
fn orthogonal_plane_frames_round_trip_axis_permutations() {
    let canonical_plane: crate::coordinates::plane::OrthogonalPlane = OrthogonalPlane::Xy;
    let root_plane: OrthogonalPlane = canonical_plane;
    assert_eq!(root_plane, OrthogonalPlane::Xy);
    // The crate-root names are deliberate compatibility exports of the canonical contracts,
    // rather than parallel definitions that can drift in schema or behavior.
    let canonical_axis: crate::coordinates::axis::Axis3 = Axis3::X;
    let root_axis: Axis3 = canonical_axis;
    assert_eq!(root_axis, Axis3::X);
    let canonical_query = crate::common::problem::QueryValueV1(7_u8);
    let root_query: QueryValueV1<u8> = canonical_query;
    assert_eq!(root_query.0, 7);

    let typed = Xyz::new(13_u32, 9, 5);
    let xyz = typed.into_array();
    let zyx: Zyx<_> = typed.into();
    assert_eq!(zyx.into_array(), [5, 9, 13]);
    assert_eq!(Xyz::from(zyx), typed);
    assert_eq!(
        serde_json::to_value(typed).unwrap(),
        serde_json::json!([13, 9, 5])
    );
    for plane in [
        OrthogonalPlane::Xy,
        OrthogonalPlane::Xz,
        OrthogonalPlane::Yz,
    ] {
        let frame = plane.frame();
        let (uv, cut) = frame.xyz_to_plane(xyz);
        assert_eq!(frame.plane_to_xyz(uv, cut), xyz);
        let (typed_uv, typed_cut) = frame.xyz_to_plane_typed(typed);
        assert_eq!(frame.plane_to_xyz_typed(typed_uv, typed_cut), typed);
        let (horizontal, vertical, cut_axis) = frame.axis_indices();
        assert_ne!(horizontal, vertical);
        assert_ne!(horizontal, cut_axis);
        assert_ne!(vertical, cut_axis);
        assert_eq!(plane.index(), 2 - cut_axis);
    }
}

#[test]
fn source_plane_chunks_share_a_strict_request_and_binary_contract() {
    fn root_export_is_canonical(
        value: crate::sources::authority::SourceIdentity,
    ) -> SourceIdentity {
        value
    }

    let request = SourcePlaneChunksRequest {
        render_client: RenderClientId::new(std::num::NonZeroU64::MIN),
        batch_generation: 3,
        render_stream: RenderStreamId::pane(2),
        layer_id: 7,
        source: SourceIdentity {
            dataset_id: CanonicalDatasetId::new("ds_cells".into()).unwrap(),
            publication: PinnedDatasetVersion::new(
                std::num::NonZeroU64::new(1).expect("test publication is nonzero"),
            ),
            source_revision: "immutable".into(),
            layer_instance: "primary".into(),
            timepoint: 3,
        },
        level: 2,
        source_index: 1,
        plane: OrthogonalPlane::Xz,
        cut: 11,
        chunks: vec![Xyz::new(2, 0, 1)],
        regions: Vec::new(),
    };
    let _ = root_export_is_canonical(request.source.clone());
    let value = serde_json::to_value(&request).unwrap();
    assert_eq!(value["source"]["sourceRevision"], "immutable");
    assert_eq!(value["plane"], "xz");
    assert!(value.get("regions").is_none());

    let cropped = SourcePlaneChunksRequest {
        chunks: Vec::new(),
        regions: vec![crate::SourcePlaneChunkRegion {
            chunk: Xyz::new(2, 0, 1),
            offset_uv: [128, 0],
            extent_uv: [128, 96],
        }],
        ..request.clone()
    };
    let cropped_wire = serde_json::to_value(cropped).unwrap();
    assert!(cropped_wire.get("chunks").is_none());
    assert_eq!(
        cropped_wire["regions"][0]["offsetUv"],
        serde_json::json!([128, 0])
    );
    assert_eq!(
        serde_json::from_value::<SourcePlaneChunksRequest>(value.clone()).unwrap(),
        request
    );
    let mut misspelled = value.as_object().unwrap().clone();
    let cut = misspelled.remove("cut").unwrap();
    misspelled.insert("sourceCut".into(), cut);
    assert!(serde_json::from_value::<SourcePlaneChunksRequest>(misspelled.into()).is_err());

    let chunks = vec![
        [7_u16, 500]
            .into_iter()
            .flat_map(u16::to_le_bytes)
            .collect(),
        9_u16.to_le_bytes().to_vec(),
    ];
    let bytes = encode_source_chunks_binary(SourceChunkScalar::U16, &chunks).unwrap();
    assert_eq!(
        decode_source_chunks_binary(&bytes, 2).unwrap(),
        vec![
            SourceChunkValues::U16(vec![7, 500]),
            SourceChunkValues::U16(vec![9])
        ]
    );
    assert!(decode_source_chunks_binary(&bytes, 1).is_err());
    assert!(decode_source_chunks_binary(&bytes[..bytes.len() - 1], 2).is_err());
}

#[test]
fn content_chunk_keys_are_canonical_and_round_trip() {
    let mut chunks =
        SourceContentChunkList::Chunks(vec![Xyz([2, 0, 1]), Xyz([0, 10, 3]), Xyz([2, 0, 1])]);
    chunks.canonicalize();
    let query = chunks.to_query();
    assert_eq!(query.chunks.as_deref(), Some("0.10.3_2.0.1"));
    assert_eq!(query.regions, None);
    assert_eq!(
        serde_urlencoded::to_string(&query).unwrap(),
        "chunks=0.10.3_2.0.1"
    );
    assert_eq!(SourceContentChunkList::from_query(&query).unwrap(), chunks);

    let mut regions = SourceContentChunkList::Regions(vec![
        SourcePlaneChunkRegion {
            chunk: Xyz([1, 1, 0]),
            offset_uv: [64, 0],
            extent_uv: [64, 32],
        },
        SourcePlaneChunkRegion {
            chunk: Xyz([1, 1, 0]),
            offset_uv: [0, 0],
            extent_uv: [64, 32],
        },
    ]);
    regions.canonicalize();
    let query = regions.to_query();
    assert_eq!(
        query.regions.as_deref(),
        Some("1.1.0.0.0.64.32_1.1.0.64.0.64.32")
    );
    assert_eq!(SourceContentChunkList::from_query(&query).unwrap(), regions);
    assert_eq!(
        regions.chunk_coordinates(),
        vec![Xyz([1, 1, 0]), Xyz([1, 1, 0])]
    );

    let parse = |chunks: Option<&str>, regions: Option<&str>| {
        SourceContentChunkList::from_query(&SourceContentChunksQuery {
            chunks: chunks.map(str::to_owned),
            regions: regions.map(str::to_owned),
            slab: None,
        })
    };
    // Slab tokens: reduction, then canonical before/after counts; a single slice is not a slab.
    use crate::{SlabReduction, SourceSlabRange};
    assert_eq!(
        SourceSlabRange::parse("mean.3.4"),
        Ok(SourceSlabRange { reduction: SlabReduction::Mean, before: 3, after: 4 })
    );
    assert_eq!(SourceSlabRange::parse("max.0.5").unwrap().token(), "max.0.5");
    assert!(SourceSlabRange::parse("max.0.0").is_err());
    assert!(SourceSlabRange::parse("sum.1.1").is_err());
    assert!(SourceSlabRange::parse("min.01.1").is_err());
    assert!(SourceSlabRange::parse("min.400.200").is_err());
    let slab = crate::PlaneSlab { slices: 4, reduction: SlabReduction::Max, anchor: crate::SlabAnchor::Centered };
    assert_eq!(slab.extent_before_after(), (1, 2));
    let slab = crate::PlaneSlab { anchor: crate::SlabAnchor::Before, ..slab };
    assert_eq!(slab.extent_before_after(), (3, 0));
    // Exactly one list, canonical numbers, strictly ascending, bounded, nonzero crops.
    assert!(parse(None, None).is_err());
    assert!(parse(Some("0.0.0"), Some("0.0.0.0.0.1.1")).is_err());
    assert!(parse(Some(""), None).is_err());
    assert!(parse(Some("01.0.0"), None).is_err());
    assert!(parse(Some("+1.0.0"), None).is_err());
    assert!(parse(Some("1.0"), None).is_err());
    assert!(parse(Some("1.0.0.0"), None).is_err());
    assert!(parse(Some("1.0.0_0.0.0"), None).is_err());
    assert!(parse(Some("1.0.0_1.0.0"), None).is_err());
    assert!(parse(Some("4294967296.0.0"), None).is_err());
    assert!(parse(None, Some("0.0.0.0.0.0.1")).is_err());
    let too_many = (0..=MAX_CONTENT_CHUNKS_PER_GET as u32)
        .map(|x| format!("{x}.0.0"))
        .collect::<Vec<_>>()
        .join("_");
    assert!(parse(Some(&too_many), None).is_err());
    let at_limit = (0..MAX_CONTENT_CHUNKS_PER_GET as u32)
        .map(|x| format!("{x}.0.0"))
        .collect::<Vec<_>>()
        .join("_");
    assert_eq!(
        parse(Some(&at_limit), None).unwrap().len(),
        MAX_CONTENT_CHUNKS_PER_GET
    );
    // Unknown query fields (for example a view scope) are refused.
    assert!(
        serde_urlencoded::from_str::<SourceContentChunksQuery>("chunks=0.0.0&viewScope=abc")
            .is_err()
    );
}

#[test]
fn content_revision_keeps_the_publication_counter() {
    let digest = "zarr-metadata-sha256:0123abcd";
    assert_eq!(
        source_content_revision(&format!("dataset-v1;{digest}")),
        format!("dataset-v1.{digest}")
    );
    assert_ne!(
        source_content_revision(&format!("dataset-v7;{digest}")),
        source_content_revision(&format!("dataset-v1;{digest}"))
    );
    assert!(is_content_revision_token(&source_content_revision(&format!(
        "dataset-v7;{digest}"
    ))));
    assert!(is_content_revision_token(digest));
    assert!(!is_content_revision_token(""));
    assert!(!is_content_revision_token("a/b"));
    assert!(!is_content_revision_token("a;b"));
    assert!(!is_content_revision_token(&"a".repeat(161)));
}

#[test]
fn label_paint_wire_contract_is_strict_and_camel_case() {
    let request = LabelPaintRequest {
        expected_revision: 7,
        plane: OrthogonalPlane::Xz,
        cut: 11,
        timepoint: 3,
        sample_xyz: [2, 11, 5],
        target: LabelPaintTarget::PickAtStart,
        diameter_level_zero: 9.5,
        points: vec![[2.25, 5.75]],
        conflict_policy: LabelPaintConflictPolicy::PreserveExisting,
    };
    let value = serde_json::to_value(&request).unwrap();
    assert_eq!(value["expectedRevision"], 7);
    assert_eq!(value["diameterLevelZero"], 9.5);
    assert_eq!(value["conflictPolicy"], "preserveExisting");
    assert_eq!(value["target"]["kind"], "pickAtStart");
    assert_eq!(
        serde_json::from_value::<LabelPaintRequest>(value).unwrap(),
        request
    );
    assert!(
        serde_json::from_value::<LabelPaintRequest>(serde_json::json!({
            "expectedRevision": 7, "plane": "xz", "cut": 11, "timepoint": 3,
            "sampleXyz": [2,11,5], "target": {"kind":"pickAtStart"},
            "diameterLevelZero": 9.5, "points": [[2.25,5.75]],
            "conflictPolicy": "preserveExisting", "toggledOnly": true
        }))
        .is_err()
    );
}
