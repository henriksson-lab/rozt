//! Dataset-tab lifetimes and authority-keyed decoded-resource ownership.
//! Part of the session lifecycle boundary.

use crate::app::services::dataset_resource_pool::DatasetResourcePool;
use crate::app::services::dataset_tab_session::{
    CatalogTabProjection, DatasetRuntimeStore, DatasetTabBinding, DatasetTabProjection,
    DatasetTabRegistry,
};
use crate::app::services::{
    annotation_store::AnnotationDomainStore, dataset_workspace::DatasetWorkspace,
    feature_store::FeatureDomainStore, measurement_store::MeasurementDomainStore,
    placement_store::PlacementDomainStore, presentation_store::PresentationDomainStore,
    render_store::RenderStore, segmentation_store::SegmentationDomainStore,
};
use crate::catalog::CatalogDatasetKey;
use crate::dataset_workspace::{DatasetAuthority, DatasetTabKey};
use crate::lifecycle::RequestToken;
use crate::plane_loading::{RawChunkCache, RawLabelTileCache, RawSourcePlanCache};
use leptos::prelude::{LocalStorage, StoredValue, UpdateValue, WithValue};
use newvolim_protocol::DatasetImageDescriptor;

/// The independently lived resource bundle composed by a browser session.
///
/// Tab-registry mutation stays behind synchronous closure boundaries. Decoded resources expose
/// only typed cache operations, so callers cannot replace or inspect the resource pool.
#[derive(Clone, Copy)]
pub(in crate::app) struct SessionResources {
    tabs: StoredValue<DatasetTabRegistry, LocalStorage>,
    decoded_resources: StoredValue<DatasetResourcePool, LocalStorage>,
}

impl SessionResources {
    pub(in crate::app) fn new() -> Self {
        Self {
            tabs: StoredValue::new_local(DatasetTabRegistry::default()),
            decoded_resources: StoredValue::new_local(DatasetResourcePool::default()),
        }
    }

    pub(in crate::app) fn annotation_contexts(self) -> AnnotationContextAuthority {
        AnnotationContextAuthority { tabs: self.tabs }
    }

    pub(in crate::app) fn measurement_contexts(self) -> MeasurementContextAuthority {
        MeasurementContextAuthority { tabs: self.tabs }
    }

    pub(in crate::app) fn label_contexts(self) -> LabelContextAuthority {
        LabelContextAuthority { tabs: self.tabs }
    }

    pub(in crate::app) fn render_contexts(self) -> RenderContextAuthority {
        RenderContextAuthority { tabs: self.tabs }
    }

    pub(in crate::app) fn tracking_contexts(self) -> TrackingContextAuthority {
        TrackingContextAuthority { tabs: self.tabs }
    }

    pub(in crate::app) fn workspace_contexts(self) -> WorkspaceContextAuthority {
        WorkspaceContextAuthority { tabs: self.tabs }
    }

    pub(in crate::app) fn job_contexts(self) -> JobContextAuthority {
        JobContextAuthority { tabs: self.tabs }
    }

    pub(in crate::app) fn dataset_activation(self) -> DatasetActivationAuthority {
        DatasetActivationAuthority {
            tabs: self.tabs,
            decoded_resources: self.decoded_resources,
        }
    }

    pub(in crate::app) fn annotations(self) -> AnnotationDomainStore {
        self.tabs
            .with_value(|tabs| tabs.current_domains().annotations)
    }

    pub(in crate::app) fn workspace(self) -> DatasetWorkspace {
        self.tabs
            .with_value(|tabs| tabs.current_domains().workspace)
    }

    pub(in crate::app) fn segmentation(self) -> SegmentationDomainStore {
        self.tabs
            .with_value(|tabs| tabs.current_domains().segmentation)
    }

    pub(in crate::app) fn measurements(self) -> MeasurementDomainStore {
        self.tabs
            .with_value(|tabs| tabs.current_domains().measurements)
    }

    pub(in crate::app) fn features(self) -> FeatureDomainStore {
        self.tabs.with_value(|tabs| tabs.current_domains().features)
    }

    pub(in crate::app) fn placement(self) -> PlacementDomainStore {
        self.tabs
            .with_value(|tabs| tabs.current_domains().placement)
    }

