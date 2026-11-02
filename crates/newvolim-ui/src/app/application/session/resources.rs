//! Dataset-tab lifetimes and authority-keyed decoded-resource ownership.

use crate::api::DatasetImageDescriptor;
use crate::app::services::dataset_resource_pool::DatasetResourcePool;
use crate::app::services::dataset_tab_session::DatasetRuntimeStore;
use crate::app::services::dataset_tab_session::DatasetTabRegistry;
use crate::app::services::{
    annotation_store::AnnotationDomainStore, dataset_workspace::DatasetWorkspace,
    feature_store::FeatureDomainStore, measurement_store::MeasurementDomainStore,
    placement_store::PlacementDomainStore, presentation_store::PresentationDomainStore,
    render_store::RenderStore, segmentation_store::SegmentationDomainStore,
};
use crate::dataset_workspace::DatasetAuthority;
use crate::lifecycle::RequestToken;
use crate::plane_loading::{RawChunkCache, RawLabelTileCache, RawSourcePlanCache};
use leptos::prelude::{LocalStorage, StoredValue, UpdateValue, WithValue};

/// The independently lived resource bundle composed by a browser session.
///
/// Registry and cache mutations stay behind closure boundaries so views cannot replace either
/// owner or retain mutable references beyond one synchronous operation.
#[derive(Clone, Copy)]
pub(in crate::app) struct SessionResources {
    tabs: StoredValue<DatasetTabRegistry, LocalStorage>,
    datasets: StoredValue<DatasetResourcePool, LocalStorage>,
}

impl SessionResources {
    pub(in crate::app) fn new() -> Self {
        Self {
            tabs: StoredValue::new_local(DatasetTabRegistry::default()),
            datasets: StoredValue::new_local(DatasetResourcePool::default()),
        }
    }

    pub(in crate::app) fn with_tabs<R>(self, f: impl FnOnce(&DatasetTabRegistry) -> R) -> R {
        self.tabs.with_value(f)
    }

    pub(in crate::app) fn update_tabs(self, f: impl FnOnce(&mut DatasetTabRegistry)) {
        self.tabs.update_value(f)
    }

    pub(in crate::app) fn annotations(self) -> AnnotationDomainStore {
        self.with_tabs(|tabs| tabs.current().annotations)
    }

    pub(in crate::app) fn workspace(self) -> DatasetWorkspace {
        self.with_tabs(|tabs| tabs.current().workspace)
    }

    pub(in crate::app) fn segmentation(self) -> SegmentationDomainStore {
        self.with_tabs(|tabs| tabs.current().segmentation)
    }

    pub(in crate::app) fn measurements(self) -> MeasurementDomainStore {
        self.with_tabs(|tabs| tabs.current().measurements)
    }

    pub(in crate::app) fn features(self) -> FeatureDomainStore {
        self.with_tabs(|tabs| tabs.current().features)
    }

    pub(in crate::app) fn placement(self) -> PlacementDomainStore {
        self.with_tabs(|tabs| tabs.current().placement)
    }

    pub(in crate::app) fn presentation(self) -> PresentationDomainStore {
        self.with_tabs(|tabs| tabs.current().presentation)
    }

    pub(in crate::app) fn render(self) -> RenderStore {
        self.with_tabs(|tabs| tabs.current().render)
    }

    pub(in crate::app) fn runtime(self) -> DatasetRuntimeStore {
        self.with_tabs(|tabs| tabs.current().runtime)
    }

    pub(in crate::app) fn with_datasets<R>(self, f: impl FnOnce(&DatasetResourcePool) -> R) -> R {
        self.datasets.with_value(f)
    }

    pub(in crate::app) fn update_datasets(self, f: impl FnOnce(&mut DatasetResourcePool)) {
        self.datasets.update_value(f)
    }

    pub(in crate::app) fn try_update_datasets<R>(
        self,
        f: impl FnOnce(&mut DatasetResourcePool) -> R,
    ) -> Option<R> {
        self.datasets.try_update_value(f)
    }

    pub(in crate::app) fn dataset_caches(
        self,
        authority: &DatasetAuthority,
    ) -> Option<(RawChunkCache, RawLabelTileCache, RawSourcePlanCache)> {
        self.try_update_datasets(|pool| pool.caches(authority))
            .flatten()
    }

    pub(in crate::app) fn dataset_caches_or_create(
        self,
        authority: DatasetAuthority,
    ) -> (RawChunkCache, RawLabelTileCache, RawSourcePlanCache) {
        self.try_update_datasets(|pool| pool.caches_or_create(authority))
            .expect("dataset resource pool is live")
    }

    pub(in crate::app) fn bind_dataset(
        self,
        authority: DatasetAuthority,
        descriptor: DatasetImageDescriptor,
    ) {
        self.update_datasets(|pool| {
            let _ = pool.bind(authority, descriptor);
        });
    }

    pub(in crate::app) fn annotation_write_lock(
        self,
        layer: u64,
    ) -> Option<std::rc::Rc<futures::lock::Mutex<()>>> {
        self.with_tabs(|owners| {
            owners
                .active()
                .map(|owner| owner.annotation_write_lock(layer))
        })
    }

    pub(in crate::app) fn begin_request(self, kind: &'static str) -> Option<RequestToken> {
        self.with_tabs(|owners| {
            owners
                .active()
                .map(|owner| owner.begin_resource_request(kind))
        })
    }

    pub(in crate::app) fn accepts_request(self, kind: &'static str, token: RequestToken) -> bool {
        self.with_tabs(|owners| {
            owners
                .active()
                .is_some_and(|owner| owner.accepts_resource_request(kind, token))
        })
    }
}
