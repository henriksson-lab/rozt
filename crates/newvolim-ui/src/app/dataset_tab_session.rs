//! Live dataset-tab ownership prepared for the composition-root migration.
//!
//! A tab owns domain handles and one cancellation scope.  It is intentionally not a snapshot:
//! switching tabs moves an `Rc<DatasetTabOwner>` handle, and dropping the final handle cancels all
//! work for that activation. Global catalog/auth/job state does not belong here.

use super::http_client::retire_source_stream;
use super::{
    spawn_local, AnnotationDomainStore, CancellationToken, DatasetResourcePool, DatasetTabId,
    DatasetTabKey, DatasetWorkspace, DomainCommandIdentity, FeatureDomainStore,
    MeasurementDomainStore, PlacementDomainStore, PresentationDomainStore, RenderStore,
    SegmentationDomainStore, WorkspaceDomain,
};
use crate::dataset_workspace::DatasetAuthority;
use crate::lifecycle::CancellationSource;
use leptos::prelude::*;
use newvolim_protocol::{DatasetId, PinnedDatasetVersion};
use std::{cell::RefCell, collections::HashMap, rc::Rc};
use wasm_bindgen::prelude::*;

#[derive(Clone, Copy)]
pub(super) struct DatasetRuntimeStore {
    tile_generation: RwSignal<u64>,
    layout_ready: RwSignal<bool>,
    navigation_seeded: StoredValue<bool>,
    volume_unrenderable: RwSignal<Option<String>>,
    depth_scale: RwSignal<f32>,
}

#[derive(Clone, Debug)]
pub(super) enum DatasetRuntimeCommand {
    TilesInvalidated,
    LayoutReadinessChanged(bool),
    NavigationSeeded,
    NavigationSeedCleared,
    VolumeAvailabilityChanged(Option<String>),
    DepthScaleChanged(f32),
}

impl DatasetRuntimeStore {
    pub(super) fn tile_generation(self) -> ReadSignal<u64> {
        self.tile_generation.read_only()
    }
    pub(super) fn layout_ready(self) -> ReadSignal<bool> {
        self.layout_ready.read_only()
    }
    pub(super) fn navigation_seeded(self) -> bool {
        self.navigation_seeded.get_value()
    }
    pub(super) fn volume_unrenderable(self) -> ReadSignal<Option<String>> {
        self.volume_unrenderable.read_only()
    }
    pub(super) fn depth_scale(self) -> ReadSignal<f32> {
        self.depth_scale.read_only()
    }
    pub(super) fn apply(self, c: DatasetRuntimeCommand) {
        match c {
            DatasetRuntimeCommand::TilesInvalidated => {
                self.tile_generation.update(|v| *v = v.wrapping_add(1))
            }
            DatasetRuntimeCommand::LayoutReadinessChanged(v) => self.layout_ready.set(v),
            DatasetRuntimeCommand::NavigationSeeded => self.navigation_seeded.set_value(true),
            DatasetRuntimeCommand::NavigationSeedCleared => self.navigation_seeded.set_value(false),
            DatasetRuntimeCommand::VolumeAvailabilityChanged(v) => self.volume_unrenderable.set(v),
            DatasetRuntimeCommand::DepthScaleChanged(v) => self.depth_scale.set(v),
        }
    }
    fn new() -> Self {
        Self {
            tile_generation: RwSignal::new(js_sys::Date::now() as u64),
            layout_ready: RwSignal::new(false),
            navigation_seeded: StoredValue::new(false),
            volume_unrenderable: RwSignal::new(None),
            depth_scale: RwSignal::new(1.0),
        }
    }
}

pub(super) struct DatasetTabRegistry {
    owners: HashMap<DatasetTabKey, Rc<DatasetTabOwner>>,
    /// Monotonic activation generation retained after an owner is closed. A reopened authority
    /// can therefore never accept completion work from its previous owner.
    generations: HashMap<DatasetTabKey, u64>,
    active: Option<DatasetTabKey>,
    staging: Rc<DatasetTabOwner>,
}

impl Default for DatasetTabRegistry {
    fn default() -> Self {
        let one = std::num::NonZeroU64::new(1).expect("one is nonzero");
        Self {
            owners: HashMap::new(),
            generations: HashMap::new(),
            active: None,
            staging: Rc::new(DatasetTabOwner::staging(DatasetTabId {
                authority: DatasetAuthority {
                    origin: String::new(),
                    dataset_id: DatasetId("__staging__".into()),
                    publication: PinnedDatasetVersion::new(one),
                    source_revision: String::new(),
                },
                tab_generation: one,
            })),
        }
    }
}

impl DatasetTabRegistry {
    pub fn next_generation(&mut self, authority: &DatasetAuthority) -> std::num::NonZeroU64 {
        let key = authority.tab_key();
        if let Some(owner) = self
            .owners
            .get(&key)
            .filter(|owner| owner.id.authority == *authority)
        {
            return owner.id.tab_generation;
        }
        // A catalog refresh may republish the same route/publication with a different immutable
        // source revision. That authority must get a new owner and cancellation scope.
        if let Some(stale) = self.owners.remove(&key) {
            stale.cancel();
        }
        let next = self
            .generations
            .entry(key)
            .and_modify(|generation| *generation = generation.saturating_add(1))
            .or_insert(1);
        std::num::NonZeroU64::new((*next).max(1)).expect("tab generations are nonzero")
    }

