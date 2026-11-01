use super::{Arc, FetchClaim, Rc, RefCell, ResourceCache};
use crate::api::LayerChannelSummary;

const LABEL_TILE_CACHE_BYTES: usize = 256 * 1024 * 1024;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct SourcePlanLayerKey {
    pub(super) layer_id: u64,
    pub(super) instance_id: String,
    pub(super) dataset_id: String,
    pub(super) publication: newvolim_protocol::PinnedDatasetVersion,
    pub(super) source_revision: String,
    pub(super) rotation_xyzw: [u64; 4],
    pub(super) translation_xyz: [u64; 3],
    /// Display-neutral source manifests contain all channels. Presentation settings deliberately
    /// do not participate in this key so WebGL-only LUT changes remain network-free.
    pub(super) channels: Vec<usize>,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct SourcePlanKey {
    pub(super) origin: String,
    pub(super) dataset: String,
    pub(super) source_revision: String,
    pub(super) timepoint: u32,
    pub(super) levels: Vec<u32>,
    pub(super) layers: Vec<SourcePlanLayerKey>,
}

impl SourcePlanKey {
    pub(super) fn new(
        origin: &str,
        dataset: &str,
        source_revision: &str,
        timepoint: u32,
        levels: Vec<u32>,
        layers: &[LayerChannelSummary],
    ) -> Self {
        Self {
            origin: origin.to_owned(),
            dataset: dataset.to_owned(),
            source_revision: source_revision.to_owned(),
            timepoint,
            levels,
            layers: layers
                .iter()
                .filter(|layer| layer.visible)
                .map(|layer| {
                    let placement = layer.canonical_placement();
                    SourcePlanLayerKey {
                        layer_id: layer.layer_id,
                        instance_id: layer.instance_id.clone(),
                        dataset_id: layer.dataset_id.clone(),
                        publication: layer.publication,
                        source_revision: layer.source_revision.clone(),
                        rotation_xyzw: placement.rotation_xyzw.map(f64::to_bits),
                        translation_xyz: placement.translation_xyz.map(f64::to_bits),
                        channels: layer
                            .channels
                            .iter()
                            .map(|channel| channel.source_index)
                            .collect(),
                    }
                })
                .collect(),
        }
    }
}

#[derive(Clone)]
pub(super) struct RawSourcePlanCache(
    Rc<RefCell<ResourceCache<SourcePlanKey, Arc<newvolim_residency::SourcePlan>>>>,
);

impl Default for RawSourcePlanCache {
    fn default() -> Self {
        Self(Rc::new(RefCell::new(ResourceCache::new(64, |_| 1))))
    }
}

impl RawSourcePlanCache {
    pub(super) fn get(&self, key: &SourcePlanKey) -> Option<Arc<newvolim_residency::SourcePlan>> {
        self.0.borrow_mut().get_cloned(key)
    }

    pub(super) fn claim(
        &self,
        key: SourcePlanKey,
    ) -> Option<FetchClaim<SourcePlanKey, Arc<newvolim_residency::SourcePlan>>> {
        ResourceCache::claim_shared(&self.0, key)
    }

    pub(super) async fn wait(&self, key: SourcePlanKey) -> bool {
        ResourceCache::wait_shared(&self.0, key).await
    }
}

#[derive(Clone)]
pub(super) struct RawLabelTileCache(
    Rc<RefCell<ResourceCache<RawLabelTileKey, Arc<newvolim_protocol::BinaryLabelTile>>>>,
);

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct RawLabelTileKey {
    pub(super) origin: String,
    pub(super) dataset: String,
    pub(super) label: String,
    pub(super) plane: u8,
    pub(super) level: u32,
    pub(super) cut: u32,
    pub(super) tile_u: u32,
    pub(super) tile_v: u32,
    pub(super) timepoint: u32,
    pub(super) source_revision: String,
    pub(super) publication: newvolim_protocol::PinnedDatasetVersion,
    pub(super) content_revision: String,
    pub(super) label_revision: u64,
}

impl Default for RawLabelTileCache {
    fn default() -> Self {
        Self(Rc::new(RefCell::new(ResourceCache::new(
            LABEL_TILE_CACHE_BYTES,
            |tile| tile.ids.len() * 8,
        ))))
    }
}

impl RawLabelTileCache {
    pub(super) fn get(
        &self,
        key: &RawLabelTileKey,
    ) -> Option<Arc<newvolim_protocol::BinaryLabelTile>> {
        self.0.borrow_mut().get_cloned(key)
    }

    pub(super) fn claim_fetch(
        &self,
        key: &RawLabelTileKey,
    ) -> Option<FetchClaim<RawLabelTileKey, Arc<newvolim_protocol::BinaryLabelTile>>> {
        ResourceCache::claim_shared(&self.0, key.clone())
    }

    pub(super) async fn wait_for_fetch(&self, key: &RawLabelTileKey) -> bool {
        ResourceCache::wait_shared(&self.0, key.clone()).await
    }
}
