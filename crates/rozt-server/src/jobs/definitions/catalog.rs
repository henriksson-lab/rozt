//! One compile-time catalogue shared by admission and the external worker.
//!
//! Both the server registry and `rozt-job-runner` expand the same typed list, so neither may
//! hand-spell definition IDs or maintain a parallel definition dispatch table.

use rozt_protocol::BuiltinJobDefinition;
#[cfg(feature = "job-bead")]
use rozt_protocol::JobDefinition;

#[cfg(feature = "job-bead")]
#[derive(Clone, Copy, Debug, Default)]
pub struct BeadLayerDistanceJob;

#[cfg(feature = "job-bead")]
impl JobDefinition for BeadLayerDistanceJob {
    type Payload = rozt_bead_job::Payload;
    const KIND: BuiltinJobDefinition = BuiltinJobDefinition::BeadLayerDistance;
    const VERSION: u32 = rozt_bead_job::DEFINITION_VERSION;
}

/// Generic external search job (a search manager writing `search-status/1` into a catalog).
#[cfg(feature = "job-search")]
#[derive(Clone, Copy, Debug, Default)]
pub struct ExternalSearchJob;

#[cfg(feature = "job-search")]
impl rozt_protocol::JobDefinition for ExternalSearchJob {
    type Payload = rozt_search_status::api::SearchJobPayload;
    const KIND: BuiltinJobDefinition = BuiltinJobDefinition::ExternalSearch;
    const VERSION: u32 = 1;
}

#[derive(Clone, Copy, Debug)]
pub struct JobDefinitionCatalogEntry {
    pub kind: BuiltinJobDefinition,
    pub version: u32,
}

const fn entry<D: rozt_protocol::JobDefinition>() -> JobDefinitionCatalogEntry {
    JobDefinitionCatalogEntry {
        kind: D::KIND,
        version: D::VERSION,
    }
}

/// The single enumeration of built-in definitions. Consumers expand this list rather than
/// maintaining their own definition-ID switches.
macro_rules! for_each_job_definition {
    ($consumer:ident) => {
        $consumer! {
            #[cfg(feature = "job-inspect")]
            rozt_protocol::InspectDatasetJob,
            #[cfg(feature = "job-inspect")]
            rozt_protocol::InspectDatasetProcessJob,
            #[cfg(feature = "job-convert")]
            rozt_protocol::ConvertOmeZarrJob,
            #[cfg(feature = "job-measure")]
            rozt_protocol::MeasureLabelsJob,
            #[cfg(feature = "job-collection")]
            rozt_protocol::BuildCollectionJob,
            #[cfg(feature = "job-movie")]
            rozt_protocol::RenderMovieJob,
            #[cfg(feature = "job-bead")]
            $crate::jobs::definitions::catalog::BeadLayerDistanceJob,
            #[cfg(feature = "job-registration")]
            rozt_protocol::RegisterMergeJob,
            #[cfg(feature = "job-pyramid")]
            rozt_protocol::BuildPyramidJob,
            #[cfg(feature = "job-sam")]
            rozt_protocol::SamWholeImageJob,
            #[cfg(feature = "job-sam")]
            rozt_protocol::TrainSamDecoderJob,
            #[cfg(feature = "job-sam")]
            rozt_protocol::LegacyTrainSam2DecoderJob,
            #[cfg(feature = "job-cellpose")]
            rozt_protocol::CellposeJob,
            #[cfg(feature = "job-stardist")]
            rozt_protocol::StardistJob,
            #[cfg(feature = "job-search")]
            $crate::jobs::definitions::catalog::ExternalSearchJob,
        }
    };
}
#[allow(unused_imports)]
// The worker consumes the catalogue value; the server expands the macro.
pub(crate) use for_each_job_definition;

macro_rules! catalogue {
    ($( $(#[$attribute:meta])* $definition:ty),* $(,)?) => {
        &[$($(#[$attribute])* entry::<$definition>()),*]
    };
}

pub static JOB_DEFINITION_CATALOG: &[JobDefinitionCatalogEntry] =
    for_each_job_definition!(catalogue);

pub fn definition(id: &str) -> Result<&'static JobDefinitionCatalogEntry, String> {
    JOB_DEFINITION_CATALOG
        .iter()
        .find(|entry| entry.kind.id() == id)
        .ok_or_else(|| format!("unknown job definition {id}"))
}

/// Persisted manifests normally require the current typed version. The one historical collection
/// payload is deliberately retained as an explicit migration because its v2 additions are
/// serde-defaulted; no runner-side catch-all accepts arbitrary old versions.
pub const fn accepts_persisted_version(
    entry: &JobDefinitionCatalogEntry,
    persisted_version: u32,
) -> bool {
    persisted_version == entry.version
        || (matches!(entry.kind, BuiltinJobDefinition::BuildCollection)
            && persisted_version == 1
            && entry.version == 2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalogue_covers_every_builtin_once() {
        for kind in JOB_DEFINITION_CATALOG.iter().map(|entry| entry.kind) {
            let matches = JOB_DEFINITION_CATALOG
                .iter()
                .filter(|entry| entry.kind == kind)
                .count();
            assert_eq!(matches, 1, "definition {} is not unique", kind.id());
        }
    }

    #[test]
    fn only_named_legacy_versions_are_accepted() {
        #[cfg(feature = "job-collection")]
        {
            let collection = definition(BuiltinJobDefinition::BuildCollection.id()).unwrap();
            assert!(accepts_persisted_version(collection, 1));
            assert!(accepts_persisted_version(collection, 2));
            assert!(!accepts_persisted_version(collection, 0));
        }

        #[cfg(feature = "job-inspect")]
        {
            let inspect = definition(BuiltinJobDefinition::InspectDataset.id()).unwrap();
            assert!(accepts_persisted_version(inspect, inspect.version));
            assert!(!accepts_persisted_version(inspect, inspect.version + 1));
        }
    }
}
