//! Browser-safe immutable model catalog plus lazy native inference workers.

use std::{path::PathBuf, sync::Arc};
#[cfg(feature = "job-sam")]
use std::{collections::HashMap, sync::Mutex};

use blockflow::model_registry::{
    Dimensionality, ModelBundleManifest, ModelRegistry, PromptCapability, TaskKind, TrainingScope,
};
use blockflow::model_training::EvaluationReport;
#[cfg(feature = "job-sam")]
use blockflow::sam::Sam2Variant;
use newvolim_protocol::{
    AnnotationClassDefinition, AnnotationClassSchema, ModelEvaluationClass, ModelEvaluationSummary,
    ModelQualitativePreview, ModelTrainingScope, SegmentationDimensionality,
    SegmentationModelRevision, SegmentationPromptCapability, SegmentationTaskKind,
};

#[cfg(feature = "job-sam")]
use crate::sam_worker::SamWorker;

#[derive(Clone)]
struct BaseModel {
    descriptor: SegmentationModelRevision,
    checkpoint: PathBuf,
    runtime: BaseModelRuntime,
}

#[derive(Clone, Copy)]
pub enum BaseModelRuntime {
    #[cfg(feature = "job-sam")]
    Sam2(Sam2Variant),
    #[cfg(feature = "job-sam")]
    Sam1VitB,
}

#[derive(Clone, Default)]
pub struct ModelCatalog {
    base: Vec<Arc<BaseModel>>,
    registry_root: Option<Arc<PathBuf>>,
    #[cfg(feature = "job-sam")]
    workers: Arc<Mutex<HashMap<String, SamWorker>>>,
}

impl ModelCatalog {
    pub fn new(
        base: Vec<(SegmentationModelRevision, PathBuf, BaseModelRuntime)>,
        registry_root: PathBuf,
    ) -> Self {
        Self {
            base: base
                .into_iter()
                .map(|(descriptor, checkpoint, runtime)| {
                    Arc::new(BaseModel {
                        descriptor,
                        checkpoint,
                        runtime,
                    })
                })
                .collect(),
            registry_root: Some(Arc::new(registry_root)),
            #[cfg(feature = "job-sam")]
            workers: Default::default(),
        }
    }

    pub fn list(&self) -> Result<Vec<SegmentationModelRevision>, String> {
        let mut models = self
            .base
            .iter()
            .map(|base| base.descriptor.clone())
            .collect::<Vec<_>>();
        let Some(root) = &self.registry_root else {
            return Ok(models);
        };
        let registry = ModelRegistry::open(root.as_ref().clone()).map_err(|e| e.to_string())?;
        for manifest in registry.list().map_err(|error| error.to_string())? {
            let mut descriptor = protocol_descriptor(&manifest)?;
            descriptor.deployment_aliases = registry
                .aliases_for(&manifest.revision_id)
                .map_err(|error| error.to_string())?;
            descriptor.evaluation = model_evaluation(&registry, &manifest)?;
            models.push(descriptor);
        }
        for base in models.iter_mut().filter(|model| model.pretrained) {
            base.deployment_aliases = registry
                .aliases_for(&base.revision_id)
                .map_err(|error| error.to_string())?;
        }
        models.sort_by(|left, right| {
            left.display_name
                .cmp(&right.display_name)
                .then(left.revision_id.cmp(&right.revision_id))
        });
        Ok(models)
    }

    pub fn get(&self, revision_id: &str) -> Result<Option<SegmentationModelRevision>, String> {
        Ok(self
            .list()?
            .into_iter()
            .find(|model| model.revision_id == revision_id))
    }