    pub fn activate(&mut self, id: DatasetTabId) -> Rc<DatasetTabOwner> {
        let key = id.authority.tab_key();
        if self
            .owners
            .get(&key)
            .is_some_and(|owner| owner.id.authority != id.authority)
        {
            if let Some(stale) = self.owners.remove(&key) {
                stale.cancel();
            }
        }
        let source = self.active().unwrap_or_else(|| self.staging.clone());
        let owner = self
            .owners
            .entry(key.clone())
            .or_insert_with(|| {
                let owner = DatasetTabOwner::new(id);
                owner
                    .segmentation
                    .apply(super::SegmentationCommand::ModelsLoaded(
                        source.segmentation.models().get_untracked(),
                    ));
                owner
                    .segmentation
                    .apply(super::SegmentationCommand::ModelSelected(
                        source.segmentation.model_revision_id().get_untracked(),
                    ));
                owner
                    .presentation
                    .apply(super::PresentationCommand::SharedViewStaged(
                        source.presentation.pending_shared_view(),
                    ));
                Rc::new(owner)
            })
            .clone();
        self.active = Some(key);
        owner
    }

    pub fn active(&self) -> Option<Rc<DatasetTabOwner>> {
        self.active
            .as_ref()
            .and_then(|key| self.owners.get(key))
            .cloned()
    }

    pub fn current(&self) -> Rc<DatasetTabOwner> {
        self.active().unwrap_or_else(|| self.staging.clone())
    }

    pub fn close(&mut self, key: &DatasetTabKey) {
        if self.active.as_ref() == Some(key) {
            self.active = None;
        }
        if let Some(owner) = self.owners.remove(key) {
            owner.cancel();
        }
    }

    pub fn deactivate(&mut self) {
        if let Some(owner) = self.active() {
            owner.suspend();
        }
        self.active = None;
    }

    pub fn clear(&mut self) {
        self.active = None;
        for (_, owner) in self.owners.drain() {
            owner.cancel();
        }
    }
}

pub(super) struct DatasetTabOwner {
    pub id: DatasetTabId,
    pub workspace: DatasetWorkspace,
    pub annotations: AnnotationDomainStore,
    pub segmentation: SegmentationDomainStore,
    pub measurements: MeasurementDomainStore,
    pub features: FeatureDomainStore,
    pub placement: PlacementDomainStore,
    pub presentation: PresentationDomainStore,
    pub render: RenderStore,
    pub runtime: DatasetRuntimeStore,
    image_resources: StoredValue<DatasetResourcePool>,
    request_scope: RefCell<CancellationSource>,
}

impl DatasetTabOwner {
    fn staging(id: DatasetTabId) -> Self {
        let workspace = DatasetWorkspace::new();
        let workspace_identity = workspace.activate(
            id.authority.origin.clone(),
            id.authority.dataset_id.clone(),
            id.authority.publication,
            id.authority.source_revision.clone(),
        );
        Self {
            id,
            workspace,
            annotations: AnnotationDomainStore::new(DomainCommandIdentity {
                workspace: workspace_identity,
                domain: WorkspaceDomain::Annotation,
            }),
            segmentation: SegmentationDomainStore::new(),
            measurements: MeasurementDomainStore::new(),
            features: FeatureDomainStore::new(),
            placement: PlacementDomainStore::new(),
            presentation: PresentationDomainStore::new(),
            render: RenderStore::new(),
            runtime: DatasetRuntimeStore::new(),
            image_resources: StoredValue::new(DatasetResourcePool::default()),
            request_scope: RefCell::new(CancellationSource::new()),
        }
    }

    pub fn new(id: DatasetTabId) -> Self {
        Self::staging(id)
    }

    pub fn request_token(&self) -> CancellationToken {
        self.request_scope.borrow().token()
    }

    pub(super) fn cached_image_descriptor(&self) -> Option<crate::api::DatasetImageDescriptor> {
        self.image_resources
            .try_update_value(|pool| pool.descriptor(&self.id.authority))
            .flatten()
    }

    pub(super) fn cache_image_descriptor(
        &self,
        descriptor: crate::api::DatasetImageDescriptor,
    ) -> Option<super::DatasetResourceKey> {
        self.image_resources
            .try_update_value(|pool| pool.bind(self.id.authority.clone(), descriptor))
    }

    pub fn accepts(&self, id: &DatasetTabId, token: &CancellationToken) -> bool {
        &self.id == id && !token.cancelled()
    }

    pub fn cancel(&self) {
        self.request_scope.borrow().cancel();
        if let Some(workspace) = self.workspace.identity.get_untracked() {
            let origin = self.id.authority.origin.clone();
            let dataset = self.id.authority.dataset_id.0.clone();
            let stream = newvolim_protocol::RenderStreamId::workspace_volume(workspace.token);
            spawn_local(async move {
                let _ = retire_source_stream(&origin, &dataset, stream).await;
            });
        }
        self.workspace.deactivate();
    }

    pub fn suspend(&self) {
        self.request_scope.borrow().cancel();
        *self.request_scope.borrow_mut() = CancellationSource::new();
    }
}

impl Drop for DatasetTabOwner {
    fn drop(&mut self) {
        self.cancel();
    }
}
