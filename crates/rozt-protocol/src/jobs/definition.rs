//! Compile-time bindings between durable job definition IDs and their payload contracts.
//!
//! Persistence and HTTP remain JSON/string based, but constructors and registries can bind an ID,
//! version, schema and payload in one Rust type. Unknown third-party definitions remain possible at
//! the transport edge; built-in code should not hand-spell IDs.

use schemars::JsonSchema;
use serde::{de::DeserializeOwned, Serialize};

use crate::{
    BuildCollectionJobPayload, BuildPyramidJobPayload, CellposeJobPayload,
    ConvertOmeZarrJobPayload, InspectDatasetJobPayload, JobOutputTarget, JobSubmission,
    MeasureLabelsJobPayload, MovieRenderJobPayload, RegisterMergeJobPayload,
    SamWholeImageJobPayload, StardistJobPayload, TrainSamDecoderJobPayload,
};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum BuiltinJobDefinition {
    InspectDataset,
    InspectDatasetProcess,
    ConvertOmeZarr,
    MeasureLabels,
    BuildCollection,
    RenderMovie,
    BeadLayerDistance,
    RegisterMerge,
    BuildPyramid,
    SamWholeImage,
    TrainSamDecoder,
    LegacyTrainSam2Decoder,
    Cellpose,
    Stardist,
    ExternalSearch,
}

impl BuiltinJobDefinition {
    pub const ALL: [Self; 15] = [
        Self::InspectDataset,
        Self::InspectDatasetProcess,
        Self::ConvertOmeZarr,
        Self::MeasureLabels,
        Self::BuildCollection,
        Self::RenderMovie,
        Self::BeadLayerDistance,
        Self::RegisterMerge,
        Self::BuildPyramid,
        Self::SamWholeImage,
        Self::TrainSamDecoder,
        Self::LegacyTrainSam2Decoder,
        Self::Cellpose,
        Self::Stardist,
        Self::ExternalSearch,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            Self::InspectDataset => "dataset.inspect",
            Self::InspectDatasetProcess => "dataset.inspect-process",
            Self::ConvertOmeZarr => "image.convert-omezarr",
            Self::MeasureLabels => "labels.measure",
            Self::BuildCollection => "analysis.build-collection",
            Self::RenderMovie => "movie.render",
            Self::BeadLayerDistance => "analysis.bead-layer-distance",
            Self::RegisterMerge => "dataset.register-merge",
            Self::BuildPyramid => "dataset.build-pyramid",
            Self::SamWholeImage => "sam.whole-image",
            Self::TrainSamDecoder => "model.train-sam-decoder",
            Self::LegacyTrainSam2Decoder => "model.train-sam2-decoder",
            Self::Cellpose => "cellpose.segment",
            Self::Stardist => "stardist.segment",
            Self::ExternalSearch => "search.external",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Some(match id {
            "dataset.inspect" => Self::InspectDataset,
            "dataset.inspect-process" => Self::InspectDatasetProcess,
            "image.convert-omezarr" => Self::ConvertOmeZarr,
            "labels.measure" => Self::MeasureLabels,
            "analysis.build-collection" => Self::BuildCollection,
            "movie.render" => Self::RenderMovie,
            "analysis.bead-layer-distance" => Self::BeadLayerDistance,
            "dataset.register-merge" => Self::RegisterMerge,
            "dataset.build-pyramid" => Self::BuildPyramid,
            "sam.whole-image" => Self::SamWholeImage,
            "model.train-sam-decoder" => Self::TrainSamDecoder,
            "model.train-sam2-decoder" => Self::LegacyTrainSam2Decoder,
            "cellpose.segment" => Self::Cellpose,
            "stardist.segment" => Self::Stardist,
            "search.external" => Self::ExternalSearch,
            _ => return None,
        })
    }
}

/// A built-in definition marker binds the durable ID and version to exactly one strict payload.
pub trait JobDefinition: 'static {
    type Payload: DeserializeOwned + JsonSchema + Serialize;
    const KIND: BuiltinJobDefinition;
    const VERSION: u32;
}

macro_rules! definition {
    ($marker:ident, $payload:ty, $kind:ident, $version:expr) => {
        #[derive(Clone, Copy, Debug, Default)]
        pub struct $marker;
        impl JobDefinition for $marker {
            type Payload = $payload;
            const KIND: BuiltinJobDefinition = BuiltinJobDefinition::$kind;
            const VERSION: u32 = $version;
        }
    };
}

definition!(
    InspectDatasetJob,
    InspectDatasetJobPayload,
    InspectDataset,
    1
);
definition!(
    InspectDatasetProcessJob,
    InspectDatasetJobPayload,
    InspectDatasetProcess,
    1
);
definition!(
    ConvertOmeZarrJob,
    ConvertOmeZarrJobPayload,
    ConvertOmeZarr,
    1
);
definition!(MeasureLabelsJob, MeasureLabelsJobPayload, MeasureLabels, 1);
definition!(
    BuildCollectionJob,
    BuildCollectionJobPayload,
    BuildCollection,
    2
);
definition!(RenderMovieJob, MovieRenderJobPayload, RenderMovie, 1);
definition!(RegisterMergeJob, RegisterMergeJobPayload, RegisterMerge, 1);
definition!(BuildPyramidJob, BuildPyramidJobPayload, BuildPyramid, 1);
definition!(SamWholeImageJob, SamWholeImageJobPayload, SamWholeImage, 1);
definition!(
    TrainSamDecoderJob,
    TrainSamDecoderJobPayload,
    TrainSamDecoder,
    1
);
definition!(
    LegacyTrainSam2DecoderJob,
    TrainSamDecoderJobPayload,
    LegacyTrainSam2Decoder,
    1
);
definition!(CellposeJob, CellposeJobPayload, Cellpose, 1);
definition!(StardistJob, StardistJobPayload, Stardist, 1);

impl JobSubmission {
    /// Construct a transport request whose ID and JSON payload cannot refer to different built-in
    /// definitions. Serialization failure is returned instead of silently substituting `{}`.
    pub fn typed<D: JobDefinition>(
        input_dataset: impl Into<crate::DatasetId>,
        payload: &D::Payload,
        output: JobOutputTarget,
    ) -> Result<Self, serde_json::Error> {
        Ok(Self {
            definition_id: D::KIND.id().to_owned(),
            input_dataset: input_dataset.into(),
            input_dataset_version: None,
            payload: serde_json::to_value(payload)?,
            output,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_submission_binds_id_and_payload() {
        let request = JobSubmission::typed::<BuildPyramidJob>(
            "image",
            &BuildPyramidJobPayload::default(),
            JobOutputTarget::default(),
        )
        .unwrap();
        assert_eq!(request.definition_id, "dataset.build-pyramid");
        assert!(request.payload.is_object());
    }

    #[test]
    fn builtin_ids_round_trip_without_aliasing_legacy_training() {
        for kind in [
            BuiltinJobDefinition::InspectDataset,
            BuiltinJobDefinition::BuildCollection,
            BuiltinJobDefinition::TrainSamDecoder,
            BuiltinJobDefinition::LegacyTrainSam2Decoder,
            BuiltinJobDefinition::Stardist,
        ] {
            assert_eq!(BuiltinJobDefinition::from_id(kind.id()), Some(kind));
        }
    }

    #[test]
    fn legacy_training_keeps_its_wire_id_but_shares_the_payload_contract() {
        assert_eq!(
            LegacyTrainSam2DecoderJob::KIND.id(),
            "model.train-sam2-decoder"
        );
        assert_eq!(LegacyTrainSam2DecoderJob::VERSION, 1);
    }
}