    #[cfg(feature = "job-sam")]
    pub fn worker(&self, revision_id: &str) -> Result<Option<SamWorker>, String> {
        if let Some(base) = self
            .base
            .iter()
            .find(|base| revision_id == base.descriptor.revision_id)
        {
            let mut workers = self
                .workers
                .lock()
                .map_err(|_| "segmentation model worker catalog is unavailable".to_owned())?;
            return Ok(Some(
                workers
                    .entry(revision_id.to_owned())
                    .or_insert_with(|| match base.runtime {
                        BaseModelRuntime::Sam2(variant) => {
                            SamWorker::start_variant(variant, base.checkpoint.clone())
                        }
                        BaseModelRuntime::Sam1VitB => {
                            SamWorker::start_sam1_vit_b(base.checkpoint.clone())
                        }
                    })
                    .clone(),
            ));
        }
        let root = self
            .registry_root
            .as_ref()
            .ok_or("segmentation model registry is unavailable")?;
        let registry = ModelRegistry::open(root.as_ref().clone()).map_err(|e| e.to_string())?;
        let manifest = registry
            .list()
            .map_err(|error| error.to_string())?
            .into_iter()
            .find(|model| model.revision_id == revision_id)
            .ok_or("selected segmentation model revision is not installed")?;
        let compatible = (manifest.family.starts_with("sam2.1-hiera")
            && manifest.runtime_id == "blockflow-sam2-rs-v1")
            || (manifest.family == "sam1-vit" && manifest.runtime_id == "blockflow-sam1-candle-v1");
        if !compatible {
            return Err(
                "trained model is not compatible with a configured native SAM runtime".into(),
            );
        }
        let decoder = manifest
            .artifacts
            .iter()
            .find(|artifact| artifact.role == "maskDecoder")
            .ok_or("trained SAM model has no mask-decoder artifact")?;
        let revision_root = registry
            .revision_path(&manifest.model_id, &manifest.revision_id)
            .map_err(|error| error.to_string())?;
        let decoder = revision_root.join(&decoder.path);
        let base = self
            .base
            .iter()
            .find(|base| base.descriptor.family == manifest.family)
            .ok_or("trained model has no configured native base runtime")?;
        let mut workers = self
            .workers
            .lock()
            .map_err(|_| "segmentation model worker catalog is unavailable".to_owned())?;
        Ok(Some(
            workers
                .entry(revision_id.to_owned())
                .or_insert_with(|| match base.runtime {
                    BaseModelRuntime::Sam2(variant) => SamWorker::start_variant_with_mask_decoder(
                        variant,
                        base.checkpoint.clone(),
                        decoder,
                    ),
                    BaseModelRuntime::Sam1VitB => SamWorker::start_sam1_vit_b_with_mask_decoder(
                        base.checkpoint.clone(),
                        decoder,
                    ),
                })
                .clone(),
        ))
    }

    pub fn set_archived(
        &self,
        model_id: &str,
        revision_id: &str,
        archived: bool,
    ) -> Result<(), String> {
        if self
            .base
            .iter()
            .any(|base| base.descriptor.revision_id == revision_id)
        {
            return Err("the configured pretrained model cannot be archived".into());
        }
        let root = self
            .registry_root
            .as_ref()
            .ok_or("model registry is unavailable")?;
        ModelRegistry::open(root.as_ref().clone())
            .map_err(|error| error.to_string())?
            .set_archived(model_id, revision_id, archived)
            .map_err(|error| error.to_string())
    }

    pub fn set_alias(&self, alias: &str, revision_id: &str) -> Result<(), String> {
        let target = self
            .get(revision_id)?
            .ok_or("model alias target is not installed")?;
        if target.archived {
            return Err("an archived model cannot receive an alias".into());
        }
        let root = self
            .registry_root
            .as_ref()
            .ok_or("model registry is unavailable")?;
        ModelRegistry::open(root.as_ref().clone())
            .map_err(|error| error.to_string())?
            .set_alias_to_known_revision(alias, revision_id)
            .map_err(|error| error.to_string())
    }

    pub fn artifact(
        &self,
        model_id: &str,
        revision_id: &str,
        role: &str,
    ) -> Result<Option<(String, Vec<u8>)>, String> {
        let root = self
            .registry_root
            .as_ref()
            .ok_or("model registry is unavailable")?;
        let registry = ModelRegistry::open(root.as_ref().clone()).map_err(|e| e.to_string())?;
        let Some(model) = registry
            .list()
            .map_err(|error| error.to_string())?
            .into_iter()
            .find(|model| model.model_id == model_id && model.revision_id == revision_id)
        else {
            return Ok(None);
        };
        let Some(artifact) = model
            .artifacts
            .iter()
            .find(|artifact| artifact.role == role)
        else {
            return Ok(None);
        };
        let directory = registry
            .revision_path(model_id, revision_id)
            .map_err(|error| error.to_string())?;
        let bytes = std::fs::read(directory.join(&artifact.path)).map_err(|e| e.to_string())?;
        Ok(Some((artifact.media_type.clone(), bytes)))
    }
}

