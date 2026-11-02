//! Typed ownership for the cross-form job draft state.

use newvolim_protocol::{
    BuildCollectionJobPayload, CellposeJobPayload, CollectionEmbeddingComputation, CollectionId,
    CollectionJobEmbedding, CollectionJobSource, EmbeddingId, JobOutputConflictPolicy,
    JobOutputRootSummary, JobOutputTarget, LocatorCoordinateSpace, MeasureLabelsJobPayload,
    RegisterMergeJobPayload, SamWholeImageJobPayload, StardistJobPayload,
    TrainSamDecoderJobPayload,
};
use crate::ui_capabilities::JobFormCapability;
use leptos::prelude::*;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct CollectionSourceDraft {
    pub(super) dataset: String,
    pub(super) table: String,
    pub(super) identity_domain: String,
    pub(super) radius_column: String,
}

#[derive(Clone, Copy)]
pub(super) struct SamJobDraft {
    pub(super) channel: RwSignal<u32>,
    pub(super) timepoint: RwSignal<u32>,
    pub(super) points: RwSignal<u32>,
    pub(super) batch: RwSignal<u32>,
    pub(super) window: RwSignal<u32>,
    pub(super) overlap: RwSignal<u32>,
    pub(super) minimum_area: RwSignal<u32>,
    pub(super) z_start: RwSignal<String>,
    pub(super) z_end: RwSignal<String>,
    pub(super) review_before_publish: RwSignal<bool>,
}

impl SamJobDraft {
    fn new() -> Self {
        Self {
            channel: RwSignal::new(0),
            timepoint: RwSignal::new(0),
            points: RwSignal::new(32),
            batch: RwSignal::new(32),
            window: RwSignal::new(1024),
            overlap: RwSignal::new(128),
            minimum_area: RwSignal::new(0),
            z_start: RwSignal::new(String::new()),
            z_end: RwSignal::new(String::new()),
            review_before_publish: RwSignal::new(true),
        }
    }