    pub(in crate::app) fn presentation(self) -> PresentationDomainStore {
        self.tabs
            .with_value(|tabs| tabs.current_domains().presentation)
    }

    pub(in crate::app) fn render(self) -> RenderStore {
        self.tabs.with_value(|tabs| tabs.current_domains().render)
    }

    pub(in crate::app) fn runtime(self) -> DatasetRuntimeStore {
        self.tabs.with_value(|tabs| tabs.current_domains().runtime)
    }

    pub(in crate::app) fn current_tab(self) -> DatasetTabProjection {
        self.tabs.with_value(DatasetTabRegistry::current_projection)
    }

    pub(in crate::app) fn active_tab(self) -> Option<DatasetTabProjection> {
        self.tabs.with_value(DatasetTabRegistry::active_projection)
    }

    pub(in crate::app) fn catalog_tab(
        self,
        origin: &str,
        key: &CatalogDatasetKey,
    ) -> Option<CatalogTabProjection> {
        self.tabs
            .with_value(|tabs| tabs.catalog_projection(origin, key))
    }

    pub(in crate::app) fn catalog_tabs(self, origin: &str) -> Vec<CatalogTabProjection> {
        self.tabs
            .with_value(|tabs| tabs.catalog_projections(origin))
    }

    pub(in crate::app) fn any_dirty_annotations(self) -> bool {
        self.tabs
            .with_value(DatasetTabRegistry::any_dirty_annotations)
    }

    pub(in crate::app) fn clear_tabs(self) {
        self.tabs.update_value(DatasetTabRegistry::clear);
    }

    pub(in crate::app) fn rotate_connection_epoch(self) {
        self.tabs
            .with_value(DatasetTabRegistry::rotate_connection_epoch);
    }

    pub(in crate::app) fn install_render_client(self, client: newvolim_protocol::RenderClientId) {
        self.tabs
            .with_value(|tabs| tabs.install_render_client(client));
    }

    pub(in crate::app) fn recover_exact_authority(self, authority: &DatasetAuthority) -> bool {
        let mut recovered = false;
        self.tabs
            .update_value(|tabs| recovered = tabs.recover_exact_authority(authority));
        recovered
    }

    pub(in crate::app) fn close_catalog(self, origin: &str, key: &CatalogDatasetKey) {
        self.tabs
            .update_value(|tabs| tabs.close_catalog(origin, key));
    }

    pub(in crate::app) fn deactivate_tab(self) {
        self.tabs.update_value(DatasetTabRegistry::deactivate);
    }

    pub(in crate::app) fn close_tab(self, key: &DatasetTabKey) {
        self.tabs.update_value(|tabs| tabs.close(key));
    }

    pub(in crate::app) fn dataset_caches(
        self,
        authority: &DatasetAuthority,
    ) -> Option<(RawChunkCache, RawLabelTileCache, RawSourcePlanCache)> {
        self.decoded_resources
            .try_update_value(|pool| pool.caches(authority))
            .flatten()
    }

    pub(in crate::app) fn dataset_caches_or_create(
        self,
        authority: DatasetAuthority,
    ) -> (RawChunkCache, RawLabelTileCache, RawSourcePlanCache) {
        self.decoded_resources
            .try_update_value(|pool| pool.caches_or_create(authority))
            .expect("dataset resource pool is live")
    }

    /// Bind a descriptor for the analysis inspector's independently addressed image owner.
    /// Main-workspace activation uses [`DatasetActivationAuthority`] instead.
    pub(in crate::app) fn bind_dataset(
        self,
        authority: DatasetAuthority,
        descriptor: DatasetImageDescriptor,
    ) -> bool {
        self.decoded_resources
            .try_update_value(|pool| pool.bind(authority, descriptor))
            .unwrap_or(false)
    }
}

macro_rules! context_authority {
    ($authority:ident, $context:ident, $build:expr) => {
        #[derive(Clone, Copy)]
        pub(in crate::app) struct $authority {
            tabs: StoredValue<DatasetTabRegistry, LocalStorage>,
        }

        impl $authority {
            pub(in crate::app) fn capture(self) -> $context {
                self.tabs.with_value(|tabs| {
                    let binding = tabs.current_binding();
                    ($build)(binding)
                })
            }
        }
    };
}