fn protocol_descriptor(model: &ModelBundleManifest) -> Result<SegmentationModelRevision, String> {
    let tasks = model
        .capabilities
        .tasks
        .iter()
        .map(|task| match task {
            TaskKind::InteractiveBinaryInstance => SegmentationTaskKind::InteractiveBinaryInstance,
            TaskKind::AutomaticInstance => SegmentationTaskKind::AutomaticInstance,
            TaskKind::SemanticSegmentation => SegmentationTaskKind::SemanticSegmentation,
        })
        .collect();
    let prompts = model
        .capabilities
        .prompts
        .iter()
        .map(|prompt| match prompt {
            PromptCapability::PositivePoints => SegmentationPromptCapability::PositivePoints,
            PromptCapability::NegativePoints => SegmentationPromptCapability::NegativePoints,
            PromptCapability::Boxes => SegmentationPromptCapability::Boxes,
            PromptCapability::DenseMask => SegmentationPromptCapability::DenseMask,
            PromptCapability::PriorLogits => SegmentationPromptCapability::PriorLogits,
        })
        .collect();
    let dimensionality = model
        .capabilities
        .dimensionality
        .iter()
        .map(|value| match value {
            Dimensionality::TwoD => SegmentationDimensionality::TwoD,
            Dimensionality::NativeThreeD => SegmentationDimensionality::NativeThreeD,
            Dimensionality::OrderedSequence => SegmentationDimensionality::OrderedSequence,
        })
        .collect();
    let training_scopes = model
        .capabilities
        .training_scopes
        .iter()
        .map(|scope| match scope {
            TrainingScope::MaskDecoder => ModelTrainingScope::MaskDecoder,
            TrainingScope::SemanticHead => ModelTrainingScope::SemanticHead,
            TrainingScope::InstanceDecoder => ModelTrainingScope::InstanceDecoder,
            TrainingScope::Adapter => ModelTrainingScope::Adapter,
            TrainingScope::FullModel => ModelTrainingScope::FullModel,
        })
        .collect();
    let label_schema = model
        .label_schema
        .as_ref()
        .map(|schema| AnnotationClassSchema {
            schema_id: schema.schema_id.clone(),
            revision_id: schema.revision_id.clone(),
            name: schema.name.clone(),
            classes: schema
                .classes
                .iter()
                .map(|class| AnnotationClassDefinition {
                    class_id: class.class_id,
                    name: class.name.clone(),
                    color_rgba: class.color_rgba,
                    parent_class_id: class.parent_class_id,
                    description: class.description.clone(),
                    ontology_term: class.ontology_term.clone(),
                    disabled: class.disabled,
                })
                .collect(),
        });
    if let Some(schema) = &label_schema {
        schema.validate()?;
    }
    Ok(SegmentationModelRevision {
        model_id: model.model_id.clone(),
        revision_id: model.revision_id.clone(),
        display_name: model.display_name.clone(),
        family: model.family.clone(),
        runtime_id: model.runtime_id.clone(),
        tasks,
        prompts,
        dimensionality,
        interactive_planes: vec![
            newvolim_protocol::OrthogonalPlane::Xy,
            newvolim_protocol::OrthogonalPlane::Xz,
            newvolim_protocol::OrthogonalPlane::Yz,
        ],
        training_scopes,
        label_schema,
        pretrained: model.pretrained,
        archived: model.archived,
        deployment_aliases: Vec::new(),
        evaluation: None,
    })
}

fn model_evaluation(
    registry: &ModelRegistry,
    model: &ModelBundleManifest,
) -> Result<Option<ModelEvaluationSummary>, String> {
    let Some(artifact) = model
        .artifacts
        .iter()
        .find(|artifact| artifact.role == "evaluationReport")
    else {
        return Ok(None);
    };
    let root = registry
        .revision_path(&model.model_id, &model.revision_id)
        .map_err(|error| error.to_string())?;
    let bytes = std::fs::read(root.join(&artifact.path)).map_err(|error| error.to_string())?;
    let report: EvaluationReport =
        serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
    let metrics = |values: &[blockflow::model_training::ClassEvaluationMetrics]| {
        values
            .iter()
            .map(|metric| ModelEvaluationClass {
                class_id: metric.class_id,
                object_count: metric.object_count,
                mean_dice: metric.mean_dice,
                mean_iou: metric.mean_iou,
                boundary_f_score: metric.boundary_f_score,
            })
            .collect()
    };
    Ok(Some(ModelEvaluationSummary {
        snapshot_id: report.snapshot_id,
        split: format!("{:?}", report.split).to_lowercase(),
        candidate: metrics(&report.per_class),
        parent: metrics(&report.parent_per_class),
        median_latency_micros: report.median_latency_micros,
        parent_median_latency_micros: report.parent_median_latency_micros,
        qualitative_preview: report
            .preview_sample_id
            .map(|sample_id| {
                let artifact = |role: &str| {
                    newvolim_api_contracts::render_path::<
                        newvolim_api_contracts::domains::jobs::ModelsPreviewArtifact,
                    >(
                        &newvolim_api_contracts::domains::jobs::ModelArtifactPath {
                            model_id: model.model_id.clone(),
                            revision_id: model.revision_id.clone(),
                            role: role.into(),
                        },
                    )
                    .map_err(|error| format!("render model preview artifact route: {error}"))
                };
                Ok::<_, String>(ModelQualitativePreview {
                    sample_id,
                    target_url: artifact("evaluationTargetPreview")?,
                    parent_url: artifact("evaluationParentPreview")?,
                    candidate_url: artifact("evaluationCandidatePreview")?,
                })
            })
            .transpose()?,
    }))
}