    pub(super) fn payload(self, result_name: String) -> SamWholeImageJobPayload {
        SamWholeImageJobPayload {
            result_name,
            channel: self.channel.get_untracked(),
            timepoint: self.timepoint.get_untracked(),
            points_per_side: self.points.get_untracked(),
            points_per_batch: self.batch.get_untracked(),
            window_size: self.window.get_untracked(),
            overlap: self.overlap.get_untracked(),
            minimum_area: self.minimum_area.get_untracked(),
            z_start: self.z_start.get_untracked().parse().ok(),
            z_end: self.z_end.get_untracked().parse().ok(),
            review_before_publish: self.review_before_publish.get_untracked(),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct MeasurementJobDraft {
    pub(super) label: RwSignal<String>,
    pub(super) result: RwSignal<String>,
    pub(super) channel: RwSignal<u32>,
    pub(super) timepoint: RwSignal<u32>,
    pub(super) replace: RwSignal<bool>,
}

impl MeasurementJobDraft {
    fn new() -> Self {
        Self {
            label: RwSignal::new(String::new()),
            result: RwSignal::new(String::new()),
            channel: RwSignal::new(0),
            timepoint: RwSignal::new(0),
            replace: RwSignal::new(false),
        }
    }

    pub(super) fn payload(self) -> MeasureLabelsJobPayload {
        MeasureLabelsJobPayload {
            label_name: self.label.get_untracked(),
            result_name: self.result.get_untracked(),
            channel: self.channel.get_untracked(),
            timepoint: self.timepoint.get_untracked(),
            replace: self.replace.get_untracked(),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct SegmentationJobDrafts {
    pub(super) cellpose_result: RwSignal<String>,
    pub(super) cellpose_channel: RwSignal<u32>,
    pub(super) stardist_result: RwSignal<String>,
    pub(super) stardist_channel: RwSignal<u32>,
}

impl SegmentationJobDrafts {
    fn new() -> Self {
        Self {
            cellpose_result: RwSignal::new("cellpose".into()),
            cellpose_channel: RwSignal::new(0),
            stardist_result: RwSignal::new("stardist".into()),
            stardist_channel: RwSignal::new(0),
        }
    }

    pub(super) fn cellpose_payload(self) -> CellposeJobPayload {
        CellposeJobPayload {
            result_name: self.cellpose_result.get_untracked(),
            channel: self.cellpose_channel.get_untracked(),
            halo: 64,
            blocks: vec![512, 1024, 2048],
            diameter: None,
            cellprob_threshold: 0.0,
            flow_threshold: 0.4,
            minimum_size: 15,
            batch_size: 8,
            empty_below: 0.0,
            replace: false,
        }
    }

    pub(super) fn stardist_payload(self) -> StardistJobPayload {
        StardistJobPayload {
            result_name: self.stardist_result.get_untracked(),
            channel: self.stardist_channel.get_untracked(),
            halo: 64,
            blocks: vec![512, 1024, 2048],
            low: 0.0,
            high: 255.0,
            probability_threshold: None,
            nms_threshold: None,
            empty_below: 0.0,
            replace: false,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct TrainingJobDraft {
    pub(super) snapshot: RwSignal<String>,
    pub(super) parent: RwSignal<String>,
    pub(super) model_id: RwSignal<String>,
    pub(super) display_name: RwSignal<String>,
    pub(super) epochs: RwSignal<u32>,
    pub(super) learning_rate: RwSignal<f64>,
    pub(super) weight_decay: RwSignal<f64>,
}

impl TrainingJobDraft {
    fn new() -> Self {
        Self {
            snapshot: RwSignal::new(String::new()),
            parent: RwSignal::new(String::new()),
            model_id: RwSignal::new("sam-custom".into()),
            display_name: RwSignal::new("SAM custom".into()),
            epochs: RwSignal::new(5),
            learning_rate: RwSignal::new(1e-5),
            weight_decay: RwSignal::new(1e-4),
        }
    }

    pub(super) fn payload(self) -> TrainSamDecoderJobPayload {
        TrainSamDecoderJobPayload {
            snapshot_id: self.snapshot.get_untracked(),
            base_model_revision_id: self.parent.get_untracked(),
            output_model_id: self.model_id.get_untracked(),
            output_display_name: self.display_name.get_untracked(),
            epochs: self.epochs.get_untracked(),
            learning_rate: self.learning_rate.get_untracked(),
            weight_decay: self.weight_decay.get_untracked(),
            random_seed: 0,
            snapshot: None,
            base_model_family: None,
            base_runtime_id: None,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct ModelDeploymentDraft {
    pub(super) alias: RwSignal<String>,
    pub(super) revision: RwSignal<String>,
}

impl ModelDeploymentDraft {
    fn new() -> Self {
        Self {
            alias: RwSignal::new("interactive-default".into()),
            revision: RwSignal::new(String::new()),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct RegistrationJobDraft {
    pub(super) moving: RwSignal<Vec<String>>,
    pub(super) channels: RwSignal<Vec<String>>,
    pub(super) channel: RwSignal<String>,
    pub(super) channel_revision: RwSignal<u64>,
    pub(super) level: RwSignal<usize>,
}

impl RegistrationJobDraft {
    fn new() -> Self {
        Self {
            moving: RwSignal::new(vec![String::new()]),
            channels: RwSignal::new(Vec::new()),
            channel: RwSignal::new(String::new()),
            channel_revision: RwSignal::new(0),
            level: RwSignal::new(6),
        }
    }

    pub(super) fn payload(self) -> RegisterMergeJobPayload {
        RegisterMergeJobPayload {
            moving_datasets: self.moving.get_untracked(),
            registration_channel: self.channel.get_untracked(),
            resolved_channel_indices: None,
            level: self.level.get_untracked(),
            window: 512,
            step: 512,
            maximum_shift: 64,
            bspline_grid: 6,
            bspline_lambda: 0.001,
            chunk_size: 512,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct CollectionJobDraft {
    pub(super) id: RwSignal<String>,
    pub(super) name: RwSignal<String>,
    pub(super) sources: RwSignal<Vec<CollectionSourceDraft>>,
    pub(super) measurements: RwSignal<String>,
    pub(super) embedding_method: RwSignal<String>,
    pub(super) embedding_features: RwSignal<String>,
    pub(super) embedding_x: RwSignal<String>,
    pub(super) embedding_y: RwSignal<String>,
    pub(super) umap_neighbors: RwSignal<usize>,
    pub(super) umap_min_dist: RwSignal<f32>,
    pub(super) umap_pca_dimensions: RwSignal<usize>,
    pub(super) embedding_dimensions: RwSignal<usize>,
    pub(super) pca_components: RwSignal<usize>,
}

impl CollectionJobDraft {
    fn new(initial_dataset: String) -> Self {
        Self {
            id: RwSignal::new("cross-dataset-analysis".into()),
            name: RwSignal::new("Cross-dataset analysis".into()),
            sources: RwSignal::new(vec![CollectionSourceDraft {
                dataset: initial_dataset,
                table: String::new(),
                identity_domain: String::new(),
                radius_column: String::new(),
            }]),
            measurements: RwSignal::new(String::new()),
            embedding_method: RwSignal::new("umap".into()),
            embedding_features: RwSignal::new(String::new()),
            embedding_x: RwSignal::new("umap_x".into()),
            embedding_y: RwSignal::new("umap_y".into()),
            umap_neighbors: RwSignal::new(15),
            umap_min_dist: RwSignal::new(0.1),
            umap_pca_dimensions: RwSignal::new(50),
            embedding_dimensions: RwSignal::new(2),
            pca_components: RwSignal::new(10),
        }
    }

    pub(super) fn payload(self) -> Option<(String, BuildCollectionJobPayload)> {
        let drafts = self.sources.get_untracked();
        let first_dataset = drafts.first()?.dataset.clone();
        let sources = drafts
            .into_iter()
            .map(|source| CollectionJobSource {
                dataset_id: newvolim_protocol::DatasetId(source.dataset),
                table_id: newvolim_protocol::ObjectTableId(source.table),
                identity_domain: newvolim_protocol::IdentityDomain(source.identity_domain),
                identity_column: "label_id".into(),
                x_column: "centroid_x".into(),
                y_column: "centroid_y".into(),
                z_column: "centroid_z".into(),
                timepoint_column: None,
                bounds_columns: None,
                radius_column: (!source.radius_column.trim().is_empty())
                    .then(|| source.radius_column.trim().to_owned()),
                fallback_radius: 4.0,
                locator_space: LocatorCoordinateSpace::Voxel,
                resolved_revision: None,
                resolved_authority: None,
                resolved_image_metadata_revision: None,
                resolved_image_metadata: Default::default(),
            })
            .collect();
        let split = |value: String| {
            value
                .split(',')
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        let measurement_columns = split(self.measurements.get_untracked());
        let feature_columns = split(self.embedding_features.get_untracked());
        let method = self.embedding_method.get_untracked();
        let computation = match method.as_str() {
            "pca" => CollectionEmbeddingComputation::Pca { feature_columns },
            "umap" => CollectionEmbeddingComputation::Umap {
                feature_columns,
                n_neighbors: self.umap_neighbors.get_untracked(),
                min_dist: self.umap_min_dist.get_untracked(),
                spread: 1.0,
                epochs: None,
                pca_dimensions: self.umap_pca_dimensions.get_untracked(),
                initialization_seed: 42,
            },
            _ => CollectionEmbeddingComputation::ExistingColumns,
        };
        let imported = matches!(
            &computation,
            CollectionEmbeddingComputation::ExistingColumns
        );
        let coordinate_names = match method.as_str() {
            "pca" => (1..=self.pca_components.get_untracked())
                .map(|index| format!("pca_{index}"))
                .collect::<Vec<_>>(),
            "umap" => (1..=self.embedding_dimensions.get_untracked())
                .map(|index| format!("umap_{index}"))
                .collect::<Vec<_>>(),
            _ => vec![
                self.embedding_x.get_untracked(),
                self.embedding_y.get_untracked(),
            ],
        };
        Some((
            first_dataset,
            BuildCollectionJobPayload {
                collection_id: CollectionId(self.id.get_untracked()),
                display_name: self.name.get_untracked(),
                sources,
                measurement_columns,
                embedding: CollectionJobEmbedding {
                    id: EmbeddingId(method.clone()),
                    display_name: method.to_uppercase(),
                    x_column: coordinate_names[0].clone(),
                    y_column: coordinate_names[1].clone(),
                    z_column: coordinate_names.get(2).cloned(),
                    additional_columns: coordinate_names.into_iter().skip(3).collect(),
                    algorithm: imported.then(|| "external".into()),
                    parameters: None,
                    random_seed: None,
                    computation,
                },
                display_recipes: Vec::new(),
                dataset_display_recipes: Vec::new(),
            },
        ))
    }
}

#[derive(Clone, Copy)]
pub(super) struct BeadJobDraft {
    pub(super) distance_cap: RwSignal<f64>,
    pub(super) stained: RwSignal<bool>,
}

impl BeadJobDraft {
    fn new() -> Self {
        Self {
            distance_cap: RwSignal::new(600.0),
            stained: RwSignal::new(false),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct JobInputDraft {
    pub(super) selected_dataset: RwSignal<String>,
    pub(super) selected_inputs: RwSignal<Vec<String>>,
}

impl JobInputDraft {
    fn new(initial_dataset: String) -> Self {
        Self {
            selected_dataset: RwSignal::new(initial_dataset.clone()),
            selected_inputs: RwSignal::new(if initial_dataset.is_empty() {
                Vec::new()
            } else {
                vec![initial_dataset]
            }),
        }
    }

    pub(super) fn replace_from_launch(self, datasets: Vec<String>) {
        self.selected_dataset
            .set(datasets.first().cloned().unwrap_or_default());
        self.selected_inputs.set(datasets);
    }

    pub(super) fn select(self, dataset: String, multi: bool) {
        self.selected_dataset.set(dataset.clone());
        if multi && !dataset.is_empty() {
            self.selected_inputs.update(|inputs| {
                if !inputs.contains(&dataset) {
                    inputs.push(dataset);
                }
            });
        }
    }

    pub(super) fn remove(self, dataset: &str) {
        self.selected_inputs
            .update(|inputs| inputs.retain(|candidate| candidate != dataset));
        if self.selected_dataset.get_untracked() == dataset {
            self.selected_dataset.set(
                self.selected_inputs
                    .get_untracked()
                    .first()
                    .cloned()
                    .unwrap_or_default(),
            );
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct JobOutputDraft {
    pub(super) root: RwSignal<String>,
    pub(super) name: RwSignal<String>,
    pub(super) replace: RwSignal<bool>,
}

impl JobOutputDraft {
    fn new() -> Self {
        Self {
            root: RwSignal::new(String::new()),
            name: RwSignal::new(String::new()),
            replace: RwSignal::new(false),
        }
    }

    pub(super) fn ensure_root(self, roots: &[JobOutputRootSummary]) {
        if self.root.get_untracked().is_empty() {
            if let Some(root) = roots.first() {
                self.root.set(root.id.clone());
            }
        }
    }

    pub(super) fn target(self) -> JobOutputTarget {
        let configured_root_id = self.root.get_untracked();
        if configured_root_id.is_empty() {
            JobOutputTarget::default()
        } else {
            JobOutputTarget::SeparateDataset {
                configured_root_id,
                relative_name: self.name.get_untracked(),
                conflict_policy: if self.replace.get_untracked() {
                    JobOutputConflictPolicy::Replace
                } else {
                    JobOutputConflictPolicy::Fail
                },
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct ConversionDraft {
    pub(super) files: StoredValue<Vec<web_sys::File>, LocalStorage>,
    pub(super) file_names: RwSignal<Vec<String>>,
    pub(super) busy: RwSignal<bool>,
    pub(super) progress: RwSignal<String>,
}

impl ConversionDraft {
    fn new() -> Self {
        Self {
            files: StoredValue::new_local(Vec::new()),
            file_names: RwSignal::new(Vec::new()),
            busy: RwSignal::new(false),
            progress: RwSignal::new(String::new()),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct JobFormDraftState {
    pub(super) input: JobInputDraft,
    pub(super) output: JobOutputDraft,
    pub(super) conversion: ConversionDraft,
    pub(super) sam: SamJobDraft,
    pub(super) beads: BeadJobDraft,
    pub(super) measurement: MeasurementJobDraft,
    pub(super) segmentation: SegmentationJobDrafts,
    pub(super) training: TrainingJobDraft,
    pub(super) deployment: ModelDeploymentDraft,
    pub(super) registration: RegistrationJobDraft,
    pub(super) collection: CollectionJobDraft,
}

impl JobFormDraftState {
    pub(super) fn new(initial_dataset: String) -> Self {
        Self {
            input: JobInputDraft::new(initial_dataset.clone()),
            output: JobOutputDraft::new(),
            conversion: ConversionDraft::new(),
            sam: SamJobDraft::new(),
            beads: BeadJobDraft::new(),
            measurement: MeasurementJobDraft::new(),
            segmentation: SegmentationJobDrafts::new(),
            training: TrainingJobDraft::new(),
            deployment: ModelDeploymentDraft::new(),
            registration: RegistrationJobDraft::new(),
            collection: CollectionJobDraft::new(initial_dataset),
        }
    }

    pub(super) fn select_form(
        self,
        form: JobFormCapability,
        roots: &[JobOutputRootSummary],
        collection_id: &str,
    ) {
        if matches!(
            form,
            JobFormCapability::Beads
                | JobFormCapability::Register
                | JobFormCapability::Collection
                | JobFormCapability::Convert
        ) {
            self.output.ensure_root(roots);
        }
        match form {
            JobFormCapability::Beads => self.output.name.set("bead-analysis.ome.zarr".into()),
            JobFormCapability::Register if self.output.name.get_untracked().is_empty() => {
                self.output.name.set("merged_registered.ome.zarr".into())
            }
            JobFormCapability::Collection => self
                .output
                .name
                .set(format!("{collection_id}.rozt-analysis")),
            JobFormCapability::Convert => self.output.name.set(String::new()),
            _ => {}
        }
    }
}
