use std::{collections::BTreeMap, path::Path};

use newvolim_protocol::{FeatureManifest, LabelSummary};
use ngff_label_map::IdentityResolver;

use crate::features::label_map_adapter::{domain_to_wire, generation_to_wire, metadata_to_wire};
use crate::features::{model::MeasurementTable, segmentation_summary::segmentation_summaries};
use crate::session_store::DatasetRevisionReader;

use super::{
    catalog::FeatureCatalog, labels::identity::LabelIdentityResolver,
    labels::identity_segment_maps::IdentitySegmentMaps,
};

/// Read-only discovery projection used by API routes, jobs, and movie revision hashing.
///
/// This service shares the catalog and identity-map caches with the other feature capabilities;
/// it does not own or duplicate discovery state.
pub(crate) struct FeatureManifestReader {
    catalog: FeatureCatalog,
    identity_maps: IdentitySegmentMaps,
    revisions: DatasetRevisionReader,
}

impl FeatureManifestReader {
    pub(super) fn new(
        catalog: FeatureCatalog,
        identity_maps: IdentitySegmentMaps,
        revisions: DatasetRevisionReader,
    ) -> Self {
        Self {
            catalog,
            identity_maps,
            revisions,
        }
    }

    pub(crate) fn read(&self, root: &Path) -> Result<FeatureManifest, String> {
        let data = self.catalog.dataset(root)?;
        let content_revision = self.revisions.revision_for("", root)?;
        let segmentations = segmentation_summaries(root, &data);
        let labels = data
            .labels
            .iter()
            .map(|label| {
                let resolver = LabelIdentityResolver {
                    segment_maps: self.identity_maps.clone(),
                    root,
                    data: &data,
                    label,
                };
                let metadata = resolver.graph().metadata();
                let mut identity_generations = BTreeMap::new();
                for domain in metadata.domains.keys() {
                    let Ok(path) = resolver.graph().path(&metadata.stored_domain, domain) else {
                        continue;
                    };
                    let generation = resolver
                        .graph()
                        .generation(&path, |relation| resolver.relation_revision(relation))
                        .map_err(|error| error.to_string())?;
                    identity_generations
                        .insert(domain_to_wire(domain), generation_to_wire(generation));
                }
                Ok(LabelSummary {
                    name: label.name.clone(),
                    content_revision: content_revision.clone(),
                    shape_xyz: label.levels[0],
                    levels: label.levels.clone(),
                    has_color_table: !label.colors.is_empty(),
                    timepoints: label.timepoints,
                    has_segment_map: label.segment_map.is_some(),
                    has_region_graph: label.region_graph.is_some(),
                    identity_graph: Some(metadata_to_wire(metadata)),
                    identity_generations,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(FeatureManifest {
            labels,
            objects: data
                .objects
                .iter()
                .map(|table| {
                    let mut summary = table.summary();
                    summary.content_revision = content_revision.clone();
                    for column in &mut summary.columns {
                        column.feature = data
                            .feature_metadata
                            .get(&(table.name.clone(), column.name.clone()))
                            .cloned();
                    }
                    summary
                })
                .collect(),
            tables: data.tables.iter().map(MeasurementTable::summary).collect(),
            segmentations,
            tracking: data.tracking.iter().map(|set| set.summary()).collect(),
        })
    }
}