/// The captured contexts intentionally expose fields through narrow accessors. They are values,
/// not locators: every accessor below addresses owners from the same immutable tab binding.
#[derive(Clone)]
pub(in crate::app) struct AnnotationContext {
    binding: DatasetTabBinding,
}
impl AnnotationContext {
    pub(in crate::app) fn workspace(&self) -> DatasetWorkspace {
        self.binding.domains().workspace
    }
    pub(in crate::app) fn annotations(&self) -> AnnotationDomainStore {
        self.binding.domains().annotations
    }
    pub(in crate::app) fn segmentation(&self) -> SegmentationDomainStore {
        self.binding.domains().segmentation
    }
    pub(in crate::app) fn measurements(&self) -> MeasurementDomainStore {
        self.binding.domains().measurements
    }
    pub(in crate::app) fn begin_request(&self, kind: &'static str) -> Option<RequestToken> {
        self.binding.begin_request(kind)
    }
    pub(in crate::app) fn annotation_write_lock(
        &self,
        layer: u64,
    ) -> Option<std::rc::Rc<futures::lock::Mutex<()>>> {
        self.binding.annotation_write_lock(layer)
    }
}
context_authority!(AnnotationContextAuthority, AnnotationContext, |binding| {
    AnnotationContext { binding }
});

#[derive(Clone)]
pub(in crate::app) struct MeasurementContext {
    binding: DatasetTabBinding,
}
impl MeasurementContext {
    pub(in crate::app) fn workspace(&self) -> DatasetWorkspace {
        self.binding.domains().workspace
    }
    pub(in crate::app) fn measurements(&self) -> MeasurementDomainStore {
        self.binding.domains().measurements
    }
    pub(in crate::app) fn features(&self) -> FeatureDomainStore {
        self.binding.domains().features
    }
}
context_authority!(MeasurementContextAuthority, MeasurementContext, |binding| {
    MeasurementContext { binding }
});

#[derive(Clone)]
pub(in crate::app) struct LabelContext {
    binding: DatasetTabBinding,
}
impl LabelContext {
    pub(in crate::app) fn workspace(&self) -> DatasetWorkspace {
        self.binding.domains().workspace
    }
    pub(in crate::app) fn measurements(&self) -> MeasurementDomainStore {
        self.binding.domains().measurements
    }
    pub(in crate::app) fn features(&self) -> FeatureDomainStore {
        self.binding.domains().features
    }
    pub(in crate::app) fn begin_request(&self, kind: &'static str) -> Option<RequestToken> {
        self.binding.begin_request(kind)
    }
}
context_authority!(LabelContextAuthority, LabelContext, |binding| {
    LabelContext { binding }
});

#[derive(Clone)]
pub(in crate::app) struct RenderContext {
    binding: DatasetTabBinding,
}
impl RenderContext {
    pub(in crate::app) fn workspace(&self) -> DatasetWorkspace {
        self.binding.domains().workspace
    }
    pub(in crate::app) fn measurements(&self) -> MeasurementDomainStore {
        self.binding.domains().measurements
    }
    pub(in crate::app) fn features(&self) -> FeatureDomainStore {
        self.binding.domains().features
    }
    pub(in crate::app) fn placement(&self) -> PlacementDomainStore {
        self.binding.domains().placement
    }
    pub(in crate::app) fn presentation(&self) -> PresentationDomainStore {
        self.binding.domains().presentation
    }
    pub(in crate::app) fn render(&self) -> RenderStore {
        self.binding.domains().render
    }
    pub(in crate::app) fn runtime(&self) -> DatasetRuntimeStore {
        self.binding.domains().runtime
    }
}
context_authority!(RenderContextAuthority, RenderContext, |binding| {
    RenderContext { binding }
});

#[derive(Clone)]
pub(in crate::app) struct TrackingContext {
    binding: DatasetTabBinding,
}
impl TrackingContext {
    pub(in crate::app) fn workspace(&self) -> DatasetWorkspace {
        self.binding.domains().workspace
    }
    pub(in crate::app) fn measurements(&self) -> MeasurementDomainStore {
        self.binding.domains().measurements
    }
    pub(in crate::app) fn features(&self) -> FeatureDomainStore {
        self.binding.domains().features
    }
}
context_authority!(TrackingContextAuthority, TrackingContext, |binding| {
    TrackingContext { binding }
});

#[derive(Clone)]
pub(in crate::app) struct JobContext {
    binding: DatasetTabBinding,
}

impl JobContext {
    pub(in crate::app) fn workspace(&self) -> DatasetWorkspace {
        self.binding.domains().workspace
    }
    pub(in crate::app) fn segmentation(&self) -> SegmentationDomainStore {
        self.binding.domains().segmentation
    }
    pub(in crate::app) fn runtime(&self) -> DatasetRuntimeStore {
        self.binding.domains().runtime
    }
}
context_authority!(JobContextAuthority, JobContext, |binding| JobContext {
    binding
});

#[derive(Clone)]
pub(in crate::app) struct WorkspaceContext {
    binding: DatasetTabBinding,
    projection: DatasetTabProjection,
}

impl WorkspaceContext {
    pub(in crate::app) fn workspace(&self) -> DatasetWorkspace {
        self.binding.domains().workspace
    }

    pub(in crate::app) fn projection(&self) -> &DatasetTabProjection {
        &self.projection
    }

    pub(in crate::app) fn features(&self) -> FeatureDomainStore {
        self.binding.domains().features
    }

    pub(in crate::app) fn measurements(&self) -> MeasurementDomainStore {
        self.binding.domains().measurements
    }
}

#[derive(Clone, Copy)]
pub(in crate::app) struct WorkspaceContextAuthority {
    tabs: StoredValue<DatasetTabRegistry, LocalStorage>,
}

impl WorkspaceContextAuthority {
    pub(in crate::app) fn capture_active(self) -> Option<WorkspaceContext> {
        self.tabs.with_value(|tabs| {
            let binding = tabs.active_binding()?;
            let projection = tabs.active_projection()?;
            Some(WorkspaceContext {
                binding,
                projection,
            })
        })
    }

    pub(in crate::app) fn accepts_owner(self, id: &crate::dataset_workspace::DatasetTabId) -> bool {
        self.tabs.with_value(|tabs| {
            tabs.active_projection()
                .is_some_and(|owner| owner.authority_current && owner.id == *id)
        })
    }

    pub(in crate::app) fn accepts_request(self, kind: &'static str, token: RequestToken) -> bool {
        self.tabs
            .with_value(|tabs| tabs.accepts_resource_request(kind, token))
    }
}

/// The only authority allowed to replace the active dataset owner or bind decoded image data.
/// Lifecycle coordinators hold this narrow handle instead of retaining the session resource
/// locator, so activation cannot accidentally reach unrelated annotation or render state.
#[derive(Clone, Copy)]
pub(in crate::app) struct DatasetActivationAuthority {
    tabs: StoredValue<DatasetTabRegistry, LocalStorage>,
    decoded_resources: StoredValue<DatasetResourcePool, LocalStorage>,
}

impl DatasetActivationAuthority {
    pub(in crate::app) fn catalog_tab(
        self,
        origin: &str,
        key: &CatalogDatasetKey,
    ) -> Option<CatalogTabProjection> {
        self.tabs
            .with_value(|tabs| tabs.catalog_projection(origin, key))
    }

    pub(in crate::app) fn activate(self, authority: DatasetAuthority) {
        self.tabs
            .update_value(|tabs| tabs.activate_authority(authority));
    }

    pub(in crate::app) fn block_publication_conflict(self, origin: &str, key: &CatalogDatasetKey) {
        self.tabs
            .with_value(|tabs| tabs.block_catalog_for_publication_conflict(origin, key));
    }

    pub(in crate::app) fn bind_descriptor(
        self,
        authority: DatasetAuthority,
        descriptor: DatasetImageDescriptor,
    ) -> bool {
        self.decoded_resources
            .try_update_value(|pool| pool.bind(authority, descriptor))
            .unwrap_or(false)
    }
}
